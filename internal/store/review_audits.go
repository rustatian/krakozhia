package store

import (
	"cmp"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"slices"
	"strings"
	"time"

	"github.com/jackc/pgx/v5"

	"github.com/rustatian/krakozhia/internal/secrets"
)

// Audit lifecycle, run, finding, triage, and message constants.
const (
	AuditModeFull  = "full"
	AuditModeDelta = "delta"

	AuditStatusQueued          = "queued"
	AuditStatusReviewing       = "reviewing"
	AuditStatusAwaitingTriage  = "awaiting_triage"
	AuditStatusRebuttalRunning = "rebuttal_running"
	AuditStatusAwaitingHuman   = "awaiting_human"
	AuditStatusFixesApproved   = "fixes_approved"
	AuditStatusCompleted       = "completed"
	AuditStatusFailed          = "failed"
	AuditStatusCancelled       = "cancelled"

	AuditRunStatusQueued    = "queued"
	AuditRunStatusRunning   = "running"
	AuditRunStatusCompleted = "completed"
	AuditRunStatusFailed    = "failed"
	AuditRunStatusCancelled = "cancelled"
	AuditRunStatusSkipped   = "skipped"

	FindingSeverityCritical = "critical"
	FindingSeverityHigh     = "high"
	FindingSeverityMedium   = "medium"
	FindingSeverityLow      = "low"

	FindingLikelihoodHigh   = "high"
	FindingLikelihoodMedium = "medium"
	FindingLikelihoodLow    = "low"

	FindingCategoryBug            = "bug"
	FindingCategorySecurity       = "security"
	FindingCategoryConcurrency    = "concurrency"
	FindingCategoryDataLoss       = "data_loss"
	FindingCategoryStandards      = "standards"
	FindingCategorySpec           = "spec"
	FindingCategoryTest           = "test"
	FindingCategoryPerformance    = "performance"
	FindingCategorySimplification = "simplification"
	FindingCategoryDeadTest       = "dead_test"
	FindingCategoryOther          = "other"

	FindingTriagePending   = "pending"
	FindingTriageConfirmed = "confirmed"
	FindingTriageDisputed  = "disputed"
	FindingTriageDismissed = "dismissed"

	FindingHumanPending  = "pending"
	FindingHumanApproved = "approved"
	FindingHumanRejected = "rejected"

	FindingMessageAuthorMainAgent = "main_agent"
	FindingMessageAuthorHuman     = "human"
	FindingMessageAuthorReviewer  = "reviewer"

	FindingStanceChallenge  = "challenge"
	FindingStanceQuestion   = "question"
	FindingStanceMaintained = "maintained"
	FindingStanceRevised    = "revised"
	FindingStanceWithdrawn  = "withdrawn"
	FindingStanceFailed     = "failed"

	ReviewerAgy   = "agy"
	ReviewerCodex = "codex"

	MaxMainAgentRebuttalsPerFinding = 1
	maxAuditErrorExcerpt            = 800

	reviewAuditColumns = `id, review_id, revision, mode, base_revision, workflow_id, workflow_run_id, status, triage_summary_md, error_message, graph_edges_json, plan_json, created_at, updated_at`
	reviewRunColumns   = `id, audit_id, reviewer, node_key, node_kind, label, status, stage_message, session_id, summary_md, error_message, model, reasoning_effort, focus_md, target_bundles, assigned_skills, raw_finding_count, skip_reason, (prompt_md <> ''), started_at, finished_at, updated_at`
	reviewFindColumns  = `id, audit_id, review_id, revision, reviewer, node_key, duplicate_of_id, severity, likelihood, category, file_path, side, start_line, end_line, code_snippet, title, body_md, trigger_md, suggested_fix_md, references_json, triage_status, main_agent_note, main_agent_rebuttals, human_decision, fixed_in_revision, found_by_nodes, anchor_verified, created_at, updated_at`
	reviewMsgColumns   = `id, finding_id, COALESCE(reply_to_message_id, 0), author, reviewer, stance, body_md, references_json, created_at`
)

// DefaultReviewers lists the independent CLI reviewers run on each code review audit.
var DefaultReviewers = []string{ReviewerAgy, ReviewerCodex}

// ReviewAudit holds top-level metadata for one multi-agent review workflow execution.
type ReviewAudit struct {
	ID              string            `json:"id"`
	ReviewID        string            `json:"review_id"`
	Revision        int               `json:"revision"`
	Mode            string            `json:"mode"`
	BaseRevision    int               `json:"base_revision,omitzero"`
	WorkflowID      string            `json:"workflow_id"`
	WorkflowRunID   string            `json:"workflow_run_id,omitempty"`
	Status          string            `json:"status"`
	TriageSummaryMD string            `json:"triage_summary_md,omitempty"`
	ErrorMessage    string            `json:"error_message,omitempty"`
	GraphEdges      []ReviewGraphEdge `json:"graph_edges,omitempty"`
	PlanJSON        json.RawMessage   `json:"-"`
	CreatedAt       time.Time         `json:"created_at"`
	UpdatedAt       time.Time         `json:"updated_at"`
}

// ReviewAuditSummary carries compact audit status counts for review list rows.
type ReviewAuditSummary struct {
	AuditID          string `json:"audit_id"`
	Revision         int    `json:"revision"`
	Status           string `json:"status"`
	TotalReviewers   int    `json:"total_reviewers"`
	DoneReviewers    int    `json:"done_reviewers"`
	FailedReviewers  int    `json:"failed_reviewers,omitzero"`
	TotalFindings    int    `json:"total_findings"`
	ConfirmedCount   int    `json:"confirmed_count"`
	DismissedCount   int    `json:"dismissed_count"`
	ApprovedFixCount int    `json:"approved_fix_count"`
	FixedCount       int    `json:"fixed_count"`
}

// InjectedContextItem records one krakozhia-injected file or skill materialized for a reviewer run (excluding host disk skills).
type InjectedContextItem struct {
	Name        string `json:"name"`
	Kind        string `json:"kind"`
	Description string `json:"description,omitempty"`
	ContentMD   string `json:"content_md"`
}

// Review audit prompt history phase values.
const (
	ReviewAuditPromptPhasePass1       = "pass1"
	ReviewAuditPromptPhaseFollowup    = "followup"
	ReviewAuditPromptPhasePlanner     = "planner"
	ReviewAuditPromptPhaseSynthesizer = "synthesizer"
)

// ReviewAuditPromptHistoryEntry records one immutable prompt attempt for an audit node.
type ReviewAuditPromptHistoryEntry struct {
	ID              int64                 `json:"id"`
	AuditID         string                `json:"audit_id"`
	NodeKey         string                `json:"node_key"`
	Attempt         int                   `json:"attempt"`
	Phase           string                `json:"phase"`
	FindingID       *int64                `json:"finding_id,omitempty"`
	MessageID       *int64                `json:"message_id,omitempty"`
	PromptMD        string                `json:"prompt_md"`
	InjectedContext []InjectedContextItem `json:"injected_context"`
	CreatedAt       time.Time             `json:"created_at"`
}

// RecordReviewAuditPromptResult returns the database ID and per-phase attempt number for a recorded prompt.
type RecordReviewAuditPromptResult struct {
	ID      int64
	Attempt int
}

// RecordReviewAuditPromptInput records one prompt and context snapshot in review_audit_prompt_history.
type RecordReviewAuditPromptInput struct {
	ReviewID        string
	AuditID         string
	NodeKey         string
	Phase           string
	FindingID       *int64
	MessageID       *int64
	PromptMD        string
	InjectedContext []InjectedContextItem
}

// ReviewAuditRunPrompt carries the read-only prompt and injected krakozhia context snapshot recorded for one reviewer run.
type ReviewAuditRunPrompt struct {
	Reviewer        string                `json:"reviewer"`
	Status          string                `json:"status"`
	PromptMD        string                `json:"prompt_md"`
	InjectedContext []InjectedContextItem `json:"injected_context"`
	StartedAt       *time.Time            `json:"started_at,omitempty"`
	FinishedAt      *time.Time            `json:"finished_at,omitempty"`
}

// ReviewAuditRun tracks one node execution (gate, planner, reviewer, specialist, or synthesizer) within an audit.
type ReviewAuditRun struct {
	ID              int64      `json:"id"`
	AuditID         string     `json:"audit_id"`
	Reviewer        string     `json:"reviewer"`
	NodeKey         string     `json:"node_key"`
	NodeKind        string     `json:"node_kind"`
	Label           string     `json:"label"`
	Status          string     `json:"status"`
	StageMessage    string     `json:"stage_message,omitempty"`
	SessionID       string     `json:"session_id,omitempty"`
	SummaryMD       string     `json:"summary_md,omitempty"`
	ErrorMessage    string     `json:"error_message,omitempty"`
	Model           string     `json:"model,omitempty"`
	ReasoningEffort string     `json:"reasoning_effort,omitempty"`
	FocusMD         string     `json:"focus_md,omitempty"`
	TargetBundles   []string   `json:"target_bundles,omitempty"`
	AssignedSkills  []string   `json:"assigned_skills,omitempty"`
	RawFindingCount int        `json:"raw_finding_count,omitzero"`
	SkipReason      string     `json:"skip_reason,omitempty"`
	HasPrompt       bool       `json:"has_prompt,omitzero"`
	StartedAt       *time.Time `json:"started_at,omitempty"`
	FinishedAt      *time.Time `json:"finished_at,omitempty"`
	UpdatedAt       time.Time  `json:"updated_at"`
}

// ReviewFindingMessage stores one rebuttal challenge, human question, or reviewer response on a finding.
type ReviewFindingMessage struct {
	ID               int64                 `json:"id"`
	FindingID        int64                 `json:"finding_id"`
	ReplyToMessageID int64                 `json:"reply_to_message_id,omitzero"`
	Author           string                `json:"author"`
	Reviewer         string                `json:"reviewer,omitempty"`
	Stance           string                `json:"stance,omitempty"`
	BodyMD           string                `json:"body_md"`
	References       []ReviewCodeReference `json:"references,omitempty"`
	CreatedAt        time.Time             `json:"created_at"`
}

