//! Focused unit tests for `ReviewWorkflow`, `AuditPassWorkflow`, triage rules, and delta baselines.

use std::cell::RefCell;

use chrono::{DateTime, Utc};
use krakozhia_protocol::audit::{
    PlannedSpecialist, ReviewAuditMode, ReviewAuditRunStatus, ReviewAuditStatus, ReviewModelConfig,
    ReviewStep, SkippedSpecialist, SpecialistLens, SynthesizerCluster, SynthesizerDismissal,
    SynthesizerOutput, TriageDecisionInput,
};
use krakozhia_protocol::finding::{
    ReviewFindingCategory, ReviewFindingHumanDecision, ReviewFindingLikelihood,
    ReviewFindingSeverity, ReviewFindingSide, ReviewFindingTriageStatus,
};
use krakozhia_protocol::review::{ReviewStatus, SnapshotOrigin};
use krakozhia_protocol::temporal::{
    AuditManifestGate, AuditPassWorkflowOutput, AuditProgress, CancelAuditInput,
    GeneralReviewInput, PlanOutcome, PlanReviewInput, PushRevisionInput, ReviewPhase,
    ReviewWorkflowInput, SpecialistReviewInput, StepOutcome, SubmitFixPlanInput, SubmitTriageInput,
    SynthesisOutcome, SynthesizeInput, UpdateReviewStatusInput, VerifiedFinding,
};

use super::ReviewWorkflow;
use super::render::render_prior_triage_summary;
use crate::audit_pass::{AuditOpError, AuditOps, execute_audit_pass};

struct FakeAuditOps {
    wf: RefCell<ReviewWorkflow>,
    now: DateTime<Utc>,
    memo_updates: RefCell<usize>,
    total_signals: RefCell<usize>,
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
            memo_updates: RefCell::new(0),
            total_signals: RefCell::new(0),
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
                started_at: Some(self.now),
                finished_at: Some(self.now),
                ..Default::default()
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
            findings: self.findings_to_emit.clone(),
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
            findings,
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
            started_at: Some(self.now),
            finished_at: Some(self.now),
        })
    }

    async fn emit_progress(&self, progress: AuditProgress) {
        *self.total_signals.borrow_mut() += 1;
        if self.wf.borrow_mut().apply_audit_progress(progress) {
            *self.memo_updates.borrow_mut() += 1;
        }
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

fn base_wf(now: DateTime<Utc>, tiny_diff: bool) -> ReviewWorkflow {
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
            added_lines: 10,
            deleted_lines: 2,
            file_count: 1,
            models: ReviewModelConfig::default(),
        },
    )
}

