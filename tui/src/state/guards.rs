use crate::api::{ReviewAuditRun, ReviewCommentThread, ReviewDetail, ReviewFinding, ReviewSummary};
use crate::pb;

/// Returns true when an audit status blocks approving the review.
pub fn is_blocking_audit_status(status: pb::AuditStatus) -> bool {
    matches!(
        status,
        pb::AuditStatus::Queued
            | pb::AuditStatus::Reviewing
            | pb::AuditStatus::AwaitingTriage
            | pb::AuditStatus::RebuttalRunning
    )
}

/// Returns true when an audit status is terminal.
pub fn is_terminal_audit_status(status: pb::AuditStatus) -> bool {
    matches!(
        status,
        pb::AuditStatus::Completed | pb::AuditStatus::Failed | pb::AuditStatus::Cancelled
    )
}

/// Returns true when a finding is active in the main findings and changes views.
pub fn is_actionable_finding(finding: &ReviewFinding) -> bool {
    finding.duplicate_of_id.is_none()
        && finding.fixed_in_revision == 0
        && (finding.triage_status != pb::FindingTriageStatus::Dismissed
            || finding.human_decision == pb::FindingFixDecision::Approved)
}

/// Returns true when a run can be retried in the given audit lifecycle status.
pub fn can_retry_in_audit(run: &ReviewAuditRun, audit_status: pb::AuditStatus) -> bool {
    let retryable_node = !matches!(run.node_kind.as_str(), "gate" | "planner")
        && !matches!(run.effective_node_key(), "gate" | "planner");
    matches!(
        audit_status,
        pb::AuditStatus::AwaitingTriage | pb::AuditStatus::AwaitingHuman | pb::AuditStatus::Failed
    ) && run.status == pb::AuditRunStatus::Failed
        && retryable_node
}

/// Returns true when the human reviewer can interact with the fix queue bar.
pub fn can_interact_with_fix_queue(
    review_status: pb::ReviewStatus,
    audit_status: pb::AuditStatus,
    eligible_count: usize,
    agent_online: bool,
) -> bool {
    if eligible_count == 0
        || matches!(
            review_status,
            pb::ReviewStatus::Approved | pb::ReviewStatus::Archived
        )
    {
        return false;
    }
    audit_status == pb::AuditStatus::AwaitingHuman
        || (audit_status == pb::AuditStatus::AwaitingTriage && !agent_online)
}

/// Counts open root comment threads on a review detail payload.
pub fn open_comment_count(threads: &[ReviewCommentThread]) -> usize {
    threads
        .iter()
        .filter(|thread| thread.root.status == pb::CommentStatus::Open)
        .count()
}

/// Returns the blocking reason when review approval must stay disabled.
pub fn approve_disabled_reason(detail: &ReviewDetail) -> Option<&'static str> {
    let max_revision = detail
        .revisions
        .iter()
        .map(|rev| rev.revision)
        .max()
        .unwrap_or(detail.review.current_revision);
    if detail.revision.revision > 0 && max_revision > detail.revision.revision {
        return Some("Switch to the latest revision before approving.");
    }
    if detail.revision.status == pb::RevisionStatus::Draft {
        return Some("Cannot approve a draft revision before it is ready.");
    }
    if detail.review.status == pb::ReviewStatus::Archived {
        return Some("Reopen this archived review before approving.");
    }
    if open_comment_count(&detail.comments) > 0 {
        return Some("Resolve all open comments before approving.");
    }
    if detail
        .latest_audit
        .as_ref()
        .is_some_and(|audit| is_blocking_audit_status(audit.audit.status))
    {
        return Some("Wait for or cancel the running audit before approving.");
    }
    None
}

