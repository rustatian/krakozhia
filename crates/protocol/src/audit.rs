//! Multi-agent review audit graph, run state, synthesis, and triage DTOs.

use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::error::ApiError;
use crate::finding::{
    ReviewFinding, ReviewFindingHumanDecision, ReviewFindingLikelihood, ReviewFindingTriageStatus,
};
use crate::is_zero_i32;

/// Fixed catalog of specialist review lenses executed on `agy` workers.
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

    /// Parses a lens slug or `agy:<lens>` node key.
    pub fn parse_key(raw: &str) -> Option<Self> {
        let clean = raw.trim().to_ascii_lowercase();
        let slug = clean.strip_prefix("agy:").unwrap_or(&clean);
        match slug {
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

/// Deterministic execution step inside `ReviewWorkflow`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewStep {
    /// Stage 1 planner selecting specialist lenses on `agy`.
    Planner,
    /// Full independent review on `codex`.
    Codex,
    /// Tiny-diff general review on `agy`.
    General,
    /// Correctness and security specialist on `agy`.
    CorrectnessSecurity,
    /// Standards and simplification specialist on `agy`.
    StandardsSimplification,
    /// Tests and verification specialist on `agy`.
    TestsVerification,
    /// Performance and systems specialist on `agy`.
    PerformanceSystems,
    /// Infrastructure and operations specialist on `agy`.
    InfraOps,
    /// Stage 2 deduplication and dismissal synthesis on `agy`.
    Synthesizer,
}

impl ReviewStep {
    /// Returns the canonical graph node key used in DTOs, UI, and URLs.
    pub const fn node_key(self) -> &'static str {
        match self {
            Self::Planner => "planner",
            Self::Codex => "codex:full",
            Self::General => "agy:general",
            Self::CorrectnessSecurity => "agy:correctness-security",
            Self::StandardsSimplification => "agy:standards-simplification",
            Self::TestsVerification => "agy:tests-verification",
            Self::PerformanceSystems => "agy:performance-systems",
            Self::InfraOps => "agy:infra-ops",
            Self::Synthesizer => "synthesizer",
        }
    }

    /// Parses a node key or snake_case step name into a `ReviewStep`.
    pub fn from_node_key(raw: &str) -> Result<Self, ApiError> {
        let clean = raw.trim().to_ascii_lowercase();
        match clean.as_str() {
            "planner" => Ok(Self::Planner),
            "codex:full" | "codex" => Ok(Self::Codex),
            "agy:general" | "agy" | "general" => Ok(Self::General),
            "synthesizer" => Ok(Self::Synthesizer),
            _ => SpecialistLens::parse_key(&clean)
                .map(SpecialistLens::to_step)
                .ok_or_else(|| {
                    ApiError::invalid_argument(format!("unknown review step \"{raw}\""))
                }),
        }
    }

    /// Returns the graph node role for this step.
    pub const fn node_kind(self) -> ReviewAuditNodeKind {
        match self {
            Self::Planner => ReviewAuditNodeKind::Planner,
            Self::Codex | Self::General => ReviewAuditNodeKind::Reviewer,
            Self::CorrectnessSecurity
            | Self::StandardsSimplification
            | Self::TestsVerification
            | Self::PerformanceSystems
            | Self::InfraOps => ReviewAuditNodeKind::Specialist,
            Self::Synthesizer => ReviewAuditNodeKind::Synthesizer,
        }
    }

    /// Returns the owning reviewer backend slug (`codex` or `agy`).
    pub const fn reviewer(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Planner
            | Self::General
            | Self::CorrectnessSecurity
            | Self::StandardsSimplification
            | Self::TestsVerification
            | Self::PerformanceSystems
            | Self::InfraOps
            | Self::Synthesizer => "agy",
        }
    }

    /// Returns the human-readable display label for this step.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Planner => "Planner",
            Self::Codex => "Codex Full",
            Self::General => "Agy General",
            Self::CorrectnessSecurity => "Correctness & Security",
            Self::StandardsSimplification => "Standards & Simplification",
            Self::TestsVerification => "Tests & Verification",
            Self::PerformanceSystems => "Performance & Systems",
            Self::InfraOps => "Infra & Ops",
            Self::Synthesizer => "Synthesizer",
        }
    }

    /// Returns the fixed model configured for this step.
    pub const fn model(self) -> &'static str {
        match self {
            Self::Planner => "gemini-4-neon-high",
            Self::Codex => "gpt-6.3-astra",
            Self::General
            | Self::CorrectnessSecurity
            | Self::StandardsSimplification
            | Self::TestsVerification
            | Self::PerformanceSystems
            | Self::InfraOps => "gemini-helium-xhigh",
            Self::Synthesizer => "gemini-helium-medium",
        }
    }

    /// Returns the fixed reasoning effort level for this step.
    pub const fn reasoning_effort(self) -> &'static str {
        match self {
            Self::Planner => "high",
            Self::Codex => "ultra",
            Self::General
            | Self::CorrectnessSecurity
            | Self::StandardsSimplification
            | Self::TestsVerification
            | Self::PerformanceSystems
            | Self::InfraOps => "xhigh",
            Self::Synthesizer => "medium",
        }
    }

    /// Returns the prompt history phase for this step.
    pub const fn prompt_phase(self) -> ReviewAuditPromptPhase {
        match self {
            Self::Planner => ReviewAuditPromptPhase::Planner,
            Self::Synthesizer => ReviewAuditPromptPhase::Synthesizer,
            Self::Codex
            | Self::General
            | Self::CorrectnessSecurity
            | Self::StandardsSimplification
            | Self::TestsVerification
            | Self::PerformanceSystems
            | Self::InfraOps => ReviewAuditPromptPhase::Pass1,
        }
    }

    /// Returns true when this step may be manually retried after failure.
    pub const fn is_retryable(self) -> bool {
        !matches!(self, Self::Planner)
    }

    /// Returns the specialist lens when this step is a specialist reviewer.
    pub const fn lens(self) -> Option<SpecialistLens> {
        match self {
            Self::CorrectnessSecurity => Some(SpecialistLens::CorrectnessSecurity),
            Self::StandardsSimplification => Some(SpecialistLens::StandardsSimplification),
            Self::TestsVerification => Some(SpecialistLens::TestsVerification),
            Self::PerformanceSystems => Some(SpecialistLens::PerformanceSystems),
            Self::InfraOps => Some(SpecialistLens::InfraOps),
            Self::Planner | Self::Codex | Self::General | Self::Synthesizer => None,
        }
    }

    /// Returns true when this step produces raw findings during Pass 1.
    pub const fn is_finding_producer(self) -> bool {
        matches!(
            self.node_kind(),
            ReviewAuditNodeKind::Reviewer | ReviewAuditNodeKind::Specialist
        )
    }
}

