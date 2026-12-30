//! Deterministic unit tests for inlined `ReviewWorkflow` audit passes, fan-out verification, and KB sync.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;

use chrono::{DateTime, Duration, Utc};
use krakozhia_protocol::audit::{
    BrokenAnchorDismissal, DeduplicatorOutput, DuplicateCluster, PlannedSpecialist,
    ReviewAuditMode, ReviewAuditRunStatus, ReviewAuditStatus, ReviewStep, SpecialistLens,
    VerifierBatchOutput, VerifierFindingVerdict, VerifierVerdictKind,
};
use krakozhia_protocol::finding::{
    FindingVerificationStatus, ReviewFinding, ReviewFindingCategory, ReviewFindingLikelihood,
    ReviewFindingSeverity, ReviewFindingSide,
};
use krakozhia_protocol::lsp::{
    LspServerState, LspServerStatus, LspWorkspacePrepareRequest, LspWorkspacePrepareResponse,
    StaticDiagnostic, StaticDiagnosticSeverity,
};
use krakozhia_protocol::review::ReviewStatus;
use krakozhia_protocol::temporal::{
    AuditManifestGate, CancelAuditInput, DeduplicateInput, DeduplicateOutcome, GeneralReviewInput,
    PlanOutcome, PlanReviewInput, PushRevisionInput, ReviewActivityContext, ReviewPhase,
    ReviewWorkflowInput, SpecialistReviewInput, StepOutcome, SubmitFixPlanInput,
    UpdateReviewStatusInput, VerifiedFinding, VerifyBatchInput, VerifyBatchOutcome,
};

use super::ReviewWorkflow;
use crate::audit_pass::{
    AuditOpError, AuditOps, AuditProgress, MAX_PARALLEL_VERIFIERS, MAX_VERIFIER_BATCH_SIZE,
    build_verifier_batches, execute_audit_pass,
};

struct FakeAuditOps {
    wf: RefCell<ReviewWorkflow>,
    now: Cell<DateTime<Utc>>,
    cancelled: Cell<bool>,
    lsp_prepare: RefCell<Result<Option<LspWorkspacePrepareResponse>, AuditOpError>>,
    plan: RefCell<Result<PlanOutcome, AuditOpError>>,
    general: RefCell<Result<StepOutcome, AuditOpError>>,
    specialists: RefCell<BTreeMap<SpecialistLens, Result<StepOutcome, AuditOpError>>>,
    dedup: RefCell<Result<DeduplicateOutcome, AuditOpError>>,
    verifiers: RefCell<BTreeMap<u32, Result<VerifyBatchOutcome, AuditOpError>>>,
    lsp_prepare_calls: Cell<usize>,
    plan_calls: Cell<usize>,
    general_calls: Cell<usize>,
    dedup_calls: Cell<usize>,
    verify_calls: Cell<usize>,
    last_lsp_req: RefCell<Option<LspWorkspacePrepareRequest>>,
    last_plan_ctx: RefCell<Option<ReviewActivityContext>>,
    last_general_ctx: RefCell<Option<ReviewActivityContext>>,
    last_specialist_ctx: RefCell<Option<ReviewActivityContext>>,
    last_dedup_ctx: RefCell<Option<ReviewActivityContext>>,
    last_verify_ctx: RefCell<Option<ReviewActivityContext>>,
    call_order: RefCell<Vec<&'static str>>,
    cancel_after_specialist: Cell<bool>,
}

impl FakeAuditOps {
    fn new(wf: ReviewWorkflow, now: DateTime<Utc>) -> Self {
        Self {
            wf: RefCell::new(wf),
            now: Cell::new(now),
            cancelled: Cell::new(false),
            lsp_prepare: RefCell::new(Ok(None)),
            plan: RefCell::new(Ok(PlanOutcome {
                summary: "plan ok".to_string(),
                steps: vec![PlannedSpecialist {
                    lens: SpecialistLens::CorrectnessSecurity,
                    focus_bullets: vec!["Check locks".to_string()],
                    assigned_skills: vec!["rust-c-rules".to_string()],
                }],
                ..Default::default()
            })),
            general: RefCell::new(Ok(StepOutcome::Succeeded {
                step: ReviewStep::General,
                findings: Vec::new(),
                started_at: Some(now),
                finished_at: Some(now),
            })),
            specialists: RefCell::new(BTreeMap::new()),
            dedup: RefCell::new(Ok(DeduplicateOutcome::Succeeded {
                output: DeduplicatorOutput::default(),
                started_at: Some(now),
                finished_at: Some(now),
            })),
            verifiers: RefCell::new(BTreeMap::new()),
            lsp_prepare_calls: Cell::new(0),
            plan_calls: Cell::new(0),
            general_calls: Cell::new(0),
            dedup_calls: Cell::new(0),
            verify_calls: Cell::new(0),
            last_lsp_req: RefCell::new(None),
            last_plan_ctx: RefCell::new(None),
            last_general_ctx: RefCell::new(None),
            last_specialist_ctx: RefCell::new(None),
            last_dedup_ctx: RefCell::new(None),
            last_verify_ctx: RefCell::new(None),
            call_order: RefCell::new(Vec::new()),
            cancel_after_specialist: Cell::new(false),
        }
    }

    async fn run_pending_audit(&self) {
        let input = self
            .wf
            .borrow_mut()
            .pending_audit
            .take()
            .expect("pending audit must exist");
        let snapshot_key = input.ctx.snapshot_key.clone();
        let output = execute_audit_pass(self, &input).await;
        let now = self.now.get();
        self.wf
            .borrow_mut()
            .finalize_audit_results(&snapshot_key, output, now);
    }
}

impl AuditOps for FakeAuditOps {
    async fn prepare_lsp_workspace(
        &self,
        input: LspWorkspacePrepareRequest,
    ) -> Result<Option<LspWorkspacePrepareResponse>, AuditOpError> {
        self.lsp_prepare_calls.set(self.lsp_prepare_calls.get() + 1);
        self.call_order.borrow_mut().push("lsp_prepare");
        *self.last_lsp_req.borrow_mut() = Some(input);
        self.lsp_prepare.borrow().clone()
    }

    async fn plan_review(&self, input: PlanReviewInput) -> Result<PlanOutcome, AuditOpError> {
        self.plan_calls.set(self.plan_calls.get() + 1);
        self.call_order.borrow_mut().push("plan");
        *self.last_plan_ctx.borrow_mut() = Some(input.ctx);
        self.plan.borrow().clone()
    }

    async fn review_general(&self, input: GeneralReviewInput) -> Result<StepOutcome, AuditOpError> {
        self.general_calls.set(self.general_calls.get() + 1);
        self.call_order.borrow_mut().push("general");
        *self.last_general_ctx.borrow_mut() = Some(input.ctx);
        self.general.borrow().clone()
    }

