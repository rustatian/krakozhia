use krakozhia_protocol::finding::ReviewFinding;
use krakozhia_protocol::review::ReviewDetail;

use super::guards::is_finding_visible_by_default;
use super::helpers::finding_matches_node_filter;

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
                    .any(|run| run.node_key.trim() == filter_key)
            });
        if !exists {
            self.findings_node_filter = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use krakozhia_protocol::audit::{ReviewAudit, ReviewAuditDetailResponse, ReviewAuditStatus};
    use krakozhia_protocol::finding::ReviewFindingTriageStatus;
    use krakozhia_protocol::review::Review;

    fn detail_with_findings(status: ReviewAuditStatus, count: i64) -> ReviewDetail {
        ReviewDetail {
            review: Review {
                id: "rev_1".to_string(),
                current_revision: 2,
                ..Default::default()
            },
            latest_audit: Some(ReviewAuditDetailResponse {
                audit: ReviewAudit {
                    id: "aud_1".to_string(),
                    review_id: "rev_1".to_string(),
                    revision: 2,
                    status,
                    ..Default::default()
                },
                runs: Vec::new(),
                findings: (1..=count)
                    .map(|id| ReviewFinding {
                        id,
                        node_key: "general".to_string(),
                        triage_status: ReviewFindingTriageStatus::Confirmed,
                        ..Default::default()
                    })
                    .collect(),
            }),
            ..Default::default()
        }
    }

    #[test]
    fn apply_detail_clamps_and_clears_selection_when_findings_change() {
        let mut state = DetailState::new("pending");
        state.apply_detail(detail_with_findings(ReviewAuditStatus::AwaitingHuman, 3));
        assert_eq!(state.review_id, "rev_1");
        assert_eq!(state.visible_findings_iter().count(), 3);
        state.selected_finding_index = 2;
        state.detail_scroll = 11;

        state.apply_detail(detail_with_findings(ReviewAuditStatus::FixesApproved, 3));
        assert_eq!(state.visible_findings_iter().count(), 0);
        assert_eq!(state.selected_finding_index, 0);
        assert_eq!(state.detail_scroll, 0);

        state.show_hidden_findings = true;
        state.apply_detail(detail_with_findings(ReviewAuditStatus::AwaitingHuman, 4));
        state.selected_finding_index = 3;
        state.detail_scroll = 9;
        state.apply_detail(detail_with_findings(ReviewAuditStatus::AwaitingHuman, 2));
        assert_eq!(state.selected_finding_index, 1);
        assert_eq!(state.detail_scroll, 0);
    }
}