/// Configured reviewer scope persisted per audit for deterministic retries.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewerScope {
    /// Run both `agy` and `codex` reviewer pipelines.
    #[default]
    Both,
    /// Run only `agy` planner, specialists or general reviewer, and synthesizer.
    AgyOnly,
    /// Run only `codex:full` without planner or synthesizer.
    CodexOnly,
}

impl_str_enum!(ReviewerScope, "reviewer scope", {
    Both => "both",
    AgyOnly => "agy_only",
    CodexOnly => "codex_only",
});

impl ReviewerScope {
    /// Returns true when the `agy` reviewer pipeline is enabled.
    pub const fn includes_agy(self) -> bool {
        matches!(self, Self::Both | Self::AgyOnly)
    }

    /// Returns true when the `codex` reviewer pipeline is enabled.
    pub const fn includes_codex(self) -> bool {
        matches!(self, Self::Both | Self::CodexOnly)
    }

    /// Parses a requested reviewer slug list into a canonical `ReviewerScope`.
    pub fn from_reviewers(raw: &[String]) -> Result<Self, ApiError> {
        if raw.is_empty() {
            return Ok(Self::Both);
        }
        let mut agy = false;
        let mut codex = false;
        for item in raw {
            match item.trim().to_ascii_lowercase().as_str() {
                "agy" => agy = true,
                "codex" => codex = true,
                other => {
                    return Err(ApiError::invalid_argument(format!(
                        "unsupported reviewer \"{other}\""
                    )));
                }
            }
        }
        match (agy, codex) {
            (true, true) => Ok(Self::Both),
            (true, false) => Ok(Self::AgyOnly),
            (false, true) => Ok(Self::CodexOnly),
            (false, false) => Err(ApiError::invalid_argument(
                "at least one reviewer must be enabled",
            )),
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
    /// Deterministic Stage 0 diff gate.
    Gate,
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
    Gate => "gate",
    Planner => "planner",
    Reviewer => "reviewer",
    Specialist => "specialist",
    Synthesizer => "synthesizer",
});

/// Prompt history phase for an audit node attempt.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewAuditPromptPhase {
    /// Pass 1 reviewer or specialist prompt.
    #[default]
    Pass1,
    /// Planner prompt.
    Planner,
    /// Synthesizer prompt.
    Synthesizer,
}

