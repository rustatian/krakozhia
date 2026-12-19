package reviewsvc

import (
	"cmp"
	"context"
	"errors"
	"fmt"
	"net/http"
	"slices"
	"strconv"
	"strings"

	"github.com/rustatian/krakozhia/internal/api"
	"github.com/rustatian/krakozhia/internal/eventbus"
	"github.com/rustatian/krakozhia/internal/githubsync"
	"github.com/rustatian/krakozhia/internal/httpx"
	"github.com/rustatian/krakozhia/internal/store"
)

// ReviewPagePayload bundles lightweight workbench review metadata and optional compare file summaries.
type ReviewPagePayload struct {
	URL              string
	AuditWorkflowURL string
	TemporalUIURL    string
	AgentOnline      bool
	Page             store.ReviewPageData
	CompareFilesMeta []store.ReviewFileMeta
}

// ReviewDetailPayload bundles full review detail with resolved design doc, compare metadata, and runtime status.
type ReviewDetailPayload struct {
	Detail           api.ReviewDetailResponse
	DesignDoc        *store.Document
	CompareFilesMeta []store.ReviewFileMeta
	TemporalUIURL    string
	AgentOnline      bool
}

// BuildCompareFilesMeta computes file change metadata between a base revision and a head revision.
func BuildCompareFilesMeta(baseFiles, headFiles []store.ReviewFileMeta) []store.ReviewFileMeta {
	baseByPath := make(map[string]store.ReviewFileMeta, len(baseFiles))
	for i := range baseFiles {
		baseByPath[baseFiles[i].Path] = baseFiles[i]
	}
	headByPath := make(map[string]store.ReviewFileMeta, len(headFiles))
	out := make([]store.ReviewFileMeta, 0, len(headFiles))
	for i := range headFiles {
		hf := headFiles[i]
		headByPath[hf.Path] = hf
		bf, existed := baseByPath[hf.Path]
		if !existed {
			hf.AddedLines = 0
			hf.DeletedLines = 0
			out = append(out, hf)
			continue
		}
		// When AfterSHA is missing in both revisions, treat the file as potentially changed so compare never drops edits.
		sameContent := bf.AfterSHA != "" && hf.AfterSHA != "" && bf.AfterSHA == hf.AfterSHA && bf.ChangeType == hf.ChangeType
		if sameContent {
			continue
		}
		switch {
		case bf.ChangeType == store.FileChangeDeleted && hf.ChangeType != store.FileChangeDeleted:
			hf.ChangeType = store.FileChangeAdded
		case bf.ChangeType != store.FileChangeDeleted && hf.ChangeType == store.FileChangeDeleted:
			hf.ChangeType = store.FileChangeDeleted
		default:
			hf.ChangeType = store.FileChangeModified
		}
		hf.AddedLines = 0
		hf.DeletedLines = 0
		out = append(out, hf)
	}
	for i := range baseFiles {
		bf := baseFiles[i]
		if _, exists := headByPath[bf.Path]; exists {
			continue
		}
		// File was changed in baseRev and reverted to base_sha in headRev.
		switch bf.ChangeType {
		case store.FileChangeAdded:
			bf.ChangeType = store.FileChangeDeleted
		case store.FileChangeDeleted:
			bf.ChangeType = store.FileChangeAdded
		default:
			bf.ChangeType = store.FileChangeModified
		}
		bf.AddedLines = 0
		bf.DeletedLines = 0
		out = append(out, bf)
	}
	slices.SortFunc(out, func(a, b store.ReviewFileMeta) int {
		return strings.Compare(a.Path, b.Path)
	})
	return out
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
		URL:      s.ReviewURL(ctx, res.ID),
		Files:    res.Files,
	}, nil
}

