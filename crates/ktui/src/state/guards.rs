use krakozhia_protocol::audit::ReviewAuditStatus;
use krakozhia_protocol::finding::{ReviewFinding, ReviewFindingHumanDecision};
use krakozhia_protocol::review::{ReviewDetail, ReviewStatus, ReviewSummary};

pub fn is_blocking_audit_status(status: ReviewAuditStatus) -> bool {
    status == ReviewAuditStatus::Reviewing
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
        && (finding.verification_status.is_actionable()
            || finding.human_decision == ReviewFindingHumanDecision::Approved)
}

pub fn is_dismissable_finding(finding: &ReviewFinding) -> bool {
    dismiss_finding_disabled_reason(finding).is_none()
}

pub fn dismiss_finding_disabled_reason(finding: &ReviewFinding) -> Option<&'static str> {
    if finding.duplicate_of_id.is_some() {
        return Some("Cannot dismiss a duplicate finding; dismiss its primary finding.");
    }
    if finding.fixed_in_revision > 0 {
        return Some("Finding is already marked fixed.");
    }
    match finding.verification_status {
        krakozhia_protocol::finding::FindingVerificationStatus::Verified
        | krakozhia_protocol::finding::FindingVerificationStatus::Unverified => None,
        krakozhia_protocol::finding::FindingVerificationStatus::VerifierDismissed
        | krakozhia_protocol::finding::FindingVerificationStatus::HumanDismissed => {
            Some("Selected finding is already dismissed.")
        }
        krakozhia_protocol::finding::FindingVerificationStatus::Pending => {
            Some("Cannot dismiss a pending unverified finding.")
        }
    }
}

