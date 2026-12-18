package server

import (
	"bytes"
	"cmp"
	"context"
	json "encoding/json/v2"
	"errors"
	"fmt"
	"io"
	"log/slog"
	"net/http"
	"path"
	"slices"
	"strconv"
	"strings"
	"time"

	"go.temporal.io/sdk/temporal"

	"github.com/rustatian/krakozhia/internal/api"
	"github.com/rustatian/krakozhia/internal/reviewwf"
	"github.com/rustatian/krakozhia/internal/store"
)

// AuditWorkflowClient abstracts Temporal workflow orchestration so server handlers stay testable without a cluster.
type AuditWorkflowClient interface {
	StartAudit(ctx context.Context, workflowID string, in reviewwf.ReviewAuditInput) (string, string, error)
	RequestFollowup(ctx context.Context, workflowID, firstExecutionRunID string, req reviewwf.FollowupRequest) error
	RequestRetryReviewer(ctx context.Context, workflowID, firstExecutionRunID string, reviewer reviewwf.Reviewer) error
	SignalComplete(ctx context.Context, workflowID, runID, reason string) error
	CancelAudit(ctx context.Context, workflowID, firstExecutionRunID string) error
	WorkflowURL(workflowID, runID string) string
}

type mcpGetReviewFindingsInput struct {
	ReviewID string `json:"review_id" jsonschema:"Review ID (for example rev_0123456789abcdef)"`
	Revision int    `json:"revision,omitzero" jsonschema:"Optional revision filter; 0 returns the latest audit for the review"`
	AuditID  string `json:"audit_id,omitempty" jsonschema:"Optional explicit audit ID"`
}

type mcpChallengeReviewFindingInput struct {
	ReviewID   string                      `json:"review_id" jsonschema:"Review ID"`
	FindingID  int64                       `json:"finding_id" jsonschema:"Finding ID to challenge back to its reviewer (maximum 1 main-agent rebuttal round per finding)"`
	BodyMD     string                      `json:"body_md" jsonschema:"Evidence-backed pushback explaining why the finding may not hold or asking the reviewer to verify a specific code path"`
	References []store.ReviewCodeReference `json:"references,omitempty" jsonschema:"Optional verbatim code snippets supporting the challenge"`
}

type mcpChallengeReviewFindingOutput struct {
	Audit   store.ReviewAudit          `json:"audit"`
	Finding store.ReviewFinding        `json:"finding"`
	Message store.ReviewFindingMessage `json:"message"`
}

type mcpTriageReviewFindingsInput struct {
	ReviewID  string                              `json:"review_id" jsonschema:"Review ID"`
	AuditID   string                              `json:"audit_id" jsonschema:"Audit ID to triage"`
	SummaryMD string                              `json:"summary_md" jsonschema:"Concise triage summary for the human reviewer"`
	Decisions []store.ReviewFindingTriageDecision `json:"decisions" jsonschema:"Per-finding verdicts (confirmed or dismissed), optional likelihood override, optional duplicate_of_id, and main_agent_note"`
}

type mcpMarkFindingsFixedInput struct {
	ReviewID        string  `json:"review_id" jsonschema:"Review ID"`
	FindingIDs      []int64 `json:"finding_ids" jsonschema:"Finding IDs fixed in fixed_in_revision"`
	FixedInRevision int     `json:"fixed_in_revision" jsonschema:"Revision number containing the verified fixes"`
}

func wrapTemporalUpdateErr(action string, err error) error {
	if appErr, ok := errors.AsType[*temporal.ApplicationError](err); ok && appErr.Type() == reviewwf.ErrTypeUpdateRejected {
		return fmt.Errorf("%w: %s", store.ErrConflict, appErr.Message())
	}
	return fmt.Errorf("%s: %w", action, err)
}

func (s *Server) auditWorkflowURL(workflowID, runID string) string {
	if s.auditWF == nil {
		return ""
	}
	return s.auditWF.WorkflowURL(workflowID, runID)
}

