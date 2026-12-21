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

// ReviewerStatus identifies the execution state of one reviewer or graph node inside ReviewAuditWorkflow.
type ReviewerStatus string

// Per-node workflow states.
const (
	ReviewerStatusQueued    ReviewerStatus = "queued"
	ReviewerStatusRunning   ReviewerStatus = "running"
	ReviewerStatusCompleted ReviewerStatus = "completed"
	ReviewerStatusFailed    ReviewerStatus = "failed"
	ReviewerStatusSkipped   ReviewerStatus = "skipped"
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

	ActivityPlanAuditGate       = "PlanAuditGate"
	ActivityPlanAudit           = "PlanAudit"
	ActivityApplyAuditPlan      = "ApplyAuditPlan"
	ActivityRunReviewer         = "RunReviewer"
	ActivityRunReviewerFollowup = "RunReviewerFollowup"
	ActivityValidateAnchors     = "ValidateAnchors"
	ActivitySynthesizeAudit     = "SynthesizeAudit"
	ActivityApplyAuditSynthesis = "ApplyAuditSynthesis"
	ActivitySkipSynthesizer     = "SkipSynthesizer"
	ActivityFinalizeAudit       = "FinalizeAudit"
	ActivityCancelAudit         = "CancelAudit"
	ActivityFailFollowup        = "FailFollowup"

	DefaultAuditIdleTimeout        = 7 * 24 * time.Hour
	DefaultReviewerRunTimeout      = 30 * time.Minute
	DefaultReviewerHeartbeat       = 45 * time.Second
	DefaultPlannerRunTimeout       = 5 * time.Minute
	DefaultSynthesizerRunTimeout   = 5 * time.Minute
	DefaultFollowupRunTimeout      = 15 * time.Minute
	DefaultFollowupScheduleTimeout = 45 * time.Minute
	DefaultGateScheduleTimeout     = 2 * time.Minute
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
	Continued        bool                        `json:"continued,omitzero"`
	ReviewerStatus   map[Reviewer]ReviewerStatus `json:"reviewer_status,omitempty"`
	FailedErrors     map[Reviewer]string         `json:"failed_errors,omitempty"`
	NodeSpecs        []NodeSpec                  `json:"node_specs,omitempty"`
	NodeSessions     map[string]string           `json:"node_sessions,omitempty"`
	NodeStatus       map[string]ReviewerStatus   `json:"node_status,omitempty"`
	NodeFailedErrors map[string]string           `json:"node_failed_errors,omitempty"`
}

// PlanAuditGateInput invokes Stage 0 deterministic diff gating on the workflow worker.
type PlanAuditGateInput struct {
	ReviewID     string    `json:"review_id"`
	AuditID      string    `json:"audit_id"`
	Revision     int       `json:"revision"`
	Mode         AuditMode `json:"mode"`
	BaseRevision int       `json:"base_revision,omitzero"`
}

// PlanAuditTaskInput runs the LLM Planner activity on the agy worker pool.
type PlanAuditTaskInput struct {
	ReviewID        string          `json:"review_id"`
	AuditID         string          `json:"audit_id"`
	Revision        int             `json:"revision"`
	Mode            AuditMode       `json:"mode"`
	BaseRevision    int             `json:"base_revision,omitzero"`
	Model           string          `json:"model,omitempty"`
	ReasoningEffort string          `json:"reasoning_effort,omitempty"`
	Gate            AuditGateResult `json:"gate"`
}

// PlanAuditTaskResult returns the Planner's raw structured plan and session ID.
type PlanAuditTaskResult struct {
	SessionID string    `json:"session_id,omitempty"`
	Plan      AuditPlan `json:"plan"`
}

// ApplyAuditPlanInput persists planned specialist nodes, skipped lenses, graph edges, and plan JSON.
type ApplyAuditPlanInput struct {
	ReviewID         string          `json:"review_id"`
	AuditID          string          `json:"audit_id"`
	Gate             AuditGateResult `json:"gate"`
	Plan             AuditPlan       `json:"plan"`
	PlannerSessionID string          `json:"planner_session_id,omitempty"`
	PlannerError     string          `json:"planner_error,omitempty"`
}

// ValidateAnchorsInput runs Stage 2 deterministic Go anchor verification on raw findings.
type ValidateAnchorsInput struct {
	ReviewID string `json:"review_id"`
	AuditID  string `json:"audit_id"`
	Revision int    `json:"revision"`
}

// SynthesizeAuditTaskInput runs Stage 2 duplicate clustering and auto-dismissal on a warm agy worker pod.
type SynthesizeAuditTaskInput struct {
	ReviewID        string    `json:"review_id"`
	AuditID         string    `json:"audit_id"`
	Revision        int       `json:"revision"`
	Mode            AuditMode `json:"mode"`
	BaseRevision    int       `json:"base_revision,omitzero"`
	Model           string    `json:"model,omitempty"`
	ReasoningEffort string    `json:"reasoning_effort,omitempty"`
}

// ApplyAuditSynthesisInput persists Stage 2 synthesis clusters, agreement badges, and auto-dismissals.
type ApplyAuditSynthesisInput struct {
	ReviewID string                `json:"review_id"`
	AuditID  string                `json:"audit_id"`
	Result   SynthesizeAuditResult `json:"result"`
}

