//! Focused unit tests for `ReviewWorkflow`, `AuditPassWorkflow`, triage rules, and delta baselines.

use std::cell::RefCell;

use chrono::{DateTime, Utc};
use krakozhia_protocol::audit::{
    ReviewAuditMode, ReviewAuditRunStatus, ReviewAuditStatus, ReviewModelConfig, ReviewStep,
    SpecialistLens, SynthesizerCluster, SynthesizerDismissal, SynthesizerOutput,
    TriageDecisionInput,
};
use krakozhia_protocol::finding::{
    ReviewFindingCategory, ReviewFindingHumanDecision, ReviewFindingLikelihood,
    ReviewFindingSeverity, ReviewFindingSide, ReviewFindingTriageStatus,
};
use krakozhia_protocol::review::{ReviewStatus, SnapshotOrigin};
use krakozhia_protocol::temporal::{
    AuditManifestGate, AuditPassWorkflowOutput, AuditProgressEvent, CancelAuditInput,
    GeneralReviewInput, PlanOutcome, PlanReviewInput, PlannedSpecialist, PushRevisionInput,
    ReviewPhase, ReviewWorkflowInput, SkippedSpecialist, SpecialistReviewInput, StepOutcome,
    SubmitFixPlanInput, SubmitTriageInput, SynthesisOutcome, SynthesizeInput,
    UpdateReviewStatusInput, VerifiedFinding,
};

use super::ReviewWorkflow;
use super::render::{apply_synthesis_output, render_prior_triage_summary};
use super::state::EnqueueAuditRequest;
use crate::workflows::audit_pass::{AuditOpError, AuditOps, execute_audit_pass};

struct FakeAuditOps {
    wf: RefCell<ReviewWorkflow>,
    now: DateTime<Utc>,
    cancelled: bool,
    empty_plan: bool,
    plan_error: Option<AuditOpError>,
    specialist_fail: Option<SpecialistLens>,
    specialist_cancel: Option<SpecialistLens>,
    findings_to_emit: Vec<VerifiedFinding>,
    synth_output: Option<SynthesizerOutput>,
    synth_error: Option<AuditOpError>,
}

impl FakeAuditOps {
    fn new(wf: ReviewWorkflow, now: DateTime<Utc>) -> Self {
        Self {
            wf: RefCell::new(wf),
            now,
            cancelled: false,
            empty_plan: false,
            plan_error: None,
            specialist_fail: None,
            specialist_cancel: None,
            findings_to_emit: Vec::new(),
            synth_output: None,
            synth_error: None,
        }
    }

    async fn run_pending(&self) -> AuditPassWorkflowOutput {
        let input = self
            .wf
            .borrow_mut()
            .pending_audit
            .take()
            .expect("pending audit must exist");
        let snapshot_key = input.ctx.snapshot_key.clone();
        let output = execute_audit_pass(self, &input).await;
        self.wf
            .borrow_mut()
            .finalize_audit_results(&snapshot_key, output.clone(), self.now);
        output
    }
}

impl AuditOps for FakeAuditOps {
    async fn plan_review(&self, _input: PlanReviewInput) -> Result<PlanOutcome, AuditOpError> {
        if let Some(err) = &self.plan_error {
            return Err(err.clone());
        }
        if self.empty_plan {
            return Ok(PlanOutcome {
                summary: "empty plan".to_string(),
                used_fallback: false,
                error_message: String::new(),
                steps: Vec::new(),
                skipped: Vec::new(),
                session_id: "plan-empty".to_string(),
                started_at: Some(self.now),
                finished_at: Some(self.now),
            });
        }
        Ok(PlanOutcome {
            summary: "plan ok".to_string(),
            used_fallback: false,
            error_message: String::new(),
            steps: vec![
                PlannedSpecialist {
                    lens: SpecialistLens::CorrectnessSecurity,
                    focus_bullets: vec!["Check invariants".to_string()],
                    assigned_skills: vec!["rust-c-rules".to_string()],
                },
                PlannedSpecialist {
                    lens: SpecialistLens::StandardsSimplification,
                    focus_bullets: vec!["Check dead code".to_string()],
                    assigned_skills: Vec::new(),
                },
            ],
            skipped: vec![SkippedSpecialist {
                lens: SpecialistLens::InfraOps,
                reason: "no infra changes".to_string(),
            }],
            session_id: "plan-sess-1".to_string(),
            started_at: Some(self.now),
            finished_at: Some(self.now),
        })
    }

    async fn review_general(
        &self,
        _input: GeneralReviewInput,
    ) -> Result<StepOutcome, AuditOpError> {
        Ok(StepOutcome::Succeeded {
            step: ReviewStep::General,
            summary_md: "general ok".to_string(),
            findings: self.findings_to_emit.clone(),
            session_id: "gen-sess-1".to_string(),
            started_at: Some(self.now),
            finished_at: Some(self.now),
        })
    }

