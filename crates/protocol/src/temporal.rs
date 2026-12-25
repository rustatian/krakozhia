//! Shared Temporal queue names, typed activity contracts, and RustFS manifest payloads.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::audit::{
    AuditPlanBundle, InjectedContextItem, ReviewAuditMode, ReviewAuditRun, ReviewAuditStatus,
    ReviewStep, SpecialistLens,
};
use crate::finding::{
    ReviewFindingCategory, ReviewFindingLikelihood, ReviewFindingReference, ReviewFindingSeverity,
    ReviewFindingSide,
};
use crate::is_zero_i32;
use crate::review::ReviewTestEntry;

/// Temporal workflow task queue watched by the server workflow worker.
pub const WORKFLOW_QUEUE: &str = "krakozhia-review-workflow";
/// Temporal activity task queue watched by `agy` workers and KEDA.
pub const AGY_QUEUE: &str = "krakozhia-review-agy";
/// Temporal activity task queue watched by `codex` workers.
pub const CODEX_QUEUE: &str = "krakozhia-review-codex";

/// Activity name for full independent Codex review.
pub const ACTIVITY_CODEX_REVIEW: &str = "codex_review";
/// Activity name for Stage 1 planner on `agy`.
pub const ACTIVITY_PLAN_REVIEW: &str = "plan_review";
/// Activity name for tiny-diff general review on `agy`.
pub const ACTIVITY_REVIEW_GENERAL: &str = "review_general";
/// Activity name for correctness and security specialist review on `agy`.
pub const ACTIVITY_REVIEW_CORRECTNESS_SECURITY: &str = "review_correctness_security";
/// Activity name for standards and simplification specialist review on `agy`.
pub const ACTIVITY_REVIEW_STANDARDS_SIMPLIFICATION: &str = "review_standards_simplification";
/// Activity name for tests and verification specialist review on `agy`.
pub const ACTIVITY_REVIEW_TESTS_VERIFICATION: &str = "review_tests_verification";
/// Activity name for performance and systems specialist review on `agy`.
pub const ACTIVITY_REVIEW_PERFORMANCE_SYSTEMS: &str = "review_performance_systems";
/// Activity name for infrastructure and operations specialist review on `agy`.
pub const ACTIVITY_REVIEW_INFRA_OPS: &str = "review_infra_ops";
/// Activity name for Stage 2 finding synthesis on `agy`.
pub const ACTIVITY_SYNTHESIZE_FINDINGS: &str = "synthesize_findings";
/// Activity name for final audit persistence on `krakozhia-server`.
pub const ACTIVITY_SAVE_AUDIT_RESULT: &str = "save_audit_result";

/// Non-retryable error type for expired reviewer credentials.
pub const ERR_TYPE_AUTH_EXPIRED: &str = "AuthExpired";
/// Non-retryable error type for invalid activity inputs.
pub const ERR_TYPE_INVALID_INPUT: &str = "InvalidInput";
/// Retryable error type for rate-limited reviewer calls.
pub const ERR_TYPE_RATE_LIMITED: &str = "RateLimited";

/// Skill reference stored inside `AuditManifest` in RustFS.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditManifestSkill {
    /// Skill slug name.
    pub name: String,
    /// Short skill description.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// Content-addressed SHA-256 hash.
    pub content_hash: String,
    /// RustFS object key for the `.tar.zst` raw skill bundle.
    pub artifact_key: String,
    /// Optional overlay Markdown appended to `SKILL.md` on extraction.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub overlay_md: String,
    /// Normalized path glob filters.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub path_patterns: Vec<String>,
    /// Allowed specialist lens slugs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lenses: Vec<String>,
}

/// Deterministic Stage 0 diff gate summary stored inside `AuditManifest`.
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
    /// Deterministic file review bundles.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bundles: Vec<AuditPlanBundle>,
    /// Sorted unique touched repository-relative file paths.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub touched_paths: Vec<String>,
    /// Sorted unique normalized languages.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub languages: Vec<String>,
}

/// Immutable audit manifest stored at `audits/{audit_id}/manifest.json`.
///
/// Mutable review notes and `design_doc_md` live here instead of inside the cached revision tarball.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditManifest {
    /// Review identifier.
    pub review_id: String,
    /// Audit identifier.
    pub audit_id: String,
    /// Review title.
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
    /// RustFS key for the immutable target revision snapshot tarball.
    pub snapshot_key: String,
    /// Optional RustFS key for the immutable base revision snapshot tarball.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_snapshot_key: Option<String>,
    /// True when `IMPACT.md` exists inside the snapshot tarball.
    #[serde(default)]
    pub has_impact_md: bool,
    /// Inline design document Markdown at audit start.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub design_doc_md: String,
    /// Review summary Markdown at audit start.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub summary_md: String,
    /// Revision step summary Markdown at audit start.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub step_summary_md: String,
    /// Recorded test entries at audit start.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tests: Vec<ReviewTestEntry>,
    /// Optional Mermaid diagram source at audit start.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub diagram_mermaid: String,
    /// Count of deterministic review bundles.
    #[serde(default)]
    pub bundle_count: usize,
    /// Rendered `BUNDLES.md` content for prompt archive records.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub bundles_md: String,
    /// Optional rendered `PRIOR_TRIAGE.md` content for delta reviews.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub prior_triage_md: String,
    /// Deterministic Stage 0 diff gate metadata.
    #[serde(default)]
    pub gate: AuditManifestGate,
    /// Eligible database-backed skills pinned for this audit.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<AuditManifestSkill>,
}

