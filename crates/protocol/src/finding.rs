//! Review finding enums, persisted records, and raw reviewer finding inputs.

use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::error::ApiError;
use crate::is_zero_i32;

/// Cross-file code reference excerpt attached to a review finding.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReviewFindingReference {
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

/// Diff side anchor for hunks and findings.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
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

impl_str_enum!(ReviewFindingSide, "finding side", {
    After => "after",
    Before => "before",
    General => "general",
});

/// Finding severity level.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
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

impl_str_enum!(ReviewFindingSeverity, "finding severity", {
    Critical => "critical",
    High => "high",
    Medium => "medium",
    Low => "low",
});

impl ReviewFindingSeverity {
    /// Returns deterministic sort rank (`0` is highest severity).
    pub const fn rank(self) -> u8 {
        match self {
            Self::Critical => 0,
            Self::High => 1,
            Self::Medium => 2,
            Self::Low => 3,
        }
    }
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

impl_str_enum!(ReviewFindingLikelihood, "finding likelihood", {
    High => "high",
    Medium => "medium",
    Low => "low",
});

/// Finding category classification.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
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

impl_str_enum!(ReviewFindingCategory, "finding category", {
    Bug => "bug",
    Security => "security",
    Concurrency => "concurrency",
    DataLoss => "data_loss",
    Standards => "standards",
    Spec => "spec",
    Test => "test",
    Performance => "performance",
    Simplification => "simplification",
    DeadTest => "dead_test",
    Other => "other",
});

impl ReviewFindingCategory {
    /// Returns deterministic sort rank placing correctness and security defects first.
    pub const fn rank(self) -> u8 {
        match self {
            Self::Security => 0,
            Self::DataLoss => 1,
            Self::Concurrency => 2,
            Self::Bug => 3,
            Self::Spec => 4,
            Self::Performance => 5,
            Self::Test => 6,
            Self::DeadTest => 7,
            Self::Standards => 8,
            Self::Simplification => 9,
            Self::Other => 10,
        }
    }
}

/// Verification and dispute lifecycle state for a finding.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FindingVerificationStatus {
    /// Emitted by a finder and waiting for verification.
    #[default]
    Pending,
    /// Verified by an adversarial verifier worker against repository code.
    Verified,
    /// Dismissed by a verifier or deduplicator with proof.
    VerifierDismissed,
    /// Passed through without verification because the verifier batch failed.
    Unverified,
    /// Disputed by the local coding agent with runtime or test proof.
    Disputed,
    /// Dismissed by the human reviewer in `ktui`.
    HumanDismissed,
}

impl_str_enum!(FindingVerificationStatus, "verification status", {
    Pending => "pending",
    Verified => "verified",
    VerifierDismissed => "verifier_dismissed",
    Unverified => "unverified",
    Disputed => "disputed",
    HumanDismissed => "human_dismissed",
});

impl FindingVerificationStatus {
    /// Returns true when the finding is dismissed by either the verifier or human reviewer.
    pub const fn is_dismissed(self) -> bool {
        matches!(self, Self::VerifierDismissed | Self::HumanDismissed)
    }

    /// Returns true when the finding awaits human review or fix selection.
    pub const fn is_actionable(self) -> bool {
        matches!(self, Self::Verified | Self::Unverified | Self::Disputed)
    }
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

impl_str_enum!(ReviewFindingTriageStatus, "triage status", {
    Pending => "pending",
    Confirmed => "confirmed",
    Dismissed => "dismissed",
});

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

impl_str_enum!(ReviewFindingHumanDecision, "human decision", {
    Pending => "pending",
    Approved => "approved",
    Rejected => "rejected",
});

/// Structured finding with triage and human fix-queue state.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewFinding {
    pub id: i64,
    pub audit_id: String,
    pub review_id: String,
    pub revision: i32,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub node_key: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub found_by_nodes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor_verified: Option<bool>,
    /// Canonical finding identifier when deduplicated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duplicate_of_id: Option<i64>,
    pub severity: ReviewFindingSeverity,
    /// Original severity emitted by the finder when recalibrated by the verifier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_severity: Option<ReviewFindingSeverity>,
    pub likelihood: ReviewFindingLikelihood,
    pub category: ReviewFindingCategory,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub file_path: String,
    pub side: ReviewFindingSide,
    /// 1-based start line (`0` for general findings).
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub start_line: i32,
    /// 1-based end line (`0` for general findings).
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub end_line: i32,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub code_snippet: String,
    pub title: String,
    pub body_md: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub trigger_md: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub suggested_fix_md: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub references: Vec<ReviewFindingReference>,
    pub triage_status: ReviewFindingTriageStatus,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub main_agent_note: String,
    #[serde(default)]
    pub verification_status: FindingVerificationStatus,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub verifier_note: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub dispute_note: String,
    pub human_decision: ReviewFindingHumanDecision,
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub fixed_in_revision: i32,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Raw structured finding submitted by a reviewer worker.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RawFindingInput {
    /// Short title.
    pub title: String,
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

/// Validates and normalizes a repository-relative POSIX path without traversal.
pub fn normalize_review_path(raw: &str) -> Result<String, ApiError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ApiError::invalid_argument("file path is required"));
    }
    if trimmed.contains('\\') || trimmed.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(ApiError::invalid_argument(format!(
            "invalid file path \"{raw}\""
        )));
    }
    let bytes = trimmed.as_bytes();
    let is_drive_prefixed = bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
    if trimmed.starts_with('/') || is_drive_prefixed {
        return Err(ApiError::invalid_argument(format!(
            "file path \"{raw}\" must be repository-relative"
        )));
    }
    let mut stack = Vec::new();
    for seg in trimmed.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            if stack.pop().is_none() {
                return Err(ApiError::invalid_argument(format!(
                    "invalid relative file path \"{raw}\""
                )));
            }
            continue;
        }
        stack.push(seg);
    }
    if stack.is_empty() {
        return Err(ApiError::invalid_argument(format!(
            "invalid relative file path \"{raw}\""
        )));
    }
    Ok(stack.join("/"))
}