    async fn review_specialist(
        &self,
        lens: SpecialistLens,
        _input: SpecialistReviewInput,
    ) -> Result<StepOutcome, AuditOpError> {
        if self.specialist_cancel == Some(lens) {
            return Err(AuditOpError::Cancelled);
        }
        if self.specialist_fail == Some(lens) {
            return Err(AuditOpError::Failed("specialist crashed".to_string()));
        }
        let findings = if lens == SpecialistLens::CorrectnessSecurity {
            self.findings_to_emit.clone()
        } else {
            Vec::new()
        };
        Ok(StepOutcome::Succeeded {
            step: lens.to_step(),
            summary_md: format!("{lens} ok"),
            findings,
            session_id: format!("sess-{lens}"),
            started_at: Some(self.now),
            finished_at: Some(self.now),
        })
    }

    async fn synthesize_findings(
        &self,
        _input: SynthesizeInput,
    ) -> Result<SynthesisOutcome, AuditOpError> {
        if let Some(err) = &self.synth_error {
            return Err(err.clone());
        }
        Ok(SynthesisOutcome::Succeeded {
            output: self.synth_output.clone().unwrap_or_default(),
            session_id: "synth-sess-1".to_string(),
            started_at: Some(self.now),
            finished_at: Some(self.now),
        })
    }

    async fn emit_progress(&self, event: AuditProgressEvent) {
        self.wf.borrow_mut().apply_audit_progress(event);
    }

    fn is_cancelled(&self) -> bool {
        self.cancelled
    }

    fn now(&self) -> DateTime<Utc> {
        self.now
    }
}

fn sample_finding(title: &str) -> VerifiedFinding {
    VerifiedFinding {
        title: title.to_string(),
        severity: ReviewFindingSeverity::High,
        likelihood: ReviewFindingLikelihood::High,
        category: ReviewFindingCategory::Bug,
        file_path: "src/lib.rs".to_string(),
        side: ReviewFindingSide::After,
        start_line: 10,
        end_line: 12,
        code_snippet: "let x = 1;".to_string(),
        anchor_verified: true,
        body_md: "body".to_string(),
        trigger_md: "trigger".to_string(),
        suggested_fix_md: "fix".to_string(),
        references: Vec::new(),
    }
}

fn base_wf(now: DateTime<Utc>, skip_audit: bool) -> ReviewWorkflow {
    let input = ReviewWorkflowInput {
        review_id: "rev-test1".to_string(),
        project: "krakozhia".to_string(),
        repo_full_name: "rustatian/krakozhia".to_string(),
        title: "Test Review".to_string(),
        branch: "feat/test".to_string(),
        base_ref: "origin/main".to_string(),
        base_sha: "base1".to_string(),
        head_sha: "head1".to_string(),
        snapshot_origin: SnapshotOrigin::Commit,
        design_doc_md: "# Design Spec\nMust hold.".to_string(),
        summary_md: "summary".to_string(),
        snapshot_key: "reviews/rev-test1/rev-1-a1.tar.zst".to_string(),
        gate: AuditManifestGate::default(),
        added_lines: 10,
        deleted_lines: 2,
        file_count: 1,
        models: ReviewModelConfig::default(),
        skip_audit,
        source_agent: "cli".to_string(),
    };
    let mut wf = ReviewWorkflow {
        detail: krakozhia_protocol::review::ReviewDetail {
            review: krakozhia_protocol::review::Review {
                id: input.review_id.clone(),
                project: input.project.clone(),
                repo_full_name: input.repo_full_name.clone(),
                title: input.title.clone(),
                branch: input.branch.clone(),
                base_ref: input.base_ref.clone(),
                base_sha: input.base_sha.clone(),
                design_doc_md: input.design_doc_md.clone(),
                status: ReviewStatus::Open,
                current_revision: 1,
                created_at: now,
                updated_at: now,
            },
            revisions: vec![krakozhia_protocol::review::ReviewRevisionInfo {
                revision: 1,
                head_sha: input.head_sha.clone(),
                step_summary_md: String::new(),
                status: krakozhia_protocol::review::RevisionStatus::Ready,
                source_agent: input.source_agent.clone(),
                created_at: now,
            }],
            revision: krakozhia_protocol::review::ReviewRevision {
                review_id: input.review_id.clone(),
                revision: 1,
                base_sha: input.base_sha.clone(),
                head_sha: input.head_sha.clone(),
                summary_md: input.summary_md.clone(),
                step_summary_md: String::new(),
                snapshot_origin: input.snapshot_origin,
                status: krakozhia_protocol::review::RevisionStatus::Ready,
                source_agent: input.source_agent.clone(),
                created_at: now,
            },
            latest_audit: None,
        },
        models: input.models.clone(),
        prior_audit: None,
        last_audited_snapshot_key: None,
        pending_audit: None,
        active_cancel: None,
        cancel_reason: String::new(),
        next_finding_id: 1,
        next_run_id: 1,
        audit_seq: 0,
        node_sessions: Default::default(),
        file_count: input.file_count,
        added_lines: input.added_lines,
        deleted_lines: input.deleted_lines,
    };
    if !skip_audit {
        wf.enqueue_audit(
            now,
            EnqueueAuditRequest {
                mode: ReviewAuditMode::Full,
                base_revision: 0,
                snapshot_key: input.snapshot_key,
                base_snapshot_key: None,
                prior_triage_md: String::new(),
                gate: input.gate,
                models: input.models,
            },
        );
    }
    wf
}

