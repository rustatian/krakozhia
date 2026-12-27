//! Deterministic unit tests for inlined `ReviewWorkflow` audit passes, fan-out verification, disputes, and KB sync.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;

use chrono::{DateTime, Duration, Utc};
use krakozhia_protocol::audit::{
    DeduplicatorOutput, DisputeDecisionInput, DuplicateCluster, PlannedSpecialist, ReviewAuditMode,
    ReviewAuditRunStatus, ReviewAuditStatus, ReviewDepth, ReviewModelConfig, ReviewStep,
    SpecialistLens, SynthesizerDismissal, VerifierBatchOutput, VerifierFindingVerdict,
    VerifierVerdictKind,
};
use krakozhia_protocol::finding::{
    FindingVerificationStatus, ReviewFinding, ReviewFindingCategory, ReviewFindingLikelihood,
    ReviewFindingSeverity, ReviewFindingSide,
};
use krakozhia_protocol::review::{ReviewStatus, SnapshotOrigin};
use krakozhia_protocol::temporal::{
    AuditManifestGate, AuditProgress, CancelAuditInput, DeduplicateInput, DeduplicateOutcome,
    GeneralReviewInput, PlanOutcome, PlanReviewInput, PushRevisionInput, ReviewPhase,
    ReviewWorkflowInput, SpecialistReviewInput, StepOutcome, SubmitDisputeInput,
    SubmitFixPlanInput, UpdateReviewStatusInput, VerifiedFinding, VerifyBatchInput,
    VerifyBatchOutcome,
};

use super::ReviewWorkflow;
use crate::audit_pass::{
    AuditOpError, AuditOps, MAX_PARALLEL_VERIFIERS, MAX_VERIFIER_BATCH_SIZE,
    build_verifier_batches, execute_audit_pass,
};

struct FakeAuditOps {
    wf: RefCell<ReviewWorkflow>,
    now: Cell<DateTime<Utc>>,
    cancelled: Cell<bool>,
    plan: RefCell<Result<PlanOutcome, AuditOpError>>,
    general: RefCell<Result<StepOutcome, AuditOpError>>,
    specialists: RefCell<BTreeMap<SpecialistLens, Result<StepOutcome, AuditOpError>>>,
    dedup: RefCell<Result<DeduplicateOutcome, AuditOpError>>,
    verifiers: RefCell<BTreeMap<u32, Result<VerifyBatchOutcome, AuditOpError>>>,
    plan_calls: Cell<usize>,
    general_calls: Cell<usize>,
    dedup_calls: Cell<usize>,
    verify_calls: Cell<usize>,
    cancel_after_specialist: Cell<bool>,
}

