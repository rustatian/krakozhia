package server

import (
	"bytes"
	"cmp"
	"compress/gzip"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"strconv"
	"strings"

	"github.com/rustatian/krakozhia/internal/githubsync"
	"github.com/rustatian/krakozhia/internal/store"
)

const (
	maxReviewWireBytes         = 16 << 20
	maxReviewUncompressedBytes = 32 << 20
)

type requestBaseURLKey struct{}

// CreateReviewRequest uploads a new pre-push review snapshot and Revision 1.
type CreateReviewRequest struct {
	Project        string                  `json:"project"`
	RepoFullName   string                  `json:"repo_full_name,omitempty"`
	Title          string                  `json:"title"`
	Branch         string                  `json:"branch,omitempty"`
	BaseRef        string                  `json:"base_ref,omitempty"`
	BaseSHA        string                  `json:"base_sha,omitempty"`
	HeadSHA        string                  `json:"head_sha,omitempty"`
	DesignDocID    string                  `json:"design_doc_id,omitempty"`
	SnapshotOrigin string                  `json:"snapshot_origin,omitempty"`
	SourceAgent    string                  `json:"source_agent,omitempty"`
	Files          []store.ReviewFileInput `json:"files"`
}

// AddReviewRevisionRequest uploads a new revision snapshot under an existing review.
type AddReviewRevisionRequest struct {
	RepoFullName   string                  `json:"repo_full_name,omitempty"`
	Title          string                  `json:"title,omitempty"`
	HeadSHA        string                  `json:"head_sha,omitempty"`
	DesignDocID    string                  `json:"design_doc_id,omitempty"`
	SnapshotOrigin string                  `json:"snapshot_origin,omitempty"`
	SourceAgent    string                  `json:"source_agent,omitempty"`
	Files          []store.ReviewFileInput `json:"files"`
}

// SyncReviewResponse reports the outcome of syncing a review with its remote GitHub branch.
type SyncReviewResponse struct {
	ReviewID    string `json:"review_id"`
	Revision    int    `json:"revision"`
	HeadSHA     string `json:"head_sha"`
	BaseSHA     string `json:"base_sha"`
	Status      string `json:"status"`
	Synced      bool   `json:"synced"`
	UpToDate    bool   `json:"up_to_date"`
	CommitCount int    `json:"commit_count"`
	Message     string `json:"message"`
	URL         string `json:"url"`
}

// CreateReviewResponse returns the stored review metadata, clickable URL, and hunk manifest.
type CreateReviewResponse struct {
	ReviewID string                     `json:"review_id"`
	Project  string                     `json:"project"`
	Revision int                        `json:"revision"`
	Status   string                     `json:"status"`
	URL      string                     `json:"url"`
	Files    []store.ReviewFileManifest `json:"files"`
}

// ReviewSummaryResponse extends store.ReviewSummary with the review's clickable URL.
type ReviewSummaryResponse struct {
	URL string `json:"url"`
	store.ReviewSummary
}

// SaveReviewNotesRequest attaches agent summary, step summary, verified tests, reading order, and WHY notes.
type SaveReviewNotesRequest struct {
	ReviewID       string                     `json:"review_id"`
	Revision       int                        `json:"revision,omitzero"`
	Title          string                     `json:"title,omitempty"`
	DesignDocID    string                     `json:"design_doc_id,omitempty" jsonschema:"Optional krakozhia document ID (for example rapira/issue-365-kv-plugin-design) to render directly in the Overview tab across all revisions without duplicating Markdown. Omit to preserve an already linked design document."`
	SummaryMD      string                     `json:"summary_md" jsonschema:"Structured technical design overview of the full branch diff (Base -> HEAD) with headings, tables, code snippets, and fenced mermaid flowchart/sequence diagrams. When design_doc_id is linked, summary_md serves as a concise implementation summary alongside the rendered design document."`
	StepSummaryMD  string                     `json:"step_summary_md,omitempty" jsonschema:"Concise Markdown explanation of changes in this step (Rev N-1 -> Rev N) and their reason. Required for revision 2 and later. Revision compare views display it."`
	Tests          []store.ReviewTestEntry    `json:"tests,omitempty"`
	ReadingOrder   []string                   `json:"reading_order"`
	Diagram        *store.ReviewDiagram       `json:"diagram,omitempty"`
	DiagramMermaid string                     `json:"diagram_mermaid,omitempty"`
	SourceAgent    string                     `json:"source_agent,omitempty"`
	WhyNotes       []store.ReviewWhyNoteInput `json:"why_notes,omitempty"`
}

