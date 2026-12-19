package reviewsvc

import (
	"cmp"
	"context"
	"errors"
	"fmt"
	"log/slog"
	"net/http"
	"path"
	"slices"
	"strconv"
	"strings"
	"time"

	"go.temporal.io/sdk/temporal"

	"github.com/rustatian/krakozhia/internal/api"
	"github.com/rustatian/krakozhia/internal/eventbus"
	"github.com/rustatian/krakozhia/internal/httpx"
	"github.com/rustatian/krakozhia/internal/reviewwf"
	"github.com/rustatian/krakozhia/internal/store"
)

func wrapTemporalUpdateErr(action string, err error) error {
	if appErr, ok := errors.AsType[*temporal.ApplicationError](err); ok && appErr.Type() == reviewwf.ErrTypeUpdateRejected {
		return fmt.Errorf("%w: %s", store.ErrConflict, appErr.Message())
	}
	return fmt.Errorf("%s: %w", action, err)
}

func (s *Service) auditWorkflowURL(workflowID, runID string) string {
	if s.auditWF == nil {
		return ""
	}
	return s.auditWF.WorkflowURL(workflowID, runID)
}

func (s *Service) auditDetailResponse(detail *store.ReviewAuditDetail) api.ReviewAuditDetailResponse {
	return api.ReviewAuditDetailResponse{
		WorkflowURL:       s.auditWorkflowURL(detail.Audit.WorkflowID, detail.Audit.WorkflowRunID),
		ReviewAuditDetail: *detail,
	}
}

type auditPublishOpts struct {
	detail        *store.ReviewAuditDetail
	detailLoaded  bool
	skipWorkspace bool
	activityText  string
}

func (s *Service) publishAuditEvent(ctx context.Context, event, reviewID string, revision int, auditID, auditStatus string, findingID int64, opts auditPublishOpts) {
	detail := opts.detail
	if !opts.detailLoaded && detail == nil && s.store != nil && reviewID != "" && auditID != "" && ctx != nil && s.hub.hasSubscribers(reviewID) {
		if fetched, err := s.store.GetReviewAudit(ctx, reviewID, auditID); err == nil {
			detail = &fetched
		}
	}
	s.hub.publish(&api.ReviewEvent{
		Event:       event,
		ReviewID:    reviewID,
		Revision:    revision,
		AuditID:     auditID,
		AuditStatus: auditStatus,
		FindingID:   findingID,
		AuditDetail: detail,
	})
	if opts.skipWorkspace || s.bus == nil {
		return
	}
	var act *eventbus.Activity
	var project string
	if opts.activityText != "" {
		act = &eventbus.Activity{
			Topic:  eventbus.TopicAudit,
			Action: cmp.Or(auditStatus, event),
			Detail: opts.activityText,
		}
		if ctx != nil {
			if summary := s.bestEffortReviewSummary(ctx, reviewID); summary != nil {
				project = summary.Project
				act.Title = summary.Title
			}
		}
	}
	s.publishBusEvent(eventbus.Event{
		Topic:    eventbus.TopicAudit,
		Action:   cmp.Or(auditStatus, event),
		Project:  project,
		TargetID: reviewID,
		Activity: act,
	})
}

// StartAudit creates a review audit in storage and starts its Temporal workflow execution.
func (s *Service) StartAudit(
	ctx context.Context,
	reviewID string,
	req *api.StartReviewAuditRequest,
) (api.ReviewAuditDetailResponse, error) {
	return s.startAudit(ctx, reviewID, req, false)
}

func (s *Service) startAudit(
	ctx context.Context,
	reviewID string,
	req *api.StartReviewAuditRequest,
	onlyIfFirst bool,
) (api.ReviewAuditDetailResponse, error) {
	if s.store == nil {
		return api.ReviewAuditDetailResponse{}, httpx.ServiceUnavailableError{Msg: "store unavailable"}
	}
	if s.auditWF == nil {
		return api.ReviewAuditDetailResponse{}, httpx.ServiceUnavailableError{Msg: "temporal audit workflow is not configured"}
	}
	if req == nil {
		req = &api.StartReviewAuditRequest{}
	}

	// Cancel any active audits on the same revision before launching a manual re-run.
	cancelledPrior := false
	if !onlyIfFirst {
		cancelledPrior = s.cancelActiveAuditsForReview(ctx, reviewID, 0, "superseded by new audit run")
	}
	publishCancelledWorkspace := func() {
		s.publishBusEvent(eventbus.Event{
			Topic:    eventbus.TopicAudit,
			Action:   store.AuditStatusCancelled,
			TargetID: reviewID,
		})
	}

	created, err := s.store.CreateReviewAudit(ctx, &store.CreateReviewAuditInput{
		ReviewID:               reviewID,
		Revision:               req.Revision,
		Mode:                   req.Mode,
		BaseRevision:           req.BaseRevision,
		Reviewers:              req.Reviewers,
		OnlyIfFirstForRevision: onlyIfFirst,
	})
	if err != nil {
		if cancelledPrior {
			publishCancelledWorkspace()
		}
		return api.ReviewAuditDetailResponse{}, err
	}
	if !created.Created {
		if cancelledPrior {
			publishCancelledWorkspace()
		}
		return api.ReviewAuditDetailResponse{}, nil
	}

	reviewers := make([]reviewwf.Reviewer, 0, len(created.Detail.Runs))
	for i := range created.Detail.Runs {
		reviewers = append(reviewers, reviewwf.Reviewer(created.Detail.Runs[i].Reviewer))
	}
	var priorSessions map[reviewwf.Reviewer]string
	if len(created.PriorSessions) > 0 {
		priorSessions = make(map[reviewwf.Reviewer]string, len(created.PriorSessions))
		for k, v := range created.PriorSessions {
			priorSessions[reviewwf.Reviewer(k)] = v
		}
	}

	wfID, runID, err := s.auditWF.StartAudit(ctx, created.Detail.Audit.WorkflowID, reviewwf.ReviewAuditInput{
		AuditID:       created.Detail.Audit.ID,
		ReviewID:      created.Detail.Audit.ReviewID,
		Revision:      created.Detail.Audit.Revision,
		Mode:          reviewwf.AuditMode(created.Detail.Audit.Mode),
		BaseRevision:  created.Detail.Audit.BaseRevision,
		Reviewers:     reviewers,
		PriorSessions: priorSessions,
	})
	if err != nil {
		cancelCtx, cancel := context.WithTimeout(context.WithoutCancel(ctx), 10*time.Second)
		defer cancel()
		if _, cancelErr := s.store.CancelReviewAudit(cancelCtx, created.Detail.Audit.ReviewID, created.Detail.Audit.ID, "failed to start workflow: "+err.Error()); cancelErr != nil {
			slog.Warn("cancel audit in store after temporal start failure", "audit_id", created.Detail.Audit.ID, "error", cancelErr)
		} else {
			cancelledPrior = true
		}
		if cancelledPrior {
			publishCancelledWorkspace()
		}
		return api.ReviewAuditDetailResponse{}, fmt.Errorf("start temporal audit workflow: %w", err)
	}

	if err := s.store.SetReviewAuditWorkflowRun(ctx, created.Detail.Audit.ID, wfID, runID); err != nil {
		slog.Warn("record temporal workflow run id", "audit_id", created.Detail.Audit.ID, "error", err)
	} else {
		created.Detail.Audit.WorkflowID = wfID
		created.Detail.Audit.WorkflowRunID = runID
	}

	s.publishAuditEvent(ctx, "audit.updated", created.Detail.Audit.ReviewID, created.Detail.Audit.Revision, created.Detail.Audit.ID, created.Detail.Audit.Status, 0, auditPublishOpts{
		detail:       &created.Detail,
		detailLoaded: true,
		activityText: fmt.Sprintf("audit rev %d · %s", created.Detail.Audit.Revision, created.Detail.Audit.Mode),
	})
	return s.auditDetailResponse(&created.Detail), nil
}