func (s *Service) handleCreateReview(w http.ResponseWriter, r *http.Request) {
	var req api.CreateReviewRequest
	if err := httpx.DecodeGzipJSON(w, r, &req); err != nil {
		httpx.WriteError(w, err)
		return
	}
	resp, err := s.Create(r.Context(), &store.CreateReviewInput{
		Project:        req.Project,
		RepoFullName:   req.RepoFullName,
		Title:          req.Title,
		Branch:         req.Branch,
		BaseRef:        req.BaseRef,
		BaseSHA:        req.BaseSHA,
		HeadSHA:        req.HeadSHA,
		DesignDocID:    req.DesignDocID,
		SnapshotOrigin: req.SnapshotOrigin,
		SourceAgent:    req.SourceAgent,
		Files:          req.Files,
	})
	if err != nil {
		httpx.WriteError(w, err)
		return
	}
	resp.URL = s.reviewURL(r.Context(), r, resp.ReviewID)
	httpx.WriteJSON(w, http.StatusOK, resp)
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
		URL:      s.ReviewURL(ctx, res.ID),
		Files:    res.Files,
	}, nil
}

func (s *Service) handleAddReviewRevision(w http.ResponseWriter, r *http.Request) {
	reviewID := strings.TrimSpace(r.PathValue("id"))
	var req api.AddReviewRevisionRequest
	if err := httpx.DecodeGzipJSON(w, r, &req); err != nil {
		httpx.WriteError(w, err)
		return
	}
	resp, err := s.AddRevision(r.Context(), &store.AddReviewRevisionInput{
		ReviewID:       reviewID,
		RepoFullName:   req.RepoFullName,
		Title:          req.Title,
		HeadSHA:        req.HeadSHA,
		DesignDocID:    req.DesignDocID,
		SnapshotOrigin: req.SnapshotOrigin,
		SourceAgent:    req.SourceAgent,
		Files:          req.Files,
	})
	if err != nil {
		httpx.WriteError(w, err)
		return
	}
	resp.URL = s.reviewURL(r.Context(), r, resp.ReviewID)
	httpx.WriteJSON(w, http.StatusOK, resp)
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
			URL:           s.ReviewURL(ctx, row.ID),
			ReviewSummary: *row,
		})
	}
	return out, nil
}

func (s *Service) handleListReviews(w http.ResponseWriter, r *http.Request) {
	q := r.URL.Query()
	rows, err := s.store.ListReviews(r.Context(), &store.ReviewFilter{
		Project: strings.TrimSpace(q.Get("project")),
		Status:  strings.TrimSpace(q.Get("status")),
		Limit:   httpx.ParseIntQuery(q.Get("limit"), 50),
	})
	if err != nil {
		httpx.WriteError(w, err)
		return
	}
	out := make([]api.ReviewSummaryResponse, 0, len(rows))
	for i := range rows {
		row := &rows[i]
		out = append(out, api.ReviewSummaryResponse{
			URL:           s.reviewURL(r.Context(), r, row.ID),
			ReviewSummary: *row,
		})
	}
	httpx.WriteJSON(w, http.StatusOK, struct {
		Reviews []api.ReviewSummaryResponse `json:"reviews"`
	}{Reviews: out})
}

func (s *Service) compareFilesMeta(ctx context.Context, reviewID string, targetRev, compareRev int, headMeta []store.ReviewFileMeta) ([]store.ReviewFileMeta, error) {
	if compareRev <= 0 {
		return nil, nil
	}
	if compareRev >= targetRev {
		return nil, fmt.Errorf("%w: compare_revision (%d) must be less than target revision (%d)", store.ErrInvalidInput, compareRev, targetRev)
	}
	baseFiles, err := s.store.GetReviewFilesMeta(ctx, reviewID, compareRev)
	if err != nil {
		return nil, err
	}
	return BuildCompareFilesMeta(baseFiles, headMeta), nil
}