#[tokio::test]
async fn full_lifecycle_triage_validators_memo_gating_and_delta_push() {
    let now = Utc::now();
    let mut ops = FakeAuditOps::new(base_wf(now, false), now);
    let mut injected = sample_finding("Race\n## Injected Heading");
    injected.file_path = "src/a.rs`\n# Fake Heading".to_string();
    ops.findings_to_emit = vec![
        injected,
        sample_finding("Duplicate race"),
        sample_finding("Noisy finding"),
    ];
    ops.synth_output = Some(SynthesizerOutput {
        summary_md: "Merged duplicates".to_string(),
        clusters: vec![SynthesizerCluster {
            canonical_finding_id: 1,
            duplicate_ids: vec![2],
            found_by_nodes: vec!["standards-simplification".to_string()],
        }],
        dismissals: vec![SynthesizerDismissal {
            finding_id: 3,
            reason: "already guarded".to_string(),
        }],
    });

    ops.run_pending().await;

    // Running transitions do not force memo writes, while completions do.
    assert!(*ops.total_signals.borrow() > *ops.memo_updates.borrow());
    assert!(*ops.memo_updates.borrow() >= 4);

    let wf = ops.wf.borrow();
    assert_eq!(wf.derive_phase(), ReviewPhase::AwaitingTriage);
    assert_eq!(
        wf.last_audited_snapshot_key.as_deref(),
        Some("reviews/rev-test1/rev-1-a1.tar.zst")
    );
    let audit = wf.detail.latest_audit.as_ref().unwrap();
    assert_eq!(audit.findings.len(), 3);
    assert_eq!(audit.findings[1].duplicate_of_id, Some(1));
    assert_eq!(
        audit.findings[2].triage_status,
        ReviewFindingTriageStatus::Dismissed
    );
    let audit_id = audit.audit.id.clone();

    // Triage validator rejects duplicate_of_id targeting an already-dismissed finding (#3).
    let dup_dismissed = SubmitTriageInput {
        audit_id: audit_id.clone(),
        summary_md: "bad".to_string(),
        decisions: vec![TriageDecisionInput {
            finding_id: 1,
            triage_status: ReviewFindingTriageStatus::Confirmed,
            likelihood: None,
            duplicate_of_id: Some(3),
            main_agent_note: "points at dismissed".to_string(),
        }],
    };
    assert!(wf.check_submit_triage(&dup_dismissed).is_err());

    // Triage validator also rejects duplicate_of_id targeting a finding dismissed in the same batch.
    let dup_same_batch_dismissed = SubmitTriageInput {
        audit_id: audit_id.clone(),
        summary_md: "bad".to_string(),
        decisions: vec![
            TriageDecisionInput {
                finding_id: 1,
                triage_status: ReviewFindingTriageStatus::Dismissed,
                likelihood: None,
                duplicate_of_id: None,
                main_agent_note: "dismissed".to_string(),
            },
            TriageDecisionInput {
                finding_id: 2,
                triage_status: ReviewFindingTriageStatus::Confirmed,
                likelihood: None,
                duplicate_of_id: Some(1),
                main_agent_note: "dup of newly dismissed".to_string(),
            },
        ],
    };
    assert!(wf.check_submit_triage(&dup_same_batch_dismissed).is_err());

    // Valid triage for pending primary finding #1 succeeds.
    let valid_triage = SubmitTriageInput {
        audit_id: audit_id.clone(),
        summary_md: "Verified finding 1".to_string(),
        decisions: vec![TriageDecisionInput {
            finding_id: 1,
            triage_status: ReviewFindingTriageStatus::Confirmed,
            likelihood: Some(ReviewFindingLikelihood::High),
            duplicate_of_id: None,
            main_agent_note: "Confirmed race".to_string(),
        }],
    };
    assert!(wf.check_submit_triage(&valid_triage).is_ok());
    drop(wf);

    ops.wf.borrow_mut().apply_submit_triage(now, valid_triage);
    assert_eq!(ops.wf.borrow().derive_phase(), ReviewPhase::AwaitingHuman);

    let fix_plan = SubmitFixPlanInput {
        audit_id,
        approved_finding_ids: vec![1],
    };
    assert!(ops.wf.borrow().check_submit_fix_plan(&fix_plan).is_ok());
    ops.wf.borrow_mut().apply_submit_fix_plan(now, fix_plan);
    assert_eq!(ops.wf.borrow().derive_phase(), ReviewPhase::FixesApproved);
    assert_eq!(
        ops.wf
            .borrow()
            .detail
            .latest_audit
            .as_ref()
            .unwrap()
            .findings[0]
            .human_decision,
        ReviewFindingHumanDecision::Approved
    );

    // Push Revision 2 with fixed finding #1 -> starts Delta audit with sanitized PRIOR_TRIAGE.md.
    let rev2 = PushRevisionInput {
        expected_revision: Some(2),
        head_sha: "head2".to_string(),
        snapshot_key: "reviews/rev-test1/rev-2-a2.tar.zst".to_string(),
        fixed_finding_ids: vec![1],
        ..Default::default()
    };
    assert!(ops.wf.borrow().check_push_revision(&rev2).is_ok());
    ops.wf.borrow_mut().apply_push_revision(now, rev2);

    let wf = ops.wf.borrow();
    let pending = wf.pending_audit.as_ref().unwrap();
    assert_eq!(pending.ctx.mode, ReviewAuditMode::Delta);
    assert_eq!(pending.ctx.base_revision, 1);
    assert_eq!(
        pending.ctx.base_snapshot_key.as_deref(),
        Some("reviews/rev-test1/rev-1-a1.tar.zst")
    );
    assert!(pending.ctx.prior_triage_md.contains("[fixed in rev 2]"));
    assert!(pending.ctx.prior_triage_md.contains("correctness-security"));
    assert!(
        !pending
            .ctx
            .prior_triage_md
            .contains("\n## Injected Heading")
    );

    let rendered = render_prior_triage_summary(wf.prior_audit.as_ref().unwrap());
    assert!(rendered.contains("Race ## Injected Heading"));
}