func (s *Service) triggerRev1AutoAudit(reviewID string) {
	if s.auditWF == nil || s.store == nil {
		return
	}
	s.startBackground(func(bgCtx context.Context) {
		runCtx, cancel := context.WithTimeout(bgCtx, 15*time.Second)
		defer cancel()
		_, err := s.startAudit(runCtx, reviewID, &api.StartReviewAuditRequest{
			Revision: 1,
			Mode:     store.AuditModeFull,
		}, true)
		if err != nil && !errors.Is(err, store.ErrConflict) {
			slog.Warn("auto-start rev 1 review audit failed", "review_id", reviewID, "error", err)
		}
	})
}

func (s *Service) cancelActiveAuditsForReview(ctx context.Context, reviewID string, beforeRevision int, reason string) bool {
	if s.store == nil {
		return false
	}
	cancelled, err := s.store.CancelActiveReviewAudits(ctx, reviewID, beforeRevision, reason)
	if err != nil {
		slog.Warn("cancel active review audits in store", "review_id", reviewID, "error", err)
		return false
	}
	var toCancel []store.ReviewAudit
	for i := range cancelled {
		a := &cancelled[i]
		s.publishAuditEvent(ctx, "audit.updated", a.ReviewID, a.Revision, a.ID, a.Status, 0, auditPublishOpts{skipWorkspace: true})
		if s.auditWF != nil && a.WorkflowID != "" {
			toCancel = append(toCancel, *a)
		}
	}
	if len(toCancel) > 0 {
		// Detached from the HTTP request context so status updates return immediately; cancelled via Service.Close.
		s.startBackground(func(bgCtx context.Context) { //nolint:contextcheck // uses Service lifecycle bgCtx intentionally
			for i := range toCancel {
				a := &toCancel[i]
				cancelCtx, cancel := context.WithTimeout(bgCtx, 10*time.Second)
				if err := s.auditWF.CancelAudit(cancelCtx, a.WorkflowID, a.WorkflowRunID); err != nil {
					slog.Warn("cancel temporal audit workflow", "audit_id", a.ID, "workflow_id", a.WorkflowID, "error", err)
				}
				cancel()
			}
		})
	}
	return len(cancelled) > 0
}

func (s *Service) completeActiveAuditsForReview(ctx context.Context, reviewID, reason string) {
	if s.store == nil {
		return
	}
	completed, err := s.store.CompleteActiveReviewAudits(ctx, reviewID)
	if err != nil {
		slog.Warn("complete active review audits in store", "review_id", reviewID, "error", err)
		return
	}
	var toComplete []store.ReviewAudit
	for i := range completed {
		a := &completed[i]
		s.publishAuditEvent(ctx, "audit.updated", a.ReviewID, a.Revision, a.ID, a.Status, 0, auditPublishOpts{skipWorkspace: true})
		if s.auditWF != nil && a.WorkflowID != "" {
			toComplete = append(toComplete, *a)
		}
	}
	if len(toComplete) == 0 {
		return
	}
	// Detached from the HTTP request context so approval returns immediately; cancelled via Service.Close.
	s.startBackground(func(bgCtx context.Context) { //nolint:contextcheck // uses Service lifecycle bgCtx intentionally
		for i := range toComplete {
			a := &toComplete[i]
			sigCtx, cancel := context.WithTimeout(bgCtx, 5*time.Second)
			if sigErr := s.auditWF.SignalComplete(sigCtx, a.WorkflowID, a.WorkflowRunID, reason); sigErr != nil {
				slog.Warn("signal temporal audit complete", "audit_id", a.ID, "workflow_id", a.WorkflowID, "reason", reason, "error", sigErr)
			}
			cancel()
		}
	})
}

func (s *Service) handleStartReviewAudit(w http.ResponseWriter, r *http.Request) {
	reviewID := strings.TrimSpace(r.PathValue("id"))
	var req api.StartReviewAuditRequest
	if err := httpx.DecodeOptionalJSON(w, r, &req); err != nil {
		httpx.WriteError(w, err)
		return
	}
	res, err := s.StartAudit(r.Context(), reviewID, &req)
	if err != nil {
		httpx.WriteError(w, err)
		return
	}
	httpx.WriteJSON(w, http.StatusOK, res)
}

// ListAudits returns all audit summaries and the newest audit detail for a review.
func (s *Service) ListAudits(ctx context.Context, reviewID string) (api.ListReviewAuditsResponse, error) {
	audits, err := s.store.ListReviewAudits(ctx, reviewID)
	if err != nil {
		return api.ListReviewAuditsResponse{}, err
	}
	latest, err := s.store.GetLatestReviewAudit(ctx, reviewID, 0)
	if err != nil {
		return api.ListReviewAuditsResponse{}, err
	}
	var latestResp *api.ReviewAuditDetailResponse
	if latest != nil {
		resp := s.auditDetailResponse(latest)
		latestResp = &resp
	}
	return api.ListReviewAuditsResponse{
		Audits:      audits,
		LatestAudit: latestResp,
	}, nil
}

