//! Shared Temporal queue names, activity contracts, and RustFS manifest payloads.

use serde::{Deserialize, Serialize};

use crate::audit::{InjectedContextItem, ReviewAuditMode};
use crate::finding::RawFindingInput;
use crate::is_zero_i32;

/// Temporal workflow task queue watched by the server workflow worker.
pub const WORKFLOW_QUEUE: &str = "krakozhia-review-workflow";
/// Temporal activity task queue watched by `agy` workers and KEDA.
pub const AGY_QUEUE: &str = "krakozhia-review-agy";
/// Temporal activity task queue watched by `codex` workers.
pub const CODEX_QUEUE: &str = "krakozhia-review-codex";

/// Activity name for running a reviewer or specialist lens.
pub const ACTIVITY_RUN_REVIEWER: &str = "run_reviewer";
/// Activity name for running the Review Graph LLM planner.
pub const ACTIVITY_RUN_PLANNER: &str = "run_planner";
/// Activity name for running the Review Graph synthesizer.
pub const ACTIVITY_RUN_SYNTHESIZER: &str = "run_synthesizer";

/// Non-retryable error type for expired reviewer credentials.
pub const ERR_TYPE_AUTH_EXPIRED: &str = "AuthExpired";
/// Non-retryable error type for invalid activity inputs.
pub const ERR_TYPE_INVALID_INPUT: &str = "InvalidInput";
/// Retryable error type for rate-limited reviewer calls.
pub const ERR_TYPE_RATE_LIMITED: &str = "RateLimited";

/// Immutable execution settings for one reviewer or specialist node.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeSpec {
    /// Graph node key.
    pub node_key: String,
    /// Reviewer queue target slug (`agy` or `codex`).
    pub reviewer: String,
    /// Specialist lens slug when applicable.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub lens: String,
    /// Display label.
    pub label: String,
    /// Model identifier.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub model: String,
    /// Reasoning effort level.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reasoning_effort: String,
    /// Planner focus instructions Markdown.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub focus_md: String,
    /// Assigned diff bundle IDs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub target_bundles: Vec<String>,
    /// Assigned review skill names.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assigned_skills: Vec<String>,
    /// Enables subagent execution for supported reviewers.
    #[serde(default)]
    pub enable_subagents: bool,
    /// Optional Codex profile name.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub codex_profile: String,
}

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

/// Immutable audit context manifest stored at `audits/{audit_id}/manifest.json`.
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
    /// RustFS key for the target revision snapshot tarball.
    pub snapshot_key: String,
    /// Optional RustFS key for the base revision snapshot tarball.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_snapshot_key: Option<String>,
    /// True when `DESIGN_DOC.md` exists inside the snapshot tarball.
    #[serde(default)]
    pub has_design_doc: bool,
    /// True when `IMPACT.md` exists inside the snapshot tarball.
    #[serde(default)]
    pub has_impact_md: bool,
    /// Count of deterministic review bundles.
    #[serde(default)]
    pub bundle_count: usize,
    /// Optional rendered `PRIOR_TRIAGE.md` content for delta reviews.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub prior_triage_md: String,
    /// Rendered `BUNDLES.md` content for prompt archive records.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub bundles_md: String,
    /// Eligible database-backed skills pinned for this audit.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<AuditManifestSkill>,
}

/// Compressed prompt and injected context record archived in RustFS.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptArchive {
    /// Rendered prompt Markdown sent to the reviewer CLI.
    pub prompt_md: String,
    /// Context documents and skills materialized for this run.
    #[serde(default)]
    pub injected_context: Vec<InjectedContextItem>,
}

/// Structured output stored by reviewer and specialist nodes in RustFS.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewerAuditPayload {
    /// Reviewer summary Markdown.
    #[serde(default)]
    pub summary_md: String,
    /// Raw findings emitted by the reviewer.
    #[serde(default)]
    pub findings: Vec<RawFindingInput>,
}

/// Input payload for the `run_reviewer` Temporal activity.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewerActivityInput {
    /// Audit identifier.
    pub audit_id: String,
    /// Review identifier.
    pub review_id: String,
    /// Audited revision number.
    pub revision: i32,
    /// Full or delta audit mode.
    pub mode: ReviewAuditMode,
    /// Base revision number for delta audits.
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub base_revision: i32,
    /// RustFS key pointing to `AuditManifest`.
    pub manifest_key: String,
    /// Execution specification for this reviewer or specialist node.
    pub spec: NodeSpec,
    /// Optional prior CLI session ID to resume.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub prior_session_id: String,
}

/// Input payload for the `run_planner` Temporal activity.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannerActivityInput {
    /// Audit identifier.
    pub audit_id: String,
    /// Review identifier.
    pub review_id: String,
    /// Audited revision number.
    pub revision: i32,
    /// Full or delta audit mode.
    pub mode: ReviewAuditMode,
    /// Base revision number for delta audits.
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub base_revision: i32,
    /// RustFS key pointing to `AuditManifest`.
    pub manifest_key: String,
    /// RustFS key pointing to `AuditGateResult`.
    pub gate_key: String,
    /// Planner model identifier.
    pub model: String,
}

/// Input payload for the `run_synthesizer` Temporal activity.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SynthesizerActivityInput {
    /// Audit identifier.
    pub audit_id: String,
    /// Review identifier.
    pub review_id: String,
    /// Audited revision number.
    pub revision: i32,
    /// Full or delta audit mode.
    pub mode: ReviewAuditMode,
    /// Base revision number for delta audits.
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub base_revision: i32,
    /// RustFS key pointing to `AuditManifest`.
    pub manifest_key: String,
    /// RustFS key pointing to `raw_findings.json`.
    pub raw_findings_key: String,
    /// Number of raw findings stored in `raw_findings_key`.
    pub raw_finding_count: usize,
    /// Synthesizer model identifier.
    pub model: String,
}

/// Result returned by remote reviewer, planner, and synthesizer activities.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum WorkerActivityOutcome {
    /// CLI completed and uploaded structured output plus prompt archive to RustFS.
    Succeeded {
        /// RustFS key for the structured output JSON.
        output_key: String,
        /// RustFS key for the compressed prompt archive.
        prompt_key: String,
        /// Latest CLI session ID for resume.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        session_id: String,
    },
    /// Activity exhausted retries or hit a non-retryable failure while preserving metadata.
    TerminalFailure {
        /// Redacted error summary.
        error: String,
        /// RustFS key for the compressed prompt archive, if uploaded.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        prompt_key: String,
        /// Latest CLI session ID, if started.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        session_id: String,
    },
}
