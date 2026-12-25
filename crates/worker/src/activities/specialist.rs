//! Deterministic `review_general` and typed specialist `agy` activities.

use krakozhia_protocol::audit::{ReviewStep, SpecialistLens};
use krakozhia_protocol::temporal::{GeneralReviewInput, SpecialistReviewInput, StepOutcome};
use krakozhia_review_graph::{
    build_audit_prompt, build_specialist_audit_prompt, format_focus_md,
    review_audit_output_schema_json,
};
use temporalio_sdk::activities::ActivityError;

use super::WorkerState;
use super::codex::finish_step_execution;
use crate::config::ReviewerKind;
use crate::progress::ActivityRuntime;
use crate::runner::{JobSetup, prepare_cli_job, run_agy_cli_job};

const DEFAULT_AGY_MAX_ATTEMPTS: u32 = 3;

/// Runs the tiny-diff general review on `agy`.
pub async fn run_general_review<R: ActivityRuntime>(
    state: &WorkerState,
    rt: R,
    input: GeneralReviewInput,
) -> Result<StepOutcome, ActivityError> {
    let job = prepare_cli_job(
        state,
        rt,
        ReviewerKind::Agy,
        JobSetup {
            review_id: &input.review_id,
            audit_id: &input.audit_id,
            step: ReviewStep::General,
            manifest_key: &input.manifest_key,
            mode: input.mode,
            base_revision: input.base_revision,
            prior_session_id: &input.prior_session_id,
            initial_stage: "Running Agy general review",
            schema_filename: "review_schema.json",
            schema_json: review_audit_output_schema_json(),
            extra_file: None,
            default_max_attempts: DEFAULT_AGY_MAX_ATTEMPTS,
            skill_filter: None,
            host_home_override: None,
        },
    )
    .await?;

    let prompt = build_audit_prompt(&job.prompt_input(input.mode, input.base_revision));
    let exec = run_agy_cli_job(state, &job, prompt).await;
    finish_step_execution(state, job, exec, &input.audit_id).await
}

/// Runs one typed specialist review lens on `agy`.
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
        ReviewerKind::Agy,
        JobSetup {
            review_id: &input.review_id,
            audit_id: &input.audit_id,
            step,
            manifest_key: &input.manifest_key,
            mode: input.mode,
            base_revision: input.base_revision,
            prior_session_id: &input.prior_session_id,
            initial_stage: &initial_stage,
            schema_filename: "review_schema.json",
            schema_json: review_audit_output_schema_json(),
            extra_file: None,
            default_max_attempts: DEFAULT_AGY_MAX_ATTEMPTS,
            skill_filter: Some(input.assigned_skills.clone()),
            host_home_override: None,
        },
    )
    .await?;

    let focus_md = format_focus_md(&input.focus_bullets);
    let prompt = build_specialist_audit_prompt(
        &job.prompt_input(input.mode, input.base_revision),
        lens,
        &focus_md,
        &input.target_bundles,
        &input.assigned_skills,
    );
    let exec = run_agy_cli_job(state, &job, prompt).await;
    finish_step_execution(state, job, exec, &input.audit_id).await
}
