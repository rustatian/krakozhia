use crate::api::{
    ReviewAuditStatus, ReviewDetail, ReviewFinding, ReviewFindingHumanDecision,
    ReviewFindingTriageStatus, ReviewStatus, ReviewSummary, RevisionStatus,
};

/// Returns true when an audit status blocks approving the review.
pub fn is_blocking_audit_status(status: ReviewAuditStatus) -> bool {
    matches!(
        status,
        ReviewAuditStatus::Queued
            | ReviewAuditStatus::Reviewing
            | ReviewAuditStatus::AwaitingTriage
    )
}

/// Returns true when an audit status is terminal.
pub fn is_terminal_audit_status(status: ReviewAuditStatus) -> bool {
    matches!(
        status,
        ReviewAuditStatus::Completed | ReviewAuditStatus::Failed | ReviewAuditStatus::Cancelled
    )
}

/// Returns true when a finding is active in the main findings view.
pub fn is_actionable_finding(finding: &ReviewFinding) -> bool {
    finding.duplicate_of_id.is_none()
        && finding.fixed_in_revision == 0
        && (finding.triage_status != ReviewFindingTriageStatus::Dismissed
            || finding.human_decision == ReviewFindingHumanDecision::Approved)
}

/// Returns true when an audit's findings are cleared from the default list.
pub fn is_audit_findings_cleared(status: ReviewAuditStatus) -> bool {
    matches!(
        status,
        ReviewAuditStatus::FixesApproved | ReviewAuditStatus::Completed
    )
}

/// Returns true when a finding is visible in the default `2:Findings` view.
pub fn is_finding_visible_by_default(
    audit_status: ReviewAuditStatus,
    finding: &ReviewFinding,
) -> bool {
    !is_audit_findings_cleared(audit_status) && is_actionable_finding(finding)
}

/// Blocking reason and severity returned when `S:Send Confirmed` cannot run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendConfirmedBlock {
    Info(&'static str),
    Warning(&'static str),
}

/// Returns the blocking reason when `S:Send Confirmed` cannot send findings for the audit.
pub fn send_confirmed_block_reason(
    review_status: ReviewStatus,
    audit_status: ReviewAuditStatus,
    confirmed_count: usize,
    agent_online: bool,
) -> Option<SendConfirmedBlock> {
    if is_audit_findings_cleared(audit_status) {
        return Some(SendConfirmedBlock::Info("Fix plan already sent."));
    }
    if is_blocking_audit_status(audit_status)
        && (audit_status != ReviewAuditStatus::AwaitingTriage || agent_online)
    {
        return Some(SendConfirmedBlock::Warning(
            "Wait for audit triage before sending.",
        ));
    }
    if matches!(
        review_status,
        ReviewStatus::Approved | ReviewStatus::Archived
    ) {
        return Some(SendConfirmedBlock::Warning(
            "Cannot send findings for a closed review.",
        ));
    }
    let ready = audit_status == ReviewAuditStatus::AwaitingHuman
        || (audit_status == ReviewAuditStatus::AwaitingTriage && !agent_online);
    if !ready {
        return Some(SendConfirmedBlock::Info(
            "Audit is not ready to send findings.",
        ));
    }
    if confirmed_count == 0 {
        return Some(SendConfirmedBlock::Info("No confirmed findings to send."));
    }
    None
}

/// Returns true when `S:Send Confirmed` can send confirmed findings for the audit.
pub fn can_send_confirmed_findings(
    review_status: ReviewStatus,
    audit_status: ReviewAuditStatus,
    confirmed_count: usize,
    agent_online: bool,
) -> bool {
    send_confirmed_block_reason(review_status, audit_status, confirmed_count, agent_online)
        .is_none()
}

/// Returns the blocking reason when review approval must stay disabled.
pub fn approve_disabled_reason(detail: &ReviewDetail) -> Option<&'static str> {
    if detail.revision.status == RevisionStatus::Draft {
        return Some("Cannot approve a draft revision before it is ready.");
    }
    if detail.review.status == ReviewStatus::Archived {
        return Some("Cannot approve an archived review.");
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
        ReviewStatus::Approved | ReviewStatus::Archived
    ) && summary.latest_revision_status != RevisionStatus::Draft
        && !summary
            .audit_summary
            .as_ref()
            .is_some_and(|audit| is_blocking_audit_status(audit.status))
}

