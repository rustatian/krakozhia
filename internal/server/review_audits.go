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
	"strconv"
	"strings"
	"time"

	"github.com/rustatian/krakozhia/internal/reviewwf"
	"github.com/rustatian/krakozhia/internal/store"
)

// AuditWorkflowClient abstracts Temporal workflow orchestration so server handlers stay testable without a cluster.
type AuditWorkflowClient interface {
	StartAudit(ctx context.Context, workflowID string, in reviewwf.ReviewAuditInput) (string, string, error)
	SignalFollowup(ctx context.Context, workflowID, runID string, sig reviewwf.FollowupSignal) error
	SignalRetryReviewer(ctx context.Context, workflowID, runID, reviewer string) error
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

func (s *Server) auditWorkflowURL(workflowID, runID string) string {
	if s.auditWF == nil {
		return ""
	}
	return s.auditWF.WorkflowURL(workflowID, runID)
}

func (s *Server) auditDetailResponse(detail *store.ReviewAuditDetail) ReviewAuditDetailResponse {
	return ReviewAuditDetailResponse{
		WorkflowURL:       s.auditWorkflowURL(detail.Audit.WorkflowID, detail.Audit.WorkflowRunID),
		ReviewAuditDetail: *detail,
	}
}

func (s *Server) publishAuditEvent(event, reviewID string, revision int, auditID, auditStatus string, findingID int64) {
	s.reviewHub.publish(&ReviewEvent{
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
	req *StartReviewAuditRequest,
	onlyIfFirst bool,
) (ReviewAuditDetailResponse, bool, error) {
	if s.store == nil {
		return ReviewAuditDetailResponse{}, false, serviceUnavailableError{msg: "store unavailable"}
	}
	if s.auditWF == nil {
		return ReviewAuditDetailResponse{}, false, serviceUnavailableError{msg: "temporal audit workflow is not configured"}
	}
	if req == nil {
		req = &StartReviewAuditRequest{}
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
		return ReviewAuditDetailResponse{}, false, err
	}
	if !created.Created {
		return ReviewAuditDetailResponse{}, false, nil
	}

	reviewers := make([]string, 0, len(created.Detail.Runs))
	for i := range created.Detail.Runs {
		reviewers = append(reviewers, created.Detail.Runs[i].Reviewer)
	}

	wfID, runID, err := s.auditWF.StartAudit(ctx, created.Detail.Audit.WorkflowID, reviewwf.ReviewAuditInput{
		AuditID:       created.Detail.Audit.ID,
		ReviewID:      created.Detail.Audit.ReviewID,
		Revision:      created.Detail.Audit.Revision,
		Mode:          created.Detail.Audit.Mode,
		BaseRevision:  created.Detail.Audit.BaseRevision,
		Reviewers:     reviewers,
		PriorSessions: created.PriorSessions,
	})
	if err != nil {
		_, _ = s.store.CancelReviewAudit(ctx, created.Detail.Audit.ReviewID, created.Detail.Audit.ID, "failed to start workflow: "+err.Error())
		return ReviewAuditDetailResponse{}, false, fmt.Errorf("start temporal audit workflow: %w", err)
	}

	if err := s.store.SetReviewAuditWorkflowRun(ctx, created.Detail.Audit.ID, wfID, runID); err != nil {
		slog.Warn("record temporal workflow run id", "audit_id", created.Detail.Audit.ID, "error", err)
	} else {
		created.Detail.Audit.WorkflowID = wfID
		created.Detail.Audit.WorkflowRunID = runID
	}

	s.publishAuditEvent("audit.updated", created.Detail.Audit.ReviewID, created.Detail.Audit.Revision, created.Detail.Audit.ID, created.Detail.Audit.Status, 0)
	return s.auditDetailResponse(&created.Detail), true, nil
}

func (s *Server) triggerRev1AutoAudit(reviewID string) {
	if s.auditWF == nil || s.store == nil {
		return
	}
	s.startBackground(func(bgCtx context.Context) {
		runCtx, cancel := context.WithTimeout(bgCtx, 15*time.Second)
		defer cancel()
		_, _, err := s.startReviewAudit(runCtx, reviewID, &StartReviewAuditRequest{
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
	for i := range cancelled {
		a := &cancelled[i]
		if s.auditWF != nil && a.WorkflowID != "" {
			cancelCtx, cancel := context.WithTimeout(context.WithoutCancel(ctx), 10*time.Second)
			if err := s.auditWF.CancelAudit(cancelCtx, a.WorkflowID, a.WorkflowRunID); err != nil {
				slog.Warn("cancel temporal audit workflow", "audit_id", a.ID, "workflow_id", a.WorkflowID, "error", err)
			}
			cancel()
		}
		s.publishAuditEvent("audit.updated", a.ReviewID, a.Revision, a.ID, a.Status, 0)
	}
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
	for i := range completed {
		a := &completed[i]
		if s.auditWF != nil && a.WorkflowID != "" {
			sigCtx, cancel := context.WithTimeout(context.WithoutCancel(ctx), 5*time.Second)
			_ = s.auditWF.SignalComplete(sigCtx, a.WorkflowID, a.WorkflowRunID, reason)
			cancel()
		}
		s.publishAuditEvent("audit.updated", a.ReviewID, a.Revision, a.ID, a.Status, 0)
	}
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
	var req StartReviewAuditRequest
	if err := decodeOptionalJSON(w, r, &req); err != nil {
		writeError(w, err)
		return
	}
	res, _, err := s.startReviewAudit(r.Context(), reviewID, &req, false)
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
	var latestResp *ReviewAuditDetailResponse
	if latest != nil {
		resp := s.auditDetailResponse(latest)
		latestResp = &resp
	}
	writeJSON(w, http.StatusOK, ListReviewAuditsResponse{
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

func (s *Server) handleCancelReviewAudit(w http.ResponseWriter, r *http.Request) {
	reviewID := strings.TrimSpace(r.PathValue("id"))
	auditID := strings.TrimSpace(r.PathValue("auditID"))
	var req CancelReviewAuditRequest
	if err := decodeOptionalJSON(w, r, &req); err != nil {
		writeError(w, err)
		return
	}
	detail, err := s.store.CancelReviewAudit(r.Context(), reviewID, auditID, cmp.Or(strings.TrimSpace(req.Reason), "cancelled by user"))
	if err != nil {
		writeError(w, err)
		return
	}
	if s.auditWF != nil && detail.Audit.WorkflowID != "" {
		if err := s.auditWF.CancelAudit(r.Context(), detail.Audit.WorkflowID, detail.Audit.WorkflowRunID); err != nil {
			slog.Warn("cancel temporal workflow", "audit_id", auditID, "error", err)
		}
	}
	s.publishAuditEvent("audit.updated", detail.Audit.ReviewID, detail.Audit.Revision, detail.Audit.ID, detail.Audit.Status, 0)
	writeJSON(w, http.StatusOK, s.auditDetailResponse(&detail))
}

func (s *Server) handleUpdateReviewAuditRunStatus(w http.ResponseWriter, r *http.Request) {
	reviewID := strings.TrimSpace(r.PathValue("id"))
	auditID := strings.TrimSpace(r.PathValue("auditID"))
	reviewer := strings.TrimSpace(r.PathValue("reviewer"))
	var req UpdateReviewAuditRunRequest
	if err := decodeJSON(w, r, &req); err != nil {
		writeError(w, err)
		return
	}
	run, err := s.store.UpdateReviewAuditRunStatus(r.Context(), &store.UpdateReviewAuditRunInput{
		ReviewID:     reviewID,
		AuditID:      auditID,
		Reviewer:     reviewer,
		Status:       req.Status,
		StageMessage: req.StageMessage,
		SessionID:    req.SessionID,
		ErrorMessage: req.ErrorMessage,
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
	var req CompleteReviewAuditRunRequest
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
	var req FailReviewAuditRunRequest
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
	var req FinalizeReviewAuditRequest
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

func (s *Server) handleRetryReviewAuditRun(w http.ResponseWriter, r *http.Request) {
	if s.auditWF == nil {
		writeError(w, serviceUnavailableError{msg: "temporal audit workflow is not configured"})
		return
	}
	reviewID := strings.TrimSpace(r.PathValue("id"))
	auditID := strings.TrimSpace(r.PathValue("auditID"))
	reviewer := strings.TrimSpace(r.PathValue("reviewer"))
	detail, err := s.store.ResetReviewAuditRunForRetry(r.Context(), reviewID, auditID, reviewer)
	if err != nil {
		writeError(w, err)
		return
	}
	if err := s.auditWF.SignalRetryReviewer(r.Context(), detail.Audit.WorkflowID, detail.Audit.WorkflowRunID, reviewer); err != nil {
		_, _ = s.store.FailReviewAuditRun(context.WithoutCancel(r.Context()), reviewID, auditID, reviewer, "", "failed to signal retry: "+err.Error())
		writeError(w, fmt.Errorf("signal temporal retry_reviewer: %w", err))
		return
	}
	s.publishAuditEvent("audit.updated", detail.Audit.ReviewID, detail.Audit.Revision, detail.Audit.ID, detail.Audit.Status, 0)
	writeJSON(w, http.StatusOK, s.auditDetailResponse(&detail))
}

func (s *Server) handleAskReviewFinding(w http.ResponseWriter, r *http.Request) {
	if s.auditWF == nil {
		writeError(w, serviceUnavailableError{msg: "temporal audit workflow is not configured"})
		return
	}
	reviewID := strings.TrimSpace(r.PathValue("id"))
	auditID := strings.TrimSpace(r.PathValue("auditID"))
	findingID, err := strconv.ParseInt(strings.TrimSpace(r.PathValue("findingID")), 10, 64)
	if err != nil || findingID <= 0 {
		writeError(w, badRequestError{msg: "valid findingID is required"})
		return
	}
	var req AskReviewFindingRequest
	if err := decodeJSON(w, r, &req); err != nil {
		writeError(w, err)
		return
	}
	res, err := s.store.ChallengeReviewFinding(r.Context(), &store.ChallengeReviewFindingInput{
		ReviewID:  reviewID,
		AuditID:   auditID,
		FindingID: findingID,
		Author:    store.FindingMessageAuthorHuman,
		BodyMD:    req.BodyMD,
	})
	if err != nil {
		writeError(w, err)
		return
	}
	if err := s.auditWF.SignalFollowup(r.Context(), res.Audit.WorkflowID, res.Audit.WorkflowRunID, reviewwf.FollowupSignal{
		FindingID: res.Finding.ID,
		Reviewer:  res.Finding.Reviewer,
		Author:    store.FindingMessageAuthorHuman,
		MessageID: res.Message.ID,
		Prompt:    res.Message.BodyMD,
		SessionID: res.SessionID,
	}); err != nil {
		writeError(w, fmt.Errorf("signal temporal followup: %w", err))
		return
	}
	s.publishAuditEvent("audit.updated", res.Audit.ReviewID, res.Audit.Revision, res.Audit.ID, res.Audit.Status, res.Finding.ID)
	detail, err := s.store.GetReviewAudit(r.Context(), reviewID, res.Audit.ID)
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
	var req ReplyReviewFindingRequest
	if err := decodeJSON(w, r, &req); err != nil {
		writeError(w, err)
		return
	}
	detail, err := s.store.RecordReviewFindingReply(r.Context(), &store.RecordReviewFindingReplyInput{
		ReviewID:          reviewID,
		AuditID:           auditID,
		FindingID:         findingID,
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

func (s *Server) handleSubmitReviewFixPlan(w http.ResponseWriter, r *http.Request) {
	reviewID := strings.TrimSpace(r.PathValue("id"))
	auditID := strings.TrimSpace(r.PathValue("auditID"))
	var req SubmitReviewFixPlanRequest
	if err := decodeJSON(w, r, &req); err != nil {
		writeError(w, err)
		return
	}
	detail, err := s.store.SubmitReviewFixPlan(r.Context(), &store.SubmitReviewFixPlanInput{
		ReviewID:           reviewID,
		AuditID:            auditID,
		ApprovedFindingIDs: req.ApprovedFindingIDs,
	})
	if err != nil {
		writeError(w, err)
		return
	}
	s.publishAuditEvent("audit.updated", detail.Audit.ReviewID, detail.Audit.Revision, detail.Audit.ID, detail.Audit.Status, 0)
	switch detail.Audit.Status {
	case store.AuditStatusFixesApproved:
		s.publishAuditEvent("findings.fix_approved", detail.Audit.ReviewID, detail.Audit.Revision, detail.Audit.ID, detail.Audit.Status, 0)
	case store.AuditStatusCompleted:
		if s.auditWF != nil && detail.Audit.WorkflowID != "" {
			_ = s.auditWF.SignalComplete(r.Context(), detail.Audit.WorkflowID, detail.Audit.WorkflowRunID, "no_fixes_needed")
		}
	}
	writeJSON(w, http.StatusOK, s.auditDetailResponse(&detail))
}

func (s *Server) getReviewFindingsMCP(ctx context.Context, in *mcpGetReviewFindingsInput) (ReviewAuditDetailResponse, error) {
	if in == nil || strings.TrimSpace(in.ReviewID) == "" {
		return ReviewAuditDetailResponse{}, badRequestError{msg: "review_id is required"}
	}
	reviewID := strings.TrimSpace(in.ReviewID)
	if aid := strings.TrimSpace(in.AuditID); aid != "" {
		detail, err := s.store.GetReviewAudit(ctx, reviewID, aid)
		if err != nil {
			return ReviewAuditDetailResponse{}, err
		}
		return s.auditDetailResponse(&detail), nil
	}
	latest, err := s.store.GetLatestReviewAudit(ctx, reviewID, in.Revision)
	if err != nil {
		return ReviewAuditDetailResponse{}, err
	}
	if latest == nil {
		return ReviewAuditDetailResponse{}, store.ErrNotFound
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
	if err := s.auditWF.SignalFollowup(ctx, res.Audit.WorkflowID, res.Audit.WorkflowRunID, reviewwf.FollowupSignal{
		FindingID: res.Finding.ID,
		Reviewer:  res.Finding.Reviewer,
		Author:    store.FindingMessageAuthorMainAgent,
		MessageID: res.Message.ID,
		Prompt:    res.Message.BodyMD,
		SessionID: res.SessionID,
	}); err != nil {
		_ = s.store.RevertMainAgentChallenge(context.WithoutCancel(ctx), res.Audit.ReviewID, res.Audit.ID, res.Finding.ID, res.Message.ID)
		return mcpChallengeReviewFindingOutput{}, fmt.Errorf("signal temporal followup: %w", err)
	}
	s.reviewHub.noteAgentActivity(res.Audit.ReviewID)
	s.publishAuditEvent("audit.updated", res.Audit.ReviewID, res.Audit.Revision, res.Audit.ID, res.Audit.Status, res.Finding.ID)
	return mcpChallengeReviewFindingOutput{
		Audit:   res.Audit,
		Finding: res.Finding,
		Message: res.Message,
	}, nil
}

func (s *Server) triageReviewFindingsMCP(ctx context.Context, in *mcpTriageReviewFindingsInput) (ReviewAuditDetailResponse, error) {
	if in == nil {
		return ReviewAuditDetailResponse{}, badRequestError{msg: "triage input is required"}
	}
	detail, err := s.store.TriageReviewFindings(ctx, &store.TriageReviewFindingsInput{
		ReviewID:  in.ReviewID,
		AuditID:   in.AuditID,
		SummaryMD: in.SummaryMD,
		Decisions: in.Decisions,
	})
	if err != nil {
		return ReviewAuditDetailResponse{}, err
	}
	s.reviewHub.noteAgentActivity(detail.Audit.ReviewID)
	s.publishAuditEvent("audit.updated", detail.Audit.ReviewID, detail.Audit.Revision, detail.Audit.ID, detail.Audit.Status, 0)
	return s.auditDetailResponse(&detail), nil
}

func (s *Server) markFindingsFixedMCP(ctx context.Context, in *mcpMarkFindingsFixedInput) (ReviewAuditDetailResponse, error) {
	if in == nil {
		return ReviewAuditDetailResponse{}, badRequestError{msg: "mark_findings_fixed input is required"}
	}
	detail, err := s.store.MarkReviewFindingsFixed(ctx, in.ReviewID, in.FindingIDs, in.FixedInRevision)
	if err != nil {
		return ReviewAuditDetailResponse{}, err
	}
	s.reviewHub.noteAgentActivity(detail.Audit.ReviewID)
	s.publishAuditEvent("audit.updated", detail.Audit.ReviewID, detail.Audit.Revision, detail.Audit.ID, detail.Audit.Status, 0)
	if detail.Audit.Status == store.AuditStatusCompleted && s.auditWF != nil && detail.Audit.WorkflowID != "" {
		_ = s.auditWF.SignalComplete(ctx, detail.Audit.WorkflowID, detail.Audit.WorkflowRunID, "fixes_verified")
	}
	return s.auditDetailResponse(&detail), nil
}
