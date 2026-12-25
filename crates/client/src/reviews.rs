//! Review HTTP endpoints and shared sorting and run-label view helpers.

use std::cmp::{Ordering, Reverse};

use krakozhia_protocol::audit::ReviewAuditRun;
use krakozhia_protocol::finding::ReviewFinding;
use krakozhia_protocol::review::{
    AddRevisionRequest, CreateReviewRequest, CreateReviewResponse, Review, ReviewDetail,
    ReviewStatus, ReviewSummary, UpdateReviewStatusRequest,
};
use krakozhia_protocol::url::encode_path_segment;

use crate::error::ClientError;
use crate::http::{
    KrakozhiaClient, append_query_params, decode_bounded_json, ensure_success, push_non_empty,
};

/// Filter parameters for single-request `GET /api/v1/reviews`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ListReviewsParams {
    /// Optional project scope filter.
    pub project: Option<String>,
    /// Optional status filter (`None` or `"all"` requests all statuses).
    pub status: Option<String>,
    /// Include archived reviews when `status` is `None` or `"all"`.
    pub include_archived: bool,
    /// Maximum number of reviews to return.
    pub limit: i64,
}

/// Parameters for `GET /api/v1/reviews/{id}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GetReviewParams {
    /// Review identifier.
    pub review_id: String,
    /// Revision number (`0` selects the current revision).
    pub revision: i32,
    /// Include full file contents when true.
    pub include_files: bool,
}

impl GetReviewParams {
    /// Creates metadata-only `GetReview` parameters.
    pub fn metadata(review_id: impl Into<String>, revision: i32) -> Self {
        Self {
            review_id: review_id.into(),
            revision,
            include_files: false,
        }
    }
}

impl KrakozhiaClient {
    /// Sends `POST /api/v1/reviews`.
    pub async fn create_review(
        &self,
        req: &CreateReviewRequest,
    ) -> Result<CreateReviewResponse, ClientError> {
        let url = format!("{}/api/v1/reviews", self.base_url);
        let resp = self.http.post(url).json(req).send().await?;
        decode_bounded_json(resp).await
    }

    /// Sends `POST /api/v1/reviews/{id}/revisions`.
    pub async fn add_review_revision(
        &self,
        review_id: &str,
        req: &AddRevisionRequest,
    ) -> Result<CreateReviewResponse, ClientError> {
        let url = format!(
            "{}/api/v1/reviews/{}/revisions",
            self.base_url,
            encode_path_segment(review_id)
        );
        let resp = self.http.post(url).json(req).send().await?;
        decode_bounded_json(resp).await
    }

    /// Sends a single `GET /api/v1/reviews` request.
    pub async fn list_reviews(
        &self,
        params: &ListReviewsParams,
    ) -> Result<Vec<ReviewSummary>, ClientError> {
        let mut query = Vec::new();
        push_non_empty(&mut query, "project", params.project.as_deref());
        let raw_status = params
            .status
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty());
        match raw_status {
            Some(status) if status.eq_ignore_ascii_case("all") => {
                query.push(("status", "all".to_string()));
                query.push(("include_archived", "true".to_string()));
            }
            Some(status) => {
                query.push(("status", status.to_string()));
            }
            None => {
                if params.include_archived {
                    query.push(("include_archived", "true".to_string()));
                }
            }
        }
        if params.limit > 0 {
            query.push(("limit", params.limit.to_string()));
        }
        let url = append_query_params(&format!("{}/api/v1/reviews", self.base_url), &query);
        let resp = self.http.get(url).send().await?;
        decode_bounded_json(resp).await
    }

    /// Sends `GET /api/v1/reviews/{id}`.
    pub async fn get_review(&self, params: &GetReviewParams) -> Result<ReviewDetail, ClientError> {
        let mut query = vec![(
            "include_files",
            if params.include_files {
                "true"
            } else {
                "false"
            }
            .to_string(),
        )];
        if params.revision > 0 {
            query.push(("revision", params.revision.to_string()));
        }
        let url = append_query_params(
            &format!(
                "{}/api/v1/reviews/{}",
                self.base_url,
                encode_path_segment(&params.review_id)
            ),
            &query,
        );
        let resp = self.http.get(url).send().await?;
        decode_bounded_json(resp).await
    }

    /// Sends `PATCH /api/v1/reviews/{id}/status`.
    pub async fn update_review_status(
        &self,
        review_id: &str,
        status: ReviewStatus,
        expected_revision: i32,
    ) -> Result<Review, ClientError> {
        let url = format!(
            "{}/api/v1/reviews/{}/status",
            self.base_url,
            encode_path_segment(review_id)
        );
        let body = UpdateReviewStatusRequest {
            status,
            expected_revision: (expected_revision > 0).then_some(expected_revision),
        };
        let resp = self.http.patch(url).json(&body).send().await?;
        decode_bounded_json(resp).await
    }

    /// Sends `DELETE /api/v1/reviews/{id}`.
    pub async fn delete_review(&self, review_id: &str) -> Result<(), ClientError> {
        let url = format!(
            "{}/api/v1/reviews/{}",
            self.base_url,
            encode_path_segment(review_id)
        );
        let resp = self.http.delete(url).send().await?;
        ensure_success(resp).await?;
        Ok(())
    }
}

