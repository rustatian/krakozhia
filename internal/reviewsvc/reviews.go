package reviewsvc

import (
	"cmp"
	"context"
	"fmt"

	"github.com/rustatian/krakozhia/internal/api"
	"github.com/rustatian/krakozhia/internal/eventbus"
	"github.com/rustatian/krakozhia/internal/httpx"
	"github.com/rustatian/krakozhia/internal/store"
)

// ReviewPagePayload bundles lightweight workbench review metadata and runtime status.
type ReviewPagePayload struct {
	URL              string
	AuditWorkflowURL string
	TemporalUIURL    string
	AgentOnline      bool
	Page             store.ReviewPageData
}

// ReviewDetailPayload bundles full review detail and runtime status.
type ReviewDetailPayload struct {
	Detail        api.ReviewDetailResponse
	TemporalUIURL string
	AgentOnline   bool
}

type reviewBusOpts struct {
	affectsStats    bool
	affectsProjects bool
	activityAction  string
	activityTitle   string
	activityDetail  string
}

func (s *Service) publishReviewLifecycleEvent(ctx context.Context, ev *api.ReviewEvent, project string, opts reviewBusOpts) {
	var summary *store.ReviewSummary
	needHubSummary := ev != nil && ev.Event != "review.created" && ev.Event != "review.deleted" && s.hub.hasSubscribers(ev.ReviewID)
	needBusSummary := s.bus != nil && ev != nil && ev.Event != "review.deleted" && (project == "" || (opts.activityAction != "" && opts.activityTitle == ""))
	if needHubSummary || needBusSummary {
		summary = s.bestEffortReviewSummary(ctx, ev.ReviewID)
		ev.ReviewSummary = summary
		if project == "" && summary != nil {
			project = summary.Project
		}
		if opts.activityTitle == "" && summary != nil {
			opts.activityTitle = summary.Title
		}
	}
	if ev != nil && ev.Event != "review.created" {
		s.hub.publish(ev)
	}
	if s.bus == nil || ev == nil {
		return
	}
	var act *eventbus.Activity
	if opts.activityAction != "" {
		act = &eventbus.Activity{
			Topic:  eventbus.TopicReview,
			Action: opts.activityAction,
			Title:  opts.activityTitle,
			Detail: opts.activityDetail,
		}
	}
	s.publishBusEvent(eventbus.Event{
		Topic:           eventbus.TopicReview,
		Action:          ev.Event,
		Project:         project,
		TargetID:        ev.ReviewID,
		Deleted:         ev.Event == "review.deleted",
		AffectsStats:    opts.affectsStats,
		AffectsProjects: opts.affectsProjects,
		Activity:        act,
	})
}

// Create uploads a new pre-push review snapshot and Revision 1.
func (s *Service) Create(ctx context.Context, in *store.CreateReviewInput) (api.CreateReviewResponse, error) {
	res, err := s.store.CreateReview(ctx, in)
	if err != nil {
		return api.CreateReviewResponse{}, err
	}
	s.publishReviewLifecycleEvent(ctx, &api.ReviewEvent{
		Event:    "review.created",
		ReviewID: res.ID,
		Revision: res.Revision,
		Status:   res.Status,
	}, res.Project, reviewBusOpts{
		affectsStats:    true,
		affectsProjects: true,
		activityAction:  "created",
		activityTitle:   in.Title,
		activityDetail:  fmt.Sprintf("rev %d · %s", res.Revision, res.Status),
	})
	return api.CreateReviewResponse{
		ReviewID: res.ID,
		Project:  res.Project,
		Revision: res.Revision,
		Status:   res.Status,
		URL:      s.ReviewURL(res.ID),
		Files:    res.Files,
	}, nil
}

