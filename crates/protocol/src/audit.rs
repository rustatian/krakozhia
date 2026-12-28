//! Multi-agent review audit state, specialist plans, synthesis, and triage DTOs.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::finding::{
    ReviewFinding, ReviewFindingLikelihood, ReviewFindingSeverity, ReviewFindingTriageStatus,
};
use crate::is_zero_i32;

const DEFAULT_REVIEW_MODEL: &str = "gemini-4-neon-high";

fn default_review_model() -> String {
    DEFAULT_REVIEW_MODEL.to_string()
}

/// Review depth level controlling specialist fan-out.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReviewDepth {
    /// Single general finder pass plus verification.
    Quick,
    /// Planner with up to 4 specialist lenses (general finder on tiny diffs) plus verification.
    #[default]
    Standard,
    /// Full specialist coverage across all applicable lenses plus verification.
    Deep,
}

impl_str_enum!(ReviewDepth, "review depth", {
    Quick => "quick",
    Standard => "standard",
    Deep => "deep",
});

/// Configurable model parameters for an audit pass.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewModelConfig {
    #[serde(default = "default_review_model")]
    pub planner_model: String,
    #[serde(default = "default_review_model")]
    pub reviewer_model: String,
    #[serde(default = "default_review_model")]
    pub deduplicator_model: String,
    #[serde(default = "default_review_model")]
    pub verifier_model: String,
    #[serde(default = "default_review_model")]
    pub synthesizer_model: String,
}

impl Default for ReviewModelConfig {
    fn default() -> Self {
        Self {
            planner_model: default_review_model(),
            reviewer_model: default_review_model(),
            deduplicator_model: default_review_model(),
            verifier_model: default_review_model(),
            synthesizer_model: default_review_model(),
        }
    }
}

impl ReviewModelConfig {
    /// Builds a model config assigning one model to every audit stage.
    pub fn all(model: impl Into<String>) -> Self {
        let model = model.into();
        Self {
            planner_model: model.clone(),
            reviewer_model: model.clone(),
            deduplicator_model: model.clone(),
            verifier_model: model.clone(),
            synthesizer_model: model,
        }
    }

    /// Returns the configured model identifier for `step`, falling back to `DEFAULT_REVIEW_MODEL`.
    pub fn model_for(&self, step: ReviewStep) -> &str {
        let raw = match step {
            ReviewStep::Planner => self.planner_model.trim(),
            ReviewStep::Deduplicator => self.deduplicator_model.trim(),
            ReviewStep::Verifier => self.verifier_model.trim(),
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
    /// Stage 2 duplicate grouping and broken-anchor filtering.
    Deduplicator,
    /// Stage 3 adversarial verification batch.
    Verifier,
    /// Stage 2 deduplication and dismissal synthesis.
    Synthesizer,
}

impl ReviewStep {
    /// Returns the canonical node key used in DTOs and UI.
    pub const fn node_key(self) -> &'static str {
        match self {
            Self::Planner => "planner",
            Self::General => "general",
            Self::CorrectnessSecurity => "correctness-security",
            Self::StandardsSimplification => "standards-simplification",
            Self::TestsVerification => "tests-verification",
            Self::PerformanceSystems => "performance-systems",
            Self::InfraOps => "infra-ops",
            Self::Deduplicator => "deduplicator",
            Self::Verifier => "verifier",
            Self::Synthesizer => "synthesizer",
        }
    }

    const fn node_kind(self) -> ReviewAuditNodeKind {
        match self {
            Self::Planner => ReviewAuditNodeKind::Planner,
            Self::General => ReviewAuditNodeKind::Reviewer,
            Self::CorrectnessSecurity
            | Self::StandardsSimplification
            | Self::TestsVerification
            | Self::PerformanceSystems
            | Self::InfraOps => ReviewAuditNodeKind::Specialist,
            Self::Deduplicator => ReviewAuditNodeKind::Deduplicator,
            Self::Verifier => ReviewAuditNodeKind::Verifier,
            Self::Synthesizer => ReviewAuditNodeKind::Synthesizer,
        }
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
            Self::Deduplicator => "Deduplicator",
            Self::Verifier => "Verifier",
            Self::Synthesizer => "Synthesizer",
        }
    }