#[tokio::test]
async fn full_lifecycle_triage_validators_summary_and_delta_push() {
    let now = Utc::now();
    let mut ops = FakeAuditOps::new(base_wf(now, false), now);
    let mut injected = sample_finding("Race\n## Injected Heading");
    injected.file_path = "src/a.rs`\n# Fake Heading".to_string();
    ops.findings_to_emit = vec![
        injected,
        sample_finding("Wrongly clustered"),
        sample_finding("Noisy finding"),
    ];
    ops.synth_output = Some(SynthesizerOutput {
        summary_md: "clustered".to_string(),
        clusters: vec![SynthesizerCluster {
            canonical_finding_id: 1,
            duplicate_ids: vec![2],
            found_by_nodes: vec!["correctness-security".to_string(), "general".to_string()],
        }],
        dismissals: vec![SynthesizerDismissal {
            finding_id: 3,
            reason: "auto dismissed".to_string(),
        }],
    });
    ops.specialist_fail = Some(SpecialistLens::StandardsSimplification);

    ops.run_pending().await;
    assert_eq!(ops.wf.borrow().derive_phase(), ReviewPhase::AwaitingTriage);

    // Summary counts exclude Skipped and duplicates, and count Failed runs separately from Done.
    let pre_summary = ops.wf.borrow().build_summary();
    assert!(pre_summary.review.design_doc_md.is_empty());
    let pre_audit = pre_summary.audit_summary.unwrap();
    assert_eq!(pre_audit.total_reviewers, 2);
    assert_eq!(pre_audit.done_reviewers, 1);
    assert_eq!(pre_audit.failed_reviewers, 1);
    assert_eq!(pre_audit.total_findings, 2); // #1 and #3 (#2 is duplicate of #1)
    assert_eq!(pre_audit.dismissed_count, 1); // #3 auto-dismissed

    let audit_id = ops
        .wf
        .borrow()
        .detail
        .latest_audit
        .as_ref()
        .unwrap()
        .audit
        .id
        .clone();

    // Triage validation rejects empty, Pending, duplicate ID, unknown ID, self-dup, and chains.
    let invalid_triages = vec![
        SubmitTriageInput {
            audit_id: "wrong-audit".to_string(),
            summary_md: "bad".to_string(),
            decisions: Vec::new(),
        },
        SubmitTriageInput {
            audit_id: audit_id.clone(),
            summary_md: "empty".to_string(),
            decisions: Vec::new(),
        },
        SubmitTriageInput {
            audit_id: audit_id.clone(),
            summary_md: "pending".to_string(),
            decisions: vec![TriageDecisionInput {
                finding_id: 1,
                triage_status: ReviewFindingTriageStatus::Pending,
                likelihood: None,
                duplicate_of_id: None,
                main_agent_note: String::new(),
            }],
        },
        SubmitTriageInput {
            audit_id: audit_id.clone(),
            summary_md: "dup decision".to_string(),
            decisions: vec![
                TriageDecisionInput {
                    finding_id: 1,
                    triage_status: ReviewFindingTriageStatus::Confirmed,
                    likelihood: None,
                    duplicate_of_id: None,
                    main_agent_note: String::new(),
                },
                TriageDecisionInput {
                    finding_id: 1,
                    triage_status: ReviewFindingTriageStatus::Confirmed,
                    likelihood: None,
                    duplicate_of_id: None,
                    main_agent_note: String::new(),
                },
            ],
        },
        SubmitTriageInput {
            audit_id: audit_id.clone(),
            summary_md: "unknown".to_string(),
            decisions: vec![TriageDecisionInput {
                finding_id: 999,
                triage_status: ReviewFindingTriageStatus::Confirmed,
                likelihood: None,
                duplicate_of_id: None,
                main_agent_note: String::new(),
            }],
        },
        SubmitTriageInput {
            audit_id: audit_id.clone(),
            summary_md: "self-dup".to_string(),
            decisions: vec![TriageDecisionInput {
                finding_id: 1,
                triage_status: ReviewFindingTriageStatus::Confirmed,
                likelihood: None,
                duplicate_of_id: Some(1),
                main_agent_note: String::new(),
            }],
        },
        SubmitTriageInput {
            audit_id: audit_id.clone(),
            summary_md: "chain".to_string(),
            decisions: vec![
                TriageDecisionInput {
                    finding_id: 1,
                    triage_status: ReviewFindingTriageStatus::Confirmed,
                    likelihood: None,
                    duplicate_of_id: Some(3),
                    main_agent_note: String::new(),
                },
                TriageDecisionInput {
                    finding_id: 3,
                    triage_status: ReviewFindingTriageStatus::Dismissed,
                    likelihood: None,
                    duplicate_of_id: None,
                    main_agent_note: String::new(),
                },
            ],
        },
    ];
    for bad in invalid_triages {
        assert!(
            ops.wf.borrow().check_submit_triage(&bad).is_err(),
            "expected triage rejection for {:?}",
            bad.summary_md
        );
    }

    // Valid triage un-clusters #2 and confirms #1 and #2.
    let valid_triage = SubmitTriageInput {
        audit_id: audit_id.clone(),
        summary_md: "verified\n## Fake".to_string(),
        decisions: vec![
            TriageDecisionInput {
                finding_id: 1,
                triage_status: ReviewFindingTriageStatus::Confirmed,
                likelihood: None,
                duplicate_of_id: None,
                main_agent_note: "confirmed\n# Inject".to_string(),
            },
            TriageDecisionInput {
                finding_id: 2,
                triage_status: ReviewFindingTriageStatus::Confirmed,
                likelihood: None,
                duplicate_of_id: None,
                main_agent_note: "distinct issue".to_string(),
            },
        ],
    };
    ops.wf.borrow().check_submit_triage(&valid_triage).unwrap();
    ops.wf.borrow_mut().apply_submit_triage(now, valid_triage);
    assert_eq!(ops.wf.borrow().derive_phase(), ReviewPhase::AwaitingHuman);

    // Fix plan rejects dismissed finding #3; approves #1.
    assert!(
        ops.wf
            .borrow()
            .check_submit_fix_plan(&SubmitFixPlanInput {
                audit_id: audit_id.clone(),
                approved_finding_ids: vec![3],
            })
            .is_err()
    );
    let plan = SubmitFixPlanInput {
        audit_id,
        approved_finding_ids: vec![1],
    };
    ops.wf.borrow().check_submit_fix_plan(&plan).unwrap();
    ops.wf.borrow_mut().apply_submit_fix_plan(now, plan);
    assert_eq!(ops.wf.borrow().derive_phase(), ReviewPhase::FixesApproved);
    assert_eq!(
        ops.wf
            .borrow()
            .detail
            .latest_audit
            .as_ref()
            .unwrap()
            .findings[1]
            .human_decision,
        ReviewFindingHumanDecision::Rejected
    );
    let fix_summary = ops.wf.borrow().build_summary().audit_summary.unwrap();
    assert_eq!(fix_summary.total_findings, 3);
    assert_eq!(fix_summary.confirmed_count, 2);
    assert_eq!(fix_summary.dismissed_count, 1);
    assert_eq!(fix_summary.approved_fix_count, 1);

    // Approve is blocked on FixesApproved and mismatched expected_revision.
    assert!(
        ops.wf
            .borrow()
            .check_update_status(&UpdateReviewStatusInput {
                status: ReviewStatus::Approved,
                expected_revision: Some(1),
            })
            .is_err()
    );
    assert!(
        ops.wf
            .borrow()
            .check_update_status(&UpdateReviewStatusInput {
                status: ReviewStatus::Open,
                expected_revision: Some(99),
            })
            .is_err()
    );

    // Pushing Revision 2 rejects mismatched expected_revision and runs Delta with sanitized PRIOR_TRIAGE.md.
    let mut rev2 = PushRevisionInput {
        expected_revision: Some(99),
        head_sha: "head2".to_string(),
        snapshot_key: "reviews/rev-test1/rev-2-a1.tar.zst".to_string(),
        fixed_finding_ids: vec![1],
        ..Default::default()
    };
    assert!(ops.wf.borrow().check_push_revision(&rev2).is_err());
    rev2.expected_revision = Some(2);
    ops.wf.borrow().check_push_revision(&rev2).unwrap();
    ops.wf.borrow_mut().apply_push_revision(now, rev2);

    let wf_ref = ops.wf.borrow();
    let pending = wf_ref.pending_audit.as_ref().unwrap();
    assert_eq!(pending.ctx.mode, ReviewAuditMode::Delta);
    assert_eq!(pending.ctx.base_revision, 1);
    assert_eq!(
        pending.ctx.base_snapshot_key.as_deref(),
        Some("reviews/rev-test1/rev-1-a1.tar.zst")
    );
    assert!(
        !pending
            .ctx
            .prior_triage_md
            .contains("\n## Injected Heading")
    );
    assert!(!pending.ctx.prior_triage_md.contains("\n# Fake Heading"));
    assert!(pending.ctx.prior_triage_md.contains("[fixed in rev 2]"));
}

