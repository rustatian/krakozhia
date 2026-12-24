//! Shared REST, MCP, Review Graph, skill, and worker DTOs and constants.

use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Temporal workflow task queue name watched by the server workflow worker.
pub const WORKFLOW_QUEUE: &str = "krakozhia-review-workflow";
/// Temporal activity task queue name watched by `agy` workers and KEDA.
pub const AGY_QUEUE: &str = "krakozhia-review-agy";
/// Temporal activity task queue name watched by `codex` workers.
pub const CODEX_QUEUE: &str = "krakozhia-review-codex";

/// Activity name for running a reviewer or specialist lens.
pub const ACTIVITY_RUN_REVIEWER: &str = "run_reviewer";
/// Activity name for running the Review Graph LLM planner.
pub const ACTIVITY_RUN_PLANNER: &str = "run_planner";
/// Activity name for running the Review Graph synthesizer.
pub const ACTIVITY_RUN_SYNTHESIZER: &str = "run_synthesizer";

/// Maximum size in bytes for stored before or after file contents per file.
pub const MAX_REVIEW_FILE_BYTES: usize = 256 * 1024;
/// Maximum HTTP request body size in bytes (64 MiB).
pub const MAX_HTTP_BODY_BYTES: usize = 64 * 1024 * 1024;

/// Health endpoint response payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthResponse {
    /// Overall service health (`ok` or `unavailable`).
    pub status: String,
    /// Database health check status string.
    pub database: String,
}

/// Aggregate record counts returned by meta and workspace endpoints.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoreStats {
    /// Total stored code reviews.
    pub reviews: i64,
    /// Total stored knowledge base documents.
    #[serde(default)]
    pub kb_documents: i64,
    /// Total stored knowledge base benchmarks.
    #[serde(default)]
    pub kb_benchmarks: i64,
}

/// Server metadata returned by `GET /api/v1/meta`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerMeta {
    /// Server build version string.
    pub version: String,
    /// Canonical public server URL.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub public_url: String,
    /// Temporal Web UI base URL, if configured.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub temporal_ui_url: String,
    /// True when Temporal workflows are configured.
    #[serde(default)]
    pub temporal_enabled: bool,
    /// Database status string.
    pub database_status: String,
    /// Optional aggregate counts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stats: Option<StoreStats>,
}

/// Code review lifecycle state.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewStatus {
    /// Review snapshot exists without finalized notes.
    #[default]
    Draft,
    /// Review is ready for human inspection.
    Open,
    /// Human requested changes.
    ChangesRequested,
    /// Human approved the review.
    Approved,
    /// Review is archived.
    Archived,
}

impl ReviewStatus {
    /// Returns the lowercase snake_case wire label for this status.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::Open => "open",
            Self::ChangesRequested => "changes_requested",
            Self::Approved => "approved",
            Self::Archived => "archived",
        }
    }
}

/// Review revision readiness state.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RevisionStatus {
    /// Snapshot uploaded without notes.
    #[default]
    Draft,
    /// Notes attached and revision promoted.
    Ready,
}

/// Origin of a review snapshot.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SnapshotOrigin {
    /// Snapshot collected from Git commits.
    #[default]
    Commit,
    /// Snapshot collected from the local working tree.
    WorkingTree,
}

/// File change classification within a review revision.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileChangeType {
    /// Newly added file.
    Added,
    /// Modified existing file.
    #[default]
    Modified,
    /// Deleted file.
    Deleted,
    /// Renamed file.
    Renamed,
    /// Unchanged context file.
    Context,
}

/// Diff side anchor for hunks and findings.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewFindingSide {
    /// Anchored to the post-change file content.
    #[default]
    After,
    /// Anchored to the pre-change file content.
    Before,
    /// General finding without a single diff side.
    General,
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

/// Finding severity level.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewFindingSeverity {
    /// Critical defect or security issue.
    Critical,
    /// High-impact issue.
    High,
    /// Moderate issue.
    #[default]
    Medium,
    /// Minor issue.
    Low,
}

/// Finding trigger likelihood level.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReviewFindingLikelihood {
    /// Easy or common trigger path.
    High,
    /// Plausible non-trivial trigger path.
    #[default]
    Medium,
    /// Rare or narrow trigger path.
    Low,
}

/// Finding category classification.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewFindingCategory {
    /// Logic or correctness bug.
    Bug,
    /// Security vulnerability.
    Security,
    /// Race condition or synchronization bug.
    Concurrency,
    /// Potential data loss or corruption.
    DataLoss,
    /// Coding standard violation.
    Standards,
    /// Specification mismatch.
    Spec,
    /// Test coverage or assertion issue.
    Test,
    /// Performance defect.
    Performance,
    /// Unnecessary complexity.
    Simplification,
    /// Dead or tautological test.
    DeadTest,
    /// Uncategorized finding.
    #[default]
    Other,
}

