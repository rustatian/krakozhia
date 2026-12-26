use krakozhia_protocol::audit::ReviewAuditStatus;
use krakozhia_protocol::finding::{
    ReviewFinding, ReviewFindingHumanDecision, ReviewFindingTriageStatus,
};
use krakozhia_protocol::review::{ReviewDetail, ReviewStatus, ReviewSummary};

pub fn is_blocking_audit_status(status: ReviewAuditStatus) -> bool {
    matches!(
        status,
        ReviewAuditStatus::Reviewing | ReviewAuditStatus::AwaitingTriage
    )
}

pub(super) fn finding_matches_node_filter(finding: &ReviewFinding, filter_node_key: &str) -> bool {
    finding.node_key.trim() == filter_node_key
        || finding
            .found_by_nodes
            .iter()
            .any(|node| node.trim() == filter_node_key)
}

pub(super) fn is_actionable_finding(finding: &ReviewFinding) -> bool {
    finding.duplicate_of_id.is_none()
        && finding.fixed_in_revision == 0
        && (finding.triage_status != ReviewFindingTriageStatus::Dismissed
            || finding.human_decision == ReviewFindingHumanDecision::Approved)
}

pub fn sorted_confirmed_finding_ids(findings: &[ReviewFinding]) -> Vec<i64> {
    let mut ids: Vec<i64> = findings
        .iter()
        .filter(|f| {
            is_actionable_finding(f) && f.triage_status == ReviewFindingTriageStatus::Confirmed
        })
        .map(|f| f.id)
        .collect();
    ids.sort_unstable();
    ids
}

pub(crate) fn is_audit_findings_cleared(status: ReviewAuditStatus) -> bool {
    matches!(
        status,
        ReviewAuditStatus::FixesApproved | ReviewAuditStatus::Completed
    )
}