impl_str_enum!(ReviewAuditPromptPhase, "prompt phase", {
    Pass1 => "pass1",
    Planner => "planner",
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
    /// Enabled reviewer scope persisted for retries.
    #[serde(default)]
    pub reviewer_scope: ReviewerScope,
    /// Temporal workflow identifier.
    pub workflow_id: String,
    /// Temporal workflow run identifier.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub workflow_run_id: String,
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
    /// Reviewer queue target slug (`agy` or `codex`).
    pub reviewer: String,
    /// Graph node key (for example `agy:correctness-security`).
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
    /// Assigned diff bundle identifiers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub target_bundles: Vec<String>,
    /// Assigned DB skill names.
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
    /// True when at least one prompt history record exists.
    #[serde(default)]
    pub has_prompt: bool,
    /// Node start timestamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<DateTime<Utc>>,
    /// Node finish timestamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<DateTime<Utc>>,
    /// Last update timestamp.
    pub updated_at: DateTime<Utc>,
}

/// Complete audit detail response with runs, findings, and Temporal URL.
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
    /// Optional Temporal Web UI link.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub workflow_url: String,
}

/// Best-effort in-memory progress update sent by workers to `POST .../progress`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunProgressUpdate {
    /// Human-readable stage description.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub stage_message: String,
    /// Active CLI session ID, if known.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub session_id: String,
    /// Optional RustFS prompt archive key for this attempt.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub prompt_key: String,
    /// 1-based Temporal activity attempt number.
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub attempt: i32,
}

/// Context item injected into a reviewer prompt snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InjectedContextItem {
    /// Context item name.
    pub name: String,
    /// Context item kind.
    pub kind: String,
    /// Optional short description.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// Materialized Markdown content.
    pub content_md: String,
}

/// Immutable prompt history row recorded for one audit node attempt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditPromptRecord {
    /// Database row identifier.
    pub id: i64,
    /// Owning audit identifier.
    pub audit_id: String,
    /// Graph node key.
    pub node_key: String,
    /// Per-phase attempt number.
    pub attempt: i32,
    /// Prompt phase.
    pub phase: ReviewAuditPromptPhase,
    /// Rendered prompt Markdown.
    pub prompt_md: String,
    /// Injected context items.
    #[serde(default)]
    pub injected_context: Vec<InjectedContextItem>,
    /// Creation timestamp.
    pub created_at: DateTime<Utc>,
}

/// MCP input for `get_review_findings`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GetReviewFindingsRequest {
    /// Review identifier.
    pub review_id: String,
    /// Optional revision filter (`0` returns latest audit).
    #[serde(default)]
    pub revision: i32,
    /// Optional explicit audit identifier.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub audit_id: String,
}

/// Request payload for `POST /api/v1/reviews/{id}/audits`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartAuditRequest {
    /// Optional revision number (`0` uses current revision).
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub revision: i32,
    /// Full or delta audit mode.
    #[serde(default)]
    pub mode: ReviewAuditMode,
    /// Base revision number for delta audits.
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub base_revision: i32,
    /// Optional subset of reviewer slugs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reviewers: Vec<String>,
}

/// Request payload for `POST /api/v1/reviews/{id}/audits/{audit_id}/steps/{step}/retry`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetryAuditNodeRequest {
    /// Optional reviewer slug override.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reviewer: String,
    /// Optional graph node key override.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub node_key: String,
}

/// Observed failed reviewer entry passed during audit finalization.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FailedReviewerRun {
    /// Reviewer slug.
    pub reviewer: String,
    /// Graph node key.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub node_key: String,
    /// Redacted failure reason.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub error: String,
}

/// Per-finding verdict inside `triage_review_findings`.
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

/// MCP input for `triage_review_findings`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TriageFindingsRequest {
    /// Review identifier.
    pub review_id: String,
    /// Audit identifier.
    pub audit_id: String,
    /// Concise triage summary Markdown.
    pub summary_md: String,
    /// Per-finding verdicts.
    #[serde(default)]
    pub decisions: Vec<TriageDecisionInput>,
}