/// Main-agent triage verdict on a finding.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReviewFindingTriageStatus {
    /// Not triaged yet.
    #[default]
    Pending,
    /// Confirmed defect or rule violation.
    Confirmed,
    /// Dismissed finding with rationale.
    Dismissed,
}

/// Human fix-queue decision on a primary finding.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewFindingHumanDecision {
    /// Not decided yet.
    #[default]
    Pending,
    /// Approved for fixing.
    Approved,
    /// Rejected by the human reviewer.
    Rejected,
}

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

/// Top-level metadata for a pre-push code review.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Review {
    /// Review identifier.
    pub id: String,
    /// Project slug.
    pub project: String,
    /// Optional `owner/repo` slug.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub repo_full_name: String,
    /// Display title.
    pub title: String,
    /// Branch name.
    #[serde(default)]
    pub branch: String,
    /// Base ref name.
    #[serde(default)]
    pub base_ref: String,
    /// Base commit SHA.
    #[serde(default)]
    pub base_sha: String,
    /// Optional inline Markdown design document.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub design_doc_md: String,
    /// Lifecycle status.
    pub status: ReviewStatus,
    /// Latest revision number.
    pub current_revision: i32,
    /// Creation timestamp.
    pub created_at: DateTime<Utc>,
    /// Last update timestamp.
    pub updated_at: DateTime<Utc>,
}

/// Compact descriptor for one uploaded review revision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewRevisionInfo {
    /// 1-based revision number.
    pub revision: i32,
    /// Revision head commit SHA.
    pub head_sha: String,
    /// Short summary of changes in this revision.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub step_summary_md: String,
    /// Revision readiness status.
    pub status: RevisionStatus,
    /// Identifier of the agent that uploaded or promoted the revision.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub source_agent: String,
    /// Creation timestamp.
    pub created_at: DateTime<Utc>,
}

/// Executed test or verification check entry attached to a revision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReviewTestEntry {
    /// Command executed.
    pub command: String,
    /// Scope or package tested.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub scope: String,
    /// True when the check passed.
    pub passed: bool,
    /// Short result summary.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub summary: String,
}

/// Collapsible code excerpt attached to a diagram node or review finding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReviewDiagramReference {
    /// Repository-relative file path.
    pub file_path: String,
    /// Optional symbol, function, or struct name.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub symbol: String,
    /// 1-based starting line number (`0` if unknown).
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub start_line: i32,
    /// 1-based ending line number.
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub end_line: i32,
    /// Verbatim code snippet excerpt.
    pub snippet: String,
}

/// Code reference excerpt attached to a review finding.
pub type ReviewFindingReference = ReviewDiagramReference;

/// Visual lane grouping container inside a structured review diagram.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReviewDiagramGroup {
    /// Unique group identifier inside the diagram.
    pub id: String,
    /// Group display title.
    pub title: String,
    /// Optional color tone.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub tone: String,
}

/// Step node inside a structured review diagram.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReviewDiagramNode {
    /// Unique node identifier inside the diagram.
    pub id: String,
    /// Optional parent group identifier.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub group: String,
    /// Primary node label.
    pub label: String,
    /// Concise explanation shown inside the node card.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub detail: String,
    /// Optional semantic badge role.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub role: String,
    /// Optional cross-file code references.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub references: Vec<ReviewDiagramReference>,
}

/// Directed edge between two diagram nodes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReviewDiagramEdge {
    /// Source node identifier.
    pub from: String,
    /// Target node identifier.
    pub to: String,
    /// Optional connector label.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub label: String,
    /// Optional connector style (`solid` or `dashed`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub style: String,
}

/// Structured flow diagram attached to a review revision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReviewDiagram {
    /// Optional diagram title.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    /// Optional one-sentence summary.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub subtitle: String,
    /// Layout direction (`lr` or `tb`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub direction: String,
    /// Optional swimlane containers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<ReviewDiagramGroup>,
    /// Ordered step nodes.
    pub nodes: Vec<ReviewDiagramNode>,
    /// Optional directed connections between nodes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub edges: Vec<ReviewDiagramEdge>,
}

/// Full metadata and notes for one review revision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewRevision {
    /// Owning review identifier.
    pub review_id: String,
    /// 1-based revision number.
    pub revision: i32,
    /// Base commit SHA for this revision.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub base_sha: String,
    /// Head commit SHA for this revision.
    pub head_sha: String,
    /// Structured Markdown summary of the full branch diff.
    #[serde(default)]
    pub summary_md: String,
    /// Concise Markdown summary of changes in this revision step.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub step_summary_md: String,
    /// Deterministic impact report for untouched callers and tests.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub impact_md: String,
    /// Verified test entries attached to this revision.
    #[serde(default)]
    pub tests: Vec<ReviewTestEntry>,
    /// Optional structured diagram.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diagram: Option<ReviewDiagram>,
    /// Optional fallback Mermaid diagram source.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub diagram_mermaid: String,
    /// Optional prior revision whose guidance was inherited.
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub guidance_from_revision: i32,
    /// Snapshot source kind.
    #[serde(default)]
    pub snapshot_origin: SnapshotOrigin,
    /// Revision readiness status.
    pub status: RevisionStatus,
    /// Source agent identifier.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub source_agent: String,
    /// Creation timestamp.
    pub created_at: DateTime<Utc>,
}