// GetDetail fetches a complete review revision payload including file contents, design doc, compare metadata, WHY notes, comments, and latest audit.
func (s *Service) GetDetail(ctx context.Context, id string, revision, compareRevision int) (ReviewDetailPayload, error) {
	if revision < 0 || compareRevision < 0 {
		return ReviewDetailPayload{}, fmt.Errorf("%w: revision and compare_revision must be non-negative", store.ErrInvalidInput)
	}
	if s.store == nil {
		return ReviewDetailPayload{}, httpx.ServiceUnavailableError{Msg: "store unavailable"}
	}
	detail, err := s.store.GetReview(ctx, id, revision)
	if err != nil {
		return ReviewDetailPayload{}, err
	}
	designDoc, err := s.loadDesignDoc(ctx, detail.Review.DesignDocID)
	if err != nil {
		return ReviewDetailPayload{}, err
	}
	var compareMeta []store.ReviewFileMeta
	if compareRevision > 0 {
		headMeta := make([]store.ReviewFileMeta, 0, len(detail.Files))
		for i := range detail.Files {
			f := &detail.Files[i]
			headMeta = append(headMeta, store.ReviewFileMeta{
				ID:            f.ID,
				ReviewID:      f.ReviewID,
				Revision:      f.Revision,
				Path:          f.Path,
				OldPath:       f.OldPath,
				ChangeType:    f.ChangeType,
				Language:      f.Language,
				AddedLines:    f.AddedLines,
				DeletedLines:  f.DeletedLines,
				BeforeSHA:     f.BeforeSHA,
				AfterSHA:      f.AfterSHA,
				OmittedReason: f.OmittedReason,
				Viewed:        f.Viewed,
			})
		}
		compareMeta, err = s.compareFilesMeta(ctx, detail.Review.ID, detail.Revision.Revision, compareRevision, headMeta)
		if err != nil {
			return ReviewDetailPayload{}, err
		}
	}
	return ReviewDetailPayload{
		Detail:           s.buildReviewDetailResponse(ctx, nil, detail.Review.ID, detail),
		DesignDoc:        designDoc,
		CompareFilesMeta: compareMeta,
		TemporalUIURL:    s.TemporalUIURL(),
		AgentOnline:      s.IsAgentOnline(detail.Review.ID),
	}, nil
}

// GetPageData fetches lightweight review metadata without full file bodies, plus optional cross-revision compare files.
func (s *Service) GetPageData(ctx context.Context, id string, revision, compareRevision int) (ReviewPagePayload, error) {
	if revision < 0 || compareRevision < 0 {
		return ReviewPagePayload{}, fmt.Errorf("%w: revision and compare_revision must be non-negative", store.ErrInvalidInput)
	}
	if s.store == nil {
		return ReviewPagePayload{}, httpx.ServiceUnavailableError{Msg: "store unavailable"}
	}
	page, err := s.store.GetReviewPageData(ctx, id, revision)
	if err != nil {
		return ReviewPagePayload{}, err
	}
	compareMeta, err := s.compareFilesMeta(ctx, page.Review.ID, page.Revision.Revision, compareRevision, page.Files)
	if err != nil {
		return ReviewPagePayload{}, err
	}
	var auditWFURL string
	if page.LatestAudit != nil {
		auditWFURL = s.auditWorkflowURL(page.LatestAudit.Audit.WorkflowID, page.LatestAudit.Audit.WorkflowRunID)
	}
	return ReviewPagePayload{
		URL:              s.ReviewURL(ctx, page.Review.ID),
		AuditWorkflowURL: auditWFURL,
		TemporalUIURL:    s.TemporalUIURL(),
		AgentOnline:      s.IsAgentOnline(page.Review.ID),
		Page:             page,
		CompareFilesMeta: compareMeta,
	}, nil
}

// GetFile loads a single review file snapshot by ID.
func (s *Service) GetFile(ctx context.Context, reviewID string, fileID int64) (store.ReviewFile, error) {
	if fileID <= 0 {
		return store.ReviewFile{}, fmt.Errorf("%w: fileID must be a positive integer", store.ErrInvalidInput)
	}
	return s.store.GetReviewFile(ctx, reviewID, fileID)
}

