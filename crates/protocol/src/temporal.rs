//! Shared Temporal workflow, queue, activity, query, and update contracts.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::audit::{
    ReviewAuditMode, ReviewModelConfig, ReviewStep, SpecialistLens, TriageDecisionInput,
};
use crate::finding::{
    ReviewFinding, ReviewFindingCategory, ReviewFindingLikelihood, ReviewFindingReference,
    ReviewFindingSeverity, ReviewFindingSide,
};
use crate::is_zero_i32;
use crate::review::{ReviewDetail, ReviewStatus, SnapshotOrigin};

/// Temporal entity workflow type name registered by `krakozhia-server`.
pub const WORKFLOW_REVIEW: &str = "ReviewWorkflow";
/// Temporal child workflow type name executing one deterministic audit pass.
pub const WORKFLOW_AUDIT_PASS: &str = "AuditPassWorkflow";
/// Memo key holding the compact `ReviewSummary` used by `ktui` and CLI list calls.
pub const REVIEW_MEMO_KEY: &str = "summary";

/// Temporal query returning the complete `ReviewWorkflowState`.
pub const QUERY_GET_STATE: &str = "get_state";
/// Temporal signal delivered by `AuditPassWorkflow` to report live step progress.
pub const SIGNAL_AUDIT_PROGRESS: &str = "audit_progress";
/// Temporal update appending a new revision and starting a delta audit.
pub const UPDATE_PUSH_REVISION: &str = "push_revision";
/// Temporal update recording main-agent triage verdicts.
pub const UPDATE_SUBMIT_TRIAGE: &str = "submit_triage";
/// Temporal update recording human fix-queue decisions.
pub const UPDATE_SUBMIT_FIX_PLAN: &str = "submit_fix_plan";
/// Temporal update transitioning review lifecycle status.
pub const UPDATE_STATUS: &str = "update_status";
/// Temporal update cancelling the active audit execution.
pub const UPDATE_CANCEL_AUDIT: &str = "cancel_audit";

/// Temporal workflow task queue watched by the always-on server pod.
pub const WORKFLOW_QUEUE: &str = "krakozhia-review-workflow";
/// Temporal activity task queue watched by reviewer worker pods and KEDA.
pub const REVIEW_WORKER_QUEUE: &str = "krakozhia-review-worker";

/// Activity name for Stage 1 specialist planning.
pub const ACTIVITY_PLAN_REVIEW: &str = "plan_review";
/// Activity name for tiny-diff or fallback general review.
pub const ACTIVITY_REVIEW_GENERAL: &str = "review_general";
/// Activity name for correctness and security specialist review.
pub const ACTIVITY_REVIEW_CORRECTNESS_SECURITY: &str = "review_correctness_security";
/// Activity name for standards and simplification specialist review.
pub const ACTIVITY_REVIEW_STANDARDS_SIMPLIFICATION: &str = "review_standards_simplification";
/// Activity name for tests and verification specialist review.
pub const ACTIVITY_REVIEW_TESTS_VERIFICATION: &str = "review_tests_verification";
/// Activity name for performance and systems specialist review.
pub const ACTIVITY_REVIEW_PERFORMANCE_SYSTEMS: &str = "review_performance_systems";
/// Activity name for infrastructure and operations specialist review.
pub const ACTIVITY_REVIEW_INFRA_OPS: &str = "review_infra_ops";
/// Activity name for Stage 2 finding synthesis.
pub const ACTIVITY_SYNTHESIZE_FINDINGS: &str = "synthesize_findings";

/// Maximum changed paths carried inline inside `AuditManifestGate` for Temporal payload safety.
pub const MAX_GATE_TOUCHED_PATHS: usize = 80;

/// Retryable error type for rate-limited reviewer calls.
pub const ERR_TYPE_RATE_LIMITED: &str = "RateLimited";

/// Default Temporal Frontend gRPC endpoint on the `wodka` LAN.
pub const DEFAULT_TEMPORAL_ADDRESS: &str = "https://temporal-grpc.lab.rustatian.me";
/// Default Temporal namespace.
pub const DEFAULT_TEMPORAL_NAMESPACE: &str = "default";

