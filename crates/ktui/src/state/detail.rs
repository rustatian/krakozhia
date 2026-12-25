use krakozhia_protocol::finding::ReviewFinding;
use krakozhia_protocol::review::ReviewDetail;

use super::guards::is_finding_visible_by_default;
use super::helpers::{finding_matches_node_filter, run_effective_node_key};

/// Tabs available on the review detail screen.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum DetailTab {
    #[default]
    Graph,
    Findings,
    Overview,
}

impl DetailTab {
    pub const ALL: [Self; 3] = [Self::Graph, Self::Findings, Self::Overview];

    /// Display label for the detail tab bar.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Graph => "Graph",
            Self::Findings => "Findings",
            Self::Overview => "Overview",
        }
    }
}

/// Active sub-window inside the `2:Findings` view.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum FindingsPane {
    #[default]
    List,
    Detail,
}

impl FindingsPane {
    /// Switches focus between the findings list and detail pane.
    pub const fn toggle(self) -> Self {
        match self {
            Self::List => Self::Detail,
            Self::Detail => Self::List,
        }
    }
}

/// State owned by the active review detail workbench.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetailState {
    pub review_id: String,
    pub active_tab: DetailTab,
    pub detail: Option<ReviewDetail>,
    pub selected_finding_index: usize,
    pub selected_graph_node_index: usize,
    pub findings_node_filter: Option<String>,
    pub findings_pane: FindingsPane,
    pub show_hidden_findings: bool,
    pub detail_scroll: usize,
    pub overview_scroll: usize,
}

impl DetailState {
    /// Creates an empty detail state for `review_id`.
    pub fn new(review_id: impl Into<String>) -> Self {
        Self {
            review_id: review_id.into(),
            active_tab: DetailTab::Graph,
            detail: None,
            selected_finding_index: 0,
            selected_graph_node_index: 0,
            findings_node_filter: None,
            findings_pane: FindingsPane::List,
            show_hidden_findings: false,
            detail_scroll: 0,
            overview_scroll: 0,
        }
    }

    /// Switches the active detail tab.
    pub fn select_tab(&mut self, tab: DetailTab) {
        if self.active_tab != tab {
            self.findings_pane = FindingsPane::List;
            self.active_tab = tab;
        }
    }

    /// Replaces the loaded detail, prunes stale node filters, and syncs finding selection.
    pub fn apply_detail(&mut self, detail: ReviewDetail) {
        if !detail.review.id.is_empty() {
            self.review_id = detail.review.id.clone();
        }
        self.detail = Some(detail);
        self.prune_stale_findings_node_filter();
        self.sync_finding_selection_after_update();
    }

    /// Iterates findings visible under the active audit status, node filter, and hidden toggle.
    pub fn visible_findings_iter(&self) -> impl Iterator<Item = &ReviewFinding> {
        let audit = self.detail.as_ref().and_then(|d| d.latest_audit.as_ref());
        let node_filter = self.findings_node_filter.as_deref();
        let show_hidden = self.show_hidden_findings;
        audit.into_iter().flat_map(move |audit| {
            let status = audit.audit.status;
            audit
                .findings
                .iter()
                .filter(move |finding| {
                    show_hidden || is_finding_visible_by_default(status, finding)
                })
                .filter(move |finding| {
                    node_filter.is_none_or(|key| finding_matches_node_filter(finding, key))
                })
        })
    }

    fn sync_finding_selection_after_update(&mut self) {
        let visible_len = self.visible_findings_iter().count();
        if visible_len == 0 {
            self.selected_finding_index = 0;
            self.detail_scroll = 0;
        } else if self.selected_finding_index >= visible_len {
            self.selected_finding_index = visible_len - 1;
            self.detail_scroll = 0;
        }
    }