#[tokio::test]
async fn planner_terminal_error_propagates_real_message_without_advancing_baseline() {
    let now = Utc::now();
    let mut ops = FakeAuditOps::new(base_wf(now, false), now);
    ops.plan_error = Some(AuditOpError::Failed(
        "AuthExpired: agy token expired".to_string(),
    ));

    ops.run_pending().await;

    let wf = ops.wf.borrow();
    assert_eq!(wf.derive_phase(), ReviewPhase::Failed);
    let audit = wf.detail.latest_audit.as_ref().unwrap();
    assert_eq!(audit.audit.status, ReviewAuditStatus::Failed);
    assert_eq!(audit.audit.error_message, "AuthExpired: agy token expired");
    assert_eq!(wf.last_audited_snapshot_key, None);
    assert!(audit.runs.iter().any(|r| {
        r.node_key == "planner"
            && r.status == ReviewAuditRunStatus::Failed
            && r.error_message == "AuthExpired: agy token expired"
    }));
}

#[tokio::test]
async fn partial_specialist_failure_does_not_advance_last_audited_snapshot_key() {
    let now = Utc::now();
    let mut ops = FakeAuditOps::new(base_wf(now, false), now);
    ops.specialist_fail = Some(SpecialistLens::StandardsSimplification);

    ops.run_pending().await;

    {
        let wf = ops.wf.borrow();
        assert_eq!(wf.derive_phase(), ReviewPhase::AwaitingHuman);
        assert_eq!(
            wf.last_audited_snapshot_key, None,
            "partial specialist failure must not advance delta baseline"
        );
    }

    // Pushing Revision 2 must fall back to Full mode because no complete snapshot baseline exists.
    ops.wf.borrow_mut().apply_push_revision(
        now,
        PushRevisionInput {
            expected_revision: Some(2),
            head_sha: "head2".to_string(),
            snapshot_key: "reviews/rev-test1/rev-2-a2.tar.zst".to_string(),
            ..Default::default()
        },
    );
    let wf = ops.wf.borrow();
    let pending = wf.pending_audit.as_ref().unwrap();
    assert_eq!(pending.ctx.mode, ReviewAuditMode::Full);
    assert_eq!(pending.ctx.base_snapshot_key, None);
}

#[tokio::test]
async fn tiny_diff_and_cancel_and_status_guards_work() {
    let now = Utc::now();
    let ops = FakeAuditOps::new(base_wf(now, true), now);

    // Cannot approve while audit is running.
    assert!(
        ops.wf
            .borrow()
            .check_update_status(&UpdateReviewStatusInput {
                status: ReviewStatus::Approved,
                expected_revision: Some(1),
            })
            .is_err()
    );

    ops.run_pending().await;
    {
        let wf = ops.wf.borrow();
        assert_eq!(wf.derive_phase(), ReviewPhase::AwaitingHuman);
        assert_eq!(
            wf.last_audited_snapshot_key.as_deref(),
            Some("reviews/rev-test1/rev-1-a1.tar.zst")
        );
        let audit = wf.detail.latest_audit.as_ref().unwrap();
        assert!(audit.runs.iter().any(|r| r.node_key == "general"));
        assert!(!audit.runs.iter().any(|r| r.node_key == "planner"));
    }

    // Approve closes workflow cleanly.
    let approve = UpdateReviewStatusInput {
        status: ReviewStatus::Approved,
        expected_revision: Some(1),
    };
    assert!(ops.wf.borrow().check_update_status(&approve).is_ok());
    ops.wf.borrow_mut().apply_update_status(now, approve);
    assert_eq!(ops.wf.borrow().derive_phase(), ReviewPhase::Approved);
    assert!(ops.wf.borrow().is_closed());

    // Cancel queued audit marks status Cancelled and clears pending_audit.
    let mut wf2 = base_wf(now, false);
    let audit_id = wf2.detail.latest_audit.as_ref().unwrap().audit.id.clone();
    wf2.apply_cancel_audit(
        now,
        CancelAuditInput {
            audit_id,
            reason: "stop".to_string(),
        },
    );
    assert!(wf2.pending_audit.is_none());
    assert_eq!(
        wf2.detail.latest_audit.as_ref().unwrap().audit.status,
        ReviewAuditStatus::Cancelled
    );
}