/// Returns the trimmed `node_key`, falling back to `reviewer` for legacy runs.
pub fn run_effective_node_key(run: &ReviewAuditRun) -> &str {
    let key = run.node_key.trim();
    if key.is_empty() {
        run.reviewer.trim()
    } else {
        key
    }
}

/// Returns the trimmed display `label`, falling back to `run_effective_node_key`.
pub fn run_display_label(run: &ReviewAuditRun) -> &str {
    let lbl = run.label.trim();
    if lbl.is_empty() {
        run_effective_node_key(run)
    } else {
        lbl
    }
}

/// Returns the trimmed `node_key`, falling back to `reviewer` for legacy findings.
pub fn finding_effective_node_key(finding: &ReviewFinding) -> &str {
    let key = finding.node_key.trim();
    if key.is_empty() {
        finding.reviewer.trim()
    } else {
        key
    }
}

/// Returns true when `finding` originates from `filter_node_key` or lists it in `found_by_nodes`.
pub fn finding_matches_node_filter(finding: &ReviewFinding, filter_node_key: &str) -> bool {
    finding_effective_node_key(finding) == filter_node_key
        || finding
            .found_by_nodes
            .iter()
            .any(|node| node.trim() == filter_node_key)
}

const fn review_status_sort_rank(status: ReviewStatus) -> u8 {
    match status {
        ReviewStatus::Open | ReviewStatus::ChangesRequested | ReviewStatus::Draft => 0,
        ReviewStatus::Approved => 1,
        ReviewStatus::Archived => 2,
    }
}

/// Orders reviews by status tier (`active`, `approved`, `archived`), then `updated_at DESC, id ASC`.
pub fn cmp_review_summary_desc(a: &ReviewSummary, b: &ReviewSummary) -> Ordering {
    review_status_sort_rank(a.review.status)
        .cmp(&review_status_sort_rank(b.review.status))
        .then_with(|| Reverse(a.review.updated_at).cmp(&Reverse(b.review.updated_at)))
        .then_with(|| a.review.id.cmp(&b.review.id))
}

#[cfg(test)]
mod tests {
    use chrono::{DateTime, Utc};
    use krakozhia_protocol::review::RevisionStatus;

    use super::*;

    fn summary(id: &str, status: ReviewStatus, updated_secs: i64) -> ReviewSummary {
        ReviewSummary {
            url: String::new(),
            review: Review {
                id: id.to_string(),
                project: "p".to_string(),
                title: id.to_string(),
                status,
                current_revision: 1,
                created_at: DateTime::<Utc>::from_timestamp(100, 0).unwrap(),
                updated_at: DateTime::<Utc>::from_timestamp(updated_secs, 0).unwrap(),
                ..Review::default()
            },
            file_count: 0,
            added_lines: 0,
            deleted_lines: 0,
            latest_revision_status: RevisionStatus::Ready,
            audit_summary: None,
        }
    }

    #[test]
    fn cmp_review_summary_desc_orders_tiers_and_timestamps() {
        let mut rows = [
            summary("arch", ReviewStatus::Archived, 900),
            summary("appr", ReviewStatus::Approved, 800),
            summary("open_old", ReviewStatus::Open, 100),
            summary("draft_new", ReviewStatus::Draft, 300),
            summary("chng_b", ReviewStatus::ChangesRequested, 200),
            summary("open_a", ReviewStatus::Open, 200),
        ];
        rows.sort_by(cmp_review_summary_desc);
        let ids: Vec<&str> = rows.iter().map(|r| r.review.id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["draft_new", "chng_b", "open_a", "open_old", "appr", "arch"]
        );
    }
}
