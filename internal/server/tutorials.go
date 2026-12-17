package server

import (
	"archive/tar"
	"bytes"
	"cmp"
	"compress/gzip"
	"context"
	json "encoding/json/v2"
	"errors"
	"fmt"
	"io"
	"maps"
	"net/http"
	"slices"
	"strconv"
	"strings"
	"time"
	"unicode"

	"github.com/rustatian/krakozhia/internal/store"
)

const defaultClaimStaleSeconds = 300

// TutorialSummaryResponse extends store.TutorialSummary with its clickable browser URL.
type TutorialSummaryResponse struct {
	URL string `json:"url"`
	store.TutorialSummary
}

// TutorialDetailResponse returns a complete tutorial along with its clickable URL.
type TutorialDetailResponse struct {
	URL string `json:"url"`
	store.TutorialDetail
}

// TutorialStepFilesResponse returns the file snapshots for a single tutorial step.
type TutorialStepFilesResponse struct {
	TutorialID string               `json:"tutorial_id"`
	StepIndex  int                  `json:"step_index"`
	Files      []store.TutorialFile `json:"files"`
}

func (s *Server) handleGetTutorialStepFiles(w http.ResponseWriter, r *http.Request) {
	id := strings.TrimSpace(r.PathValue("id"))
	stepIndex, err := strconv.Atoi(strings.TrimSpace(r.PathValue("stepIndex")))
	if err != nil || stepIndex < 0 {
		writeError(w, badRequestError{msg: "stepIndex must be a non-negative integer"})
		return
	}
	files, status, err := s.store.GetTutorialStepFiles(r.Context(), id, stepIndex)
	if err != nil {
		writeError(w, err)
		return
	}
	if status == store.TutorialStatusReady {
		w.Header().Set("Cache-Control", "private, max-age=300")
	} else {
		w.Header().Set("Cache-Control", "no-store")
	}
	writeJSON(w, http.StatusOK, TutorialStepFilesResponse{
		TutorialID: id,
		StepIndex:  stepIndex,
		Files:      files,
	})
}

// PushTutorialStepsRequest uploads deterministic git-commit steps for a tutorial.
type PushTutorialStepsRequest struct {
	ClaimToken string                          `json:"claim_token,omitempty"`
	Steps      []store.TutorialStepUploadInput `json:"steps"`
}

// PushTutorialStepsResponse returns the uploaded step manifests and tutorial URL.
type PushTutorialStepsResponse struct {
	TutorialID string                       `json:"tutorial_id"`
	URL        string                       `json:"url"`
	Steps      []store.TutorialStepManifest `json:"steps"`
}

// ClaimTutorialRequest claims a queued or stale-generating tutorial for a worker.
type ClaimTutorialRequest struct {
	WorkerID          string `json:"worker_id"`
	StaleAfterSeconds int    `json:"stale_after_seconds,omitzero"`
}

// ClaimTutorialResponse reports whether the caller acquired the tutorial lease.
type ClaimTutorialResponse struct {
	Claimed  bool           `json:"claimed"`
	Tutorial store.Tutorial `json:"tutorial"`
}

// HeartbeatTutorialRequest refreshes a worker's active lease on a tutorial.
type HeartbeatTutorialRequest struct {
	WorkerID             string `json:"worker_id"`
	ClaimToken           string `json:"claim_token,omitempty"`
	StatusMessage        string `json:"status_message,omitempty"`
	SourceConversationID string `json:"source_conversation_id,omitempty"`
}

// UpdateTutorialStatusRequest updates a tutorial's generation stage, error, or conversation ID.
type UpdateTutorialStatusRequest struct {
	TutorialID           string `json:"tutorial_id"`
	Status               string `json:"status"`
	StatusMessage        string `json:"status_message,omitempty"`
	ErrorMessage         string `json:"error_message,omitempty"`
	SourceConversationID string `json:"source_conversation_id,omitempty"`
	ClaimToken           string `json:"claim_token,omitempty"`
}