impl FakeAuditOps {
    fn new(wf: ReviewWorkflow, now: DateTime<Utc>) -> Self {
        Self {
            wf: RefCell::new(wf),
            now: Cell::new(now),
            cancelled: Cell::new(false),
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
            plan_calls: Cell::new(0),
            general_calls: Cell::new(0),
            dedup_calls: Cell::new(0),
            verify_calls: Cell::new(0),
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
    async fn plan_review(&self, _input: PlanReviewInput) -> Result<PlanOutcome, AuditOpError> {
        self.plan_calls.set(self.plan_calls.get() + 1);
        self.plan.borrow().clone()
    }

    async fn review_general(
        &self,
        _input: GeneralReviewInput,
    ) -> Result<StepOutcome, AuditOpError> {
        self.general_calls.set(self.general_calls.get() + 1);
        self.general.borrow().clone()
    }

    async fn review_specialist(
        &self,
        lens: SpecialistLens,
        _input: SpecialistReviewInput,
    ) -> Result<StepOutcome, AuditOpError> {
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
        _input: DeduplicateInput,
    ) -> Result<DeduplicateOutcome, AuditOpError> {
        self.dedup_calls.set(self.dedup_calls.get() + 1);
        self.dedup.borrow().clone()
    }

    async fn verify_findings(
        &self,
        input: VerifyBatchInput,
    ) -> Result<VerifyBatchOutcome, AuditOpError> {
        self.verify_calls.set(self.verify_calls.get() + 1);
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

fn base_wf(now: DateTime<Utc>, tiny_diff: bool, depth: ReviewDepth) -> ReviewWorkflow {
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
            snapshot_origin: SnapshotOrigin::Commit,
            summary_md: "summary".to_string(),
            snapshot_key: "reviews/rev-test1/rev-1-a1.tar.zst".to_string(),
            gate: AuditManifestGate {
                tiny_diff,
                ..Default::default()
            },
            depth,
            added_lines: 10,
            deleted_lines: 2,
            file_count: 1,
            models: ReviewModelConfig::default(),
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
    let ops = FakeAuditOps::new(base_wf(now, false, ReviewDepth::Standard), now);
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
async fn full_lifecycle_dedup_verify_dispute_cumulative_memory_and_kb_sync() {
    let now = Utc::now();
    let ops = FakeAuditOps::new(base_wf(now, false, ReviewDepth::Standard), now);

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
            broken_anchor_dismissals: vec![SynthesizerDismissal {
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

    // Verified audit transitions straight to AwaitingHuman (no AwaitingTriage) and marks kb_sync_needed.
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

    // Human approves finding #1 into Fix Queue -> FixesApproved.
    let fix_plan = SubmitFixPlanInput {
        audit_id: audit_id.clone(),
        approved_finding_ids: vec![1],
        dismissed_finding_ids: Vec::new(),
    };
    assert!(ops.wf.borrow().check_submit_fix_plan(&fix_plan).is_ok());
    ops.wf.borrow_mut().apply_submit_fix_plan(now, fix_plan);
    assert_eq!(ops.wf.borrow().derive_phase(), ReviewPhase::FixesApproved);

    // Coding agent disputes #1 with runtime proof -> returns to AwaitingHuman.
    let bad_dispute = SubmitDisputeInput {
        audit_id: audit_id.clone(),
        disputes: vec![DisputeDecisionInput {
            finding_id: 2,
            note: "already dismissed".to_string(),
        }],
    };
    assert!(ops.wf.borrow().check_submit_dispute(&bad_dispute).is_err());

    let valid_dispute = SubmitDisputeInput {
        audit_id: audit_id.clone(),
        disputes: vec![DisputeDecisionInput {
            finding_id: 1,
            note: "Unit test proves mutex is not held across await at src/a.rs:10.".to_string(),
        }],
    };
    assert!(ops.wf.borrow().check_submit_dispute(&valid_dispute).is_ok());
    ops.wf
        .borrow_mut()
        .apply_submit_dispute(now + Duration::seconds(5), valid_dispute);
    assert_eq!(ops.wf.borrow().derive_phase(), ReviewPhase::AwaitingHuman);
    assert_eq!(
        ops.wf
            .borrow()
            .build_summary()
            .audit_summary
            .unwrap()
            .disputed_count,
        1
    );

    // Human accepts dispute (#1 dismissed) without adding any approved fixes -> stays AwaitingHuman and cascades to #3.
    let accept_dispute = SubmitFixPlanInput {
        audit_id,
        approved_finding_ids: Vec::new(),
        dismissed_finding_ids: vec![1],
    };
    assert!(
        ops.wf
            .borrow()
            .check_submit_fix_plan(&accept_dispute)
            .is_ok()
    );
    ops.wf
        .borrow_mut()
        .apply_submit_fix_plan(now + Duration::seconds(10), accept_dispute);
    {
        let wf = ops.wf.borrow();
        assert_eq!(wf.derive_phase(), ReviewPhase::AwaitingHuman);
        let latest = wf.detail.latest_audit.as_ref().unwrap();
        assert_eq!(
            latest.findings[0].verification_status,
            FindingVerificationStatus::HumanDismissed
        );
        assert_eq!(
            latest.findings[2].verification_status,
            FindingVerificationStatus::HumanDismissed
        );
    }

    // Push Revision 2 (Delta with has_delta=true) -> carries Rev 1 cumulative decisions.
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
            gate: AuditManifestGate {
                has_delta: true,
                delta_touched_paths: vec!["src/c.rs".to_string()],
                delta_changed_lines: 5,
                ..Default::default()
            },
            ..Default::default()
        },
    );
    {
        let wf = ops.wf.borrow();
        let pending = wf.pending_audit.as_ref().unwrap();
        assert_eq!(pending.ctx.mode, ReviewAuditMode::Delta);
        assert_eq!(pending.ctx.base_revision, 1);
        assert!(pending.ctx.prior_triage_md.contains("human_dismissed"));
        assert!(pending.ctx.prior_triage_md.contains("verifier_dismissed"));
        assert!(
            pending
                .ctx
                .prior_triage_md
                .contains("mutex is not held across await")
        );
        assert!(!pending.ctx.prior_triage_md.contains("\n## Injected"));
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

    // Push Revision 3 with force_full=true -> runs in Full mode but STILL carries Rev 1 AND Rev 2 decisions.
    let t3 = now + Duration::minutes(2);
    ops.now.set(t3);
    ops.wf.borrow_mut().apply_push_revision(
        t3,
        PushRevisionInput {
            expected_revision: Some(3),
            base_sha: "base1".to_string(),
            head_sha: "head3".to_string(),
            snapshot_key: "reviews/rev-test1/rev-3-a3.tar.zst".to_string(),
            force_full: true,
            gate: AuditManifestGate {
                has_delta: true,
                ..Default::default()
            },
            fixed_finding_ids: vec![4],
            ..Default::default()
        },
    );
    {
        let wf = ops.wf.borrow();
        let pending = wf.pending_audit.as_ref().unwrap();
        assert_eq!(pending.ctx.mode, ReviewAuditMode::Full);
        assert!(pending.ctx.prior_triage_md.contains("## Revision 2"));
        assert!(pending.ctx.prior_triage_md.contains("## Revision 1"));
        assert!(pending.ctx.prior_triage_md.contains("[fixed in rev 3]"));
    }

    // Verify KB sync payload carries complete multi-revision history.
    ops.specialists.borrow_mut().clear();
    ops.run_pending_audit().await;
    ops.wf.borrow_mut().apply_update_status(
        t3,
        UpdateReviewStatusInput {
            status: ReviewStatus::Approved,
            expected_revision: Some(3),
        },
    );
    let sync = ops.wf.borrow().build_kb_sync_payload();
    assert_eq!(sync.review.status, ReviewStatus::Approved);
    assert_eq!(sync.revisions.len(), 3);
    assert_eq!(sync.audits.len(), 3);
    assert_eq!(sync.audits[1].findings[0].fixed_in_revision, 3);
}

#[tokio::test]
async fn dedup_failure_falls_back_and_partial_vs_total_verifier_failure_handled() {
    let now = Utc::now();
    let ops = FakeAuditOps::new(base_wf(now, false, ReviewDepth::Standard), now);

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
    let ops_all_fail = FakeAuditOps::new(base_wf(now, false, ReviewDepth::Standard), now);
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
async fn depth_fast_paths_and_cancellation_behave_deterministically() {
    let now = Utc::now();

    // Quick depth skips Planner even on non-tiny diff.
    let quick_ops = FakeAuditOps::new(base_wf(now, false, ReviewDepth::Quick), now);
    quick_ops.run_pending_audit().await;
    assert_eq!(quick_ops.plan_calls.get(), 0);
    assert_eq!(quick_ops.general_calls.get(), 1);

    // Deep depth runs Planner even on tiny diff.
    let deep_ops = FakeAuditOps::new(base_wf(now, true, ReviewDepth::Deep), now);
    deep_ops.run_pending_audit().await;
    assert_eq!(deep_ops.plan_calls.get(), 1);
    assert_eq!(deep_ops.general_calls.get(), 0);

    // Cancellation during specialist skips Deduplicator and Verifiers and marks audit Cancelled.
    let cancel_ops = FakeAuditOps::new(base_wf(now, false, ReviewDepth::Standard), now);
    cancel_ops.cancel_after_specialist.set(true);
    cancel_ops.wf.borrow_mut().apply_cancel_audit(
        now,
        CancelAuditInput {
            audit_id: "rev-test1-a1".to_string(),
            reason: "operator cancel".to_string(),
        },
    );
    // Re-enqueue and simulate mid-specialist cancellation.
    let cancel_mid = FakeAuditOps::new(base_wf(now, false, ReviewDepth::Standard), now);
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
fn kb_sync_payload_trims_oversized_snippets_safely() {
    let now = Utc::now();
    let mut wf = base_wf(now, true, ReviewDepth::Standard);
    let huge_snippet = "x".repeat(400_000);
    let latest = wf.detail.latest_audit.as_mut().unwrap();
    for id in 1..=5 {
        latest.findings.push(ReviewFinding {
            id,
            audit_id: latest.audit.id.clone(),
            review_id: wf.detail.review.id.clone(),
            revision: 1,
            code_snippet: huge_snippet.clone(),
            title: format!("Finding {id}"),
            ..Default::default()
        });
    }
    let payload = wf.build_kb_sync_payload();
    let encoded = serde_json::to_vec(&payload).unwrap();
    assert!(
        encoded.len() < 100_000,
        "oversized payload must be trimmed safely, got {} bytes",
        encoded.len()
    );

    // Huge prose across multiple audits triggers prose trimming and latest-audit fallback under 1.5 MiB.
    let huge_body = "p".repeat(300_000);
    let mut multi = base_wf(now, true, ReviewDepth::Standard);
    for rev in 1..=2 {
        let audit = multi.detail.latest_audit.as_mut().unwrap();
        for id in 1..=10 {
            audit.findings.push(ReviewFinding {
                id: rev * 100 + id,
                audit_id: audit.audit.id.clone(),
                review_id: multi.detail.review.id.clone(),
                revision: rev as i32,
                body_md: huge_body.clone(),
                verifier_note: huge_body.clone(),
                title: format!("Large {rev}-{id}"),
                ..Default::default()
            });
        }
        if rev == 1 {
            let prior = multi.detail.latest_audit.clone().unwrap();
            multi.audit_history.push(prior);
        }
    }
    let multi_payload = multi.build_kb_sync_payload();
    let multi_encoded = serde_json::to_vec(&multi_payload).unwrap();
    assert!(
        multi_encoded.len() < 1_500_000,
        "multi-audit prose payload must stay under 1.5 MiB, got {} bytes",
        multi_encoded.len()
    );
}
