//! Multi-agent review audit graph, run state, synthesis, and triage DTOs.

use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::finding::{ReviewFinding, ReviewFindingLikelihood, ReviewFindingTriageStatus};
use crate::is_zero_i32;

/// Default model identifier used across planner, reviewer, and synthesizer steps.
pub const DEFAULT_REVIEW_MODEL: &str = "gemini-4-neon-high";
/// Default reasoning effort level used across planner, reviewer, and synthesizer steps.
pub const DEFAULT_REASONING_EFFORT: &str = "high";

fn default_review_model() -> String {
    DEFAULT_REVIEW_MODEL.to_string()
}

fn default_reasoning_effort() -> String {
    DEFAULT_REASONING_EFFORT.to_string()
}

/// Configurable model and reasoning-effort parameters for an audit pass.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewModelConfig {
    /// Model used for Stage 1 specialist planning.
    #[serde(default = "default_review_model")]
    pub planner_model: String,
    /// Model used for general and specialist review steps.
    #[serde(default = "default_review_model")]
    pub reviewer_model: String,
    /// Model used for Stage 2 finding synthesis.
    #[serde(default = "default_review_model")]
    pub synthesizer_model: String,
    /// Reasoning effort label recorded on audit runs.
    #[serde(default = "default_reasoning_effort")]
    pub reasoning_effort: String,
}

impl Default for ReviewModelConfig {
    fn default() -> Self {
        Self {
            planner_model: default_review_model(),
            reviewer_model: default_review_model(),
            synthesizer_model: default_review_model(),
            reasoning_effort: default_reasoning_effort(),
        }
    }
}

impl ReviewModelConfig {
    /// Returns the configured model identifier for `step`, falling back to `DEFAULT_REVIEW_MODEL`.
    pub fn model_for(&self, step: ReviewStep) -> &str {
        let raw = match step {
            ReviewStep::Planner => self.planner_model.trim(),
            ReviewStep::Synthesizer => self.synthesizer_model.trim(),
            ReviewStep::General
            | ReviewStep::CorrectnessSecurity
            | ReviewStep::StandardsSimplification
            | ReviewStep::TestsVerification
            | ReviewStep::PerformanceSystems
            | ReviewStep::InfraOps => self.reviewer_model.trim(),
        };
        if raw.is_empty() {
            DEFAULT_REVIEW_MODEL
        } else {
            raw
        }
    }

    /// Returns the configured reasoning effort label, falling back to `DEFAULT_REASONING_EFFORT`.
    pub fn effort(&self) -> &str {
        let raw = self.reasoning_effort.trim();
        if raw.is_empty() {
            DEFAULT_REASONING_EFFORT
        } else {
            raw
        }
    }
}

/// Fixed catalog of specialist review lenses executed on reviewer workers.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum SpecialistLens {
    /// Logic bugs, concurrency races, security, and soundness.
    CorrectnessSecurity,
    /// Idioms, dead code, simplification, and skill compliance.
    StandardsSimplification,
    /// Test coverage, dead tests, edge cases, and doc accuracy.
    TestsVerification,
    /// Hot paths, allocations, locking, and SQL query plans.
    PerformanceSystems,
    /// Kubernetes manifests, CI workflows, Dockerfiles, and alerts.
    InfraOps,
}

impl_str_enum!(SpecialistLens, "specialist lens", {
    CorrectnessSecurity => "correctness-security",
    StandardsSimplification => "standards-simplification",
    TestsVerification => "tests-verification",
    PerformanceSystems => "performance-systems",
    InfraOps => "infra-ops",
});

impl SpecialistLens {
    /// All fixed specialist lenses in canonical display order.
    pub const ALL: [Self; 5] = [
        Self::CorrectnessSecurity,
        Self::StandardsSimplification,
        Self::TestsVerification,
        Self::PerformanceSystems,
        Self::InfraOps,
    ];