// SaveTutorialNotesResponse returns the promoted tutorial URL and counts.
type SaveTutorialNotesResponse struct {
	TutorialID   string `json:"tutorial_id"`
	Status       string `json:"status"`
	URL          string `json:"url"`
	StepCount    int    `json:"step_count"`
	SectionCount int    `json:"section_count"`
	NoteCount    int    `json:"note_count"`
}

// RequestTutorialFromReviewRequest triggers Learn this PR for an existing ready review.
type RequestTutorialFromReviewRequest struct {
	FocusPrompt string `json:"focus_prompt,omitempty"`
}

// BrowserTutorialStepCompletedRequest toggles persistent step completion state.
type BrowserTutorialStepCompletedRequest struct {
	Completed bool `json:"completed"`
}

// BrowserCreateTutorialCommentRequest creates a human question thread or reply inside a tutorial.
type BrowserCreateTutorialCommentRequest struct {
	StepIndex int    `json:"step_index"`
	ParentID  *int64 `json:"parent_id,omitzero"`
	FilePath  string `json:"file_path,omitempty"`
	Side      string `json:"side,omitempty"`
	StartLine int    `json:"start_line,omitzero"`
	EndLine   int    `json:"end_line,omitzero"`
	Body      string `json:"body"`
}

// MCPTutorialStepStats summarizes one step in a compact get_tutorial response without raw file contents.
type MCPTutorialStepStats struct {
	StepIndex int                          `json:"step_index"`
	Title     string                       `json:"title"`
	SummaryMD string                       `json:"summary_md,omitempty"`
	CommitSHA string                       `json:"commit_sha,omitempty"`
	Completed bool                         `json:"completed"`
	Sections  []store.TutorialSection      `json:"sections,omitempty"`
	Checks    []store.TutorialCheck        `json:"checks,omitempty"`
	Files     []store.TutorialFileManifest `json:"files,omitempty"`
}

// MCPGetTutorialResponse returns tutorial metadata, overview, scope, step stats, notes, and comments.
type MCPGetTutorialResponse struct {
	URL      string                        `json:"url"`
	Tutorial store.Tutorial                `json:"tutorial"`
	Steps    []MCPTutorialStepStats        `json:"steps"`
	Notes    []store.TutorialNote          `json:"notes"`
	Comments []store.TutorialCommentThread `json:"comments"`
}

type mcpGetTutorialInput struct {
	TutorialID string `json:"tutorial_id" jsonschema:"Tutorial ID (for example tut_0123456789abcdef)"`
}

type mcpGetTutorialCommentsInput struct {
	TutorialID string `json:"tutorial_id" jsonschema:"Tutorial ID"`
	StepIndex  *int   `json:"step_index,omitzero" jsonschema:"Optional step index filter"`
	Status     string `json:"status,omitempty" jsonschema:"Optional status filter: open (default), addressed, resolved, or all"`
}

type mcpGetTutorialCommentsOutput struct {
	Threads []store.TutorialCommentThread `json:"threads"`
}

type mcpReplyTutorialCommentInput struct {
	TutorialID string                      `json:"tutorial_id" jsonschema:"Tutorial ID"`
	CommentID  int64                       `json:"comment_id" jsonschema:"Root question thread ID to reply to"`
	Body       string                      `json:"body" jsonschema:"Answer Markdown text"`
	Status     string                      `json:"status,omitempty" jsonschema:"Updated status for the parent thread: addressed (default), open, or resolved"`
	References []store.ReviewCodeReference `json:"references,omitempty" jsonschema:"Optional code references from the tutorial or source PR"`
}