pub(crate) fn is_finding_visible_by_default(
    audit_status: ReviewAuditStatus,
    finding: &ReviewFinding,
) -> bool {
    !is_audit_findings_cleared(audit_status) && is_actionable_finding(finding)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendConfirmedBlock {
    Info(&'static str),
    Warning(&'static str),
}

pub fn send_confirmed_block_reason(
    review_status: ReviewStatus,
    audit_status: ReviewAuditStatus,
    confirmed_count: usize,
) -> Option<SendConfirmedBlock> {
    if is_audit_findings_cleared(audit_status) {
        return Some(SendConfirmedBlock::Info("Fix plan already sent."));
    }
    if is_blocking_audit_status(audit_status) {
        return Some(SendConfirmedBlock::Warning(
            "Wait for audit triage before sending.",
        ));
    }
    if review_status.is_closed() {
        return Some(SendConfirmedBlock::Warning(
            "Cannot send findings for a closed review.",
        ));
    }
    if audit_status != ReviewAuditStatus::AwaitingHuman {
        return Some(SendConfirmedBlock::Info(
            "Audit is not ready to send findings.",
        ));
    }
    if confirmed_count == 0 {
        return Some(SendConfirmedBlock::Info("No confirmed findings to send."));
    }
    None
}

fn current_rev_audit_approve_block(
    current_revision: i32,
    audit_revision: i32,
    status: ReviewAuditStatus,
) -> Option<&'static str> {
    if audit_revision != current_revision {
        return None;
    }
    if is_blocking_audit_status(status) {
        return Some("Wait for the running audit before approving.");
    }
    if status == ReviewAuditStatus::FixesApproved {
        return Some("Wait for the approved fixes revision before approving.");
    }
    None
}

pub(super) fn can_approve_detail(detail: &ReviewDetail) -> bool {
    !detail.review.status.is_closed()
        && detail
            .latest_audit
            .as_ref()
            .and_then(|a| {
                current_rev_audit_approve_block(
                    detail.review.current_revision,
                    a.audit.revision,
                    a.audit.status,
                )
            })
            .is_none()
}

pub fn approve_summary_disabled_reason(summary: &ReviewSummary) -> Option<&'static str> {
    if summary.review.status.is_closed() {
        return Some("Review is already closed.");
    }
    summary.audit_summary.as_ref().and_then(|audit| {
        current_rev_audit_approve_block(
            summary.review.current_revision,
            audit.revision,
            audit.status,
        )
    })
}

pub(crate) fn can_approve_summary(summary: &ReviewSummary) -> bool {
    approve_summary_disabled_reason(summary).is_none()
}

#[cfg(test)]
mod tests {
    use super::*;
    use krakozhia_protocol::audit::{ReviewAudit, ReviewAuditDetailResponse, ReviewAuditSummary};
    use krakozhia_protocol::review::Review;

    fn make_finding(
        id: i64,
        triage_status: ReviewFindingTriageStatus,
        human_decision: ReviewFindingHumanDecision,
        duplicate_of_id: Option<i64>,
        fixed_in_revision: i32,
    ) -> ReviewFinding {
        ReviewFinding {
            id,
            triage_status,
            human_decision,
            duplicate_of_id,
            fixed_in_revision,
            ..Default::default()
        }
    }

    #[test]
    fn sorted_confirmed_finding_ids_and_actionable_visibility() {
        let findings = [
            make_finding(
                15,
                ReviewFindingTriageStatus::Confirmed,
                ReviewFindingHumanDecision::Pending,
                None,
                0,
            ),
            make_finding(
                3,
                ReviewFindingTriageStatus::Pending,
                ReviewFindingHumanDecision::Pending,
                None,
                0,
            ),
            make_finding(
                4,
                ReviewFindingTriageStatus::Dismissed,
                ReviewFindingHumanDecision::Pending,
                None,
                0,
            ),
            make_finding(
                5,
                ReviewFindingTriageStatus::Confirmed,
                ReviewFindingHumanDecision::Pending,
                Some(15),
                0,
            ),
            make_finding(
                6,
                ReviewFindingTriageStatus::Confirmed,
                ReviewFindingHumanDecision::Pending,
                None,
                2,
            ),
            make_finding(
                10,
                ReviewFindingTriageStatus::Confirmed,
                ReviewFindingHumanDecision::Pending,
                None,
                0,
            ),
            make_finding(
                12,
                ReviewFindingTriageStatus::Dismissed,
                ReviewFindingHumanDecision::Approved,
                None,
                0,
            ),
        ];
        assert_eq!(sorted_confirmed_finding_ids(&findings), vec![10, 15]);
        assert!(is_actionable_finding(&findings[6]));
        assert!(is_finding_visible_by_default(
            ReviewAuditStatus::AwaitingHuman,
            &findings[0]
        ));
        assert!(!is_finding_visible_by_default(
            ReviewAuditStatus::FixesApproved,
            &findings[0]
        ));
        assert!(!is_finding_visible_by_default(
            ReviewAuditStatus::Completed,
            &findings[0]
        ));
    }

    #[test]
    fn send_confirmed_block_reason_precedence() {
        let cases = [
            (
                "reviewing",
                ReviewStatus::Open,
                ReviewAuditStatus::Reviewing,
                1,
                Some(SendConfirmedBlock::Warning(
                    "Wait for audit triage before sending.",
                )),
            ),
            (
                "awaiting triage beats closed",
                ReviewStatus::Approved,
                ReviewAuditStatus::AwaitingTriage,
                1,
                Some(SendConfirmedBlock::Warning(
                    "Wait for audit triage before sending.",
                )),
            ),
            (
                "awaiting human ready",
                ReviewStatus::Open,
                ReviewAuditStatus::AwaitingHuman,
                1,
                None,
            ),
            (
                "zero confirmed",
                ReviewStatus::Open,
                ReviewAuditStatus::AwaitingHuman,
                0,
                Some(SendConfirmedBlock::Info("No confirmed findings to send.")),
            ),
            (
                "fixes approved beats closed",
                ReviewStatus::Approved,
                ReviewAuditStatus::FixesApproved,
                1,
                Some(SendConfirmedBlock::Info("Fix plan already sent.")),
            ),
            (
                "closed beats failed",
                ReviewStatus::Approved,
                ReviewAuditStatus::Failed,
                1,
                Some(SendConfirmedBlock::Warning(
                    "Cannot send findings for a closed review.",
                )),
            ),
            (
                "failed open",
                ReviewStatus::Open,
                ReviewAuditStatus::Failed,
                1,
                Some(SendConfirmedBlock::Info(
                    "Audit is not ready to send findings.",
                )),
            ),
        ];
        for (name, review_status, audit_status, confirmed, expected) in cases {
            assert_eq!(
                send_confirmed_block_reason(review_status, audit_status, confirmed),
                expected,
                "{name}"
            );
        }
    }

    #[test]
    fn approve_guards_check_current_revision_and_status() {
        let cases = [
            (
                "completed audit on current rev allows approve",
                ReviewStatus::Open,
                2,
                Some((2, ReviewAuditStatus::Completed)),
                None,
                true,
            ),
            (
                "archived review beats blocking audit",
                ReviewStatus::Archived,
                2,
                Some((2, ReviewAuditStatus::Reviewing)),
                Some("Review is already closed."),
                false,
            ),
            (
                "archived review with completed audit blocks approve",
                ReviewStatus::Archived,
                2,
                Some((2, ReviewAuditStatus::Completed)),
                Some("Review is already closed."),
                false,
            ),
            (
                "archived review without audit blocks approve",
                ReviewStatus::Archived,
                2,
                None,
                Some("Review is already closed."),
                false,
            ),
            (
                "approved review with completed audit blocks approve",
                ReviewStatus::Approved,
                2,
                Some((2, ReviewAuditStatus::Completed)),
                Some("Review is already closed."),
                false,
            ),
            (
                "approved review without audit blocks approve",
                ReviewStatus::Approved,
                2,
                None,
                Some("Review is already closed."),
                false,
            ),
            (
                "blocking audit on current rev blocks approve",
                ReviewStatus::Open,
                2,
                Some((2, ReviewAuditStatus::AwaitingTriage)),
                Some("Wait for the running audit before approving."),
                false,
            ),
            (
                "fixes approved on current rev blocks approve",
                ReviewStatus::Open,
                2,
                Some((2, ReviewAuditStatus::FixesApproved)),
                Some("Wait for the approved fixes revision before approving."),
                false,
            ),
            (
                "stale audit on older rev does not block current rev",
                ReviewStatus::Open,
                2,
                Some((1, ReviewAuditStatus::FixesApproved)),
                None,
                true,
            ),
        ];
        for (
            name,
            status,
            current_revision,
            audit_info,
            expected_summary_reason,
            expected_allowed,
        ) in cases
        {
            let detail = ReviewDetail {
                review: Review {
                    status,
                    current_revision,
                    ..Default::default()
                },
                latest_audit: audit_info.map(|(rev, st)| ReviewAuditDetailResponse {
                    audit: ReviewAudit {
                        revision: rev,
                        status: st,
                        ..Default::default()
                    },
                    ..Default::default()
                }),
                ..Default::default()
            };
            assert_eq!(can_approve_detail(&detail), expected_allowed, "{name}");

            let summary = ReviewSummary {
                review: Review {
                    status,
                    current_revision,
                    ..Default::default()
                },
                audit_summary: audit_info.map(|(rev, st)| ReviewAuditSummary {
                    revision: rev,
                    status: st,
                    ..Default::default()
                }),
                ..Default::default()
            };
            assert_eq!(
                approve_summary_disabled_reason(&summary),
                expected_summary_reason,
                "{name}"
            );
            assert_eq!(can_approve_summary(&summary), expected_allowed, "{name}");
        }
    }
}