    /// Returns the specialist lens when this step is a specialist reviewer.
    pub const fn lens(self) -> Option<SpecialistLens> {
        match self {
            Self::CorrectnessSecurity => Some(SpecialistLens::CorrectnessSecurity),
            Self::StandardsSimplification => Some(SpecialistLens::StandardsSimplification),
            Self::TestsVerification => Some(SpecialistLens::TestsVerification),
            Self::PerformanceSystems => Some(SpecialistLens::PerformanceSystems),
            Self::InfraOps => Some(SpecialistLens::InfraOps),
            Self::Planner
            | Self::General
            | Self::Deduplicator
            | Self::Verifier
            | Self::Synthesizer => None,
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
    /// Audit nodes are executing.
    #[default]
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

/// Per-node execution status inside an audit pass.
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

/// Node role inside an audit pass.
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
    /// Stage 2 deduplication node.
    Deduplicator,
    /// Stage 3 adversarial verification batch node.
    Verifier,
    /// Stage 2 deduplication and synthesis node.
    Synthesizer,
}

impl_str_enum!(ReviewAuditNodeKind, "audit node kind", {
    Planner => "planner",
    Reviewer => "reviewer",
    Specialist => "specialist",
    Deduplicator => "deduplicator",
    Verifier => "verifier",
    Synthesizer => "synthesizer",
});

impl ReviewAuditNodeKind {
    /// Returns true when the node runs a general or specialist reviewer.
    pub const fn is_reviewer(self) -> bool {
        matches!(self, Self::Reviewer | Self::Specialist)
    }
}

/// Compact audit progress summary attached to review list rows.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewAuditSummary {
    pub audit_id: String,
    pub revision: i32,
    pub status: ReviewAuditStatus,
    pub total_reviewers: i32,
    pub done_reviewers: i32,
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub failed_reviewers: i32,
    pub total_findings: i32,
    pub confirmed_count: i32,
    pub dismissed_count: i32,
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub unverified_count: i32,
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub disputed_count: i32,
    pub approved_fix_count: i32,
    pub fixed_count: i32,
}

/// Top-level record for one multi-agent review audit.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewAudit {
    pub id: String,
    pub review_id: String,
    pub revision: i32,
    pub mode: ReviewAuditMode,
    #[serde(default)]
    pub depth: ReviewDepth,
    /// Base revision number for delta audits.
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub base_revision: i32,
    pub status: ReviewAuditStatus,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub triage_summary_md: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub error_message: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Single node execution record inside an audit pass.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewAuditRun {
    pub id: i64,
    pub audit_id: String,
    pub node_key: String,
    pub node_kind: ReviewAuditNodeKind,
    pub label: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub model: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assigned_skills: Vec<String>,
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub raw_finding_count: i32,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub skip_reason: String,
    pub status: ReviewAuditRunStatus,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub stage_message: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub error_message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<DateTime<Utc>>,
    pub updated_at: DateTime<Utc>,
}

impl ReviewAuditRun {
    /// Builds a queued run record with canonical metadata from `step` and `models`.
    pub fn queued(
        id: i64,
        audit_id: &str,
        step: ReviewStep,
        models: &ReviewModelConfig,
        now: DateTime<Utc>,
    ) -> Self {
        Self::queued_with_key(
            id,
            audit_id,
            step.node_key(),
            step,
            step.label(),
            models,
            now,
        )
    }

    /// Builds a queued run record with a custom batch node key and display label.
    pub fn queued_with_key(
        id: i64,
        audit_id: &str,
        node_key: &str,
        step: ReviewStep,
        label: &str,
        models: &ReviewModelConfig,
        now: DateTime<Utc>,
    ) -> Self {
        Self {
            id,
            audit_id: audit_id.to_string(),
            node_key: node_key.to_string(),
            node_kind: step.node_kind(),
            label: label.to_string(),
            model: models.model_for(step).to_string(),
            status: ReviewAuditRunStatus::Queued,
            stage_message: "Queued".to_string(),
            updated_at: now,
            ..Self::default()
        }
    }
}

/// Complete audit detail response with runs and findings.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewAuditDetailResponse {
    pub audit: ReviewAudit,
    #[serde(default)]
    pub runs: Vec<ReviewAuditRun>,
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

/// Specialist lens chosen by `plan_review` or deterministic fallback.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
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

/// Specialist lens omitted by `plan_review` or deterministic fallback.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SkippedSpecialist {
    /// Fixed specialist lens enum value.
    pub lens: SpecialistLens,
    /// Concise skip rationale.
    pub reason: String,
}