    async fn review_specialist(
        &self,
        lens: SpecialistLens,
        input: SpecialistReviewInput,
    ) -> Result<StepOutcome, AuditOpError> {
        *self.last_specialist_ctx.borrow_mut() = Some(input.ctx);
        if self.cancel_after_specialist.get() {
            self.cancelled.set(true);
            return Err(AuditOpError::Cancelled);
        }
        self.specialists
            .borrow()
            .get(&lens)
            .cloned()
            .unwrap_or_else(|| {
                Ok(StepOutcome::Succeeded {
                    step: lens.to_step(),
                    findings: Vec::new(),
                    started_at: Some(self.now.get()),
                    finished_at: Some(self.now.get()),
                })
            })
    }

    async fn deduplicate_findings(
        &self,
        input: DeduplicateInput,
    ) -> Result<DeduplicateOutcome, AuditOpError> {
        self.dedup_calls.set(self.dedup_calls.get() + 1);
        *self.last_dedup_ctx.borrow_mut() = Some(input.ctx);
        self.dedup.borrow().clone()
    }

    async fn verify_findings(
        &self,
        input: VerifyBatchInput,
    ) -> Result<VerifyBatchOutcome, AuditOpError> {
        self.verify_calls.set(self.verify_calls.get() + 1);
        *self.last_verify_ctx.borrow_mut() = Some(input.ctx.clone());
        if let Some(res) = self.verifiers.borrow().get(&input.batch_index) {
            return res.clone();
        }
        let verdicts = input
            .findings
            .iter()
            .map(|f| VerifierFindingVerdict {
                finding_id: f.id,
                verdict: VerifierVerdictKind::Verified,
                calibrated_severity: f.severity,
                calibrated_likelihood: f.likelihood,
                verifier_note: format!("Verified at {}:{}", f.file_path, f.start_line),
            })
            .collect();
        Ok(VerifyBatchOutcome::Succeeded {
            batch_index: input.batch_index,
            output: VerifierBatchOutput {
                summary_md: "verified".to_string(),
                verdicts,
            },
            started_at: Some(self.now.get()),
            finished_at: Some(self.now.get()),
        })
    }

    fn emit_progress(&self, progress: AuditProgress) {
        self.wf.borrow_mut().apply_audit_progress(progress);
    }

    fn is_cancelled(&self) -> bool {
        self.cancelled.get()
    }

    fn now(&self) -> DateTime<Utc> {
        self.now.get()
    }
}

fn sample_finding(
    title: &str,
    file_path: &str,
    severity: ReviewFindingSeverity,
) -> VerifiedFinding {
    VerifiedFinding {
        title: title.to_string(),
        severity,
        likelihood: ReviewFindingLikelihood::High,
        category: ReviewFindingCategory::Bug,
        file_path: file_path.to_string(),
        side: ReviewFindingSide::After,
        start_line: 10,
        end_line: 14,
        code_snippet: "let x = 1;".to_string(),
        anchor_verified: true,
        body_md: "Detailed finding body".to_string(),
        trigger_md: "Call trigger()".to_string(),
        suggested_fix_md: "Fix it".to_string(),
        references: Vec::new(),
    }
}

fn base_wf_with_gate(now: DateTime<Utc>, gate: AuditManifestGate) -> ReviewWorkflow {
    ReviewWorkflow::from_input(
        now,
        ReviewWorkflowInput {
            review_id: "rev-test1".to_string(),
            project: "krakozhia".to_string(),
            repo_full_name: "rustatian/krakozhia".to_string(),
            title: "Test Review".to_string(),
            branch: "feat/test".to_string(),
            base_ref: "origin/main".to_string(),
            base_sha: "base1".to_string(),
            head_sha: "head1".to_string(),
            summary_md: "summary".to_string(),
            snapshot_key: "reviews/rev-test1/rev-1-a1.tar.zst".to_string(),
            gate,
            added_lines: 10,
            deleted_lines: 2,
            file_count: 1,
        },
    )
}

fn base_wf(now: DateTime<Utc>, tiny_diff: bool) -> ReviewWorkflow {
    base_wf_with_gate(
        now,
        AuditManifestGate {
            tiny_diff,
            ..Default::default()
        },
    )
}

#[test]
fn verifier_batches_group_by_file_and_cap_at_six_parallel_workers() {
    let make =
        |id: i64, file: &str, status: FindingVerificationStatus, dup: Option<i64>| ReviewFinding {
            id,
            file_path: file.to_string(),
            verification_status: status,
            duplicate_of_id: dup,
            ..Default::default()
        };

    assert!(build_verifier_batches(&[]).is_empty());

    // Eligible primary findings group by file up to 3 per batch; dismissed and duplicates are skipped.
    let mixed = vec![
        make(1, "src/b.rs", FindingVerificationStatus::Pending, None),
        make(2, "src/a.rs", FindingVerificationStatus::Pending, None),
        make(3, "src/a.rs", FindingVerificationStatus::Pending, None),
        make(4, "src/a.rs", FindingVerificationStatus::Pending, None),
        make(
            5,
            "src/c.rs",
            FindingVerificationStatus::VerifierDismissed,
            None,
        ),
        make(6, "src/a.rs", FindingVerificationStatus::Pending, Some(2)),
    ];
    let batches = build_verifier_batches(&mixed);
    assert_eq!(batches.len(), 2);
    assert_eq!(batches[0].batch_index, 1);
    assert_eq!(batches[0].finding_ids, vec![2, 3, 4]);
    assert_eq!(batches[1].batch_index, 2);
    assert_eq!(batches[1].finding_ids, vec![1]);

    // 25 unique files form 9 batches of at most MAX_VERIFIER_BATCH_SIZE (3), executed in waves of <= 6.
    let many: Vec<ReviewFinding> = (1..=25)
        .map(|i| {
            make(
                i,
                &format!("src/file_{i:02}.rs"),
                FindingVerificationStatus::Pending,
                None,
            )
        })
        .collect();
    let plan = build_verifier_batches(&many);
    assert_eq!(plan.len(), 9);
    let total_ids: usize = plan.iter().map(|b| b.finding_ids.len()).sum();
    assert_eq!(total_ids, 25);
    assert!(
        plan.iter()
            .all(|b| b.finding_ids.len() <= MAX_VERIFIER_BATCH_SIZE)
    );
    assert!(plan.len() > MAX_PARALLEL_VERIFIERS);
}