    fn prune_stale_findings_node_filter(&mut self) {
        let Some(filter_key) = self.findings_node_filter.as_deref() else {
            return;
        };
        let exists = self
            .detail
            .as_ref()
            .and_then(|d| d.latest_audit.as_ref())
            .is_some_and(|audit| {
                audit
                    .runs
                    .iter()
                    .any(|run| run_effective_node_key(run) == filter_key)
            });
        if !exists {
            self.findings_node_filter = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use chrono::{DateTime, Utc};

    use super::*;
    use krakozhia_protocol::audit::{
        ReviewAudit, ReviewAuditDetailResponse, ReviewAuditMode, ReviewAuditStatus,
    };
    use krakozhia_protocol::finding::{
        ReviewFindingCategory, ReviewFindingHumanDecision, ReviewFindingLikelihood,
        ReviewFindingSeverity, ReviewFindingSide, ReviewFindingTriageStatus,
    };
    use krakozhia_protocol::review::{
        Review, ReviewRevision, ReviewStatus, RevisionStatus, SnapshotOrigin,
    };

    fn ts() -> DateTime<Utc> {
        DateTime::from_timestamp(1_000, 0).expect("ts")
    }

    fn make_detail(current_revision: i32, viewed_revision: i32) -> ReviewDetail {
        ReviewDetail {
            review: Review {
                id: "rev_1".to_string(),
                project: "krakozhia".to_string(),
                repo_full_name: String::new(),
                title: "Demo".to_string(),
                branch: String::new(),
                base_ref: String::new(),
                base_sha: String::new(),
                design_doc_md: String::new(),
                status: ReviewStatus::Open,
                current_revision,
                created_at: ts(),
                updated_at: ts(),
            },
            revisions: Vec::new(),
            revision: ReviewRevision {
                review_id: "rev_1".to_string(),
                revision: viewed_revision,
                base_sha: String::new(),
                head_sha: String::new(),
                summary_md: String::new(),
                step_summary_md: String::new(),
                tests: Vec::new(),
                snapshot_origin: SnapshotOrigin::Commit,
                status: RevisionStatus::Ready,
                source_agent: String::new(),
                created_at: ts(),
            },
            latest_audit: None,
        }
    }

    fn make_audit_detail(
        id: &str,
        review_id: &str,
        revision: i32,
        status: ReviewAuditStatus,
    ) -> ReviewAuditDetailResponse {
        ReviewAuditDetailResponse {
            audit: ReviewAudit {
                id: id.to_string(),
                review_id: review_id.to_string(),
                revision,
                mode: ReviewAuditMode::Full,
                base_revision: 0,
                reviewer_scope: krakozhia_protocol::audit::ReviewerScope::Both,
                workflow_id: String::new(),
                status,
                triage_summary_md: String::new(),
                error_message: String::new(),
                graph_edges: Vec::new(),
                created_at: ts(),
                updated_at: ts(),
            },
            runs: Vec::new(),
            findings: Vec::new(),
        }
    }

    #[test]
    fn new_detail_defaults_to_graph() {
        let state = DetailState::new("rev_1");
        assert_eq!(state.active_tab, DetailTab::Graph);
        assert_eq!(DetailTab::ALL.len(), 3);
    }

    #[test]
    fn apply_detail_updates_review_id_and_stores_detail() {
        let mut state = DetailState::new("pending");
        state.apply_detail(make_detail(3, 3));
        assert_eq!(state.review_id, "rev_1");
        assert_eq!(state.detail.as_ref().map(|d| d.revision.revision), Some(3));
    }

    fn make_actionable_finding(id: i64) -> ReviewFinding {
        ReviewFinding {
            id,
            audit_id: "aud_1".to_string(),
            review_id: "rev_1".to_string(),
            revision: 2,
            reviewer: "agy".to_string(),
            node_key: "agy".to_string(),
            found_by_nodes: Vec::new(),
            anchor_verified: None,
            duplicate_of_id: None,
            severity: ReviewFindingSeverity::Medium,
            likelihood: ReviewFindingLikelihood::Medium,
            category: ReviewFindingCategory::Other,
            file_path: "src/lib.rs".to_string(),
            side: ReviewFindingSide::After,
            start_line: 1,
            end_line: 1,
            code_snippet: String::new(),
            title: format!("Finding {id}"),
            body_md: String::new(),
            trigger_md: String::new(),
            suggested_fix_md: String::new(),
            references: Vec::new(),
            triage_status: ReviewFindingTriageStatus::Confirmed,
            main_agent_note: String::new(),
            human_decision: ReviewFindingHumanDecision::Pending,
            fixed_in_revision: 0,
            created_at: ts(),
            updated_at: ts(),
        }
    }

    #[test]
    fn apply_detail_resets_selection_and_scroll_when_findings_clear() {
        for cleared_status in [
            ReviewAuditStatus::FixesApproved,
            ReviewAuditStatus::Completed,
        ] {
            let mut state = DetailState::new("rev_1");
            let mut initial = make_detail(2, 2);
            let mut initial_audit =
                make_audit_detail("aud_1", "rev_1", 2, ReviewAuditStatus::AwaitingHuman);
            initial_audit.findings = (1..=3).map(make_actionable_finding).collect();
            initial.latest_audit = Some(initial_audit);
            state.apply_detail(initial);
            assert_eq!(state.visible_findings_iter().count(), 3);
            state.selected_finding_index = 2;
            state.detail_scroll = 11;

            let mut cleared = make_detail(2, 2);
            let mut cleared_audit = make_audit_detail("aud_1", "rev_1", 2, cleared_status);
            cleared_audit.findings = (1..=3).map(make_actionable_finding).collect();
            cleared.latest_audit = Some(cleared_audit);
            state.apply_detail(cleared);
            assert_eq!(state.visible_findings_iter().count(), 0);
            assert_eq!(state.selected_finding_index, 0);
            assert_eq!(state.detail_scroll, 0);
        }
    }

    #[test]
    fn sync_finding_selection_clamps_on_shrink_in_default_and_hidden_modes() {
        let detail_with = |status: ReviewAuditStatus, count: i64| {
            let mut detail = make_detail(2, 2);
            let mut audit = make_audit_detail("aud_1", "rev_1", 2, status);
            audit.findings = (1..=count).map(make_actionable_finding).collect();
            detail.latest_audit = Some(audit);
            detail
        };

        let mut state = DetailState::new("rev_1");
        state.apply_detail(detail_with(ReviewAuditStatus::AwaitingHuman, 3));
        state.selected_finding_index = 2;
        state.detail_scroll = 9;
        state.apply_detail(detail_with(ReviewAuditStatus::AwaitingHuman, 1));
        assert_eq!(state.selected_finding_index, 0);
        assert_eq!(state.detail_scroll, 0);

        let mut hidden = DetailState::new("rev_1");
        hidden.show_hidden_findings = true;
        hidden.apply_detail(detail_with(ReviewAuditStatus::AwaitingHuman, 3));
        hidden.selected_finding_index = 2;
        hidden.detail_scroll = 7;
        hidden.apply_detail(detail_with(ReviewAuditStatus::FixesApproved, 3));
        assert_eq!(hidden.selected_finding_index, 2);
        assert_eq!(hidden.detail_scroll, 7);

        hidden.apply_detail(detail_with(ReviewAuditStatus::AwaitingHuman, 4));
        hidden.selected_finding_index = 3;
        hidden.detail_scroll = 12;
        hidden.apply_detail(detail_with(ReviewAuditStatus::AwaitingHuman, 2));
        assert_eq!(hidden.selected_finding_index, 1);
        assert_eq!(hidden.detail_scroll, 0);

        hidden.apply_detail(detail_with(ReviewAuditStatus::AwaitingHuman, 0));
        assert_eq!(hidden.selected_finding_index, 0);
        assert_eq!(hidden.detail_scroll, 0);
    }
}