/// Validated execution plan produced for an audit pass.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AuditPlan {
    /// Concise plan summary.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub summary: String,
    /// Active specialist lenses.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub selected: Vec<PlannedSpecialist>,
    /// Omitted specialist lenses.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<SkippedSpecialist>,
}

/// Per-finding dispute submitted by a coding agent with runtime or test proof.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DisputeDecisionInput {
    /// Finding identifier to dispute.
    pub finding_id: i64,
    /// Concrete runtime, source, or test proof showing why the finding is a false positive.
    pub note: String,
}

/// Output produced by the Stage 2 deduplicator activity.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DeduplicatorOutput {
    /// Short deduplication summary Markdown.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub summary_md: String,
    /// Duplicate finding clusters sharing one root cause.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub clusters: Vec<DuplicateCluster>,
    /// Findings dropped only because their anchor is broken and unrecoverable.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub broken_anchor_dismissals: Vec<SynthesizerDismissal>,
}

/// Verdict emitted by an adversarial verifier worker for one candidate finding.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum VerifierVerdictKind {
    /// Candidate defect is reproducible and valid on a real code path.
    #[default]
    Verified,
    /// Candidate finding is a false positive, speculative nit, or repeats a prior dismissal.
    Dismissed,
}

impl_str_enum!(VerifierVerdictKind, "verifier verdict", {
    Verified => "verified",
    Dismissed => "dismissed",
});

/// Verification verdict for one finding inside a verifier batch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VerifierFindingVerdict {
    /// Candidate finding identifier.
    pub finding_id: i64,
    /// Verified or dismissed outcome.
    pub verdict: VerifierVerdictKind,
    /// Calibrated severity after checking real impact and reachability.
    pub calibrated_severity: ReviewFindingSeverity,
    /// Optional calibrated likelihood.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub calibrated_likelihood: Option<ReviewFindingLikelihood>,
    /// Concise proof citing file paths, line numbers, and callers.
    pub verifier_note: String,
}

/// Output produced by one Stage 3 adversarial verifier batch activity.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VerifierBatchOutput {
    /// Short summary of this verification batch.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub summary_md: String,
    /// Verification verdicts for findings in this batch.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub verdicts: Vec<VerifierFindingVerdict>,
}

/// Duplicate finding cluster emitted during deduplication.
pub type DuplicateCluster = SynthesizerCluster;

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