#[tokio::test]
async fn verifier_waves_verify_more_than_six_batches_end_to_end() {
    let now = Utc::now();
    let ops = FakeAuditOps::new(base_wf(now, false), now);
    let many: Vec<VerifiedFinding> = (1..=25)
        .map(|i| {
            sample_finding(
                &format!("Bug {i}"),
                &format!("src/file_{i:02}.rs"),
                ReviewFindingSeverity::Medium,
            )
        })
        .collect();
    ops.specialists.borrow_mut().insert(
        SpecialistLens::CorrectnessSecurity,
        Ok(StepOutcome::Succeeded {
            step: ReviewStep::CorrectnessSecurity,
            findings: many,
            started_at: Some(now),
            finished_at: Some(now),
        }),
    );

    ops.run_pending_audit().await;
    assert_eq!(ops.verify_calls.get(), 9);
    let wf = ops.wf.borrow();
    assert_eq!(wf.derive_phase(), ReviewPhase::AwaitingHuman);
    let latest = wf.detail.latest_audit.as_ref().unwrap();
    assert_eq!(latest.findings.len(), 25);
    assert!(
        latest
            .findings
            .iter()
            .all(|f| f.verification_status == FindingVerificationStatus::Verified)
    );
}

#[tokio::test]
async fn full_lifecycle_dedup_verify_auto_fixed_cumulative_memory_and_kb_sync() {
    let now = Utc::now();
    let rev1_gate = AuditManifestGate {
        non_doc_files: 1,
        changed_lines: 12,
        total_touched_paths: 1,
        touched_paths: vec!["src/a.rs".to_string()],
        languages: vec!["rust".to_string()],
        ..Default::default()
    };
    let wf = base_wf_with_gate(now, rev1_gate.clone());
    assert_eq!(
        wf.detail.revision.snapshot_key,
        "reviews/rev-test1/rev-1-a1.tar.zst"
    );
    assert_eq!(
        (
            wf.detail.revision.file_count,
            wf.detail.revision.added_lines,
            wf.detail.revision.deleted_lines
        ),
        (1, 10, 2)
    );
    assert_eq!(wf.detail.revision.gate.as_ref(), Some(&rev1_gate));
    let ops = FakeAuditOps::new(wf, now);

    *ops.plan.borrow_mut() = Ok(PlanOutcome {
        summary: "2 lenses".to_string(),
        steps: vec![
            PlannedSpecialist {
                lens: SpecialistLens::CorrectnessSecurity,
                focus_bullets: vec!["Check race".to_string()],
                assigned_skills: vec!["rust-c-rules".to_string()],
            },
            PlannedSpecialist {
                lens: SpecialistLens::StandardsSimplification,
                focus_bullets: vec!["Check dead helpers".to_string()],
                assigned_skills: Vec::new(),
            },
        ],
        ..Default::default()
    });
    ops.specialists.borrow_mut().insert(
        SpecialistLens::CorrectnessSecurity,
        Ok(StepOutcome::Succeeded {
            step: ReviewStep::CorrectnessSecurity,
            findings: vec![
                sample_finding(
                    "Race\n## Injected",
                    "src/a.rs",
                    ReviewFindingSeverity::Critical,
                ),
                sample_finding("False alarm", "src/b.rs", ReviewFindingSeverity::High),
            ],
            started_at: Some(now),
            finished_at: Some(now),
        }),
    );
    ops.specialists.borrow_mut().insert(
        SpecialistLens::StandardsSimplification,
        Ok(StepOutcome::Succeeded {
            step: ReviewStep::StandardsSimplification,
            findings: vec![sample_finding(
                "Same race duplicate",
                "src/a.rs",
                ReviewFindingSeverity::Medium,
            )],
            started_at: Some(now),
            finished_at: Some(now),
        }),
    );
    *ops.dedup.borrow_mut() = Ok(DeduplicateOutcome::Succeeded {
        output: DeduplicatorOutput {
            summary_md: "Merged #3 into #1".to_string(),
            clusters: vec![DuplicateCluster {
                canonical_finding_id: 1,
                duplicate_ids: vec![3],
                found_by_nodes: vec![
                    "correctness-security".to_string(),
                    "standards-simplification".to_string(),
                ],
            }],
            broken_anchor_dismissals: vec![BrokenAnchorDismissal {
                finding_id: 999,
                reason: "ignored unknown id".to_string(),
            }],
        },
        started_at: Some(now),
        finished_at: Some(now),
    });
    // Batch 1 packs both primary findings (#1 in src/a.rs, #2 in src/b.rs).
    ops.verifiers.borrow_mut().insert(
        1,
        Ok(VerifyBatchOutcome::Succeeded {
            batch_index: 1,
            output: VerifierBatchOutput {
                summary_md: "1 verified, 1 dismissed".to_string(),
                verdicts: vec![
                    VerifierFindingVerdict {
                        finding_id: 1,
                        verdict: VerifierVerdictKind::Verified,
                        calibrated_severity: ReviewFindingSeverity::High,
                        calibrated_likelihood: ReviewFindingLikelihood::Medium,
                        verifier_note: "Confirmed race at src/a.rs:10.".to_string(),
                    },
                    VerifierFindingVerdict {
                        finding_id: 2,
                        verdict: VerifierVerdictKind::Dismissed,
                        calibrated_severity: ReviewFindingSeverity::Low,
                        calibrated_likelihood: ReviewFindingLikelihood::Low,
                        verifier_note: "Already guarded at src/b.rs:5.".to_string(),
                    },
                ],
            },
            started_at: Some(now),
            finished_at: Some(now),
        }),
    );

    ops.run_pending_audit().await;
    assert_eq!(ops.dedup_calls.get(), 1);
    assert_eq!(ops.verify_calls.get(), 1);

    // Verified audit transitions straight to AwaitingHuman and marks kb_sync_needed.
    let audit_id = {
        let wf = ops.wf.borrow();
        assert_eq!(wf.derive_phase(), ReviewPhase::AwaitingHuman);
        assert!(wf.kb_sync_needed);
        let latest = wf.detail.latest_audit.as_ref().unwrap();
        assert_eq!(latest.audit.status, ReviewAuditStatus::AwaitingHuman);
        assert_eq!(latest.findings.len(), 3);
        // Ranked order: #1 verified first, #2 dismissed second, #3 duplicate last.
        assert_eq!(latest.findings[0].id, 1);
        assert_eq!(
            latest.findings[0].verification_status,
            FindingVerificationStatus::Verified
        );
        assert_eq!(latest.findings[0].severity, ReviewFindingSeverity::High);
        assert_eq!(
            latest.findings[0].original_severity,
            Some(ReviewFindingSeverity::Critical)
        );
        assert_eq!(latest.findings[1].id, 2);
        assert_eq!(
            latest.findings[1].verification_status,
            FindingVerificationStatus::VerifierDismissed
        );
        assert_eq!(latest.findings[2].id, 3);
        assert_eq!(latest.findings[2].duplicate_of_id, Some(1));
        let summary = wf.build_summary();
        let audit_sum = summary.audit_summary.unwrap();
        assert_eq!(audit_sum.confirmed_count, 1);
        assert_eq!(audit_sum.dismissed_count, 1);
        latest.audit.id.clone()
    };

    // Empty fix plan (neither approved nor dismissed) must be rejected.
    let empty_plan = SubmitFixPlanInput {
        audit_id: audit_id.clone(),
        approved_finding_ids: Vec::new(),
        dismissed_finding_ids: Vec::new(),
    };
    assert!(ops.wf.borrow().check_submit_fix_plan(&empty_plan).is_err());

    // Human approves finding #1 into Fix Queue -> FixesApproved; approve is allowed from FixesApproved.
    let fix_plan = SubmitFixPlanInput {
        audit_id: audit_id.clone(),
        approved_finding_ids: vec![1],
        dismissed_finding_ids: Vec::new(),
    };
    assert!(ops.wf.borrow().check_submit_fix_plan(&fix_plan).is_ok());
    ops.wf.borrow_mut().apply_submit_fix_plan(now, fix_plan);
    assert_eq!(ops.wf.borrow().derive_phase(), ReviewPhase::FixesApproved);
    assert!(
        ops.wf
            .borrow()
            .check_update_status(&UpdateReviewStatusInput {
                status: ReviewStatus::Approved,
                expected_revision: Some(1),
            })
            .is_ok()
    );

    // Verify HumanDismissed cascades to duplicate #3 while #1 stays fixed in rev 2 once approved.
    {
        let dismiss_ops = FakeAuditOps::new(base_wf(now, false), now);
        *dismiss_ops.plan.borrow_mut() = Ok(PlanOutcome {
            summary: "1 lens".to_string(),
            steps: vec![PlannedSpecialist {
                lens: SpecialistLens::CorrectnessSecurity,
                focus_bullets: vec!["Check locks".to_string()],
                assigned_skills: Vec::new(),
            }],
            ..Default::default()
        });
        dismiss_ops.specialists.borrow_mut().insert(
            SpecialistLens::CorrectnessSecurity,
            Ok(StepOutcome::Succeeded {
                step: ReviewStep::CorrectnessSecurity,
                findings: vec![
                    sample_finding("Primary", "src/a.rs", ReviewFindingSeverity::High),
                    sample_finding("Duplicate", "src/a.rs", ReviewFindingSeverity::Medium),
                ],
                started_at: Some(now),
                finished_at: Some(now),
            }),
        );
        *dismiss_ops.dedup.borrow_mut() = Ok(DeduplicateOutcome::Succeeded {
            output: DeduplicatorOutput {
                clusters: vec![DuplicateCluster {
                    canonical_finding_id: 1,
                    duplicate_ids: vec![2],
                    found_by_nodes: vec!["correctness-security".to_string()],
                }],
                ..Default::default()
            },
            started_at: Some(now),
            finished_at: Some(now),
        });
        dismiss_ops.run_pending_audit().await;
        let dismiss_audit_id = dismiss_ops
            .wf
            .borrow()
            .detail
            .latest_audit
            .as_ref()
            .unwrap()
            .audit
            .id
            .clone();
        let dismiss_plan = SubmitFixPlanInput {
            audit_id: dismiss_audit_id,
            approved_finding_ids: Vec::new(),
            dismissed_finding_ids: vec![1],
        };
        assert!(
            dismiss_ops
                .wf
                .borrow()
                .check_submit_fix_plan(&dismiss_plan)
                .is_ok()
        );
        dismiss_ops
            .wf
            .borrow_mut()
            .apply_submit_fix_plan(now + Duration::seconds(10), dismiss_plan);
        let dwf = dismiss_ops.wf.borrow();
        assert_eq!(dwf.derive_phase(), ReviewPhase::AwaitingHuman);
        let latest = dwf.detail.latest_audit.as_ref().unwrap();
        assert_eq!(
            latest.findings[0].verification_status,
            FindingVerificationStatus::HumanDismissed
        );
        assert_eq!(
            latest.findings[1].verification_status,
            FindingVerificationStatus::HumanDismissed
        );
    }

    // Push Revision 2 (Delta with has_delta=true) -> auto-marks Rev 1 approved #1 fixed in rev 2.
    let t2 = now + Duration::minutes(1);
    ops.now.set(t2);
    ops.wf.borrow_mut().apply_push_revision(
        t2,
        PushRevisionInput {
            expected_revision: Some(2),
            base_sha: "base1".to_string(),
            head_sha: "head2".to_string(),
            step_summary_md: "Applied cleanup".to_string(),
            snapshot_key: "reviews/rev-test1/rev-2-a2.tar.zst".to_string(),
            file_count: 2,
            added_lines: 5,
            deleted_lines: 1,
            gate: AuditManifestGate {
                has_delta: true,
                delta_touched_paths: vec!["src/c.rs".to_string()],
                delta_changed_lines: 5,
                ..Default::default()
            },
        },
    );
    {
        let wf = ops.wf.borrow();
        let pending = wf.pending_audit.as_ref().unwrap();
        assert_eq!(pending.ctx.mode, ReviewAuditMode::Delta);
        assert_eq!(pending.ctx.base_revision, 1);
        assert!(pending.ctx.prior_decisions_md.contains("[fixed in rev 2]"));
        assert!(
            pending
                .ctx
                .prior_decisions_md
                .contains("verifier_dismissed")
        );
        assert!(!pending.ctx.prior_decisions_md.contains("\n## Injected"));
        assert_eq!(wf.audit_history[0].findings[0].fixed_in_revision, 2);
        assert_eq!(wf.audit_history[0].findings[1].fixed_in_revision, 0);
        assert_eq!(wf.audit_history[0].findings[2].fixed_in_revision, 0);
    }

    // Rev 2 emits only 1 finding -> Deduplicator must be skipped (< 2 findings), Verifier runs once.
    ops.specialists.borrow_mut().clear();
    ops.verifiers.borrow_mut().clear();
    ops.specialists.borrow_mut().insert(
        SpecialistLens::CorrectnessSecurity,
        Ok(StepOutcome::Succeeded {
            step: ReviewStep::CorrectnessSecurity,
            findings: vec![sample_finding(
                "Minor leak",
                "src/c.rs",
                ReviewFindingSeverity::Low,
            )],
            started_at: Some(t2),
            finished_at: Some(t2),
        }),
    );
    ops.run_pending_audit().await;
    assert_eq!(ops.dedup_calls.get(), 1);
    assert_eq!(ops.verify_calls.get(), 2);

    // Approve Rev 2 finding #4 into Fix Queue before pushing Rev 3.
    let rev2_audit_id = ops
        .wf
        .borrow()
        .detail
        .latest_audit
        .as_ref()
        .unwrap()
        .audit
        .id
        .clone();
    let rev2_plan = SubmitFixPlanInput {
        audit_id: rev2_audit_id,
        approved_finding_ids: vec![4],
        dismissed_finding_ids: Vec::new(),
    };
    assert!(ops.wf.borrow().check_submit_fix_plan(&rev2_plan).is_ok());
    ops.wf.borrow_mut().apply_submit_fix_plan(t2, rev2_plan);
    assert_eq!(ops.wf.borrow().derive_phase(), ReviewPhase::FixesApproved);

    // Push Revision 3 with has_delta=false -> runs in Full mode, auto-marks #4 fixed, keeps Rev 1 and Rev 2 history.
    let t3 = now + Duration::minutes(2);
    ops.now.set(t3);
    ops.wf.borrow_mut().apply_push_revision(
        t3,
        PushRevisionInput {
            expected_revision: Some(3),
            base_sha: "base1".to_string(),
            head_sha: "head3".to_string(),
            snapshot_key: "reviews/rev-test1/rev-3-a3.tar.zst".to_string(),
            file_count: 4,
            added_lines: 20,
            deleted_lines: 9,
            gate: AuditManifestGate {
                has_delta: false,
                ..Default::default()
            },
            ..Default::default()
        },
    );
    {
        let wf = ops.wf.borrow();
        // Approval is still rejected while an audit pass is running.
        assert!(
            wf.check_update_status(&UpdateReviewStatusInput {
                status: ReviewStatus::Approved,
                expected_revision: Some(3),
            })
            .is_err()
        );
        let pending = wf.pending_audit.as_ref().unwrap();
        assert_eq!(pending.ctx.mode, ReviewAuditMode::Full);
        assert!(pending.ctx.prior_decisions_md.contains("## Revision 2"));
        assert!(pending.ctx.prior_decisions_md.contains("## Revision 1"));
        assert!(pending.ctx.prior_decisions_md.contains("[fixed in rev 3]"));
    }

    // Verify KB sync payload carries complete multi-revision history and approve from FixesApproved closes review.
    ops.specialists.borrow_mut().clear();
    ops.run_pending_audit().await;
    ops.wf
        .borrow_mut()
        .detail
        .latest_audit
        .as_mut()
        .unwrap()
        .audit
        .status = ReviewAuditStatus::FixesApproved;
    assert_eq!(ops.wf.borrow().derive_phase(), ReviewPhase::FixesApproved);
    assert!(
        ops.wf
            .borrow()
            .check_update_status(&UpdateReviewStatusInput {
                status: ReviewStatus::Approved,
                expected_revision: Some(3),
            })
            .is_ok()
    );
    ops.wf.borrow_mut().apply_update_status(
        t3,
        UpdateReviewStatusInput {
            status: ReviewStatus::Approved,
            expected_revision: Some(3),
        },
    );
    assert_eq!(ops.wf.borrow().derive_phase(), ReviewPhase::Approved);
    let sync = ops.wf.borrow().build_kb_sync_payload();
    assert_eq!(sync.review.status, ReviewStatus::Approved);
    assert_eq!(sync.revisions.len(), 3);
    assert_eq!(
        sync.revisions[0].snapshot_key,
        "reviews/rev-test1/rev-1-a1.tar.zst"
    );
    assert_eq!(
        (
            sync.revisions[0].file_count,
            sync.revisions[0].added_lines,
            sync.revisions[0].deleted_lines
        ),
        (1, 10, 2)
    );
    assert_eq!(sync.revisions[0].gate, Some(rev1_gate));
    assert_eq!(
        sync.revisions[1].snapshot_key,
        "reviews/rev-test1/rev-2-a2.tar.zst"
    );
    assert_eq!(
        (
            sync.revisions[1].file_count,
            sync.revisions[1].added_lines,
            sync.revisions[1].deleted_lines
        ),
        (2, 5, 1)
    );
    assert_eq!(
        sync.revisions[1].gate,
        Some(AuditManifestGate {
            has_delta: true,
            delta_touched_paths: vec!["src/c.rs".to_string()],
            delta_changed_lines: 5,
            ..Default::default()
        })
    );
    assert_eq!(
        sync.revisions[2].snapshot_key,
        "reviews/rev-test1/rev-3-a3.tar.zst"
    );
    assert_eq!(
        (
            sync.revisions[2].file_count,
            sync.revisions[2].added_lines,
            sync.revisions[2].deleted_lines
        ),
        (4, 20, 9)
    );
    assert_eq!(
        sync.revisions[2].gate,
        Some(AuditManifestGate {
            has_delta: false,
            ..Default::default()
        })
    );
    let summary = ops.wf.borrow().build_summary();
    assert_eq!(
        (
            summary.file_count,
            summary.added_lines,
            summary.deleted_lines
        ),
        (4, 20, 9)
    );
    assert_eq!(
        (sync.file_count, sync.added_lines, sync.deleted_lines),
        (4, 20, 9)
    );
    let wf_guard = ops.wf.borrow();
    let latest_rev = &wf_guard.detail.revision;
    assert_eq!(
        latest_rev.snapshot_key,
        "reviews/rev-test1/rev-3-a3.tar.zst"
    );
    assert_eq!(
        (
            latest_rev.file_count,
            latest_rev.added_lines,
            latest_rev.deleted_lines
        ),
        (4, 20, 9)
    );
    assert_eq!(sync.audits.len(), 3);
    assert_eq!(sync.audits[0].findings[0].fixed_in_revision, 2);
    assert_eq!(sync.audits[1].findings[0].fixed_in_revision, 3);
    assert_eq!(sync.audits[0].findings[1].fixed_in_revision, 0);
}