// AddRevision appends a new snapshot revision under an existing review and cancels superseded audits.
func (s *Service) AddRevision(ctx context.Context, in *store.AddReviewRevisionInput) (api.CreateReviewResponse, error) {
	res, err := s.store.AddReviewRevision(ctx, in)
	if err != nil {
		return api.CreateReviewResponse{}, err
	}
	s.cancelActiveAuditsForReview(ctx, res.ID, res.Revision, fmt.Sprintf("superseded by revision %d", res.Revision))
	s.publishReviewLifecycleEvent(ctx, &api.ReviewEvent{
		Event:    "revision.created",
		ReviewID: res.ID,
		Revision: res.Revision,
		Status:   res.Status,
	}, res.Project, reviewBusOpts{
		affectsProjects: true,
	})
	return api.CreateReviewResponse{
		ReviewID: res.ID,
		Project:  res.Project,
		Revision: res.Revision,
		Status:   res.Status,
		URL:      s.ReviewURL(res.ID),
		Files:    res.Files,
	}, nil
}

// List returns review summaries ordered by most recently updated first.
func (s *Service) List(ctx context.Context, filter *store.ReviewFilter) ([]api.ReviewSummaryResponse, error) {
	rows, err := s.store.ListReviews(ctx, filter)
	if err != nil {
		return nil, err
	}
	out := make([]api.ReviewSummaryResponse, 0, len(rows))
	for i := range rows {
		row := &rows[i]
		out = append(out, api.ReviewSummaryResponse{
			URL:           s.ReviewURL(row.ID),
			ReviewSummary: *row,
		})
	}
	return out, nil
}

// GetDetail fetches a complete review revision payload including file contents and latest audit.
func (s *Service) GetDetail(ctx context.Context, id string, revision int) (ReviewDetailPayload, error) {
	if revision < 0 {
		return ReviewDetailPayload{}, fmt.Errorf("%w: revision must be non-negative", store.ErrInvalidInput)
	}
	if s.store == nil {
		return ReviewDetailPayload{}, httpx.ServiceUnavailableError{Msg: "store unavailable"}
	}
	detail, err := s.store.GetReview(ctx, id, revision)
	if err != nil {
		return ReviewDetailPayload{}, err
	}
	return ReviewDetailPayload{
		Detail:        s.buildReviewDetailResponse(detail.Review.ID, detail),
		TemporalUIURL: s.TemporalUIURL(),
		AgentOnline:   s.IsAgentOnline(detail.Review.ID),
	}, nil
}

// GetPageData fetches lightweight review metadata without full file bodies.
func (s *Service) GetPageData(ctx context.Context, id string, revision int) (ReviewPagePayload, error) {
	if revision < 0 {
		return ReviewPagePayload{}, fmt.Errorf("%w: revision must be non-negative", store.ErrInvalidInput)
	}
	if s.store == nil {
		return ReviewPagePayload{}, httpx.ServiceUnavailableError{Msg: "store unavailable"}
	}
	page, err := s.store.GetReviewPageData(ctx, id, revision)
	if err != nil {
		return ReviewPagePayload{}, err
	}
	var auditWFURL string
	if page.LatestAudit != nil {
		auditWFURL = s.auditWorkflowURL(page.LatestAudit.Audit.WorkflowID, page.LatestAudit.Audit.WorkflowRunID)
	}
	return ReviewPagePayload{
		URL:              s.ReviewURL(page.Review.ID),
		AuditWorkflowURL: auditWFURL,
		TemporalUIURL:    s.TemporalUIURL(),
		AgentOnline:      s.IsAgentOnline(page.Review.ID),
		Page:             page,
	}, nil
}

// Delete removes a review, cancels any active audit workflows, and notifies live SSE watchers.
func (s *Service) Delete(ctx context.Context, id string) error {
	cancelledAudits := s.cancelActiveAuditsForReview(ctx, id, 0, "review deleted")
	prev := s.bestEffortReviewSummary(ctx, id)
	if err := s.store.DeleteReview(ctx, id); err != nil {
		if cancelledAudits {
			s.publishBusEvent(eventbus.Event{
				Topic:    eventbus.TopicAudit,
				Action:   store.AuditStatusCancelled,
				TargetID: id,
			})
		}
		return err
	}
	var project, title string
	if prev != nil {
		project = prev.Project
		title = prev.Title
	}
	s.publishReviewLifecycleEvent(ctx, &api.ReviewEvent{
		Event:    "review.deleted",
		ReviewID: id,
	}, project, reviewBusOpts{
		affectsStats:    true,
		affectsProjects: true,
		activityAction:  "deleted",
		activityTitle:   cmp.Or(title, id),
		activityDetail:  "deleted",
	})
	return nil
}

