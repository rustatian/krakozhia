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
    should_use_general_fast_path, validate_plan_to_steps,
};
use crate::runner::{CliJobHandle, CliRunOutcome, ExecutionTimes, JobSetup, prepare_cli_job};

const DEFAULT_PLANNER_MAX_ATTEMPTS: u32 = 2;

/// Runs the Stage 1 planner, fast-failing on non-retryable auth/input errors and retrying malformed JSON once before deterministic fallback.
pub async fn run_plan_review<R: ActivityRuntime>(
    state: &WorkerState,
    rt: R,
    input: PlanReviewInput,
) -> Result<PlanOutcome, ActivityError> {
    if should_use_general_fast_path(&input.ctx.gate, input.ctx.depth) {
        let now = Utc::now();
        return Ok(PlanOutcome {
            summary: "General fast path".to_string(),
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
            node_key_override: None,
            initial_stage: "Planning specialist graph",
            schema_filename: "planner_schema.json",
            schema_json: planner_output_schema_json(),
            extra_file: None,
            default_max_attempts: DEFAULT_PLANNER_MAX_ATTEMPTS,
            skill_filter: None,
            use_delta_skill_scope: true,
        },
    )
    .await?;

    let prompt_input = job.prompt_input();
    let prompt = build_planner_prompt(&prompt_input, &job.ctx.gate, &job.ws.staged_skills);

    let (job, final_text, times) = match job.run_cli(state, prompt, fallback_outcome).await? {
        CliRunOutcome::Succeeded {
            job,
            final_text,
            times,
        } => (*job, final_text, times),
        CliRunOutcome::Terminal(outcome) => return Ok(outcome),
    };

    let valid = match decode_structured_json::<AuditPlan>(&final_text)
        .map_err(|e| format!("{e}: {final_text}"))
        .and_then(|plan| {
            validate_plan_to_steps(&plan, &job.ctx.gate, job.ctx.depth, &job.ws.staged_skills)
        }) {
        Ok(valid) => valid,
        Err(err) => return job.finish_output_error(&err, times, fallback_outcome).await,
    };

    job.cleanup().await;
    Ok(PlanOutcome {
        summary: valid.summary,
        used_fallback: valid.used_fallback,
        error_message: String::new(),
        steps: valid.steps,
        skipped: valid.skipped,
        started_at: Some(times.started_at),
        finished_at: Some(times.finished_at),
    })
}

fn fallback_outcome<R: ActivityRuntime>(
    job: &CliJobHandle<R>,
    error: String,
    times: ExecutionTimes,
) -> PlanOutcome {
    let plan = build_deterministic_fallback_steps(
        &job.ctx.gate,
        job.ctx.mode,
        job.ctx.depth,
        &job.ws.staged_skills,
        &error,
    );
    PlanOutcome {
        summary: plan.summary,
        used_fallback: plan.used_fallback,
        error_message: error,
        steps: plan.steps,
        skipped: plan.skipped,
        started_at: Some(times.started_at),
        finished_at: Some(times.finished_at),
    }
}