#[tokio::test]
async fn dedup_failure_falls_back_and_partial_vs_total_verifier_failure_handled() {
    let now = Utc::now();
    let ops = FakeAuditOps::new(base_wf(now, false), now);

    // 4 findings in 2 files produce 2 verifier batches (batch 1: 3 findings in src/a.rs, batch 2: 1 in src/b.rs).
    ops.specialists.borrow_mut().insert(
        SpecialistLens::CorrectnessSecurity,
        Ok(StepOutcome::Succeeded {
            step: ReviewStep::CorrectnessSecurity,
            findings: vec![
                sample_finding("A1", "src/a.rs", ReviewFindingSeverity::High),
                sample_finding("A2", "src/a.rs", ReviewFindingSeverity::Medium),
                sample_finding("A3", "src/a.rs", ReviewFindingSeverity::Low),
                sample_finding("B1", "src/b.rs", ReviewFindingSeverity::High),
            ],
            started_at: Some(now),
            finished_at: Some(now),
        }),
    );
    // Deduplicator fails -> must NOT abort verification.
    *ops.dedup.borrow_mut() = Err(AuditOpError::Failed("dedup timeout".to_string()));
    // Batch 2 fails while Batch 1 succeeds -> Batch 2 finding marked Unverified, audit still succeeds.
    ops.verifiers.borrow_mut().insert(
        2,
        Ok(VerifyBatchOutcome::Failed {
            batch_index: 2,
            error: "rate limited".to_string(),
            started_at: Some(now),
            finished_at: Some(now),
        }),
    );

    ops.run_pending_audit().await;
    {
        let wf = ops.wf.borrow();
        assert_eq!(wf.derive_phase(), ReviewPhase::AwaitingHuman);
        let latest = wf.detail.latest_audit.as_ref().unwrap();
        let b1 = latest.findings.iter().find(|f| f.title == "B1").unwrap();
        assert_eq!(
            b1.verification_status,
            FindingVerificationStatus::Unverified
        );
        let a1 = latest.findings.iter().find(|f| f.title == "A1").unwrap();
        assert_eq!(a1.verification_status, FindingVerificationStatus::Verified);
        assert_eq!(
            wf.build_summary().audit_summary.unwrap().unverified_count,
            1
        );
    }

    // If ALL verifier batches fail, the audit must fail terminally.
    let ops_all_fail = FakeAuditOps::new(base_wf(now, false), now);
    ops_all_fail.specialists.borrow_mut().insert(
        SpecialistLens::CorrectnessSecurity,
        Ok(StepOutcome::Succeeded {
            step: ReviewStep::CorrectnessSecurity,
            findings: vec![sample_finding(
                "Only",
                "src/a.rs",
                ReviewFindingSeverity::High,
            )],
            started_at: Some(now),
            finished_at: Some(now),
        }),
    );
    ops_all_fail.verifiers.borrow_mut().insert(
        1,
        Ok(VerifyBatchOutcome::Failed {
            batch_index: 1,
            error: "verifier crash".to_string(),
            started_at: Some(now),
            finished_at: Some(now),
        }),
    );
    ops_all_fail.run_pending_audit().await;
    assert_eq!(ops_all_fail.wf.borrow().derive_phase(), ReviewPhase::Failed);
}

