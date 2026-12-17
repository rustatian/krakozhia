// Package reviewwf implements Temporal workflows, activity contracts, and client helpers for multi-agent code reviews.
package reviewwf

import (
	"cmp"
	"strings"
	"time"
)

// WorkflowPhase identifies the lifecycle phase of a ReviewAuditWorkflow execution.
type WorkflowPhase string

// Workflow lifecycle phases.
const (
	WorkflowPhaseReviewing   WorkflowPhase = "reviewing"
	WorkflowPhaseInteractive WorkflowPhase = "interactive"
	WorkflowPhaseCancelled   WorkflowPhase = "cancelled"
	WorkflowPhaseCompleted   WorkflowPhase = "completed"
)

// ReviewerStatus identifies the execution state of one reviewer inside ReviewAuditWorkflow.
type ReviewerStatus string

// Per-reviewer workflow states.
const (
	ReviewerStatusQueued    ReviewerStatus = "queued"
	ReviewerStatusRunning   ReviewerStatus = "running"
	ReviewerStatusCompleted ReviewerStatus = "completed"
	ReviewerStatusFailed    ReviewerStatus = "failed"
)

// Reviewer identifies an independent CLI reviewer agent.
type Reviewer string

// Built-in independent CLI reviewers.
const (
	ReviewerAgy   Reviewer = "agy"
	ReviewerCodex Reviewer = "codex"
)

// AuditMode identifies whether an audit reviews the full branch or a revision delta.
type AuditMode string

// Supported audit modes.
const (
	AuditModeFull  AuditMode = "full"
	AuditModeDelta AuditMode = "delta"
)

// FollowupAuthor identifies who initiated a finding follow-up turn.
type FollowupAuthor string

// Supported follow-up authors.
const (
	FollowupAuthorMainAgent FollowupAuthor = "main_agent"
	FollowupAuthorHuman     FollowupAuthor = "human"
)

// Default Temporal task queues, update names, signal names, query names, and activity identifiers.
const (
	DefaultWorkflowTaskQueue = "krakozhia-review-workflow"
	ReviewerTaskQueuePrefix  = "krakozhia-review-"

	UpdateFollowupRequest = "followup_request"
	UpdateRetryReviewer   = "retry_reviewer"

	SignalCompleteAudit = "complete_audit"

	QueryAuditState = "get_state"

	ActivityRunReviewer         = "RunReviewer"
	ActivityRunReviewerFollowup = "RunReviewerFollowup"
	ActivityFinalizeAudit       = "FinalizeAudit"
	ActivityCancelAudit         = "CancelAudit"
	ActivityFailFollowup        = "FailFollowup"

	DefaultAuditIdleTimeout        = 7 * 24 * time.Hour
	DefaultReviewerRunTimeout      = 30 * time.Minute
	DefaultReviewerHeartbeat       = 45 * time.Second
	DefaultFollowupRunTimeout      = 15 * time.Minute
	DefaultFollowupScheduleTimeout = 45 * time.Minute
	DefaultFinalizeHTTPTimeout     = time.Minute
	DefaultFinalizeScheduleTimeout = 30 * time.Minute
	DefaultCancelScheduleTimeout   = 5 * time.Minute

	ErrTypeAuthExpired    = "AuthExpired"
	ErrTypeInvalidInput   = "InvalidInput"
	ErrTypeRateLimited    = "RateLimited"
	ErrTypeUpdateRejected = "UpdateRejected"
)

// DefaultReviewers returns the default list of independent reviewers when none are specified.
func DefaultReviewers() []Reviewer {
	return []Reviewer{ReviewerAgy, ReviewerCodex}
}

// ReviewerTaskQueue returns the Temporal activity task queue name for one reviewer slug.
func ReviewerTaskQueue(prefix string, reviewer Reviewer) string {
	base := cmp.Or(strings.TrimSpace(prefix), ReviewerTaskQueuePrefix)
	return base + strings.ToLower(strings.TrimSpace(string(reviewer)))
}

// ReviewAuditInput carries Claim-Check identifiers for one multi-agent code review workflow.
// Source snapshots and credentials never enter Temporal Event History.
type ReviewAuditInput struct {
	AuditID             string              `json:"audit_id"`
	ReviewID            string              `json:"review_id"`
	Revision            int                 `json:"revision"`
	Mode                AuditMode           `json:"mode"`
	BaseRevision        int                 `json:"base_revision,omitzero"`
	Reviewers           []Reviewer          `json:"reviewers"`
	PriorSessions       map[Reviewer]string `json:"prior_sessions,omitempty"`
	ReviewerQueuePrefix string              `json:"reviewer_queue_prefix,omitempty"`
	IdleTimeout         time.Duration       `json:"idle_timeout,omitzero"`
	// Continued indicates a Continue-As-New handoff that skips Pass 1 fan-out and resumes the interactive loop.
	Continued      bool                        `json:"continued,omitzero"`
	ReviewerStatus map[Reviewer]ReviewerStatus `json:"reviewer_status,omitempty"`
	FailedErrors   map[Reviewer]string         `json:"failed_errors,omitempty"`
}