func decodeTutorialJSON(w http.ResponseWriter, r *http.Request, dst any, allowEmpty bool) error {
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
		reader = gz
	default:
		return badRequestError{msg: fmt.Sprintf("unsupported Content-Encoding %q", enc)}
	}

	raw, err := io.ReadAll(io.LimitReader(reader, maxReviewUncompressedBytes+1))
	if err != nil {
		if _, ok := errors.AsType[*http.MaxBytesError](err); ok {
			return payloadTooLargeError{msg: "request body too large"}
		}
		return badRequestError{msg: fmt.Sprintf("invalid request body: %v", err)}
	}
	if len(raw) > maxReviewUncompressedBytes {
		return payloadTooLargeError{msg: "decompressed request body too large"}
	}
	if len(bytes.TrimSpace(raw)) == 0 {
		if allowEmpty {
			return nil
		}
		return badRequestError{msg: "invalid json: empty body"}
	}
	if err := json.Unmarshal(raw, dst); err != nil {
		return badRequestError{msg: fmt.Sprintf("invalid json: %v", err)}
	}
	return nil
}

func (s *Server) handleCreateTutorial(w http.ResponseWriter, r *http.Request) {
	var req store.CreateTutorialInput
	if err := decodeTutorialJSON(w, r, &req, false); err != nil {
		writeError(w, err)
		return
	}
	created, err := s.store.CreateTutorial(r.Context(), &req)
	if err != nil {
		writeError(w, err)
		return
	}
	if created.Status == store.TutorialStatusRequested {
		s.tutorialHub.publish(&TutorialEvent{
			Event:         "tutorial.requested",
			TutorialID:    created.ID,
			ReviewID:      created.ReviewID,
			Project:       created.Project,
			Status:        created.Status,
			StatusMessage: created.StatusMessage,
		})
	}
	writeJSON(w, http.StatusOK, TutorialSummaryResponse{
		URL:      s.tutorialURL(r.Context(), r, created.ID),
		Tutorial: created,
	})
}

func (s *Server) handlePushTutorialSteps(w http.ResponseWriter, r *http.Request) {
	tutorialID := strings.TrimSpace(r.PathValue("id"))
	var req PushTutorialStepsRequest
	if err := decodeTutorialJSON(w, r, &req, false); err != nil {
		writeError(w, err)
		return
	}
	manifests, err := s.store.ReplaceTutorialSteps(r.Context(), tutorialID, req.ClaimToken, req.Steps)
	if err != nil {
		writeError(w, err)
		return
	}
	s.tutorialHub.noteWorkerActivity(tutorialID)
	writeJSON(w, http.StatusOK, PushTutorialStepsResponse{
		TutorialID: tutorialID,
		URL:        s.tutorialURL(r.Context(), r, tutorialID),
		Steps:      manifests,
	})
}

const maxClaimStaleSeconds = 24 * 60 * 60

func (s *Server) handleClaimTutorial(w http.ResponseWriter, r *http.Request) {
	tutorialID := strings.TrimSpace(r.PathValue("id"))
	var req ClaimTutorialRequest
	if err := decodeTutorialJSON(w, r, &req, false); err != nil {
		writeError(w, err)
		return
	}
	staleSec := cmp.Or(req.StaleAfterSeconds, defaultClaimStaleSeconds)
	if staleSec < 1 || staleSec > maxClaimStaleSeconds {
		writeError(w, badRequestError{msg: fmt.Sprintf("stale_after_seconds must be between 1 and %d", maxClaimStaleSeconds)})
		return
	}
	tut, claimed, err := s.store.ClaimTutorial(r.Context(), tutorialID, req.WorkerID, time.Duration(staleSec)*time.Second)
	if err != nil {
		writeError(w, err)
		return
	}
	if claimed {
		s.tutorialHub.publish(&TutorialEvent{
			Event:         "tutorial.status",
			TutorialID:    tut.ID,
			ReviewID:      tut.ReviewID,
			Project:       tut.Project,
			Status:        tut.Status,
			StatusMessage: tut.StatusMessage,
		})
	}
	writeJSON(w, http.StatusOK, ClaimTutorialResponse{
		Claimed:  claimed,
		Tutorial: tut,
	})
}

