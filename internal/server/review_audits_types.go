package server

import "github.com/rustatian/krakozhia/internal/store"

// StartReviewAuditRequest triggers a new multi-agent review audit (full or delta).
type StartReviewAuditRequest struct {
	Revision     int      `json:"revision,omitzero"`
	Mode         string   `json:"mode,omitempty"`
	BaseRevision int      `json:"base_revision,omitzero"`
	Reviewers    []string `json:"reviewers,omitempty"`
}

// UpdateReviewAuditRunRequest reports live heartbeat stage, session ID, and optional prompt snapshot updates from the worker.
type UpdateReviewAuditRunRequest struct {
	Status          string                      `json:"status,omitempty"`
	StageMessage    string                      `json:"stage_message,omitempty"`
	SessionID       string                      `json:"session_id,omitempty"`
	ErrorMessage    string                      `json:"error_message,omitempty"`
	PromptMD        string                      `json:"prompt_md,omitempty"`
	InjectedContext []store.InjectedContextItem `json:"injected_context,omitempty"`
}

// CompleteReviewAuditRunRequest submits one reviewer's finished summary and structured findings.
type CompleteReviewAuditRunRequest struct {
	SessionID string                     `json:"session_id,omitempty"`
	SummaryMD string                     `json:"summary_md"`
	Findings  []store.ReviewFindingInput `json:"findings"`
}

// FailReviewAuditRunRequest records a reviewer failure without aborting sibling reviewers.
type FailReviewAuditRunRequest struct {
	SessionID    string `json:"session_id,omitempty"`
	ErrorMessage string `json:"error_message"`
}

// CancelReviewAuditRequest cancels an active audit workflow.
type CancelReviewAuditRequest struct {
	Reason string `json:"reason,omitempty"`
}

// FinalizeReviewAuditRequest reconciles workflow-observed failures when finalizing an audit pass.
type FinalizeReviewAuditRequest struct {
	FailedReviewers []store.FailedReviewerRun `json:"failed_reviewers,omitempty"`
	RebuttalFailure string                    `json:"rebuttal_failure,omitempty"`
}

// AskReviewFindingRequest posts a human follow-up question on a finding from the browser UI.
type AskReviewFindingRequest struct {
	BodyMD string `json:"body_md"`
}

// ReplyReviewFindingRequest persists one reviewer's response to a main-agent rebuttal or human question.
type ReplyReviewFindingRequest struct {
	ReplyToMessageID  int64                       `json:"reply_to_message_id,omitzero"`
	Reviewer          string                      `json:"reviewer"`
	SessionID         string                      `json:"session_id,omitempty"`
	Stance            string                      `json:"stance"`
	BodyMD            string                      `json:"body_md"`
	UpdatedSeverity   string                      `json:"updated_severity,omitempty"`
	UpdatedLikelihood string                      `json:"updated_likelihood,omitempty"`
	References        []store.ReviewCodeReference `json:"references,omitempty"`
}

// SubmitReviewFixPlanRequest records the human's approved fix choices for an audit.
type SubmitReviewFixPlanRequest struct {
	ApprovedFindingIDs []int64 `json:"approved_finding_ids"`
}

// SetReviewFindingDecisionRequest persists one primary finding's fix-queue decision.
type SetReviewFindingDecisionRequest struct {
	Decision string `json:"decision"`
}

// ReviewAuditContextResponse bundles review snapshots, global instructions, project brief,
// active learnings, and prior revision triage verdicts in one call for review workers.
type ReviewAuditContextResponse struct {
	ReviewDetail       ReviewDetailResponse      `json:"review_detail"`
	BaseDetail         *ReviewDetailResponse     `json:"base_detail,omitempty"`
	DesignDoc          *store.Document           `json:"design_doc,omitempty"`
	GlobalInstructions *store.GlobalInstructions `json:"global_instructions,omitempty"`
	ProjectBrief       *store.ProjectBrief       `json:"project_brief,omitempty"`
	Learnings          []store.Learning          `json:"learnings"`
	PriorAudit         *store.ReviewAuditDetail  `json:"prior_audit,omitempty"`
}

// ReviewAuditDetailResponse wraps a stored audit detail with an optional Temporal Web UI link.
type ReviewAuditDetailResponse struct {
	WorkflowURL string `json:"workflow_url,omitempty"`
	store.ReviewAuditDetail
}

// ListReviewAuditsResponse returns audit history and the newest audit detail for a review.
type ListReviewAuditsResponse struct {
	Audits      []store.ReviewAudit        `json:"audits"`
	LatestAudit *ReviewAuditDetailResponse `json:"latest_audit,omitempty"`
}
