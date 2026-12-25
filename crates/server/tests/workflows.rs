//! Unit tests for `run_review_workflow` orchestration across full, tiny-diff, Codex-only, and cancel paths.

use std::collections::BTreeMap;
use std::sync::Mutex;

use krakozhia_protocol::audit::{
    ReviewAuditMode, ReviewAuditStatus, ReviewStep, ReviewerScope, SpecialistLens,
};
use krakozhia_protocol::temporal::{
    AuditProgressSnapshot, CodexReviewInput, GeneralReviewInput, PlanOutcome, PlanReviewInput,
    PlannedSpecialist, SpecialistReviewInput, StepOutcome, SynthesisOutcome, SynthesizeInput,
};
use krakozhia_server::workflows::activities::PersistAuditResultInput;
use krakozhia_server::workflows::review::{
    ReviewOpError, ReviewOps, ReviewWorkflowInput, run_review_workflow,
};

#[derive(Default)]
struct FakeOps {
    calls: Mutex<Vec<String>>,
    saved: Mutex<Vec<PersistAuditResultInput>>,
    fail_specialist: bool,
    cancel_planner: bool,
    tiny_plan: bool,
}

impl FakeOps {
    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }

    fn last_saved(&self) -> PersistAuditResultInput {
        self.saved.lock().unwrap().last().unwrap().clone()
    }
}

impl ReviewOps for FakeOps {
    async fn codex_review(&self, _input: CodexReviewInput) -> Result<StepOutcome, ReviewOpError> {
        self.calls.lock().unwrap().push("codex".to_string());
        Ok(StepOutcome::Succeeded {
            step: ReviewStep::Codex,
            output_key: "audits/a/steps/codex.json".to_string(),
            finding_count: 1,
            prompt_key: String::new(),
            session_id: "s-codex".to_string(),
            started_at: None,
            finished_at: None,
        })
    }

    async fn plan_review(&self, _input: PlanReviewInput) -> Result<PlanOutcome, ReviewOpError> {
        self.calls.lock().unwrap().push("planner".to_string());
        if self.cancel_planner {
            return Err(ReviewOpError::Cancelled);
        }
        let steps = if self.tiny_plan {
            Vec::new()
        } else {
            vec![
                PlannedSpecialist {
                    lens: SpecialistLens::CorrectnessSecurity,
                    focus_bullets: Vec::new(),
                    target_bundles: Vec::new(),
                    assigned_skills: Vec::new(),
                },
                PlannedSpecialist {
                    lens: SpecialistLens::StandardsSimplification,
                    focus_bullets: Vec::new(),
                    target_bundles: Vec::new(),
                    assigned_skills: Vec::new(),
                },
            ]
        };
        Ok(PlanOutcome {
            summary: "plan".to_string(),
            steps,
            ..Default::default()
        })
    }

    async fn review_general(
        &self,
        _input: GeneralReviewInput,
    ) -> Result<StepOutcome, ReviewOpError> {
        self.calls.lock().unwrap().push("general".to_string());
        Ok(StepOutcome::Succeeded {
            step: ReviewStep::General,
            output_key: "audits/a/steps/general.json".to_string(),
            finding_count: 1,
            prompt_key: String::new(),
            session_id: "s-gen".to_string(),
            started_at: None,
            finished_at: None,
        })
    }

