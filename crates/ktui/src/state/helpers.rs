use std::cmp::{Ordering, Reverse};

use krakozhia_protocol::audit::ReviewAuditRun;
use krakozhia_protocol::finding::ReviewFinding;
use krakozhia_protocol::review::{ReviewStatus, ReviewSummary};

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
    use krakozhia_protocol::review::{Review, RevisionStatus};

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
            summary("open_b", ReviewStatus::Open, 200),
            summary("open_a", ReviewStatus::Open, 200),
        ];
        rows.sort_by(cmp_review_summary_desc);
        let ids: Vec<&str> = rows.iter().map(|r| r.review.id.as_str()).collect();
        assert_eq!(ids, vec!["open_a", "open_b", "open_old", "appr", "arch"]);
    }
}