    /// Converts this specialist lens to its deterministic `ReviewStep`.
    pub const fn to_step(self) -> ReviewStep {
        match self {
            Self::CorrectnessSecurity => ReviewStep::CorrectnessSecurity,
            Self::StandardsSimplification => ReviewStep::StandardsSimplification,
            Self::TestsVerification => ReviewStep::TestsVerification,
            Self::PerformanceSystems => ReviewStep::PerformanceSystems,
            Self::InfraOps => ReviewStep::InfraOps,
        }
    }

    /// Parses a specialist lens slug.
    pub fn parse_key(raw: &str) -> Option<Self> {
        let clean = raw.trim().to_ascii_lowercase();
        match clean.as_str() {
            "correctness-security" | "correctness_security" => Some(Self::CorrectnessSecurity),
            "standards-simplification" | "standards_simplification" => {
                Some(Self::StandardsSimplification)
            }
            "tests-verification" | "tests_verification" => Some(Self::TestsVerification),
            "performance-systems" | "performance_systems" => Some(Self::PerformanceSystems),
            "infra-ops" | "infra_ops" => Some(Self::InfraOps),
            _ => None,
        }
    }
}

/// Deterministic execution step inside `AuditPassWorkflow`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewStep {
    /// Stage 1 planner selecting specialist lenses.
    Planner,
    /// Tiny-diff or fallback general review.
    General,
    /// Correctness and security specialist.
    CorrectnessSecurity,
    /// Standards and simplification specialist.
    StandardsSimplification,
    /// Tests and verification specialist.
    TestsVerification,
    /// Performance and systems specialist.
    PerformanceSystems,
    /// Infrastructure and operations specialist.
    InfraOps,
    /// Stage 2 deduplication and dismissal synthesis.
    Synthesizer,
}

impl ReviewStep {
    /// Returns the canonical graph node key used in DTOs, UI, and URLs.
    pub const fn node_key(self) -> &'static str {
        match self {
            Self::Planner => "planner",
            Self::General => "general",
            Self::CorrectnessSecurity => "correctness-security",
            Self::StandardsSimplification => "standards-simplification",
            Self::TestsVerification => "tests-verification",
            Self::PerformanceSystems => "performance-systems",
            Self::InfraOps => "infra-ops",
            Self::Synthesizer => "synthesizer",
        }
    }

    /// Returns the graph node role for this step.
    pub const fn node_kind(self) -> ReviewAuditNodeKind {
        match self {
            Self::Planner => ReviewAuditNodeKind::Planner,
            Self::General => ReviewAuditNodeKind::Reviewer,
            Self::CorrectnessSecurity
            | Self::StandardsSimplification
            | Self::TestsVerification
            | Self::PerformanceSystems
            | Self::InfraOps => ReviewAuditNodeKind::Specialist,
            Self::Synthesizer => ReviewAuditNodeKind::Synthesizer,
        }
    }

    /// Returns the owning worker role slug for audit run metadata.
    pub const fn reviewer(self) -> &'static str {
        "reviewer"
    }

    /// Returns the human-readable display label for this step.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Planner => "Planner",
            Self::General => "General Review",
            Self::CorrectnessSecurity => "Correctness & Security",
            Self::StandardsSimplification => "Standards & Simplification",
            Self::TestsVerification => "Tests & Verification",
            Self::PerformanceSystems => "Performance & Systems",
            Self::InfraOps => "Infra & Ops",
            Self::Synthesizer => "Synthesizer",
        }
    }

    /// Returns the default model configured for this step.
    pub const fn model(self) -> &'static str {
        DEFAULT_REVIEW_MODEL
    }

    /// Returns the default reasoning effort level for this step.
    pub const fn reasoning_effort(self) -> &'static str {
        DEFAULT_REASONING_EFFORT
    }

    /// Returns the specialist lens when this step is a specialist reviewer.
    pub const fn lens(self) -> Option<SpecialistLens> {
        match self {
            Self::CorrectnessSecurity => Some(SpecialistLens::CorrectnessSecurity),
            Self::StandardsSimplification => Some(SpecialistLens::StandardsSimplification),
            Self::TestsVerification => Some(SpecialistLens::TestsVerification),
            Self::PerformanceSystems => Some(SpecialistLens::PerformanceSystems),
            Self::InfraOps => Some(SpecialistLens::InfraOps),
            Self::Planner | Self::General | Self::Synthesizer => None,
        }
    }
}