func (s *Server) auditDetailResponse(detail *store.ReviewAuditDetail) api.ReviewAuditDetailResponse {
	return api.ReviewAuditDetailResponse{
		WorkflowURL:       s.auditWorkflowURL(detail.Audit.WorkflowID, detail.Audit.WorkflowRunID),
		ReviewAuditDetail: *detail,
	}
}

func (s *Server) publishAuditEvent(event, reviewID string, revision int, auditID, auditStatus string, findingID int64) {
	s.reviewHub.publish(&api.ReviewEvent{
		Event:       event,
		ReviewID:    reviewID,
		Revision:    revision,
		AuditID:     auditID,
		AuditStatus: auditStatus,
		FindingID:   findingID,
	})
}

func (s *Server) startReviewAudit(
	ctx context.Context,
	reviewID string,
	req *api.StartReviewAuditRequest,
	onlyIfFirst bool,
) (api.ReviewAuditDetailResponse, error) {
	if s.store == nil {
		return api.ReviewAuditDetailResponse{}, serviceUnavailableError{msg: "store unavailable"}
	}
	if s.auditWF == nil {
		return api.ReviewAuditDetailResponse{}, serviceUnavailableError{msg: "temporal audit workflow is not configured"}
	}
	if req == nil {
		req = &api.StartReviewAuditRequest{}
	}

	// Cancel any active audits on the same revision before launching a manual re-run.
	if !onlyIfFirst {
		s.cancelActiveAuditsForReview(ctx, reviewID, 0, "superseded by new audit run")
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
		return api.ReviewAuditDetailResponse{}, err
	}
	if !created.Created {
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
		}
		return api.ReviewAuditDetailResponse{}, fmt.Errorf("start temporal audit workflow: %w", err)
	}

	if err := s.store.SetReviewAuditWorkflowRun(ctx, created.Detail.Audit.ID, wfID, runID); err != nil {
		slog.Warn("record temporal workflow run id", "audit_id", created.Detail.Audit.ID, "error", err)
	} else {
		created.Detail.Audit.WorkflowID = wfID
		created.Detail.Audit.WorkflowRunID = runID
	}

	s.publishAuditEvent("audit.updated", created.Detail.Audit.ReviewID, created.Detail.Audit.Revision, created.Detail.Audit.ID, created.Detail.Audit.Status, 0)
	return s.auditDetailResponse(&created.Detail), nil
}

func (s *Server) triggerRev1AutoAudit(reviewID string) {
	if s.auditWF == nil || s.store == nil {
		return
	}
	s.startBackground(func(bgCtx context.Context) {
		runCtx, cancel := context.WithTimeout(bgCtx, 15*time.Second)
		defer cancel()
		_, err := s.startReviewAudit(runCtx, reviewID, &api.StartReviewAuditRequest{
			Revision: 1,
			Mode:     store.AuditModeFull,
		}, true)
		if err != nil && !errors.Is(err, store.ErrConflict) {
			slog.Warn("auto-start rev 1 review audit failed", "review_id", reviewID, "error", err)
		}
	})
}