#[tokio::test]
async fn failed_or_cancelled_audit_does_not_advance_delta_baseline() {
    let now = Utc::now();
    let mut ops = FakeAuditOps::new(base_wf(now, false), now);
    ops.plan_error = Some(AuditOpError::Failed("planner crashed".to_string()));
    ops.run_pending().await;
    assert_eq!(ops.wf.borrow().derive_phase(), ReviewPhase::Failed);
    assert!(ops.wf.borrow().last_audited_snapshot_key.is_none());

    // Revision 2 after a failed Revision 1 must run in Full mode (not Delta).
    let rev2 = PushRevisionInput {
        expected_revision: Some(2),
        head_sha: "head2".to_string(),
        snapshot_key: "reviews/rev-test1/rev-2-a1.tar.zst".to_string(),
        ..Default::default()
    };
    ops.wf.borrow_mut().apply_push_revision(now, rev2);
    let pending = ops.wf.borrow().pending_audit.clone().unwrap();
    assert_eq!(pending.ctx.mode, ReviewAuditMode::Full);
    assert_eq!(pending.ctx.base_revision, 0);
    assert!(pending.ctx.base_snapshot_key.is_none());
    assert!(ops.wf.borrow().prior_audit.is_none());

    // Now succeed Revision 2, then cancel Revision 3, and verify Revision 4 still diffs against Revision 2.
    ops.plan_error = None;
    ops.run_pending().await;
    assert_eq!(
        ops.wf.borrow().last_audited_snapshot_key.as_deref(),
        Some("reviews/rev-test1/rev-2-a1.tar.zst")
    );

    ops.wf.borrow_mut().apply_push_revision(
        now,
        PushRevisionInput {
            expected_revision: Some(3),
            head_sha: "head3".to_string(),
            snapshot_key: "reviews/rev-test1/rev-3-a1.tar.zst".to_string(),
            ..Default::default()
        },
    );
    ops.specialist_cancel = Some(SpecialistLens::StandardsSimplification);
    ops.run_pending().await;
    {
        let wf = ops.wf.borrow();
        let latest = wf.detail.latest_audit.as_ref().unwrap();
        assert_eq!(latest.audit.status, ReviewAuditStatus::Cancelled);
        let cancelled_run = latest
            .runs
            .iter()
            .find(|r| r.node_key == ReviewStep::StandardsSimplification.node_key())
            .unwrap();
        assert_eq!(cancelled_run.status, ReviewAuditRunStatus::Cancelled);
        assert!(cancelled_run.finished_at.is_some());
    }

    ops.wf.borrow_mut().apply_push_revision(
        now,
        PushRevisionInput {
            expected_revision: Some(4),
            head_sha: "head4".to_string(),
            snapshot_key: "reviews/rev-test1/rev-4-a1.tar.zst".to_string(),
            ..Default::default()
        },
    );
    let rev4_pending = ops.wf.borrow().pending_audit.clone().unwrap();
    assert_eq!(rev4_pending.ctx.mode, ReviewAuditMode::Delta);
    assert_eq!(rev4_pending.ctx.base_revision, 2);
    assert_eq!(
        rev4_pending.ctx.base_snapshot_key.as_deref(),
        Some("reviews/rev-test1/rev-2-a1.tar.zst")
    );
}