/// Audit coverage mode.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewAuditMode {
    /// Full branch diff audit.
    #[default]
    Full,
    /// Delta audit between two revisions.
    Delta,
}

impl_str_enum!(ReviewAuditMode, "audit mode", {
    Full => "full",
    Delta => "delta",
});

/// Multi-agent review audit lifecycle state.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewAuditStatus {
    /// Audit created and waiting to run.
    #[default]
    Queued,
    /// Audit nodes are executing.
    Reviewing,
    /// Pass 1 finished and awaits main-agent triage.
    AwaitingTriage,
    /// Triage finished and awaits human fix selection.
    AwaitingHuman,
    /// Human approved a subset of fixes.
    FixesApproved,
    /// Audit closed after completion or all fixes verified.
    Completed,
    /// Audit failed terminally.
    Failed,
    /// Audit was cancelled.
    Cancelled,
}

impl_str_enum!(ReviewAuditStatus, "audit status", {
    Queued => "queued",
    Reviewing => "reviewing",
    AwaitingTriage => "awaiting_triage",
    AwaitingHuman => "awaiting_human",
    FixesApproved => "fixes_approved",
    Completed => "completed",
    Failed => "failed",
    Cancelled => "cancelled",
});

impl ReviewAuditStatus {
    /// Returns true when no further state transitions are permitted.
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }
}

/// Per-node execution status inside an audit graph.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewAuditRunStatus {
    /// Node is queued to execute.
    #[default]
    Queued,
    /// Node is currently executing.
    Running,
    /// Node completed successfully.
    Completed,
    /// Node failed.
    Failed,
    /// Node was cancelled.
    Cancelled,
    /// Node was skipped by the gate or planner.
    Skipped,
}

impl_str_enum!(ReviewAuditRunStatus, "audit run status", {
    Queued => "queued",
    Running => "running",
    Completed => "completed",
    Failed => "failed",
    Cancelled => "cancelled",
    Skipped => "skipped",
});

impl ReviewAuditRunStatus {
    /// Returns true when the node run has reached a final state.
    pub const fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Completed | Self::Failed | Self::Cancelled | Self::Skipped
        )
    }
}

/// Node role inside the Review Graph execution DAG.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewAuditNodeKind {
    /// LLM lens planner.
    Planner,
    /// Full-diff independent reviewer.
    #[default]
    Reviewer,
    /// Specialist lens reviewer.
    Specialist,
    /// Stage 2 deduplication and synthesis node.
    Synthesizer,
}

impl_str_enum!(ReviewAuditNodeKind, "audit node kind", {
    Planner => "planner",
    Reviewer => "reviewer",
    Specialist => "specialist",
    Synthesizer => "synthesizer",
});

/// Compact audit progress summary attached to review list rows.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewAuditSummary {
    /// Audit identifier.
    pub audit_id: String,
    /// Revision number audited.
    pub revision: i32,
    /// Audit lifecycle status.
    pub status: ReviewAuditStatus,
    /// Total reviewer and specialist nodes.
    pub total_reviewers: i32,
    /// Completed reviewer and specialist nodes.
    pub done_reviewers: i32,
    /// Failed reviewer and specialist nodes.
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub failed_reviewers: i32,
    /// Total primary findings.
    pub total_findings: i32,
    /// Confirmed findings count.
    pub confirmed_count: i32,
    /// Dismissed findings count.
    pub dismissed_count: i32,
    /// Approved fixes count.
    pub approved_fix_count: i32,
    /// Fixed findings count.
    pub fixed_count: i32,
}