func (s *Service) handleGetReview(w http.ResponseWriter, r *http.Request) {
	id := strings.TrimSpace(r.PathValue("id"))
	revision, err := httpx.ParseNonNegativeIntQuery(r, "revision")
	if err != nil {
		httpx.WriteError(w, err)
		return
	}
	detail, err := s.store.GetReview(r.Context(), id, revision)
	if err != nil {
		httpx.WriteError(w, err)
		return
	}
	httpx.WriteJSON(w, http.StatusOK, s.buildReviewDetailResponse(r.Context(), r, detail.Review.ID, detail))
}

func (s *Service) handleGetReviewFile(w http.ResponseWriter, r *http.Request) {
	id := strings.TrimSpace(r.PathValue("id"))
	fileID, err := strconv.ParseInt(strings.TrimSpace(r.PathValue("fileID")), 10, 64)
	if err != nil || fileID <= 0 {
		httpx.WriteError(w, httpx.BadRequestError{Msg: "fileID must be a positive integer"})
		return
	}
	file, err := s.GetFile(r.Context(), id, fileID)
	if err != nil {
		httpx.WriteError(w, err)
		return
	}
	w.Header().Set("Cache-Control", "private, max-age=31536000, immutable")
	httpx.WriteJSON(w, http.StatusOK, file)
}

// CompareFile returns before/after snapshots for one file path across two review revisions.
func (s *Service) CompareFile(ctx context.Context, reviewID string, baseRev, headRev int, filePath string) (api.ReviewCompareFileResponse, error) {
	id := strings.TrimSpace(reviewID)
	if id == "" {
		return api.ReviewCompareFileResponse{}, httpx.BadRequestError{Msg: "review_id is required"}
	}
	if baseRev <= 0 {
		return api.ReviewCompareFileResponse{}, httpx.BadRequestError{Msg: "base revision must be a positive integer"}
	}
	if headRev <= baseRev {
		return api.ReviewCompareFileResponse{}, httpx.BadRequestError{Msg: "head revision must be greater than base revision"}
	}
	cleanPath := strings.TrimSpace(filePath)
	if cleanPath == "" {
		return api.ReviewCompareFileResponse{}, httpx.BadRequestError{Msg: "path is required"}
	}

	baseFile, baseErr := s.store.GetReviewFileByPath(ctx, id, baseRev, cleanPath)
	if baseErr != nil && !errors.Is(baseErr, store.ErrNotFound) {
		return api.ReviewCompareFileResponse{}, baseErr
	}
	headFile, headErr := s.store.GetReviewFileByPath(ctx, id, headRev, cleanPath)
	if headErr != nil && !errors.Is(headErr, store.ErrNotFound) {
		return api.ReviewCompareFileResponse{}, headErr
	}
	hasBase := baseErr == nil
	hasHead := headErr == nil
	if !hasBase && !hasHead {
		return api.ReviewCompareFileResponse{}, store.ErrNotFound
	}

	switch {
	case hasBase && hasHead:
		bfDeleted := baseFile.ChangeType == store.FileChangeDeleted
		hfDeleted := headFile.ChangeType == store.FileChangeDeleted
		before := baseFile.AfterContent
		if bfDeleted {
			before = ""
		}
		after := headFile.AfterContent
		if hfDeleted {
			after = ""
		}
		omitted := cmp.Or(headFile.OmittedReason, baseFile.OmittedReason)
		changeType := store.FileChangeModified
		switch {
		case bfDeleted && !hfDeleted:
			changeType = store.FileChangeAdded
		case hfDeleted:
			changeType = store.FileChangeDeleted
		}
		unchanged := false
		switch {
		case omitted == "":
			unchanged = before == after && bfDeleted == hfDeleted
		case bfDeleted && hfDeleted:
			unchanged = true
		case baseFile.AfterSHA != "" && headFile.AfterSHA != "":
			unchanged = baseFile.AfterSHA == headFile.AfterSHA && bfDeleted == hfDeleted
		}
		return api.ReviewCompareFileResponse{
			Path:          headFile.Path,
			ChangeType:    changeType,
			Language:      headFile.Language,
			BeforeContent: before,
			AfterContent:  after,
			OmittedReason: omitted,
			Unchanged:     unchanged,
		}, nil
	case hasHead:
		before := headFile.BeforeContent
		if headFile.ChangeType == store.FileChangeAdded {
			before = ""
		}
		after := headFile.AfterContent
		if headFile.ChangeType == store.FileChangeDeleted {
			after = ""
		}
		return api.ReviewCompareFileResponse{
			Path:          headFile.Path,
			OldPath:       headFile.OldPath,
			ChangeType:    headFile.ChangeType,
			Language:      headFile.Language,
			BeforeContent: before,
			AfterContent:  after,
			OmittedReason: headFile.OmittedReason,
		}, nil
	default:
		// File existed in base revision diff and was reverted back to base_sha in head revision.
		before := baseFile.AfterContent
		if baseFile.ChangeType == store.FileChangeDeleted {
			before = ""
		}
		after := baseFile.BeforeContent
		if baseFile.ChangeType == store.FileChangeAdded {
			after = ""
		}
		revertType := store.FileChangeModified
		switch baseFile.ChangeType {
		case store.FileChangeAdded:
			revertType = store.FileChangeDeleted
		case store.FileChangeDeleted:
			revertType = store.FileChangeAdded
		}
		return api.ReviewCompareFileResponse{
			Path:          baseFile.Path,
			OldPath:       baseFile.OldPath,
			ChangeType:    revertType,
			Language:      baseFile.Language,
			BeforeContent: before,
			AfterContent:  after,
			OmittedReason: baseFile.OmittedReason,
		}, nil
	}
}

