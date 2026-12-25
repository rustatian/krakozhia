//! Review finding enums, persisted records, and raw reviewer finding inputs.

use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::is_zero_i32;

/// Cross-file code reference excerpt attached to a review finding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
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