/// Returns the deterministic Temporal workflow ID for a review.
pub fn review_workflow_id(review_id: &str) -> String {
    format!("review-{}", review_id.trim())
}

/// Returns the deterministic Temporal child workflow ID for one revision audit pass.
pub fn audit_pass_workflow_id(review_id: &str, audit_id: &str) -> String {
    format!("audit-{}-{}", review_id.trim(), audit_id.trim())
}

/// High-level actionable phase exposed by `ReviewWorkflowState`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewPhase {
    /// An audit pass child workflow is running across reviewer workers.
    Reviewing,
    /// Audit finished with findings waiting for main-agent verification.
    AwaitingTriage,
    /// Findings are triaged (or empty) and waiting for human action in `ktui`.
    #[default]
    AwaitingHuman,
    /// Human approved a fix plan waiting for the next revision push.
    FixesApproved,
    /// Review is approved and workflow completed.
    Approved,
    /// Review is archived and workflow completed.
    Archived,
    /// Latest audit failed terminally.
    Failed,
}

impl_str_enum!(ReviewPhase, "review phase", {
    Reviewing => "reviewing",
    AwaitingTriage => "awaiting_triage",
    AwaitingHuman => "awaiting_human",
    FixesApproved => "fixes_approved",
    Approved => "approved",
    Archived => "archived",
    Failed => "failed",
});

/// Returns true when a repository-relative path touches container, Kubernetes, CI, Helm, Terraform, or observability infrastructure.
pub fn is_infra_path(raw: &str) -> bool {
    let lower = raw.trim().replace('\\', "/").to_ascii_lowercase();
    let base = lower.rsplit_once('/').map_or(lower.as_str(), |(_, f)| f);
    if base == "dockerfile"
        || base.starts_with("dockerfile.")
        || base == "chart.yaml"
        || base == "kustomization.yaml"
        || base.starts_with("talconfig")
    {
        return true;
    }
    let ext = base.rsplit_once('.').map_or("", |(_, e)| e);
    if matches!(ext, "tf" | "tfvars") {
        return true;
    }
    lower.starts_with("k8s/")
        || lower.starts_with("deploy/")
        || lower.starts_with("helm/")
        || lower.starts_with(".github/workflows/")
        || lower.contains("/templates/")
        || lower.contains("/talos/")
        || lower.contains("prometheus")
        || lower.contains("grafana")
}

/// Returns true when a repository-relative path touches systems, SQL, store, or migration code.
pub fn is_perf_systems_path(raw: &str) -> bool {
    let lower = raw.trim().replace('\\', "/").to_ascii_lowercase();
    let ext = lower.rsplit_once('.').map_or("", |(_, e)| e);
    if matches!(ext, "c" | "h" | "cc" | "cpp" | "rs" | "sql") {
        return true;
    }
    lower.starts_with("store/")
        || lower.contains("/store/")
        || lower.starts_with("migrations/")
        || lower.contains("/migrations/")
}

/// Deterministic Stage 0 diff gate summary passed inline inside Temporal.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditManifestGate {
    /// Count of non-documentation changed files.
    #[serde(default)]
    pub non_doc_files: i32,
    /// Total changed lines measured by Stage 0.
    #[serde(default)]
    pub changed_lines: i32,
    /// True when changed files exist and all are docs or config files.
    #[serde(default)]
    pub docs_only: bool,
    /// True when Stage 0 selected the tiny-diff fast path.
    #[serde(default)]
    pub tiny_diff: bool,
    /// True when changed files touch Kubernetes, CI, Helm, Terraform, or Dockerfiles.
    #[serde(default)]
    pub has_infra: bool,
    /// True when changed files touch performance-sensitive systems or database paths.
    #[serde(default)]
    pub has_perf: bool,
    /// Total count of non-omitted changed paths in `meta.json` (may exceed `touched_paths.len()`).
    #[serde(default)]
    pub total_touched_paths: usize,
    /// Sorted unique touched repository-relative file paths capped at `MAX_GATE_TOUCHED_PATHS`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub touched_paths: Vec<String>,
    /// Sorted unique normalized languages.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub languages: Vec<String>,
}