// SaveReviewNotesResponse returns the promoted review URL and hunk coverage report.
type SaveReviewNotesResponse struct {
	ReviewID string               `json:"review_id"`
	Revision int                  `json:"revision"`
	Status   string               `json:"status"`
	URL      string               `json:"url"`
	Coverage store.ReviewCoverage `json:"coverage"`
}

// ReviewDetailResponse returns a complete review revision payload along with its clickable URL.
type ReviewDetailResponse struct {
	URL              string `json:"url"`
	AuditWorkflowURL string `json:"audit_workflow_url,omitempty"`
	store.ReviewDetail
}

// MCPReviewFileStats summarizes one file in a compact get_review MCP response without raw file contents.
type MCPReviewFileStats struct {
	ID            int64            `json:"id"`
	Path          string           `json:"path"`
	OldPath       string           `json:"old_path,omitempty"`
	ChangeType    string           `json:"change_type"`
	Language      string           `json:"language,omitempty"`
	AddedLines    int              `json:"added_lines"`
	DeletedLines  int              `json:"deleted_lines"`
	OmittedReason string           `json:"omitted_reason,omitempty"`
	Viewed        bool             `json:"viewed"`
	Hunks         []store.DiffHunk `json:"hunks"`
}

// MCPGetReviewResponse returns review metadata, summary, file stats, WHY notes, and comments for MCP callers.
type MCPGetReviewResponse struct {
	URL       string                      `json:"url"`
	Review    store.Review                `json:"review"`
	Revisions []store.ReviewRevisionInfo  `json:"revisions"`
	Revision  store.ReviewRevision        `json:"revision"`
	Files     []MCPReviewFileStats        `json:"files"`
	WhyNotes  []store.ReviewWhyNote       `json:"why_notes"`
	Comments  []store.ReviewCommentThread `json:"comments"`
}

// BrowserCreateCommentRequest creates a human comment thread or reply from the Web UI.
type BrowserCreateCommentRequest struct {
	Revision  int    `json:"revision,omitzero"`
	ParentID  *int64 `json:"parent_id,omitempty"`
	FilePath  string `json:"file_path,omitempty"`
	Side      string `json:"side,omitempty"`
	StartLine int    `json:"start_line,omitzero"`
	EndLine   int    `json:"end_line,omitzero"`
	Body      string `json:"body"`
}

// BrowserCommentStatusRequest toggles a human comment thread between resolved and open.
type BrowserCommentStatusRequest struct {
	Status string `json:"status"`
}

// BrowserFileViewedRequest updates a review file's viewed flag.
type BrowserFileViewedRequest struct {
	Viewed bool `json:"viewed"`
}

// BrowserReviewStatusRequest updates the overall review decision status.
type BrowserReviewStatusRequest struct {
	Status           string `json:"status"`
	ExpectedRevision int    `json:"expected_revision,omitzero"`
}

func withRequestBaseURL(next http.Handler) http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if base := deriveRequestBaseURL(r); base != "" {
			r = r.WithContext(context.WithValue(r.Context(), requestBaseURLKey{}, base))
		}
		next.ServeHTTP(w, r)
	})
}

func deriveRequestBaseURL(r *http.Request) string {
	if r == nil || strings.TrimSpace(r.Host) == "" {
		return ""
	}
	scheme := "http"
	if r.TLS != nil {
		scheme = "https"
	}
	if rawProto := strings.TrimSpace(r.Header.Get("X-Forwarded-Proto")); rawProto != "" {
		first, _, _ := strings.Cut(rawProto, ",")
		cand := strings.ToLower(strings.TrimSpace(first))
		if cand == "http" || cand == "https" {
			scheme = cand
		}
	}
	return scheme + "://" + strings.TrimSpace(r.Host)
}