// GetAudit loads one review audit detail including runs and findings.
func (s *Service) GetAudit(ctx context.Context, reviewID, auditID string) (api.ReviewAuditDetailResponse, error) {
	detail, err := s.store.GetReviewAudit(ctx, reviewID, auditID)
	if err != nil {
		return api.ReviewAuditDetailResponse{}, err
	}
	return s.auditDetailResponse(&detail), nil
}

// GetAuditPrompts returns the saved reviewer prompts and injected contexts for one audit.
func (s *Service) GetAuditPrompts(ctx context.Context, reviewID, auditID string) ([]store.ReviewAuditRunPrompt, error) {
	return s.store.ListReviewAuditRunPrompts(ctx, reviewID, auditID)
}

func (s *Service) handleListReviewAudits(w http.ResponseWriter, r *http.Request) {
	reviewID := strings.TrimSpace(r.PathValue("id"))
	resp, err := s.ListAudits(r.Context(), reviewID)
	if err != nil {
		httpx.WriteError(w, err)
		return
	}
	httpx.WriteJSON(w, http.StatusOK, resp)
}

func (s *Service) handleGetReviewAudit(w http.ResponseWriter, r *http.Request) {
	reviewID := strings.TrimSpace(r.PathValue("id"))
	auditID := strings.TrimSpace(r.PathValue("auditID"))
	resp, err := s.GetAudit(r.Context(), reviewID, auditID)
	if err != nil {
		httpx.WriteError(w, err)
		return
	}
	httpx.WriteJSON(w, http.StatusOK, resp)
}

func collectReviewLanguages(files []store.ReviewFile) []string {
	var langs []string
	addToken := func(raw string) {
		norm, err := store.NormalizeLearningLanguage(raw)
		if err != nil {
			return
		}
		langs = append(langs, norm)
	}
	for i := range files {
		f := &files[i]
		if f.Language != "" {
			addToken(f.Language)
			continue
		}
		base := strings.ToLower(path.Base(f.Path))
		if base == "dockerfile" || strings.HasPrefix(base, "dockerfile.") {
			addToken("docker")
			continue
		}
		if ext := strings.TrimPrefix(strings.ToLower(path.Ext(base)), "."); ext != "" {
			addToken(ext)
		}
	}
	slices.Sort(langs)
	return slices.Compact(langs)
}

func (s *Service) loadDesignDoc(ctx context.Context, designDocID string) (*store.Document, error) {
	if strings.TrimSpace(designDocID) == "" {
		return nil, nil
	}
	doc, err := s.store.GetDocument(ctx, designDocID, 0)
	if errors.Is(err, store.ErrNotFound) {
		return nil, nil
	}
	if err != nil {
		return nil, err
	}
	return &doc, nil
}

func (s *Service) buildReviewDetailResponse(ctx context.Context, r *http.Request, reviewID string, detail store.ReviewDetail) api.ReviewDetailResponse {
	var auditWFURL string
	if detail.LatestAudit != nil {
		auditWFURL = s.auditWorkflowURL(detail.LatestAudit.Audit.WorkflowID, detail.LatestAudit.Audit.WorkflowRunID)
	}
	return api.ReviewDetailResponse{
		URL:              s.reviewURL(ctx, r, reviewID),
		AuditWorkflowURL: auditWFURL,
		ReviewDetail:     detail,
	}
}

// GetAuditContext bundles review snapshots, instructions, learnings, and prior triage for audit workers.
func (s *Service) GetAuditContext(ctx context.Context, reviewID string, revision, baseRevision int) (api.ReviewAuditContextResponse, error) {
	return s.getAuditContext(ctx, nil, reviewID, revision, baseRevision)
}

func (s *Service) getAuditContext(ctx context.Context, r *http.Request, reviewID string, revision, baseRevision int) (api.ReviewAuditContextResponse, error) {
	if s.store == nil {
		return api.ReviewAuditContextResponse{}, httpx.ServiceUnavailableError{Msg: "store unavailable"}
	}
	if revision < 0 || baseRevision < 0 {
		return api.ReviewAuditContextResponse{}, httpx.BadRequestError{Msg: "revision and base_revision must be non-negative integers"}
	}
	detail, err := s.store.GetReview(ctx, reviewID, revision)
	if err != nil {
		return api.ReviewAuditContextResponse{}, err
	}

	resp := api.ReviewAuditContextResponse{
		ReviewDetail: s.buildReviewDetailResponse(ctx, r, detail.Review.ID, detail),
		Learnings:    []store.Learning{},
	}

	if baseRevision > 0 && baseRevision != detail.Revision.Revision {
		if baseDetail, baseErr := s.store.GetReview(ctx, reviewID, baseRevision); baseErr == nil {
			baseResp := s.buildReviewDetailResponse(ctx, r, baseDetail.Review.ID, baseDetail)
			resp.BaseDetail = &baseResp
		} else if !errors.Is(baseErr, store.ErrNotFound) {
			return api.ReviewAuditContextResponse{}, baseErr
		}
		if priorAudit, priorErr := s.store.GetLatestReviewAudit(ctx, reviewID, baseRevision); priorErr == nil && priorAudit != nil {
			resp.PriorAudit = priorAudit
		} else if priorErr != nil && !errors.Is(priorErr, store.ErrNotFound) {
			return api.ReviewAuditContextResponse{}, priorErr
		}
	}

	designDoc, docErr := s.loadDesignDoc(ctx, detail.Review.DesignDocID)
	if docErr != nil {
		return api.ReviewAuditContextResponse{}, docErr
	}
	resp.DesignDoc = designDoc

	if gi, giErr := s.store.GetGlobalInstructions(ctx, 0); giErr == nil {
		resp.GlobalInstructions = &gi
	} else if !errors.Is(giErr, store.ErrNotFound) {
		return api.ReviewAuditContextResponse{}, giErr
	}

	langs := collectReviewLanguages(detail.Files)
	filter := store.LearningFilter{
		Status:         store.LearningStatusActive,
		Project:        detail.Review.Project,
		IncludeGeneral: true,
		Limit:          200,
	}
	if len(langs) > 0 {
		filter.Languages = langs
		filter.IncludeLanguageAgnostic = true
	} else {
		filter.LanguageAgnosticOnly = true
	}
	learnings, err := s.store.ListLearnings(ctx, filter)
	if err != nil {
		return api.ReviewAuditContextResponse{}, err
	}
	if learnings != nil {
		resp.Learnings = learnings
	}

	return resp, nil
}

