use krakozhia_client::{finding_matches_node_filter, run_effective_node_key};
use krakozhia_protocol::audit::ReviewAuditDetailResponse;
use krakozhia_protocol::events::AgentStatus;
use krakozhia_protocol::finding::ReviewFinding;
use krakozhia_protocol::review::{ReviewDetail, ReviewSummary};

use super::guards::is_finding_visible_by_default;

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
    pub agent_status: Option<AgentStatus>,
    pub watchers: i32,
    pub(crate) stream_disconnected: bool,
    pub loading: bool,
    pub busy: bool,
    pub error: Option<String>,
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
            agent_status: None,
            watchers: 0,
            stream_disconnected: false,
            loading: false,
            busy: false,
            error: None,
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

    /// Applies an audit detail delta when it matches this review and viewed revision.
    pub fn apply_audit_detail(&mut self, audit_detail: ReviewAuditDetailResponse) -> bool {
        let Some(detail) = &mut self.detail else {
            return false;
        };
        let matches_review = audit_detail.audit.review_id == detail.review.id;
        let matches_revision = audit_detail.audit.revision == detail.revision.revision;
        if !matches_review || !matches_revision {
            return false;
        }
        detail.latest_audit = Some(audit_detail);
        self.prune_stale_findings_node_filter();
        self.sync_finding_selection_after_update();
        true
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

    /// Applies a review summary delta when it matches this review and current revision.
    pub fn apply_review_summary_delta(&mut self, summary: ReviewSummary) -> bool {
        let Some(detail) = &mut self.detail else {
            return false;
        };
        if summary.review.id != detail.review.id
            || (summary.review.current_revision > 0
                && summary.review.current_revision != detail.review.current_revision)
        {
            return false;
        }
        detail.review = summary.review;
        true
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
    use krakozhia_protocol::audit::{ReviewAudit, ReviewAuditMode, ReviewAuditStatus};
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
            url: String::new(),
            audit_workflow_url: String::new(),
            temporal_ui_url: String::new(),
            agent_online: false,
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
                impact_md: String::new(),
                tests: Vec::new(),
                diagram: None,
                diagram_mermaid: String::new(),
                guidance_from_revision: 0,
                snapshot_origin: SnapshotOrigin::Commit,
                status: RevisionStatus::Ready,
                source_agent: String::new(),
                created_at: ts(),
            },
            files: Vec::new(),
            files_meta: Vec::new(),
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
                workflow_run_id: String::new(),
                status,
                triage_summary_md: String::new(),
                error_message: String::new(),
                graph_edges: Vec::new(),
                created_at: ts(),
                updated_at: ts(),
            },
            runs: Vec::new(),
            findings: Vec::new(),
            workflow_url: String::new(),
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

    #[test]
    fn apply_audit_detail_rejects_mismatched_review_id_or_revision() {
        let mut state = DetailState::new("rev_1");
        state.apply_detail(make_detail(2, 2));

        assert!(!state.apply_audit_detail(make_audit_detail(
            "aud_other",
            "rev_2",
            2,
            ReviewAuditStatus::Reviewing,
        )));
        assert!(
            state
                .detail
                .as_ref()
                .and_then(|d| d.latest_audit.as_ref())
                .is_none()
        );

        assert!(!state.apply_audit_detail(make_audit_detail(
            "aud_old",
            "rev_1",
            1,
            ReviewAuditStatus::Reviewing,
        )));

        assert!(state.apply_audit_detail(make_audit_detail(
            "aud_ok",
            "rev_1",
            2,
            ReviewAuditStatus::Completed,
        )));
        assert_eq!(
            state
                .detail
                .as_ref()
                .and_then(|d| d.latest_audit.as_ref())
                .map(|a| a.audit.id.as_str()),
            Some("aud_ok")
        );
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
    fn apply_audit_detail_resets_selection_and_scroll_when_findings_clear() {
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
            state.detail_scroll = 14;

            let mut cleared_audit = make_audit_detail("aud_1", "rev_1", 2, cleared_status);
            cleared_audit.findings = (1..=3).map(make_actionable_finding).collect();
            assert!(state.apply_audit_detail(cleared_audit));
            assert_eq!(state.visible_findings_iter().count(), 0);
            assert_eq!(state.selected_finding_index, 0);
            assert_eq!(state.detail_scroll, 0);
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
        // Default mode: shrinking from 3 to 1 clamps index 2 -> 0 and resets scroll.
        let mut state = DetailState::new("rev_1");
        let mut initial = make_detail(2, 2);
        let mut audit = make_audit_detail("aud_1", "rev_1", 2, ReviewAuditStatus::AwaitingHuman);
        audit.findings = (1..=3).map(make_actionable_finding).collect();
        initial.latest_audit = Some(audit);
        state.apply_detail(initial);
        state.selected_finding_index = 2;
        state.detail_scroll = 9;

        let mut shrunk = make_audit_detail("aud_1", "rev_1", 2, ReviewAuditStatus::AwaitingHuman);
        shrunk.findings = vec![make_actionable_finding(1)];
        assert!(state.apply_audit_detail(shrunk));
        assert_eq!(state.selected_finding_index, 0);
        assert_eq!(state.detail_scroll, 0);

        // Hidden mode: clearing status with same 3 findings keeps index and scroll.
        let mut hidden = DetailState::new("rev_1");
        hidden.show_hidden_findings = true;
        let mut hidden_initial = make_detail(2, 2);
        let mut hidden_audit =
            make_audit_detail("aud_1", "rev_1", 2, ReviewAuditStatus::AwaitingHuman);
        hidden_audit.findings = (1..=3).map(make_actionable_finding).collect();
        hidden_initial.latest_audit = Some(hidden_audit);
        hidden.apply_detail(hidden_initial);
        hidden.selected_finding_index = 2;
        hidden.detail_scroll = 7;

        let mut hidden_cleared =
            make_audit_detail("aud_1", "rev_1", 2, ReviewAuditStatus::FixesApproved);
        hidden_cleared.findings = (1..=3).map(make_actionable_finding).collect();
        assert!(hidden.apply_audit_detail(hidden_cleared));
        assert_eq!(hidden.selected_finding_index, 2);
        assert_eq!(hidden.detail_scroll, 7);

        // Hidden mode: shrinking from 4 to 2 clamps index 3 -> 1 and resets scroll.
        let mut four_audit =
            make_audit_detail("aud_1", "rev_1", 2, ReviewAuditStatus::AwaitingHuman);
        four_audit.findings = (1..=4).map(make_actionable_finding).collect();
        assert!(hidden.apply_audit_detail(four_audit));
        hidden.selected_finding_index = 3;
        hidden.detail_scroll = 12;

        let mut two_audit =
            make_audit_detail("aud_1", "rev_1", 2, ReviewAuditStatus::AwaitingHuman);
        two_audit.findings = (1..=2).map(make_actionable_finding).collect();
        assert!(hidden.apply_audit_detail(two_audit));
        assert_eq!(hidden.selected_finding_index, 1);
        assert_eq!(hidden.detail_scroll, 0);

        // Hidden mode: shrinking from 2 to 0 resets index and scroll to 0.
        let empty_audit = make_audit_detail("aud_1", "rev_1", 2, ReviewAuditStatus::AwaitingHuman);
        assert!(hidden.apply_audit_detail(empty_audit));
        assert_eq!(hidden.selected_finding_index, 0);
        assert_eq!(hidden.detail_scroll, 0);
    }
}