/// Validates cross-file code references attached to a finding without truncating excerpts.
pub fn normalize_code_references(
    refs: &[ReviewFindingReference],
) -> Result<Vec<ReviewFindingReference>, ApiError> {
    let mut out = Vec::with_capacity(refs.len());
    for item in refs {
        let file_path = item.file_path.trim();
        if file_path.is_empty() {
            continue;
        }
        let clean_path = normalize_review_path(file_path)?;
        let start_line = item.start_line.max(0);
        let end_line = if item.end_line > 0 {
            item.end_line.max(start_line)
        } else {
            start_line
        };
        out.push(ReviewFindingReference {
            file_path: clean_path,
            symbol: item.symbol.trim().to_string(),
            start_line,
            end_line,
            snippet: item.snippet.clone(),
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_review_path_validates_relative_paths() {
        assert_eq!(
            normalize_review_path("./src//lib.rs").unwrap(),
            "src/lib.rs"
        );
        assert!(normalize_review_path("").is_err());
        assert!(normalize_review_path("/etc/passwd").is_err());
        assert!(normalize_review_path("C:/Windows/win.ini").is_err());
        assert!(normalize_review_path("../secret").is_err());
        assert!(normalize_review_path("src\\lib.rs").is_err());
        assert!(normalize_review_path("src/a\nb.rs").is_err());
        assert!(normalize_review_path("src/a\rb.rs").is_err());
        assert!(normalize_review_path(".").is_err());
    }

    #[test]
    fn normalize_code_references_preserves_full_references_and_clamps_lines() {
        let long_snippet = "é".repeat(5000);
        let mut refs: Vec<ReviewFindingReference> = (0..15)
            .map(|i| ReviewFindingReference {
                file_path: format!("src/f{i}.rs"),
                symbol: " f ".to_string(),
                start_line: -1,
                end_line: 0,
                snippet: long_snippet.clone(),
            })
            .collect();
        refs.push(ReviewFindingReference {
            file_path: " ".to_string(),
            symbol: String::new(),
            start_line: 1,
            end_line: 1,
            snippet: String::new(),
        });
        let out = normalize_code_references(&refs).unwrap();
        assert_eq!(out.len(), 15);
        assert_eq!(out[0].symbol, "f");
        assert_eq!(out[0].start_line, 0);
        assert_eq!(out[0].end_line, 0);
        assert_eq!(out[0].snippet, long_snippet);
    }

    #[test]
    fn verification_status_and_severity_category_ranks_are_ordered() {
        use std::str::FromStr as _;

        let statuses = [
            (FindingVerificationStatus::Pending, false, false),
            (FindingVerificationStatus::Verified, false, true),
            (FindingVerificationStatus::VerifierDismissed, true, false),
            (FindingVerificationStatus::Unverified, false, true),
            (FindingVerificationStatus::Disputed, false, true),
            (FindingVerificationStatus::HumanDismissed, true, false),
        ];
        for (status, want_dismissed, want_actionable) in statuses {
            assert_eq!(
                FindingVerificationStatus::from_str(status.as_str()),
                Ok(status)
            );
            assert_eq!(status.is_dismissed(), want_dismissed, "{status}");
            assert_eq!(status.is_actionable(), want_actionable, "{status}");
        }
        assert!(ReviewFindingSeverity::Critical.rank() < ReviewFindingSeverity::High.rank());
        assert!(ReviewFindingSeverity::High.rank() < ReviewFindingSeverity::Medium.rank());
        assert!(ReviewFindingSeverity::Medium.rank() < ReviewFindingSeverity::Low.rank());
        assert!(ReviewFindingCategory::Security.rank() < ReviewFindingCategory::Bug.rank());
        assert!(ReviewFindingCategory::Bug.rank() < ReviewFindingCategory::Test.rank());
        assert!(ReviewFindingCategory::Test.rank() < ReviewFindingCategory::Simplification.rank());
    }
}
