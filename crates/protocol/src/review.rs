//! Review, revision, file, diagram, and server metadata DTOs.

use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::audit::ReviewAuditDetailResponse;
use crate::audit::ReviewAuditSummary;
use crate::is_zero_i32;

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

/// Aggregate record counts returned by knowledge base store stats.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoreStats {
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

/// Summary row stored in Temporal Visibility memos and returned by `list_reviews`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewSummary {
    /// Core review record (with `design_doc_md` cleared for compact memos).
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

/// Full review workbench state returned by `ReviewWorkflow::get_state`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewDetail {
    /// Core review record.
    pub review: Review,
    /// Revision selector entries.
    #[serde(default)]
    pub revisions: Vec<ReviewRevisionInfo>,
    /// Selected revision details.
    pub revision: ReviewRevision,
    /// Optional newest audit detail.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_audit: Option<ReviewAuditDetailResponse>,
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

/// Metadata stored as `meta.json` inside `reviews/{review_id}/rev-{revision}-{attempt}.tar.zst`.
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