#[tokio::test]
async fn tiny_diff_fast_path_and_cancellation_behave_deterministically() {
    let now = Utc::now();

    // Tiny diff skips Planner and uses the single general reviewer.
    let tiny_ops = FakeAuditOps::new(base_wf(now, true), now);
    tiny_ops.run_pending_audit().await;
    assert_eq!(tiny_ops.plan_calls.get(), 0);
    assert_eq!(tiny_ops.general_calls.get(), 1);

    // Non-tiny diff runs Planner and dispatches specialists.
    let full_ops = FakeAuditOps::new(base_wf(now, false), now);
    full_ops.run_pending_audit().await;
    assert_eq!(full_ops.plan_calls.get(), 1);
    assert_eq!(full_ops.general_calls.get(), 0);

    // Cancellation during specialist skips Deduplicator and Verifiers and marks audit Cancelled.
    let cancel_ops = FakeAuditOps::new(base_wf(now, false), now);
    cancel_ops.cancel_after_specialist.set(true);
    cancel_ops.wf.borrow_mut().apply_cancel_audit(
        now,
        CancelAuditInput {
            audit_id: "rev-test1-a1".to_string(),
            reason: "operator cancel".to_string(),
        },
    );
    // Re-enqueue and simulate mid-specialist cancellation.
    let cancel_mid = FakeAuditOps::new(base_wf(now, false), now);
    cancel_mid.cancel_after_specialist.set(true);
    cancel_mid.wf.borrow_mut().cancel_reason = "operator stop".to_string();
    cancel_mid.run_pending_audit().await;
    assert_eq!(cancel_mid.dedup_calls.get(), 0);
    assert_eq!(cancel_mid.verify_calls.get(), 0);
    let latest = cancel_mid.wf.borrow().detail.latest_audit.clone().unwrap();
    assert_eq!(latest.audit.status, ReviewAuditStatus::Cancelled);
    assert_eq!(latest.audit.error_message, "operator stop");
    assert!(
        latest
            .runs
            .iter()
            .all(|r| r.status != ReviewAuditRunStatus::Running)
    );
}