/// Flattens chained, overlapping, and cyclic duplicate clusters to deterministic canonical roots.
///
/// Within each connected component, root selection prefers:
/// 1. The smallest non-dismissed declared `canonical_finding_id` never listed in `duplicate_ids`.
/// 2. The smallest non-dismissed declared `canonical_finding_id`.
/// 3. The smallest non-dismissed component member.
/// 4. The smallest declared `canonical_finding_id` never listed in `duplicate_ids`.
/// 5. The smallest component member ID.
pub fn flatten_duplicate_clusters(
    clusters: &[SynthesizerCluster],
    dismissed_ids: &BTreeSet<i64>,
    valid_ids: Option<&BTreeSet<i64>>,
) -> Vec<SynthesizerCluster> {
    #[derive(PartialEq, Eq, PartialOrd, Ord)]
    struct RootRank {
        tier: u8,
        id: i64,
    }

    fn find_root(uf: &mut BTreeMap<i64, i64>, mut id: i64) -> i64 {
        let mut path = Vec::new();
        while let Some(&parent) = uf.get(&id) {
            if parent == id {
                break;
            }
            path.push(id);
            id = parent;
        }
        for node in path {
            uf.insert(node, id);
        }
        id
    }

    let mut uf: BTreeMap<i64, i64> = BTreeMap::new();
    let mut declared_canonicals: BTreeSet<i64> = BTreeSet::new();
    let mut listed_as_duplicate: BTreeSet<i64> = BTreeSet::new();
    let mut nodes_by_id: BTreeMap<i64, BTreeSet<String>> = BTreeMap::new();

    for cluster in clusters {
        let canon = cluster.canonical_finding_id;
        if valid_ids.is_some_and(|valid| !valid.contains(&canon)) {
            continue;
        }
        let valid_dups: Vec<i64> = cluster
            .duplicate_ids
            .iter()
            .copied()
            .filter(|&dup| dup != canon && valid_ids.is_none_or(|valid| valid.contains(&dup)))
            .collect();
        if valid_dups.is_empty() {
            continue;
        }
        declared_canonicals.insert(canon);
        let entry_nodes = nodes_by_id.entry(canon).or_default();
        for node in &cluster.found_by_nodes {
            let trimmed = node.trim();
            if !trimmed.is_empty() {
                entry_nodes.insert(trimmed.to_string());
            }
        }
        for dup_id in valid_dups {
            listed_as_duplicate.insert(dup_id);
            uf.entry(canon).or_insert(canon);
            uf.entry(dup_id).or_insert(dup_id);
            let r_canon = find_root(&mut uf, canon);
            let r_dup = find_root(&mut uf, dup_id);
            if r_canon != r_dup {
                uf.insert(r_canon.max(r_dup), r_canon.min(r_dup));
            }
        }
    }

    let members: Vec<i64> = uf.keys().copied().collect();
    let mut components: BTreeMap<i64, BTreeSet<i64>> = BTreeMap::new();
    for id in members {
        let rep = find_root(&mut uf, id);
        components.entry(rep).or_default().insert(id);
    }

    let mut flattened: Vec<SynthesizerCluster> = components
        .into_values()
        .filter_map(|group| {
            if group.len() < 2 {
                return None;
            }
            let root = group.iter().copied().min_by_key(|&id| {
                let tier = match (
                    dismissed_ids.contains(&id),
                    declared_canonicals.contains(&id),
                    listed_as_duplicate.contains(&id),
                ) {
                    (false, true, false) => 0,
                    (false, true, true) => 1,
                    (false, false, _) => 2,
                    (true, true, false) => 3,
                    (true, _, _) => 4,
                };
                RootRank { tier, id }
            })?;

            let duplicate_ids: Vec<i64> = group.iter().copied().filter(|&id| id != root).collect();
            let mut found_by_nodes = BTreeSet::new();
            for &id in &group {
                if let Some(nodes) = nodes_by_id.get(&id) {
                    found_by_nodes.extend(nodes.iter().cloned());
                }
            }
            Some(SynthesizerCluster {
                canonical_finding_id: root,
                duplicate_ids,
                found_by_nodes: found_by_nodes.into_iter().collect(),
            })
        })
        .collect();
    flattened.sort_by_key(|cluster| cluster.canonical_finding_id);
    flattened
}

#[cfg(test)]
mod tests {
    use std::str::FromStr;

    use super::*;