func (s *Service) handleGetReviewAuditContext(w http.ResponseWriter, r *http.Request) {
	reviewID := strings.TrimSpace(r.PathValue("id"))
	revision, err := httpx.ParseNonNegativeIntQuery(r, "revision")
	if err != nil {
		httpx.WriteError(w, err)
		return
	}
	baseRevision, err := httpx.ParseNonNegativeIntQuery(r, "base_revision")
	if err != nil {
		httpx.WriteError(w, err)
		return
	}
	resp, err := s.getAuditContext(r.Context(), r, reviewID, revision, baseRevision)
	if err != nil {
		httpx.WriteError(w, err)
		return
	}
	httpx.WriteJSON(w, http.StatusOK, resp)
}

// CancelAudit cancels a review audit in storage and schedules cancellation of its Temporal workflow.
func (s *Service) CancelAudit(ctx context.Context, reviewID, auditID, reason string) (store.ReviewAuditDetail, error) {
	detail, err := s.store.CancelReviewAudit(ctx, reviewID, auditID, cmp.Or(strings.TrimSpace(reason), "cancelled by user"))
	if err != nil {
		return store.ReviewAuditDetail{}, err
	}
	if s.auditWF != nil && detail.Audit.WorkflowID != "" {
		wfID, runID, audID := detail.Audit.WorkflowID, detail.Audit.WorkflowRunID, detail.Audit.ID
		s.startBackground(func(bgCtx context.Context) { //nolint:contextcheck // background Temporal cancel intentionally uses service lifecycle context instead of request context.
			cancelCtx, cancel := context.WithTimeout(bgCtx, 10*time.Second)
			defer cancel()
			if cErr := s.auditWF.CancelAudit(cancelCtx, wfID, runID); cErr != nil {
				slog.Warn("cancel temporal workflow", "audit_id", audID, "error", cErr)
			}
		})
	}
	s.publishAuditEvent(ctx, "audit.updated", detail.Audit.ReviewID, detail.Audit.Revision, detail.Audit.ID, detail.Audit.Status, 0, auditPublishOpts{
		detail:       &detail,
		detailLoaded: true,
		activityText: fmt.Sprintf("audit rev %d · cancelled", detail.Audit.Revision),
	})
	return detail, nil
}

func (s *Service) handleCancelReviewAudit(w http.ResponseWriter, r *http.Request) {
	reviewID := strings.TrimSpace(r.PathValue("id"))
	auditID := strings.TrimSpace(r.PathValue("auditID"))
	var req api.CancelReviewAuditRequest
	if err := httpx.DecodeOptionalJSON(w, r, &req); err != nil {
		httpx.WriteError(w, err)
		return
	}
	detail, err := s.CancelAudit(r.Context(), reviewID, auditID, req.Reason)
	if err != nil {
		httpx.WriteError(w, err)
		return
	}
	httpx.WriteJSON(w, http.StatusOK, s.auditDetailResponse(&detail))
}

// UpdateAuditRunStatus records reviewer progress/prompts and broadcasts an audit.updated event.
func (s *Service) UpdateAuditRunStatus(ctx context.Context, in *store.UpdateReviewAuditRunInput) (store.ReviewAuditRun, error) {
	run, err := s.store.UpdateReviewAuditRunStatus(ctx, in)
	if err != nil {
		return store.ReviewAuditRun{}, err
	}
	s.publishAuditEvent(ctx, "audit.updated", in.ReviewID, 0, in.AuditID, run.Status, 0, auditPublishOpts{})
	return run, nil
}

// CompleteAuditRun stores one reviewer's finished summary and findings and broadcasts audit.updated.
func (s *Service) CompleteAuditRun(ctx context.Context, in *store.CompleteReviewAuditRunInput) (api.ReviewAuditDetailResponse, error) {
	detail, err := s.store.CompleteReviewAuditRun(ctx, in)
	if err != nil {
		return api.ReviewAuditDetailResponse{}, err
	}
	s.publishAuditEvent(ctx, "audit.updated", detail.Audit.ReviewID, detail.Audit.Revision, detail.Audit.ID, detail.Audit.Status, 0, auditPublishOpts{
		detail:       &detail,
		detailLoaded: true,
	})
	return s.auditDetailResponse(&detail), nil
}

// FailAuditRun marks a reviewer run as failed without aborting sibling reviewers.
func (s *Service) FailAuditRun(ctx context.Context, reviewID, auditID, reviewer, sessionID, errMsg string) (api.ReviewAuditDetailResponse, error) {
	detail, err := s.store.FailReviewAuditRun(ctx, reviewID, auditID, reviewer, sessionID, errMsg)
	if err != nil {
		return api.ReviewAuditDetailResponse{}, err
	}
	s.publishAuditEvent(ctx, "audit.updated", detail.Audit.ReviewID, detail.Audit.Revision, detail.Audit.ID, detail.Audit.Status, 0, auditPublishOpts{
		detail:       &detail,
		detailLoaded: true,
		activityText: fmt.Sprintf("audit rev %d · %s failed", detail.Audit.Revision, reviewer),
	})
	return s.auditDetailResponse(&detail), nil
}