#[test]
fn archived_review_blocks_approve_and_push_and_synthesis_preserves_existing_note() {
    let now = Utc::now();
    let mut wf = base_wf(now, false);
    wf.apply_update_status(
        now,
        UpdateReviewStatusInput {
            status: ReviewStatus::Archived,
            expected_revision: Some(1),
        },
    );
    assert_eq!(wf.derive_phase(), ReviewPhase::Archived);
    assert!(wf.pending_audit.is_none());
    assert_eq!(
        wf.detail.latest_audit.as_ref().unwrap().audit.status,
        ReviewAuditStatus::Cancelled
    );
    assert!(
        wf.check_update_status(&UpdateReviewStatusInput {
            status: ReviewStatus::Approved,
            expected_revision: Some(1),
        })
        .is_err()
    );
    assert!(
        wf.check_push_revision(&PushRevisionInput {
            expected_revision: Some(2),
            snapshot_key: "reviews/rev-test1/rev-2-a1.tar.zst".to_string(),
            ..Default::default()
        })
        .is_err()
    );
    let audit_id = wf.detail.latest_audit.as_ref().unwrap().audit.id.clone();
    assert!(
        wf.check_cancel_audit(&CancelAuditInput {
            audit_id,
            reason: "again".to_string(),
        })
        .is_err()
    );

    // Synthesis preserves non-empty main_agent_note and ignores unknown canonical IDs.
    let make_rf = |id: i64, reviewer: &str, file_path: &str, note: &str| {
        krakozhia_protocol::finding::ReviewFinding {
            id,
            audit_id: "aud-1".to_string(),
            review_id: "rev-test1".to_string(),
            revision: 1,
            reviewer: reviewer.to_string(),
            node_key: "correctness-security".to_string(),
            found_by_nodes: vec!["correctness-security".to_string()],
            anchor_verified: Some(true),
            duplicate_of_id: None,
            severity: ReviewFindingSeverity::Medium,
            likelihood: ReviewFindingLikelihood::Medium,
            category: ReviewFindingCategory::Bug,
            file_path: file_path.to_string(),
            side: ReviewFindingSide::After,
            start_line: 1,
            end_line: 2,
            code_snippet: String::new(),
            title: "Title".to_string(),
            body_md: "body".to_string(),
            trigger_md: String::new(),
            suggested_fix_md: String::new(),
            references: Vec::new(),
            triage_status: ReviewFindingTriageStatus::Pending,
            main_agent_note: note.to_string(),
            human_decision: ReviewFindingHumanDecision::Pending,
            fixed_in_revision: 0,
            created_at: now,
            updated_at: now,
        }
    };
    let mut findings = vec![make_rf(1, "reviewer", "src/lib.rs", "keep existing note")];
    apply_synthesis_output(
        &mut findings,
        &SynthesizerOutput {
            summary_md: String::new(),
            clusters: vec![SynthesizerCluster {
                canonical_finding_id: 999,
                duplicate_ids: vec![1],
                found_by_nodes: vec!["general".to_string()],
            }],
            dismissals: vec![SynthesizerDismissal {
                finding_id: 1,
                reason: "overwrite attempt".to_string(),
            }],
        },
        now,
    );
    assert_eq!(findings[0].duplicate_of_id, None);
    assert_eq!(findings[0].main_agent_note, "keep existing note");

    // PRIOR_TRIAGE sanitization strips control chars and backticks from file_path and reviewer.
    let mut audit_detail = wf.detail.latest_audit.clone().unwrap();
    audit_detail
        .findings
        .push(make_rf(7, "rev`\n# Bad", "src/x.rs`\n# Inject", ""));
    let rendered = render_prior_triage_summary(&audit_detail);
    assert!(!rendered.contains("\n# Bad"));
    assert!(!rendered.contains("\n# Inject"));

    // Overlapping and cyclic clusters flatten to the declared canonical root (3, never listed as a duplicate).
    let mut chained = vec![
        make_rf(1, "reviewer", "src/a.rs", ""),
        make_rf(2, "reviewer", "src/a.rs", ""),
        make_rf(3, "reviewer", "src/a.rs", ""),
    ];
    apply_synthesis_output(
        &mut chained,
        &SynthesizerOutput {
            summary_md: String::new(),
            clusters: vec![
                SynthesizerCluster {
                    canonical_finding_id: 1,
                    duplicate_ids: vec![2],
                    found_by_nodes: vec!["general".to_string()],
                },
                SynthesizerCluster {
                    canonical_finding_id: 2,
                    duplicate_ids: vec![1],
                    found_by_nodes: vec!["tests-verification".to_string()],
                },
                SynthesizerCluster {
                    canonical_finding_id: 3,
                    duplicate_ids: vec![1],
                    found_by_nodes: vec!["performance-systems".to_string()],
                },
            ],
            dismissals: Vec::new(),
        },
        now,
    );
    assert_eq!(chained[0].duplicate_of_id, Some(3));
    assert_eq!(chained[1].duplicate_of_id, Some(3));
    assert_eq!(chained[2].duplicate_of_id, None);
    assert!(chained[2].found_by_nodes.iter().any(|n| n == "general"));

    // Higher canonical ID survives when a lower-ID duplicate is dismissed, keeping the audit in AwaitingTriage.
    let mut higher_canon = vec![
        make_rf(1, "reviewer", "src/b.rs", ""),
        make_rf(5, "reviewer", "src/b.rs", ""),
    ];
    apply_synthesis_output(
        &mut higher_canon,
        &SynthesizerOutput {
            summary_md: String::new(),
            clusters: vec![SynthesizerCluster {
                canonical_finding_id: 5,
                duplicate_ids: vec![1],
                found_by_nodes: vec!["correctness-security".to_string()],
            }],
            dismissals: vec![SynthesizerDismissal {
                finding_id: 1,
                reason: "broken anchor".to_string(),
            }],
        },
        now,
    );
    assert_eq!(higher_canon[0].duplicate_of_id, Some(5));
    assert_eq!(
        higher_canon[0].triage_status,
        ReviewFindingTriageStatus::Dismissed
    );
    assert_eq!(higher_canon[1].duplicate_of_id, None);
    assert_eq!(
        higher_canon[1].triage_status,
        ReviewFindingTriageStatus::Pending
    );

    // Archiving a review in AwaitingTriage cancels the audit so completed memos never stay blocking.
    let mut triage_wf = base_wf(now, false);
    triage_wf.pending_audit = None;
    triage_wf.detail.latest_audit.as_mut().unwrap().audit.status =
        ReviewAuditStatus::AwaitingTriage;
    triage_wf.apply_update_status(
        now,
        UpdateReviewStatusInput {
            status: ReviewStatus::Archived,
            expected_revision: Some(1),
        },
    );
    assert_eq!(
        triage_wf.detail.latest_audit.as_ref().unwrap().audit.status,
        ReviewAuditStatus::Cancelled
    );

    // Child output finishing normally after review was archived still finalizes as Cancelled.
    let mut race_wf = base_wf(now, false);
    race_wf.detail.review.status = ReviewStatus::Archived;
    race_wf.finalize_audit_results(
        "reviews/rev-test1/rev-1-a1.tar.zst",
        AuditPassWorkflowOutput {
            plan: None,
            steps: Vec::new(),
            synthesis: None,
            findings: vec![make_rf(1, "reviewer", "src/c.rs", "")],
            next_finding_id: 2,
            cancelled: false,
        },
        now,
    );
    assert_eq!(
        race_wf.detail.latest_audit.as_ref().unwrap().audit.status,
        ReviewAuditStatus::Cancelled
    );
}