// ReviewFinding represents one structured finding emitted by a reviewer agent plus triage and human fix state.
type ReviewFinding struct {
	ID                 int64                  `json:"id"`
	AuditID            string                 `json:"audit_id"`
	ReviewID           string                 `json:"review_id"`
	Revision           int                    `json:"revision"`
	Reviewer           string                 `json:"reviewer"`
	NodeKey            string                 `json:"node_key,omitempty"`
	DuplicateOfID      *int64                 `json:"duplicate_of_id,omitempty"`
	Severity           string                 `json:"severity"`
	Likelihood         string                 `json:"likelihood"`
	Category           string                 `json:"category"`
	FilePath           string                 `json:"file_path,omitempty"`
	Side               string                 `json:"side"`
	StartLine          int                    `json:"start_line,omitzero"`
	EndLine            int                    `json:"end_line,omitzero"`
	CodeSnippet        string                 `json:"code_snippet,omitempty"`
	Title              string                 `json:"title"`
	BodyMD             string                 `json:"body_md"`
	TriggerMD          string                 `json:"trigger_md,omitempty"`
	SuggestedFixMD     string                 `json:"suggested_fix_md,omitempty"`
	References         []ReviewCodeReference  `json:"references,omitempty"`
	TriageStatus       string                 `json:"triage_status"`
	MainAgentNote      string                 `json:"main_agent_note,omitempty"`
	MainAgentRebuttals int                    `json:"main_agent_rebuttals,omitzero"`
	HumanDecision      string                 `json:"human_decision"`
	FixedInRevision    int                    `json:"fixed_in_revision,omitzero"`
	FoundByNodes       []string               `json:"found_by_nodes,omitempty"`
	AnchorVerified     *bool                  `json:"anchor_verified,omitempty"`
	Messages           []ReviewFindingMessage `json:"messages"`
	CreatedAt          time.Time              `json:"created_at"`
	UpdatedAt          time.Time              `json:"updated_at"`
}

// ReviewAuditDetail combines one audit with its reviewer runs and findings.
type ReviewAuditDetail struct {
	Audit    ReviewAudit      `json:"audit"`
	Runs     []ReviewAuditRun `json:"runs"`
	Findings []ReviewFinding  `json:"findings"`
}

// CreateReviewAuditInput starts a new audit record and its queued reviewer run rows.
type CreateReviewAuditInput struct {
	ReviewID               string
	Revision               int
	Mode                   string
	BaseRevision           int
	Reviewers              []string
	InitialRuns            []AuditGraphRunSeed
	GraphEdges             []ReviewGraphEdge
	OnlyIfFirstForRevision bool
}

// CreateReviewAuditResult reports whether an audit was created or skipped by OnlyIfFirstForRevision.
type CreateReviewAuditResult struct {
	Created       bool
	Detail        ReviewAuditDetail
	PriorSessions map[string]string
}

// UpdateReviewAuditRunInput updates live progress metadata for one reviewer or graph node run.
type UpdateReviewAuditRunInput struct {
	ReviewID        string
	AuditID         string
	Reviewer        string
	NodeKey         string
	Status          string
	StageMessage    string
	SessionID       string
	ErrorMessage    string
	PromptMD        string
	InjectedContext []InjectedContextItem
}

// ReviewFindingInput defines one finding submitted by a reviewer CLI activity.
type ReviewFindingInput struct {
	Severity       string                `json:"severity"`
	Likelihood     string                `json:"likelihood,omitempty"`
	Category       string                `json:"category,omitempty"`
	FilePath       string                `json:"file_path,omitempty"`
	Side           string                `json:"side,omitempty"`
	StartLine      int                   `json:"start_line,omitzero"`
	EndLine        int                   `json:"end_line,omitzero"`
	Title          string                `json:"title"`
	BodyMD         string                `json:"body_md"`
	TriggerMD      string                `json:"trigger_md,omitempty"`
	SuggestedFixMD string                `json:"suggested_fix_md,omitempty"`
	References     []ReviewCodeReference `json:"references,omitempty"`
}

// CompleteReviewAuditRunInput persists one reviewer or specialist node's completed summary and structured findings.
type CompleteReviewAuditRunInput struct {
	ReviewID  string
	AuditID   string
	Reviewer  string
	NodeKey   string
	SessionID string
	SummaryMD string
	Findings  []ReviewFindingInput
}

// ReviewAuditWakeup describes a durable pending audit state to replay on review watch connect.
type ReviewAuditWakeup struct {
	Event       string
	AuditID     string
	Revision    int
	AuditStatus string
}

// IsTerminalAuditStatus reports whether an audit is no longer active.
func IsTerminalAuditStatus(status string) bool {
	switch status {
	case AuditStatusCompleted, AuditStatusFailed, AuditStatusCancelled:
		return true
	default:
		return false
	}
}

// NormalizeReviewerName validates and canonicalizes a reviewer slug.
func NormalizeReviewerName(raw string) (string, error) {
	clean := strings.ToLower(strings.TrimSpace(raw))
	if clean == "" {
		return "", fmt.Errorf("%w: reviewer name is required", ErrInvalidInput)
	}
	for _, r := range clean {
		ok := (r >= 'a' && r <= 'z') || (r >= '0' && r <= '9') || r == '-' || r == '_'
		if !ok {
			return "", fmt.Errorf("%w: invalid reviewer name %q", ErrInvalidInput, raw)
		}
	}
	return clean, nil
}

func normalizeReviewerList(raw []string) ([]string, error) {
	if len(raw) == 0 {
		return slices.Clone(DefaultReviewers), nil
	}
	seen := make(map[string]struct{}, len(raw))
	out := make([]string, 0, len(raw))
	for _, r := range raw {
		clean, err := NormalizeReviewerName(r)
		if err != nil {
			return nil, err
		}
		if _, dup := seen[clean]; dup {
			continue
		}
		seen[clean] = struct{}{}
		out = append(out, clean)
	}
	if len(out) == 0 {
		return nil, fmt.Errorf("%w: at least one reviewer is required", ErrInvalidInput)
	}
	return out, nil
}

func validateAuditMode(raw string) (string, error) {
	clean := strings.ToLower(strings.TrimSpace(cmp.Or(raw, AuditModeFull)))
	switch clean {
	case AuditModeFull, AuditModeDelta:
		return clean, nil
	default:
		return "", fmt.Errorf("%w: invalid audit mode %q", ErrInvalidInput, raw)
	}
}

func normalizeFindingSeverity(raw string) string {
	switch strings.ToLower(strings.TrimSpace(raw)) {
	case FindingSeverityCritical:
		return FindingSeverityCritical
	case FindingSeverityHigh:
		return FindingSeverityHigh
	case FindingSeverityLow:
		return FindingSeverityLow
	default:
		return FindingSeverityMedium
	}
}

func normalizeFindingLikelihood(raw string) string {
	switch strings.ToLower(strings.TrimSpace(raw)) {
	case FindingLikelihoodHigh:
		return FindingLikelihoodHigh
	case FindingLikelihoodLow:
		return FindingLikelihoodLow
	default:
		return FindingLikelihoodMedium
	}
}

func normalizeFindingCategory(raw string) string {
	switch strings.ToLower(strings.TrimSpace(raw)) {
	case FindingCategoryBug,
		FindingCategorySecurity,
		FindingCategoryConcurrency,
		FindingCategoryDataLoss,
		FindingCategoryStandards,
		FindingCategorySpec,
		FindingCategoryTest,
		FindingCategoryPerformance,
		FindingCategorySimplification,
		FindingCategoryDeadTest,
		FindingCategoryOther:
		return strings.ToLower(strings.TrimSpace(raw))
	default:
		return FindingCategoryBug
	}
}

func sanitizeAuditError(raw string) string {
	trimmed := strings.TrimSpace(raw)
	if trimmed == "" {
		return ""
	}
	if len(secrets.Scan(trimmed)) > 0 {
		return "[error redacted: matched secret rule]"
	}
	runes := []rune(trimmed)
	if len(runes) > maxAuditErrorExcerpt {
		return string(runes[:maxAuditErrorExcerpt]) + "..."
	}
	return trimmed
}

