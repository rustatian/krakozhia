//! Deterministic `review_general` and typed specialist review activities.

use krakozhia_protocol::audit::{ReviewStep, SpecialistLens};
use krakozhia_protocol::temporal::{GeneralReviewInput, SpecialistReviewInput, StepOutcome};
use temporalio_sdk::activities::ActivityError;

use super::WorkerState;
use crate::progress::ActivityRuntime;
use crate::review::{
    build_audit_prompt, build_specialist_audit_prompt, format_focus_md,
    review_audit_output_schema_json,
};
use crate::runner::{JobSetup, finish_step_execution, prepare_cli_job, run_reviewer_cli_job};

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
            prior_session_id: &input.prior_session_id,
            initial_stage: "Running general review",
            schema_filename: "review_schema.json",
            schema_json: review_audit_output_schema_json(),
            extra_file: None,
            default_max_attempts: DEFAULT_REVIEW_MAX_ATTEMPTS,
            skill_filter: None,
        },
    )
    .await?;

    let prompt = build_audit_prompt(&job.prompt_input());
    let exec = run_reviewer_cli_job(state, &job, prompt).await;
    finish_step_execution(job, exec).await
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
            prior_session_id: &input.prior_session_id,
            initial_stage: &initial_stage,
            schema_filename: "review_schema.json",
            schema_json: review_audit_output_schema_json(),
            extra_file: None,
            default_max_attempts: DEFAULT_REVIEW_MAX_ATTEMPTS,
            skill_filter: Some(&input.assigned_skills),
        },
    )
    .await?;

    let focus_md = format_focus_md(&input.focus_bullets);
    let prompt =
        build_specialist_audit_prompt(&job.prompt_input(), lens, &focus_md, &input.assigned_skills);
    let exec = run_reviewer_cli_job(state, &job, prompt).await;
    finish_step_execution(job, exec).await
}