    async fn review_specialist(
        &self,
        lens: SpecialistLens,
        _input: SpecialistReviewInput,
    ) -> Result<StepOutcome, ReviewOpError> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("specialist:{}", lens.as_str()));
        if self.fail_specialist && lens == SpecialistLens::StandardsSimplification {
            return Err(ReviewOpError::Failed("worker died".to_string()));
        }
        Ok(StepOutcome::Succeeded {
            step: lens.to_step(),
            output_key: format!("audits/a/steps/{}.json", lens.as_str()),
            finding_count: 1,
            prompt_key: String::new(),
            session_id: String::new(),
            started_at: None,
            finished_at: None,
        })
    }

    async fn synthesize_findings(
        &self,
        input: SynthesizeInput,
    ) -> Result<SynthesisOutcome, ReviewOpError> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("synth:{}", input.step_outputs.len()));
        Ok(SynthesisOutcome::Succeeded {
            output_key: "audits/a/synthesis/tok.json".to_string(),
            prompt_key: String::new(),
            session_id: "s-synth".to_string(),
            started_at: None,
            finished_at: None,
        })
    }

    async fn save_audit_result(
        &self,
        input: PersistAuditResultInput,
    ) -> Result<ReviewAuditStatus, ReviewOpError> {
        self.calls.lock().unwrap().push("save".to_string());
        self.saved.lock().unwrap().push(input);
        Ok(ReviewAuditStatus::AwaitingTriage)
    }

    fn update_progress(&self, f: impl FnOnce(&mut AuditProgressSnapshot)) {
        let mut snap = AuditProgressSnapshot::default();
        f(&mut snap);
    }
}

fn base_input(scope: ReviewerScope, tiny_diff: bool) -> ReviewWorkflowInput {
    ReviewWorkflowInput {
        review_id: "rev_1".to_string(),
        audit_id: "aud_1".to_string(),
        revision: 1,
        mode: ReviewAuditMode::Full,
        base_revision: 0,
        reviewer_scope: scope,
        manifest_key: "audits/aud_1/manifest.json".to_string(),
        tiny_diff,
        first_finding_id: 1,
        node_sessions: BTreeMap::new(),
    }
}

#[tokio::test]
async fn full_specialist_fan_out_orders_steps_and_persists_partial_failure() {
    let ops = FakeOps {
        fail_specialist: true,
        ..Default::default()
    };
    let out = run_review_workflow(&ops, &base_input(ReviewerScope::Both, false))
        .await
        .unwrap();
    assert_eq!(out.status, ReviewAuditStatus::AwaitingTriage);

    let saved = ops.last_saved();
    assert_eq!(saved.steps.len(), 3);
    assert!(matches!(
        saved.steps[0],
        StepOutcome::Succeeded {
            step: ReviewStep::Codex,
            ..
        }
    ));
    assert!(matches!(
        saved.steps[1],
        StepOutcome::Succeeded {
            step: ReviewStep::CorrectnessSecurity,
            ..
        }
    ));
    assert!(matches!(
        saved.steps[2],
        StepOutcome::Failed {
            step: ReviewStep::StandardsSimplification,
            ..
        }
    ));
    assert!(matches!(
        saved.synthesis,
        Some(SynthesisOutcome::Succeeded { .. })
    ));
    assert!(ops.calls().contains(&"synth:2".to_string()));
}

#[tokio::test]
async fn tiny_diff_skips_planner_and_codex_only_skips_synthesizer() {
    let tiny_ops = FakeOps::default();
    run_review_workflow(&tiny_ops, &base_input(ReviewerScope::Both, true))
        .await
        .unwrap();
    let tiny_calls = tiny_ops.calls();
    assert!(tiny_calls.contains(&"general".to_string()));
    assert!(!tiny_calls.contains(&"planner".to_string()));
    assert!(tiny_calls.contains(&"synth:2".to_string()));

    let codex_ops = FakeOps::default();
    run_review_workflow(&codex_ops, &base_input(ReviewerScope::CodexOnly, false))
        .await
        .unwrap();
    let codex_calls = codex_ops.calls();
    assert_eq!(codex_calls, vec!["codex", "save"]);
}

#[tokio::test]
async fn cancellation_returns_cancelled_error() {
    let cancel_ops = FakeOps {
        cancel_planner: true,
        ..Default::default()
    };
    let err = run_review_workflow(&cancel_ops, &base_input(ReviewerScope::AgyOnly, false))
        .await
        .unwrap_err();
    assert_eq!(err, ReviewOpError::Cancelled);
}