/// Directed edge inside a Review Graph execution DAG.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewAuditGraphEdge {
    /// Source node key.
    pub from_node: String,
    /// Target node key.
    pub to_node: String,
    /// Optional edge label.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub label: String,
    /// Optional edge style (`solid` or `dashed`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub style: String,
}

/// Top-level record for one multi-agent review audit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewAudit {
    /// Audit identifier.
    pub id: String,
    /// Review identifier.
    pub review_id: String,
    /// Audited revision number.
    pub revision: i32,
    /// Full or delta mode.
    pub mode: ReviewAuditMode,
    /// Base revision number for delta audits.
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub base_revision: i32,
    /// Temporal workflow identifier.
    pub workflow_id: String,
    /// Audit lifecycle status.
    pub status: ReviewAuditStatus,
    /// Triage summary Markdown.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub triage_summary_md: String,
    /// Terminal or partial error message.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub error_message: String,
    /// Directed graph edges.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub graph_edges: Vec<ReviewAuditGraphEdge>,
    /// Creation timestamp.
    pub created_at: DateTime<Utc>,
    /// Last update timestamp.
    pub updated_at: DateTime<Utc>,
}

/// Single node execution record inside an audit graph.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewAuditRun {
    /// Database row identifier.
    pub id: i64,
    /// Owning audit identifier.
    pub audit_id: String,
    /// Reviewer role slug.
    pub reviewer: String,
    /// Graph node key (for example `correctness-security`).
    pub node_key: String,
    /// Graph node role.
    pub node_kind: ReviewAuditNodeKind,
    /// Human-readable display label.
    pub label: String,
    /// Model identifier assigned to this node.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub model: String,
    /// Reasoning effort level assigned to this node.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reasoning_effort: String,
    /// Planner focus instructions Markdown.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub focus_md: String,
    /// Assigned review skill names.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assigned_skills: Vec<String>,
    /// Count of raw findings emitted by this node.
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub raw_finding_count: i32,
    /// Explanation when status is `skipped`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub skip_reason: String,
    /// Node execution status.
    pub status: ReviewAuditRunStatus,
    /// Latest heartbeat progress text.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub stage_message: String,
    /// CLI session identifier for resume.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub session_id: String,
    /// Reviewer summary Markdown.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub summary_md: String,
    /// Error text when failed.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub error_message: String,
    /// Node start timestamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<DateTime<Utc>>,
    /// Node finish timestamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<DateTime<Utc>>,
    /// Last update timestamp.
    pub updated_at: DateTime<Utc>,
}

impl ReviewAuditRun {
    /// Builds a queued run record with canonical metadata derived from `step` and `models`.
    pub fn queued(
        id: i64,
        audit_id: &str,
        step: ReviewStep,
        models: &ReviewModelConfig,
        now: DateTime<Utc>,
    ) -> Self {
        Self {
            id,
            audit_id: audit_id.to_string(),
            reviewer: step.reviewer().to_string(),
            node_key: step.node_key().to_string(),
            node_kind: step.node_kind(),
            label: step.label().to_string(),
            model: models.model_for(step).to_string(),
            reasoning_effort: models.effort().to_string(),
            focus_md: String::new(),
            assigned_skills: Vec::new(),
            raw_finding_count: 0,
            skip_reason: String::new(),
            status: ReviewAuditRunStatus::Queued,
            stage_message: "Queued".to_string(),
            session_id: String::new(),
            summary_md: String::new(),
            error_message: String::new(),
            started_at: None,
            finished_at: None,
            updated_at: now,
        }
    }
}

/// Complete audit detail response with runs and findings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewAuditDetailResponse {
    /// Audit metadata.
    pub audit: ReviewAudit,
    /// Per-node execution records.
    #[serde(default)]
    pub runs: Vec<ReviewAuditRun>,
    /// Findings recorded for this audit.
    #[serde(default)]
    pub findings: Vec<ReviewFinding>,
}

