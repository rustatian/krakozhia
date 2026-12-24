use crate::api::{
    AgentStatus, ReviewAuditDetailResponse, ReviewDetail, ReviewFinding, ReviewSummary,
    finding_matches_node_filter, run_effective_node_key,
};

use super::guards::{is_audit_findings_cleared, is_finding_visible_by_default};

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
        let was_cleared = self
            .detail
            .as_ref()
            .and_then(|d| d.latest_audit.as_ref())
            .is_some_and(|a| is_audit_findings_cleared(a.audit.status));
        if !detail.review.id.is_empty() {
            self.review_id = detail.review.id.clone();
        }
        self.detail = Some(detail);
        self.prune_stale_findings_node_filter();
        self.sync_finding_selection_after_update(was_cleared);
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
        let was_cleared = detail
            .latest_audit
            .as_ref()
            .is_some_and(|a| is_audit_findings_cleared(a.audit.status));
        detail.latest_audit = Some(audit_detail);
        self.prune_stale_findings_node_filter();
        self.sync_finding_selection_after_update(was_cleared);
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

    fn sync_finding_selection_after_update(&mut self, was_cleared: bool) {
        if self.show_hidden_findings {
            return;
        }
        let now_cleared = self
            .detail
            .as_ref()
            .and_then(|d| d.latest_audit.as_ref())
            .is_some_and(|a| is_audit_findings_cleared(a.audit.status));
        if !was_cleared && now_cleared {
            self.selected_finding_index = 0;
            self.detail_scroll = 0;
            return;
        }
        let visible_len = self.visible_finding_count();
        if visible_len == 0 {
            self.selected_finding_index = 0;
            self.detail_scroll = 0;
        } else if self.selected_finding_index >= visible_len {
            self.selected_finding_index = visible_len - 1;
            self.detail_scroll = 0;
        }
    }

    fn visible_finding_count(&self) -> usize {
        self.visible_findings_iter().count()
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
    use crate::api::{
        Review, ReviewAudit, ReviewAuditMode, ReviewAuditStatus, ReviewRevision, ReviewStatus,
        RevisionStatus, SnapshotOrigin,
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

    #[test]
    fn apply_audit_detail_resets_selection_and_scroll_when_findings_clear() {
        let mut state = DetailState::new("rev_1");
        state.apply_detail(make_detail(2, 2));
        state.selected_finding_index = 2;
        state.detail_scroll = 14;
        assert!(state.apply_audit_detail(make_audit_detail(
            "aud_1",
            "rev_1",
            2,
            ReviewAuditStatus::FixesApproved,
        )));
        assert_eq!(state.selected_finding_index, 0);
        assert_eq!(state.detail_scroll, 0);
    }

    #[test]
    fn apply_detail_resets_selection_and_scroll_when_findings_clear() {
        let mut state = DetailState::new("rev_1");
        let mut initial = make_detail(2, 2);
        initial.latest_audit = Some(make_audit_detail(
            "aud_1",
            "rev_1",
            2,
            ReviewAuditStatus::AwaitingHuman,
        ));
        state.apply_detail(initial);
        state.selected_finding_index = 2;
        state.detail_scroll = 11;

        let mut cleared = make_detail(2, 2);
        cleared.latest_audit = Some(make_audit_detail(
            "aud_1",
            "rev_1",
            2,
            ReviewAuditStatus::FixesApproved,
        ));
        state.apply_detail(cleared);
        assert_eq!(state.selected_finding_index, 0);
        assert_eq!(state.detail_scroll, 0);
    }
}