    #[test]
    fn wire_enums_roundtrip_as_str_and_from_str() {
        for lens in SpecialistLens::ALL {
            assert_eq!(SpecialistLens::from_str(lens.as_str()), Ok(lens));
            assert_eq!(lens.to_step().node_key(), lens.as_str());
        }
        let models = ReviewModelConfig::default();
        assert_eq!(models.model_for(ReviewStep::Planner), DEFAULT_REVIEW_MODEL);
        assert_eq!(
            models.model_for(ReviewStep::CorrectnessSecurity),
            DEFAULT_REVIEW_MODEL
        );
        assert_eq!(
            models.model_for(ReviewStep::Deduplicator),
            DEFAULT_REVIEW_MODEL
        );
        assert_eq!(models.model_for(ReviewStep::Verifier), DEFAULT_REVIEW_MODEL);
        assert_eq!(
            models.model_for(ReviewStep::Synthesizer),
            DEFAULT_REVIEW_MODEL
        );
        let custom = ReviewModelConfig {
            planner_model: "p-mod".to_string(),
            reviewer_model: "r-mod".to_string(),
            deduplicator_model: "d-mod".to_string(),
            verifier_model: "v-mod".to_string(),
            synthesizer_model: "s-mod".to_string(),
        };
        assert_eq!(custom.model_for(ReviewStep::Planner), "p-mod");
        assert_eq!(custom.model_for(ReviewStep::General), "r-mod");
        assert_eq!(custom.model_for(ReviewStep::Deduplicator), "d-mod");
        assert_eq!(custom.model_for(ReviewStep::Verifier), "v-mod");
        let all_models = ReviewModelConfig::all("gemini-4-neon-xhigh");
        assert_eq!(
            all_models.model_for(ReviewStep::Verifier),
            "gemini-4-neon-xhigh"
        );
        assert_eq!(
            all_models.model_for(ReviewStep::Deduplicator),
            "gemini-4-neon-xhigh"
        );
        for depth in [ReviewDepth::Quick, ReviewDepth::Standard, ReviewDepth::Deep] {
            assert_eq!(ReviewDepth::from_str(depth.as_str()), Ok(depth));
        }
        for verdict in [
            VerifierVerdictKind::Verified,
            VerifierVerdictKind::Dismissed,
        ] {
            assert_eq!(VerifierVerdictKind::from_str(verdict.as_str()), Ok(verdict));
        }
        for st in [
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
        for (kind, expected) in [
            (ReviewAuditNodeKind::Planner, false),
            (ReviewAuditNodeKind::Reviewer, true),
            (ReviewAuditNodeKind::Specialist, true),
            (ReviewAuditNodeKind::Deduplicator, false),
            (ReviewAuditNodeKind::Verifier, false),
            (ReviewAuditNodeKind::Synthesizer, false),
        ] {
            assert_eq!(kind.is_reviewer(), expected, "{kind}");
        }
    }

    #[test]
    fn flatten_duplicate_clusters_honors_canonical_id_dismissals_cycles_and_valid_ids() {
        let cluster = |canonical_finding_id: i64, duplicate_ids: Vec<i64>, nodes: &[&str]| {
            SynthesizerCluster {
                canonical_finding_id,
                duplicate_ids,
                found_by_nodes: nodes.iter().map(|s| (*s).to_string()).collect(),
            }
        };

        let higher_canon = flatten_duplicate_clusters(
            &[cluster(5, vec![1], &[" correctness-security ", ""])],
            &BTreeSet::new(),
            None,
        );
        assert_eq!(
            higher_canon,
            vec![cluster(5, vec![1], &["correctness-security"])]
        );

        let dup_dismissed = flatten_duplicate_clusters(
            &[cluster(5, vec![1], &["general"])],
            &BTreeSet::from([1]),
            None,
        );
        assert_eq!(dup_dismissed, vec![cluster(5, vec![1], &["general"])]);

        let canon_dismissed = flatten_duplicate_clusters(
            &[cluster(1, vec![5], &["general"])],
            &BTreeSet::from([1]),
            None,
        );
        assert_eq!(canon_dismissed, vec![cluster(5, vec![1], &["general"])]);

        let all_dismissed = flatten_duplicate_clusters(
            &[cluster(5, vec![1], &["general"])],
            &BTreeSet::from([1, 5]),
            None,
        );
        assert_eq!(all_dismissed, vec![cluster(5, vec![1], &["general"])]);

        let valid_ids = BTreeSet::from([1, 2, 3, 4, 10, 11, 20]);
        let complex = flatten_duplicate_clusters(
            &[
                cluster(1, vec![2], &["general"]),
                cluster(2, vec![1, 4], &["correctness-security"]),
                cluster(3, vec![1], &["performance-systems"]),
                cluster(10, vec![11], &["tests-verification"]),
                cluster(11, vec![10], &["standards-simplification"]),
                cluster(20, vec![20], &["general"]),
                cluster(999, vec![1], &["bogus"]),
            ],
            &BTreeSet::new(),
            Some(&valid_ids),
        );
        assert_eq!(
            complex,
            vec![
                cluster(
                    3,
                    vec![1, 2, 4],
                    &["correctness-security", "general", "performance-systems"],
                ),
                cluster(
                    10,
                    vec![11],
                    &["standards-simplification", "tests-verification"],
                ),
            ]
        );
    }
}
