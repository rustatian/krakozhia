//! Deterministic `review_general` and typed specialist review activities.

use krakozhia_protocol::audit::{ReviewStep, SpecialistLens};
use krakozhia_protocol::temporal::{GeneralReviewInput, SpecialistReviewInput, StepOutcome};
use temporalio_sdk::activities::ActivityError;

use super::WorkerState;
use crate::progress::ActivityRuntime;
use crate::review::{
    build_audit_prompt, build_specialist_audit_prompt, review_audit_output_schema_json,
};
use crate::runner::{JobSetup, prepare_cli_job, run_review_step};

const DEFAULT_REVIEW_MAX_ATTEMPTS: u32 = 3;

/// Runs the tiny-diff or fallback general review.
pub async fn run_general_review<R: ActivityRuntime>(
    state: &WorkerState,
    rt: R,
    input: GeneralReviewInput,
) -> Result<StepOutcome, ActivityError> {
    let job = prepare_cli_job(
        state,
        rt,
        JobSetup {
            ctx: &input.ctx,
            step: ReviewStep::General,
            node_key_override: None,
            initial_stage: "Running general review",
            schema_filename: "review_schema.json",
            schema_json: review_audit_output_schema_json(),
            extra_file: None,
            default_max_attempts: DEFAULT_REVIEW_MAX_ATTEMPTS,
            skill_filter: None,
            use_delta_skill_scope: true,
        },
    )
    .await?;

    let prompt = build_audit_prompt(&job.prompt_input());
    run_review_step(state, job, prompt).await
}

/// Runs one typed specialist review lens.
pub async fn run_specialist_review<R: ActivityRuntime>(
    state: &WorkerState,
    rt: R,
    lens: SpecialistLens,
    input: SpecialistReviewInput,
) -> Result<StepOutcome, ActivityError> {
    let step = lens.to_step();
    let initial_stage = format!("Running {}", step.label());
    let job = prepare_cli_job(
        state,
        rt,
        JobSetup {
            ctx: &input.ctx,
            step,
            node_key_override: None,
            initial_stage: &initial_stage,
            schema_filename: "review_schema.json",
            schema_json: review_audit_output_schema_json(),
            extra_file: None,
            default_max_attempts: DEFAULT_REVIEW_MAX_ATTEMPTS,
            skill_filter: Some(&input.assigned_skills),
            use_delta_skill_scope: true,
        },
    )
    .await?;

    let prompt = build_specialist_audit_prompt(
        &job.prompt_input(),
        lens,
        &input.focus_bullets,
        &input.assigned_skills,
    );
    run_review_step(state, job, prompt).await
}