#[test]
fn kb_sync_payload_gate_preserves_data_and_emits_soft_and_hard_warnings() {
    use super::payload_gate::{
        GateAction, MAX_PAYLOAD_GATE_BYTES, PAYLOAD_WARN_BYTES, PayloadGate, check_payload_gate,
        format_mib,
    };

    assert_eq!(format_mib(PAYLOAD_WARN_BYTES), "1.00 MiB");
    assert_eq!(format_mib(MAX_PAYLOAD_GATE_BYTES), "1.50 MiB");
    assert_eq!(format_mib(MAX_PAYLOAD_GATE_BYTES + 1), "1.51 MiB");

    let now = Utc::now();

    // 1. Normal payload (< 1.00 MiB): passes gate cleanly with zero warnings.
    let normal = base_wf(now, true);
    let normal_payload = normal.build_kb_sync_payload();
    assert_eq!(
        check_payload_gate("KB sync", &normal_payload, GateAction::SkipActivity),
        PayloadGate::Ok
    );

    // 2. Soft warning band (1.00 MiB..=1.50 MiB): preserves full data and emits soft warning.
    let mut soft = base_wf(now, true);
    let soft_snippet = "s".repeat(260_000);
    let latest = soft.detail.latest_audit.as_mut().unwrap();
    for id in 1..=5 {
        latest.findings.push(ReviewFinding {
            id,
            audit_id: latest.audit.id.clone(),
            review_id: soft.detail.review.id.clone(),
            revision: 1,
            code_snippet: soft_snippet.clone(),
            title: format!("Soft {id}"),
            ..Default::default()
        });
    }
    let soft_payload = soft.build_kb_sync_payload();
    assert_eq!(
        soft_payload.audits[0].findings[0].code_snippet.len(),
        soft_snippet.len()
    );
    match check_payload_gate("KB sync", &soft_payload, GateAction::SkipActivity) {
        PayloadGate::Warn(msg) => assert!(msg.contains("approaches the 2.00 MiB Temporal limit")),
        other => panic!("expected Warn, got {other:?}"),
    }

    // 3. Hard gate (> 1.50 MiB): refuses to truncate and blocks activity with clear warning.
    let mut oversized = base_wf(now, true);
    let huge_snippet = "x".repeat(400_000);
    let latest = oversized.detail.latest_audit.as_mut().unwrap();
    for id in 1..=5 {
        latest.findings.push(ReviewFinding {
            id,
            audit_id: latest.audit.id.clone(),
            review_id: oversized.detail.review.id.clone(),
            revision: 1,
            code_snippet: huge_snippet.clone(),
            body_md: "full body preserved".to_string(),
            title: format!("Oversized {id}"),
            ..Default::default()
        });
    }
    let oversized_payload = oversized.build_kb_sync_payload();
    assert_eq!(
        oversized_payload.audits[0].findings[0].code_snippet.len(),
        huge_snippet.len()
    );
    let skipped_msg =
        match check_payload_gate("KB sync", &oversized_payload, GateAction::SkipActivity) {
            PayloadGate::Exceeded(msg) => {
                assert!(msg.contains("KB sync skipped"));
                assert!(msg.contains("1.50 MiB gate"));
                msg
            }
            other => panic!("expected Exceeded, got {other:?}"),
        };
    oversized.refresh_state_payload_warning();
    assert!(!oversized.set_kb_sync_warnings(vec![skipped_msg]));
    assert!(oversized.build_summary().has_warnings);
    let wf_warnings = oversized.snapshot_state().warnings;
    assert!(wf_warnings.iter().any(|w| w.contains("Workflow state")));
    assert!(wf_warnings.iter().any(|w| w.contains("KB sync skipped")));

    // 4. Transitioning KB warnings on an otherwise clean workflow flips memo warning status.
    let mut clean_wf = base_wf(now, true);
    assert!(!clean_wf.build_summary().has_warnings);
    assert!(clean_wf.set_kb_sync_warnings(vec!["KB sync failed".to_string()]));
    assert!(clean_wf.build_summary().has_warnings);
    assert!(clean_wf.set_kb_sync_warnings(Vec::new()));
    assert!(!clean_wf.build_summary().has_warnings);
}