// ReviewerTaskInput specifies one independent Pass 1 or delta reviewer activity invocation.
type ReviewerTaskInput struct {
	AuditID        string    `json:"audit_id"`
	ReviewID       string    `json:"review_id"`
	Revision       int       `json:"revision"`
	Mode           AuditMode `json:"mode"`
	BaseRevision   int       `json:"base_revision,omitzero"`
	Reviewer       Reviewer  `json:"reviewer"`
	PriorSessionID string    `json:"prior_session_id,omitempty"`
}

// ReviewerTaskResult returns compact session state for one completed reviewer activity run.
type ReviewerTaskResult struct {
	Reviewer  Reviewer `json:"reviewer"`
	SessionID string   `json:"session_id,omitempty"`
}

// FollowupRequest triggers a validated follow-up turn for a main-agent rebuttal or human question.
// Message body text stays in PostgreSQL and is loaded by MessageID on the worker.
type FollowupRequest struct {
	FindingID int64          `json:"finding_id"`
	Reviewer  Reviewer       `json:"reviewer"`
	Author    FollowupAuthor `json:"author"`
	MessageID int64          `json:"message_id"`
	SessionID string         `json:"session_id,omitempty"`
}

// FollowupTaskInput passes Claim-Check identifiers for one finding follow-up turn to a reviewer activity.
type FollowupTaskInput struct {
	AuditID   string         `json:"audit_id"`
	ReviewID  string         `json:"review_id"`
	Revision  int            `json:"revision"`
	FindingID int64          `json:"finding_id"`
	Reviewer  Reviewer       `json:"reviewer"`
	Author    FollowupAuthor `json:"author"`
	MessageID int64          `json:"message_id"`
	SessionID string         `json:"session_id,omitempty"`
}

// FollowupTaskResult returns compact session state after a reviewer rebuttal or Q&A turn is persisted.
type FollowupTaskResult struct {
	Reviewer  Reviewer `json:"reviewer"`
	SessionID string   `json:"session_id,omitempty"`
}

// RetryReviewerRequest re-runs one failed reviewer inside the active audit workflow.
type RetryReviewerRequest struct {
	Reviewer Reviewer `json:"reviewer"`
}

// CompleteAuditSignal closes the interactive workflow loop cleanly.
type CompleteAuditSignal struct {
	Reason string `json:"reason,omitempty"`
}

// FailedReviewerError records a reviewer whose activity failed or timed out during Pass 1 or retry.
type FailedReviewerError struct {
	Reviewer Reviewer `json:"reviewer"`
	Error    string   `json:"error,omitempty"`
}

// FinalizeAuditInput instructs the workflow callback activity to finalize Pass 1 or recover a failed rebuttal in Krakozhia.
type FinalizeAuditInput struct {
	ReviewID        string                `json:"review_id"`
	AuditID         string                `json:"audit_id"`
	FailedReviewers []FailedReviewerError `json:"failed_reviewers,omitempty"`
	RebuttalFailure string                `json:"rebuttal_failure,omitempty"`
}

// FinalizeAuditResult returns reconciled completed reviewer sessions from Krakozhia so workflow
// state stays aligned if a reviewer committed results before a Temporal activity timeout.
type FinalizeAuditResult struct {
	CompletedSessions map[Reviewer]string `json:"completed_sessions,omitempty"`
}

// FailFollowupInput records a terminal human follow-up activity failure in Krakozhia.
type FailFollowupInput struct {
	ReviewID  string   `json:"review_id"`
	AuditID   string   `json:"audit_id"`
	FindingID int64    `json:"finding_id"`
	MessageID int64    `json:"message_id"`
	Reviewer  Reviewer `json:"reviewer"`
	Error     string   `json:"error,omitempty"`
}

// CancelAuditInput marks the audit cancelled in Krakozhia on workflow cancellation or idle expiration.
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
	AuditID          string                      `json:"audit_id"`
	ReviewID         string                      `json:"review_id"`
	Revision         int                         `json:"revision"`
	Phase            WorkflowPhase               `json:"phase"`
	Sessions         map[Reviewer]string         `json:"sessions"`
	ReviewerStatus   map[Reviewer]ReviewerStatus `json:"reviewer_status"`
	PendingFollowups int                         `json:"pending_followups,omitzero"`
	CompletedReason  string                      `json:"completed_reason,omitempty"`
}