#[cfg(test)]
mod tests {
    use chrono::{DateTime, Utc};

    use super::*;
    use crate::api::{
        Review, ReviewAudit, ReviewAuditDetailResponse, ReviewAuditMode, ReviewAuditSummary,
        ReviewFindingCategory, ReviewFindingLikelihood, ReviewFindingSeverity, ReviewFindingSide,
        ReviewRevision, ReviewRevisionInfo, SnapshotOrigin,
    };

    fn ts() -> DateTime<Utc> {
        DateTime::from_timestamp(1_000, 0).expect("ts")
    }

    #[test]
    fn is_blocking_audit_status_covers_all_variants() {
        let cases = [
            (ReviewAuditStatus::Queued, true),
            (ReviewAuditStatus::Reviewing, true),
            (ReviewAuditStatus::AwaitingTriage, true),
            (ReviewAuditStatus::AwaitingHuman, false),
            (ReviewAuditStatus::FixesApproved, false),
            (ReviewAuditStatus::Completed, false),
            (ReviewAuditStatus::Failed, false),
            (ReviewAuditStatus::Cancelled, false),
        ];
        for (status, expected) in cases {
            assert_eq!(is_blocking_audit_status(status), expected, "{status:?}");
        }
    }

    #[test]
    fn is_terminal_audit_status_covers_all_variants() {
        let cases = [
            (ReviewAuditStatus::Queued, false),
            (ReviewAuditStatus::Reviewing, false),
            (ReviewAuditStatus::AwaitingTriage, false),
            (ReviewAuditStatus::AwaitingHuman, false),
            (ReviewAuditStatus::FixesApproved, false),
            (ReviewAuditStatus::Completed, true),
            (ReviewAuditStatus::Failed, true),
            (ReviewAuditStatus::Cancelled, true),
        ];
        for (status, expected) in cases {
            assert_eq!(is_terminal_audit_status(status), expected, "{status:?}");
        }
    }

    #[test]
    fn is_actionable_finding_table() {
        let cases = [
            (
                "confirmed active",
                None,
                0,
                ReviewFindingTriageStatus::Confirmed,
                ReviewFindingHumanDecision::Pending,
                true,
            ),
            (
                "pending active",
                None,
                0,
                ReviewFindingTriageStatus::Pending,
                ReviewFindingHumanDecision::Pending,
                true,
            ),
            (
                "duplicate excluded",
                Some(7),
                0,
                ReviewFindingTriageStatus::Confirmed,
                ReviewFindingHumanDecision::Approved,
                false,
            ),
            (
                "fixed excluded",
                None,
                2,
                ReviewFindingTriageStatus::Confirmed,
                ReviewFindingHumanDecision::Approved,
                false,
            ),
            (
                "dismissed without approval excluded",
                None,
                0,
                ReviewFindingTriageStatus::Dismissed,
                ReviewFindingHumanDecision::Pending,
                false,
            ),
            (
                "dismissed overridden by human approval included",
                None,
                0,
                ReviewFindingTriageStatus::Dismissed,
                ReviewFindingHumanDecision::Approved,
                true,
            ),
        ];
        for (name, duplicate_of_id, fixed_in_revision, triage_status, human_decision, expected) in
            cases
        {
            let finding = ReviewFinding {
                id: 1,
                audit_id: "aud_1".to_string(),
                review_id: "rev_1".to_string(),
                revision: 1,
                reviewer: "agy".to_string(),
                node_key: "agy:security".to_string(),
                found_by_nodes: Vec::new(),
                anchor_verified: None,
                duplicate_of_id,
                severity: ReviewFindingSeverity::Medium,
                likelihood: ReviewFindingLikelihood::Medium,
                category: ReviewFindingCategory::Other,
                file_path: String::new(),
                side: ReviewFindingSide::After,
                start_line: 0,
                end_line: 0,
                code_snippet: String::new(),
                title: String::new(),
                body_md: String::new(),
                trigger_md: String::new(),
                suggested_fix_md: String::new(),
                references: Vec::new(),
                triage_status,
                main_agent_note: String::new(),
                human_decision,
                fixed_in_revision,
                created_at: ts(),
                updated_at: ts(),
            };
            assert_eq!(is_actionable_finding(&finding), expected, "{name}");
        }
    }