/// Contiguous changed line span parsed from a unified diff hunk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffHunk {
    /// File path.
    pub file: String,
    /// Diff side anchor.
    pub side: ReviewFindingSide,
    /// Old hunk start line.
    pub old_start: i32,
    /// Old hunk line count.
    pub old_lines: i32,
    /// New hunk start line.
    pub new_start: i32,
    /// New hunk line count.
    pub new_lines: i32,
    /// First changed line on `side`.
    pub start_line: i32,
    /// Last changed line on `side`.
    pub end_line: i32,
}

/// Uploaded file payload inside create-review and add-revision requests.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewFileInput {
    /// Repository-relative file path.
    pub path: String,
    /// Previous path when renamed.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub old_path: String,
    /// Change classification.
    #[serde(default)]
    pub change_type: FileChangeType,
    /// Inferred or explicit language identifier.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub language: String,
    /// Count of added lines.
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub added_lines: i32,
    /// Count of deleted lines.
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub deleted_lines: i32,
    /// Pre-change file content.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub before_content: String,
    /// Post-change file content.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub after_content: String,
    /// Pre-change blob SHA.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub before_sha: String,
    /// Post-change blob SHA.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub after_sha: String,
    /// Unified diff text.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub unified_diff: String,
    /// Reason file contents were omitted.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub omitted_reason: String,
}

/// Persisted review file including diff and full before/after content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewFile {
    /// Database row identifier.
    pub id: i64,
    /// Owning review identifier.
    pub review_id: String,
    /// Revision number.
    pub revision: i32,
    /// Repository-relative file path.
    pub path: String,
    /// Previous path when renamed.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub old_path: String,
    /// Change classification.
    pub change_type: FileChangeType,
    /// Language identifier.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub language: String,
    /// Added line count.
    pub added_lines: i32,
    /// Deleted line count.
    pub deleted_lines: i32,
    /// Pre-change content.
    #[serde(default)]
    pub before_content: String,
    /// Post-change content.
    #[serde(default)]
    pub after_content: String,
    /// Pre-change blob SHA.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub before_sha: String,
    /// Post-change blob SHA.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub after_sha: String,
    /// Unified diff text.
    #[serde(default)]
    pub unified_diff: String,
    /// Reason contents were omitted.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub omitted_reason: String,
}

/// Lightweight review file metadata without full contents.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewFileMeta {
    /// Database row identifier.
    pub id: i64,
    /// Owning review identifier.
    pub review_id: String,
    /// Revision number.
    pub revision: i32,
    /// Repository-relative file path.
    pub path: String,
    /// Previous path when renamed.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub old_path: String,
    /// Change classification.
    pub change_type: FileChangeType,
    /// Language identifier.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub language: String,
    /// Added line count.
    pub added_lines: i32,
    /// Deleted line count.
    pub deleted_lines: i32,
    /// Pre-change blob SHA.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub before_sha: String,
    /// Post-change blob SHA.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub after_sha: String,
    /// Reason contents were omitted.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub omitted_reason: String,
}

/// Hunk manifest entry returned after creating a review or revision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewFileManifest {
    /// Database row identifier.
    pub id: i64,
    /// Repository-relative file path.
    pub path: String,
    /// Previous path when renamed.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub old_path: String,
    /// Change classification.
    pub change_type: FileChangeType,
    /// Added line count.
    pub added_lines: i32,
    /// Deleted line count.
    pub deleted_lines: i32,
    /// Reason contents were omitted.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub omitted_reason: String,
    /// Parsed changed diff hunks.
    #[serde(default)]
    pub hunks: Vec<DiffHunk>,
}

/// Response returned after creating a review or appending a revision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateReviewResponse {
    /// Review identifier.
    pub review_id: String,
    /// Project slug.
    pub project: String,
    /// Created revision number.
    pub revision: i32,
    /// Review status.
    pub status: ReviewStatus,
    /// Canonical review URL.
    pub url: String,
    /// Persisted file manifest.
    #[serde(default)]
    pub files: Vec<ReviewFileManifest>,
}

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