/// Compact metadata passed inline from `ReviewWorkflow` to every worker activity.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewActivityContext {
    /// Review identifier.
    pub review_id: String,
    /// Audit identifier.
    pub audit_id: String,
    /// Review display title.
    pub title: String,
    /// Project slug.
    pub project: String,
    /// Optional `owner/repo` slug.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub repo_full_name: String,
    /// Branch name.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub branch: String,
    /// Base ref name.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub base_ref: String,
    /// Base commit SHA.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub base_sha: String,
    /// Audited revision number.
    pub revision: i32,
    /// Full or delta audit mode.
    pub mode: ReviewAuditMode,
    /// Base revision number for delta audits.
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub base_revision: i32,
    /// RustFS key for the target full-repo revision snapshot tarball.
    pub snapshot_key: String,
    /// Optional RustFS key for the base revision snapshot tarball.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_snapshot_key: Option<String>,
    /// Review summary Markdown.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub summary_md: String,
    /// Revision step summary Markdown.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub step_summary_md: String,
    /// Optional bounded `PRIOR_TRIAGE.md` content for delta audits.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub prior_triage_md: String,
    /// Deterministic Stage 0 diff gate metadata.
    #[serde(default)]
    pub gate: AuditManifestGate,
    /// Model and reasoning-effort configuration for this audit pass.
    #[serde(default)]
    pub models: ReviewModelConfig,
}

/// Normalized, anchor-verified finding returned directly through Temporal.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifiedFinding {
    /// Short finding title.
    pub title: String,
    /// Finding severity.
    pub severity: ReviewFindingSeverity,
    /// Trigger likelihood.
    pub likelihood: ReviewFindingLikelihood,
    /// Issue category.
    pub category: ReviewFindingCategory,
    /// Normalized repository-relative path (empty for general findings).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub file_path: String,
    /// Resolved diff side anchor.
    #[serde(default)]
    pub side: ReviewFindingSide,
    /// Clamped 1-based start line (`0` for general findings).
    #[serde(default)]
    pub start_line: i32,
    /// Clamped 1-based end line (`0` for general findings).
    #[serde(default)]
    pub end_line: i32,
    /// Bounded excerpt extracted from the anchored file.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub code_snippet: String,
    /// Deterministic anchor verification result against the snapshot on disk.
    pub anchor_verified: bool,
    /// Detailed finding explanation.
    #[serde(default)]
    pub body_md: String,
    /// Trigger condition explanation.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub trigger_md: String,
    /// Suggested fix Markdown.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub suggested_fix_md: String,
    /// Normalized cross-file code references.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub references: Vec<ReviewFindingReference>,
}

/// Specialist step selected by `plan_review`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannedSpecialist {
    /// Fixed specialist lens enum value.
    pub lens: SpecialistLens,
    /// Concrete risk focus bullets.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub focus_bullets: Vec<String>,
    /// Assigned review skill names.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assigned_skills: Vec<String>,
}

/// Specialist step skipped by `plan_review`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkippedSpecialist {
    /// Fixed specialist lens enum value.
    pub lens: SpecialistLens,
    /// Concise skip rationale.
    pub reason: String,
}

/// Input payload for `plan_review`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanReviewInput {
    /// Inline review and snapshot context.
    pub ctx: ReviewActivityContext,
}

/// Input payload for `review_general`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GeneralReviewInput {
    /// Inline review and snapshot context.
    pub ctx: ReviewActivityContext,
    /// Optional prior CLI session ID to resume.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub prior_session_id: String,
}

/// Input payload for each typed specialist activity.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpecialistReviewInput {
    /// Inline review and snapshot context.
    pub ctx: ReviewActivityContext,
    /// Planner focus bullets for this lens.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub focus_bullets: Vec<String>,
    /// Assigned review skill names.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assigned_skills: Vec<String>,
    /// Optional prior CLI session ID to resume.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub prior_session_id: String,
}