    #[test]
    fn is_finding_visible_by_default_hides_sent_and_completed_audits() {
        let confirmed = ReviewFinding {
            id: 1,
            audit_id: "aud_1".to_string(),
            review_id: "rev_1".to_string(),
            revision: 1,
            reviewer: "agy".to_string(),
            node_key: "agy:security".to_string(),
            found_by_nodes: Vec::new(),
            anchor_verified: None,
            duplicate_of_id: None,
            severity: ReviewFindingSeverity::High,
            likelihood: ReviewFindingLikelihood::High,
            category: ReviewFindingCategory::Security,
            file_path: String::new(),
            side: ReviewFindingSide::After,
            start_line: 0,
            end_line: 0,
            code_snippet: String::new(),
            title: String::new(),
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
        };
        let mut dismissed = confirmed.clone();
        dismissed.triage_status = ReviewFindingTriageStatus::Dismissed;
        let mut dup = confirmed.clone();
        dup.duplicate_of_id = Some(1);
        let mut fixed = confirmed.clone();
        fixed.fixed_in_revision = 2;

        let cases = [
            (
                "awaiting human confirmed",
                ReviewAuditStatus::AwaitingHuman,
                &confirmed,
                true,
            ),
            (
                "awaiting triage confirmed",
                ReviewAuditStatus::AwaitingTriage,
                &confirmed,
                true,
            ),
            (
                "fixes approved clears confirmed",
                ReviewAuditStatus::FixesApproved,
                &confirmed,
                false,
            ),
            (
                "completed clears confirmed",
                ReviewAuditStatus::Completed,
                &confirmed,
                false,
            ),
            (
                "awaiting human hides dismissed",
                ReviewAuditStatus::AwaitingHuman,
                &dismissed,
                false,
            ),
            (
                "awaiting human hides dup",
                ReviewAuditStatus::AwaitingHuman,
                &dup,
                false,
            ),
            (
                "awaiting human hides fixed",
                ReviewAuditStatus::AwaitingHuman,
                &fixed,
                false,
            ),
        ];
        for (name, status, finding, expected) in cases {
            assert_eq!(
                is_finding_visible_by_default(status, finding),
                expected,
                "{name}"
            );
        }
    }

    #[test]
    fn can_send_confirmed_findings_table() {
        let cases = [
            (
                "queued blocks",
                ReviewStatus::Open,
                ReviewAuditStatus::Queued,
                1,
                false,
                false,
            ),
            (
                "reviewing blocks",
                ReviewStatus::Open,
                ReviewAuditStatus::Reviewing,
                1,
                false,
                false,
            ),
            (
                "awaiting human with confirmed",
                ReviewStatus::Open,
                ReviewAuditStatus::AwaitingHuman,
                2,
                true,
                true,
            ),
            (
                "awaiting triage offline with confirmed",
                ReviewStatus::ChangesRequested,
                ReviewAuditStatus::AwaitingTriage,
                1,
                false,
                true,
            ),
            (
                "awaiting triage online blocks",
                ReviewStatus::Open,
                ReviewAuditStatus::AwaitingTriage,
                1,
                true,
                false,
            ),
            (
                "zero confirmed blocks",
                ReviewStatus::Open,
                ReviewAuditStatus::AwaitingHuman,
                0,
                false,
                false,
            ),
            (
                "fixes approved blocks",
                ReviewStatus::Open,
                ReviewAuditStatus::FixesApproved,
                2,
                false,
                false,
            ),
            (
                "completed blocks",
                ReviewStatus::Open,
                ReviewAuditStatus::Completed,
                2,
                false,
                false,
            ),
            (
                "failed blocks",
                ReviewStatus::Open,
                ReviewAuditStatus::Failed,
                1,
                false,
                false,
            ),
            (
                "cancelled blocks",
                ReviewStatus::Open,
                ReviewAuditStatus::Cancelled,
                1,
                false,
                false,
            ),
            (
                "approved review blocks",
                ReviewStatus::Approved,
                ReviewAuditStatus::AwaitingHuman,
                2,
                false,
                false,
            ),
            (
                "archived review blocks",
                ReviewStatus::Archived,
                ReviewAuditStatus::AwaitingHuman,
                2,
                false,
                false,
            ),
        ];
        for (name, review_status, audit_status, confirmed, online, expected) in cases {
            assert_eq!(
                can_send_confirmed_findings(review_status, audit_status, confirmed, online),
                expected,
                "{name}"
            );
        }
    }