/// Per-finding verdict inside `submit_triage`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TriageDecisionInput {
    /// Finding identifier.
    pub finding_id: i64,
    /// Confirmed or dismissed verdict.
    pub triage_status: ReviewFindingTriageStatus,
    /// Optional likelihood override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub likelihood: Option<ReviewFindingLikelihood>,
    /// Optional canonical finding identifier when deduplicating.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duplicate_of_id: Option<i64>,
    /// Verification note with file and line evidence.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub main_agent_note: String,
}

/// Specialist lens chosen by the planner or deterministic fallback.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditPlanSelected {
    /// Specialist lens slug.
    pub lens: String,
    /// Planner focus bullets.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub focus_bullets: Vec<String>,
    /// Assigned review skill names.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assigned_skills: Vec<String>,
}

/// Specialist lens omitted by the planner or deterministic fallback.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditPlanSkipped {
    /// Specialist lens slug.
    pub lens: String,
    /// Short skip rationale.
    pub reason: String,
}

/// Validated execution plan produced for an audit pass.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditPlan {
    /// Concise plan summary.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub summary: String,
    /// Active specialist lenses.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub selected: Vec<AuditPlanSelected>,
    /// Omitted specialist lenses.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<AuditPlanSkipped>,
}

/// Duplicate finding cluster emitted by the synthesizer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SynthesizerCluster {
    /// Canonical surviving finding identifier.
    pub canonical_finding_id: i64,
    /// Duplicate finding identifiers merged into the canonical entry.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub duplicate_ids: Vec<i64>,
    /// Reviewer and specialist node keys that agreed on this root cause.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub found_by_nodes: Vec<String>,
}

/// Auto-dismissal entry emitted by the synthesizer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SynthesizerDismissal {
    /// Dismissed finding identifier.
    pub finding_id: i64,
    /// Short dismissal reason.
    pub reason: String,
}

/// Output produced by the Stage 2 synthesizer activity.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SynthesizerOutput {
    /// Synthesis summary Markdown.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub summary_md: String,
    /// Duplicate finding clusters.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub clusters: Vec<SynthesizerCluster>,
    /// Auto-dismissed noisy findings.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dismissals: Vec<SynthesizerDismissal>,
}

#[cfg(test)]
mod tests {
    use std::str::FromStr;

    use super::*;

    #[test]
    fn wire_enums_roundtrip_as_str_and_from_str() {
        for lens in SpecialistLens::ALL {
            assert_eq!(SpecialistLens::parse_key(lens.as_str()), Some(lens));
            assert_eq!(lens.to_step().node_key(), lens.as_str());
        }
        let models = ReviewModelConfig::default();
        assert_eq!(models.model_for(ReviewStep::Planner), DEFAULT_REVIEW_MODEL);
        assert_eq!(
            models.model_for(ReviewStep::CorrectnessSecurity),
            DEFAULT_REVIEW_MODEL
        );
        assert_eq!(
            models.model_for(ReviewStep::Synthesizer),
            DEFAULT_REVIEW_MODEL
        );
        assert_eq!(models.effort(), DEFAULT_REASONING_EFFORT);
        for st in [
            ReviewAuditStatus::Queued,
            ReviewAuditStatus::Reviewing,
            ReviewAuditStatus::AwaitingTriage,
            ReviewAuditStatus::AwaitingHuman,
            ReviewAuditStatus::FixesApproved,
            ReviewAuditStatus::Completed,
            ReviewAuditStatus::Failed,
            ReviewAuditStatus::Cancelled,
        ] {
            assert_eq!(ReviewAuditStatus::from_str(st.as_str()), Ok(st));
        }
        assert!(ReviewAuditStatus::Completed.is_terminal());
        assert!(!ReviewAuditStatus::Reviewing.is_terminal());
        assert!(ReviewAuditRunStatus::Skipped.is_terminal());
        assert!(!ReviewAuditRunStatus::Queued.is_terminal());
    }
}