/// Input payload for `synthesize_findings`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SynthesizeInput {
    /// Inline review and snapshot context.
    pub ctx: ReviewActivityContext,
    /// Raw findings assembled in workflow memory with assigned finding IDs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub findings: Vec<ReviewFinding>,
}

/// Outcome returned by `plan_review`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanOutcome {
    /// Plan summary.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub summary: String,
    /// True when deterministic fallback replaced the LLM planner output.
    #[serde(default)]
    pub used_fallback: bool,
    /// Optional fallback rationale or planner error.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub error_message: String,
    /// Selected specialist lenses.
    #[serde(default)]
    pub steps: Vec<PlannedSpecialist>,
    /// Omitted specialist lenses with reasons.
    #[serde(default)]
    pub skipped: Vec<SkippedSpecialist>,
    /// CLI session ID captured during planning.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub session_id: String,
    /// Activity start timestamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<DateTime<Utc>>,
    /// Activity finish timestamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<DateTime<Utc>>,
}

/// Outcome returned inline by `review_general` and specialist activities.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum StepOutcome {
    /// Step succeeded and returned anchor-verified findings directly.
    Succeeded {
        /// Executed step.
        step: ReviewStep,
        /// Optional step summary Markdown.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        summary_md: String,
        /// Anchor-verified findings emitted by this step.
        #[serde(default)]
        findings: Vec<VerifiedFinding>,
        /// Latest CLI session ID for resume.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        session_id: String,
        /// Activity start timestamp.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        started_at: Option<DateTime<Utc>>,
        /// Activity finish timestamp.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        finished_at: Option<DateTime<Utc>>,
    },
    /// Step hit a terminal error while preserving session ID.
    Failed {
        /// Executed step.
        step: ReviewStep,
        /// Redacted error summary.
        error: String,
        /// Latest CLI session ID, if started.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        session_id: String,
        /// Activity start timestamp.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        started_at: Option<DateTime<Utc>>,
        /// Activity finish timestamp.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        finished_at: Option<DateTime<Utc>>,
    },
}

/// Compact reviewer step outcome carried in progress signals and `AuditPassWorkflowOutput`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum StepRunSummary {
    /// Step succeeded; full findings are returned once via `AuditPassWorkflowOutput.findings`.
    Succeeded {
        /// Executed step.
        step: ReviewStep,
        /// Optional step summary Markdown.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        summary_md: String,
        /// Count of anchor-verified findings emitted by this step.
        #[serde(default)]
        raw_finding_count: usize,
        /// Latest CLI session ID for resume.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        session_id: String,
        /// Activity start timestamp.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        started_at: Option<DateTime<Utc>>,
        /// Activity finish timestamp.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        finished_at: Option<DateTime<Utc>>,
    },
    /// Step hit a terminal error while preserving session ID.
    Failed {
        /// Executed step.
        step: ReviewStep,
        /// Redacted error summary.
        error: String,
        /// Latest CLI session ID, if started.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        session_id: String,
        /// Activity start timestamp.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        started_at: Option<DateTime<Utc>>,
        /// Activity finish timestamp.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        finished_at: Option<DateTime<Utc>>,
    },
}

impl StepOutcome {
    /// Converts this full activity outcome into a lightweight summary without finding payloads.
    pub fn to_summary(&self) -> StepRunSummary {
        match self {
            Self::Succeeded {
                step,
                summary_md,
                findings,
                session_id,
                started_at,
                finished_at,
            } => StepRunSummary::Succeeded {
                step: *step,
                summary_md: summary_md.clone(),
                raw_finding_count: findings.len(),
                session_id: session_id.clone(),
                started_at: *started_at,
                finished_at: *finished_at,
            },
            Self::Failed {
                step,
                error,
                session_id,
                started_at,
                finished_at,
            } => StepRunSummary::Failed {
                step: *step,
                error: error.clone(),
                session_id: session_id.clone(),
                started_at: *started_at,
                finished_at: *finished_at,
            },
        }
    }
}