func (s *Server) handleHeartbeatTutorial(w http.ResponseWriter, r *http.Request) {
	tutorialID := strings.TrimSpace(r.PathValue("id"))
	var req HeartbeatTutorialRequest
	if err := decodeTutorialJSON(w, r, &req, false); err != nil {
		writeError(w, err)
		return
	}
	if err := s.store.HeartbeatTutorial(r.Context(), tutorialID, req.WorkerID, req.ClaimToken, req.StatusMessage, req.SourceConversationID); err != nil {
		writeError(w, err)
		return
	}
	if strings.TrimSpace(req.StatusMessage) != "" {
		s.tutorialHub.publish(&TutorialEvent{
			Event:         "tutorial.status",
			TutorialID:    tutorialID,
			Status:        store.TutorialStatusGenerating,
			StatusMessage: strings.TrimSpace(req.StatusMessage),
		})
	}
	writeJSON(w, http.StatusOK, map[string]string{"status": "ok"})
}

func (s *Server) handleUpdateTutorialStatus(w http.ResponseWriter, r *http.Request) {
	tutorialID := strings.TrimSpace(r.PathValue("id"))
	var req UpdateTutorialStatusRequest
	if err := decodeTutorialJSON(w, r, &req, false); err != nil {
		writeError(w, err)
		return
	}
	req.TutorialID = tutorialID
	updated, err := s.updateTutorialStatus(r.Context(), &req)
	if err != nil {
		writeError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, updated)
}

func (s *Server) handleListTutorials(w http.ResponseWriter, r *http.Request) {
	q := r.URL.Query()
	rows, err := s.store.ListTutorials(r.Context(), &store.TutorialFilter{
		Project:  strings.TrimSpace(q.Get("project")),
		ReviewID: strings.TrimSpace(q.Get("review_id")),
		Status:   strings.TrimSpace(q.Get("status")),
		Limit:    parseIntQuery(q.Get("limit"), 50),
	})
	if err != nil {
		writeError(w, err)
		return
	}
	out := make([]TutorialSummaryResponse, 0, len(rows))
	for i := range rows {
		row := &rows[i]
		out = append(out, TutorialSummaryResponse{
			URL:             s.tutorialURL(r.Context(), r, row.ID),
			TutorialSummary: *row,
		})
	}
	writeJSON(w, http.StatusOK, map[string]any{"tutorials": out})
}

func (s *Server) handleGetTutorial(w http.ResponseWriter, r *http.Request) {
	id := strings.TrimSpace(r.PathValue("id"))
	detail, err := s.store.GetTutorial(r.Context(), id)
	if err != nil {
		writeError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, TutorialDetailResponse{
		URL:            s.tutorialURL(r.Context(), r, id),
		TutorialDetail: detail,
	})
}

func (s *Server) handleDeleteTutorial(w http.ResponseWriter, r *http.Request) {
	id := strings.TrimSpace(r.PathValue("id"))
	if id == "" {
		writeError(w, badRequestError{msg: "tutorial id is required"})
		return
	}
	if err := s.store.DeleteTutorial(r.Context(), id); err != nil {
		writeError(w, err)
		return
	}
	s.tutorialHub.publish(&TutorialEvent{
		Event:      "tutorial.deleted",
		TutorialID: id,
	})
	writeJSON(w, http.StatusOK, map[string]string{"deleted": id})
}

func (s *Server) requestTutorialFromReview(ctx context.Context, reviewID, focusPrompt string) (store.Tutorial, error) {
	created, err := s.store.RequestTutorialFromReview(ctx, reviewID, focusPrompt)
	if err != nil {
		return store.Tutorial{}, err
	}
	s.tutorialHub.publish(&TutorialEvent{
		Event:         "tutorial.requested",
		TutorialID:    created.ID,
		ReviewID:      created.ReviewID,
		Project:       created.Project,
		Status:        created.Status,
		StatusMessage: created.StatusMessage,
	})
	return created, nil
}