/// Summary row returned by `GET /api/v1/reviews` and workspace snapshots.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewSummary {
    /// Canonical review URL.
    pub url: String,
    /// Core review record.
    pub review: Review,
    /// File count in latest revision.
    pub file_count: i32,
    /// Total added lines in latest revision.
    pub added_lines: i32,
    /// Total deleted lines in latest revision.
    pub deleted_lines: i32,
    /// Latest revision status.
    pub latest_revision_status: RevisionStatus,
    /// Optional summary of the newest audit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audit_summary: Option<ReviewAuditSummary>,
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
    /// True when a prompt snapshot is stored.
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

/// Structured finding with triage and human fix-queue state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewFinding {
    /// Database row identifier.
    pub id: i64,
    /// Owning audit identifier.
    pub audit_id: String,
    /// Owning review identifier.
    pub review_id: String,
    /// Audited revision number.
    pub revision: i32,
    /// Originating reviewer slug.
    pub reviewer: String,
    /// Originating node key.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub node_key: String,
    /// All nodes that reported this canonical finding.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub found_by_nodes: Vec<String>,
    /// Result of deterministic anchor verification.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor_verified: Option<bool>,
    /// Canonical finding identifier when deduplicated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duplicate_of_id: Option<i64>,
    /// Severity level.
    pub severity: ReviewFindingSeverity,
    /// Likelihood level.
    pub likelihood: ReviewFindingLikelihood,
    /// Finding category.
    pub category: ReviewFindingCategory,
    /// Repository-relative file path.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub file_path: String,
    /// Diff side anchor.
    pub side: ReviewFindingSide,
    /// 1-based start line.
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub start_line: i32,
    /// 1-based end line.
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub end_line: i32,
    /// Anchored code snippet.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub code_snippet: String,
    /// Short finding title.
    pub title: String,
    /// Detailed finding explanation Markdown.
    pub body_md: String,
    /// Optional reproduction trigger Markdown.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub trigger_md: String,
    /// Optional suggested fix Markdown.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub suggested_fix_md: String,
    /// Optional cross-file code references.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub references: Vec<ReviewFindingReference>,
    /// Main-agent triage status.
    pub triage_status: ReviewFindingTriageStatus,
    /// Main-agent verification note.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub main_agent_note: String,
    /// Human fix-queue decision.
    pub human_decision: ReviewFindingHumanDecision,
    /// Revision number where the fix landed.
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub fixed_in_revision: i32,
    /// Creation timestamp.
    pub created_at: DateTime<Utc>,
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

/// Full review workbench response returned by `GET /api/v1/reviews/{id}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewDetail {
    /// Canonical review URL.
    pub url: String,
    /// Optional Temporal workflow URL for the newest audit.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub audit_workflow_url: String,
    /// Optional Temporal Web UI base URL.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub temporal_ui_url: String,
    /// True when an implementing agent stream is online.
    #[serde(default)]
    pub agent_online: bool,
    /// Core review record.
    pub review: Review,
    /// Revision selector entries.
    #[serde(default)]
    pub revisions: Vec<ReviewRevisionInfo>,
    /// Selected revision details.
    pub revision: ReviewRevision,
    /// Full file payloads when `include_files=true`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<ReviewFile>,
    /// Metadata-only file payloads when `include_files=false`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files_meta: Vec<ReviewFileMeta>,
    /// Optional newest audit detail.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_audit: Option<ReviewAuditDetailResponse>,
}

/// Request payload for `POST /api/v1/reviews`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateReviewRequest {
    /// Project slug.
    pub project: String,
    /// Optional `owner/repo` slug.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub repo_full_name: String,
    /// Review title.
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
    /// Optional inline Markdown design document.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub design_doc_md: String,
    /// Optional deterministic impact report.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub impact_md: String,
    /// Snapshot origin kind.
    #[serde(default)]
    pub snapshot_origin: SnapshotOrigin,
    /// Source agent identifier.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub source_agent: String,
    /// Changed and context files in this snapshot.
    #[serde(default)]
    pub files: Vec<ReviewFileInput>,
}

/// Request payload for `POST /api/v1/reviews/{id}/revisions`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddRevisionRequest {
    /// Optional `owner/repo` slug update.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub repo_full_name: String,
    /// Optional review title update.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    /// Base commit SHA.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub base_sha: String,
    /// Head commit SHA.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub head_sha: String,
    /// Optional inline Markdown design document update.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub design_doc_md: String,
    /// Optional deterministic impact report.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub impact_md: String,
    /// Snapshot origin kind.
    #[serde(default)]
    pub snapshot_origin: SnapshotOrigin,
    /// Source agent identifier.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub source_agent: String,
    /// Changed and context files in this revision.
    #[serde(default)]
    pub files: Vec<ReviewFileInput>,
}

/// Request payload for `PATCH /api/v1/reviews/{id}/status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateReviewStatusRequest {
    /// Target review status.
    pub status: ReviewStatus,
    /// Optional optimistic revision guard.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<i32>,
}

