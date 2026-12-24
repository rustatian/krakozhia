use std::cmp::{Ordering, Reverse};

pub use krakozhia_api::events::{
    AgentStatus, ReviewEvent, ReviewInitialState, StreamRole, WorkspaceActivityItem,
    WorkspaceActivityKind, WorkspaceDelta, WorkspaceDeltaChange, WorkspaceHealth,
    WorkspaceProjectSummary, WorkspaceSnapshot,
};
pub use krakozhia_api::types::{
    Review, ReviewAudit, ReviewAuditDetailResponse, ReviewAuditGraphEdge, ReviewAuditMode,
    ReviewAuditNodeKind, ReviewAuditRun, ReviewAuditRunStatus, ReviewAuditStatus,
    ReviewAuditSummary, ReviewDetail, ReviewDiagram, ReviewDiagramEdge, ReviewDiagramGroup,
    ReviewDiagramNode, ReviewDiagramReference, ReviewFinding, ReviewFindingCategory,
    ReviewFindingHumanDecision, ReviewFindingLikelihood, ReviewFindingReference,
    ReviewFindingSeverity, ReviewFindingSide, ReviewFindingTriageStatus, ReviewRevision,
    ReviewRevisionInfo, ReviewStatus, ReviewSummary, ReviewTestEntry, RevisionStatus,
    SnapshotOrigin, StoreStats,
};

/// Parameters for `GET /api/v1/workspace/events`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkspaceRequest {
    pub reviews_limit: i64,
    pub activity_limit: i64,
}

/// Decoded payload emitted by `GET /api/v1/workspace/events`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkspaceStreamItem {
    Snapshot(Box<WorkspaceSnapshot>),
    Delta(Box<WorkspaceDelta>),
}

/// Decoded item delivered on `GET /api/v1/reviews/{id}/events`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReviewStreamItem {
    InitialState(ReviewInitialState),
    Event(Box<ReviewEvent>),
}

/// Parameters for `GET /api/v1/reviews`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ListReviewsFilter {
    pub project: String,
    pub status: Option<ReviewStatus>,
    pub all_statuses: bool,
    pub limit: i64,
}

/// Parameters for `GET /api/v1/reviews/{id}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GetReviewParams {
    pub review_id: String,
    pub revision: i32,
    pub include_files: bool,
}

impl GetReviewParams {
    /// Creates metadata-only `GetReview` parameters to avoid fetching file contents.
    pub fn metadata(review_id: impl Into<String>, revision: i32) -> Self {
        Self {
            review_id: review_id.into(),
            revision,
            include_files: false,
        }
    }
}

/// Parameters for `POST /api/v1/reviews/{id}/fix-plan`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubmitFixPlanParams {
    pub review_id: String,
    pub audit_id: String,
    pub approved_finding_ids: Vec<i64>,
    pub use_queued: bool,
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

/// Returns true when the finding originates from `filter_node_key` or lists it in `found_by_nodes`.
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

    use super::*;

    fn make_summary(id: &str, status: ReviewStatus, updated_secs: i64) -> ReviewSummary {
        ReviewSummary {
            url: String::new(),
            review: Review {
                id: id.to_string(),
                project: "p".to_string(),
                repo_full_name: String::new(),
                title: id.to_string(),
                branch: String::new(),
                base_ref: String::new(),
                base_sha: String::new(),
                design_doc_md: String::new(),
                status,
                current_revision: 1,
                created_at: DateTime::<Utc>::from_timestamp(100, 0).expect("ts"),
                updated_at: DateTime::<Utc>::from_timestamp(updated_secs, 0).expect("ts"),
            },
            file_count: 0,
            added_lines: 0,
            deleted_lines: 0,
            latest_revision_status: RevisionStatus::Ready,
            audit_summary: None,
        }
    }

    #[test]
    fn cmp_review_summary_desc_groups_active_before_approved_before_archived() {
        let mut rows = [
            make_summary("arch_new", ReviewStatus::Archived, 900),
            make_summary("appr_new", ReviewStatus::Approved, 800),
            make_summary("open_old", ReviewStatus::Open, 100),
            make_summary("draft_mid", ReviewStatus::Draft, 300),
            make_summary("chng_tie_b", ReviewStatus::ChangesRequested, 200),
            make_summary("open_tie_a", ReviewStatus::Open, 200),
            make_summary("appr_old", ReviewStatus::Approved, 500),
            make_summary("arch_old", ReviewStatus::Archived, 400),
        ];
        rows.sort_by(cmp_review_summary_desc);
        let ids: Vec<&str> = rows.iter().map(|r| r.review.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "draft_mid",
                "chng_tie_b",
                "open_tie_a",
                "open_old",
                "appr_new",
                "appr_old",
                "arch_new",
                "arch_old",
            ]
        );
        assert_eq!(review_status_sort_rank(ReviewStatus::Open), 0);
        assert_eq!(review_status_sort_rank(ReviewStatus::ChangesRequested), 0);
        assert_eq!(review_status_sort_rank(ReviewStatus::Draft), 0);
        assert_eq!(review_status_sort_rank(ReviewStatus::Approved), 1);
        assert_eq!(review_status_sort_rank(ReviewStatus::Archived), 2);
    }
}