func (s *Server) handleBrowserRequestTutorialFromReview(w http.ResponseWriter, r *http.Request) {
	reviewID := strings.TrimSpace(r.PathValue("reviewID"))
	var req RequestTutorialFromReviewRequest
	if err := decodeTutorialJSON(w, r, &req, true); err != nil {
		writeError(w, err)
		return
	}
	created, err := s.requestTutorialFromReview(r.Context(), reviewID, req.FocusPrompt)
	if err != nil {
		writeError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, TutorialSummaryResponse{
		URL:      s.tutorialURL(r.Context(), r, created.ID),
		Tutorial: created,
	})
}

func (s *Server) retryTutorial(ctx context.Context, tutorialID string) (store.Tutorial, error) {
	updated, err := s.store.RetryTutorial(ctx, tutorialID)
	if err != nil {
		return store.Tutorial{}, err
	}
	s.tutorialHub.publish(&TutorialEvent{
		Event:         "tutorial.requested",
		TutorialID:    updated.ID,
		ReviewID:      updated.ReviewID,
		Project:       updated.Project,
		Status:        updated.Status,
		StatusMessage: updated.StatusMessage,
	})
	return updated, nil
}

func (s *Server) handleBrowserRetryTutorial(w http.ResponseWriter, r *http.Request) {
	updated, err := s.retryTutorial(r.Context(), strings.TrimSpace(r.PathValue("id")))
	if err != nil {
		writeError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, updated)
}

func (s *Server) cancelTutorial(ctx context.Context, tutorialID string) (store.Tutorial, error) {
	updated, err := s.store.CancelTutorial(ctx, tutorialID)
	if err != nil {
		return store.Tutorial{}, err
	}
	s.tutorialHub.publish(&TutorialEvent{
		Event:         "tutorial.cancelled",
		TutorialID:    updated.ID,
		ReviewID:      updated.ReviewID,
		Project:       updated.Project,
		Status:        updated.Status,
		StatusMessage: updated.StatusMessage,
	})
	return updated, nil
}

func (s *Server) handleBrowserCancelTutorial(w http.ResponseWriter, r *http.Request) {
	updated, err := s.cancelTutorial(r.Context(), strings.TrimSpace(r.PathValue("id")))
	if err != nil {
		writeError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, updated)
}

func (s *Server) setTutorialStepCompleted(ctx context.Context, tutorialID string, stepIndex int, completed bool) (store.TutorialStep, error) {
	step, err := s.store.SetTutorialStepCompleted(ctx, tutorialID, stepIndex, completed)
	if err != nil {
		return store.TutorialStep{}, err
	}
	s.tutorialHub.publish(&TutorialEvent{
		Event:      "step.completed",
		TutorialID: tutorialID,
		StepIndex:  new(step.StepIndex),
		Completed:  new(step.Completed),
	})
	return step, nil
}

func (s *Server) handleBrowserSetTutorialStepCompleted(w http.ResponseWriter, r *http.Request) {
	tutorialID := strings.TrimSpace(r.PathValue("id"))
	stepIndex, err := strconv.Atoi(strings.TrimSpace(r.PathValue("stepIndex")))
	if err != nil || stepIndex < 0 {
		writeError(w, badRequestError{msg: "valid non-negative step_index is required"})
		return
	}
	var req BrowserTutorialStepCompletedRequest
	if err := decodeTutorialJSON(w, r, &req, false); err != nil {
		writeError(w, err)
		return
	}
	step, err := s.setTutorialStepCompleted(r.Context(), tutorialID, stepIndex, req.Completed)
	if err != nil {
		writeError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, step)
}

func (s *Server) createTutorialComment(ctx context.Context, in *store.AddTutorialCommentInput) (store.TutorialComment, error) {
	if in.ParentID != nil {
		in.SetParentStatus = store.CommentStatusOpen
	}
	if strings.TrimSpace(in.Side) == "" {
		if strings.TrimSpace(in.FilePath) == "" {
			in.Side = store.TutorialCommentSideGeneral
		} else {
			in.Side = store.TutorialCommentSideFile
		}
	}
	in.Author = store.CommentAuthorHuman
	created, err := s.store.AddTutorialComment(ctx, in)
	if err != nil {
		return store.TutorialComment{}, err
	}
	evType := "tutorial.comment.created"
	if in.ParentID != nil {
		evType = "comment.replied"
	}
	s.tutorialHub.publish(&TutorialEvent{
		Event:        evType,
		TutorialID:   created.TutorialID,
		StepIndex:    new(created.StepIndex),
		Comment:      &created,
		AfterComment: created.ID,
	})
	return created, nil
}