/// MCP input for `save_review_notes`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SaveReviewNotesRequest {
    /// Review identifier.
    pub review_id: String,
    /// Optional revision number (`0` selects current revision).
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub revision: i32,
    /// Optional review title override.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    /// Optional inline Markdown design document rendered across all revisions.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub design_doc_md: String,
    /// Structured technical design overview of the full branch diff.
    pub summary_md: String,
    /// Concise explanation of changes in this revision step.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub step_summary_md: String,
    /// Verified test entries attached to the revision.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tests: Vec<ReviewTestEntry>,
    /// Optional structured diagram.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diagram: Option<ReviewDiagram>,
    /// Optional Mermaid diagram source.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub diagram_mermaid: String,
    /// Source agent identifier.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub source_agent: String,
    /// Skip automatic audit trigger for this revision.
    #[serde(default)]
    pub skip_audit: bool,
}

/// Response returned by `save_review_notes`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveReviewNotesResponse {
    /// Review identifier.
    pub review_id: String,
    /// Promoted revision number.
    pub revision: i32,
    /// Review status after promotion.
    pub status: ReviewStatus,
    /// Canonical review URL.
    pub url: String,
}

/// Compact file statistics entry returned by MCP `get_review`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpReviewFileStats {
    /// Database row identifier.
    pub id: i64,
    /// Repository-relative file path.
    pub path: String,
    /// Previous path when renamed.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub old_path: String,
    /// Change classification.
    pub change_type: FileChangeType,
    /// Language identifier.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub language: String,
    /// Added line count.
    pub added_lines: i32,
    /// Deleted line count.
    pub deleted_lines: i32,
    /// Reason contents were omitted.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub omitted_reason: String,
    /// Parsed diff hunks.
    #[serde(default)]
    pub hunks: Vec<DiffHunk>,
}

/// Compact MCP response payload for `get_review`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpGetReviewResponse {
    /// Canonical review URL.
    pub url: String,
    /// Core review record.
    pub review: Review,
    /// Revision selector entries.
    #[serde(default)]
    pub revisions: Vec<ReviewRevisionInfo>,
    /// Selected revision details.
    pub revision: ReviewRevision,
    /// File statistics and parsed diff hunks without full file bodies.
    #[serde(default)]
    pub files: Vec<McpReviewFileStats>,
}

/// MCP input for `get_review`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GetReviewRequest {
    /// Review identifier.
    pub review_id: String,
    /// Optional revision number (`0` returns current revision).
    #[serde(default)]
    pub revision: i32,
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

/// Prompt and injected context snapshot recorded for one audit node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditRunPrompt {
    /// Reviewer slug (`agy` or `codex`).
    pub reviewer: String,
    /// Graph node key.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub node_key: String,
    /// Node execution status.
    pub status: ReviewAuditRunStatus,
    /// Rendered prompt Markdown.
    pub prompt_md: String,
    /// Injected skills and context files.
    #[serde(default)]
    pub injected_context: Vec<InjectedContextItem>,
    /// Start timestamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<DateTime<Utc>>,
    /// Finish timestamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<DateTime<Utc>>,
}

/// Alias matching the type name used by `ktui`.
pub type ReviewAuditRunPrompt = AuditRunPrompt;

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

/// Response returned by `GET /api/v1/audits/{audit_id}/context`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditContextResponse {
    /// Target revision review detail.
    pub review_detail: ReviewDetail,
    /// Optional base revision detail for delta audits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_detail: Option<ReviewDetail>,
    /// Optional prior revision audit detail.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prior_audit: Option<ReviewAuditDetailResponse>,
    /// Matching database-backed review skills.
    #[serde(default)]
    pub review_skills: Vec<ReviewSkillSummary>,
}

/// Request payload for `PATCH /api/v1/audits/{audit_id}/runs/{node_key}`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateAuditRunStatusRequest {
    /// Optional new node status.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<ReviewAuditRunStatus>,
    /// Latest heartbeat stage message.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub stage_message: String,
    /// Active CLI session identifier.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub session_id: String,
    /// Optional error message.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub error_message: String,
    /// Optional prompt snapshot text.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub prompt_md: String,
    /// Optional injected context snapshot items.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub injected_context: Vec<InjectedContextItem>,
}