/// Returns true when the inline Approve action can appear on an inbox row.
pub fn can_approve_summary(summary: &ReviewSummary) -> bool {
    !matches!(
        summary.review.status,
        pb::ReviewStatus::Approved | pb::ReviewStatus::Archived
    ) && summary.open_comment_count == 0
        && summary.latest_revision_status != pb::RevisionStatus::Draft
        && !summary
            .audit_summary
            .as_ref()
            .is_some_and(|audit| is_blocking_audit_status(audit.status))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::{
        ReviewAudit, ReviewAuditDetail, ReviewAuditSummary, ReviewComment, ReviewInfo,
        ReviewRevision, ReviewRevisionInfo,
    };

    #[test]
    fn is_blocking_audit_status_covers_all_variants() {
        struct Case {
            status: pb::AuditStatus,
            expected: bool,
        }
        let cases = [
            Case {
                status: pb::AuditStatus::Unspecified,
                expected: false,
            },
            Case {
                status: pb::AuditStatus::Queued,
                expected: true,
            },
            Case {
                status: pb::AuditStatus::Reviewing,
                expected: true,
            },
            Case {
                status: pb::AuditStatus::AwaitingTriage,
                expected: true,
            },
            Case {
                status: pb::AuditStatus::RebuttalRunning,
                expected: true,
            },
            Case {
                status: pb::AuditStatus::AwaitingHuman,
                expected: false,
            },
            Case {
                status: pb::AuditStatus::FixesApproved,
                expected: false,
            },
            Case {
                status: pb::AuditStatus::Completed,
                expected: false,
            },
            Case {
                status: pb::AuditStatus::Failed,
                expected: false,
            },
            Case {
                status: pb::AuditStatus::Cancelled,
                expected: false,
            },
        ];
        for case in cases {
            assert_eq!(
                is_blocking_audit_status(case.status),
                case.expected,
                "status {:?}",
                case.status
            );
        }
    }

    #[test]
    fn is_terminal_audit_status_covers_all_variants() {
        struct Case {
            status: pb::AuditStatus,
            expected: bool,
        }
        let cases = [
            Case {
                status: pb::AuditStatus::Unspecified,
                expected: false,
            },
            Case {
                status: pb::AuditStatus::Queued,
                expected: false,
            },
            Case {
                status: pb::AuditStatus::Reviewing,
                expected: false,
            },
            Case {
                status: pb::AuditStatus::AwaitingTriage,
                expected: false,
            },
            Case {
                status: pb::AuditStatus::RebuttalRunning,
                expected: false,
            },
            Case {
                status: pb::AuditStatus::AwaitingHuman,
                expected: false,
            },
            Case {
                status: pb::AuditStatus::FixesApproved,
                expected: false,
            },
            Case {
                status: pb::AuditStatus::Completed,
                expected: true,
            },
            Case {
                status: pb::AuditStatus::Failed,
                expected: true,
            },
            Case {
                status: pb::AuditStatus::Cancelled,
                expected: true,
            },
        ];
        for case in cases {
            assert_eq!(
                is_terminal_audit_status(case.status),
                case.expected,
                "status {:?}",
                case.status
            );
        }
    }

    #[test]
    fn is_actionable_finding_table() {
        struct Case {
            name: &'static str,
            duplicate_of_id: Option<i64>,
            fixed_in_revision: i32,
            triage_status: pb::FindingTriageStatus,
            human_decision: pb::FindingFixDecision,
            expected: bool,
        }
        let cases = [
            Case {
                name: "confirmed active finding",
                duplicate_of_id: None,
                fixed_in_revision: 0,
                triage_status: pb::FindingTriageStatus::Confirmed,
                human_decision: pb::FindingFixDecision::Pending,
                expected: true,
            },
            Case {
                name: "pending active finding",
                duplicate_of_id: None,
                fixed_in_revision: 0,
                triage_status: pb::FindingTriageStatus::Pending,
                human_decision: pb::FindingFixDecision::Unspecified,
                expected: true,
            },
            Case {
                name: "duplicate is excluded",
                duplicate_of_id: Some(7),
                fixed_in_revision: 0,
                triage_status: pb::FindingTriageStatus::Confirmed,
                human_decision: pb::FindingFixDecision::Approved,
                expected: false,
            },
            Case {
                name: "fixed finding is excluded",
                duplicate_of_id: None,
                fixed_in_revision: 2,
                triage_status: pb::FindingTriageStatus::Confirmed,
                human_decision: pb::FindingFixDecision::Approved,
                expected: false,
            },
            Case {
                name: "dismissed without approval is excluded",
                duplicate_of_id: None,
                fixed_in_revision: 0,
                triage_status: pb::FindingTriageStatus::Dismissed,
                human_decision: pb::FindingFixDecision::Pending,
                expected: false,
            },
            Case {
                name: "dismissed overridden by human approval is included",
                duplicate_of_id: None,
                fixed_in_revision: 0,
                triage_status: pb::FindingTriageStatus::Dismissed,
                human_decision: pb::FindingFixDecision::Approved,
                expected: true,
            },
        ];
        for case in cases {
            let finding = ReviewFinding {
                duplicate_of_id: case.duplicate_of_id,
                fixed_in_revision: case.fixed_in_revision,
                triage_status: case.triage_status,
                human_decision: case.human_decision,
                ..Default::default()
            };
            assert_eq!(
                is_actionable_finding(&finding),
                case.expected,
                "{}",
                case.name
            );
        }
    }

    #[test]
    fn can_retry_in_audit_table() {
        struct Case {
            name: &'static str,
            audit_status: pb::AuditStatus,
            run_status: pb::AuditRunStatus,
            node_kind: &'static str,
            node_key: &'static str,
            reviewer: &'static str,
            expected: bool,
        }
        let cases = [
            Case {
                name: "failed specialist in awaiting_human",
                audit_status: pb::AuditStatus::AwaitingHuman,
                run_status: pb::AuditRunStatus::Failed,
                node_kind: "specialist",
                node_key: "agy:security",
                reviewer: "agy",
                expected: true,
            },
            Case {
                name: "failed reviewer in awaiting_triage",
                audit_status: pb::AuditStatus::AwaitingTriage,
                run_status: pb::AuditRunStatus::Failed,
                node_kind: "reviewer",
                node_key: "codex:full",
                reviewer: "codex",
                expected: true,
            },
            Case {
                name: "failed synthesizer in failed audit",
                audit_status: pb::AuditStatus::Failed,
                run_status: pb::AuditRunStatus::Failed,
                node_kind: "synthesizer",
                node_key: "synthesizer",
                reviewer: "agy",
                expected: true,
            },
            Case {
                name: "failed gate node kind blocked",
                audit_status: pb::AuditStatus::Failed,
                run_status: pb::AuditRunStatus::Failed,
                node_kind: "gate",
                node_key: "check",
                reviewer: "gate",
                expected: false,
            },
            Case {
                name: "failed planner node key fallback blocked",
                audit_status: pb::AuditStatus::AwaitingHuman,
                run_status: pb::AuditRunStatus::Failed,
                node_kind: "",
                node_key: "",
                reviewer: "planner",
                expected: false,
            },
            Case {
                name: "completed run cannot retry",
                audit_status: pb::AuditStatus::AwaitingHuman,
                run_status: pb::AuditRunStatus::Completed,
                node_kind: "specialist",
                node_key: "agy:security",
                reviewer: "agy",
                expected: false,
            },
            Case {
                name: "reviewing audit blocks retry",
                audit_status: pb::AuditStatus::Reviewing,
                run_status: pb::AuditRunStatus::Failed,
                node_kind: "specialist",
                node_key: "agy:security",
                reviewer: "agy",
                expected: false,
            },
            Case {
                name: "completed audit blocks retry",
                audit_status: pb::AuditStatus::Completed,
                run_status: pb::AuditRunStatus::Failed,
                node_kind: "specialist",
                node_key: "agy:security",
                reviewer: "agy",
                expected: false,
            },
        ];
        for case in cases {
            let run = ReviewAuditRun {
                status: case.run_status,
                node_kind: case.node_kind.to_string(),
                node_key: case.node_key.to_string(),
                reviewer: case.reviewer.to_string(),
                ..Default::default()
            };
            assert_eq!(
                can_retry_in_audit(&run, case.audit_status),
                case.expected,
                "{}",
                case.name
            );
        }
    }

    #[test]
    fn can_interact_with_fix_queue_table() {
        struct Case {
            name: &'static str,
            review_status: pb::ReviewStatus,
            audit_status: pb::AuditStatus,
            eligible_count: usize,
            agent_online: bool,
            expected: bool,
        }
        let cases = [
            Case {
                name: "awaiting human with eligible findings",
                review_status: pb::ReviewStatus::Open,
                audit_status: pb::AuditStatus::AwaitingHuman,
                eligible_count: 2,
                agent_online: true,
                expected: true,
            },
            Case {
                name: "awaiting triage while agent offline allows interaction",
                review_status: pb::ReviewStatus::ChangesRequested,
                audit_status: pb::AuditStatus::AwaitingTriage,
                eligible_count: 1,
                agent_online: false,
                expected: true,
            },
            Case {
                name: "awaiting triage while agent online blocks interaction",
                review_status: pb::ReviewStatus::Open,
                audit_status: pb::AuditStatus::AwaitingTriage,
                eligible_count: 1,
                agent_online: true,
                expected: false,
            },
            Case {
                name: "zero eligible findings blocks interaction",
                review_status: pb::ReviewStatus::Open,
                audit_status: pb::AuditStatus::AwaitingHuman,
                eligible_count: 0,
                agent_online: false,
                expected: false,
            },
            Case {
                name: "approved review blocks interaction",
                review_status: pb::ReviewStatus::Approved,
                audit_status: pb::AuditStatus::AwaitingHuman,
                eligible_count: 2,
                agent_online: false,
                expected: false,
            },
            Case {
                name: "archived review blocks interaction",
                review_status: pb::ReviewStatus::Archived,
                audit_status: pb::AuditStatus::AwaitingHuman,
                eligible_count: 2,
                agent_online: false,
                expected: false,
            },
            Case {
                name: "reviewing audit blocks interaction",
                review_status: pb::ReviewStatus::Open,
                audit_status: pb::AuditStatus::Reviewing,
                eligible_count: 2,
                agent_online: false,
                expected: false,
            },
        ];
        for case in cases {
            assert_eq!(
                can_interact_with_fix_queue(
                    case.review_status,
                    case.audit_status,
                    case.eligible_count,
                    case.agent_online,
                ),
                case.expected,
                "{}",
                case.name
            );
        }
    }

    #[test]
    fn approve_disabled_reason_precedence_table() {
        struct Case {
            name: &'static str,
            review_status: pb::ReviewStatus,
            rev_num: i32,
            rev_status: pb::RevisionStatus,
            open_comment: bool,
            audit_status: Option<pb::AuditStatus>,
            expected: Option<&'static str>,
        }
        let cases = [
            Case {
                name: "ready latest revision with no blockers",
                review_status: pb::ReviewStatus::Open,
                rev_num: 2,
                rev_status: pb::RevisionStatus::Ready,
                open_comment: false,
                audit_status: Some(pb::AuditStatus::Completed),
                expected: None,
            },
            Case {
                name: "older revision beats draft, archived, comments, and audit",
                review_status: pb::ReviewStatus::Archived,
                rev_num: 1,
                rev_status: pb::RevisionStatus::Draft,
                open_comment: true,
                audit_status: Some(pb::AuditStatus::Reviewing),
                expected: Some("Switch to the latest revision before approving."),
            },
            Case {
                name: "draft revision beats archived, comments, and audit",
                review_status: pb::ReviewStatus::Archived,
                rev_num: 2,
                rev_status: pb::RevisionStatus::Draft,
                open_comment: true,
                audit_status: Some(pb::AuditStatus::Reviewing),
                expected: Some("Cannot approve a draft revision before it is ready."),
            },
            Case {
                name: "archived review beats comments and audit",
                review_status: pb::ReviewStatus::Archived,
                rev_num: 2,
                rev_status: pb::RevisionStatus::Ready,
                open_comment: true,
                audit_status: Some(pb::AuditStatus::Reviewing),
                expected: Some("Reopen this archived review before approving."),
            },
            Case {
                name: "open comment beats blocking audit",
                review_status: pb::ReviewStatus::Open,
                rev_num: 2,
                rev_status: pb::RevisionStatus::Ready,
                open_comment: true,
                audit_status: Some(pb::AuditStatus::Reviewing),
                expected: Some("Resolve all open comments before approving."),
            },
            Case {
                name: "blocking audit disables approve",
                review_status: pb::ReviewStatus::Open,
                rev_num: 2,
                rev_status: pb::RevisionStatus::Ready,
                open_comment: false,
                audit_status: Some(pb::AuditStatus::AwaitingTriage),
                expected: Some("Wait for or cancel the running audit before approving."),
            },
            Case {
                name: "awaiting human audit allows approve",
                review_status: pb::ReviewStatus::Open,
                rev_num: 2,
                rev_status: pb::RevisionStatus::Ready,
                open_comment: false,
                audit_status: Some(pb::AuditStatus::AwaitingHuman),
                expected: None,
            },
        ];
        for case in cases {
            let detail = ReviewDetail {
                review: ReviewInfo {
                    status: case.review_status,
                    current_revision: 2,
                    ..Default::default()
                },
                revisions: vec![
                    ReviewRevisionInfo {
                        revision: 1,
                        status: pb::RevisionStatus::Ready,
                        ..Default::default()
                    },
                    ReviewRevisionInfo {
                        revision: 2,
                        status: pb::RevisionStatus::Ready,
                        ..Default::default()
                    },
                ],
                revision: ReviewRevision {
                    revision: case.rev_num,
                    status: case.rev_status,
                    ..Default::default()
                },
                comments: if case.open_comment {
                    vec![ReviewCommentThread {
                        root: ReviewComment {
                            status: pb::CommentStatus::Open,
                            ..Default::default()
                        },
                        replies: Vec::new(),
                    }]
                } else {
                    Vec::new()
                },
                latest_audit: case.audit_status.map(|status| ReviewAuditDetail {
                    audit: ReviewAudit {
                        status,
                        ..Default::default()
                    },
                    ..Default::default()
                }),
                ..Default::default()
            };
            assert_eq!(
                approve_disabled_reason(&detail),
                case.expected,
                "{}",
                case.name
            );
        }
    }

    #[test]
    fn can_approve_summary_table() {
        struct Case {
            name: &'static str,
            status: pb::ReviewStatus,
            open_comments: i32,
            rev_status: pb::RevisionStatus,
            audit_status: Option<pb::AuditStatus>,
            expected: bool,
        }
        let cases = [
            Case {
                name: "open ready with completed audit",
                status: pb::ReviewStatus::Open,
                open_comments: 0,
                rev_status: pb::RevisionStatus::Ready,
                audit_status: Some(pb::AuditStatus::Completed),
                expected: true,
            },
            Case {
                name: "changes requested with no blockers",
                status: pb::ReviewStatus::ChangesRequested,
                open_comments: 0,
                rev_status: pb::RevisionStatus::Ready,
                audit_status: None,
                expected: true,
            },
            Case {
                name: "already approved",
                status: pb::ReviewStatus::Approved,
                open_comments: 0,
                rev_status: pb::RevisionStatus::Ready,
                audit_status: None,
                expected: false,
            },
            Case {
                name: "archived review",
                status: pb::ReviewStatus::Archived,
                open_comments: 0,
                rev_status: pb::RevisionStatus::Ready,
                audit_status: None,
                expected: false,
            },
            Case {
                name: "open comments block",
                status: pb::ReviewStatus::Open,
                open_comments: 1,
                rev_status: pb::RevisionStatus::Ready,
                audit_status: None,
                expected: false,
            },
            Case {
                name: "draft revision blocks",
                status: pb::ReviewStatus::Open,
                open_comments: 0,
                rev_status: pb::RevisionStatus::Draft,
                audit_status: None,
                expected: false,
            },
            Case {
                name: "blocking audit blocks",
                status: pb::ReviewStatus::Open,
                open_comments: 0,
                rev_status: pb::RevisionStatus::Ready,
                audit_status: Some(pb::AuditStatus::RebuttalRunning),
                expected: false,
            },
        ];
        for case in cases {
            let summary = ReviewSummary {
                review: ReviewInfo {
                    status: case.status,
                    ..Default::default()
                },
                open_comment_count: case.open_comments,
                latest_revision_status: case.rev_status,
                audit_summary: case.audit_status.map(|status| ReviewAuditSummary {
                    status,
                    ..Default::default()
                }),
                ..Default::default()
            };
            assert_eq!(
                can_approve_summary(&summary),
                case.expected,
                "{}",
                case.name
            );
        }
    }
}