func (s *Server) cancelActiveAuditsForReview(ctx context.Context, reviewID string, beforeRevision int, reason string) {
	if s.store == nil {
		return
	}
	cancelled, err := s.store.CancelActiveReviewAudits(ctx, reviewID, beforeRevision, reason)
	if err != nil {
		slog.Warn("cancel active review audits in store", "review_id", reviewID, "error", err)
		return
	}
	var toCancel []store.ReviewAudit
	for i := range cancelled {
		a := &cancelled[i]
		s.publishAuditEvent("audit.updated", a.ReviewID, a.Revision, a.ID, a.Status, 0)
		if s.auditWF != nil && a.WorkflowID != "" {
			toCancel = append(toCancel, *a)
		}
	}
	if len(toCancel) == 0 {
		return
	}
	// Detached from the HTTP request context so status updates return immediately; cancelled via Server.Close.
	s.startBackground(func(bgCtx context.Context) { //nolint:contextcheck // uses Server lifecycle bgCtx intentionally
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

func (s *Server) completeActiveAuditsForReview(ctx context.Context, reviewID, reason string) {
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
		s.publishAuditEvent("audit.updated", a.ReviewID, a.Revision, a.ID, a.Status, 0)
		if s.auditWF != nil && a.WorkflowID != "" {
			toComplete = append(toComplete, *a)
		}
	}
	if len(toComplete) == 0 {
		return
	}
	// Detached from the HTTP request context so approval returns immediately; cancelled via Server.Close.
	s.startBackground(func(bgCtx context.Context) { //nolint:contextcheck // uses Server lifecycle bgCtx intentionally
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

func decodeOptionalJSON(w http.ResponseWriter, r *http.Request, dst any) error {
	if r.Body == nil {
		return nil
	}
	raw, err := io.ReadAll(http.MaxBytesReader(w, r.Body, 4<<20))
	if err != nil {
		if _, ok := errors.AsType[*http.MaxBytesError](err); ok {
			return payloadTooLargeError{msg: "request body too large"}
		}
		return badRequestError{msg: fmt.Sprintf("read request body: %v", err)}
	}
	if len(bytes.TrimSpace(raw)) == 0 {
		return nil
	}
	if err := json.Unmarshal(raw, dst); err != nil {
		return badRequestError{msg: fmt.Sprintf("invalid json: %v", err)}
	}
	return nil
}

func (s *Server) handleStartReviewAudit(w http.ResponseWriter, r *http.Request) {
	reviewID := strings.TrimSpace(r.PathValue("id"))
	var req api.StartReviewAuditRequest
	if err := decodeOptionalJSON(w, r, &req); err != nil {
		writeError(w, err)
		return
	}
	res, err := s.startReviewAudit(r.Context(), reviewID, &req, false)
	if err != nil {
		writeError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, res)
}

func (s *Server) handleListReviewAudits(w http.ResponseWriter, r *http.Request) {
	reviewID := strings.TrimSpace(r.PathValue("id"))
	audits, err := s.store.ListReviewAudits(r.Context(), reviewID)
	if err != nil {
		writeError(w, err)
		return
	}
	latest, err := s.store.GetLatestReviewAudit(r.Context(), reviewID, 0)
	if err != nil {
		writeError(w, err)
		return
	}
	var latestResp *api.ReviewAuditDetailResponse
	if latest != nil {
		resp := s.auditDetailResponse(latest)
		latestResp = &resp
	}
	writeJSON(w, http.StatusOK, api.ListReviewAuditsResponse{
		Audits:      audits,
		LatestAudit: latestResp,
	})
}

func (s *Server) handleGetReviewAudit(w http.ResponseWriter, r *http.Request) {
	reviewID := strings.TrimSpace(r.PathValue("id"))
	auditID := strings.TrimSpace(r.PathValue("auditID"))
	detail, err := s.store.GetReviewAudit(r.Context(), reviewID, auditID)
	if err != nil {
		writeError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, s.auditDetailResponse(&detail))
}

func parseNonNegativeIntQuery(raw string) (int, error) {
	trimmed := strings.TrimSpace(raw)
	if trimmed == "" {
		return 0, nil
	}
	v, err := strconv.Atoi(trimmed)
	if err != nil || v < 0 {
		return 0, badRequestError{msg: "query parameter must be a non-negative integer"}
	}
	return v, nil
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

func (s *Server) buildReviewDetailResponse(r *http.Request, reviewID string, detail store.ReviewDetail) api.ReviewDetailResponse {
	var auditWFURL string
	if detail.LatestAudit != nil {
		auditWFURL = s.auditWorkflowURL(detail.LatestAudit.Audit.WorkflowID, detail.LatestAudit.Audit.WorkflowRunID)
	}
	return api.ReviewDetailResponse{
		URL:              s.reviewURL(r.Context(), r, reviewID),
		AuditWorkflowURL: auditWFURL,
		ReviewDetail:     detail,
	}
}

func (s *Server) handleGetReviewAuditContext(w http.ResponseWriter, r *http.Request) {
	if s.store == nil {
		writeError(w, serviceUnavailableError{msg: "store unavailable"})
		return
	}
	reviewID := strings.TrimSpace(r.PathValue("id"))
	q := r.URL.Query()
	revision, err := parseNonNegativeIntQuery(q.Get("revision"))
	if err != nil {
		writeError(w, err)
		return
	}
	baseRevision, err := parseNonNegativeIntQuery(q.Get("base_revision"))
	if err != nil {
		writeError(w, err)
		return
	}

	ctx := r.Context()
	detail, err := s.store.GetReview(ctx, reviewID, revision)
	if err != nil {
		writeError(w, err)
		return
	}

	resp := api.ReviewAuditContextResponse{
		ReviewDetail: s.buildReviewDetailResponse(r, reviewID, detail),
		Learnings:    []store.Learning{},
	}

	if baseRevision > 0 && baseRevision != detail.Revision.Revision {
		if baseDetail, baseErr := s.store.GetReview(ctx, reviewID, baseRevision); baseErr == nil {
			baseResp := s.buildReviewDetailResponse(r, reviewID, baseDetail)
			resp.BaseDetail = &baseResp
		} else if !errors.Is(baseErr, store.ErrNotFound) {
			writeError(w, baseErr)
			return
		}
		if priorAudit, priorErr := s.store.GetLatestReviewAudit(ctx, reviewID, baseRevision); priorErr == nil && priorAudit != nil {
			resp.PriorAudit = priorAudit
		} else if priorErr != nil && !errors.Is(priorErr, store.ErrNotFound) {
			writeError(w, priorErr)
			return
		}
	}

	if detail.Review.DesignDocID != "" {
		if doc, docErr := s.store.GetDocument(ctx, detail.Review.DesignDocID, 0); docErr == nil {
			resp.DesignDoc = &doc
		} else if !errors.Is(docErr, store.ErrNotFound) {
			writeError(w, docErr)
			return
		}
	}

	if gi, giErr := s.store.GetGlobalInstructions(ctx, 0); giErr == nil {
		resp.GlobalInstructions = &gi
	} else if !errors.Is(giErr, store.ErrNotFound) {
		writeError(w, giErr)
		return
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
		writeError(w, err)
		return
	}
	if learnings != nil {
		resp.Learnings = learnings
	}

	writeJSON(w, http.StatusOK, resp)
}

func (s *Server) cancelReviewAudit(ctx context.Context, reviewID, auditID, reason string) (store.ReviewAuditDetail, error) {
	detail, err := s.store.CancelReviewAudit(ctx, reviewID, auditID, cmp.Or(strings.TrimSpace(reason), "cancelled by user"))
	if err != nil {
		return store.ReviewAuditDetail{}, err
	}
	if s.auditWF != nil && detail.Audit.WorkflowID != "" {
		wfID, runID, audID := detail.Audit.WorkflowID, detail.Audit.WorkflowRunID, detail.Audit.ID
		s.startBackground(func(bgCtx context.Context) { //nolint:contextcheck // background Temporal cancel intentionally uses server lifecycle context instead of request context.
			cancelCtx, cancel := context.WithTimeout(bgCtx, 10*time.Second)
			defer cancel()
			if cErr := s.auditWF.CancelAudit(cancelCtx, wfID, runID); cErr != nil {
				slog.Warn("cancel temporal workflow", "audit_id", audID, "error", cErr)
			}
		})
	}
	s.publishAuditEvent("audit.updated", detail.Audit.ReviewID, detail.Audit.Revision, detail.Audit.ID, detail.Audit.Status, 0)
	return detail, nil
}

func (s *Server) handleCancelReviewAudit(w http.ResponseWriter, r *http.Request) {
	reviewID := strings.TrimSpace(r.PathValue("id"))
	auditID := strings.TrimSpace(r.PathValue("auditID"))
	var req api.CancelReviewAuditRequest
	if err := decodeOptionalJSON(w, r, &req); err != nil {
		writeError(w, err)
		return
	}
	detail, err := s.cancelReviewAudit(r.Context(), reviewID, auditID, req.Reason)
	if err != nil {
		writeError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, s.auditDetailResponse(&detail))
}

func (s *Server) handleUpdateReviewAuditRunStatus(w http.ResponseWriter, r *http.Request) {
	reviewID := strings.TrimSpace(r.PathValue("id"))
	auditID := strings.TrimSpace(r.PathValue("auditID"))
	reviewer := strings.TrimSpace(r.PathValue("reviewer"))
	var req api.UpdateReviewAuditRunRequest
	if err := decodeJSON(w, r, &req); err != nil {
		writeError(w, err)
		return
	}
	run, err := s.store.UpdateReviewAuditRunStatus(r.Context(), &store.UpdateReviewAuditRunInput{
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
		writeError(w, err)
		return
	}
	s.publishAuditEvent("audit.updated", reviewID, 0, auditID, run.Status, 0)
	writeJSON(w, http.StatusOK, run)
}

func (s *Server) handleCompleteReviewAuditRun(w http.ResponseWriter, r *http.Request) {
	reviewID := strings.TrimSpace(r.PathValue("id"))
	auditID := strings.TrimSpace(r.PathValue("auditID"))
	reviewer := strings.TrimSpace(r.PathValue("reviewer"))
	var req api.CompleteReviewAuditRunRequest
	if err := decodeJSON(w, r, &req); err != nil {
		writeError(w, err)
		return
	}
	detail, err := s.store.CompleteReviewAuditRun(r.Context(), &store.CompleteReviewAuditRunInput{
		ReviewID:  reviewID,
		AuditID:   auditID,
		Reviewer:  reviewer,
		SessionID: req.SessionID,
		SummaryMD: req.SummaryMD,
		Findings:  req.Findings,
	})
	if err != nil {
		writeError(w, err)
		return
	}
	s.publishAuditEvent("audit.updated", detail.Audit.ReviewID, detail.Audit.Revision, detail.Audit.ID, detail.Audit.Status, 0)
	writeJSON(w, http.StatusOK, s.auditDetailResponse(&detail))
}

func (s *Server) handleFailReviewAuditRun(w http.ResponseWriter, r *http.Request) {
	reviewID := strings.TrimSpace(r.PathValue("id"))
	auditID := strings.TrimSpace(r.PathValue("auditID"))
	reviewer := strings.TrimSpace(r.PathValue("reviewer"))
	var req api.FailReviewAuditRunRequest
	if err := decodeJSON(w, r, &req); err != nil {
		writeError(w, err)
		return
	}
	detail, err := s.store.FailReviewAuditRun(r.Context(), reviewID, auditID, reviewer, req.SessionID, req.ErrorMessage)
	if err != nil {
		writeError(w, err)
		return
	}
	s.publishAuditEvent("audit.updated", detail.Audit.ReviewID, detail.Audit.Revision, detail.Audit.ID, detail.Audit.Status, 0)
	writeJSON(w, http.StatusOK, s.auditDetailResponse(&detail))
}

func (s *Server) handleFinalizeReviewAudit(w http.ResponseWriter, r *http.Request) {
	reviewID := strings.TrimSpace(r.PathValue("id"))
	auditID := strings.TrimSpace(r.PathValue("auditID"))
	var req api.FinalizeReviewAuditRequest
	if err := decodeOptionalJSON(w, r, &req); err != nil {
		writeError(w, err)
		return
	}
	detail, err := s.store.FinalizeReviewAuditPassWithFailures(r.Context(), &store.FinalizeReviewAuditInput{
		ReviewID:        reviewID,
		AuditID:         auditID,
		FailedReviewers: req.FailedReviewers,
		RebuttalFailure: req.RebuttalFailure,
	})
	if err != nil {
		writeError(w, err)
		return
	}
	s.publishAuditEvent("audit.updated", detail.Audit.ReviewID, detail.Audit.Revision, detail.Audit.ID, detail.Audit.Status, 0)
	if detail.Audit.Status == store.AuditStatusAwaitingTriage {
		s.publishAuditEvent("agent_review.ready_for_triage", detail.Audit.ReviewID, detail.Audit.Revision, detail.Audit.ID, detail.Audit.Status, 0)
	}
	writeJSON(w, http.StatusOK, s.auditDetailResponse(&detail))
}

func (s *Server) retryReviewAuditRun(ctx context.Context, reviewID, auditID, reviewer string) (store.ReviewAuditDetail, error) {
	if s.auditWF == nil {
		return store.ReviewAuditDetail{}, serviceUnavailableError{msg: "temporal audit workflow is not configured"}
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
	s.publishAuditEvent("audit.updated", detail.Audit.ReviewID, detail.Audit.Revision, detail.Audit.ID, detail.Audit.Status, 0)
	return detail, nil
}

func (s *Server) handleRetryReviewAuditRun(w http.ResponseWriter, r *http.Request) {
	reviewID := strings.TrimSpace(r.PathValue("id"))
	auditID := strings.TrimSpace(r.PathValue("auditID"))
	reviewer := strings.TrimSpace(r.PathValue("reviewer"))
	detail, err := s.retryReviewAuditRun(r.Context(), reviewID, auditID, reviewer)
	if err != nil {
		writeError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, s.auditDetailResponse(&detail))
}

func (s *Server) askReviewFinding(ctx context.Context, reviewID, auditID string, findingID int64, bodyMD string) (store.ReviewAuditDetail, error) {
	if s.auditWF == nil {
		return store.ReviewAuditDetail{}, serviceUnavailableError{msg: "temporal audit workflow is not configured"}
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
	s.publishAuditEvent("audit.updated", res.Audit.ReviewID, res.Audit.Revision, res.Audit.ID, res.Audit.Status, res.Finding.ID)
	return s.store.GetReviewAudit(ctx, reviewID, res.Audit.ID)
}

func (s *Server) handleAskReviewFinding(w http.ResponseWriter, r *http.Request) {
	reviewID := strings.TrimSpace(r.PathValue("id"))
	auditID := strings.TrimSpace(r.PathValue("auditID"))
	findingID, err := strconv.ParseInt(strings.TrimSpace(r.PathValue("findingID")), 10, 64)
	if err != nil || findingID <= 0 {
		writeError(w, badRequestError{msg: "valid findingID is required"})
		return
	}
	var req api.AskReviewFindingRequest
	if err := decodeJSON(w, r, &req); err != nil {
		writeError(w, err)
		return
	}
	detail, err := s.askReviewFinding(r.Context(), reviewID, auditID, findingID, req.BodyMD)
	if err != nil {
		writeError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, s.auditDetailResponse(&detail))
}

func (s *Server) handleReplyReviewFinding(w http.ResponseWriter, r *http.Request) {
	reviewID := strings.TrimSpace(r.PathValue("id"))
	auditID := strings.TrimSpace(r.PathValue("auditID"))
	findingID, err := strconv.ParseInt(strings.TrimSpace(r.PathValue("findingID")), 10, 64)
	if err != nil || findingID <= 0 {
		writeError(w, badRequestError{msg: "valid findingID is required"})
		return
	}
	var req api.ReplyReviewFindingRequest
	if err := decodeJSON(w, r, &req); err != nil {
		writeError(w, err)
		return
	}
	detail, err := s.store.RecordReviewFindingReply(r.Context(), &store.RecordReviewFindingReplyInput{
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
		writeError(w, err)
		return
	}
	s.publishAuditEvent("audit.updated", detail.Audit.ReviewID, detail.Audit.Revision, detail.Audit.ID, detail.Audit.Status, findingID)
	if detail.Audit.Status == store.AuditStatusAwaitingTriage {
		s.publishAuditEvent("agent_review.ready_for_triage", detail.Audit.ReviewID, detail.Audit.Revision, detail.Audit.ID, detail.Audit.Status, findingID)
	}
	writeJSON(w, http.StatusOK, s.auditDetailResponse(&detail))
}

func (s *Server) setReviewFindingDecision(ctx context.Context, reviewID, auditID string, findingID int64, decision string) (store.ReviewAuditDetail, error) {
	detail, err := s.store.SetReviewFindingHumanDecision(ctx, &store.SetReviewFindingDecisionInput{
		ReviewID:  reviewID,
		AuditID:   auditID,
		FindingID: findingID,
		Decision:  decision,
	})
	if err != nil {
		return store.ReviewAuditDetail{}, err
	}
	s.publishAuditEvent("audit.updated", detail.Audit.ReviewID, detail.Audit.Revision, detail.Audit.ID, detail.Audit.Status, findingID)
	return detail, nil
}

func (s *Server) stageConfirmedReviewFindings(ctx context.Context, reviewID, auditID string) (store.ReviewAuditDetail, error) {
	detail, err := s.store.StageConfirmedReviewFindings(ctx, reviewID, auditID)
	if err != nil {
		return store.ReviewAuditDetail{}, err
	}
	s.publishAuditEvent("audit.updated", detail.Audit.ReviewID, detail.Audit.Revision, detail.Audit.ID, detail.Audit.Status, 0)
	return detail, nil
}

func (s *Server) finalizeReviewFixPlanEffects(detail *store.ReviewAuditDetail) {
	s.publishAuditEvent("audit.updated", detail.Audit.ReviewID, detail.Audit.Revision, detail.Audit.ID, detail.Audit.Status, 0)
	switch detail.Audit.Status {
	case store.AuditStatusFixesApproved:
		s.publishAuditEvent("findings.fix_approved", detail.Audit.ReviewID, detail.Audit.Revision, detail.Audit.ID, detail.Audit.Status, 0)
	case store.AuditStatusCompleted:
		if s.auditWF != nil && detail.Audit.WorkflowID != "" {
			wfID, runID, audID := detail.Audit.WorkflowID, detail.Audit.WorkflowRunID, detail.Audit.ID
			s.startBackground(func(bgCtx context.Context) {
				sigCtx, cancel := context.WithTimeout(bgCtx, 5*time.Second)
				defer cancel()
				if sigErr := s.auditWF.SignalComplete(sigCtx, wfID, runID, "no_fixes_needed"); sigErr != nil {
					slog.Warn("signal temporal audit complete", "audit_id", audID, "workflow_id", wfID, "reason", "no_fixes_needed", "error", sigErr)
				}
			})
		}
	}
}

func (s *Server) submitReviewFixPlan(ctx context.Context, reviewID, auditID string, approvedIDs []int64, useQueued bool) (store.ReviewAuditDetail, error) {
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
	s.finalizeReviewFixPlanEffects(&detail) //nolint:contextcheck // background Temporal completion signal intentionally uses server lifecycle context instead of request context.
	return detail, nil
}

func (s *Server) handleSetReviewFindingDecision(w http.ResponseWriter, r *http.Request) {
	reviewID := strings.TrimSpace(r.PathValue("id"))
	auditID := strings.TrimSpace(r.PathValue("auditID"))
	findingID, err := strconv.ParseInt(strings.TrimSpace(r.PathValue("findingID")), 10, 64)
	if err != nil || findingID <= 0 {
		writeError(w, badRequestError{msg: "valid findingID is required"})
		return
	}
	var req api.SetReviewFindingDecisionRequest
	if err := decodeJSON(w, r, &req); err != nil {
		writeError(w, err)
		return
	}
	detail, err := s.setReviewFindingDecision(r.Context(), reviewID, auditID, findingID, req.Decision)
	if err != nil {
		writeError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, s.auditDetailResponse(&detail))
}

func (s *Server) handleSubmitReviewFixPlan(w http.ResponseWriter, r *http.Request) {
	reviewID := strings.TrimSpace(r.PathValue("id"))
	auditID := strings.TrimSpace(r.PathValue("auditID"))
	var req api.SubmitReviewFixPlanRequest
	if err := decodeJSON(w, r, &req); err != nil {
		writeError(w, err)
		return
	}
	detail, err := s.submitReviewFixPlan(r.Context(), reviewID, auditID, req.ApprovedFindingIDs, false)
	if err != nil {
		writeError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, s.auditDetailResponse(&detail))
}

func (s *Server) getReviewFindingsMCP(ctx context.Context, in *mcpGetReviewFindingsInput) (api.ReviewAuditDetailResponse, error) {
	if in == nil || strings.TrimSpace(in.ReviewID) == "" {
		return api.ReviewAuditDetailResponse{}, badRequestError{msg: "review_id is required"}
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

func (s *Server) challengeReviewFindingMCP(ctx context.Context, in *mcpChallengeReviewFindingInput) (mcpChallengeReviewFindingOutput, error) {
	if in == nil {
		return mcpChallengeReviewFindingOutput{}, badRequestError{msg: "challenge input is required"}
	}
	if s.auditWF == nil {
		return mcpChallengeReviewFindingOutput{}, serviceUnavailableError{msg: "temporal audit workflow is not configured"}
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
	s.reviewHub.noteAgentActivity(res.Audit.ReviewID)
	s.publishAuditEvent("audit.updated", res.Audit.ReviewID, res.Audit.Revision, res.Audit.ID, res.Audit.Status, res.Finding.ID)
	return mcpChallengeReviewFindingOutput{
		Audit:   res.Audit,
		Finding: res.Finding,
		Message: res.Message,
	}, nil
}

func (s *Server) triageReviewFindingsMCP(ctx context.Context, in *mcpTriageReviewFindingsInput) (api.ReviewAuditDetailResponse, error) {
	if in == nil {
		return api.ReviewAuditDetailResponse{}, badRequestError{msg: "triage input is required"}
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
	s.reviewHub.noteAgentActivity(detail.Audit.ReviewID)
	s.publishAuditEvent("audit.updated", detail.Audit.ReviewID, detail.Audit.Revision, detail.Audit.ID, detail.Audit.Status, 0)
	return s.auditDetailResponse(&detail), nil
}

func (s *Server) markFindingsFixedMCP(ctx context.Context, in *mcpMarkFindingsFixedInput) (api.ReviewAuditDetailResponse, error) {
	if in == nil {
		return api.ReviewAuditDetailResponse{}, badRequestError{msg: "mark_findings_fixed input is required"}
	}
	detail, err := s.store.MarkReviewFindingsFixed(ctx, in.ReviewID, in.FindingIDs, in.FixedInRevision)
	if err != nil {
		return api.ReviewAuditDetailResponse{}, err
	}
	s.reviewHub.noteAgentActivity(detail.Audit.ReviewID)
	s.publishAuditEvent("audit.updated", detail.Audit.ReviewID, detail.Audit.Revision, detail.Audit.ID, detail.Audit.Status, 0)
	if detail.Audit.Status == store.AuditStatusCompleted && s.auditWF != nil && detail.Audit.WorkflowID != "" {
		sigCtx, cancel := context.WithTimeout(context.WithoutCancel(ctx), 5*time.Second)
		if sigErr := s.auditWF.SignalComplete(sigCtx, detail.Audit.WorkflowID, detail.Audit.WorkflowRunID, "fixes_verified"); sigErr != nil {
			slog.Warn("signal temporal audit complete", "audit_id", detail.Audit.ID, "workflow_id", detail.Audit.WorkflowID, "reason", "fixes_verified", "error", sigErr)
		}
		cancel()
	}
	return s.auditDetailResponse(&detail), nil
}