/// Raw structured finding submitted by a reviewer worker.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawFindingInput {
    /// Finding severity.
    pub severity: ReviewFindingSeverity,
    /// Finding likelihood.
    #[serde(default)]
    pub likelihood: ReviewFindingLikelihood,
    /// Finding category.
    #[serde(default)]
    pub category: ReviewFindingCategory,
    /// Repository-relative file path.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub file_path: String,
    /// Diff side anchor.
    #[serde(default)]
    pub side: ReviewFindingSide,
    /// 1-based start line.
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub start_line: i32,
    /// 1-based end line.
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub end_line: i32,
    /// Short title.
    pub title: String,
    /// Detailed explanation Markdown.
    pub body_md: String,
    /// Optional reproduction trigger Markdown.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub trigger_md: String,
    /// Optional suggested fix Markdown.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub suggested_fix_md: String,
    /// Optional cross-file code references.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub references: Vec<ReviewFindingReference>,
}

/// Request payload for `POST /api/v1/audits/{audit_id}/runs/{node_key}/complete`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompleteAuditRunRequest {
    /// CLI session identifier.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub session_id: String,
    /// Reviewer summary Markdown.
    pub summary_md: String,
    /// Findings emitted by this node.
    #[serde(default)]
    pub findings: Vec<RawFindingInput>,
}

/// Request payload for `POST /api/v1/audits/{audit_id}/runs/{node_key}/fail`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FailAuditRunRequest {
    /// CLI session identifier, if started.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub session_id: String,
    /// Redacted failure message.
    pub error_message: String,
}

/// Request payload for `POST /api/v1/audits/{audit_id}/runs/{node_key}/retry`.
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

/// Request payload for `POST /api/v1/audits/{audit_id}/finalize`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FinalizeAuditRequest {
    /// Workflow-observed failed reviewer runs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failed_reviewers: Vec<FailedReviewerRun>,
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

/// Request payload for `PATCH /api/v1/findings/{finding_id}/decision`.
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

/// Metadata summary for one database-backed review skill.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewSkillSummary {
    /// Skill slug name.
    pub name: String,
    /// Description parsed from `SKILL.md` frontmatter.
    pub description: String,
    /// Optional project scope slug.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub project: String,
    /// Normalized language filters.
    #[serde(default)]
    pub languages: Vec<String>,
    /// Normalized glob path patterns.
    #[serde(default)]
    pub path_patterns: Vec<String>,
    /// Normalized specialist lens filters.
    #[serde(default)]
    pub lenses: Vec<String>,
    /// Optional overlay Markdown text.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub overlay_md: String,
    /// Deterministic `review-skill-v1` SHA-256 content hash.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub content_hash: String,
    /// True when the skill is enabled.
    #[serde(default)]
    pub enabled: bool,
    /// True when `overlay_md` is non-empty.
    #[serde(default)]
    pub has_overlay: bool,
    /// Total file count stored in the skill.
    #[serde(default)]
    pub file_count: i32,
    /// Total byte count across stored files.
    #[serde(default)]
    pub total_bytes: i64,
    /// Creation timestamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<DateTime<Utc>>,
    /// Last update timestamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<DateTime<Utc>>,
}

/// Base64-encoded file payload for a review skill.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewSkillFilePayload {
    /// Skill-relative POSIX path.
    pub rel_path: String,
    /// Raw file bytes encoded as standard base64 in JSON.
    #[serde(with = "base64_bytes")]
    pub content: Vec<u8>,
    /// True when the file is executable.
    #[serde(default, skip_serializing_if = "is_false")]
    pub executable: bool,
    /// Lowercase SHA-256 hex digest of `content`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub sha256: String,
}

/// Full review skill metadata and file payloads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewSkillDetail {
    /// Skill metadata summary.
    pub skill: ReviewSkillSummary,
    /// Stored skill files.
    #[serde(default)]
    pub files: Vec<ReviewSkillFilePayload>,
}

/// Request payload for `PUT /api/v1/skills/{name}`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpsertReviewSkillRequest {
    /// Optional project scope update.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// Optional language filter list replacement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub languages: Option<Vec<String>>,
    /// Optional path pattern list replacement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path_patterns: Option<Vec<String>>,
    /// Optional lens filter list replacement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lenses: Option<Vec<String>>,
    /// Optional overlay Markdown update.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overlay_md: Option<String>,
    /// Optional enabled flag update.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// Full set of files belonging to the skill.
    #[serde(default)]
    pub files: Vec<ReviewSkillFilePayload>,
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
    /// Node keys that independently discovered this finding.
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
    /// CLI session identifier.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub session_id: String,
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
    /// Target reviewer queue slug (`agy` or `codex`).
    pub reviewer: String,
    /// Graph node key.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub node_key: String,
    /// Specialist lens slug when applicable.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub lens: String,
    /// Model identifier.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub model: String,
    /// Reasoning effort level.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reasoning_effort: String,
    /// Planner focus instructions Markdown.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub focus_md: String,
    /// Assigned diff bundle identifiers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub target_bundles: Vec<String>,
    /// Assigned review skill names.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assigned_skills: Vec<String>,
    /// Enables subagents for supported reviewers.
    #[serde(default)]
    pub enable_subagents: bool,
    /// Optional Codex profile name.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub codex_profile: String,
    /// Optional session identifier to resume.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub prior_session_id: String,
}