    #[test]
    fn send_confirmed_block_reason_covers_all_statuses_and_precedence() {
        let cases = [
            (
                "queued",
                ReviewStatus::Open,
                ReviewAuditStatus::Queued,
                1,
                false,
                Some(SendConfirmedBlock::Warning(
                    "Wait for audit triage before sending.",
                )),
            ),
            (
                "reviewing",
                ReviewStatus::Open,
                ReviewAuditStatus::Reviewing,
                1,
                false,
                Some(SendConfirmedBlock::Warning(
                    "Wait for audit triage before sending.",
                )),
            ),
            (
                "awaiting triage online",
                ReviewStatus::Open,
                ReviewAuditStatus::AwaitingTriage,
                1,
                true,
                Some(SendConfirmedBlock::Warning(
                    "Wait for audit triage before sending.",
                )),
            ),
            (
                "awaiting triage offline ready",
                ReviewStatus::Open,
                ReviewAuditStatus::AwaitingTriage,
                1,
                false,
                None,
            ),
            (
                "awaiting human ready",
                ReviewStatus::Open,
                ReviewAuditStatus::AwaitingHuman,
                1,
                true,
                None,
            ),
            (
                "awaiting human zero confirmed",
                ReviewStatus::Open,
                ReviewAuditStatus::AwaitingHuman,
                0,
                true,
                Some(SendConfirmedBlock::Info("No confirmed findings to send.")),
            ),
            (
                "fixes approved",
                ReviewStatus::Open,
                ReviewAuditStatus::FixesApproved,
                1,
                true,
                Some(SendConfirmedBlock::Info("Fix plan already sent.")),
            ),
            (
                "completed",
                ReviewStatus::Open,
                ReviewAuditStatus::Completed,
                1,
                true,
                Some(SendConfirmedBlock::Info("Fix plan already sent.")),
            ),
            (
                "failed",
                ReviewStatus::Open,
                ReviewAuditStatus::Failed,
                1,
                false,
                Some(SendConfirmedBlock::Info(
                    "Audit is not ready to send findings.",
                )),
            ),
            (
                "cancelled",
                ReviewStatus::Open,
                ReviewAuditStatus::Cancelled,
                1,
                false,
                Some(SendConfirmedBlock::Info(
                    "Audit is not ready to send findings.",
                )),
            ),
            (
                "approved review",
                ReviewStatus::Approved,
                ReviewAuditStatus::AwaitingHuman,
                1,
                false,
                Some(SendConfirmedBlock::Warning(
                    "Cannot send findings for a closed review.",
                )),
            ),
            (
                "archived review",
                ReviewStatus::Archived,
                ReviewAuditStatus::AwaitingHuman,
                1,
                false,
                Some(SendConfirmedBlock::Warning(
                    "Cannot send findings for a closed review.",
                )),
            ),
            (
                "fixes approved beats approved review",
                ReviewStatus::Approved,
                ReviewAuditStatus::FixesApproved,
                1,
                false,
                Some(SendConfirmedBlock::Info("Fix plan already sent.")),
            ),
            (
                "online awaiting triage beats approved review",
                ReviewStatus::Approved,
                ReviewAuditStatus::AwaitingTriage,
                1,
                true,
                Some(SendConfirmedBlock::Warning(
                    "Wait for audit triage before sending.",
                )),
            ),
            (
                "approved review beats failed audit",
                ReviewStatus::Approved,
                ReviewAuditStatus::Failed,
                1,
                false,
                Some(SendConfirmedBlock::Warning(
                    "Cannot send findings for a closed review.",
                )),
            ),
        ];
        for (name, review_status, audit_status, confirmed, online, expected) in cases {
            assert_eq!(
                send_confirmed_block_reason(review_status, audit_status, confirmed, online),
                expected,
                "{name}"
            );
        }
    }