func (s *Server) handleBrowserCreateTutorialComment(w http.ResponseWriter, r *http.Request) {
	tutorialID := strings.TrimSpace(r.PathValue("id"))
	var req BrowserCreateTutorialCommentRequest
	if err := decodeTutorialJSON(w, r, &req, false); err != nil {
		writeError(w, err)
		return
	}
	created, err := s.createTutorialComment(r.Context(), &store.AddTutorialCommentInput{
		TutorialID: tutorialID,
		StepIndex:  req.StepIndex,
		ParentID:   req.ParentID,
		FilePath:   req.FilePath,
		Side:       cmp.Or(strings.TrimSpace(req.Side), store.TutorialCommentSideFile),
		StartLine:  req.StartLine,
		EndLine:    req.EndLine,
		Body:       req.Body,
	})
	if err != nil {
		writeError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, created)
}

func (s *Server) updateTutorialCommentStatus(ctx context.Context, tutorialID string, commentID int64, status string) (store.TutorialComment, error) {
	cleanStatus := strings.TrimSpace(status)
	if cleanStatus != store.CommentStatusResolved && cleanStatus != store.CommentStatusOpen {
		return store.TutorialComment{}, fmt.Errorf("%w: status must be resolved or open", store.ErrInvalidInput)
	}
	updated, err := s.store.UpdateTutorialCommentStatus(ctx, tutorialID, commentID, cleanStatus)
	if err != nil {
		return store.TutorialComment{}, err
	}
	s.tutorialHub.publish(&TutorialEvent{
		Event:      "comment.status",
		TutorialID: tutorialID,
		StepIndex:  new(updated.StepIndex),
		Status:     updated.Status,
		Comment:    &updated,
	})
	return updated, nil
}

func (s *Server) handleBrowserUpdateTutorialCommentStatus(w http.ResponseWriter, r *http.Request) {
	tutorialID := strings.TrimSpace(r.PathValue("id"))
	commentID, err := strconv.ParseInt(strings.TrimSpace(r.PathValue("commentID")), 10, 64)
	if err != nil || commentID <= 0 {
		writeError(w, badRequestError{msg: "valid comment_id is required"})
		return
	}
	var req BrowserCommentStatusRequest
	if err := decodeTutorialJSON(w, r, &req, false); err != nil {
		writeError(w, err)
		return
	}
	updated, err := s.updateTutorialCommentStatus(r.Context(), tutorialID, commentID, req.Status)
	if err != nil {
		writeError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, updated)
}

func (s *Server) handleDownloadTutorialArchive(w http.ResponseWriter, r *http.Request) {
	tutorialID := strings.TrimSpace(r.PathValue("id"))
	detail, err := s.store.GetTutorial(r.Context(), tutorialID)
	if err != nil {
		writeError(w, err)
		return
	}
	if len(detail.Steps) == 0 {
		writeError(w, badRequestError{msg: "tutorial has no uploaded steps"})
		return
	}

	targetStep := detail.Steps[len(detail.Steps)-1].StepIndex
	if rawStep := strings.TrimSpace(r.URL.Query().Get("step")); rawStep != "" {
		parsed, err := strconv.Atoi(rawStep)
		if err != nil || parsed < 0 || parsed > detail.Steps[len(detail.Steps)-1].StepIndex {
			writeError(w, badRequestError{msg: "invalid step query parameter"})
			return
		}
		targetStep = parsed
	}

	archiveBytes, filename, err := buildTutorialArchiveTarGz(&detail, targetStep)
	if err != nil {
		writeError(w, err)
		return
	}
	w.Header().Set("Content-Type", "application/gzip")
	w.Header().Set("X-Content-Type-Options", "nosniff")
	w.Header().Set("Content-Disposition", fmt.Sprintf(`attachment; filename="%s.tar.gz"`, filename))
	w.Header().Set("Content-Length", strconv.Itoa(len(archiveBytes)))
	_, _ = w.Write(archiveBytes) //nolint:gosec // binary application/gzip attachment served with nosniff.
}