func (s *Server) entityURL(ctx context.Context, r *http.Request, prefix, id string) string {
	rel := prefix + url.PathEscape(id)
	if s.publicURL != "" {
		return s.publicURL + rel
	}
	if base := deriveRequestBaseURL(r); base != "" {
		return base + rel
	}
	if base, ok := ctx.Value(requestBaseURLKey{}).(string); ok && base != "" {
		return base + rel
	}
	return rel
}

func (s *Server) reviewURL(ctx context.Context, r *http.Request, reviewID string) string {
	return s.entityURL(ctx, r, "/reviews/", reviewID)
}

func (s *Server) tutorialURL(ctx context.Context, r *http.Request, tutorialID string) string {
	return s.entityURL(ctx, r, "/tutorials/", tutorialID)
}

func decodeReviewJSON(w http.ResponseWriter, r *http.Request, dst any) error {
	limited := http.MaxBytesReader(w, r.Body, maxReviewWireBytes)
	enc := strings.ToLower(strings.TrimSpace(r.Header.Get("Content-Encoding")))

	var reader io.Reader = limited
	switch enc {
	case "", "identity":
	case "gzip":
		gz, err := gzip.NewReader(limited)
		if err != nil {
			if _, ok := errors.AsType[*http.MaxBytesError](err); ok {
				return payloadTooLargeError{msg: "request body too large"}
			}
			return badRequestError{msg: fmt.Sprintf("invalid gzip body: %v", err)}
		}
		defer func() { _ = gz.Close() }()

		raw, err := io.ReadAll(io.LimitReader(gz, maxReviewUncompressedBytes+1))
		if err != nil {
			if _, ok := errors.AsType[*http.MaxBytesError](err); ok {
				return payloadTooLargeError{msg: "request body too large"}
			}
			return badRequestError{msg: fmt.Sprintf("invalid gzip body: %v", err)}
		}
		if len(raw) > maxReviewUncompressedBytes {
			return payloadTooLargeError{msg: "decompressed request body too large"}
		}
		reader = bytes.NewReader(raw)
	default:
		return badRequestError{msg: fmt.Sprintf("unsupported Content-Encoding %q", enc)}
	}

	dec := json.NewDecoder(reader)
	if err := dec.Decode(dst); err != nil {
		if _, ok := errors.AsType[*http.MaxBytesError](err); ok {
			return payloadTooLargeError{msg: "request body too large"}
		}
		return badRequestError{msg: fmt.Sprintf("invalid json: %v", err)}
	}
	if err := dec.Decode(&struct{}{}); !errors.Is(err, io.EOF) {
		return badRequestError{msg: "invalid json: unexpected trailing data"}
	}
	return nil
}

func (s *Server) handleCreateReview(w http.ResponseWriter, r *http.Request) {
	var req CreateReviewRequest
	if err := decodeReviewJSON(w, r, &req); err != nil {
		writeError(w, err)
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
		writeError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, CreateReviewResponse{
		ReviewID: res.ID,
		Project:  res.Project,
		Revision: res.Revision,
		Status:   res.Status,
		URL:      s.reviewURL(r.Context(), r, res.ID),
		Files:    res.Files,
	})
}

func (s *Server) handleAddReviewRevision(w http.ResponseWriter, r *http.Request) {
	reviewID := strings.TrimSpace(r.PathValue("id"))
	var req AddReviewRevisionRequest
	if err := decodeReviewJSON(w, r, &req); err != nil {
		writeError(w, err)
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
		writeError(w, err)
		return
	}
	s.cancelActiveAuditsForReview(r.Context(), res.ID, res.Revision, fmt.Sprintf("superseded by revision %d", res.Revision))
	s.reviewHub.publish(&ReviewEvent{
		Event:    "revision.created",
		ReviewID: res.ID,
		Revision: res.Revision,
		Status:   res.Status,
	})
	writeJSON(w, http.StatusOK, CreateReviewResponse{
		ReviewID: res.ID,
		Project:  res.Project,
		Revision: res.Revision,
		Status:   res.Status,
		URL:      s.reviewURL(r.Context(), r, res.ID),
		Files:    res.Files,
	})
}