#[tokio::test]
async fn dedup_and_verifier_payload_gates_warn_and_skip_oversized_without_dropping_findings() {
    let now = Utc::now();

    // Soft warning (1.00 MiB..=1.50 MiB): dedup runs and records soft warning.
    let soft_ops = FakeAuditOps::new(base_wf(now, false), now);
    let mut soft_a = sample_finding("SoftA", "src/a.rs", ReviewFindingSeverity::High);
    soft_a.body_md = "a".repeat(600_000);
    let mut soft_b = sample_finding("SoftB", "src/b.rs", ReviewFindingSeverity::Medium);
    soft_b.body_md = "b".repeat(600_000);
    soft_ops.specialists.borrow_mut().insert(
        SpecialistLens::CorrectnessSecurity,
        Ok(StepOutcome::Succeeded {
            step: ReviewStep::CorrectnessSecurity,
            findings: vec![soft_a, soft_b],
            started_at: Some(now),
            finished_at: Some(now),
        }),
    );
    soft_ops.run_pending_audit().await;
    assert_eq!(soft_ops.dedup_calls.get(), 1);
    assert_eq!(soft_ops.verify_calls.get(), 1);
    {
        let wf = soft_ops.wf.borrow();
        let state = wf.snapshot_state();
        assert!(wf.build_summary().has_warnings);
        assert!(
            state
                .warnings
                .iter()
                .any(|w| w.contains("Deduplicator payload"))
        );
        assert!(state.warnings.iter().any(|w| w.contains("Workflow state")));
    }

    // Hard gate (> 1.50 MiB): dedup skipped cleanly, smaller verifier batches still run losslessly.
    let hard_ops = FakeAuditOps::new(base_wf(now, false), now);
    let mut huge_findings = Vec::new();
    for (idx, file) in ["src/a.rs", "src/b.rs", "src/c.rs", "src/d.rs"]
        .into_iter()
        .enumerate()
    {
        let mut f = sample_finding(&format!("Huge{idx}"), file, ReviewFindingSeverity::High);
        f.body_md = "a".repeat(450_000);
        huge_findings.push(f);
    }
    hard_ops.specialists.borrow_mut().insert(
        SpecialistLens::CorrectnessSecurity,
        Ok(StepOutcome::Succeeded {
            step: ReviewStep::CorrectnessSecurity,
            findings: huge_findings,
            started_at: Some(now),
            finished_at: Some(now),
        }),
    );
    hard_ops.run_pending_audit().await;
    assert_eq!(hard_ops.dedup_calls.get(), 0);
    assert_eq!(hard_ops.verify_calls.get(), 2);
    {
        let wf = hard_ops.wf.borrow();
        let state = wf.snapshot_state();
        assert!(wf.build_summary().has_warnings);
        assert!(
            state
                .warnings
                .iter()
                .any(|w| w.contains("Deduplicator skipped"))
        );
        let latest = wf.detail.latest_audit.as_ref().unwrap();
        assert_eq!(latest.findings.len(), 4);
        assert_eq!(latest.findings[0].body_md.len(), 450_000);
        assert_eq!(
            latest.findings[0].verification_status,
            FindingVerificationStatus::Verified
        );
    }

    // Single oversized verifier batch (> 1.50 MiB): verifier skipped cleanly, finding kept as Unverified with warning.
    let huge_single_ops = FakeAuditOps::new(base_wf(now, false), now);
    let mut monster = sample_finding("Monster", "src/m.rs", ReviewFindingSeverity::High);
    monster.body_md = "m".repeat(1_700_000);
    huge_single_ops.specialists.borrow_mut().insert(
        SpecialistLens::CorrectnessSecurity,
        Ok(StepOutcome::Succeeded {
            step: ReviewStep::CorrectnessSecurity,
            findings: vec![monster],
            started_at: Some(now),
            finished_at: Some(now),
        }),
    );
    huge_single_ops.run_pending_audit().await;
    assert_eq!(huge_single_ops.verify_calls.get(), 0);
    {
        let wf = huge_single_ops.wf.borrow();
        assert_eq!(wf.derive_phase(), ReviewPhase::AwaitingHuman);
        let state = wf.snapshot_state();
        assert!(
            state
                .warnings
                .iter()
                .any(|w| w.contains("Verifier batch #1 skipped"))
        );
        let latest = wf.detail.latest_audit.as_ref().unwrap();
        assert_eq!(latest.findings.len(), 1);
        assert_eq!(latest.findings[0].body_md.len(), 1_700_000);
        assert_eq!(
            latest.findings[0].verification_status,
            FindingVerificationStatus::Unverified
        );
    }
}