// FinalizeAudit reconciles audit pass outcomes and wakes waiting main agents when ready for triage.
func (s *Service) FinalizeAudit(ctx context.Context, in *store.FinalizeReviewAuditInput) (api.ReviewAuditDetailResponse, error) {
	detail, err := s.store.FinalizeReviewAuditPassWithFailures(ctx, in)
	if err != nil {
		return api.ReviewAuditDetailResponse{}, err
	}
	var actText string
	switch detail.Audit.Status {
	case store.AuditStatusAwaitingTriage, store.AuditStatusCompleted, store.AuditStatusFailed:
		actText = fmt.Sprintf("audit rev %d · %s", detail.Audit.Revision, detail.Audit.Status)
	}
	s.publishAuditEvent(ctx, "audit.updated", detail.Audit.ReviewID, detail.Audit.Revision, detail.Audit.ID, detail.Audit.Status, 0, auditPublishOpts{
		detail:       &detail,
		detailLoaded: true,
		activityText: actText,
	})
	if detail.Audit.Status == store.AuditStatusAwaitingTriage {
		s.publishAuditEvent(ctx, "agent_review.ready_for_triage", detail.Audit.ReviewID, detail.Audit.Revision, detail.Audit.ID, detail.Audit.Status, 0, auditPublishOpts{
			detail:        &detail,
			detailLoaded:  true,
			skipWorkspace: true,
		})
	}
	return s.auditDetailResponse(&detail), nil
}

func (s *Service) handleUpdateReviewAuditRunStatus(w http.ResponseWriter, r *http.Request) {
	reviewID := strings.TrimSpace(r.PathValue("id"))
	auditID := strings.TrimSpace(r.PathValue("auditID"))
	reviewer := strings.TrimSpace(r.PathValue("reviewer"))
	var req api.UpdateReviewAuditRunRequest
	if err := httpx.DecodeJSON(w, r, &req); err != nil {
		httpx.WriteError(w, err)
		return
	}
	run, err := s.UpdateAuditRunStatus(r.Context(), &store.UpdateReviewAuditRunInput{
		ReviewID:        reviewID,
		AuditID:         auditID,
		Reviewer:        reviewer,
		Status:          req.Status,
		StageMessage:    req.StageMessage,
		SessionID:       req.SessionID,
		ErrorMessage:    req.ErrorMessage,
		PromptMD:        req.PromptMD,
		InjectedContext: req.InjectedContext,
	})
	if err != nil {
		httpx.WriteError(w, err)
		return
	}
	httpx.WriteJSON(w, http.StatusOK, run)
}

func (s *Service) handleCompleteReviewAuditRun(w http.ResponseWriter, r *http.Request) {
	reviewID := strings.TrimSpace(r.PathValue("id"))
	auditID := strings.TrimSpace(r.PathValue("auditID"))
	reviewer := strings.TrimSpace(r.PathValue("reviewer"))
	var req api.CompleteReviewAuditRunRequest
	if err := httpx.DecodeJSON(w, r, &req); err != nil {
		httpx.WriteError(w, err)
		return
	}
	resp, err := s.CompleteAuditRun(r.Context(), &store.CompleteReviewAuditRunInput{
		ReviewID:  reviewID,
		AuditID:   auditID,
		Reviewer:  reviewer,
		SessionID: req.SessionID,
		SummaryMD: req.SummaryMD,
		Findings:  req.Findings,
	})
	if err != nil {
		httpx.WriteError(w, err)
		return
	}
	httpx.WriteJSON(w, http.StatusOK, resp)
}

func (s *Service) handleFailReviewAuditRun(w http.ResponseWriter, r *http.Request) {
	reviewID := strings.TrimSpace(r.PathValue("id"))
	auditID := strings.TrimSpace(r.PathValue("auditID"))
	reviewer := strings.TrimSpace(r.PathValue("reviewer"))
	var req api.FailReviewAuditRunRequest
	if err := httpx.DecodeJSON(w, r, &req); err != nil {
		httpx.WriteError(w, err)
		return
	}
	resp, err := s.FailAuditRun(r.Context(), reviewID, auditID, reviewer, req.SessionID, req.ErrorMessage)
	if err != nil {
		httpx.WriteError(w, err)
		return
	}
	httpx.WriteJSON(w, http.StatusOK, resp)
}

func (s *Service) handleFinalizeReviewAudit(w http.ResponseWriter, r *http.Request) {
	reviewID := strings.TrimSpace(r.PathValue("id"))
	auditID := strings.TrimSpace(r.PathValue("auditID"))
	var req api.FinalizeReviewAuditRequest
	if err := httpx.DecodeOptionalJSON(w, r, &req); err != nil {
		httpx.WriteError(w, err)
		return
	}
	resp, err := s.FinalizeAudit(r.Context(), &store.FinalizeReviewAuditInput{
		ReviewID:        reviewID,
		AuditID:         auditID,
		FailedReviewers: req.FailedReviewers,
		RebuttalFailure: req.RebuttalFailure,
	})
	if err != nil {
		httpx.WriteError(w, err)
		return
	}
	httpx.WriteJSON(w, http.StatusOK, resp)
}

// RetryAuditRun resets a failed reviewer run and requests Temporal retry execution.
func (s *Service) RetryAuditRun(ctx context.Context, reviewID, auditID, reviewer string) (store.ReviewAuditDetail, error) {
	if s.auditWF == nil {
		return store.ReviewAuditDetail{}, httpx.ServiceUnavailableError{Msg: "temporal audit workflow is not configured"}
	}
	resetRes, err := s.store.ResetReviewAuditRunForRetry(ctx, reviewID, auditID, reviewer)
	if err != nil {
		return store.ReviewAuditDetail{}, err
	}
	detail := resetRes.Detail
	if err := s.auditWF.RequestRetryReviewer(ctx, detail.Audit.WorkflowID, detail.Audit.WorkflowRunID, reviewwf.Reviewer(reviewer)); err != nil {
		revertCtx, cancel := context.WithTimeout(context.WithoutCancel(ctx), 10*time.Second)
		defer cancel()
		if revErr := s.store.RevertReviewAuditRunRetry(revertCtx, reviewID, auditID, reviewer, resetRes.PreviousAuditStatus, resetRes.PreviousRunError); revErr != nil {
			slog.Warn("revert reviewer retry state after temporal update failure", "audit_id", auditID, "reviewer", reviewer, "error", revErr)
		}
		return store.ReviewAuditDetail{}, wrapTemporalUpdateErr("request temporal retry_reviewer", err)
	}
	s.publishAuditEvent(ctx, "audit.updated", detail.Audit.ReviewID, detail.Audit.Revision, detail.Audit.ID, detail.Audit.Status, 0, auditPublishOpts{
		detail:       &detail,
		detailLoaded: true,
	})
	return detail, nil
}