// CreateReviewAudit inserts a new audit and queued per-reviewer runs for a ready revision.
func (s *Store) CreateReviewAudit(ctx context.Context, in *CreateReviewAuditInput) (CreateReviewAuditResult, error) {
	if in == nil {
		return CreateReviewAuditResult{}, fmt.Errorf("%w: audit input is required", ErrInvalidInput)
	}
	reviewID := strings.TrimSpace(in.ReviewID)
	if reviewID == "" {
		return CreateReviewAuditResult{}, fmt.Errorf("%w: review_id is required", ErrInvalidInput)
	}
	if in.Revision < 0 || in.BaseRevision < 0 {
		return CreateReviewAuditResult{}, fmt.Errorf("%w: revision must be non-negative", ErrInvalidInput)
	}
	mode, err := validateAuditMode(in.Mode)
	if err != nil {
		return CreateReviewAuditResult{}, err
	}
	reviewers, err := normalizeReviewerList(in.Reviewers)
	if err != nil {
		return CreateReviewAuditResult{}, err
	}

	tx, err := s.pool.Begin(ctx)
	if err != nil {
		return CreateReviewAuditResult{}, err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	var reviewStatus string
	var currentRev int
	err = tx.QueryRow(ctx, `
		SELECT status, current_revision FROM reviews WHERE id = $1 FOR UPDATE`, reviewID).
		Scan(&reviewStatus, &currentRev)
	if errors.Is(err, pgx.ErrNoRows) {
		return CreateReviewAuditResult{}, ErrNotFound
	}
	if err != nil {
		return CreateReviewAuditResult{}, err
	}
	if reviewStatus == ReviewStatusArchived {
		return CreateReviewAuditResult{}, fmt.Errorf("%w: review is archived, reopen it before starting an audit", ErrConflict)
	}

	targetRev := in.Revision
	if targetRev == 0 {
		targetRev = currentRev
	}
	var revStatus string
	err = tx.QueryRow(ctx, `
		SELECT status FROM review_revisions WHERE review_id = $1 AND revision = $2`, reviewID, targetRev).
		Scan(&revStatus)
	if errors.Is(err, pgx.ErrNoRows) {
		return CreateReviewAuditResult{}, ErrNotFound
	}
	if err != nil {
		return CreateReviewAuditResult{}, err
	}
	if revStatus != RevisionStatusReady {
		return CreateReviewAuditResult{}, fmt.Errorf("%w: revision %d must be ready before auditing", ErrConflict, targetRev)
	}

	if in.OnlyIfFirstForRevision {
		var exists bool
		if err := tx.QueryRow(ctx, `
			SELECT EXISTS (SELECT 1 FROM review_audits WHERE review_id = $1 AND revision = $2)`,
			reviewID, targetRev).Scan(&exists); err != nil {
			return CreateReviewAuditResult{}, err
		}
		if exists {
			return CreateReviewAuditResult{Created: false}, nil
		}
	}

	baseRev := in.BaseRevision
	if mode == AuditModeDelta {
		if targetRev <= 1 {
			mode = AuditModeFull
			baseRev = 0
		} else if baseRev == 0 || baseRev >= targetRev {
			baseRev = targetRev - 1
		}
	} else {
		baseRev = 0
	}

	priorSessions, err := loadPriorReviewerSessionsTx(ctx, tx, reviewID, targetRev)
	if err != nil {
		return CreateReviewAuditResult{}, err
	}

	auditID, err := generatePrefixedID("aud_")
	if err != nil {
		return CreateReviewAuditResult{}, err
	}
	workflowID := fmt.Sprintf("review-audit-%s-r%d-%s", reviewID, targetRev, auditID)

	edgesJSON, err := marshalGraphEdges(in.GraphEdges)
	if err != nil {
		return CreateReviewAuditResult{}, fmt.Errorf("marshal graph_edges_json: %w", err)
	}
	audit, err := scanReviewAudit(tx.QueryRow(ctx, `
		INSERT INTO review_audits (id, review_id, revision, mode, base_revision, workflow_id, status, graph_edges_json)
		VALUES ($1, $2, $3, $4, $5, $6, $7, $8::jsonb)
		RETURNING `+reviewAuditColumns,
		auditID, reviewID, targetRev, mode, baseRev, workflowID, AuditStatusQueued, edgesJSON))
	if err != nil {
		return CreateReviewAuditResult{}, err
	}

	seeds := in.InitialRuns
	if len(seeds) == 0 {
		seeds = make([]AuditGraphRunSeed, 0, len(reviewers))
		for _, reviewer := range reviewers {
			seeds = append(seeds, AuditGraphRunSeed{
				NodeKey:  reviewer,
				Reviewer: reviewer,
				NodeKind: AuditNodeKindReviewer,
				Label:    reviewer,
				Status:   AuditRunStatusQueued,
			})
		}
	}
	for i := range seeds {
		if err := upsertAuditRunSeedTx(ctx, tx, auditID, &seeds[i]); err != nil {
			return CreateReviewAuditResult{}, err
		}
	}
	runs, err := listReviewAuditRunsTx(ctx, tx, auditID)
	if err != nil {
		return CreateReviewAuditResult{}, err
	}

	if err := tx.Commit(ctx); err != nil {
		return CreateReviewAuditResult{}, err
	}
	return CreateReviewAuditResult{
		Created: true,
		Detail: ReviewAuditDetail{
			Audit:    audit,
			Runs:     runs,
			Findings: []ReviewFinding{},
		},
		PriorSessions: priorSessions,
	}, nil
}

// SetReviewAuditWorkflowRun records Temporal's execution RunID for an audit.
func (s *Store) SetReviewAuditWorkflowRun(ctx context.Context, auditID, workflowID, runID string) error {
	cleanID := strings.TrimSpace(auditID)
	if cleanID == "" {
		return fmt.Errorf("%w: audit_id is required", ErrInvalidInput)
	}
	tag, err := s.pool.Exec(ctx, `
		UPDATE review_audits
		SET workflow_id = CASE WHEN $2 <> '' THEN $2 ELSE workflow_id END,
		    workflow_run_id = $3,
		    updated_at = NOW()
		WHERE id = $1`,
		cleanID, strings.TrimSpace(workflowID), strings.TrimSpace(runID))
	if err != nil {
		return err
	}
	if tag.RowsAffected() == 0 {
		return ErrNotFound
	}
	return nil
}

// UpdateReviewAuditRunStatus updates one reviewer run's status, stage message, or session ID.
func (s *Store) UpdateReviewAuditRunStatus(ctx context.Context, in *UpdateReviewAuditRunInput) (ReviewAuditRun, error) {
	if in == nil {
		return ReviewAuditRun{}, fmt.Errorf("%w: update input is required", ErrInvalidInput)
	}
	reviewID := strings.TrimSpace(in.ReviewID)
	auditID := strings.TrimSpace(in.AuditID)
	nodeKey, _, err := resolveNodeKeyAndReviewer(in.NodeKey, in.Reviewer)
	if err != nil {
		return ReviewAuditRun{}, err
	}
	if reviewID == "" || auditID == "" {
		return ReviewAuditRun{}, fmt.Errorf("%w: review_id and audit_id are required", ErrInvalidInput)
	}
	cleanStatus := strings.TrimSpace(in.Status)
	if cleanStatus != "" {
		if cleanStatus, err = normalizeAuditRunStatus(cleanStatus); err != nil {
			return ReviewAuditRun{}, err
		}
	}

	tx, err := s.pool.Begin(ctx)
	if err != nil {
		return ReviewAuditRun{}, err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	var auditStatus string
	err = tx.QueryRow(ctx, `
		SELECT status FROM review_audits WHERE id = $1 AND review_id = $2 FOR UPDATE`,
		auditID, reviewID).Scan(&auditStatus)
	if errors.Is(err, pgx.ErrNoRows) {
		return ReviewAuditRun{}, ErrNotFound
	}
	if err != nil {
		return ReviewAuditRun{}, err
	}
	if auditStatus == AuditStatusCancelled {
		return ReviewAuditRun{}, fmt.Errorf("%w: audit %s is cancelled", ErrConflict, auditID)
	}

	stage := sanitizeAuditError(in.StageMessage)
	errMsg := sanitizeAuditError(in.ErrorMessage)
	sessionID := strings.TrimSpace(in.SessionID)
	promptMD := strings.TrimSpace(in.PromptMD)
	var injectedJSON []byte
	if len(in.InjectedContext) > 0 {
		injectedJSON, err = json.Marshal(in.InjectedContext)
		if err != nil {
			return ReviewAuditRun{}, fmt.Errorf("marshal injected context: %w", err)
		}
	}

	run, err := scanReviewAuditRun(tx.QueryRow(ctx, `
		UPDATE review_audit_runs
		SET status = CASE WHEN $3 <> '' THEN $3 ELSE status END,
		    stage_message = CASE WHEN $4 <> '' THEN $4 ELSE stage_message END,
		    session_id = CASE WHEN $5 <> '' THEN $5 ELSE session_id END,
		    error_message = CASE WHEN $6 <> '' THEN $6 ELSE error_message END,
		    prompt_md = CASE WHEN $7 <> '' THEN $7 ELSE prompt_md END,
		    injected_context_json = CASE WHEN $8::jsonb IS NOT NULL THEN $8::jsonb ELSE injected_context_json END,
		    started_at = CASE WHEN $3 = 'running' AND started_at IS NULL THEN NOW() ELSE started_at END,
		    finished_at = CASE WHEN $3 IN ('completed', 'failed', 'cancelled', 'skipped') THEN NOW() ELSE finished_at END,
		    updated_at = NOW()
		WHERE audit_id = $1 AND node_key = $2
		RETURNING `+reviewRunColumns,
		auditID, nodeKey, cleanStatus, stage, sessionID, errMsg, promptMD, injectedJSON))
	if errors.Is(err, pgx.ErrNoRows) {
		return ReviewAuditRun{}, ErrNotFound
	}
	if err != nil {
		return ReviewAuditRun{}, err
	}

	if promptMD != "" || len(injectedJSON) > 0 {
		historyJSON := injectedJSON
		if len(historyJSON) == 0 {
			historyJSON = []byte("[]")
		}
		if _, err := tx.Exec(ctx, `
			INSERT INTO review_audit_prompt_history (audit_id, node_key, attempt, phase, prompt_md, injected_context_json)
			SELECT $1, $2, COALESCE(MAX(attempt), 0) + 1, $3, $4, $5::jsonb
			FROM review_audit_prompt_history
			WHERE audit_id = $1 AND node_key = $2 AND phase = $3`,
			auditID, nodeKey, ReviewAuditPromptPhasePass1, promptMD, historyJSON,
		); err != nil {
			return ReviewAuditRun{}, err
		}
	}

	if cleanStatus == AuditRunStatusRunning && auditStatus == AuditStatusQueued {
		if _, err := tx.Exec(ctx, `
			UPDATE review_audits SET status = $2, updated_at = NOW() WHERE id = $1`,
			auditID, AuditStatusReviewing); err != nil {
			return ReviewAuditRun{}, err
		}
	}

	if err := tx.Commit(ctx); err != nil {
		return ReviewAuditRun{}, err
	}
	return run, nil
}

// CompleteReviewAuditRun replaces findings for one reviewer on an audit and marks that run completed.
func (s *Store) CompleteReviewAuditRun(ctx context.Context, in *CompleteReviewAuditRunInput) (ReviewAuditDetail, error) {
	if in == nil {
		return ReviewAuditDetail{}, fmt.Errorf("%w: completion input is required", ErrInvalidInput)
	}
	reviewID := strings.TrimSpace(in.ReviewID)
	auditID := strings.TrimSpace(in.AuditID)
	nodeKey, reviewer, err := resolveNodeKeyAndReviewer(in.NodeKey, in.Reviewer)
	if err != nil {
		return ReviewAuditDetail{}, err
	}
	if reviewID == "" || auditID == "" {
		return ReviewAuditDetail{}, fmt.Errorf("%w: review_id and audit_id are required", ErrInvalidInput)
	}

	summaryMD := strings.TrimSpace(normalizeEscapedNamespaces(in.SummaryMD))
	if err := scanLabeledSecrets("summary_md", summaryMD); err != nil {
		return ReviewAuditDetail{}, err
	}

	tx, err := s.pool.Begin(ctx)
	if err != nil {
		return ReviewAuditDetail{}, err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	var auditStatus string
	var revision int
	err = tx.QueryRow(ctx, `
		SELECT status, revision FROM review_audits WHERE id = $1 AND review_id = $2 FOR UPDATE`,
		auditID, reviewID).Scan(&auditStatus, &revision)
	if errors.Is(err, pgx.ErrNoRows) {
		return ReviewAuditDetail{}, ErrNotFound
	}
	if err != nil {
		return ReviewAuditDetail{}, err
	}
	switch auditStatus {
	case AuditStatusCancelled, AuditStatusCompleted, AuditStatusFailed, AuditStatusFixesApproved:
		return ReviewAuditDetail{}, fmt.Errorf("%w: audit %s is %s", ErrConflict, auditID, auditStatus)
	}

	files, err := loadReviewFilesTx(ctx, tx, reviewID, revision)
	if err != nil {
		return ReviewAuditDetail{}, err
	}
	fileByPath := make(map[string]*ReviewFile, len(files))
	for i := range files {
		if norm, nErr := normalizeReviewPath(files[i].Path); nErr == nil {
			fileByPath[norm] = &files[i]
		}
		fileByPath[files[i].Path] = &files[i]
	}

	if _, err := tx.Exec(ctx, `
		DELETE FROM review_findings WHERE audit_id = $1 AND node_key = $2`,
		auditID, nodeKey); err != nil {
		return ReviewAuditDetail{}, err
	}

	rawCount := 0
	for i := range in.Findings {
		f := &in.Findings[i]
		title := strings.TrimSpace(normalizeEscapedNamespaces(f.Title))
		body := strings.TrimSpace(normalizeEscapedNamespaces(f.BodyMD))
		if title == "" || body == "" {
			continue
		}
		trigger := strings.TrimSpace(normalizeEscapedNamespaces(f.TriggerMD))
		fix := strings.TrimSpace(normalizeEscapedNamespaces(f.SuggestedFixMD))
		if err := checkFindingSecrets(title, body, trigger, fix); err != nil {
			return ReviewAuditDetail{}, err
		}
		refs, err := normalizeReviewCodeReferences(f.References)
		if err != nil {
			return ReviewAuditDetail{}, err
		}
		refsJSON, err := marshalReviewCodeReferences(refs)
		if err != nil {
			return ReviewAuditDetail{}, err
		}

		rawVerified := verifyRawFindingAnchor(f, fileByPath)
		anchor := anchorFindingLocation(f, fileByPath)
		if _, err := tx.Exec(ctx, `
			INSERT INTO review_findings (
				audit_id, review_id, revision, reviewer, node_key, severity, likelihood, category,
				file_path, side, start_line, end_line, code_snippet,
				title, body_md, trigger_md, suggested_fix_md, references_json, found_by_nodes, anchor_verified
			)
			VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18::jsonb, $19, $20)`,
			auditID, reviewID, revision, reviewer, nodeKey,
			normalizeFindingSeverity(f.Severity),
			normalizeFindingLikelihood(f.Likelihood),
			normalizeFindingCategory(f.Category),
			anchor.filePath, anchor.side, anchor.startLine, anchor.endLine, anchor.snippet,
			title, body, trigger, fix, refsJSON, []string{nodeKey}, rawVerified); err != nil {
			return ReviewAuditDetail{}, err
		}
		rawCount++
	}

	tag, err := tx.Exec(ctx, `
		UPDATE review_audit_runs
		SET status = $3,
		    stage_message = 'Completed',
		    session_id = CASE WHEN $4 <> '' THEN $4 ELSE session_id END,
		    summary_md = $5,
		    raw_finding_count = $6,
		    error_message = '',
		    started_at = COALESCE(started_at, NOW()),
		    finished_at = NOW(),
		    updated_at = NOW()
		WHERE audit_id = $1 AND node_key = $2`,
		auditID, nodeKey, AuditRunStatusCompleted, strings.TrimSpace(in.SessionID), summaryMD, rawCount)
	if err != nil {
		return ReviewAuditDetail{}, err
	}
	if tag.RowsAffected() == 0 {
		return ReviewAuditDetail{}, ErrNotFound
	}

	if _, err := tx.Exec(ctx, `UPDATE review_audits SET updated_at = NOW() WHERE id = $1`, auditID); err != nil {
		return ReviewAuditDetail{}, err
	}

	detail, err := loadReviewAuditDetailTx(ctx, tx, auditID)
	if err != nil {
		return ReviewAuditDetail{}, err
	}
	if err := tx.Commit(ctx); err != nil {
		return ReviewAuditDetail{}, err
	}
	return detail, nil
}

// FailReviewAuditNode marks one graph node failed keyed by nodeKey (falling back to reviewer).
func (s *Store) FailReviewAuditNode(ctx context.Context, reviewID, auditID, nodeKey, reviewer, sessionID, errMsg string) (ReviewAuditDetail, error) {
	cleanReview := strings.TrimSpace(reviewID)
	cleanAudit := strings.TrimSpace(auditID)
	cleanNode, _, err := resolveNodeKeyAndReviewer(nodeKey, reviewer)
	if err != nil {
		return ReviewAuditDetail{}, err
	}
	if cleanReview == "" || cleanAudit == "" {
		return ReviewAuditDetail{}, fmt.Errorf("%w: review_id and audit_id are required", ErrInvalidInput)
	}

	tx, err := s.pool.Begin(ctx)
	if err != nil {
		return ReviewAuditDetail{}, err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	var auditStatus string
	err = tx.QueryRow(ctx, `
		SELECT status FROM review_audits WHERE id = $1 AND review_id = $2 FOR UPDATE`,
		cleanAudit, cleanReview).Scan(&auditStatus)
	if errors.Is(err, pgx.ErrNoRows) {
		return ReviewAuditDetail{}, ErrNotFound
	}
	if err != nil {
		return ReviewAuditDetail{}, err
	}
	if auditStatus == AuditStatusCancelled {
		detail, err := loadReviewAuditDetailTx(ctx, tx, cleanAudit)
		if err != nil {
			return ReviewAuditDetail{}, err
		}
		return detail, nil
	}

	cleanErr := cmp.Or(sanitizeAuditError(errMsg), "reviewer run failed")
	tag, err := tx.Exec(ctx, `
		UPDATE review_audit_runs
		SET status = $3,
		    stage_message = 'Failed',
		    session_id = CASE WHEN $4 <> '' THEN $4 ELSE session_id END,
		    error_message = $5,
		    started_at = COALESCE(started_at, NOW()),
		    finished_at = NOW(),
		    updated_at = NOW()
		WHERE audit_id = $1 AND node_key = $2`,
		cleanAudit, cleanNode, AuditRunStatusFailed, strings.TrimSpace(sessionID), cleanErr)
	if err != nil {
		return ReviewAuditDetail{}, err
	}
	if tag.RowsAffected() == 0 {
		return ReviewAuditDetail{}, ErrNotFound
	}

	if _, err := tx.Exec(ctx, `UPDATE review_audits SET updated_at = NOW() WHERE id = $1`, cleanAudit); err != nil {
		return ReviewAuditDetail{}, err
	}

	detail, err := loadReviewAuditDetailTx(ctx, tx, cleanAudit)
	if err != nil {
		return ReviewAuditDetail{}, err
	}
	if err := tx.Commit(ctx); err != nil {
		return ReviewAuditDetail{}, err
	}
	return detail, nil
}

// FailedReviewerRun records a reviewer or graph node that failed or timed out before reporting back to the server.
type FailedReviewerRun struct {
	Reviewer string `json:"reviewer"`
	NodeKey  string `json:"node_key,omitempty"`
	Error    string `json:"error,omitempty"`
}

// FinalizeReviewAuditInput carries optional workflow-observed failures when finalizing an audit pass.
type FinalizeReviewAuditInput struct {
	ReviewID        string
	AuditID         string
	FailedReviewers []FailedReviewerRun
	RebuttalFailure string
}

// FinalizeReviewAuditPass transitions an audit after Pass 1 fan-out completes across all reviewers.
func (s *Store) FinalizeReviewAuditPass(ctx context.Context, reviewID, auditID string) (ReviewAuditDetail, error) {
	return s.FinalizeReviewAuditPassWithFailures(ctx, &FinalizeReviewAuditInput{
		ReviewID: reviewID,
		AuditID:  auditID,
	})
}

// FinalizeReviewAuditPassWithFailures reconciles timed-out reviewer runs or failed rebuttals and transitions audit status.
func (s *Store) FinalizeReviewAuditPassWithFailures(ctx context.Context, in *FinalizeReviewAuditInput) (ReviewAuditDetail, error) {
	if in == nil {
		return ReviewAuditDetail{}, fmt.Errorf("%w: finalize input is required", ErrInvalidInput)
	}
	cleanReview := strings.TrimSpace(in.ReviewID)
	cleanAudit := strings.TrimSpace(in.AuditID)
	if cleanReview == "" || cleanAudit == "" {
		return ReviewAuditDetail{}, fmt.Errorf("%w: review_id and audit_id are required", ErrInvalidInput)
	}

	tx, err := s.pool.Begin(ctx)
	if err != nil {
		return ReviewAuditDetail{}, err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	var auditStatus string
	err = tx.QueryRow(ctx, `
		SELECT status FROM review_audits WHERE id = $1 AND review_id = $2 FOR UPDATE`,
		cleanAudit, cleanReview).Scan(&auditStatus)
	if errors.Is(err, pgx.ErrNoRows) {
		return ReviewAuditDetail{}, ErrNotFound
	}
	if err != nil {
		return ReviewAuditDetail{}, err
	}
	if auditStatus == AuditStatusCancelled {
		detail, err := loadReviewAuditDetailTx(ctx, tx, cleanAudit)
		if err != nil {
			return ReviewAuditDetail{}, err
		}
		return detail, nil
	}

	if auditStatus == AuditStatusRebuttalRunning && strings.TrimSpace(in.RebuttalFailure) != "" {
		if _, err := tx.Exec(ctx, `
			UPDATE review_findings
			SET triage_status = $2, updated_at = NOW()
			WHERE audit_id = $1 AND triage_status = $3`,
			cleanAudit, FindingTriagePending, FindingTriageDisputed); err != nil {
			return ReviewAuditDetail{}, err
		}
		if _, err := tx.Exec(ctx, `
			UPDATE review_audits
			SET status = $2, error_message = $3, updated_at = NOW()
			WHERE id = $1`,
			cleanAudit, AuditStatusAwaitingTriage, sanitizeAuditError("rebuttal failed: "+in.RebuttalFailure)); err != nil {
			return ReviewAuditDetail{}, err
		}
		detail, err := loadReviewAuditDetailTx(ctx, tx, cleanAudit)
		if err != nil {
			return ReviewAuditDetail{}, err
		}
		if err := tx.Commit(ctx); err != nil {
			return ReviewAuditDetail{}, err
		}
		return detail, nil
	}

	for _, fr := range in.FailedReviewers {
		nodeKey, _, normErr := resolveNodeKeyAndReviewer(fr.NodeKey, fr.Reviewer)
		if normErr != nil {
			continue
		}
		errMsg := sanitizeAuditError(cmp.Or(strings.TrimSpace(fr.Error), "reviewer activity failed"))
		if _, err := tx.Exec(ctx, `
			UPDATE review_audit_runs
			SET status = $3,
			    stage_message = 'Failed',
			    error_message = CASE WHEN error_message <> '' THEN error_message ELSE $4 END,
			    finished_at = COALESCE(finished_at, NOW()),
			    updated_at = NOW()
			WHERE audit_id = $1 AND node_key = $2 AND status IN ('queued', 'running')`,
			cleanAudit, nodeKey, AuditRunStatusFailed, errMsg); err != nil {
			return ReviewAuditDetail{}, err
		}
	}

	runs, err := listReviewAuditRunsTx(ctx, tx, cleanAudit)
	if err != nil {
		return ReviewAuditDetail{}, err
	}
	var completedCount, failedCount, activeCount int
	for i := range runs {
		if !isReviewExecutionNodeKind(runs[i].NodeKind) {
			continue
		}
		switch runs[i].Status {
		case AuditRunStatusCompleted:
			completedCount++
		case AuditRunStatusFailed:
			failedCount++
		case AuditRunStatusQueued, AuditRunStatusRunning:
			activeCount++
		}
	}

	var findingCount int
	if err := tx.QueryRow(ctx, `SELECT count(*) FROM review_findings WHERE audit_id = $1`, cleanAudit).Scan(&findingCount); err != nil {
		return ReviewAuditDetail{}, err
	}

	nextStatus := AuditStatusAwaitingTriage
	var errMsg, triageSummary string
	switch {
	case activeCount > 0:
		nextStatus = AuditStatusReviewing
	case completedCount == 0:
		nextStatus = AuditStatusFailed
		errMsg = "all reviewers failed"
	case findingCount == 0 && failedCount == 0:
		nextStatus = AuditStatusCompleted
		triageSummary = "All reviewers completed with zero findings."
	case findingCount == 0 && failedCount > 0:
		nextStatus = AuditStatusAwaitingHuman
		triageSummary = "Completed reviewer reported zero findings; another reviewer failed and can be retried."
	}

	if _, err := tx.Exec(ctx, `
		UPDATE review_audits
		SET status = $2,
		    error_message = CASE WHEN $3 <> '' THEN $3 ELSE error_message END,
		    triage_summary_md = CASE WHEN $4 <> '' AND triage_summary_md = '' THEN $4 ELSE triage_summary_md END,
		    updated_at = NOW()
		WHERE id = $1`,
		cleanAudit, nextStatus, errMsg, triageSummary); err != nil {
		return ReviewAuditDetail{}, err
	}

	detail, err := loadReviewAuditDetailTx(ctx, tx, cleanAudit)
	if err != nil {
		return ReviewAuditDetail{}, err
	}
	if err := tx.Commit(ctx); err != nil {
		return ReviewAuditDetail{}, err
	}
	return detail, nil
}

// ResetReviewAuditRunResult returns the re-queued audit detail along with prior values for rollback if dispatch fails.
type ResetReviewAuditRunResult struct {
	Detail              ReviewAuditDetail
	PreviousAuditStatus string
	PreviousRunError    string
}

// ResetReviewAuditNodeForRetry re-queues a failed node run keyed by nodeKey (falling back to reviewer).
func (s *Store) ResetReviewAuditNodeForRetry(ctx context.Context, reviewID, auditID, nodeKey, reviewer string) (ResetReviewAuditRunResult, error) {
	cleanReview := strings.TrimSpace(reviewID)
	cleanAudit := strings.TrimSpace(auditID)
	cleanNode, _, err := resolveNodeKeyAndReviewer(nodeKey, reviewer)
	if err != nil {
		return ResetReviewAuditRunResult{}, err
	}
	if cleanReview == "" || cleanAudit == "" {
		return ResetReviewAuditRunResult{}, fmt.Errorf("%w: review_id and audit_id are required", ErrInvalidInput)
	}

	tx, err := s.pool.Begin(ctx)
	if err != nil {
		return ResetReviewAuditRunResult{}, err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	var auditStatus string
	err = tx.QueryRow(ctx, `
		SELECT status FROM review_audits WHERE id = $1 AND review_id = $2 FOR UPDATE`,
		cleanAudit, cleanReview).Scan(&auditStatus)
	if errors.Is(err, pgx.ErrNoRows) {
		return ResetReviewAuditRunResult{}, ErrNotFound
	}
	if err != nil {
		return ResetReviewAuditRunResult{}, err
	}
	if auditStatus == AuditStatusCancelled {
		return ResetReviewAuditRunResult{}, fmt.Errorf("%w: cannot retry a cancelled audit", ErrConflict)
	}

	var runStatus, runError string
	err = tx.QueryRow(ctx, `
		SELECT status, error_message FROM review_audit_runs WHERE audit_id = $1 AND node_key = $2 FOR UPDATE`,
		cleanAudit, cleanNode).Scan(&runStatus, &runError)
	if errors.Is(err, pgx.ErrNoRows) {
		return ResetReviewAuditRunResult{}, ErrNotFound
	}
	if err != nil {
		return ResetReviewAuditRunResult{}, err
	}
	if runStatus != AuditRunStatusFailed {
		return ResetReviewAuditRunResult{}, fmt.Errorf("%w: node %q is %s, only failed runs can be retried", ErrConflict, cleanNode, runStatus)
	}

	if _, err := tx.Exec(ctx, `
		UPDATE review_audit_runs
		SET status = $3, stage_message = 'Retrying', error_message = '', finished_at = NULL, updated_at = NOW()
		WHERE audit_id = $1 AND node_key = $2`,
		cleanAudit, cleanNode, AuditRunStatusQueued); err != nil {
		return ResetReviewAuditRunResult{}, err
	}
	if _, err := tx.Exec(ctx, `
		UPDATE review_audits
		SET status = $2, error_message = '', updated_at = NOW()
		WHERE id = $1`,
		cleanAudit, AuditStatusReviewing); err != nil {
		return ResetReviewAuditRunResult{}, err
	}

	detail, err := loadReviewAuditDetailTx(ctx, tx, cleanAudit)
	if err != nil {
		return ResetReviewAuditRunResult{}, err
	}
	if err := tx.Commit(ctx); err != nil {
		return ResetReviewAuditRunResult{}, err
	}
	return ResetReviewAuditRunResult{
		Detail:              detail,
		PreviousAuditStatus: auditStatus,
		PreviousRunError:    runError,
	}, nil
}

// RevertReviewAuditNodeRetry restores a failed node run keyed by nodeKey (falling back to reviewer).
func (s *Store) RevertReviewAuditNodeRetry(ctx context.Context, reviewID, auditID, nodeKey, reviewer, prevAuditStatus, prevRunError string) error {
	cleanReview := strings.TrimSpace(reviewID)
	cleanAudit := strings.TrimSpace(auditID)
	cleanNode, _, err := resolveNodeKeyAndReviewer(nodeKey, reviewer)
	if err != nil {
		return err
	}
	tx, err := s.pool.Begin(ctx)
	if err != nil {
		return err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	var currentAuditStatus string
	err = tx.QueryRow(ctx, `
		SELECT status FROM review_audits WHERE id = $1 AND review_id = $2 FOR UPDATE`,
		cleanAudit, cleanReview).Scan(&currentAuditStatus)
	if err != nil {
		return err
	}

	cleanErr := cmp.Or(sanitizeAuditError(prevRunError), "reviewer run failed")
	tag, err := tx.Exec(ctx, `
		UPDATE review_audit_runs
		SET status = $3, stage_message = 'Failed', error_message = $4, finished_at = COALESCE(finished_at, NOW()), updated_at = NOW()
		WHERE audit_id = $1 AND node_key = $2 AND status = $5`,
		cleanAudit, cleanNode, AuditRunStatusFailed, cleanErr, AuditRunStatusQueued)
	if err != nil {
		return err
	}
	if tag.RowsAffected() > 0 && currentAuditStatus == AuditStatusReviewing && strings.TrimSpace(prevAuditStatus) != "" {
		if _, err := tx.Exec(ctx, `
			UPDATE review_audits SET status = $2, updated_at = NOW() WHERE id = $1`,
			cleanAudit, strings.TrimSpace(prevAuditStatus)); err != nil {
			return err
		}
	}
	return tx.Commit(ctx)
}

// CancelReviewAudit marks one active audit and its unfinished runs cancelled.
func (s *Store) CancelReviewAudit(ctx context.Context, reviewID, auditID, reason string) (ReviewAuditDetail, error) {
	cleanReview := strings.TrimSpace(reviewID)
	cleanAudit := strings.TrimSpace(auditID)
	if cleanReview == "" || cleanAudit == "" {
		return ReviewAuditDetail{}, fmt.Errorf("%w: review_id and audit_id are required", ErrInvalidInput)
	}

	tx, err := s.pool.Begin(ctx)
	if err != nil {
		return ReviewAuditDetail{}, err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	var status string
	err = tx.QueryRow(ctx, `
		SELECT status FROM review_audits WHERE id = $1 AND review_id = $2 FOR UPDATE`,
		cleanAudit, cleanReview).Scan(&status)
	if errors.Is(err, pgx.ErrNoRows) {
		return ReviewAuditDetail{}, ErrNotFound
	}
	if err != nil {
		return ReviewAuditDetail{}, err
	}

	if !IsTerminalAuditStatus(status) {
		if _, err := tx.Exec(ctx, `
			UPDATE review_audits
			SET status = $2, error_message = CASE WHEN $3 <> '' THEN $3 ELSE error_message END, updated_at = NOW()
			WHERE id = $1`,
			cleanAudit, AuditStatusCancelled, sanitizeAuditError(reason)); err != nil {
			return ReviewAuditDetail{}, err
		}
		if _, err := tx.Exec(ctx, `
			UPDATE review_audit_runs
			SET status = $2, stage_message = 'Cancelled', finished_at = COALESCE(finished_at, NOW()), updated_at = NOW()
			WHERE audit_id = $1 AND status IN ('queued', 'running')`,
			cleanAudit, AuditRunStatusCancelled); err != nil {
			return ReviewAuditDetail{}, err
		}
	}

	detail, err := loadReviewAuditDetailTx(ctx, tx, cleanAudit)
	if err != nil {
		return ReviewAuditDetail{}, err
	}
	if err := tx.Commit(ctx); err != nil {
		return ReviewAuditDetail{}, err
	}
	return detail, nil
}

// CancelActiveReviewAudits cancels every non-terminal audit on a review (optionally restricted to revisions < maxRevision).
func (s *Store) CancelActiveReviewAudits(ctx context.Context, reviewID string, beforeRevision int, reason string) ([]ReviewAudit, error) {
	cleanReview := strings.TrimSpace(reviewID)
	if cleanReview == "" {
		return nil, fmt.Errorf("%w: review_id is required", ErrInvalidInput)
	}

	tx, err := s.pool.Begin(ctx)
	if err != nil {
		return nil, err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	rows, err := tx.Query(ctx, `
		UPDATE review_audits
		SET status = $3,
		    error_message = CASE WHEN $4 <> '' THEN $4 ELSE error_message END,
		    updated_at = NOW()
		WHERE review_id = $1
		  AND ($2 <= 0 OR revision < $2)
		  AND status NOT IN ('completed', 'failed', 'cancelled')
		  AND NOT ($2 > 0 AND status = 'fixes_approved')
		RETURNING `+reviewAuditColumns,
		cleanReview, beforeRevision, AuditStatusCancelled, sanitizeAuditError(reason))
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	cancelled := make([]ReviewAudit, 0)
	ids := make([]string, 0)
	for rows.Next() {
		a, err := scanReviewAudit(rows)
		if err != nil {
			return nil, err
		}
		cancelled = append(cancelled, a)
		ids = append(ids, a.ID)
	}
	if err := rows.Err(); err != nil {
		return nil, err
	}

	if len(ids) > 0 {
		if _, err := tx.Exec(ctx, `
			UPDATE review_audit_runs
			SET status = $2, stage_message = 'Cancelled', finished_at = COALESCE(finished_at, NOW()), updated_at = NOW()
			WHERE audit_id = ANY($1) AND status IN ('queued', 'running')`,
			ids, AuditRunStatusCancelled); err != nil {
			return nil, err
		}
	}

	if err := tx.Commit(ctx); err != nil {
		return nil, err
	}
	return cancelled, nil
}

// CompleteActiveReviewAudits marks non-terminal audits completed (and unfinished runs cancelled) when a review is approved.
func (s *Store) CompleteActiveReviewAudits(ctx context.Context, reviewID string) ([]ReviewAudit, error) {
	cleanReview := strings.TrimSpace(reviewID)
	if cleanReview == "" {
		return nil, fmt.Errorf("%w: review_id is required", ErrInvalidInput)
	}

	tx, err := s.pool.Begin(ctx)
	if err != nil {
		return nil, err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	rows, err := tx.Query(ctx, `
		UPDATE review_audits
		SET status = $2, updated_at = NOW()
		WHERE review_id = $1
		  AND status NOT IN ('completed', 'failed', 'cancelled')
		RETURNING `+reviewAuditColumns,
		cleanReview, AuditStatusCompleted)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	completed := make([]ReviewAudit, 0)
	ids := make([]string, 0)
	for rows.Next() {
		a, err := scanReviewAudit(rows)
		if err != nil {
			return nil, err
		}
		completed = append(completed, a)
		ids = append(ids, a.ID)
	}
	if err := rows.Err(); err != nil {
		return nil, err
	}

	if len(ids) > 0 {
		if _, err := tx.Exec(ctx, `
			UPDATE review_audit_runs
			SET status = $2, stage_message = 'Closed on approval', finished_at = COALESCE(finished_at, NOW()), updated_at = NOW()
			WHERE audit_id = ANY($1) AND status IN ('queued', 'running')`,
			ids, AuditRunStatusCancelled); err != nil {
			return nil, err
		}
	}

	if err := tx.Commit(ctx); err != nil {
		return nil, err
	}
	return completed, nil
}

// GetReviewAudit fetches a single audit with its runs, findings, and message threads.
func (s *Store) GetReviewAudit(ctx context.Context, reviewID, auditID string) (ReviewAuditDetail, error) {
	cleanReview := strings.TrimSpace(reviewID)
	cleanAudit := strings.TrimSpace(auditID)
	if cleanReview == "" || cleanAudit == "" {
		return ReviewAuditDetail{}, fmt.Errorf("%w: review_id and audit_id are required", ErrInvalidInput)
	}
	detail, err := loadReviewAuditDetailTx(ctx, s.pool, cleanAudit)
	if err != nil {
		return ReviewAuditDetail{}, err
	}
	if detail.Audit.ReviewID != cleanReview {
		return ReviewAuditDetail{}, ErrNotFound
	}
	return detail, nil
}

// GetLatestAuditedRevisionBefore returns the highest revision strictly below beforeRevision that has an effective audit
// (awaiting triage or later, or at least one completed reviewer run), or 0 when none exists.
func (s *Store) GetLatestAuditedRevisionBefore(ctx context.Context, reviewID string, beforeRevision int) (int, error) {
	cleanReview := strings.TrimSpace(reviewID)
	if cleanReview == "" {
		return 0, fmt.Errorf("%w: review_id is required", ErrInvalidInput)
	}
	if beforeRevision <= 1 {
		return 0, nil
	}
	var rev int
	err := s.pool.QueryRow(ctx, `
		SELECT COALESCE(MAX(a.revision), 0)
		FROM review_audits a
		WHERE a.review_id = $1
		  AND a.revision < $2
		  AND (
		      a.status IN ($3, $4, $5, $6, $7)
		      OR EXISTS (
		          SELECT 1 FROM review_audit_runs r
		          WHERE r.audit_id = a.id
		            AND r.status = $8
		            AND r.node_kind IN ('reviewer', 'specialist')
		      )
		  )`,
		cleanReview, beforeRevision,
		AuditStatusAwaitingTriage,
		AuditStatusRebuttalRunning,
		AuditStatusAwaitingHuman,
		AuditStatusFixesApproved,
		AuditStatusCompleted,
		AuditRunStatusCompleted,
	).Scan(&rev)
	if err != nil {
		return 0, err
	}
	return rev, nil
}

// GetLatestReviewAudit fetches the newest audit for a review (and optional revision when > 0), or nil if none exist.
func (s *Store) GetLatestReviewAudit(ctx context.Context, reviewID string, revision int) (*ReviewAuditDetail, error) {
	cleanReview := strings.TrimSpace(reviewID)
	if cleanReview == "" {
		return nil, fmt.Errorf("%w: review_id is required", ErrInvalidInput)
	}
	var auditID string
	err := s.pool.QueryRow(ctx, `
		SELECT id
		FROM review_audits
		WHERE review_id = $1 AND ($2 <= 0 OR revision = $2)
		ORDER BY created_at DESC, id DESC
		LIMIT 1`, cleanReview, revision).Scan(&auditID)
	if errors.Is(err, pgx.ErrNoRows) {
		return nil, nil
	}
	if err != nil {
		return nil, err
	}
	detail, err := loadReviewAuditDetailTx(ctx, s.pool, auditID)
	if err != nil {
		return nil, err
	}
	return &detail, nil
}

// ListReviewAudits returns all audits for a review ordered newest first.
func (s *Store) ListReviewAudits(ctx context.Context, reviewID string) ([]ReviewAudit, error) {
	cleanReview := strings.TrimSpace(reviewID)
	if cleanReview == "" {
		return nil, fmt.Errorf("%w: review_id is required", ErrInvalidInput)
	}
	var exists bool
	if err := s.pool.QueryRow(ctx, `SELECT EXISTS (SELECT 1 FROM reviews WHERE id = $1)`, cleanReview).Scan(&exists); err != nil {
		return nil, err
	}
	if !exists {
		return nil, ErrNotFound
	}

	rows, err := s.pool.Query(ctx, `
		SELECT `+reviewAuditColumns+`
		FROM review_audits
		WHERE review_id = $1
		ORDER BY created_at DESC, id DESC`, cleanReview)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	out := []ReviewAudit{}
	for rows.Next() {
		a, err := scanReviewAudit(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, a)
	}
	return out, rows.Err()
}

type findingAnchor struct {
	filePath  string
	side      string
	startLine int
	endLine   int
	snippet   string
}

func verifyRawFindingAnchor(in *ReviewFindingInput, fileByPath map[string]*ReviewFile) bool {
	rawPath := strings.TrimSpace(in.FilePath)
	rawSide := strings.ToLower(strings.TrimSpace(in.Side))
	switch rawSide {
	case "", SideAfter, SideBefore, SideGeneral:
	default:
		return false
	}
	if rawPath == "" {
		return rawSide == "" || rawSide == SideGeneral
	}
	cleanPath, err := normalizeReviewPath(rawPath)
	if err != nil {
		return false
	}
	f, ok := fileByPath[cleanPath]
	if !ok || f.OmittedReason != "" {
		return false
	}
	if rawSide == SideGeneral {
		return true
	}
	content := f.AfterContent
	if rawSide == SideBefore {
		content = f.BeforeContent
	}
	maxLines := CountLines(content)
	if maxLines == 0 {
		return false
	}
	startLine := in.StartLine
	endLine := cmp.Or(in.EndLine, startLine)
	return startLine >= 1 && endLine >= startLine && endLine <= maxLines
}

func anchorFindingLocation(in *ReviewFindingInput, fileByPath map[string]*ReviewFile) findingAnchor {
	side := strings.ToLower(strings.TrimSpace(in.Side))
	switch side {
	case "":
		if strings.TrimSpace(in.FilePath) == "" {
			side = SideGeneral
		} else {
			side = SideAfter
		}
	case SideAfter, SideBefore, SideGeneral:
	default:
		side = SideGeneral
	}
	if side == SideGeneral || strings.TrimSpace(in.FilePath) == "" {
		return findingAnchor{side: SideGeneral}
	}

	cleanPath, err := normalizeReviewPath(in.FilePath)
	if err != nil {
		return findingAnchor{side: SideGeneral}
	}
	f, ok := fileByPath[cleanPath]
	if !ok || f.OmittedReason != "" {
		return findingAnchor{filePath: cleanPath, side: SideGeneral}
	}

	content := f.AfterContent
	if side == SideBefore {
		content = f.BeforeContent
	}
	maxLines := CountLines(content)
	if maxLines == 0 {
		// Fall back to the opposite side if the reviewer flipped before/after on an added or deleted file.
		switch {
		case side == SideAfter && CountLines(f.BeforeContent) > 0:
			side = SideBefore
			content = f.BeforeContent
			maxLines = CountLines(content)
		case side == SideBefore && CountLines(f.AfterContent) > 0:
			side = SideAfter
			content = f.AfterContent
			maxLines = CountLines(content)
		default:
			return findingAnchor{filePath: cleanPath, side: SideGeneral}
		}
	}

	if in.StartLine <= 0 {
		return findingAnchor{filePath: cleanPath, side: SideGeneral}
	}
	startLine := min(in.StartLine, maxLines)
	endLine := min(max(in.EndLine, startLine), maxLines)

	return findingAnchor{
		filePath:  cleanPath,
		side:      side,
		startLine: startLine,
		endLine:   endLine,
		snippet:   ExtractLineSnippet(content, startLine, endLine),
	}
}

func checkFindingSecrets(title, body, trigger, fix string) error {
	if err := scanLabeledSecrets("title", title); err != nil {
		return err
	}
	if err := scanLabeledSecrets("body_md", body); err != nil {
		return err
	}
	if err := scanLabeledSecrets("trigger_md", trigger); err != nil {
		return err
	}
	return scanLabeledSecrets("suggested_fix_md", fix)
}

func loadPriorReviewerSessionsTx(ctx context.Context, q rowsQuerier, reviewID string, beforeRevision int) (map[string]string, error) {
	rows, err := q.Query(ctx, `
		SELECT DISTINCT ON (r.node_key) r.node_key, r.session_id
		FROM review_audit_runs r
		JOIN review_audits a ON a.id = r.audit_id
		WHERE a.review_id = $1
		  AND ($2 <= 0 OR a.revision <= $2)
		  AND r.session_id <> ''
		  AND r.node_kind IN ('reviewer', 'specialist')
		ORDER BY r.node_key, a.revision DESC, r.updated_at DESC, r.id DESC`,
		reviewID, beforeRevision)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	sessions := map[string]string{}
	for rows.Next() {
		var nodeKey, sessionID string
		if err := rows.Scan(&nodeKey, &sessionID); err != nil {
			return nil, err
		}
		sessions[nodeKey] = sessionID
	}
	return sessions, rows.Err()
}

type auditQuerier interface {
	rowsQuerier
	QueryRow(ctx context.Context, sql string, args ...any) pgx.Row
}

func loadReviewAuditDetailTx(ctx context.Context, q auditQuerier, auditID string) (ReviewAuditDetail, error) {
	audit, err := scanReviewAudit(q.QueryRow(ctx, `
		SELECT `+reviewAuditColumns+` FROM review_audits WHERE id = $1`, auditID))
	if errors.Is(err, pgx.ErrNoRows) {
		return ReviewAuditDetail{}, ErrNotFound
	}
	if err != nil {
		return ReviewAuditDetail{}, err
	}

	runs, err := listReviewAuditRunsTx(ctx, q, auditID)
	if err != nil {
		return ReviewAuditDetail{}, err
	}
	findings, err := listReviewFindingsTx(ctx, q, auditID)
	if err != nil {
		return ReviewAuditDetail{}, err
	}
	return ReviewAuditDetail{
		Audit:    audit,
		Runs:     runs,
		Findings: findings,
	}, nil
}

func listReviewAuditRunsTx(ctx context.Context, q rowsQuerier, auditID string) ([]ReviewAuditRun, error) {
	rows, err := q.Query(ctx, `
		SELECT `+reviewRunColumns+` FROM review_audit_runs WHERE audit_id = $1 ORDER BY id ASC`, auditID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	out := []ReviewAuditRun{}
	for rows.Next() {
		r, err := scanReviewAuditRun(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, r)
	}
	return out, rows.Err()
}

func listReviewFindingsTx(ctx context.Context, q rowsQuerier, auditID string) ([]ReviewFinding, error) {
	rows, err := q.Query(ctx, `
		SELECT `+reviewFindColumns+` FROM review_findings WHERE audit_id = $1 ORDER BY id ASC`, auditID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	out := []ReviewFinding{}
	ids := make([]int64, 0)
	byID := map[int64]int{}
	for rows.Next() {
		f, err := scanReviewFinding(rows)
		if err != nil {
			return nil, err
		}
		byID[f.ID] = len(out)
		ids = append(ids, f.ID)
		out = append(out, f)
	}
	if err := rows.Err(); err != nil {
		return nil, err
	}
	if len(ids) == 0 {
		return out, nil
	}

	msgRows, err := q.Query(ctx, `
		SELECT `+reviewMsgColumns+`
		FROM review_finding_messages
		WHERE finding_id = ANY($1)
		ORDER BY id ASC`, ids)
	if err != nil {
		return nil, err
	}
	defer msgRows.Close()

	for msgRows.Next() {
		m, err := scanReviewFindingMessage(msgRows)
		if err != nil {
			return nil, err
		}
		if idx, ok := byID[m.FindingID]; ok {
			out[idx].Messages = append(out[idx].Messages, m)
		}
	}
	return out, msgRows.Err()
}

func loadReviewAuditSummaries(ctx context.Context, q rowsQuerier, reviewIDs []string) (map[string]*ReviewAuditSummary, error) {
	if len(reviewIDs) == 0 {
		return nil, nil
	}
	rows, err := q.Query(ctx, `
		WITH latest AS (
			SELECT DISTINCT ON (review_id) id, review_id, revision, status
			FROM review_audits
			WHERE review_id = ANY($1)
			ORDER BY review_id, created_at DESC, id DESC
		)
		SELECT l.review_id, l.id, l.revision, l.status,
		       COALESCE(r.total_reviewers, 0),
		       COALESCE(r.done_reviewers, 0),
		       COALESCE(r.failed_reviewers, 0),
		       COALESCE(f.total_findings, 0),
		       COALESCE(f.confirmed_count, 0),
		       COALESCE(f.dismissed_count, 0),
		       COALESCE(f.approved_fix_count, 0),
		       COALESCE(f.fixed_count, 0)
		FROM latest l
		LEFT JOIN (
			SELECT audit_id,
			       count(*) FILTER (WHERE status <> 'skipped' AND node_kind IN ('reviewer', 'specialist')) AS total_reviewers,
			       count(*) FILTER (WHERE status = 'completed' AND node_kind IN ('reviewer', 'specialist')) AS done_reviewers,
			       count(*) FILTER (WHERE status = 'failed' AND node_kind IN ('reviewer', 'specialist')) AS failed_reviewers
			FROM review_audit_runs
			GROUP BY audit_id
		) r ON r.audit_id = l.id
		LEFT JOIN (
			SELECT audit_id,
			       count(*) FILTER (WHERE duplicate_of_id IS NULL) AS total_findings,
			       count(*) FILTER (WHERE duplicate_of_id IS NULL AND triage_status = 'confirmed') AS confirmed_count,
			       count(*) FILTER (WHERE duplicate_of_id IS NULL AND triage_status = 'dismissed') AS dismissed_count,
			       count(*) FILTER (WHERE duplicate_of_id IS NULL AND human_decision = 'approved') AS approved_fix_count,
			       count(*) FILTER (WHERE duplicate_of_id IS NULL AND fixed_in_revision > 0) AS fixed_count
			FROM review_findings
			GROUP BY audit_id
		) f ON f.audit_id = l.id`, reviewIDs)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	out := make(map[string]*ReviewAuditSummary, len(reviewIDs))
	for rows.Next() {
		var reviewID string
		var s ReviewAuditSummary
		if err := rows.Scan(
			&reviewID, &s.AuditID, &s.Revision, &s.Status,
			&s.TotalReviewers, &s.DoneReviewers, &s.FailedReviewers,
			&s.TotalFindings, &s.ConfirmedCount, &s.DismissedCount,
			&s.ApprovedFixCount, &s.FixedCount,
		); err != nil {
			return nil, err
		}
		out[reviewID] = &s
	}
	return out, rows.Err()
}

func scanReviewAudit(row pgx.Row) (ReviewAudit, error) {
	var a ReviewAudit
	var edgesRaw, planRaw []byte
	err := row.Scan(
		&a.ID, &a.ReviewID, &a.Revision, &a.Mode, &a.BaseRevision,
		&a.WorkflowID, &a.WorkflowRunID, &a.Status,
		&a.TriageSummaryMD, &a.ErrorMessage, &edgesRaw, &planRaw, &a.CreatedAt, &a.UpdatedAt,
	)
	if err != nil {
		return ReviewAudit{}, err
	}
	edges, err := decodeGraphEdges(edgesRaw)
	if err != nil {
		return ReviewAudit{}, err
	}
	a.GraphEdges = edges
	if len(planRaw) > 0 {
		a.PlanJSON = json.RawMessage(planRaw)
	}
	return a, nil
}

// RecordReviewAuditPrompt appends one immutable prompt history entry for an audit node and updates the matching run snapshot.
func (s *Store) RecordReviewAuditPrompt(ctx context.Context, in *RecordReviewAuditPromptInput) (RecordReviewAuditPromptResult, error) {
	if in == nil {
		return RecordReviewAuditPromptResult{}, fmt.Errorf("%w: prompt input is required", ErrInvalidInput)
	}
	reviewID := strings.TrimSpace(in.ReviewID)
	auditID := strings.TrimSpace(in.AuditID)
	nodeKey := strings.TrimSpace(in.NodeKey)
	phase := strings.TrimSpace(in.Phase)
	promptMD := strings.TrimSpace(in.PromptMD)
	if reviewID == "" || auditID == "" || nodeKey == "" || promptMD == "" {
		return RecordReviewAuditPromptResult{}, fmt.Errorf("%w: review_id, audit_id, node_key, and prompt_md are required", ErrInvalidInput)
	}
	switch phase {
	case ReviewAuditPromptPhasePass1, ReviewAuditPromptPhaseFollowup, ReviewAuditPromptPhasePlanner, ReviewAuditPromptPhaseSynthesizer:
	default:
		return RecordReviewAuditPromptResult{}, fmt.Errorf("%w: invalid prompt phase %q", ErrInvalidInput, in.Phase)
	}
	if in.FindingID != nil && *in.FindingID <= 0 {
		return RecordReviewAuditPromptResult{}, fmt.Errorf("%w: finding_id must be positive", ErrInvalidInput)
	}
	if in.MessageID != nil && *in.MessageID <= 0 {
		return RecordReviewAuditPromptResult{}, fmt.Errorf("%w: message_id must be positive", ErrInvalidInput)
	}
	injectedJSON := []byte("[]")
	var err error
	if len(in.InjectedContext) > 0 {
		injectedJSON, err = json.Marshal(in.InjectedContext)
		if err != nil {
			return RecordReviewAuditPromptResult{}, fmt.Errorf("marshal injected context: %w", err)
		}
	}

	tx, err := s.pool.Begin(ctx)
	if err != nil {
		return RecordReviewAuditPromptResult{}, err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	var exists bool
	if err := tx.QueryRow(ctx, `
		SELECT EXISTS (SELECT 1 FROM review_audits WHERE id = $1 AND review_id = $2 FOR UPDATE)`,
		auditID, reviewID).Scan(&exists); err != nil {
		return RecordReviewAuditPromptResult{}, err
	}
	if !exists {
		return RecordReviewAuditPromptResult{}, ErrNotFound
	}
	if in.FindingID != nil {
		var findingOK bool
		if err := tx.QueryRow(ctx, `
			SELECT EXISTS (
				SELECT 1 FROM review_findings
				WHERE id = $1 AND audit_id = $2 AND review_id = $3
			)`, *in.FindingID, auditID, reviewID).Scan(&findingOK); err != nil {
			return RecordReviewAuditPromptResult{}, err
		}
		if !findingOK {
			return RecordReviewAuditPromptResult{}, fmt.Errorf("%w: finding %d does not belong to audit %s", ErrInvalidInput, *in.FindingID, auditID)
		}
	}
	if in.MessageID != nil {
		var messageOK bool
		if in.FindingID != nil {
			err = tx.QueryRow(ctx, `
				SELECT EXISTS (
					SELECT 1 FROM review_finding_messages
					WHERE id = $1 AND finding_id = $2
				)`, *in.MessageID, *in.FindingID).Scan(&messageOK)
		} else {
			err = tx.QueryRow(ctx, `
				SELECT EXISTS (
					SELECT 1 FROM review_finding_messages m
					JOIN review_findings f ON f.id = m.finding_id
					WHERE m.id = $1 AND f.audit_id = $2 AND f.review_id = $3
				)`, *in.MessageID, auditID, reviewID).Scan(&messageOK)
		}
		if err != nil {
			return RecordReviewAuditPromptResult{}, err
		}
		if !messageOK {
			return RecordReviewAuditPromptResult{}, fmt.Errorf("%w: message %d does not belong to the specified finding or audit", ErrInvalidInput, *in.MessageID)
		}
	}

	var res RecordReviewAuditPromptResult
	if err := tx.QueryRow(ctx, `
		INSERT INTO review_audit_prompt_history (audit_id, node_key, attempt, phase, finding_id, message_id, prompt_md, injected_context_json)
		SELECT $1, $2, COALESCE(MAX(attempt), 0) + 1, $3, $4, $5, $6, $7::jsonb
		FROM review_audit_prompt_history
		WHERE audit_id = $1 AND node_key = $2 AND phase = $3
		RETURNING id, attempt`,
		auditID, nodeKey, phase, in.FindingID, in.MessageID, promptMD, injectedJSON,
	).Scan(&res.ID, &res.Attempt); err != nil {
		return RecordReviewAuditPromptResult{}, err
	}
	if _, err := tx.Exec(ctx, `
		UPDATE review_audit_runs
		SET prompt_md = $3,
		    injected_context_json = $4::jsonb,
		    updated_at = NOW()
		WHERE audit_id = $1 AND node_key = $2`,
		auditID, nodeKey, promptMD, injectedJSON,
	); err != nil {
		return RecordReviewAuditPromptResult{}, err
	}
	if err := tx.Commit(ctx); err != nil {
		return RecordReviewAuditPromptResult{}, err
	}
	return res, nil
}

// ListReviewAuditPromptHistory returns all immutable prompt attempts recorded for an audit ordered by creation.
func (s *Store) ListReviewAuditPromptHistory(ctx context.Context, reviewID, auditID string) ([]ReviewAuditPromptHistoryEntry, error) {
	cleanReview := strings.TrimSpace(reviewID)
	cleanAudit := strings.TrimSpace(auditID)
	if cleanReview == "" || cleanAudit == "" {
		return nil, fmt.Errorf("%w: review_id and audit_id are required", ErrInvalidInput)
	}
	var exists bool
	if err := s.pool.QueryRow(ctx, `
		SELECT EXISTS (SELECT 1 FROM review_audits WHERE id = $1 AND review_id = $2)`,
		cleanAudit, cleanReview).Scan(&exists); err != nil {
		return nil, err
	}
	if !exists {
		return nil, ErrNotFound
	}
	rows, err := s.pool.Query(ctx, `
		SELECT id, audit_id, node_key, attempt, phase, finding_id, message_id, prompt_md, injected_context_json, created_at
		FROM review_audit_prompt_history
		WHERE audit_id = $1
		ORDER BY id ASC`, cleanAudit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	out := []ReviewAuditPromptHistoryEntry{}
	for rows.Next() {
		var e ReviewAuditPromptHistoryEntry
		var rawInjected []byte
		if err := rows.Scan(
			&e.ID, &e.AuditID, &e.NodeKey, &e.Attempt, &e.Phase,
			&e.FindingID, &e.MessageID, &e.PromptMD, &rawInjected, &e.CreatedAt,
		); err != nil {
			return nil, err
		}
		e.InjectedContext = []InjectedContextItem{}
		if len(rawInjected) > 0 {
			if err := json.Unmarshal(rawInjected, &e.InjectedContext); err != nil {
				return nil, fmt.Errorf("unmarshal injected_context_json for %s: %w", e.NodeKey, err)
			}
		}
		out = append(out, e)
	}
	return out, rows.Err()
}

// ListReviewAuditRunPrompts returns the stored prompt and injected context snapshots for every reviewer run of an audit.
func (s *Store) ListReviewAuditRunPrompts(ctx context.Context, reviewID, auditID string) ([]ReviewAuditRunPrompt, error) {
	cleanReview := strings.TrimSpace(reviewID)
	cleanAudit := strings.TrimSpace(auditID)
	if cleanReview == "" || cleanAudit == "" {
		return nil, fmt.Errorf("%w: review_id and audit_id are required", ErrInvalidInput)
	}
	var exists bool
	if err := s.pool.QueryRow(ctx, `
		SELECT EXISTS (SELECT 1 FROM review_audits WHERE id = $1 AND review_id = $2)`,
		cleanAudit, cleanReview).Scan(&exists); err != nil {
		return nil, err
	}
	if !exists {
		return nil, ErrNotFound
	}
	rows, err := s.pool.Query(ctx, `
		SELECT reviewer, status, prompt_md, injected_context_json, started_at, finished_at
		FROM review_audit_runs
		WHERE audit_id = $1
		ORDER BY id ASC`, cleanAudit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	out := []ReviewAuditRunPrompt{}
	for rows.Next() {
		var p ReviewAuditRunPrompt
		var rawInjected []byte
		if err := rows.Scan(&p.Reviewer, &p.Status, &p.PromptMD, &rawInjected, &p.StartedAt, &p.FinishedAt); err != nil {
			return nil, err
		}
		if len(rawInjected) > 0 {
			if err := json.Unmarshal(rawInjected, &p.InjectedContext); err != nil {
				return nil, fmt.Errorf("unmarshal injected_context_json for %s: %w", p.Reviewer, err)
			}
		}
		out = append(out, p)
	}
	return out, rows.Err()
}

func scanReviewAuditRun(row pgx.Row) (ReviewAuditRun, error) {
	var r ReviewAuditRun
	err := row.Scan(
		&r.ID, &r.AuditID, &r.Reviewer, &r.NodeKey, &r.NodeKind, &r.Label, &r.Status, &r.StageMessage,
		&r.SessionID, &r.SummaryMD, &r.ErrorMessage,
		&r.Model, &r.ReasoningEffort, &r.FocusMD, &r.TargetBundles, &r.AssignedSkills,
		&r.RawFindingCount, &r.SkipReason, &r.HasPrompt,
		&r.StartedAt, &r.FinishedAt, &r.UpdatedAt,
	)
	return r, err
}

func scanReviewFinding(row pgx.Row) (ReviewFinding, error) {
	var f ReviewFinding
	var refsRaw []byte
	err := row.Scan(
		&f.ID, &f.AuditID, &f.ReviewID, &f.Revision, &f.Reviewer, &f.NodeKey, &f.DuplicateOfID,
		&f.Severity, &f.Likelihood, &f.Category,
		&f.FilePath, &f.Side, &f.StartLine, &f.EndLine, &f.CodeSnippet,
		&f.Title, &f.BodyMD, &f.TriggerMD, &f.SuggestedFixMD, &refsRaw,
		&f.TriageStatus, &f.MainAgentNote, &f.MainAgentRebuttals,
		&f.HumanDecision, &f.FixedInRevision, &f.FoundByNodes, &f.AnchorVerified, &f.CreatedAt, &f.UpdatedAt,
	)
	if err != nil {
		return ReviewFinding{}, err
	}
	refs, err := decodeReviewCodeReferences(refsRaw)
	if err != nil {
		return ReviewFinding{}, err
	}
	f.References = refs
	f.Messages = []ReviewFindingMessage{}
	return f, nil
}

func scanReviewFindingMessage(row pgx.Row) (ReviewFindingMessage, error) {
	var m ReviewFindingMessage
	var refsRaw []byte
	err := row.Scan(
		&m.ID, &m.FindingID, &m.ReplyToMessageID, &m.Author, &m.Reviewer, &m.Stance, &m.BodyMD, &refsRaw, &m.CreatedAt,
	)
	if err != nil {
		return ReviewFindingMessage{}, err
	}
	refs, err := decodeReviewCodeReferences(refsRaw)
	if err != nil {
		return ReviewFindingMessage{}, err
	}
	m.References = refs
	return m, nil
}