/// Compressed prompt and injected context record archived in RustFS.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptArchive {
    /// Rendered prompt Markdown sent to the reviewer CLI.
    pub prompt_md: String,
    /// Context documents and skill overlays materialized for this run.
    #[serde(default)]
    pub injected_context: Vec<InjectedContextItem>,
}

/// Normalized, anchor-verified finding stored in step output JSON in RustFS.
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

/// Output JSON written by each finding-producing step to RustFS.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepFindingsOutput {
    /// Reviewer summary Markdown.
    #[serde(default)]
    pub summary_md: String,
    /// Normalized, anchor-verified findings emitted by this step.
    #[serde(default)]
    pub findings: Vec<VerifiedFinding>,
}

/// Small reference to a step output blob passed between Temporal activities.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepOutputRef {
    /// Step that produced this output.
    pub step: ReviewStep,
    /// RustFS key pointing to `StepFindingsOutput`.
    pub output_key: String,
    /// Number of findings stored in `output_key`.
    pub finding_count: usize,
}

/// Specialist step selected by `plan_review`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannedSpecialist {
    /// Fixed specialist lens enum value.
    pub lens: SpecialistLens,
    /// Concrete risk focus bullets.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub focus_bullets: Vec<String>,
    /// Assigned diff bundle IDs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub target_bundles: Vec<String>,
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

/// Input payload for `codex_review`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodexReviewInput {
    /// Review identifier.
    pub review_id: String,
    /// Audit identifier.
    pub audit_id: String,
    /// Audited revision number.
    pub revision: i32,
    /// Full or delta audit mode.
    pub mode: ReviewAuditMode,
    /// Base revision number for delta audits.
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub base_revision: i32,
    /// RustFS key pointing to `AuditManifest`.
    pub manifest_key: String,
    /// Optional prior CLI session ID to resume.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub prior_session_id: String,
}

/// Input payload for `plan_review`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanReviewInput {
    /// Review identifier.
    pub review_id: String,
    /// Audit identifier.
    pub audit_id: String,
    /// Audited revision number.
    pub revision: i32,
    /// Full or delta audit mode.
    pub mode: ReviewAuditMode,
    /// Base revision number for delta audits.
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub base_revision: i32,
    /// RustFS key pointing to `AuditManifest`.
    pub manifest_key: String,
}

/// Input payload for `review_general`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GeneralReviewInput {
    /// Review identifier.
    pub review_id: String,
    /// Audit identifier.
    pub audit_id: String,
    /// Audited revision number.
    pub revision: i32,
    /// Full or delta audit mode.
    pub mode: ReviewAuditMode,
    /// Base revision number for delta audits.
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub base_revision: i32,
    /// RustFS key pointing to `AuditManifest`.
    pub manifest_key: String,
    /// Optional prior CLI session ID to resume.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub prior_session_id: String,
}

/// Input payload for each typed specialist activity on `agy`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpecialistReviewInput {
    /// Review identifier.
    pub review_id: String,
    /// Audit identifier.
    pub audit_id: String,
    /// Audited revision number.
    pub revision: i32,
    /// Full or delta audit mode.
    pub mode: ReviewAuditMode,
    /// Base revision number for delta audits.
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub base_revision: i32,
    /// RustFS key pointing to `AuditManifest`.
    pub manifest_key: String,
    /// Planner focus bullets for this lens.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub focus_bullets: Vec<String>,
    /// Assigned diff bundle IDs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub target_bundles: Vec<String>,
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
    /// Review identifier.
    pub review_id: String,
    /// Audit identifier.
    pub audit_id: String,
    /// Audited revision number.
    pub revision: i32,
    /// Full or delta audit mode.
    pub mode: ReviewAuditMode,
    /// Base revision number for delta audits.
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub base_revision: i32,
    /// RustFS key pointing to `AuditManifest`.
    pub manifest_key: String,
    /// Step output blobs produced in this workflow run.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub step_outputs: Vec<StepOutputRef>,
    /// Existing persisted findings snapshot key when retrying one step.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub existing_findings_key: Option<String>,
    /// First finding ID assigned to new findings in `step_outputs`.
    pub next_local_id: i64,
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
    /// Optional RustFS prompt archive key.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub prompt_key: String,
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

/// Outcome returned by `codex_review`, `review_general`, and each specialist activity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum StepOutcome {
    /// Step succeeded and uploaded `StepFindingsOutput` to RustFS.
    Succeeded {
        /// Executed step.
        step: ReviewStep,
        /// RustFS key for `StepFindingsOutput`.
        output_key: String,
        /// Number of findings emitted by this step.
        finding_count: usize,
        /// RustFS key for compressed `PromptArchive`.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        prompt_key: String,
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
    /// Step hit a terminal error while preserving session and prompt archive key.
    Failed {
        /// Executed step.
        step: ReviewStep,
        /// Redacted error summary.
        error: String,
        /// RustFS key for compressed `PromptArchive`, if uploaded.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        prompt_key: String,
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

/// Outcome returned by `synthesize_findings`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum SynthesisOutcome {
    /// Synthesizer succeeded and uploaded sanitized `SynthesizerOutput`.
    Succeeded {
        /// RustFS key for sanitized `SynthesizerOutput`.
        output_key: String,
        /// RustFS key for compressed `PromptArchive`.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        prompt_key: String,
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
        /// RustFS key for compressed `PromptArchive`, if uploaded.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        prompt_key: String,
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

/// Live deterministic snapshot exposed by `ReviewWorkflow`'s Temporal `#[query]`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditProgressSnapshot {
    /// Current workflow audit status.
    pub status: ReviewAuditStatus,
    /// Current run states tracked in workflow memory.
    #[serde(default)]
    pub runs: Vec<ReviewAuditRun>,
}