#[tokio::test]
async fn tiny_diff_empty_plan_synth_error_cancel_empty_fix_plan_and_closed_guards() {
    let now = Utc::now();

    // 1. Tiny diff runs review_general directly without planner; synth_error keeps findings awaiting triage.
    let mut tiny_wf = base_wf(now, true);
    tiny_wf.enqueue_audit(
        now,
        EnqueueAuditRequest {
            mode: ReviewAuditMode::Full,
            base_revision: 0,
            snapshot_key: "reviews/rev-test1/rev-1-t1.tar.zst".to_string(),
            base_snapshot_key: None,
            prior_triage_md: String::new(),
            gate: AuditManifestGate {
                tiny_diff: true,
                ..Default::default()
            },
            models: ReviewModelConfig::default(),
        },
    );
    let mut tiny_ops = FakeAuditOps::new(tiny_wf, now);
    tiny_ops.findings_to_emit = vec![sample_finding("Tiny bug")];
    tiny_ops.synth_error = Some(AuditOpError::Failed("synth timeout".to_string()));
    let tiny_out = tiny_ops.run_pending().await;
    assert_eq!(tiny_out.steps.len(), 1);
    assert!(matches!(
        tiny_out.synthesis,
        Some(SynthesisOutcome::Failed { .. })
    ));
    let tiny_audit = tiny_ops.wf.borrow().detail.latest_audit.clone().unwrap();
    assert_eq!(tiny_audit.audit.status, ReviewAuditStatus::AwaitingTriage);
    assert!(tiny_audit.runs.iter().any(|r| r.node_key == "general"));
    assert!(!tiny_audit.runs.iter().any(|r| r.node_key == "planner"));

    // Empty fix plan transitions audit to Completed instead of FixesApproved.
    let tiny_audit_id = tiny_audit.audit.id.clone();
    tiny_ops.wf.borrow_mut().apply_submit_triage(
        now,
        SubmitTriageInput {
            audit_id: tiny_audit_id.clone(),
            summary_md: "confirmed".to_string(),
            decisions: vec![TriageDecisionInput {
                finding_id: 1,
                triage_status: ReviewFindingTriageStatus::Confirmed,
                likelihood: None,
                duplicate_of_id: None,
                main_agent_note: "real".to_string(),
            }],
        },
    );
    let empty_plan = SubmitFixPlanInput {
        audit_id: tiny_audit_id.clone(),
        approved_finding_ids: Vec::new(),
    };
    tiny_ops
        .wf
        .borrow()
        .check_submit_fix_plan(&empty_plan)
        .unwrap();
    tiny_ops
        .wf
        .borrow_mut()
        .apply_submit_fix_plan(now, empty_plan);
    assert_eq!(
        tiny_ops
            .wf
            .borrow()
            .detail
            .latest_audit
            .as_ref()
            .unwrap()
            .audit
            .status,
        ReviewAuditStatus::Completed
    );

    // Approved review rejects reopening or pushing; closed-review guards reject valid non-terminal audit updates.
    tiny_ops.wf.borrow_mut().apply_update_status(
        now,
        UpdateReviewStatusInput {
            status: ReviewStatus::Approved,
            expected_revision: Some(1),
        },
    );
    for status in [ReviewStatus::Open, ReviewStatus::ChangesRequested] {
        let err = tiny_ops
            .wf
            .borrow()
            .check_update_status(&UpdateReviewStatusInput {
                status,
                expected_revision: Some(1),
            })
            .unwrap_err();
        assert!(err.to_string().contains("closed review"), "{err}");
    }

    // Unmasked closed-review validator checks: each payload succeeds on an open review and fails with "closed review" once closed.
    let mut guard_wf = tiny_ops.wf.into_inner();
    let valid_triage = SubmitTriageInput {
        audit_id: tiny_audit_id.clone(),
        summary_md: "valid".to_string(),
        decisions: vec![TriageDecisionInput {
            finding_id: 1,
            triage_status: ReviewFindingTriageStatus::Confirmed,
            likelihood: None,
            duplicate_of_id: None,
            main_agent_note: "confirmed".to_string(),
        }],
    };
    let valid_fix_plan = SubmitFixPlanInput {
        audit_id: tiny_audit_id.clone(),
        approved_finding_ids: vec![1],
    };
    let valid_cancel = CancelAuditInput {
        audit_id: tiny_audit_id,
        reason: "cancel".to_string(),
    };

    guard_wf.detail.review.status = ReviewStatus::Open;
    guard_wf.detail.latest_audit.as_mut().unwrap().audit.status = ReviewAuditStatus::AwaitingTriage;
    guard_wf.detail.latest_audit.as_mut().unwrap().findings[0].triage_status =
        ReviewFindingTriageStatus::Pending;
    guard_wf.check_submit_triage(&valid_triage).unwrap();
    guard_wf.detail.review.status = ReviewStatus::Archived;
    assert!(
        guard_wf
            .check_submit_triage(&valid_triage)
            .unwrap_err()
            .to_string()
            .contains("closed review")
    );

    guard_wf.detail.review.status = ReviewStatus::Open;
    guard_wf.detail.latest_audit.as_mut().unwrap().audit.status = ReviewAuditStatus::AwaitingHuman;
    guard_wf.detail.latest_audit.as_mut().unwrap().findings[0].triage_status =
        ReviewFindingTriageStatus::Confirmed;
    guard_wf.check_submit_fix_plan(&valid_fix_plan).unwrap();
    guard_wf.detail.review.status = ReviewStatus::Approved;
    assert!(
        guard_wf
            .check_submit_fix_plan(&valid_fix_plan)
            .unwrap_err()
            .to_string()
            .contains("closed review")
    );

    guard_wf.detail.review.status = ReviewStatus::Open;
    guard_wf.detail.latest_audit.as_mut().unwrap().audit.status = ReviewAuditStatus::Reviewing;
    guard_wf.check_cancel_audit(&valid_cancel).unwrap();
    guard_wf.detail.review.status = ReviewStatus::Archived;
    assert!(
        guard_wf
            .check_cancel_audit(&valid_cancel)
            .unwrap_err()
            .to_string()
            .contains("closed review")
    );

    // 2. Empty planner output falls back to review_general while preserving planner outcome.
    let mut empty_plan_ops = FakeAuditOps::new(base_wf(now, false), now);
    empty_plan_ops.empty_plan = true;
    let empty_out = empty_plan_ops.run_pending().await;
    assert!(empty_out.plan.is_some());
    assert!(
        empty_plan_ops
            .wf
            .borrow()
            .detail
            .latest_audit
            .as_ref()
            .unwrap()
            .runs
            .iter()
            .any(|r| r.node_key == "general")
    );

    // 3. Cancellation via ops.cancelled marks audit Cancelled; apply_cancel_audit cancels pending audit.
    let mut cancel_ops = FakeAuditOps::new(base_wf(now, false), now);
    cancel_ops.cancelled = true;
    let cancel_out = cancel_ops.run_pending().await;
    assert!(cancel_out.cancelled);
    assert_eq!(
        cancel_ops
            .wf
            .borrow()
            .detail
            .latest_audit
            .as_ref()
            .unwrap()
            .audit
            .status,
        ReviewAuditStatus::Cancelled
    );

    let mut direct_cancel_wf = base_wf(now, false);
    let direct_audit_id = direct_cancel_wf
        .detail
        .latest_audit
        .as_ref()
        .unwrap()
        .audit
        .id
        .clone();
    direct_cancel_wf.apply_cancel_audit(
        now,
        CancelAuditInput {
            audit_id: direct_audit_id,
            reason: "stop now".to_string(),
        },
    );
    let latest = direct_cancel_wf.detail.latest_audit.as_ref().unwrap();
    assert_eq!(latest.audit.status, ReviewAuditStatus::Cancelled);
    assert_eq!(latest.audit.error_message, "stop now");
    assert!(direct_cancel_wf.pending_audit.is_none());
}