/// Output payload for the `run_reviewer` Temporal activity.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewerActivityOutput {
    /// Reviewer queue slug.
    pub reviewer: String,
    /// Graph node key.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub node_key: String,
    /// Latest CLI session identifier.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub session_id: String,
}

/// Input payload for the `run_planner` Temporal activity.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannerActivityInput {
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
    /// Model identifier.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub model: String,
    /// Reasoning effort level.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reasoning_effort: String,
    /// True when Stage 0 classified the diff as docs-only.
    #[serde(default)]
    pub docs_only: bool,
    /// True when Stage 0 classified the diff as tiny.
    #[serde(default)]
    pub tiny_diff: bool,
    /// Count of non-documentation changed files.
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub non_doc_files: i32,
    /// Count of changed lines.
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub changed_lines: i32,
    /// Deterministic diff bundles.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bundles: Vec<AuditPlanBundle>,
    /// Candidate DB review skills.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub candidate_skills: Vec<ReviewSkillSummary>,
    /// Touched repository-relative paths.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub touched_paths: Vec<String>,
    /// Normalized languages detected in the diff.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub languages: Vec<String>,
    /// True when `IMPACT.md` is present for this revision.
    #[serde(default)]
    pub impact_md_present: bool,
}

/// Output payload for the `run_planner` Temporal activity.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannerActivityOutput {
    /// CLI session identifier.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub session_id: String,
    /// Raw plan emitted by the planner.
    pub plan: AuditPlan,
}

/// Input payload for the `run_synthesizer` Temporal activity.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SynthesizerActivityInput {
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
    /// Model identifier.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub model: String,
    /// Reasoning effort level.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reasoning_effort: String,
}

/// Output payload for the `run_synthesizer` Temporal activity.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SynthesizerActivityOutput {
    /// Synthesizer result payload.
    pub output: SynthesizerOutput,
}

fn is_zero_i32(value: &i32) -> bool {
    *value == 0
}

fn is_false(value: &bool) -> bool {
    !*value
}

mod base64_bytes {
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD;
    use serde::{Deserialize, Deserializer, Serializer};