    #[test]
    fn approve_disabled_reason_precedence_table() {
        let cases = [
            (
                "ready latest revision with no blockers",
                ReviewStatus::Open,
                2,
                RevisionStatus::Ready,
                Some(ReviewAuditStatus::Completed),
                None,
            ),
            (
                "draft revision blocks approve",
                ReviewStatus::Archived,
                2,
                RevisionStatus::Draft,
                Some(ReviewAuditStatus::Reviewing),
                Some("Cannot approve a draft revision before it is ready."),
            ),
            (
                "archived review beats audit",
                ReviewStatus::Archived,
                2,
                RevisionStatus::Ready,
                Some(ReviewAuditStatus::Reviewing),
                Some("Cannot approve an archived review."),
            ),
            (
                "blocking audit disables approve",
                ReviewStatus::Open,
                2,
                RevisionStatus::Ready,
                Some(ReviewAuditStatus::AwaitingTriage),
                Some("Wait for or cancel the running audit before approving."),
            ),
            (
                "awaiting human audit allows approve",
                ReviewStatus::Open,
                2,
                RevisionStatus::Ready,
                Some(ReviewAuditStatus::AwaitingHuman),
                None,
            ),
        ];
        for (name, review_status, rev_num, rev_status, audit_status, expected) in cases {
            let detail = ReviewDetail {
                url: String::new(),
                audit_workflow_url: String::new(),
                temporal_ui_url: String::new(),
                agent_online: false,
                review: Review {
                    id: "rev_1".to_string(),
                    project: "krakozhia".to_string(),
                    repo_full_name: String::new(),
                    title: "Test".to_string(),
                    branch: String::new(),
                    base_ref: String::new(),
                    base_sha: String::new(),
                    design_doc_md: String::new(),
                    status: review_status,
                    current_revision: 2,
                    created_at: ts(),
                    updated_at: ts(),
                },
                revisions: vec![
                    ReviewRevisionInfo {
                        revision: 1,
                        head_sha: String::new(),
                        step_summary_md: String::new(),
                        status: RevisionStatus::Ready,
                        source_agent: String::new(),
                        created_at: ts(),
                    },
                    ReviewRevisionInfo {
                        revision: 2,
                        head_sha: String::new(),
                        step_summary_md: String::new(),
                        status: RevisionStatus::Ready,
                        source_agent: String::new(),
                        created_at: ts(),
                    },
                ],
                revision: ReviewRevision {
                    review_id: "rev_1".to_string(),
                    revision: rev_num,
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
                    status: rev_status,
                    source_agent: String::new(),
                    created_at: ts(),
                },
                files: Vec::new(),
                files_meta: Vec::new(),
                latest_audit: audit_status.map(|status| ReviewAuditDetailResponse {
                    audit: ReviewAudit {
                        id: "aud_1".to_string(),
                        review_id: "rev_1".to_string(),
                        revision: rev_num,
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
                }),
            };
            assert_eq!(approve_disabled_reason(&detail), expected, "{name}");
        }
    }

    #[test]
    fn can_approve_summary_table() {
        let cases = [
            (
                "open ready with completed audit",
                ReviewStatus::Open,
                RevisionStatus::Ready,
                Some(ReviewAuditStatus::Completed),
                true,
            ),
            (
                "changes requested with no blockers",
                ReviewStatus::ChangesRequested,
                RevisionStatus::Ready,
                None,
                true,
            ),
            (
                "already approved",
                ReviewStatus::Approved,
                RevisionStatus::Ready,
                None,
                false,
            ),
            (
                "archived review",
                ReviewStatus::Archived,
                RevisionStatus::Ready,
                None,
                false,
            ),
            (
                "draft revision blocks",
                ReviewStatus::Open,
                RevisionStatus::Draft,
                None,
                false,
            ),
            (
                "blocking audit blocks",
                ReviewStatus::Open,
                RevisionStatus::Ready,
                Some(ReviewAuditStatus::AwaitingTriage),
                false,
            ),
        ];
        for (name, status, latest_revision_status, audit_status, expected) in cases {
            let summary = ReviewSummary {
                url: String::new(),
                review: Review {
                    id: "rev_1".to_string(),
                    project: "krakozhia".to_string(),
                    repo_full_name: String::new(),
                    title: "Test".to_string(),
                    branch: String::new(),
                    base_ref: String::new(),
                    base_sha: String::new(),
                    design_doc_md: String::new(),
                    status,
                    current_revision: 1,
                    created_at: ts(),
                    updated_at: ts(),
                },
                file_count: 0,
                added_lines: 0,
                deleted_lines: 0,
                latest_revision_status,
                audit_summary: audit_status.map(|st| ReviewAuditSummary {
                    status: st,
                    ..Default::default()
                }),
            };
            assert_eq!(can_approve_summary(&summary), expected, "{name}");
        }
    }
}
