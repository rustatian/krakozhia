//! Review, revision, file, diagram, and server metadata DTOs.

use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::audit::ReviewAuditDetailResponse;
use crate::audit::ReviewAuditSummary;
use crate::diff::DiffHunk;
use crate::is_zero_i32;

/// Maximum size in bytes for stored before or after file contents per file.
pub const MAX_REVIEW_FILE_BYTES: usize = 256 * 1024;
/// Maximum HTTP request and artifact body size in bytes (64 MiB).
pub const MAX_HTTP_BODY_BYTES: usize = 64 * 1024 * 1024;

/// Normalizes an `owner/repo` string (stripping trailing `.git`), returning empty on invalid input.
pub fn normalize_repo_full_name(raw: &str) -> String {
    let trimmed = raw.trim();
    let clean = trimmed.strip_suffix(".git").unwrap_or(trimmed);
    let Some((owner, repo)) = clean.split_once('/') else {
        return String::new();
    };
    if is_safe_repo_segment(owner) && is_safe_repo_segment(repo) {
        format!("{owner}/{repo}")
    } else {
        String::new()
    }
}

fn is_safe_repo_segment(seg: &str) -> bool {
    !seg.is_empty()
        && seg != "."
        && seg != ".."
        && seg
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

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

impl_str_enum!(ReviewStatus, "review status", {
    Draft => "draft",
    Open => "open",
    ChangesRequested => "changes_requested",
    Approved => "approved",
    Archived => "archived",
});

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

impl_str_enum!(RevisionStatus, "revision status", {
    Draft => "draft",
    Ready => "ready",
});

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

impl_str_enum!(SnapshotOrigin, "snapshot origin", {
    Commit => "commit",
    WorkingTree => "working_tree",
});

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

impl_str_enum!(FileChangeType, "change_type", {
    Added => "added",
    Modified => "modified",
    Deleted => "deleted",
    Renamed => "renamed",
    Context => "context",
});

/// Top-level metadata for a pre-push code review.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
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

/// Full metadata and notes for one review revision.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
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
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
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

/// Full review workbench response returned by `GET /api/v1/reviews/{id}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewDetail {
    /// Canonical review URL.
    pub url: String,
    /// Optional Temporal workflow URL for the newest audit.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub audit_workflow_url: String,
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

/// Changed-file descriptor stored inside `meta.json` of a full-repo revision snapshot.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevisionChangedFile {
    /// Repository-relative POSIX path.
    pub path: String,
    /// Previous path when renamed.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub old_path: String,
    /// Change classification.
    pub change_type: FileChangeType,
    /// Added line count.
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub added_lines: i32,
    /// Deleted line count.
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub deleted_lines: i32,
    /// Reason file contents were omitted (`lockfile`, `binary`, `too_large`, or `submodule`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub omitted_reason: String,
}

/// Metadata stored as `meta.json` inside `reviews/{review_id}/rev-{revision}.tar.zst`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevisionSnapshotMeta {
    /// Base commit SHA.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub base_sha: String,
    /// Head commit SHA.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub head_sha: String,
    /// Origin of this snapshot.
    #[serde(default)]
    pub snapshot_origin: SnapshotOrigin,
    /// Changed files captured in `diff.patch` and `before/`.
    #[serde(default)]
    pub changed_files: Vec<RevisionChangedFile>,
    /// Total tracked files packed under `repo/`.
    #[serde(default)]
    pub tracked_file_count: usize,
    /// Files skipped from `repo/` (binary, submodule, or over size limit).
    #[serde(default)]
    pub skipped_repo_files: usize,
}
