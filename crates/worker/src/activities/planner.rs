//! Deterministic `plan_review` activity implementation returning typed `PlanOutcome`.

use chrono::Utc;
use krakozhia_protocol::audit::{AuditPlan, ReviewStep};
use krakozhia_protocol::temporal::{PlanOutcome, PlanReviewInput};
use temporalio_sdk::activities::ActivityError;

use super::WorkerState;
use crate::cli::decode_structured_json;
use crate::progress::ActivityRuntime;
use crate::review::{
    build_deterministic_fallback_steps, build_planner_prompt, planner_output_schema_json,
    validate_plan_to_steps,
};
use crate::runner::{
    CliExecutionMeta, CliJobHandle, FailureAction, JobSetup, ResolvedJobCli,
    classify_output_failure, failure_to_activity_error, prepare_cli_job, resolve_job_cli,
    run_reviewer_cli_job,
};

const DEFAULT_PLANNER_MAX_ATTEMPTS: u32 = 2;

/// Runs the Stage 1 planner, fast-failing on non-retryable auth/input errors and retrying malformed JSON once before deterministic fallback.
pub async fn run_plan_review<R: ActivityRuntime>(
    state: &WorkerState,
    rt: R,
    input: PlanReviewInput,
) -> Result<PlanOutcome, ActivityError> {
    if input.ctx.gate.tiny_diff {
        let now = Utc::now();
        return Ok(PlanOutcome {
            summary: "Tiny-diff fast path".to_string(),
            used_fallback: false,
            error_message: String::new(),
            steps: Vec::new(),
            skipped: Vec::new(),
            started_at: Some(now),
            finished_at: Some(now),
        });
    }

    let job = prepare_cli_job(
        state,
        rt,
        JobSetup {
            ctx: &input.ctx,
            step: ReviewStep::Planner,
            initial_stage: "Planning specialist graph",
            schema_filename: "planner_schema.json",
            schema_json: planner_output_schema_json(),
            extra_file: None,
            default_max_attempts: DEFAULT_PLANNER_MAX_ATTEMPTS,
            skill_filter: None,
        },
    )
    .await?;

    let prompt_input = job.prompt_input();
    let prompt = build_planner_prompt(&prompt_input, &job.ctx.gate, &job.candidate_skills);
    let exec = run_reviewer_cli_job(state, &job, prompt).await;

    let (job, cli_res, meta) = match resolve_job_cli(job, exec, fallback_outcome).await? {
        ResolvedJobCli::Succeeded { job, cli_res, meta } => (job, cli_res, meta),
        ResolvedJobCli::Terminal(outcome) => return Ok(outcome),
    };

    let outcome = match decode_structured_json::<AuditPlan>(&cli_res.final_text)
        .map_err(|e| format!("{e}: {}", cli_res.final_text))
        .and_then(|audit_plan| {
            validate_plan_to_steps(&audit_plan, &job.ctx.gate, &job.candidate_skills)
        }) {
        Ok(valid) => PlanOutcome {
            summary: valid.summary,
            used_fallback: valid.used_fallback,
            error_message: String::new(),
            steps: valid.steps,
            skipped: valid.skipped,
            started_at: Some(meta.started_at),
            finished_at: Some(meta.finished_at),
        },
        Err(err) => match classify_output_failure(job.attempt, job.max_attempts, &err) {
            FailureAction::Terminal(clean_err) => fallback_outcome(&job, clean_err, meta),
            retryable => {
                job.cleanup().await;
                return Err(failure_to_activity_error(retryable));
            }
        },
    };

    job.cleanup().await;
    Ok(outcome)
}

fn fallback_outcome<R: ActivityRuntime>(
    job: &CliJobHandle<R>,
    error: String,
    meta: CliExecutionMeta,
) -> PlanOutcome {
    let plan = build_deterministic_fallback_steps(&job.ctx.gate, &job.candidate_skills, &error);
    PlanOutcome {
        summary: plan.summary,
        used_fallback: plan.used_fallback,
        error_message: error,
        steps: plan.steps,
        skipped: plan.skipped,
        started_at: Some(meta.started_at),
        finished_at: Some(meta.finished_at),
    }
}