/// Outcome returned inline by `synthesize_findings`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum SynthesisOutcome {
    /// Synthesizer succeeded and returned sanitized `SynthesizerOutput`.
    Succeeded {
        /// Sanitized synthesis result.
        output: crate::audit::SynthesizerOutput,
        /// Latest CLI session ID.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        session_id: String,
        /// Activity start timestamp.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        started_at: Option<DateTime<Utc>>,
        /// Activity finish timestamp.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        finished_at: Option<DateTime<Utc>>,
    },
    /// Synthesizer failed terminally.
    Failed {
        /// Redacted error summary.
        error: String,
        /// Latest CLI session ID, if started.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        session_id: String,
        /// Activity start timestamp.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        started_at: Option<DateTime<Utc>>,
        /// Activity finish timestamp.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        finished_at: Option<DateTime<Utc>>,
    },
    /// Synthesizer was skipped (for example when zero findings exist).
    Skipped {
        /// Short skip reason.
        reason: String,
    },
}

/// Start input for child workflow `AuditPassWorkflow`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditPassWorkflowInput {
    /// Inline review and snapshot context.
    pub ctx: ReviewActivityContext,
    /// First finding ID to assign when assembling raw findings for synthesis.
    pub next_finding_id: i64,
    /// Prior CLI session IDs keyed by node key for delta resume.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub prior_sessions: BTreeMap<String, String>,
}

/// Final output returned by child workflow `AuditPassWorkflow` to `ReviewWorkflow`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditPassWorkflowOutput {
    /// Optional Stage 1 planner outcome reconciled on completion.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<PlanOutcome>,
    /// Compact completed or failed reviewer step summaries.
    #[serde(default)]
    pub steps: Vec<StepRunSummary>,
    /// Assembled findings with deterministic IDs assigned in the child workflow.
    #[serde(default)]
    pub findings: Vec<ReviewFinding>,
    /// Optional Stage 2 synthesis outcome.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub synthesis: Option<SynthesisOutcome>,
    /// Next available finding ID after this pass.
    pub next_finding_id: i64,
    /// True when any step or synthesis was cancelled.
    #[serde(default)]
    pub cancelled: bool,
}

/// Live step progress signal sent from `AuditPassWorkflow` to parent `ReviewWorkflow`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum AuditProgressEvent {
    /// A step started executing on a worker queue.
    StepRunning {
        /// Owning audit identifier.
        audit_id: String,
        /// Step that started.
        step: ReviewStep,
        /// Human-readable stage description.
        stage: String,
        /// Workflow timestamp.
        at: DateTime<Utc>,
    },
    /// Stage 1 planner finished with selected and skipped lenses.
    PlanRecorded {
        /// Owning audit identifier.
        audit_id: String,
        /// Planner outcome.
        plan: PlanOutcome,
        /// Workflow timestamp.
        at: DateTime<Utc>,
    },
    /// A general or specialist step finished or failed.
    StepRecorded {
        /// Owning audit identifier.
        audit_id: String,
        /// Compact step outcome without duplicate finding payloads.
        outcome: StepRunSummary,
        /// Workflow timestamp.
        at: DateTime<Utc>,
    },
    /// Stage 2 synthesizer finished, failed, or was skipped.
    SynthRecorded {
        /// Owning audit identifier.
        audit_id: String,
        /// Synthesis outcome.
        outcome: SynthesisOutcome,
        /// Workflow timestamp.
        at: DateTime<Utc>,
    },
}