func (s *Service) handleGetReviewCompareFile(w http.ResponseWriter, r *http.Request) {
	id := strings.TrimSpace(r.PathValue("id"))
	q := r.URL.Query()
	baseRev, err := strconv.Atoi(strings.TrimSpace(q.Get("base")))
	if err != nil || baseRev <= 0 {
		httpx.WriteError(w, httpx.BadRequestError{Msg: "base revision must be a positive integer"})
		return
	}
	headRev, err := strconv.Atoi(strings.TrimSpace(q.Get("head")))
	if err != nil || headRev <= baseRev {
		httpx.WriteError(w, httpx.BadRequestError{Msg: "head revision must be greater than base revision"})
		return
	}
	resp, err := s.CompareFile(r.Context(), id, baseRev, headRev, q.Get("path"))
	if err != nil {
		httpx.WriteError(w, err)
		return
	}
	w.Header().Set("Cache-Control", "private, max-age=31536000, immutable")
	httpx.WriteJSON(w, http.StatusOK, resp)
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

func (s *Service) handleDeleteReview(w http.ResponseWriter, r *http.Request) {
	id := strings.TrimSpace(r.PathValue("id"))
	if id == "" {
		httpx.WriteError(w, httpx.BadRequestError{Msg: "review id is required"})
		return
	}
	if err := s.Delete(r.Context(), id); err != nil {
		httpx.WriteError(w, err)
		return
	}
	httpx.WriteJSON(w, http.StatusOK, map[string]string{"deleted": id})
}

func newCommentLifecycleEvent(evType, status string, comment store.ReviewComment) *api.ReviewEvent {
	return &api.ReviewEvent{
		Event:        evType,
		ReviewID:     comment.ReviewID,
		Revision:     comment.Revision,
		Status:       status,
		Comment:      &comment,
		AfterComment: comment.ID,
	}
}

// CreateComment persists a human review comment or reply and publishes a live SSE notification.
func (s *Service) CreateComment(ctx context.Context, in *store.AddReviewCommentInput) (store.ReviewComment, error) {
	if in == nil {
		return store.ReviewComment{}, httpx.BadRequestError{Msg: "comment input is required"}
	}
	if in.ParentID != nil && *in.ParentID <= 0 {
		return store.ReviewComment{}, fmt.Errorf("%w: parent_id must be positive", store.ErrInvalidInput)
	}
	if strings.TrimSpace(in.Side) == "" {
		if strings.TrimSpace(in.FilePath) == "" {
			in.Side = store.SideGeneral
		} else {
			in.Side = store.SideAfter
		}
	}
	if in.ParentID != nil {
		in.SetParentStatus = store.CommentStatusOpen
	}
	in.Author = store.CommentAuthorHuman
	created, err := s.store.AddReviewComment(ctx, in)
	if err != nil {
		return store.ReviewComment{}, err
	}
	evType := "comment.created"
	actAction := "commented"
	if in.ParentID != nil {
		evType = "comment.replied"
		actAction = "replied"
	}
	s.publishReviewLifecycleEvent(ctx, newCommentLifecycleEvent(evType, in.SetParentStatus, created), "", reviewBusOpts{
		affectsProjects: true,
		activityAction:  actAction,
		activityDetail:  cmp.Or(created.FilePath, fmt.Sprintf("rev %d", created.Revision)),
	})
	return created, nil
}

// UpdateCommentStatus updates a review comment thread's status and notifies live SSE watchers.
func (s *Service) UpdateCommentStatus(ctx context.Context, reviewID string, commentID int64, status string) (store.ReviewComment, error) {
	cleanStatus := strings.TrimSpace(status)
	if cleanStatus != store.CommentStatusResolved && cleanStatus != store.CommentStatusOpen {
		return store.ReviewComment{}, fmt.Errorf("%w: status must be resolved or open", store.ErrInvalidInput)
	}
	updated, err := s.store.UpdateReviewCommentStatus(ctx, reviewID, commentID, cleanStatus)
	if err != nil {
		return store.ReviewComment{}, err
	}
	s.publishReviewLifecycleEvent(ctx, &api.ReviewEvent{
		Event:    "comment.status",
		ReviewID: reviewID,
		Revision: updated.Revision,
		Status:   updated.Status,
		Comment:  &updated,
	}, "", reviewBusOpts{affectsProjects: true})
	return updated, nil
}

// SetFileViewed toggles a file's viewed state and notifies live watchers.
func (s *Service) SetFileViewed(ctx context.Context, reviewID string, fileID int64, viewed bool) (bool, error) {
	if fileID <= 0 {
		return false, httpx.BadRequestError{Msg: "valid file_id is required"}
	}
	res, err := s.store.SetReviewFileViewed(ctx, reviewID, fileID, viewed)
	if err != nil {
		return false, err
	}
	s.hub.publish(&api.ReviewEvent{
		Event:    "file.viewed",
		ReviewID: reviewID,
		FileID:   fileID,
		Viewed:   &res,
	})
	return res, nil
}

func (s *Service) handleBrowserSetFileViewed(w http.ResponseWriter, r *http.Request) {
	reviewID := strings.TrimSpace(r.PathValue("id"))
	fileID, err := strconv.ParseInt(strings.TrimSpace(r.PathValue("fileID")), 10, 64)
	if err != nil || fileID <= 0 {
		httpx.WriteError(w, httpx.BadRequestError{Msg: "valid file_id is required"})
		return
	}
	var req api.BrowserFileViewedRequest
	if err := httpx.DecodeJSON(w, r, &req); err != nil {
		httpx.WriteError(w, err)
		return
	}
	viewed, err := s.SetFileViewed(r.Context(), reviewID, fileID, req.Viewed)
	if err != nil {
		httpx.WriteError(w, err)
		return
	}
	httpx.WriteJSON(w, http.StatusOK, struct {
		FileID int64 `json:"file_id"`
		Viewed bool  `json:"viewed"`
	}{FileID: fileID, Viewed: viewed})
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

// SyncBranchResult reports the outcome of syncing a review with its remote GitHub branch.
type SyncBranchResult struct {
	store.SyncReviewRevisionResult
	CommitCount int
	Message     string
}

// SyncBranch fetches the latest branch snapshot from GitHub, creates a synced revision if changed, and broadcasts SSE updates.
func (s *Service) SyncBranch(ctx context.Context, reviewID string) (SyncBranchResult, error) {
	if s.store == nil || s.branchSyncer == nil {
		return SyncBranchResult{}, httpx.ServiceUnavailableError{Msg: "branch sync is not configured"}
	}
	state, err := s.store.GetReviewSyncState(ctx, reviewID)
	if err != nil {
		return SyncBranchResult{}, err
	}
	if state.Review.Status == store.ReviewStatusArchived {
		return SyncBranchResult{}, fmt.Errorf("%w: review is archived, reopen it before syncing", store.ErrConflict)
	}
	repoFullName, err := s.store.ResolveReviewRepo(ctx, state.Review.Project, state.Review.RepoFullName)
	if err != nil {
		return SyncBranchResult{}, err
	}
	snap, err := s.branchSyncer.FetchBranchSnapshot(ctx, &githubsync.BranchSnapshotRequest{
		RepoFullName:       repoFullName,
		Branch:             state.Review.Branch,
		BaseRef:            state.Review.BaseRef,
		BaseSHA:            state.Review.BaseSHA,
		PrevHeadSHA:        state.HeadSHA,
		PrevSnapshotOrigin: state.SnapshotOrigin,
		PrevFiles:          state.Files,
	})
	if err != nil {
		return SyncBranchResult{}, err
	}
	if snap.UpToDate {
		return SyncBranchResult{
			ID:       reviewID,
			Revision: state.Review.CurrentRevision,
			HeadSHA:  snap.HeadSHA,
			BaseSHA:  snap.BaseSHA,
			Status:   state.Review.Status,
			UpToDate: true,
			Message:  fmt.Sprintf("Branch %s is already up to date (%s).", state.Review.Branch, githubsync.ShortSHA(snap.HeadSHA)),
		}, nil
	}
	res, err := s.store.SyncReviewRevision(ctx, &store.SyncReviewRevisionInput{
		ReviewID:      reviewID,
		RepoFullName:  snap.RepoFullName,
		BaseSHA:       snap.BaseSHA,
		HeadSHA:       snap.HeadSHA,
		StepSummaryMD: snap.StepSummaryMD,
		SourceAgent:   "github-sync",
		Files:         snap.Files,
	})
	if err != nil {
		return SyncBranchResult{}, err
	}
	if res.Synced {
		s.cancelActiveAuditsForReview(ctx, res.ID, res.Revision, fmt.Sprintf("superseded by revision %d", res.Revision))
		s.publishReviewLifecycleEvent(ctx, &api.ReviewEvent{
			Event:    "revision.ready",
			ReviewID: res.ID,
			Revision: res.Revision,
			Status:   res.Status,
		}, state.Review.Project, reviewBusOpts{
			affectsProjects: true,
			activityAction:  "synced",
			activityTitle:   state.Review.Title,
			activityDetail:  fmt.Sprintf("rev %d ready (%s)", res.Revision, githubsync.ShortSHA(res.HeadSHA)),
		})
		return SyncBranchResult{
			SyncReviewRevisionResult: res,
			CommitCount:              snap.CommitCount,
			Message:                  fmt.Sprintf("Synced Rev %d from branch %s (%s).", res.Revision, state.Review.Branch, githubsync.ShortSHA(res.HeadSHA)),
		}, nil
	}
	return SyncBranchResult{
		SyncReviewRevisionResult: res,
		Message:                  fmt.Sprintf("Branch %s is already up to date (%s).", state.Review.Branch, githubsync.ShortSHA(res.HeadSHA)),
	}, nil
}

func (s *Service) handleSyncReviewBranch(w http.ResponseWriter, r *http.Request) {
	reviewID := strings.TrimSpace(r.PathValue("id"))
	if reviewID == "" {
		httpx.WriteError(w, httpx.BadRequestError{Msg: "review id is required"})
		return
	}
	res, err := s.SyncBranch(r.Context(), reviewID)
	if err != nil {
		httpx.WriteError(w, err)
		return
	}
	httpx.WriteJSON(w, http.StatusOK, api.SyncReviewResponse{
		ReviewID:    res.ID,
		Revision:    res.Revision,
		HeadSHA:     res.HeadSHA,
		BaseSHA:     res.BaseSHA,
		Status:      res.Status,
		Synced:      res.Synced,
		UpToDate:    !res.Synced,
		CommitCount: res.CommitCount,
		Message:     res.Message,
		URL:         s.reviewURL(r.Context(), r, reviewID),
	})
}

func (s *Service) saveReviewNotes(ctx context.Context, req *api.SaveReviewNotesRequest) (api.SaveReviewNotesResponse, error) {
	if req == nil {
		return api.SaveReviewNotesResponse{}, httpx.BadRequestError{Msg: "request is required"}
	}
	res, err := s.store.SaveReviewNotes(ctx, &store.SaveReviewNotesInput{
		ReviewID:       req.ReviewID,
		Revision:       req.Revision,
		Title:          req.Title,
		DesignDocID:    req.DesignDocID,
		SummaryMD:      req.SummaryMD,
		StepSummaryMD:  req.StepSummaryMD,
		Tests:          req.Tests,
		ReadingOrder:   req.ReadingOrder,
		Diagram:        req.Diagram,
		DiagramMermaid: req.DiagramMermaid,
		SourceAgent:    req.SourceAgent,
		WhyNotes:       req.WhyNotes,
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
	if res.Revision == 1 {
		s.triggerRev1AutoAudit(res.ID) //nolint:contextcheck // background audit intentionally detaches from request context and uses service lifecycle context.
	}
	return api.SaveReviewNotesResponse{
		ReviewID: res.ID,
		Revision: res.Revision,
		Status:   res.Status,
		URL:      s.reviewURL(ctx, nil, res.ID),
		Coverage: res.Coverage,
	}, nil
}

func (s *Service) replyReviewComment(ctx context.Context, in *mcpReplyReviewCommentInput) (store.ReviewComment, error) {
	if in == nil {
		return store.ReviewComment{}, httpx.BadRequestError{Msg: "reply input is required"}
	}
	if in.CommentID <= 0 {
		return store.ReviewComment{}, httpx.BadRequestError{Msg: "positive comment_id is required"}
	}
	cleanID := strings.TrimSpace(in.ReviewID)
	cleanStatus := cmp.Or(strings.TrimSpace(in.Status), store.CommentStatusAddressed)
	reply, err := s.store.AddReviewComment(ctx, &store.AddReviewCommentInput{
		ReviewID:        cleanID,
		ParentID:        new(in.CommentID),
		Author:          store.CommentAuthorAgent,
		Body:            in.Body,
		References:      in.References,
		SetParentStatus: cleanStatus,
	})
	if err != nil {
		return store.ReviewComment{}, err
	}
	s.hub.noteAgentActivity(cleanID)
	s.publishReviewLifecycleEvent(ctx, newCommentLifecycleEvent("comment.replied", cleanStatus, reply), "", reviewBusOpts{
		affectsProjects: true,
		activityAction:  "replied",
		activityDetail:  cmp.Or(reply.FilePath, fmt.Sprintf("rev %d", reply.Revision)),
	})
	return reply, nil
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
			Viewed:        f.Viewed,
			Hunks:         hunks,
		})
	}
	return api.MCPGetReviewResponse{
		URL:       reviewURL,
		Review:    detail.Review,
		Revisions: detail.Revisions,
		Revision:  detail.Revision,
		Files:     files,
		WhyNotes:  detail.WhyNotes,
		Comments:  detail.Comments,
	}
}