func (s *Service) handleRetryReviewAuditRun(w http.ResponseWriter, r *http.Request) {
	reviewID := strings.TrimSpace(r.PathValue("id"))
	auditID := strings.TrimSpace(r.PathValue("auditID"))
	reviewer := strings.TrimSpace(r.PathValue("reviewer"))
	detail, err := s.RetryAuditRun(r.Context(), reviewID, auditID, reviewer)
	if err != nil {
		httpx.WriteError(w, err)
		return
	}
	httpx.WriteJSON(w, http.StatusOK, s.auditDetailResponse(&detail))
}

// AskFinding posts a human follow-up question on an audit finding and dispatches a Temporal reviewer followup.
func (s *Service) AskFinding(ctx context.Context, reviewID, auditID string, findingID int64, bodyMD string) (store.ReviewAuditDetail, error) {
	if s.auditWF == nil {
		return store.ReviewAuditDetail{}, httpx.ServiceUnavailableError{Msg: "temporal audit workflow is not configured"}
	}
	res, err := s.store.ChallengeReviewFinding(ctx, &store.ChallengeReviewFindingInput{
		ReviewID:  reviewID,
		AuditID:   auditID,
		FindingID: findingID,
		Author:    store.FindingMessageAuthorHuman,
		BodyMD:    bodyMD,
	})
	if err != nil {
		return store.ReviewAuditDetail{}, err
	}
	if err := s.auditWF.RequestFollowup(ctx, res.Audit.WorkflowID, res.Audit.WorkflowRunID, reviewwf.FollowupRequest{
		FindingID: res.Finding.ID,
		Reviewer:  reviewwf.Reviewer(res.Finding.Reviewer),
		Author:    reviewwf.FollowupAuthorHuman,
		MessageID: res.Message.ID,
		SessionID: res.SessionID,
	}); err != nil {
		revertCtx, cancel := context.WithTimeout(context.WithoutCancel(ctx), 10*time.Second)
		defer cancel()
		if revErr := s.store.RevertReviewFindingChallenge(revertCtx, res.Audit.ReviewID, res.Audit.ID, res.Finding.ID, res.Message.ID, store.FindingMessageAuthorHuman, res.PreviousAuditError); revErr != nil {
			slog.Warn("revert human question after temporal update failure", "audit_id", res.Audit.ID, "finding_id", res.Finding.ID, "error", revErr)
		}
		return store.ReviewAuditDetail{}, wrapTemporalUpdateErr("request temporal followup", err)
	}
	detail, err := s.store.GetReviewAudit(ctx, reviewID, res.Audit.ID)
	if err != nil {
		s.publishAuditEvent(ctx, "audit.updated", res.Audit.ReviewID, res.Audit.Revision, res.Audit.ID, res.Audit.Status, res.Finding.ID, auditPublishOpts{
			detailLoaded: true,
		})
		return store.ReviewAuditDetail{}, err
	}
	s.publishAuditEvent(ctx, "audit.updated", res.Audit.ReviewID, res.Audit.Revision, res.Audit.ID, res.Audit.Status, res.Finding.ID, auditPublishOpts{
		detail:       &detail,
		detailLoaded: true,
	})
	return detail, nil
}

func (s *Service) handleAskReviewFinding(w http.ResponseWriter, r *http.Request) {
	reviewID := strings.TrimSpace(r.PathValue("id"))
	auditID := strings.TrimSpace(r.PathValue("auditID"))
	findingID, err := strconv.ParseInt(strings.TrimSpace(r.PathValue("findingID")), 10, 64)
	if err != nil || findingID <= 0 {
		httpx.WriteError(w, httpx.BadRequestError{Msg: "valid findingID is required"})
		return
	}
	var req api.AskReviewFindingRequest
	if err := httpx.DecodeJSON(w, r, &req); err != nil {
		httpx.WriteError(w, err)
		return
	}
	detail, err := s.AskFinding(r.Context(), reviewID, auditID, findingID, req.BodyMD)
	if err != nil {
		httpx.WriteError(w, err)
		return
	}
	httpx.WriteJSON(w, http.StatusOK, s.auditDetailResponse(&detail))
}

// ReplyFinding records a reviewer response to a main-agent rebuttal or human follow-up question.
func (s *Service) ReplyFinding(ctx context.Context, in *store.RecordReviewFindingReplyInput) (api.ReviewAuditDetailResponse, error) {
	detail, err := s.store.RecordReviewFindingReply(ctx, in)
	if err != nil {
		return api.ReviewAuditDetailResponse{}, err
	}
	s.publishAuditEvent(ctx, "audit.updated", detail.Audit.ReviewID, detail.Audit.Revision, detail.Audit.ID, detail.Audit.Status, in.FindingID, auditPublishOpts{
		detail:       &detail,
		detailLoaded: true,
	})
	if detail.Audit.Status == store.AuditStatusAwaitingTriage {
		s.publishAuditEvent(ctx, "agent_review.ready_for_triage", detail.Audit.ReviewID, detail.Audit.Revision, detail.Audit.ID, detail.Audit.Status, in.FindingID, auditPublishOpts{
			detail:        &detail,
			detailLoaded:  true,
			skipWorkspace: true,
		})
	}
	return s.auditDetailResponse(&detail), nil
}

func (s *Service) handleReplyReviewFinding(w http.ResponseWriter, r *http.Request) {
	reviewID := strings.TrimSpace(r.PathValue("id"))
	auditID := strings.TrimSpace(r.PathValue("auditID"))
	findingID, err := strconv.ParseInt(strings.TrimSpace(r.PathValue("findingID")), 10, 64)
	if err != nil || findingID <= 0 {
		httpx.WriteError(w, httpx.BadRequestError{Msg: "valid findingID is required"})
		return
	}
	var req api.ReplyReviewFindingRequest
	if err := httpx.DecodeJSON(w, r, &req); err != nil {
		httpx.WriteError(w, err)
		return
	}
	resp, err := s.ReplyFinding(r.Context(), &store.RecordReviewFindingReplyInput{
		ReviewID:          reviewID,
		AuditID:           auditID,
		FindingID:         findingID,
		ReplyToMessageID:  req.ReplyToMessageID,
		Reviewer:          req.Reviewer,
		SessionID:         req.SessionID,
		Stance:            req.Stance,
		BodyMD:            req.BodyMD,
		UpdatedSeverity:   req.UpdatedSeverity,
		UpdatedLikelihood: req.UpdatedLikelihood,
		References:        req.References,
	})
	if err != nil {
		httpx.WriteError(w, err)
		return
	}
	httpx.WriteJSON(w, http.StatusOK, resp)
}

