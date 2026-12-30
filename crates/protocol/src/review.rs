//! Review, revision, and snapshot metadata DTOs.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::audit::{ReviewAuditDetailResponse, ReviewAuditSummary};
use crate::is_zero_i32;
use crate::temporal::AuditManifestGate;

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

/// Code review lifecycle state.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewStatus {
    /// Review is ready for human inspection.
    #[default]
    Open,
    /// Human approved the review.
    Approved,
}

impl_str_enum!(ReviewStatus, "review status", {
    Open => "open",
    Approved => "approved",
});

impl ReviewStatus {
    /// Returns true when the review is approved.
    pub const fn is_closed(self) -> bool {
        matches!(self, Self::Approved)
    }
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
}

impl_str_enum!(FileChangeType, "change_type", {
    Added => "added",
    Modified => "modified",
    Deleted => "deleted",
    Renamed => "renamed",
});

/// Top-level metadata for a pre-push code review.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Review {
    pub id: String,
    pub project: String,
    /// Optional `owner/repo` slug.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub repo_full_name: String,
    pub title: String,
    #[serde(default)]
    pub branch: String,
    #[serde(default)]
    pub base_ref: String,
    #[serde(default)]
    pub base_sha: String,
    pub status: ReviewStatus,
    pub current_revision: i32,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Compact descriptor for one uploaded review revision.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewRevisionInfo {
    /// 1-based revision number.
    pub revision: i32,
    pub head_sha: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub step_summary_md: String,
    pub created_at: DateTime<Utc>,
}

/// Full metadata and notes for one review revision.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewRevision {
    pub review_id: String,
    /// 1-based revision number.
    pub revision: i32,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub base_sha: String,
    pub head_sha: String,
    #[serde(default)]
    pub summary_md: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub step_summary_md: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub snapshot_key: String,
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub file_count: i32,
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub added_lines: i32,
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub deleted_lines: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate: Option<AuditManifestGate>,
    pub created_at: DateTime<Utc>,
}

/// Summary row stored in Temporal Visibility memos and returned by `list_reviews`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewSummary {
    pub review: Review,
    pub file_count: i32,
    pub added_lines: i32,
    pub deleted_lines: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audit_summary: Option<ReviewAuditSummary>,
    /// True when `ReviewWorkflowState::warnings` is non-empty.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub has_warnings: bool,
}

/// Full review workbench state returned by `ReviewWorkflow::get_state`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewDetail {
    pub review: Review,
    #[serde(default)]
    pub revisions: Vec<ReviewRevisionInfo>,
    pub revision: ReviewRevision,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_audit: Option<ReviewAuditDetailResponse>,
}

/// Changed-file descriptor stored inside `meta.json` of a full-repo revision snapshot.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevisionChangedFile {
    pub path: String,
    /// Previous path when renamed.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub old_path: String,
    pub change_type: FileChangeType,
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub added_lines: i32,
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub deleted_lines: i32,
    /// Reason file contents were omitted (`binary`, `too_large`, `submodule`, or `untrusted_config`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub omitted_reason: String,
}

/// Metadata stored as `meta.json` inside `reviews/{review_id}/rev-{revision}-{attempt}.tar.zst`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevisionSnapshotMeta {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub base_sha: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub head_sha: String,
    /// Previous revision head SHA when `delta.patch` is included in this snapshot.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub prior_head_sha: String,
    #[serde(default)]
    pub changed_files: Vec<RevisionChangedFile>,
    /// Files changed between `prior_head_sha` and `head_sha` in delta snapshots.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub delta_changed_files: Vec<RevisionChangedFile>,
    #[serde(default)]
    pub tracked_file_count: usize,
    #[serde(default)]
    pub skipped_repo_files: usize,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn review_status_is_closed_matches_terminal_states() {
        let cases = [(ReviewStatus::Open, false), (ReviewStatus::Approved, true)];
        for (status, expected) in cases {
            assert_eq!(status.is_closed(), expected, "{status}");
        }
    }

    #[test]
    fn review_summary_has_warnings_omits_false_and_round_trips_true() {
        let clean = ReviewSummary::default();
        let json = serde_json::to_string(&clean).expect("serialize clean summary");
        assert!(!json.contains("has_warnings"));
        let decoded: ReviewSummary =
            serde_json::from_str(&json).expect("deserialize clean summary");
        assert!(!decoded.has_warnings);

        let warned = ReviewSummary {
            has_warnings: true,
            ..Default::default()
        };
        let encoded = serde_json::to_string(&warned).expect("serialize warned summary");
        let round_tripped: ReviewSummary =
            serde_json::from_str(&encoded).expect("deserialize warned summary");
        assert!(round_tripped.has_warnings);
    }

    #[test]
    fn review_revision_eval_fields_default_omit_and_round_trip() {
        let now = Utc::now();
        let legacy_json = serde_json::json!({
            "review_id": "rev-1",
            "revision": 1,
            "base_sha": "aaa",
            "head_sha": "bbb",
            "summary_md": "initial",
            "created_at": now,
        });
        let legacy: ReviewRevision =
            serde_json::from_value(legacy_json).expect("deserialize legacy revision");
        assert_eq!(legacy.snapshot_key, "");
        assert_eq!(legacy.file_count, 0);
        assert_eq!(legacy.added_lines, 0);
        assert_eq!(legacy.deleted_lines, 0);
        assert!(legacy.gate.is_none());

        let encoded_legacy = serde_json::to_string(&legacy).expect("serialize default revision");
        for omitted in [
            "snapshot_key",
            "file_count",
            "added_lines",
            "deleted_lines",
            "gate",
        ] {
            assert!(
                !encoded_legacy.contains(omitted),
                "default field {omitted} must be omitted: {encoded_legacy}"
            );
        }

        let populated = ReviewRevision {
            review_id: "rev-1".to_string(),
            revision: 2,
            base_sha: "aaa".to_string(),
            head_sha: "ccc".to_string(),
            summary_md: String::new(),
            step_summary_md: "Fixed bug".to_string(),
            snapshot_key: "reviews/rev-1/rev-2-abcdef012345.tar.zst".to_string(),
            file_count: 3,
            added_lines: 42,
            deleted_lines: 7,
            gate: Some(AuditManifestGate {
                non_doc_files: 2,
                changed_lines: 49,
                has_perf: true,
                total_touched_paths: 3,
                touched_paths: vec!["src/lib.rs".to_string()],
                languages: vec!["rust".to_string()],
                ..Default::default()
            }),
            created_at: now,
        };
        let encoded = serde_json::to_string(&populated).expect("serialize populated revision");
        let decoded: ReviewRevision =
            serde_json::from_str(&encoded).expect("deserialize populated revision");
        assert_eq!(decoded, populated);
    }
}
