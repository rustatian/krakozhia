// Package reviewwf implements Temporal workflows, activity contracts, and client helpers for multi-agent code reviews.
package reviewwf

import (
	"cmp"
	"strings"
	"time"
)

// Default Temporal task queues, signal names, query names, and activity identifiers.
const (
	DefaultWorkflowTaskQueue = "krakozhia-review-workflow"
	ReviewerTaskQueuePrefix  = "krakozhia-review-"

	SignalFollowupRequest = "followup_request"
	SignalRetryReviewer   = "retry_reviewer"
	SignalCompleteAudit   = "complete_audit"

	QueryAuditState = "get_state"

	ActivityRunReviewer         = "RunReviewer"
	ActivityRunReviewerFollowup = "RunReviewerFollowup"
	ActivityFinalizeAudit       = "FinalizeAudit"
	ActivityCancelAudit         = "CancelAudit"

	DefaultAuditIdleTimeout    = 7 * 24 * time.Hour
	DefaultReviewerRunTimeout  = 30 * time.Minute
	DefaultReviewerHeartbeat   = 45 * time.Second
	DefaultFollowupRunTimeout  = 15 * time.Minute
	DefaultFinalizeHTTPTimeout = time.Minute

	ErrTypeAuthExpired  = "AuthExpired"
	ErrTypeInvalidInput = "InvalidInput"
)

// ReviewerTaskQueue returns the Temporal activity task queue name for one reviewer slug.
func ReviewerTaskQueue(prefix, reviewer string) string {
	base := cmp.Or(strings.TrimSpace(prefix), ReviewerTaskQueuePrefix)
	return base + strings.ToLower(strings.TrimSpace(reviewer))
}

// ReviewAuditInput carries Claim-Check identifiers for one multi-agent code review workflow.
// Source snapshots and credentials never enter Temporal Event History.
type ReviewAuditInput struct {
	AuditID             string            `json:"audit_id"`
	ReviewID            string            `json:"review_id"`
	Revision            int               `json:"revision"`
	Mode                string            `json:"mode"`
	BaseRevision        int               `json:"base_revision,omitzero"`
	Reviewers           []string          `json:"reviewers"`
	PriorSessions       map[string]string `json:"prior_sessions,omitempty"`
	ReviewerQueuePrefix string            `json:"reviewer_queue_prefix,omitempty"`
	IdleTimeout         time.Duration     `json:"idle_timeout,omitzero"`
	// Continued indicates a Continue-As-New handoff that skips Pass 1 fan-out and resumes the interactive loop.
	Continued      bool              `json:"continued,omitzero"`
	ReviewerStatus map[string]string `json:"reviewer_status,omitempty"`
}

// ReviewerTaskInput specifies one independent Pass 1 or delta reviewer activity invocation.
type ReviewerTaskInput struct {
	AuditID        string `json:"audit_id"`
	ReviewID       string `json:"review_id"`
	Revision       int    `json:"revision"`
	Mode           string `json:"mode"`
	BaseRevision   int    `json:"base_revision,omitzero"`
	Reviewer       string `json:"reviewer"`
	PriorSessionID string `json:"prior_session_id,omitempty"`
}

// ReviewerTaskResult summarizes one completed or failed reviewer activity run.
type ReviewerTaskResult struct {
	Reviewer     string `json:"reviewer"`
	SessionID    string `json:"session_id,omitempty"`
	SummaryMD    string `json:"summary_md,omitempty"`
	FindingCount int    `json:"finding_count,omitzero"`
	Failed       bool   `json:"failed,omitzero"`
	ErrorMessage string `json:"error_message,omitempty"`
}

// FollowupSignal triggers a resumed follow-up turn for a main-agent rebuttal or human question.
type FollowupSignal struct {
	FindingID int64  `json:"finding_id"`
	Reviewer  string `json:"reviewer"`
	Author    string `json:"author"`
	MessageID int64  `json:"message_id,omitzero"`
	Prompt    string `json:"prompt"`
	SessionID string `json:"session_id,omitempty"`
}

// FollowupTaskInput passes one finding follow-up turn to a reviewer activity.
type FollowupTaskInput struct {
	AuditID   string `json:"audit_id"`
	ReviewID  string `json:"review_id"`
	Revision  int    `json:"revision"`
	FindingID int64  `json:"finding_id"`
	Reviewer  string `json:"reviewer"`
	Author    string `json:"author"`
	MessageID int64  `json:"message_id,omitzero"`
	Prompt    string `json:"prompt"`
	SessionID string `json:"session_id,omitempty"`
}

// FollowupTaskResult summarizes one reviewer rebuttal or Q&A turn.
type FollowupTaskResult struct {
	Reviewer  string `json:"reviewer"`
	SessionID string `json:"session_id,omitempty"`
	Stance    string `json:"stance"`
	BodyMD    string `json:"body_md"`
}

// RetryReviewerSignal re-runs one failed reviewer inside the active audit workflow.
type RetryReviewerSignal struct {
	Reviewer string `json:"reviewer"`
}

// CompleteAuditSignal closes the interactive workflow loop cleanly.
type CompleteAuditSignal struct {
	Reason string `json:"reason,omitempty"`
}

// FailedReviewerError records a reviewer whose activity failed or timed out during Pass 1 or retry.
type FailedReviewerError struct {
	Reviewer string `json:"reviewer"`
	Error    string `json:"error,omitempty"`
}

// FinalizeAuditInput instructs the workflow callback activity to finalize Pass 1 or recover a failed rebuttal in Krakozhia.
type FinalizeAuditInput struct {
	ReviewID        string                `json:"review_id"`
	AuditID         string                `json:"audit_id"`
	FailedReviewers []FailedReviewerError `json:"failed_reviewers,omitempty"`
	RebuttalFailure string                `json:"rebuttal_failure,omitempty"`
}

// CancelAuditInput marks the audit cancelled in Krakozhia on workflow cancellation.
type CancelAuditInput struct {
	ReviewID string `json:"review_id"`
	AuditID  string `json:"audit_id"`
	Reason   string `json:"reason,omitempty"`
}

// ReviewerHeartbeat checkpoints session ID and progress stage across activity retries.
type ReviewerHeartbeat struct {
	SessionID string `json:"session_id,omitempty"`
	Stage     string `json:"stage,omitempty"`
}

// AuditWorkflowState is returned by the read-only get_state Query and on workflow completion.
type AuditWorkflowState struct {
	AuditID          string            `json:"audit_id"`
	ReviewID         string            `json:"review_id"`
	Revision         int               `json:"revision"`
	Phase            string            `json:"phase"`
	Sessions         map[string]string `json:"sessions"`
	ReviewerStatus   map[string]string `json:"reviewer_status"`
	PendingFollowups int               `json:"pending_followups,omitzero"`
	CompletedReason  string            `json:"completed_reason,omitempty"`
}