// SetFindingDecision persists one primary finding's fix-queue decision and notifies SSE watchers.
func (s *Service) SetFindingDecision(ctx context.Context, reviewID, auditID string, findingID int64, decision string) (store.ReviewAuditDetail, error) {
	detail, err := s.store.SetReviewFindingHumanDecision(ctx, &store.SetReviewFindingDecisionInput{
		ReviewID:  reviewID,
		AuditID:   auditID,
		FindingID: findingID,
		Decision:  decision,
	})
	if err != nil {
		return store.ReviewAuditDetail{}, err
	}
	s.publishAuditEvent(ctx, "audit.updated", detail.Audit.ReviewID, detail.Audit.Revision, detail.Audit.ID, detail.Audit.Status, findingID, auditPublishOpts{
		detail:       &detail,
		detailLoaded: true,
	})
	return detail, nil
}

// StageConfirmedFindings marks all confirmed primary findings as approved in the fix queue.
func (s *Service) StageConfirmedFindings(ctx context.Context, reviewID, auditID string) (store.ReviewAuditDetail, error) {
	detail, err := s.store.StageConfirmedReviewFindings(ctx, reviewID, auditID)
	if err != nil {
		return store.ReviewAuditDetail{}, err
	}
	s.publishAuditEvent(ctx, "audit.updated", detail.Audit.ReviewID, detail.Audit.Revision, detail.Audit.ID, detail.Audit.Status, 0, auditPublishOpts{
		detail:       &detail,
		detailLoaded: true,
	})
	return detail, nil
}

func (s *Service) finalizeReviewFixPlanEffects(ctx context.Context, detail *store.ReviewAuditDetail) {
	var actText string
	if detail.Audit.Status == store.AuditStatusFixesApproved || detail.Audit.Status == store.AuditStatusCompleted {
		actText = fmt.Sprintf("audit rev %d · %s", detail.Audit.Revision, detail.Audit.Status)
	}
	s.publishAuditEvent(ctx, "audit.updated", detail.Audit.ReviewID, detail.Audit.Revision, detail.Audit.ID, detail.Audit.Status, 0, auditPublishOpts{
		detail:       detail,
		detailLoaded: true,
		activityText: actText,
	})
	switch detail.Audit.Status {
	case store.AuditStatusFixesApproved:
		s.publishAuditEvent(ctx, "findings.fix_approved", detail.Audit.ReviewID, detail.Audit.Revision, detail.Audit.ID, detail.Audit.Status, 0, auditPublishOpts{
			detail:        detail,
			detailLoaded:  true,
			skipWorkspace: true,
		})
	case store.AuditStatusCompleted:
		if s.auditWF != nil && detail.Audit.WorkflowID != "" {
			wfID, runID, audID := detail.Audit.WorkflowID, detail.Audit.WorkflowRunID, detail.Audit.ID
			s.startBackground(func(bgCtx context.Context) { //nolint:contextcheck // background Temporal completion signal intentionally uses service lifecycle context instead of request context.
				sigCtx, cancel := context.WithTimeout(bgCtx, 5*time.Second)
				defer cancel()
				if sigErr := s.auditWF.SignalComplete(sigCtx, wfID, runID, "no_fixes_needed"); sigErr != nil {
					slog.Warn("signal temporal audit complete", "audit_id", audID, "workflow_id", wfID, "reason", "no_fixes_needed", "error", sigErr)
				}
			})
		}
	}
}

// SubmitFixPlan commits the human's approved findings plan and notifies the coding agent or Temporal workflow.
func (s *Service) SubmitFixPlan(ctx context.Context, reviewID, auditID string, approvedIDs []int64, useQueued bool) (store.ReviewAuditDetail, error) {
	var (
		detail store.ReviewAuditDetail
		err    error
	)
	if useQueued {
		detail, err = s.store.SubmitQueuedReviewFixPlan(ctx, reviewID, auditID)
	} else {
		detail, err = s.store.SubmitReviewFixPlan(ctx, &store.SubmitReviewFixPlanInput{
			ReviewID:           reviewID,
			AuditID:            auditID,
			ApprovedFindingIDs: approvedIDs,
		})
	}
	if err != nil {
		return store.ReviewAuditDetail{}, err
	}
	s.finalizeReviewFixPlanEffects(ctx, &detail)
	return detail, nil
}

func (s *Service) handleSetReviewFindingDecision(w http.ResponseWriter, r *http.Request) {
	reviewID := strings.TrimSpace(r.PathValue("id"))
	auditID := strings.TrimSpace(r.PathValue("auditID"))
	findingID, err := strconv.ParseInt(strings.TrimSpace(r.PathValue("findingID")), 10, 64)
	if err != nil || findingID <= 0 {
		httpx.WriteError(w, httpx.BadRequestError{Msg: "valid findingID is required"})
		return
	}
	var req api.SetReviewFindingDecisionRequest
	if err := httpx.DecodeJSON(w, r, &req); err != nil {
		httpx.WriteError(w, err)
		return
	}
	detail, err := s.SetFindingDecision(r.Context(), reviewID, auditID, findingID, req.Decision)
	if err != nil {
		httpx.WriteError(w, err)
		return
	}
	httpx.WriteJSON(w, http.StatusOK, s.auditDetailResponse(&detail))
}

func (s *Service) handleSubmitReviewFixPlan(w http.ResponseWriter, r *http.Request) {
	reviewID := strings.TrimSpace(r.PathValue("id"))
	auditID := strings.TrimSpace(r.PathValue("auditID"))
	var req api.SubmitReviewFixPlanRequest
	if err := httpx.DecodeJSON(w, r, &req); err != nil {
		httpx.WriteError(w, err)
		return
	}
	detail, err := s.SubmitFixPlan(r.Context(), reviewID, auditID, req.ApprovedFindingIDs, false)
	if err != nil {
		httpx.WriteError(w, err)
		return
	}
	httpx.WriteJSON(w, http.StatusOK, s.auditDetailResponse(&detail))
}

