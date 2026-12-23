use crate::api::{ReviewAuditDetail, ReviewDetail, ReviewSummary};
use crate::pb;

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

/// Banner notifying the user that a newer revision is ready.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevisionNotice {
    pub revision: i32,
    pub message: String,
}

/// State owned by the active review detail workbench.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetailState {
    pub review_id: String,
    pub viewed_revision: i32,
    pub follow_latest: bool,
    pub active_tab: DetailTab,
    pub detail: Option<ReviewDetail>,
    pub selected_finding_index: usize,
    pub selected_graph_node_index: usize,
    pub findings_node_filter: Option<String>,
    pub findings_pane: FindingsPane,
    pub show_hidden_findings: bool,
    pub detail_scroll: usize,
    pub pending_revision_notice: Option<RevisionNotice>,
    pub agent_status: pb::AgentPresenceStatus,
    pub watchers: i32,
    pub loading: bool,
    pub busy: bool,
    pub error: Option<String>,
}

impl DetailState {
    /// Creates an empty detail state for `review_id` following the latest revision.
    pub fn new(review_id: impl Into<String>) -> Self {
        Self {
            review_id: review_id.into(),
            viewed_revision: 0,
            follow_latest: true,
            active_tab: DetailTab::Graph,
            detail: None,
            selected_finding_index: 0,
            selected_graph_node_index: 0,
            findings_node_filter: None,
            findings_pane: FindingsPane::List,
            show_hidden_findings: false,
            detail_scroll: 0,
            pending_revision_notice: None,
            agent_status: pb::AgentPresenceStatus::Unspecified,
            watchers: 0,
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

    /// Replaces the loaded detail and clears stale revision notices while following latest.
    pub fn apply_detail(&mut self, detail: ReviewDetail) {
        if !detail.review.id.is_empty() {
            self.review_id = detail.review.id.clone();
        }
        if detail.revision.revision > 0 {
            self.viewed_revision = detail.revision.revision;
        }
        if self.follow_latest {
            self.pending_revision_notice = None;
        }
        self.detail = Some(detail);
        self.prune_stale_findings_node_filter();
    }

    /// Applies an audit detail delta when it matches this review and viewed revision.
    pub fn apply_audit_detail(&mut self, audit_detail: ReviewAuditDetail) -> bool {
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
        true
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
                    .any(|run| run.effective_node_key() == filter_key)
            });
        if !exists {
            self.findings_node_filter = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::{ReviewAudit, ReviewInfo, ReviewRevision};

    #[test]
    fn new_detail_defaults_to_graph_and_follow_latest() {
        let state = DetailState::new("rev_1");
        assert_eq!(state.active_tab, DetailTab::Graph);
        assert!(state.follow_latest);
        assert_eq!(DetailTab::ALL.len(), 3);
    }

    #[test]
    fn apply_detail_updates_revision_and_clears_notice_only_when_following_latest() {
        let mut state = DetailState::new("rev_1");
        state.pending_revision_notice = Some(RevisionNotice {
            revision: 3,
            message: "New revision r3 is ready.".to_string(),
        });
        state.apply_detail(ReviewDetail {
            review: ReviewInfo {
                id: "rev_1".to_string(),
                current_revision: 3,
                ..Default::default()
            },
            revision: ReviewRevision {
                revision: 3,
                ..Default::default()
            },
            ..Default::default()
        });
        assert_eq!(state.viewed_revision, 3);
        assert!(state.pending_revision_notice.is_none());

        state.follow_latest = false;
        state.pending_revision_notice = Some(RevisionNotice {
            revision: 4,
            message: "New revision r4 is ready.".to_string(),
        });
        state.apply_detail(ReviewDetail {
            review: ReviewInfo {
                id: "rev_1".to_string(),
                current_revision: 4,
                ..Default::default()
            },
            revision: ReviewRevision {
                revision: 2,
                ..Default::default()
            },
            ..Default::default()
        });
        assert_eq!(state.viewed_revision, 2);
        assert_eq!(
            state
                .pending_revision_notice
                .as_ref()
                .map(|notice| notice.revision),
            Some(4)
        );
    }

    #[test]
    fn apply_audit_detail_rejects_mismatched_review_id_or_revision() {
        let mut state = DetailState::new("rev_1");
        state.apply_detail(ReviewDetail {
            review: ReviewInfo {
                id: "rev_1".to_string(),
                current_revision: 2,
                ..Default::default()
            },
            revision: ReviewRevision {
                revision: 2,
                ..Default::default()
            },
            ..Default::default()
        });

        let wrong_review = ReviewAuditDetail {
            audit: ReviewAudit {
                id: "aud_other".to_string(),
                review_id: "rev_2".to_string(),
                revision: 2,
                status: pb::AuditStatus::Reviewing,
                ..Default::default()
            },
            ..Default::default()
        };
        assert!(!state.apply_audit_detail(wrong_review));
        assert!(
            state
                .detail
                .as_ref()
                .and_then(|d| d.latest_audit.as_ref())
                .is_none()
        );

        let wrong_revision = ReviewAuditDetail {
            audit: ReviewAudit {
                id: "aud_old".to_string(),
                review_id: "rev_1".to_string(),
                revision: 1,
                status: pb::AuditStatus::Reviewing,
                ..Default::default()
            },
            ..Default::default()
        };
        assert!(!state.apply_audit_detail(wrong_revision));

        let matching = ReviewAuditDetail {
            audit: ReviewAudit {
                id: "aud_ok".to_string(),
                review_id: "rev_1".to_string(),
                revision: 2,
                status: pb::AuditStatus::Completed,
                ..Default::default()
            },
            ..Default::default()
        };
        assert!(state.apply_audit_detail(matching));
        assert_eq!(
            state
                .detail
                .as_ref()
                .and_then(|d| d.latest_audit.as_ref())
                .map(|a| a.audit.id.as_str()),
            Some("aud_ok")
        );
    }
}
