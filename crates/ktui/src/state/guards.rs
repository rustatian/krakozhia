use crate::api::{
    ReviewAuditNodeKind, ReviewAuditRun, ReviewAuditRunStatus, ReviewAuditStatus, ReviewDetail,
    ReviewFinding, ReviewFindingHumanDecision, ReviewFindingTriageStatus, ReviewStatus,
    ReviewSummary, RevisionStatus, run_effective_node_key,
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

/// Returns true when a run can be retried in the given audit lifecycle status.
pub fn can_retry_in_audit(run: &ReviewAuditRun, audit_status: ReviewAuditStatus) -> bool {
    let retryable_node = !matches!(
        run.node_kind,
        ReviewAuditNodeKind::Gate | ReviewAuditNodeKind::Planner
    ) && !matches!(run_effective_node_key(run), "gate" | "planner");
    matches!(
        audit_status,
        ReviewAuditStatus::AwaitingTriage
            | ReviewAuditStatus::AwaitingHuman
            | ReviewAuditStatus::Failed
    ) && run.status == ReviewAuditRunStatus::Failed
        && retryable_node
}

/// Returns true when the human reviewer can interact with the fix queue bar.
pub fn can_interact_with_fix_queue(
    review_status: ReviewStatus,
    audit_status: ReviewAuditStatus,
    eligible_count: usize,
    agent_online: bool,
) -> bool {
    if eligible_count == 0
        || matches!(
            review_status,
            ReviewStatus::Approved | ReviewStatus::Archived
        )
    {
        return false;
    }
    audit_status == ReviewAuditStatus::AwaitingHuman
        || (audit_status == ReviewAuditStatus::AwaitingTriage && !agent_online)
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
    if detail.revision.status == RevisionStatus::Draft {
        return Some("Cannot approve a draft revision before it is ready.");
    }
    if detail.review.status == ReviewStatus::Archived {
        return Some("Reopen this archived review before approving.");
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
    fn can_retry_in_audit_table() {
        let cases = [
            (
                "failed specialist in awaiting_human",
                ReviewAuditStatus::AwaitingHuman,
                ReviewAuditRunStatus::Failed,
                ReviewAuditNodeKind::Specialist,
                "agy:security",
                "agy",
                true,
            ),
            (
                "failed reviewer in awaiting_triage",
                ReviewAuditStatus::AwaitingTriage,
                ReviewAuditRunStatus::Failed,
                ReviewAuditNodeKind::Reviewer,
                "codex:full",
                "codex",
                true,
            ),
            (
                "failed synthesizer in failed audit",
                ReviewAuditStatus::Failed,
                ReviewAuditRunStatus::Failed,
                ReviewAuditNodeKind::Synthesizer,
                "synthesizer",
                "agy",
                true,
            ),
            (
                "failed gate node blocked",
                ReviewAuditStatus::Failed,
                ReviewAuditRunStatus::Failed,
                ReviewAuditNodeKind::Gate,
                "check",
                "gate",
                false,
            ),
            (
                "failed planner fallback key blocked",
                ReviewAuditStatus::AwaitingHuman,
                ReviewAuditRunStatus::Failed,
                ReviewAuditNodeKind::Reviewer,
                "",
                "planner",
                false,
            ),
            (
                "completed run cannot retry",
                ReviewAuditStatus::AwaitingHuman,
                ReviewAuditRunStatus::Completed,
                ReviewAuditNodeKind::Specialist,
                "agy:security",
                "agy",
                false,
            ),
            (
                "reviewing audit blocks retry",
                ReviewAuditStatus::Reviewing,
                ReviewAuditRunStatus::Failed,
                ReviewAuditNodeKind::Specialist,
                "agy:security",
                "agy",
                false,
            ),
            (
                "completed audit blocks retry",
                ReviewAuditStatus::Completed,
                ReviewAuditRunStatus::Failed,
                ReviewAuditNodeKind::Specialist,
                "agy:security",
                "agy",
                false,
            ),
        ];
        for (name, audit_status, status, node_kind, node_key, reviewer, expected) in cases {
            let run = ReviewAuditRun {
                id: 1,
                audit_id: "aud_1".to_string(),
                reviewer: reviewer.to_string(),
                node_key: node_key.to_string(),
                node_kind,
                label: String::new(),
                model: String::new(),
                reasoning_effort: String::new(),
                focus_md: String::new(),
                target_bundles: Vec::new(),
                assigned_skills: Vec::new(),
                raw_finding_count: 0,
                skip_reason: String::new(),
                status,
                stage_message: String::new(),
                session_id: String::new(),
                summary_md: String::new(),
                error_message: String::new(),
                has_prompt: false,
                started_at: None,
                finished_at: None,
                updated_at: ts(),
            };
            assert_eq!(can_retry_in_audit(&run, audit_status), expected, "{name}");
        }
    }

    #[test]
    fn can_interact_with_fix_queue_table() {
        let cases = [
            (
                "awaiting human with eligible findings",
                ReviewStatus::Open,
                ReviewAuditStatus::AwaitingHuman,
                2,
                true,
                true,
            ),
            (
                "awaiting triage while agent offline allows interaction",
                ReviewStatus::ChangesRequested,
                ReviewAuditStatus::AwaitingTriage,
                1,
                false,
                true,
            ),
            (
                "awaiting triage while agent online blocks interaction",
                ReviewStatus::Open,
                ReviewAuditStatus::AwaitingTriage,
                1,
                true,
                false,
            ),
            (
                "zero eligible findings blocks interaction",
                ReviewStatus::Open,
                ReviewAuditStatus::AwaitingHuman,
                0,
                false,
                false,
            ),
            (
                "approved review blocks interaction",
                ReviewStatus::Approved,
                ReviewAuditStatus::AwaitingHuman,
                2,
                false,
                false,
            ),
            (
                "archived review blocks interaction",
                ReviewStatus::Archived,
                ReviewAuditStatus::AwaitingHuman,
                2,
                false,
                false,
            ),
            (
                "reviewing audit blocks interaction",
                ReviewStatus::Open,
                ReviewAuditStatus::Reviewing,
                2,
                false,
                false,
            ),
        ];
        for (name, review_status, audit_status, eligible, online, expected) in cases {
            assert_eq!(
                can_interact_with_fix_queue(review_status, audit_status, eligible, online),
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
                "older revision beats draft, archived, and audit",
                ReviewStatus::Archived,
                1,
                RevisionStatus::Draft,
                Some(ReviewAuditStatus::Reviewing),
                Some("Switch to the latest revision before approving."),
            ),
            (
                "draft revision beats archived and audit",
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
                Some("Reopen this archived review before approving."),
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