pub fn sorted_actionable_finding_ids(findings: &[ReviewFinding]) -> Vec<i64> {
    let mut ids: Vec<i64> = findings
        .iter()
        .filter(|f| is_dismissable_finding(f))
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
pub enum SendQueueBlock {
    Info(&'static str),
    Warning(&'static str),
}

pub fn send_queue_block_reason(
    review_status: ReviewStatus,
    audit_status: ReviewAuditStatus,
    actionable_count: usize,
) -> Option<SendQueueBlock> {
    if is_audit_findings_cleared(audit_status) {
        return Some(SendQueueBlock::Info("Fix queue already sent."));
    }
    if is_blocking_audit_status(audit_status) {
        return Some(SendQueueBlock::Warning(
            "Wait for the running audit before sending.",
        ));
    }
    if review_status.is_closed() {
        return Some(SendQueueBlock::Warning(
            "Cannot send findings for a closed review.",
        ));
    }
    if audit_status != ReviewAuditStatus::AwaitingHuman {
        return Some(SendQueueBlock::Info("Audit is not ready to send findings."));
    }
    if actionable_count == 0 {
        return Some(SendQueueBlock::Info("No actionable findings to send."));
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

pub(crate) fn summary_awaits_human_action(summary: &ReviewSummary) -> bool {
    approve_summary_disabled_reason(summary).is_none()
        && !summary
            .audit_summary
            .as_ref()
            .is_some_and(|audit| audit.status == ReviewAuditStatus::FixesApproved)
}

#[cfg(test)]
mod tests {
    use super::*;
    use krakozhia_protocol::audit::{ReviewAudit, ReviewAuditDetailResponse, ReviewAuditSummary};
    use krakozhia_protocol::finding::FindingVerificationStatus;
    use krakozhia_protocol::review::Review;

    fn make_finding(
        id: i64,
        verification_status: FindingVerificationStatus,
        human_decision: ReviewFindingHumanDecision,
        duplicate_of_id: Option<i64>,
        fixed_in_revision: i32,
    ) -> ReviewFinding {
        ReviewFinding {
            id,
            verification_status,
            human_decision,
            duplicate_of_id,
            fixed_in_revision,
            ..Default::default()
        }
    }

    #[test]
    fn sorted_actionable_finding_ids_and_visibility() {
        let findings = [
            make_finding(
                15,
                FindingVerificationStatus::Verified,
                ReviewFindingHumanDecision::Pending,
                None,
                0,
            ),
            make_finding(
                3,
                FindingVerificationStatus::Unverified,
                ReviewFindingHumanDecision::Pending,
                None,
                0,
            ),
            make_finding(
                4,
                FindingVerificationStatus::VerifierDismissed,
                ReviewFindingHumanDecision::Pending,
                None,
                0,
            ),
            make_finding(
                5,
                FindingVerificationStatus::Verified,
                ReviewFindingHumanDecision::Pending,
                Some(15),
                0,
            ),
            make_finding(
                6,
                FindingVerificationStatus::Verified,
                ReviewFindingHumanDecision::Pending,
                None,
                2,
            ),
            make_finding(
                10,
                FindingVerificationStatus::Verified,
                ReviewFindingHumanDecision::Pending,
                None,
                0,
            ),
            make_finding(
                12,
                FindingVerificationStatus::HumanDismissed,
                ReviewFindingHumanDecision::Approved,
                None,
                0,
            ),
            make_finding(
                14,
                FindingVerificationStatus::Pending,
                ReviewFindingHumanDecision::Pending,
                None,
                0,
            ),
        ];
        assert_eq!(sorted_actionable_finding_ids(&findings), vec![3, 10, 15]);
        assert!(is_actionable_finding(&findings[6]));
        assert!(!is_dismissable_finding(&findings[6]));
        assert!(!is_actionable_finding(&findings[2]));
        assert!(!is_actionable_finding(&findings[7]));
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
    fn send_queue_block_reason_precedence() {
        let cases = [
            (
                "reviewing",
                ReviewStatus::Open,
                ReviewAuditStatus::Reviewing,
                1,
                Some(SendQueueBlock::Warning(
                    "Wait for the running audit before sending.",
                )),
            ),
            (
                "reviewing beats closed",
                ReviewStatus::Approved,
                ReviewAuditStatus::Reviewing,
                1,
                Some(SendQueueBlock::Warning(
                    "Wait for the running audit before sending.",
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
                "zero actionable",
                ReviewStatus::Open,
                ReviewAuditStatus::AwaitingHuman,
                0,
                Some(SendQueueBlock::Info("No actionable findings to send.")),
            ),
            (
                "fixes approved beats closed",
                ReviewStatus::Approved,
                ReviewAuditStatus::FixesApproved,
                1,
                Some(SendQueueBlock::Info("Fix queue already sent.")),
            ),
            (
                "closed beats failed",
                ReviewStatus::Approved,
                ReviewAuditStatus::Failed,
                1,
                Some(SendQueueBlock::Warning(
                    "Cannot send findings for a closed review.",
                )),
            ),
            (
                "failed open",
                ReviewStatus::Open,
                ReviewAuditStatus::Failed,
                1,
                Some(SendQueueBlock::Info("Audit is not ready to send findings.")),
            ),
        ];
        for (name, review_status, audit_status, count, expected) in cases {
            assert_eq!(
                send_queue_block_reason(review_status, audit_status, count),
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
                true,
            ),
            (
                "approved review beats blocking audit",
                ReviewStatus::Approved,
                2,
                Some((2, ReviewAuditStatus::Reviewing)),
                Some("Review is already closed."),
                false,
                false,
            ),
            (
                "approved review with completed audit blocks approve",
                ReviewStatus::Approved,
                2,
                Some((2, ReviewAuditStatus::Completed)),
                Some("Review is already closed."),
                false,
                false,
            ),
            (
                "approved review without audit blocks approve",
                ReviewStatus::Approved,
                2,
                None,
                Some("Review is already closed."),
                false,
                false,
            ),
            (
                "blocking audit on current rev blocks approve",
                ReviewStatus::Open,
                2,
                Some((2, ReviewAuditStatus::Reviewing)),
                Some("Wait for the running audit before approving."),
                false,
                false,
            ),
            (
                "fixes approved on current rev allows approve",
                ReviewStatus::Open,
                2,
                Some((2, ReviewAuditStatus::FixesApproved)),
                None,
                true,
                false,
            ),
            (
                "stale audit on older rev does not block current rev",
                ReviewStatus::Open,
                2,
                Some((1, ReviewAuditStatus::Reviewing)),
                None,
                true,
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
            expected_awaits_human,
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
            assert_eq!(
                summary_awaits_human_action(&summary),
                expected_awaits_human,
                "{name}"
            );
        }
    }
}