    pub(super) fn serialize<S>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&STANDARD.encode(bytes))
    }

    pub(super) fn deserialize<'de, D>(deserializer: D) -> Result<Vec<u8>, D::Error>
    where
        D: Deserializer<'de>,
    {
        let encoded = String::deserialize(deserializer)?;
        STANDARD.decode(encoded).map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;
    use crate::events::{WorkspaceDelta, WorkspaceDeltaChange};

    fn sample_time() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 24, 10, 0, 0).unwrap()
    }

    #[test]
    fn constants_match_cluster_contract() {
        assert_eq!(WORKFLOW_QUEUE, "krakozhia-review-workflow");
        assert_eq!(AGY_QUEUE, "krakozhia-review-agy");
        assert_eq!(CODEX_QUEUE, "krakozhia-review-codex");
        assert_eq!(ACTIVITY_RUN_REVIEWER, "run_reviewer");
        assert_eq!(ACTIVITY_RUN_PLANNER, "run_planner");
        assert_eq!(ACTIVITY_RUN_SYNTHESIZER, "run_synthesizer");
        assert_eq!(MAX_REVIEW_FILE_BYTES, 262_144);
        assert_eq!(MAX_HTTP_BODY_BYTES, 67_108_864);
    }

    #[test]
    fn save_review_notes_request_roundtrips_json_and_defaults() {
        let minimal = serde_json::json!({
            "review_id": "rev_1",
            "summary_md": "# Overview"
        });
        let decoded: SaveReviewNotesRequest =
            serde_json::from_value(minimal).expect("deserialize minimal notes");
        assert_eq!(decoded.review_id, "rev_1");
        assert_eq!(decoded.revision, 0);
        assert!(!decoded.skip_audit);
        assert!(decoded.tests.is_empty());
        assert!(decoded.diagram.is_none());

        let schema = schemars::schema_for!(SaveReviewNotesRequest);
        let schema_json = serde_json::to_value(schema).expect("serialize schema");
        assert!(schema_json.get("properties").is_some());
    }

    #[test]
    fn create_and_add_revision_requests_default_impact_md_empty() {
        let create: CreateReviewRequest = serde_json::from_value(serde_json::json!({
            "project": "krakozhia",
            "title": "Demo"
        }))
        .expect("deserialize create request");
        assert_eq!(create.impact_md, "");

        let add: AddRevisionRequest = serde_json::from_value(serde_json::json!({
            "head_sha": "abc123",
            "impact_md": "# Impact"
        }))
        .expect("deserialize add revision request");
        assert_eq!(add.impact_md, "# Impact");
    }

    #[test]
    fn review_audit_detail_response_roundtrips_all_ktui_fields() {
        let now = sample_time();
        let detail = ReviewAuditDetailResponse {
            workflow_url: "https://temporal.lab.rustatian.me/wf/1".to_string(),
            audit: ReviewAudit {
                id: "aud_1".to_string(),
                review_id: "rev_1".to_string(),
                revision: 2,
                mode: ReviewAuditMode::Delta,
                base_revision: 1,
                workflow_id: "review-audit-aud_1".to_string(),
                workflow_run_id: "run_1".to_string(),
                status: ReviewAuditStatus::AwaitingHuman,
                triage_summary_md: "Summary".to_string(),
                error_message: String::new(),
                graph_edges: vec![ReviewAuditGraphEdge {
                    from_node: "gate".to_string(),
                    to_node: "planner".to_string(),
                    label: "plan".to_string(),
                    style: "solid".to_string(),
                }],
                created_at: now,
                updated_at: now,
            },
            runs: vec![ReviewAuditRun {
                id: 7,
                audit_id: "aud_1".to_string(),
                reviewer: "agy".to_string(),
                node_key: "agy:correctness-security".to_string(),
                node_kind: ReviewAuditNodeKind::Specialist,
                label: "Correctness & Security".to_string(),
                model: "gemini-helium-xhigh".to_string(),
                reasoning_effort: "xhigh".to_string(),
                focus_md: "- check bounds".to_string(),
                target_bundles: vec!["B1".to_string()],
                assigned_skills: vec!["rust-c-rules".to_string()],
                raw_finding_count: 1,
                skip_reason: String::new(),
                status: ReviewAuditRunStatus::Completed,
                stage_message: "done".to_string(),
                session_id: "sess_1".to_string(),
                summary_md: "ok".to_string(),
                error_message: String::new(),
                has_prompt: true,
                started_at: Some(now),
                finished_at: Some(now),
                updated_at: now,
            }],
            findings: vec![ReviewFinding {
                id: 9,
                audit_id: "aud_1".to_string(),
                review_id: "rev_1".to_string(),
                revision: 2,
                reviewer: "agy".to_string(),
                node_key: "agy:correctness-security".to_string(),
                found_by_nodes: vec!["agy:correctness-security".to_string()],
                anchor_verified: Some(true),
                duplicate_of_id: None,
                severity: ReviewFindingSeverity::High,
                likelihood: ReviewFindingLikelihood::Medium,
                category: ReviewFindingCategory::Security,
                file_path: "crates/api/src/url.rs".to_string(),
                side: ReviewFindingSide::After,
                start_line: 10,
                end_line: 12,
                code_snippet: "fn x() {}".to_string(),
                title: "Check URL".to_string(),
                body_md: "Details".to_string(),
                trigger_md: "Bad URL".to_string(),
                suggested_fix_md: "Reject it".to_string(),
                references: vec![ReviewFindingReference {
                    file_path: "e2e/tutor.spec.ts".to_string(),
                    symbol: "nav".to_string(),
                    start_line: 297,
                    end_line: 300,
                    snippet: "expect(items).toHaveCount(5)".to_string(),
                }],
                triage_status: ReviewFindingTriageStatus::Confirmed,
                main_agent_note: "Verified".to_string(),
                human_decision: ReviewFindingHumanDecision::Approved,
                fixed_in_revision: 0,
                created_at: now,
                updated_at: now,
            }],
        };

        let json = serde_json::to_string(&detail).expect("serialize audit detail");
        let roundtrip: ReviewAuditDetailResponse =
            serde_json::from_str(&json).expect("deserialize audit detail");
        assert_eq!(roundtrip, detail);
    }

    #[test]
    fn workspace_delta_roundtrips_json() {
        let delta = WorkspaceDelta {
            seq: 42,
            change: WorkspaceDeltaChange::ReviewRemovedId("rev_old".to_string()),
        };
        let json = serde_json::to_value(&delta).expect("serialize delta");
        assert_eq!(
            json,
            serde_json::json!({
                "seq": 42,
                "kind": "review_removed_id",
                "data": "rev_old"
            })
        );
        let roundtrip: WorkspaceDelta = serde_json::from_value(json).expect("deserialize delta");
        assert_eq!(roundtrip, delta);
    }

    #[test]
    fn skill_file_payload_encodes_content_as_base64() {
        let payload = ReviewSkillFilePayload {
            rel_path: "SKILL.md".to_string(),
            content: b"hello".to_vec(),
            executable: false,
            sha256: "abc".to_string(),
        };
        let value = serde_json::to_value(&payload).expect("serialize payload");
        assert_eq!(value["content"], serde_json::json!("aGVsbG8="));
        let roundtrip: ReviewSkillFilePayload =
            serde_json::from_value(value).expect("deserialize payload");
        assert_eq!(roundtrip, payload);
    }
}
