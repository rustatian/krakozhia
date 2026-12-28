use krakozhia_protocol::finding::{FindingVerificationStatus, ReviewFinding};
use krakozhia_protocol::review::ReviewDetail;

use super::guards::{
    finding_matches_node_filter, is_audit_findings_cleared, is_dismissable_finding,
    is_finding_visible_by_default,
};

/// Counts actionable primary unfixed findings relevant to `S:Send Queue`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ActionableSendCounts {
    pub total: usize,
    pub verified: usize,
    pub unverified: usize,
    pub disputed: usize,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum DetailTab {
    #[default]
    Phases,
    Findings,
    Overview,
}

impl DetailTab {
    pub const ALL: [Self; 3] = [Self::Phases, Self::Findings, Self::Overview];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Phases => "Phases",
            Self::Findings => "Findings",
            Self::Overview => "Overview",
        }
    }

    pub const fn compact_label(self) -> &'static str {
        match self {
            Self::Phases => "Phases",
            Self::Findings => "Find",
            Self::Overview => "Info",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum FindingsPane {
    #[default]
    List,
    Detail,
}

impl FindingsPane {
    pub const fn toggle(self) -> Self {
        match self {
            Self::List => Self::Detail,
            Self::Detail => Self::List,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetailState {
    pub review_id: String,
    pub active_tab: DetailTab,
    pub detail: Option<ReviewDetail>,
    pub warnings: Vec<String>,
    pub selected_finding_index: usize,
    pub selected_phase_node_index: usize,
    pub findings_node_filter: Option<String>,
    pub findings_pane: FindingsPane,
    pub show_hidden_findings: bool,
    pub detail_scroll: usize,
    pub overview_scroll: usize,
}

impl DetailState {
    pub fn new(review_id: impl Into<String>) -> Self {
        Self {
            review_id: review_id.into(),
            active_tab: DetailTab::Phases,
            detail: None,
            warnings: Vec::new(),
            selected_finding_index: 0,
            selected_phase_node_index: 0,
            findings_node_filter: None,
            findings_pane: FindingsPane::List,
            show_hidden_findings: false,
            detail_scroll: 0,
            overview_scroll: 0,
        }
    }

    pub fn select_tab(&mut self, tab: DetailTab) {
        if self.active_tab != tab {
            self.findings_pane = FindingsPane::List;
            self.active_tab = tab;
        }
    }

    /// Replaces loaded detail, prunes stale node filters, and clamps selection.
    pub fn apply_detail(&mut self, detail: ReviewDetail) {
        if !detail.review.id.is_empty() {
            self.review_id = detail.review.id.clone();
        }
        self.detail = Some(detail);
        self.prune_stale_findings_node_filter();
        self.sync_finding_selection_after_update();
    }

    /// Iterates findings visible under the current audit status, node filter, and hidden toggle.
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

    /// Returns the currently selected visible finding, if any.
    pub fn selected_visible_finding(&self) -> Option<&ReviewFinding> {
        let mut last = None;
        for (idx, finding) in self.visible_findings_iter().enumerate() {
            if idx == self.selected_finding_index {
                return Some(finding);
            }
            last = Some(finding);
        }
        last
    }

    /// Counts actionable verified, unverified, and disputed findings for the loaded audit.
    pub fn actionable_send_counts(&self) -> ActionableSendCounts {
        let mut counts = ActionableSendCounts::default();
        let Some(audit) = self.detail.as_ref().and_then(|d| d.latest_audit.as_ref()) else {
            return counts;
        };
        if is_audit_findings_cleared(audit.audit.status) {
            return counts;
        }
        for finding in &audit.findings {
            if !is_dismissable_finding(finding) {
                continue;
            }
            match finding.verification_status {
                FindingVerificationStatus::Verified => {
                    counts.verified += 1;
                    counts.total += 1;
                }
                FindingVerificationStatus::Unverified => {
                    counts.unverified += 1;
                    counts.total += 1;
                }
                FindingVerificationStatus::Disputed => {
                    counts.disputed += 1;
                    counts.total += 1;
                }
                FindingVerificationStatus::Pending
                | FindingVerificationStatus::VerifierDismissed
                | FindingVerificationStatus::HumanDismissed => {}
            }
        }
        counts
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
                        verification_status: FindingVerificationStatus::Verified,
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

    #[test]
    fn actionable_send_counts_filters_statuses_and_cleared_audits() {
        let make_finding =
            |id, verification_status, duplicate_of_id, fixed_in_revision| ReviewFinding {
                id,
                node_key: "general".to_string(),
                verification_status,
                duplicate_of_id,
                fixed_in_revision,
                ..Default::default()
            };
        let state_with_audit = |status, findings| {
            let mut state = DetailState::new("rev_1");
            state.apply_detail(ReviewDetail {
                review: Review {
                    id: "rev_1".to_string(),
                    current_revision: 1,
                    ..Default::default()
                },
                latest_audit: Some(ReviewAuditDetailResponse {
                    audit: ReviewAudit {
                        id: "aud_1".to_string(),
                        review_id: "rev_1".to_string(),
                        revision: 1,
                        status,
                        ..Default::default()
                    },
                    runs: Vec::new(),
                    findings,
                }),
                ..Default::default()
            });
            state
        };

        let findings = vec![
            make_finding(1, FindingVerificationStatus::Verified, None, 0),
            make_finding(2, FindingVerificationStatus::Unverified, None, 0),
            make_finding(3, FindingVerificationStatus::Disputed, None, 0),
            make_finding(4, FindingVerificationStatus::VerifierDismissed, None, 0),
            make_finding(5, FindingVerificationStatus::Verified, Some(1), 0),
            make_finding(6, FindingVerificationStatus::Verified, None, 2),
        ];

        let active = state_with_audit(ReviewAuditStatus::AwaitingHuman, findings.clone());
        assert_eq!(
            active.actionable_send_counts(),
            ActionableSendCounts {
                total: 3,
                verified: 1,
                unverified: 1,
                disputed: 1,
            }
        );

        for cleared in [
            ReviewAuditStatus::FixesApproved,
            ReviewAuditStatus::Completed,
        ] {
            let state = state_with_audit(cleared, findings.clone());
            assert_eq!(
                state.actionable_send_counts(),
                ActionableSendCounts::default(),
                "{cleared:?}"
            );
        }
    }
}