func (s *Service) getReviewFindingsMCP(ctx context.Context, in *mcpGetReviewFindingsInput) (api.ReviewAuditDetailResponse, error) {
	if in == nil || strings.TrimSpace(in.ReviewID) == "" {
		return api.ReviewAuditDetailResponse{}, httpx.BadRequestError{Msg: "review_id is required"}
	}
	reviewID := strings.TrimSpace(in.ReviewID)
	if aid := strings.TrimSpace(in.AuditID); aid != "" {
		detail, err := s.store.GetReviewAudit(ctx, reviewID, aid)
		if err != nil {
			return api.ReviewAuditDetailResponse{}, err
		}
		return s.auditDetailResponse(&detail), nil
	}
	latest, err := s.store.GetLatestReviewAudit(ctx, reviewID, in.Revision)
	if err != nil {
		return api.ReviewAuditDetailResponse{}, err
	}
	if latest == nil {
		return api.ReviewAuditDetailResponse{}, store.ErrNotFound
	}
	return s.auditDetailResponse(latest), nil
}

func (s *Service) challengeReviewFindingMCP(ctx context.Context, in *mcpChallengeReviewFindingInput) (mcpChallengeReviewFindingOutput, error) {
	if in == nil {
		return mcpChallengeReviewFindingOutput{}, httpx.BadRequestError{Msg: "challenge input is required"}
	}
	if s.auditWF == nil {
		return mcpChallengeReviewFindingOutput{}, httpx.ServiceUnavailableError{Msg: "temporal audit workflow is not configured"}
	}
	res, err := s.store.ChallengeReviewFinding(ctx, &store.ChallengeReviewFindingInput{
		ReviewID:   in.ReviewID,
		FindingID:  in.FindingID,
		Author:     store.FindingMessageAuthorMainAgent,
		BodyMD:     in.BodyMD,
		References: in.References,
	})
	if err != nil {
		return mcpChallengeReviewFindingOutput{}, err
	}
	if err := s.auditWF.RequestFollowup(ctx, res.Audit.WorkflowID, res.Audit.WorkflowRunID, reviewwf.FollowupRequest{
		FindingID: res.Finding.ID,
		Reviewer:  reviewwf.Reviewer(res.Finding.Reviewer),
		Author:    reviewwf.FollowupAuthorMainAgent,
		MessageID: res.Message.ID,
		SessionID: res.SessionID,
	}); err != nil {
		revertCtx, cancel := context.WithTimeout(context.WithoutCancel(ctx), 10*time.Second)
		defer cancel()
		if revErr := s.store.RevertReviewFindingChallenge(revertCtx, res.Audit.ReviewID, res.Audit.ID, res.Finding.ID, res.Message.ID, store.FindingMessageAuthorMainAgent, res.PreviousAuditError); revErr != nil {
			slog.Warn("revert main agent challenge after temporal update failure", "audit_id", res.Audit.ID, "finding_id", res.Finding.ID, "error", revErr)
		}
		return mcpChallengeReviewFindingOutput{}, wrapTemporalUpdateErr("request temporal followup", err)
	}
	s.hub.noteAgentActivity(res.Audit.ReviewID)
	s.publishAuditEvent(ctx, "audit.updated", res.Audit.ReviewID, res.Audit.Revision, res.Audit.ID, res.Audit.Status, res.Finding.ID, auditPublishOpts{})
	return mcpChallengeReviewFindingOutput{
		Audit:   res.Audit,
		Finding: res.Finding,
		Message: res.Message,
	}, nil
}

func (s *Service) triageReviewFindingsMCP(ctx context.Context, in *mcpTriageReviewFindingsInput) (api.ReviewAuditDetailResponse, error) {
	if in == nil {
		return api.ReviewAuditDetailResponse{}, httpx.BadRequestError{Msg: "triage input is required"}
	}
	detail, err := s.store.TriageReviewFindings(ctx, &store.TriageReviewFindingsInput{
		ReviewID:  in.ReviewID,
		AuditID:   in.AuditID,
		SummaryMD: in.SummaryMD,
		Decisions: in.Decisions,
	})
	if err != nil {
		return api.ReviewAuditDetailResponse{}, err
	}
	s.hub.noteAgentActivity(detail.Audit.ReviewID)
	s.publishAuditEvent(ctx, "audit.updated", detail.Audit.ReviewID, detail.Audit.Revision, detail.Audit.ID, detail.Audit.Status, 0, auditPublishOpts{
		detail:       &detail,
		detailLoaded: true,
		activityText: fmt.Sprintf("audit rev %d · triaged", detail.Audit.Revision),
	})
	return s.auditDetailResponse(&detail), nil
}

func (s *Service) markFindingsFixedMCP(ctx context.Context, in *mcpMarkFindingsFixedInput) (api.ReviewAuditDetailResponse, error) {
	if in == nil {
		return api.ReviewAuditDetailResponse{}, httpx.BadRequestError{Msg: "mark_findings_fixed input is required"}
	}
	detail, err := s.store.MarkReviewFindingsFixed(ctx, in.ReviewID, in.FindingIDs, in.FixedInRevision)
	if err != nil {
		return api.ReviewAuditDetailResponse{}, err
	}
	s.hub.noteAgentActivity(detail.Audit.ReviewID)
	var fixedActText string
	if detail.Audit.Status == store.AuditStatusCompleted {
		fixedActText = fmt.Sprintf("audit rev %d · fixes verified", detail.Audit.Revision)
	}
	s.publishAuditEvent(ctx, "audit.updated", detail.Audit.ReviewID, detail.Audit.Revision, detail.Audit.ID, detail.Audit.Status, 0, auditPublishOpts{
		detail:       &detail,
		detailLoaded: true,
		activityText: fixedActText,
	})
	if detail.Audit.Status == store.AuditStatusCompleted && s.auditWF != nil && detail.Audit.WorkflowID != "" {
		sigCtx, cancel := context.WithTimeout(context.WithoutCancel(ctx), 5*time.Second)
		if sigErr := s.auditWF.SignalComplete(sigCtx, detail.Audit.WorkflowID, detail.Audit.WorkflowRunID, "fixes_verified"); sigErr != nil {
			slog.Warn("signal temporal audit complete", "audit_id", detail.Audit.ID, "workflow_id", detail.Audit.WorkflowID, "reason", "fixes_verified", "error", sigErr)
		}
		cancel()
	}
	return s.auditDetailResponse(&detail), nil
}