// SkipSynthesizerInput marks the synthesizer node skipped when Pass 1 produced zero raw findings.
type SkipSynthesizerInput struct {
	ReviewID string `json:"review_id"`
	AuditID  string `json:"audit_id"`
	Reason   string `json:"reason,omitempty"`
}

// ReviewerTaskInput specifies one independent Pass 1, specialist lens, or delta reviewer activity invocation.
type ReviewerTaskInput struct {
	AuditID         string    `json:"audit_id"`
	ReviewID        string    `json:"review_id"`
	Revision        int       `json:"revision"`
	Mode            AuditMode `json:"mode"`
	BaseRevision    int       `json:"base_revision,omitzero"`
	Reviewer        Reviewer  `json:"reviewer"`
	NodeKey         string    `json:"node_key,omitempty"`
	Lens            string    `json:"lens,omitempty"`
	Model           string    `json:"model,omitempty"`
	ReasoningEffort string    `json:"reasoning_effort,omitempty"`
	FocusMD         string    `json:"focus_md,omitempty"`
	TargetBundles   []string  `json:"target_bundles,omitempty"`
	AssignedSkills  []string  `json:"assigned_skills,omitempty"`
	EnableSubagents bool      `json:"enable_subagents,omitzero"`
	CodexProfile    string    `json:"codex_profile,omitempty"`
	PriorSessionID  string    `json:"prior_session_id,omitempty"`
}

// ReviewerTaskResult returns compact session state for one completed reviewer or specialist activity run.
type ReviewerTaskResult struct {
	Reviewer  Reviewer `json:"reviewer"`
	NodeKey   string   `json:"node_key,omitempty"`
	SessionID string   `json:"session_id,omitempty"`
}

// FollowupRequest triggers a validated follow-up turn for a main-agent rebuttal or human question.
// Message body text stays in PostgreSQL and is loaded by MessageID on the worker.
type FollowupRequest struct {
	FindingID       int64          `json:"finding_id"`
	Reviewer        Reviewer       `json:"reviewer"`
	NodeKey         string         `json:"node_key,omitempty"`
	Model           string         `json:"model,omitempty"`
	ReasoningEffort string         `json:"reasoning_effort,omitempty"`
	Author          FollowupAuthor `json:"author"`
	MessageID       int64          `json:"message_id"`
	SessionID       string         `json:"session_id,omitempty"`
}

// FollowupTaskInput passes Claim-Check identifiers for one finding follow-up turn to a reviewer activity.
type FollowupTaskInput struct {
	AuditID         string         `json:"audit_id"`
	ReviewID        string         `json:"review_id"`
	Revision        int            `json:"revision"`
	FindingID       int64          `json:"finding_id"`
	Reviewer        Reviewer       `json:"reviewer"`
	NodeKey         string         `json:"node_key,omitempty"`
	Lens            string         `json:"lens,omitempty"`
	Model           string         `json:"model,omitempty"`
	ReasoningEffort string         `json:"reasoning_effort,omitempty"`
	Author          FollowupAuthor `json:"author"`
	MessageID       int64          `json:"message_id"`
	SessionID       string         `json:"session_id,omitempty"`
}

// FollowupTaskResult returns compact session state after a reviewer rebuttal or Q&A turn is persisted.
type FollowupTaskResult struct {
	Reviewer  Reviewer `json:"reviewer"`
	NodeKey   string   `json:"node_key,omitempty"`
	SessionID string   `json:"session_id,omitempty"`
}

// RetryReviewerRequest re-runs one failed reviewer or specialist node inside the active audit workflow.
type RetryReviewerRequest struct {
	Reviewer Reviewer `json:"reviewer"`
	NodeKey  string   `json:"node_key,omitempty"`
}

// CompleteAuditSignal closes the interactive workflow loop cleanly.
type CompleteAuditSignal struct {
	Reason string `json:"reason,omitempty"`
}

// FailedReviewerError records a reviewer or specialist node whose activity failed or timed out during Pass 1 or retry.
type FailedReviewerError struct {
	Reviewer Reviewer `json:"reviewer"`
	NodeKey  string   `json:"node_key,omitempty"`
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
	CompletedSessions     map[Reviewer]string `json:"completed_sessions,omitempty"`
	CompletedNodeSessions map[string]string   `json:"completed_node_sessions,omitempty"`
}

// FailFollowupInput records a terminal human follow-up activity failure in Krakozhia.
type FailFollowupInput struct {
	ReviewID  string   `json:"review_id"`
	AuditID   string   `json:"audit_id"`
	FindingID int64    `json:"finding_id"`
	MessageID int64    `json:"message_id"`
	Reviewer  Reviewer `json:"reviewer"`
	NodeKey   string   `json:"node_key,omitempty"`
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
	NodeSessions     map[string]string           `json:"node_sessions,omitempty"`
	NodeStatus       map[string]ReviewerStatus   `json:"node_status,omitempty"`
	PendingFollowups int                         `json:"pending_followups,omitzero"`
	CompletedReason  string                      `json:"completed_reason,omitempty"`
}