func buildTutorialArchiveTarGz(detail *store.TutorialDetail, targetStep int) ([]byte, string, error) {
	tree := make(map[string]string)
	for i := range detail.Files {
		f := &detail.Files[i]
		if f.StepIndex > targetStep {
			continue
		}
		cleanPath, err := store.ValidateRelativePath(f.Path)
		if err != nil {
			return nil, "", err
		}
		if f.ChangeType == store.FileChangeDeleted {
			delete(tree, cleanPath)
			continue
		}
		tree[cleanPath] = f.AfterContent
	}

	slug := sanitizeArchiveSlug(detail.Tutorial.Title, detail.Tutorial.ID)
	modTime := detail.Tutorial.UpdatedAt.UTC()
	if modTime.IsZero() {
		modTime = time.Unix(0, 0).UTC()
	}

	var buf bytes.Buffer
	gw := gzip.NewWriter(&buf)
	tw := tar.NewWriter(gw)

	for _, relPath := range slices.Sorted(maps.Keys(tree)) {
		content := tree[relPath]
		mode := int64(0o644)
		if strings.HasSuffix(relPath, ".sh") {
			mode = 0o755
		}
		hdr := &tar.Header{
			Name:     slug + "/" + relPath,
			Mode:     mode,
			Size:     int64(len(content)),
			ModTime:  modTime,
			Typeflag: tar.TypeReg,
		}
		if err := tw.WriteHeader(hdr); err != nil {
			return nil, "", err
		}
		if _, err := io.WriteString(tw, content); err != nil {
			return nil, "", err
		}
	}
	if err := tw.Close(); err != nil {
		return nil, "", err
	}
	if err := gw.Close(); err != nil {
		return nil, "", err
	}
	return buf.Bytes(), slug, nil
}

func sanitizeArchiveSlug(title, fallback string) string {
	var b strings.Builder
	lastDash := false
	for _, r := range strings.ToLower(strings.TrimSpace(title)) {
		switch {
		case (r >= 'a' && r <= 'z') || (r >= '0' && r <= '9'):
			b.WriteRune(r)
			lastDash = false
		case r == '-' || r == '_' || unicode.IsSpace(r):
			if b.Len() > 0 && !lastDash {
				b.WriteByte('-')
				lastDash = true
			}
		}
		if b.Len() >= 48 {
			break
		}
	}
	slug := strings.Trim(b.String(), "-")
	if slug == "" {
		return fallback
	}
	return slug
}

func (s *Server) saveTutorialNotes(ctx context.Context, req *store.SaveTutorialNotesInput) (SaveTutorialNotesResponse, error) {
	if req == nil {
		return SaveTutorialNotesResponse{}, badRequestError{msg: "request is required"}
	}
	res, err := s.store.SaveTutorialNotes(ctx, req)
	if err != nil {
		return SaveTutorialNotesResponse{}, err
	}
	s.tutorialHub.noteWorkerActivity(res.ID)
	s.tutorialHub.publish(&TutorialEvent{
		Event:         "tutorial.status",
		TutorialID:    res.ID,
		Status:        res.Status,
		StatusMessage: "ready",
	})
	return SaveTutorialNotesResponse{
		TutorialID:   res.ID,
		Status:       res.Status,
		URL:          s.tutorialURL(ctx, nil, res.ID),
		StepCount:    res.StepCount,
		SectionCount: res.SectionCount,
		NoteCount:    res.NoteCount,
	}, nil
}

