//! Knowledge base review history sync, search, and analytics DTOs.

use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::audit::ReviewAuditDetailResponse;
use crate::finding::{
    FindingVerificationStatus, ReviewFindingCategory, ReviewFindingHumanDecision,
    ReviewFindingSeverity,
};
use crate::is_zero_i32;
use crate::review::{Review, ReviewRevision};

/// Internal HTTP path on `krakozhia-kb` accepting idempotent review history sync payloads.
pub const KB_REVIEW_SYNC_PATH: &str = "/internal/reviews/sync";

/// Full structured review snapshot posted by `krakozhia-workflow` to `krakozhia-kb`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct KbReviewSyncPayload {
    pub review: Review,
    #[serde(default)]
    pub file_count: i32,
    #[serde(default)]
    pub added_lines: i32,
    #[serde(default)]
    pub deleted_lines: i32,
    #[serde(default)]
    pub revisions: Vec<ReviewRevision>,
    #[serde(default)]
    pub audits: Vec<ReviewAuditDetailResponse>,
}

/// Summary returned by `krakozhia-kb` after persisting a review sync payload.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct KbReviewSyncResponse {
    #[serde(default)]
    pub review_id: String,
    #[serde(default)]
    pub project_slug: String,
    #[serde(default)]
    pub revisions_synced: usize,
    #[serde(default)]
    pub audits_synced: usize,
    #[serde(default)]
    pub findings_synced: usize,
    #[serde(default)]
    pub embedded_findings: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

/// Request payload for `kb_get_review`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GetKbReviewRequest {
    /// Review identifier (for example `rev-a1b2c3d4e5f6`).
    pub review_id: String,
}

/// Complete persisted review history returned by `kb_get_review`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct KbReviewDetailResponse {
    pub review: Review,
    pub project_slug: String,
    pub file_count: i32,
    pub added_lines: i32,
    pub deleted_lines: i32,
    #[serde(default)]
    pub revisions: Vec<ReviewRevision>,
    #[serde(default)]
    pub audits: Vec<ReviewAuditDetailResponse>,
}

/// Request payload for `kb_search_reviews`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SearchKbReviewsRequest {
    /// Optional semantic and lexical search query over titles, bodies, verifier notes, and dispute proofs.
    #[serde(default)]
    pub query: String,
    /// Optional project slug filter.
    #[serde(default)]
    pub project_slug: Option<String>,
    /// Optional finding category filter.
    #[serde(default)]
    pub category: Option<ReviewFindingCategory>,
    /// Optional calibrated severity filter.
    #[serde(default)]
    pub severity: Option<ReviewFindingSeverity>,
    /// Optional verification status filter.
    #[serde(default)]
    pub verification_status: Option<FindingVerificationStatus>,
    /// Optional specialist or finder node key filter (for example `correctness-security`).
    #[serde(default)]
    pub node_key: Option<String>,
    /// Optional maximum number of hits to return.
    #[serde(default)]
    pub limit: Option<i64>,
}

/// Ranked review finding match returned by `kb_search_reviews`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KbReviewSearchHit {
    pub review_id: String,
    pub project_slug: String,
    pub review_title: String,
    pub finding_id: i64,
    pub audit_id: String,
    pub revision: i32,
    pub node_key: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub found_by_nodes: Vec<String>,
    pub category: ReviewFindingCategory,
    pub severity: ReviewFindingSeverity,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_severity: Option<ReviewFindingSeverity>,
    pub verification_status: FindingVerificationStatus,
    pub human_decision: ReviewFindingHumanDecision,
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub fixed_in_revision: i32,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub file_path: String,
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub start_line: i32,
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub end_line: i32,
    pub title: String,
    pub body_md: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub verifier_note: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub dispute_note: String,
    pub score: f64,
    pub created_at: DateTime<Utc>,
}

/// Response returned by `kb_search_reviews`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct KbReviewSearchResponse {
    pub hits: Vec<KbReviewSearchHit>,
    pub used_embeddings: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

/// Request payload for `kb_review_stats`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct KbReviewStatsRequest {
    /// Optional project slug filter.
    #[serde(default)]
    pub project_slug: Option<String>,
    /// Optional lookback window in days (all history when omitted).
    #[serde(default)]
    pub days: Option<i64>,
}

/// Aggregated finding and resolution metrics for one slice (overall, project, lens, category, or severity).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct KbReviewBucketStats {
    pub key: String,
    pub total_primary_findings: i64,
    pub verified_count: i64,
    pub verifier_dismissed_count: i64,
    pub unverified_count: i64,
    pub disputed_count: i64,
    pub human_dismissed_count: i64,
    pub approved_fix_count: i64,
    pub fixed_count: i64,
    pub resolution_rate: f64,
    pub verifier_dismissal_rate: f64,
    pub dispute_escape_rate: f64,
}

impl KbReviewBucketStats {
    /// Recomputes derived rate fields from raw counts.
    pub fn compute_rates(&mut self) {
        let verified_denominator =
            self.verified_count + self.disputed_count + self.human_dismissed_count;
        self.resolution_rate = ratio(
            self.fixed_count,
            verified_denominator + self.unverified_count,
        );
        self.verifier_dismissal_rate =
            ratio(self.verifier_dismissed_count, self.total_primary_findings);
        self.dispute_escape_rate = ratio(
            self.disputed_count + self.human_dismissed_count,
            verified_denominator,
        );
    }
}

fn ratio(numerator: i64, denominator: i64) -> f64 {
    if denominator <= 0 {
        0.0
    } else {
        numerator as f64 / denominator as f64
    }
}

/// Review quality and resolution analytics returned by `kb_review_stats`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct KbReviewStatsResponse {
    pub total_reviews: i64,
    pub approved_reviews: i64,
    pub mean_revisions_to_approval: f64,
    pub overall: KbReviewBucketStats,
    #[serde(default)]
    pub by_project: Vec<KbReviewBucketStats>,
    #[serde(default)]
    pub by_node: Vec<KbReviewBucketStats>,
    #[serde(default)]
    pub by_category: Vec<KbReviewBucketStats>,
    #[serde(default)]
    pub by_severity: Vec<KbReviewBucketStats>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bucket_stats_compute_rates_handles_zero_and_normal_denominators() {
        let mut empty = KbReviewBucketStats::default();
        empty.compute_rates();
        assert_eq!(empty.resolution_rate, 0.0);
        assert_eq!(empty.verifier_dismissal_rate, 0.0);
        assert_eq!(empty.dispute_escape_rate, 0.0);

        let mut populated = KbReviewBucketStats {
            key: "overall".to_string(),
            total_primary_findings: 20,
            verified_count: 8,
            verifier_dismissed_count: 8,
            unverified_count: 2,
            disputed_count: 1,
            human_dismissed_count: 1,
            approved_fix_count: 9,
            fixed_count: 9,
            ..Default::default()
        };
        populated.compute_rates();
        assert!((populated.resolution_rate - 0.75).abs() < 1e-9);
        assert!((populated.verifier_dismissal_rate - 0.4).abs() < 1e-9);
        assert!((populated.dispute_escape_rate - 0.2).abs() < 1e-9);
    }
}