/// Request payload for `PATCH /api/v1/reviews/{id}/audits/{audit_id}/findings/{finding_id}/decision`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetFindingDecisionRequest {
    /// Human fix-queue decision.
    pub decision: ReviewFindingHumanDecision,
}

/// Request payload for `POST /api/v1/reviews/{id}/findings/stage`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageConfirmedRequest {
    /// Audit identifier.
    pub audit_id: String,
}

/// Request payload for `POST /api/v1/reviews/{id}/fix-plan`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubmitFixPlanRequest {
    /// Audit identifier.
    pub audit_id: String,
    /// Approved primary finding identifiers.
    #[serde(default)]
    pub approved_finding_ids: Vec<i64>,
    /// Use currently staged decisions instead of `approved_finding_ids`.
    #[serde(default)]
    pub use_queued: bool,
}

/// MCP input for `mark_findings_fixed`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MarkFindingsFixedRequest {
    /// Review identifier.
    pub review_id: String,
    /// Finding identifiers fixed in `fixed_in_revision`.
    #[serde(default)]
    pub finding_ids: Vec<i64>,
    /// Revision number containing the verified fixes.
    pub fixed_in_revision: i32,
}

/// Deterministic diff bundle summary passed to the planner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditPlanBundle {
    /// Short bundle identifier (for example `B1`).
    pub id: String,
    /// Bundle display name.
    pub name: String,
    /// File paths contained in the bundle.
    #[serde(default)]
    pub files: Vec<String>,
    /// Total added lines in the bundle.
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub added_lines: i32,
    /// Total deleted lines in the bundle.
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub deleted_lines: i32,
}

/// Specialist lens chosen by the planner or deterministic fallback.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditPlanSelected {
    /// Specialist lens slug.
    pub lens: String,
    /// Graph node key.
    pub node_key: String,
    /// Assigned model identifier.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub model: String,
    /// Assigned reasoning effort.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reasoning_effort: String,
    /// Planner focus bullets.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub focus_bullets: Vec<String>,
    /// Target bundle identifiers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub target_bundles: Vec<String>,
    /// Assigned review skill names.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assigned_skills: Vec<String>,
}

/// Specialist lens omitted by the planner or deterministic fallback.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditPlanSkipped {
    /// Specialist lens slug.
    pub lens: String,
    /// Graph node key.
    pub node_key: String,
    /// Short skip rationale.
    pub reason: String,
}

/// Validated execution plan produced for an audit pass.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditPlan {
    /// True when Stage 0 selected the tiny-diff fast path.
    #[serde(default)]
    pub tiny_diff: bool,
    /// True when deterministic fallback replaced the LLM planner output.
    #[serde(default)]
    pub planner_used_fallback: bool,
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
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SynthesizerDismissal {
    /// Dismissed finding identifier.
    pub finding_id: i64,
    /// Short dismissal reason.
    pub reason: String,
}

/// Output produced by the Stage 2 synthesizer activity.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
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
    /// Optional failure message when synthesis degraded gracefully.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub failed_message: String,
}

#[cfg(test)]
mod tests {
    use std::str::FromStr;

    use super::*;

    #[test]
    fn reviewer_scope_from_reviewers_covers_all_combinations() {
        let cases = [
            ("empty_defaults_both", vec![], Ok(ReviewerScope::Both)),
            (
                "both_explicit",
                vec!["agy".to_string(), "codex".to_string()],
                Ok(ReviewerScope::Both),
            ),
            (
                "agy_only",
                vec![" AGY ".to_string()],
                Ok(ReviewerScope::AgyOnly),
            ),
            (
                "codex_only",
                vec!["codex".to_string()],
                Ok(ReviewerScope::CodexOnly),
            ),
            ("unsupported", vec!["claude".to_string()], Err(())),
        ];
        for (name, input, want) in cases {
            let got = ReviewerScope::from_reviewers(&input);
            match want {
                Ok(expected) => assert_eq!(got, Ok(expected), "case {name}"),
                Err(()) => assert!(got.is_err(), "case {name} expected err"),
            }
        }
    }

    #[test]
    fn wire_enums_roundtrip_as_str_and_from_str() {
        for scope in [
            ReviewerScope::Both,
            ReviewerScope::AgyOnly,
            ReviewerScope::CodexOnly,
        ] {
            assert_eq!(ReviewerScope::from_str(scope.as_str()), Ok(scope));
        }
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
