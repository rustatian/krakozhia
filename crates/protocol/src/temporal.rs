//! Shared Temporal workflow, queue, activity, query, and update contracts.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::audit::{
    DeduplicatorOutput, DisputeDecisionInput, PlannedSpecialist, ReviewAuditMode, ReviewAuditRun,
    ReviewDepth, ReviewModelConfig, ReviewStep, SkippedSpecialist, SynthesizerOutput,
    TriageDecisionInput, VerifierBatchOutput,
};
use crate::finding::{
    ReviewFinding, ReviewFindingCategory, ReviewFindingLikelihood, ReviewFindingReference,
    ReviewFindingSeverity, ReviewFindingSide,
};
use crate::is_zero_i32;
use crate::review::{ReviewDetail, ReviewStatus, SnapshotOrigin};

/// Temporal entity workflow type name registered by `krakozhia-workflow`.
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
/// Temporal update recording coding-agent disputes with runtime or test proof.
pub const UPDATE_SUBMIT_DISPUTE: &str = "submit_dispute";
/// Temporal update recording human fix-queue decisions.
pub const UPDATE_SUBMIT_FIX_PLAN: &str = "submit_fix_plan";
/// Temporal update transitioning review lifecycle status.
pub const UPDATE_STATUS: &str = "update_status";
/// Temporal update cancelling the active audit execution.
pub const UPDATE_CANCEL_AUDIT: &str = "cancel_audit";

/// Temporal workflow task queue watched by the always-on workflow pod.
pub const WORKFLOW_QUEUE: &str = "krakozhia-review-workflow";
/// Trusted activity task queue hosted by `krakozhia-workflow` for KB history sync.
pub const WORKFLOW_KB_SYNC_QUEUE: &str = "krakozhia-kb-sync";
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
/// Activity name for Stage 2 finding deduplication.
pub const ACTIVITY_DEDUPLICATE_FINDINGS: &str = "deduplicate_findings";
/// Activity name for Stage 3 adversarial verification batches.
pub const ACTIVITY_VERIFY_FINDINGS: &str = "verify_findings";
/// Activity name for Stage 2 finding synthesis.
pub const ACTIVITY_SYNTHESIZE_FINDINGS: &str = "synthesize_findings";
/// Trusted activity name for syncing structured review history to `krakozhia-kb`.
pub const ACTIVITY_SYNC_REVIEW_TO_KB: &str = "sync_review_to_kb";

/// Maximum changed paths carried inline inside `AuditManifestGate` for Temporal payload safety.
pub const MAX_GATE_TOUCHED_PATHS: usize = 80;

/// Retryable error type for rate-limited reviewer calls.
pub const ERR_TYPE_RATE_LIMITED: &str = "RateLimited";
/// Non-retryable error type for expired or missing reviewer credentials.
pub const ERR_TYPE_AUTH_EXPIRED: &str = "AuthExpired";
/// Non-retryable error type for invalid activity input or corrupted workspace state.
pub const ERR_TYPE_INVALID_INPUT: &str = "InvalidInput";

/// Default Temporal Frontend gRPC endpoint on the `wodka` LAN.
pub const DEFAULT_TEMPORAL_ADDRESS: &str = "https://temporal-grpc.lab.rustatian.me";
/// Default Temporal namespace.
pub const DEFAULT_TEMPORAL_NAMESPACE: &str = "default";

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
    /// Latest audit failed terminally.
    Failed,
}

impl_str_enum!(ReviewPhase, "review phase", {
    Reviewing => "reviewing",
    AwaitingTriage => "awaiting_triage",
    AwaitingHuman => "awaiting_human",
    FixesApproved => "fixes_approved",
    Approved => "approved",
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
    #[serde(default)]
    pub non_doc_files: i32,
    #[serde(default)]
    pub changed_lines: i32,
    #[serde(default)]
    pub docs_only: bool,
    #[serde(default)]
    pub tiny_diff: bool,
    #[serde(default)]
    pub has_infra: bool,
    #[serde(default)]
    pub has_perf: bool,
    /// Total count of non-omitted changed paths in `meta.json` (may exceed `touched_paths.len()`).
    #[serde(default)]
    pub total_touched_paths: usize,
    /// Sorted unique touched repository-relative paths capped at `MAX_GATE_TOUCHED_PATHS`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub touched_paths: Vec<String>,
    /// True when the snapshot carries a `delta.patch` since the previous revision.
    #[serde(default)]
    pub has_delta: bool,
    /// Changed lines inside `delta.patch` for delta revisions.
    #[serde(default)]
    pub delta_changed_lines: i32,
    /// Total count of non-omitted paths changed in `delta.patch`.
    #[serde(default)]
    pub delta_total_touched_paths: usize,
    /// Sorted unique paths changed in `delta.patch` capped at `MAX_GATE_TOUCHED_PATHS`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub delta_touched_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub languages: Vec<String>,
}

/// Compact metadata passed inline from `ReviewWorkflow` to every worker activity.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewActivityContext {
    pub review_id: String,
    pub audit_id: String,
    pub title: String,
    pub project: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub repo_full_name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub branch: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub base_ref: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub base_sha: String,
    pub revision: i32,
    pub mode: ReviewAuditMode,
    #[serde(default)]
    pub depth: ReviewDepth,
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub base_revision: i32,
    pub snapshot_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_snapshot_key: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub summary_md: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub step_summary_md: String,
    /// Bounded `PRIOR_TRIAGE.md` content for delta audits.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub prior_triage_md: String,
    #[serde(default)]
    pub gate: AuditManifestGate,
    #[serde(default)]
    pub models: ReviewModelConfig,
}