func (s *Server) listReviewsFromQuery(r *http.Request) ([]store.ReviewSummary, error) {
	q := r.URL.Query()
	return s.store.ListReviews(r.Context(), &store.ReviewFilter{
		Project: strings.TrimSpace(q.Get("project")),
		Status:  strings.TrimSpace(q.Get("status")),
		Limit:   parseIntQuery(q.Get("limit"), 50),
	})
}

func (s *Server) handleListReviews(w http.ResponseWriter, r *http.Request) {
	rows, err := s.listReviewsFromQuery(r)
	if err != nil {
		writeError(w, err)
		return
	}
	out := make([]ReviewSummaryResponse, 0, len(rows))
	for i := range rows {
		row := &rows[i]
		out = append(out, ReviewSummaryResponse{
			URL:           s.reviewURL(r.Context(), r, row.ID),
			ReviewSummary: *row,
		})
	}
	writeJSON(w, http.StatusOK, map[string]any{"reviews": out})
}

func (s *Server) handleGetReview(w http.ResponseWriter, r *http.Request) {
	id := strings.TrimSpace(r.PathValue("id"))
	rawRev := strings.TrimSpace(r.URL.Query().Get("revision"))
	revision := 0
	if rawRev != "" {
		parsed, err := strconv.Atoi(rawRev)
		if err != nil || parsed < 0 {
			writeError(w, badRequestError{msg: "revision must be a non-negative integer"})
			return
		}
		revision = parsed
	}
	detail, err := s.store.GetReview(r.Context(), id, revision)
	if err != nil {
		writeError(w, err)
		return
	}
	var auditWFURL string
	if detail.LatestAudit != nil {
		auditWFURL = s.auditWorkflowURL(detail.LatestAudit.Audit.WorkflowID, detail.LatestAudit.Audit.WorkflowRunID)
	}
	writeJSON(w, http.StatusOK, ReviewDetailResponse{
		URL:              s.reviewURL(r.Context(), r, id),
		AuditWorkflowURL: auditWFURL,
		ReviewDetail:     detail,
	})
}

// ReviewCompareFileResponse returns the before/after snapshots for one file compared between two revisions.
type ReviewCompareFileResponse struct {
	Path          string `json:"path"`
	OldPath       string `json:"old_path,omitempty"`
	ChangeType    string `json:"change_type"`
	Language      string `json:"language,omitempty"`
	BeforeContent string `json:"before_content"`
	AfterContent  string `json:"after_content"`
	OmittedReason string `json:"omitted_reason,omitempty"`
	Unchanged     bool   `json:"unchanged,omitzero"`
}

func (s *Server) handleGetReviewFile(w http.ResponseWriter, r *http.Request) {
	id := strings.TrimSpace(r.PathValue("id"))
	fileID, err := strconv.ParseInt(strings.TrimSpace(r.PathValue("fileID")), 10, 64)
	if err != nil || fileID <= 0 {
		writeError(w, badRequestError{msg: "fileID must be a positive integer"})
		return
	}
	file, err := s.store.GetReviewFile(r.Context(), id, fileID)
	if err != nil {
		writeError(w, err)
		return
	}
	w.Header().Set("Cache-Control", "private, max-age=31536000, immutable")
	writeJSON(w, http.StatusOK, file)
}