func (s *Server) updateTutorialStatus(ctx context.Context, req *UpdateTutorialStatusRequest) (store.Tutorial, error) {
	if req == nil {
		return store.Tutorial{}, badRequestError{msg: "request is required"}
	}
	updated, err := s.store.UpdateTutorialStatus(ctx, &store.UpdateTutorialStatusInput{
		TutorialID:           req.TutorialID,
		Status:               req.Status,
		StatusMessage:        req.StatusMessage,
		ErrorMessage:         req.ErrorMessage,
		SourceConversationID: req.SourceConversationID,
		ClaimToken:           req.ClaimToken,
	})
	if err != nil {
		return store.Tutorial{}, err
	}
	if updated.Status != store.TutorialStatusGenerating {
		s.tutorialHub.clearReplying(updated.ID)
	}
	s.tutorialHub.publish(&TutorialEvent{
		Event:         "tutorial.status",
		TutorialID:    updated.ID,
		ReviewID:      updated.ReviewID,
		Project:       updated.Project,
		Status:        updated.Status,
		StatusMessage: updated.StatusMessage,
		ErrorMessage:  updated.ErrorMessage,
	})
	return updated, nil
}

func (s *Server) replyTutorialComment(ctx context.Context, in *mcpReplyTutorialCommentInput) (store.TutorialComment, error) {
	if in == nil {
		return store.TutorialComment{}, badRequestError{msg: "reply input is required"}
	}
	if in.CommentID <= 0 {
		return store.TutorialComment{}, badRequestError{msg: "positive comment_id is required"}
	}
	cleanID := strings.TrimSpace(in.TutorialID)
	cleanStatus := cmp.Or(strings.TrimSpace(in.Status), store.CommentStatusAddressed)
	reply, err := s.store.AddTutorialComment(ctx, &store.AddTutorialCommentInput{
		TutorialID:      cleanID,
		ParentID:        new(in.CommentID),
		Author:          store.CommentAuthorAgent,
		Body:            in.Body,
		References:      in.References,
		SetParentStatus: cleanStatus,
	})
	if err != nil {
		return store.TutorialComment{}, err
	}
	s.tutorialHub.noteWorkerActivity(cleanID)
	s.tutorialHub.publish(&TutorialEvent{
		Event:      "comment.replied",
		TutorialID: cleanID,
		StepIndex:  new(reply.StepIndex),
		Comment:    &reply,
	})
	return reply, nil
}

func toMCPGetTutorialResponse(tutorialURL string, detail *store.TutorialDetail) MCPGetTutorialResponse {
	filesByStep := make(map[int][]store.TutorialFileManifest)
	for i := range detail.Files {
		f := &detail.Files[i]
		lineCount := store.CountLines(f.AfterContent)
		if f.ChangeType == store.FileChangeDeleted {
			lineCount = store.CountLines(f.BeforeContent)
		}
		filesByStep[f.StepIndex] = append(filesByStep[f.StepIndex], store.TutorialFileManifest{
			Path:         f.Path,
			ChangeType:   f.ChangeType,
			Language:     f.Language,
			LineCount:    lineCount,
			AddedLines:   f.AddedLines,
			DeletedLines: f.DeletedLines,
		})
	}
	steps := make([]MCPTutorialStepStats, 0, len(detail.Steps))
	for i := range detail.Steps {
		st := &detail.Steps[i]
		steps = append(steps, MCPTutorialStepStats{
			StepIndex: st.StepIndex,
			Title:     st.Title,
			SummaryMD: st.SummaryMD,
			CommitSHA: st.CommitSHA,
			Completed: st.Completed,
			Sections:  st.Sections,
			Checks:    st.Checks,
			Files:     filesByStep[st.StepIndex],
		})
	}
	return MCPGetTutorialResponse{
		URL:      tutorialURL,
		Tutorial: detail.Tutorial,
		Steps:    steps,
		Notes:    detail.Notes,
		Comments: detail.Comments,
	}
}