/// Normalized, anchor-verified finding returned directly through Temporal.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifiedFinding {
    pub title: String,
    pub severity: ReviewFindingSeverity,
    pub likelihood: ReviewFindingLikelihood,
    pub category: ReviewFindingCategory,
    /// Normalized repository-relative path (empty for general findings).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub file_path: String,
    #[serde(default)]
    pub side: ReviewFindingSide,
    /// Clamped 1-based start line (`0` for general findings).
    #[serde(default)]
    pub start_line: i32,
    /// Clamped 1-based end line (`0` for general findings).
    #[serde(default)]
    pub end_line: i32,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub code_snippet: String,
    pub anchor_verified: bool,
    #[serde(default)]
    pub body_md: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub trigger_md: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub suggested_fix_md: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub references: Vec<ReviewFindingReference>,
}

/// Input payload for `plan_review`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanReviewInput {
    pub ctx: ReviewActivityContext,
}

/// Input payload for `review_general`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GeneralReviewInput {
    pub ctx: ReviewActivityContext,
}

/// Input payload for each typed specialist activity.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpecialistReviewInput {
    pub ctx: ReviewActivityContext,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub focus_bullets: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assigned_skills: Vec<String>,
}

/// Input payload for `deduplicate_findings`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeduplicateInput {
    pub ctx: ReviewActivityContext,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub findings: Vec<ReviewFinding>,
}

/// Input payload for one `verify_findings` batch activity.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifyBatchInput {
    pub ctx: ReviewActivityContext,
    /// Stable batch index (`1..=6`) used for worker logging and node keys.
    pub batch_index: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub findings: Vec<ReviewFinding>,
}

/// Input payload for `synthesize_findings`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SynthesizeInput {
    pub ctx: ReviewActivityContext,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub findings: Vec<ReviewFinding>,
}

/// Outcome returned by `plan_review`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanOutcome {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub summary: String,
    #[serde(default)]
    pub used_fallback: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub error_message: String,
    #[serde(default)]
    pub steps: Vec<PlannedSpecialist>,
    #[serde(default)]
    pub skipped: Vec<SkippedSpecialist>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<DateTime<Utc>>,
}

/// Outcome returned inline by `review_general` and specialist activities.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum StepOutcome {
    Succeeded {
        step: ReviewStep,
        #[serde(default)]
        findings: Vec<VerifiedFinding>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        started_at: Option<DateTime<Utc>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        finished_at: Option<DateTime<Utc>>,
    },
    Failed {
        step: ReviewStep,
        error: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        started_at: Option<DateTime<Utc>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        finished_at: Option<DateTime<Utc>>,
    },
}

/// Outcome returned inline by `deduplicate_findings`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum DeduplicateOutcome {
    Succeeded {
        output: DeduplicatorOutput,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        started_at: Option<DateTime<Utc>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        finished_at: Option<DateTime<Utc>>,
    },
    Failed {
        error: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        started_at: Option<DateTime<Utc>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        finished_at: Option<DateTime<Utc>>,
    },
    Skipped {
        reason: String,
    },
}

/// Outcome returned inline by one `verify_findings` batch activity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum VerifyBatchOutcome {
    Succeeded {
        batch_index: u32,
        output: VerifierBatchOutput,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        started_at: Option<DateTime<Utc>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        finished_at: Option<DateTime<Utc>>,
    },
    Failed {
        batch_index: u32,
        error: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        started_at: Option<DateTime<Utc>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        finished_at: Option<DateTime<Utc>>,
    },
}

/// Outcome returned inline by `synthesize_findings`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum SynthesisOutcome {
    Succeeded {
        output: SynthesizerOutput,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        started_at: Option<DateTime<Utc>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        finished_at: Option<DateTime<Utc>>,
    },
    Failed {
        error: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        started_at: Option<DateTime<Utc>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        finished_at: Option<DateTime<Utc>>,
    },
    Skipped {
        reason: String,
    },
}