/// Start input for `ReviewWorkflow` (Revision 1).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewWorkflowInput {
    /// Review identifier.
    pub review_id: String,
    /// Project slug.
    pub project: String,
    /// Optional `owner/repo` slug.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub repo_full_name: String,
    /// Display title.
    pub title: String,
    /// Branch name.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub branch: String,
    /// Base ref name.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub base_ref: String,
    /// Base commit SHA.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub base_sha: String,
    /// Head commit SHA.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub head_sha: String,
    /// Snapshot origin kind.
    #[serde(default)]
    pub snapshot_origin: SnapshotOrigin,
    /// Optional inline Markdown design document.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub design_doc_md: String,
    /// Structured Markdown summary for Revision 1.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub summary_md: String,
    /// RustFS key for `reviews/{review_id}/rev-{revision}-{attempt}.tar.zst`.
    pub snapshot_key: String,
    /// Deterministic Stage 0 diff gate metadata.
    #[serde(default)]
    pub gate: AuditManifestGate,
    /// Total added lines in Revision 1.
    #[serde(default)]
    pub added_lines: i32,
    /// Total deleted lines in Revision 1.
    #[serde(default)]
    pub deleted_lines: i32,
    /// Count of changed files in Revision 1.
    #[serde(default)]
    pub file_count: i32,
    /// Model and reasoning-effort configuration for audits in this review.
    #[serde(default)]
    pub models: ReviewModelConfig,
    /// Skip starting the automatic audit.
    #[serde(default)]
    pub skip_audit: bool,
    /// Optional source agent identifier.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub source_agent: String,
}

/// Update input for `push_revision` (Revision N+1).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushRevisionInput {
    /// Optional optimistic revision number expected by the caller (`current_revision + 1`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<i32>,
    /// Optional updated review title.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    /// Base commit SHA.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub base_sha: String,
    /// Head commit SHA.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub head_sha: String,
    /// Snapshot origin kind.
    #[serde(default)]
    pub snapshot_origin: SnapshotOrigin,
    /// Optional updated inline design document (empty preserves existing value).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub design_doc_md: String,
    /// Structured Markdown summary of the full branch diff.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub summary_md: String,
    /// Concise Markdown summary of changes in this revision step.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub step_summary_md: String,
    /// RustFS key for `reviews/{review_id}/rev-{revision}-{attempt}.tar.zst`.
    pub snapshot_key: String,
    /// Deterministic Stage 0 diff gate metadata.
    #[serde(default)]
    pub gate: AuditManifestGate,
    /// Total added lines in this revision.
    #[serde(default)]
    pub added_lines: i32,
    /// Total deleted lines in this revision.
    #[serde(default)]
    pub deleted_lines: i32,
    /// Count of changed files in this revision.
    #[serde(default)]
    pub file_count: i32,
    /// Optional updated model configuration for this revision's audit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub models: Option<ReviewModelConfig>,
    /// Finding IDs marked fixed by this revision.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fixed_finding_ids: Vec<i64>,
    /// Skip starting the delta audit.
    #[serde(default)]
    pub skip_audit: bool,
    /// Optional source agent identifier.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub source_agent: String,
}

/// Update input for `submit_triage`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubmitTriageInput {
    /// Target audit ID.
    pub audit_id: String,
    /// Concise triage summary Markdown.
    pub summary_md: String,
    /// Per-finding verdicts.
    #[serde(default)]
    pub decisions: Vec<TriageDecisionInput>,
}

/// Update input for `submit_fix_plan`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubmitFixPlanInput {
    /// Target audit ID.
    pub audit_id: String,
    /// Approved primary finding identifiers.
    #[serde(default)]
    pub approved_finding_ids: Vec<i64>,
}

/// Update input for `update_status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateReviewStatusInput {
    /// Target review lifecycle status.
    pub status: ReviewStatus,
    /// Optional optimistic revision guard.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<i32>,
}

/// Update input for `cancel_audit`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CancelAuditInput {
    /// Target audit ID.
    pub audit_id: String,
    /// Short cancellation reason.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reason: String,
}

/// Query snapshot returned by `ReviewWorkflow::get_state` and updates.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewWorkflowState {
    /// Current review workbench detail without raw file bodies.
    pub detail: ReviewDetail,
    /// Derived actionable workflow phase.
    pub phase: ReviewPhase,
}

/// Output returned when `ReviewWorkflow` closes (`Approved` or `Archived`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewWorkflowOutput {
    /// Review identifier.
    pub review_id: String,
    /// Final review status.
    pub status: ReviewStatus,
}