#[tokio::test]
async fn stage_0b_runs_before_tiny_diff_and_planner_and_handles_warnings_and_cancel() {
    let now = Utc::now();
    let sample_resp = LspWorkspacePrepareResponse {
        workspace_id: "rev-test1".to_string(),
        revision: 1,
        active_lsps: vec![LspServerStatus {
            language: "rust".to_string(),
            server: "rust-analyzer".to_string(),
            state: LspServerState::Ready,
            ..Default::default()
        }],
        warnings: (0..10).map(|i| format!("warn {i}\n# Injected")).collect(),
        diagnostics: vec![StaticDiagnostic {
            tool: "cargo-clippy".to_string(),
            severity: StaticDiagnosticSeverity::Warning,
            path: "src/lib.rs".to_string(),
            line: 5,
            column: 2,
            code: "clippy::needless_return".to_string(),
            message: "remove return".to_string(),
        }],
        total_diagnostics: 1,
        diagnostics_truncated: false,
    };

    // Tiny diff runs Stage 0b before review_general, leaves changed_files empty, and caps warnings at 8.
    let tiny_wf = base_wf_with_gate(
        now,
        AuditManifestGate {
            tiny_diff: true,
            languages: vec!["rust".to_string()],
            touched_paths: vec!["src/lib.rs".to_string()],
            ..Default::default()
        },
    );
    let tiny_ops = FakeAuditOps::new(tiny_wf, now);
    *tiny_ops.lsp_prepare.borrow_mut() = Ok(Some(sample_resp.clone()));
    *tiny_ops.general.borrow_mut() = Ok(StepOutcome::Succeeded {
        step: ReviewStep::General,
        findings: vec![
            sample_finding("F1", "src/a.rs", ReviewFindingSeverity::High),
            sample_finding("F2", "src/b.rs", ReviewFindingSeverity::Medium),
        ],
        started_at: Some(now),
        finished_at: Some(now),
    });
    tiny_ops.run_pending_audit().await;
    assert_eq!(
        tiny_ops.call_order.borrow().as_slice(),
        &["lsp_prepare", "general"]
    );
    let tiny_req = tiny_ops.last_lsp_req.borrow().clone().unwrap();
    assert!(tiny_req.changed_files.is_empty());
    assert_eq!(tiny_req.languages, vec!["rust".to_string()]);
    for ctx in [
        tiny_ops.last_general_ctx.borrow().clone().unwrap(),
        tiny_ops.last_verify_ctx.borrow().clone().unwrap(),
    ] {
        assert!(ctx.lsp_workspace_ready);
        assert_eq!(ctx.active_lsps, sample_resp.active_lsps);
        assert!(
            ctx.static_diagnostics_md
                .contains("clippy::needless_return")
        );
    }
    let tiny_dedup_ctx = tiny_ops.last_dedup_ctx.borrow().clone().unwrap();
    assert!(!tiny_dedup_ctx.lsp_workspace_ready);
    assert!(tiny_dedup_ctx.active_lsps.is_empty());
    assert!(tiny_dedup_ctx.static_diagnostics_md.is_empty());
    let tiny_warnings = tiny_ops.wf.borrow().snapshot_state().warnings;
    assert_eq!(tiny_warnings.len(), 8);
    assert!(
        tiny_warnings
            .iter()
            .all(|w| w.starts_with("LSP prepare: ") && !w.contains('\n'))
    );

    // Standard review runs Stage 0b before planner and enriches planner, specialist, dedup, and verifier.
    let plan_wf = base_wf_with_gate(
        now,
        AuditManifestGate {
            tiny_diff: false,
            languages: vec!["rust".to_string(), "go".to_string()],
            ..Default::default()
        },
    );
    let plan_ops = FakeAuditOps::new(plan_wf, now);
    *plan_ops.lsp_prepare.borrow_mut() = Ok(Some(sample_resp));
    plan_ops.specialists.borrow_mut().insert(
        SpecialistLens::CorrectnessSecurity,
        Ok(StepOutcome::Succeeded {
            step: ReviewStep::CorrectnessSecurity,
            findings: vec![
                sample_finding("F1", "src/a.rs", ReviewFindingSeverity::High),
                sample_finding("F2", "src/b.rs", ReviewFindingSeverity::Medium),
            ],
            started_at: Some(now),
            finished_at: Some(now),
        }),
    );
    plan_ops.run_pending_audit().await;
    assert_eq!(
        plan_ops.call_order.borrow().as_slice(),
        &["lsp_prepare", "plan"]
    );
    for ctx in [
        plan_ops.last_plan_ctx.borrow().clone().unwrap(),
        plan_ops.last_specialist_ctx.borrow().clone().unwrap(),
        plan_ops.last_verify_ctx.borrow().clone().unwrap(),
    ] {
        assert!(ctx.lsp_workspace_ready);
        assert!(ctx.static_diagnostics_md.contains("rust-analyzer"));
    }
    let plan_dedup_ctx = plan_ops.last_dedup_ctx.borrow().clone().unwrap();
    assert!(!plan_dedup_ctx.lsp_workspace_ready);
    assert!(plan_dedup_ctx.active_lsps.is_empty());
    assert!(plan_dedup_ctx.static_diagnostics_md.is_empty());

    // Prepare failure is non-fatal and records a warning.
    let fail_ops = FakeAuditOps::new(base_wf(now, true), now);
    *fail_ops.lsp_prepare.borrow_mut() = Err(AuditOpError::Failed(
        "connection refused\nline2".to_string(),
    ));
    fail_ops.run_pending_audit().await;
    assert_eq!(fail_ops.general_calls.get(), 1);
    assert!(
        !fail_ops
            .last_general_ctx
            .borrow()
            .as_ref()
            .unwrap()
            .lsp_workspace_ready
    );
    let fail_state = fail_ops.wf.borrow().snapshot_state();
    assert_eq!(fail_state.phase, ReviewPhase::AwaitingHuman);
    assert_eq!(
        fail_state.warnings,
        vec!["LSP prepare unavailable: connection refused line2".to_string()]
    );

    // Disabled LSP (Ok(None)) records no warnings.
    let none_ops = FakeAuditOps::new(base_wf(now, true), now);
    none_ops.run_pending_audit().await;
    assert!(none_ops.wf.borrow().snapshot_state().warnings.is_empty());
    assert!(
        !none_ops
            .last_general_ctx
            .borrow()
            .as_ref()
            .unwrap()
            .lsp_workspace_ready
    );

    // Cancellation during Stage 0b stops before calling planner or general review.
    let cancel_ops = FakeAuditOps::new(base_wf(now, false), now);
    *cancel_ops.lsp_prepare.borrow_mut() = Err(AuditOpError::Cancelled);
    cancel_ops.run_pending_audit().await;
    assert_eq!(cancel_ops.plan_calls.get(), 0);
    assert_eq!(cancel_ops.general_calls.get(), 0);
    let latest = cancel_ops.wf.borrow().detail.latest_audit.clone().unwrap();
    assert_eq!(latest.audit.status, ReviewAuditStatus::Cancelled);
}