/// Start input for child workflow `AuditPassWorkflow`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditPassWorkflowInput {
    pub ctx: ReviewActivityContext,
    /// First finding ID to assign when assembling raw findings for synthesis.
    pub next_finding_id: i64,
}

/// Final output returned by child workflow `AuditPassWorkflow` to `ReviewWorkflow`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditPassWorkflowOutput {
    #[serde(default)]
    pub runs: Vec<ReviewAuditRun>,
    #[serde(default)]
    pub findings: Vec<ReviewFinding>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub summary_md: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub error_message: String,
    #[serde(default)]
    pub any_succeeded: bool,
    #[serde(default)]
    pub any_failed: bool,
    pub next_finding_id: i64,
    #[serde(default)]
    pub cancelled: bool,
}

/// Live step progress signal sent from `AuditPassWorkflow` to parent `ReviewWorkflow`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditProgress {
    pub audit_id: String,
    pub runs: Vec<ReviewAuditRun>,
    /// True when `ReviewWorkflow` should refresh the Visibility summary memo.
    #[serde(default)]
    pub update_memo: bool,
}

/// Start input for `ReviewWorkflow` (Revision 1).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewWorkflowInput {
    pub review_id: String,
    pub project: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub repo_full_name: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub branch: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub base_ref: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub base_sha: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub head_sha: String,
    #[serde(default)]
    pub snapshot_origin: SnapshotOrigin,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub summary_md: String,
    pub snapshot_key: String,
    #[serde(default)]
    pub gate: AuditManifestGate,
    #[serde(default)]
    pub depth: ReviewDepth,
    #[serde(default)]
    pub added_lines: i32,
    #[serde(default)]
    pub deleted_lines: i32,
    #[serde(default)]
    pub file_count: i32,
    #[serde(default)]
    pub models: ReviewModelConfig,
}

/// Update input for `push_revision` (Revision N+1).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushRevisionInput {
    /// Optimistic revision number expected by the caller (`current_revision + 1`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<i32>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub base_sha: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub head_sha: String,
    #[serde(default)]
    pub snapshot_origin: SnapshotOrigin,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub summary_md: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub step_summary_md: String,
    pub snapshot_key: String,
    #[serde(default)]
    pub gate: AuditManifestGate,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub depth: Option<ReviewDepth>,
    /// Forces a full-branch audit pass instead of delta mode.
    #[serde(default)]
    pub force_full: bool,
    #[serde(default)]
    pub added_lines: i32,
    #[serde(default)]
    pub deleted_lines: i32,
    #[serde(default)]
    pub file_count: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub models: Option<ReviewModelConfig>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fixed_finding_ids: Vec<i64>,
}

/// Update input for `submit_triage`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubmitTriageInput {
    pub audit_id: String,
    pub summary_md: String,
    #[serde(default)]
    pub decisions: Vec<TriageDecisionInput>,
}

/// Update input for `submit_dispute`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubmitDisputeInput {
    pub audit_id: String,
    #[serde(default)]
    pub disputes: Vec<DisputeDecisionInput>,
}

/// Update input for `submit_fix_plan`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubmitFixPlanInput {
    pub audit_id: String,
    #[serde(default)]
    pub approved_finding_ids: Vec<i64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dismissed_finding_ids: Vec<i64>,
}

/// Update input for `update_status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateReviewStatusInput {
    pub status: ReviewStatus,
    /// Optional optimistic revision guard.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<i32>,
}

/// Update input for `cancel_audit`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CancelAuditInput {
    pub audit_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reason: String,
}

/// Query snapshot returned by `ReviewWorkflow::get_state` and updates.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewWorkflowState {
    pub detail: ReviewDetail,
    pub phase: ReviewPhase,
    #[serde(default)]
    pub models: ReviewModelConfig,
    /// Persistent operator warnings such as payload size gates or skipped KB sync.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// Output returned when `ReviewWorkflow` closes (`Approved`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewWorkflowOutput {
    pub review_id: String,
    pub status: ReviewStatus,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn review_workflow_state_warnings_omit_empty_and_round_trip() {
        let empty = ReviewWorkflowState::default();
        let json = serde_json::to_string(&empty).expect("serialize empty state");
        assert!(!json.contains("warnings"));
        let decoded: ReviewWorkflowState =
            serde_json::from_str(&json).expect("deserialize empty state");
        assert!(decoded.warnings.is_empty());

        let with_warning = ReviewWorkflowState {
            warnings: vec!["KB sync skipped: payload exceeds 1.5 MiB gate".to_string()],
            ..Default::default()
        };
        let encoded = serde_json::to_string(&with_warning).expect("serialize warning state");
        let round_tripped: ReviewWorkflowState =
            serde_json::from_str(&encoded).expect("deserialize warning state");
        assert_eq!(round_tripped.warnings, with_warning.warnings);
    }
}
