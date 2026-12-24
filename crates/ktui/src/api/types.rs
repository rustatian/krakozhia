pub use krakozhia_api::events::{
    AgentStatus, ReviewEvent, ReviewInitialState, StreamRole, WorkspaceActivityItem,
    WorkspaceActivityKind, WorkspaceDelta, WorkspaceDeltaChange, WorkspaceHealth,
    WorkspaceProjectSummary, WorkspaceSnapshot,
};
pub use krakozhia_api::types::{
    AuditPromptRecord, InjectedContextItem, Review, ReviewAudit, ReviewAuditDetailResponse,
    ReviewAuditGraphEdge, ReviewAuditMode, ReviewAuditNodeKind, ReviewAuditPromptPhase,
    ReviewAuditRun, ReviewAuditRunStatus, ReviewAuditStatus, ReviewAuditSummary, ReviewDetail,
    ReviewDiagram, ReviewDiagramEdge, ReviewDiagramGroup, ReviewDiagramNode,
    ReviewDiagramReference, ReviewFinding, ReviewFindingCategory, ReviewFindingHumanDecision,
    ReviewFindingLikelihood, ReviewFindingReference, ReviewFindingSeverity, ReviewFindingSide,
    ReviewFindingTriageStatus, ReviewRevision, ReviewRevisionInfo, ReviewStatus, ReviewSummary,
    ReviewTestEntry, RevisionStatus, ServerMeta, SnapshotOrigin, StoreStats,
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

/// Parameters for `POST /api/v1/reviews/{id}/audits`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartReviewAuditParams {
    pub review_id: String,
    pub revision: i32,
    pub mode: ReviewAuditMode,
    pub base_revision: i32,
    pub reviewers: Vec<String>,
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

/// Returns the wire query string value for `ReviewStatus`.
pub const fn review_status_str(status: ReviewStatus) -> &'static str {
    match status {
        ReviewStatus::Draft => "draft",
        ReviewStatus::Open => "open",
        ReviewStatus::ChangesRequested => "changes_requested",
        ReviewStatus::Approved => "approved",
        ReviewStatus::Archived => "archived",
    }
}
