use std::cmp::{Ordering, Reverse};

use krakozhia_protocol::audit::ReviewAuditRun;
use krakozhia_protocol::finding::ReviewFinding;
use krakozhia_protocol::review::{ReviewStatus, ReviewSummary};

/// Returns the trimmed display `label`, or `node_key` when `label` is empty.
pub fn run_display_label(run: &ReviewAuditRun) -> &str {
    let lbl = run.label.trim();
    if lbl.is_empty() {
        run.node_key.trim()
    } else {
        lbl
    }
}

/// Returns true when `finding` originates from `filter_node_key` or lists it in `found_by_nodes`.
pub fn finding_matches_node_filter(finding: &ReviewFinding, filter_node_key: &str) -> bool {
    finding.node_key.trim() == filter_node_key
        || finding
            .found_by_nodes
            .iter()
            .any(|node| node.trim() == filter_node_key)
}

const fn review_status_sort_rank(status: ReviewStatus) -> u8 {
    match status {
        ReviewStatus::Open | ReviewStatus::ChangesRequested => 0,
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
    use krakozhia_protocol::review::Review;

    use super::*;

    fn summary(id: &str, status: ReviewStatus, updated_secs: i64) -> ReviewSummary {
        ReviewSummary {
            review: Review {
                id: id.to_string(),
                status,
                current_revision: 1,
                updated_at: DateTime::<Utc>::from_timestamp(updated_secs, 0).expect("ts"),
                ..Default::default()
            },
            ..Default::default()
        }
    }

    #[test]
    fn cmp_review_summary_desc_orders_tiers_and_timestamps() {
        let mut rows = [
            summary("arch", ReviewStatus::Archived, 900),
            summary("appr", ReviewStatus::Approved, 800),
            summary("open_old", ReviewStatus::Open, 100),
            summary("open_b", ReviewStatus::Open, 200),
            summary("open_a", ReviewStatus::Open, 200),
        ];
        rows.sort_by(cmp_review_summary_desc);
        let ids: Vec<&str> = rows.iter().map(|r| r.review.id.as_str()).collect();
        assert_eq!(ids, vec!["open_a", "open_b", "open_old", "appr", "arch"]);
    }
}
