package reviewsvc

import (
	"cmp"
	"context"
	"errors"
	"fmt"
	"net/http"
	"strconv"
	"strings"

	"github.com/rustatian/krakozhia/internal/api"
	"github.com/rustatian/krakozhia/internal/githubsync"
	"github.com/rustatian/krakozhia/internal/httpx"
	"github.com/rustatian/krakozhia/internal/store"
)

func (s *Service) handleCreateReview(w http.ResponseWriter, r *http.Request) {
	var req api.CreateReviewRequest
	if err := httpx.DecodeGzipJSON(w, r, &req); err != nil {
		httpx.WriteError(w, err)
		return
	}
	res, err := s.store.CreateReview(r.Context(), &store.CreateReviewInput{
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
	httpx.WriteJSON(w, http.StatusOK, api.CreateReviewResponse{
		ReviewID: res.ID,
		Project:  res.Project,
		Revision: res.Revision,
		Status:   res.Status,
		URL:      s.reviewURL(r.Context(), r, res.ID),
		Files:    res.Files,
	})
}

func (s *Service) handleAddReviewRevision(w http.ResponseWriter, r *http.Request) {
	reviewID := strings.TrimSpace(r.PathValue("id"))
	var req api.AddReviewRevisionRequest
	if err := httpx.DecodeGzipJSON(w, r, &req); err != nil {
		httpx.WriteError(w, err)
		return
	}
	res, err := s.store.AddReviewRevision(r.Context(), &store.AddReviewRevisionInput{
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
	s.cancelActiveAuditsForReview(r.Context(), res.ID, res.Revision, fmt.Sprintf("superseded by revision %d", res.Revision))
	s.hub.publish(&api.ReviewEvent{
		Event:    "revision.created",
		ReviewID: res.ID,
		Revision: res.Revision,
		Status:   res.Status,
	})
	httpx.WriteJSON(w, http.StatusOK, api.CreateReviewResponse{
		ReviewID: res.ID,
		Project:  res.Project,
		Revision: res.Revision,
		Status:   res.Status,
		URL:      s.reviewURL(r.Context(), r, res.ID),
		Files:    res.Files,
	})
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
	httpx.WriteJSON(w, http.StatusOK, s.buildReviewDetailResponse(r, id, detail))
}

func (s *Service) handleGetReviewFile(w http.ResponseWriter, r *http.Request) {
	id := strings.TrimSpace(r.PathValue("id"))
	fileID, err := strconv.ParseInt(strings.TrimSpace(r.PathValue("fileID")), 10, 64)
	if err != nil || fileID <= 0 {
		httpx.WriteError(w, httpx.BadRequestError{Msg: "fileID must be a positive integer"})
		return
	}
	file, err := s.store.GetReviewFile(r.Context(), id, fileID)
	if err != nil {
		httpx.WriteError(w, err)
		return
	}
	w.Header().Set("Cache-Control", "private, max-age=31536000, immutable")
	httpx.WriteJSON(w, http.StatusOK, file)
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
	filePath := strings.TrimSpace(q.Get("path"))
	if filePath == "" {
		httpx.WriteError(w, httpx.BadRequestError{Msg: "path is required"})
		return
	}

	baseFile, baseErr := s.store.GetReviewFileByPath(r.Context(), id, baseRev, filePath)
	if baseErr != nil && !errors.Is(baseErr, store.ErrNotFound) {
		httpx.WriteError(w, baseErr)
		return
	}
	headFile, headErr := s.store.GetReviewFileByPath(r.Context(), id, headRev, filePath)
	if headErr != nil && !errors.Is(headErr, store.ErrNotFound) {
		httpx.WriteError(w, headErr)
		return
	}
	hasBase := baseErr == nil
	hasHead := headErr == nil
	if !hasBase && !hasHead {
		httpx.WriteError(w, store.ErrNotFound)
		return
	}

	var resp api.ReviewCompareFileResponse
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
		omitted := headFile.OmittedReason
		if omitted == "" {
			omitted = baseFile.OmittedReason
		}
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
		resp = api.ReviewCompareFileResponse{
			Path:          headFile.Path,
			ChangeType:    changeType,
			Language:      headFile.Language,
			BeforeContent: before,
			AfterContent:  after,
			OmittedReason: omitted,
			Unchanged:     unchanged,
		}
	case hasHead:
		before := headFile.BeforeContent
		if headFile.ChangeType == store.FileChangeAdded {
			before = ""
		}
		after := headFile.AfterContent
		if headFile.ChangeType == store.FileChangeDeleted {
			after = ""
		}
		resp = api.ReviewCompareFileResponse{
			Path:          headFile.Path,
			OldPath:       headFile.OldPath,
			ChangeType:    headFile.ChangeType,
			Language:      headFile.Language,
			BeforeContent: before,
			AfterContent:  after,
			OmittedReason: headFile.OmittedReason,
		}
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
		resp = api.ReviewCompareFileResponse{
			Path:          baseFile.Path,
			OldPath:       baseFile.OldPath,
			ChangeType:    revertType,
			Language:      baseFile.Language,
			BeforeContent: before,
			AfterContent:  after,
			OmittedReason: baseFile.OmittedReason,
		}
	}

	w.Header().Set("Cache-Control", "private, max-age=31536000, immutable")
	httpx.WriteJSON(w, http.StatusOK, resp)
}

// Delete removes a review, cancels any active audit workflows, and notifies live SSE watchers.
func (s *Service) Delete(ctx context.Context, id string) error {
	s.cancelActiveAuditsForReview(ctx, id, 0, "review deleted")
	if err := s.store.DeleteReview(ctx, id); err != nil {
		return err
	}
	s.hub.publish(&api.ReviewEvent{
		Event:    "review.deleted",
		ReviewID: id,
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

// CreateComment persists a human review comment or reply and publishes a live SSE notification.
func (s *Service) CreateComment(ctx context.Context, in *store.AddReviewCommentInput) (store.ReviewComment, error) {
	if in.ParentID != nil {
		in.SetParentStatus = store.CommentStatusOpen
	}
	in.Author = store.CommentAuthorHuman
	created, err := s.store.AddReviewComment(ctx, in)
	if err != nil {
		return store.ReviewComment{}, err
	}
	evType := "comment.created"
	if in.ParentID != nil {
		evType = "comment.replied"
	}
	s.hub.publish(&api.ReviewEvent{
		Event:        evType,
		ReviewID:     created.ReviewID,
		Revision:     created.Revision,
		Comment:      &created,
		AfterComment: created.ID,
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
	s.hub.publish(&api.ReviewEvent{
		Event:    "comment.status",
		ReviewID: reviewID,
		Revision: updated.Revision,
		Status:   updated.Status,
		Comment:  &updated,
	})
	return updated, nil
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
	viewed, err := s.store.SetReviewFileViewed(r.Context(), reviewID, fileID, req.Viewed)
	if err != nil {
		httpx.WriteError(w, err)
		return
	}
	s.hub.publish(&api.ReviewEvent{
		Event:    "file.viewed",
		ReviewID: reviewID,
		FileID:   fileID,
		Viewed:   &viewed,
	})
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
	s.hub.publish(&api.ReviewEvent{
		Event:    "review.status",
		ReviewID: reviewID,
		Revision: updated.CurrentRevision,
		Status:   updated.Status,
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
		s.hub.publish(&api.ReviewEvent{
			Event:    "revision.ready",
			ReviewID: res.ID,
			Revision: res.Revision,
			Status:   res.Status,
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
	s.hub.publish(&api.ReviewEvent{
		Event:    "revision.ready",
		ReviewID: res.ID,
		Revision: res.Revision,
		Status:   res.Status,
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
	s.hub.publish(&api.ReviewEvent{
		Event:    "comment.replied",
		ReviewID: cleanID,
		Revision: reply.Revision,
		Comment:  &reply,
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