// UpdateStatus updates the overall review status, reconciles active audits, and publishes an SSE event.
func (s *Service) UpdateStatus(ctx context.Context, reviewID, status string, expectedRev int) (store.Review, error) {
	updated, err := s.store.UpdateReviewStatus(ctx, reviewID, status, expectedRev)
	if err != nil {
		return store.Review{}, err
	}
	switch updated.Status {
	case store.ReviewStatusApproved:
		s.completeActiveAuditsForReview(ctx, reviewID, "review_approved")
	case store.ReviewStatusArchived:
		s.cancelActiveAuditsForReview(ctx, reviewID, 0, "review archived")
	}
	s.publishReviewLifecycleEvent(ctx, &api.ReviewEvent{
		Event:    "review.status",
		ReviewID: reviewID,
		Revision: updated.CurrentRevision,
		Status:   updated.Status,
	}, updated.Project, reviewBusOpts{
		affectsProjects: true,
		activityAction:  updated.Status,
		activityTitle:   updated.Title,
		activityDetail:  fmt.Sprintf("rev %d · %s", updated.CurrentRevision, updated.Status),
	})
	return updated, nil
}

func (s *Service) saveReviewNotes(ctx context.Context, req *api.SaveReviewNotesRequest) (api.SaveReviewNotesResponse, error) {
	if req == nil {
		return api.SaveReviewNotesResponse{}, httpx.BadRequestError{Msg: "request is required"}
	}
	res, err := s.store.SaveReviewNotes(ctx, &store.SaveReviewNotesInput{
		ReviewID:       req.ReviewID,
		Revision:       req.Revision,
		Title:          req.Title,
		DesignDocMD:    req.DesignDocMD,
		SummaryMD:      req.SummaryMD,
		StepSummaryMD:  req.StepSummaryMD,
		Tests:          req.Tests,
		Diagram:        req.Diagram,
		DiagramMermaid: req.DiagramMermaid,
		SourceAgent:    req.SourceAgent,
	})
	if err != nil {
		return api.SaveReviewNotesResponse{}, err
	}
	s.hub.noteAgentActivity(res.ID)
	s.publishReviewLifecycleEvent(ctx, &api.ReviewEvent{
		Event:    "revision.ready",
		ReviewID: res.ID,
		Revision: res.Revision,
		Status:   res.Status,
	}, "", reviewBusOpts{
		affectsProjects: true,
		activityAction:  "ready",
		activityDetail:  fmt.Sprintf("rev %d · %s", res.Revision, res.Status),
	})
	if !req.SkipAudit {
		s.triggerAutoAudit(res.ID, res.Revision) //nolint:contextcheck // background audit intentionally detaches from request context and uses service lifecycle context.
	}
	return api.SaveReviewNotesResponse{
		ReviewID: res.ID,
		Revision: res.Revision,
		Status:   res.Status,
		URL:      s.ReviewURL(res.ID),
	}, nil
}

func toMCPGetReviewResponse(reviewURL string, detail *store.ReviewDetail) api.MCPGetReviewResponse {
	files := make([]api.MCPReviewFileStats, 0, len(detail.Files))
	for i := range detail.Files {
		f := &detail.Files[i]
		hunks := []store.DiffHunk{}
		if f.ChangeType != store.FileChangeContext && f.OmittedReason == "" {
			hunks = store.ParseUnifiedDiffHunks(f.Path, f.UnifiedDiff)
		}
		files = append(files, api.MCPReviewFileStats{
			ID:            f.ID,
			Path:          f.Path,
			OldPath:       f.OldPath,
			ChangeType:    f.ChangeType,
			Language:      f.Language,
			AddedLines:    f.AddedLines,
			DeletedLines:  f.DeletedLines,
			OmittedReason: f.OmittedReason,
			Hunks:         hunks,
		})
	}
	return api.MCPGetReviewResponse{
		URL:       reviewURL,
		Review:    detail.Review,
		Revisions: detail.Revisions,
		Revision:  detail.Revision,
		Files:     files,
	}
}