func (s *Server) handleGetReviewCompareFile(w http.ResponseWriter, r *http.Request) {
	id := strings.TrimSpace(r.PathValue("id"))
	q := r.URL.Query()
	baseRev, err := strconv.Atoi(strings.TrimSpace(q.Get("base")))
	if err != nil || baseRev <= 0 {
		writeError(w, badRequestError{msg: "base revision must be a positive integer"})
		return
	}
	headRev, err := strconv.Atoi(strings.TrimSpace(q.Get("head")))
	if err != nil || headRev <= baseRev {
		writeError(w, badRequestError{msg: "head revision must be greater than base revision"})
		return
	}
	filePath := strings.TrimSpace(q.Get("path"))
	if filePath == "" {
		writeError(w, badRequestError{msg: "path is required"})
		return
	}

	baseFile, baseErr := s.store.GetReviewFileByPath(r.Context(), id, baseRev, filePath)
	if baseErr != nil && !errors.Is(baseErr, store.ErrNotFound) {
		writeError(w, baseErr)
		return
	}
	headFile, headErr := s.store.GetReviewFileByPath(r.Context(), id, headRev, filePath)
	if headErr != nil && !errors.Is(headErr, store.ErrNotFound) {
		writeError(w, headErr)
		return
	}
	hasBase := baseErr == nil
	hasHead := headErr == nil
	if !hasBase && !hasHead {
		writeError(w, store.ErrNotFound)
		return
	}

	var resp ReviewCompareFileResponse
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
		resp = ReviewCompareFileResponse{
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
		resp = ReviewCompareFileResponse{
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
		resp = ReviewCompareFileResponse{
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
	writeJSON(w, http.StatusOK, resp)
}

func (s *Server) deleteReview(ctx context.Context, id string) error {
	s.cancelActiveAuditsForReview(ctx, id, 0, "review deleted")
	if err := s.store.DeleteReview(ctx, id); err != nil {
		return err
	}
	s.reviewHub.publish(&ReviewEvent{
		Event:    "review.deleted",
		ReviewID: id,
	})
	return nil
}

func (s *Server) handleDeleteReview(w http.ResponseWriter, r *http.Request) {
	id := strings.TrimSpace(r.PathValue("id"))
	if id == "" {
		writeError(w, badRequestError{msg: "review id is required"})
		return
	}
	if err := s.deleteReview(r.Context(), id); err != nil {
		writeError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, map[string]string{"deleted": id})
}

func (s *Server) createReviewComment(ctx context.Context, in *store.AddReviewCommentInput) (store.ReviewComment, error) {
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
	s.reviewHub.publish(&ReviewEvent{
		Event:        evType,
		ReviewID:     created.ReviewID,
		Revision:     created.Revision,
		Comment:      &created,
		AfterComment: created.ID,
	})
	return created, nil
}

func (s *Server) handleBrowserCreateComment(w http.ResponseWriter, r *http.Request) {
	reviewID := strings.TrimSpace(r.PathValue("id"))
	var req BrowserCreateCommentRequest
	if err := decodeJSON(w, r, &req); err != nil {
		writeError(w, err)
		return
	}
	created, err := s.createReviewComment(r.Context(), &store.AddReviewCommentInput{
		ReviewID:  reviewID,
		Revision:  req.Revision,
		ParentID:  req.ParentID,
		FilePath:  req.FilePath,
		Side:      req.Side,
		StartLine: req.StartLine,
		EndLine:   req.EndLine,
		Body:      req.Body,
	})
	if err != nil {
		writeError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, created)
}

func (s *Server) updateReviewCommentStatus(ctx context.Context, reviewID string, commentID int64, status string) (store.ReviewComment, error) {
	cleanStatus := strings.TrimSpace(status)
	if cleanStatus != store.CommentStatusResolved && cleanStatus != store.CommentStatusOpen {
		return store.ReviewComment{}, fmt.Errorf("%w: status must be resolved or open", store.ErrInvalidInput)
	}
	updated, err := s.store.UpdateReviewCommentStatus(ctx, reviewID, commentID, cleanStatus)
	if err != nil {
		return store.ReviewComment{}, err
	}
	s.reviewHub.publish(&ReviewEvent{
		Event:    "comment.status",
		ReviewID: reviewID,
		Revision: updated.Revision,
		Status:   updated.Status,
		Comment:  &updated,
	})
	return updated, nil
}

func (s *Server) handleBrowserUpdateCommentStatus(w http.ResponseWriter, r *http.Request) {
	reviewID := strings.TrimSpace(r.PathValue("id"))
	commentID, err := strconv.ParseInt(strings.TrimSpace(r.PathValue("commentID")), 10, 64)
	if err != nil || commentID <= 0 {
		writeError(w, badRequestError{msg: "valid comment_id is required"})
		return
	}
	var req BrowserCommentStatusRequest
	if err := decodeJSON(w, r, &req); err != nil {
		writeError(w, err)
		return
	}
	updated, err := s.updateReviewCommentStatus(r.Context(), reviewID, commentID, req.Status)
	if err != nil {
		writeError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, updated)
}

func (s *Server) handleBrowserSetFileViewed(w http.ResponseWriter, r *http.Request) {
	reviewID := strings.TrimSpace(r.PathValue("id"))
	fileID, err := strconv.ParseInt(strings.TrimSpace(r.PathValue("fileID")), 10, 64)
	if err != nil || fileID <= 0 {
		writeError(w, badRequestError{msg: "valid file_id is required"})
		return
	}
	var req BrowserFileViewedRequest
	if err := decodeJSON(w, r, &req); err != nil {
		writeError(w, err)
		return
	}
	viewed, err := s.store.SetReviewFileViewed(r.Context(), reviewID, fileID, req.Viewed)
	if err != nil {
		writeError(w, err)
		return
	}
	s.reviewHub.publish(&ReviewEvent{
		Event:    "file.viewed",
		ReviewID: reviewID,
		FileID:   fileID,
		Viewed:   &viewed,
	})
	writeJSON(w, http.StatusOK, map[string]any{"file_id": fileID, "viewed": viewed})
}

func (s *Server) updateReviewStatus(ctx context.Context, reviewID, status string, expectedRev int) (store.Review, error) {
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
	s.reviewHub.publish(&ReviewEvent{
		Event:    "review.status",
		ReviewID: reviewID,
		Revision: updated.CurrentRevision,
		Status:   updated.Status,
	})
	return updated, nil
}

func (s *Server) handleBrowserUpdateReviewStatus(w http.ResponseWriter, r *http.Request) {
	reviewID := strings.TrimSpace(r.PathValue("id"))
	var req BrowserReviewStatusRequest
	if err := decodeJSON(w, r, &req); err != nil {
		writeError(w, err)
		return
	}
	updated, err := s.updateReviewStatus(r.Context(), reviewID, req.Status, req.ExpectedRevision)
	if err != nil {
		writeError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, updated)
}

func (s *Server) syncReviewBranch(ctx context.Context, reviewID string) (store.SyncReviewRevisionResult, int, string, error) {
	if s.store == nil || s.reviewBranchSyncer == nil {
		return store.SyncReviewRevisionResult{}, 0, "", serviceUnavailableError{msg: "branch sync is not configured"}
	}
	state, err := s.store.GetReviewSyncState(ctx, reviewID)
	if err != nil {
		return store.SyncReviewRevisionResult{}, 0, "", err
	}
	if state.Review.Status == store.ReviewStatusArchived {
		return store.SyncReviewRevisionResult{}, 0, "", fmt.Errorf("%w: review is archived, reopen it before syncing", store.ErrConflict)
	}
	repoFullName, err := s.store.ResolveReviewRepo(ctx, state.Review.Project, state.Review.RepoFullName)
	if err != nil {
		return store.SyncReviewRevisionResult{}, 0, "", err
	}
	snap, err := s.reviewBranchSyncer.FetchBranchSnapshot(ctx, &githubsync.BranchSnapshotRequest{
		RepoFullName:       repoFullName,
		Branch:             state.Review.Branch,
		BaseRef:            state.Review.BaseRef,
		BaseSHA:            state.Review.BaseSHA,
		PrevHeadSHA:        state.HeadSHA,
		PrevSnapshotOrigin: state.SnapshotOrigin,
		PrevFiles:          state.Files,
	})
	if err != nil {
		return store.SyncReviewRevisionResult{}, 0, "", err
	}
	if snap.UpToDate {
		return store.SyncReviewRevisionResult{
			ID:       reviewID,
			Revision: state.Review.CurrentRevision,
			HeadSHA:  snap.HeadSHA,
			BaseSHA:  snap.BaseSHA,
			Status:   state.Review.Status,
			UpToDate: true,
		}, 0, fmt.Sprintf("Branch %s is already up to date (%s).", state.Review.Branch, githubsync.ShortSHA(snap.HeadSHA)), nil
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
		return store.SyncReviewRevisionResult{}, 0, "", err
	}
	if res.Synced {
		s.cancelActiveAuditsForReview(ctx, res.ID, res.Revision, fmt.Sprintf("superseded by revision %d", res.Revision))
		s.reviewHub.publish(&ReviewEvent{
			Event:    "revision.ready",
			ReviewID: res.ID,
			Revision: res.Revision,
			Status:   res.Status,
		})
		return res, snap.CommitCount, fmt.Sprintf("Synced Rev %d from branch %s (%s).", res.Revision, state.Review.Branch, githubsync.ShortSHA(res.HeadSHA)), nil
	}
	return res, 0, fmt.Sprintf("Branch %s is already up to date (%s).", state.Review.Branch, githubsync.ShortSHA(res.HeadSHA)), nil
}

func (s *Server) handleSyncReviewBranch(w http.ResponseWriter, r *http.Request) {
	reviewID := strings.TrimSpace(r.PathValue("id"))
	if reviewID == "" {
		writeError(w, badRequestError{msg: "review id is required"})
		return
	}
	res, commitCount, msg, err := s.syncReviewBranch(r.Context(), reviewID)
	if err != nil {
		writeError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, SyncReviewResponse{
		ReviewID:    res.ID,
		Revision:    res.Revision,
		HeadSHA:     res.HeadSHA,
		BaseSHA:     res.BaseSHA,
		Status:      res.Status,
		Synced:      res.Synced,
		UpToDate:    !res.Synced,
		CommitCount: commitCount,
		Message:     msg,
		URL:         s.reviewURL(r.Context(), r, reviewID),
	})
}

func (s *Server) saveReviewNotes(ctx context.Context, req *SaveReviewNotesRequest) (SaveReviewNotesResponse, error) {
	if req == nil {
		return SaveReviewNotesResponse{}, badRequestError{msg: "request is required"}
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
		return SaveReviewNotesResponse{}, err
	}
	s.reviewHub.noteAgentActivity(res.ID)
	s.reviewHub.publish(&ReviewEvent{
		Event:    "revision.ready",
		ReviewID: res.ID,
		Revision: res.Revision,
		Status:   res.Status,
	})
	if res.Revision == 1 {
		s.triggerRev1AutoAudit(res.ID) //nolint:contextcheck // background audit intentionally detaches from request context and uses server lifecycle context.
	}
	return SaveReviewNotesResponse{
		ReviewID: res.ID,
		Revision: res.Revision,
		Status:   res.Status,
		URL:      s.reviewURL(ctx, nil, res.ID),
		Coverage: res.Coverage,
	}, nil
}

func (s *Server) replyReviewComment(ctx context.Context, in *mcpReplyReviewCommentInput) (store.ReviewComment, error) {
	if in == nil {
		return store.ReviewComment{}, badRequestError{msg: "reply input is required"}
	}
	if in.CommentID <= 0 {
		return store.ReviewComment{}, badRequestError{msg: "positive comment_id is required"}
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
	s.reviewHub.noteAgentActivity(cleanID)
	s.reviewHub.publish(&ReviewEvent{
		Event:    "comment.replied",
		ReviewID: cleanID,
		Revision: reply.Revision,
		Comment:  &reply,
	})
	return reply, nil
}

func toMCPGetReviewResponse(reviewURL string, detail *store.ReviewDetail) MCPGetReviewResponse {
	files := make([]MCPReviewFileStats, 0, len(detail.Files))
	for i := range detail.Files {
		f := &detail.Files[i]
		hunks := []store.DiffHunk{}
		if f.ChangeType != store.FileChangeContext && f.OmittedReason == "" {
			hunks = store.ParseUnifiedDiffHunks(f.Path, f.UnifiedDiff)
		}
		files = append(files, MCPReviewFileStats{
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
	return MCPGetReviewResponse{
		URL:       reviewURL,
		Review:    detail.Review,
		Revisions: detail.Revisions,
		Revision:  detail.Revision,
		Files:     files,
		WhyNotes:  detail.WhyNotes,
		Comments:  detail.Comments,
	}
}
