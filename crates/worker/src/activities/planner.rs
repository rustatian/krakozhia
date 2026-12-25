//! Deterministic `plan_review` activity implementation returning typed `PlanOutcome`.

use chrono::Utc;
use krakozhia_artifacts::ArtifactKey;
use krakozhia_protocol::audit::{AuditPlan, AuditPlanSelected, AuditPlanSkipped, ReviewStep};
use krakozhia_protocol::temporal::{AuditManifest, PlanOutcome, PlanReviewInput};
use krakozhia_review_graph::{
    build_deterministic_fallback_steps, build_planner_prompt, planner_output_schema_json,
    validate_plan_to_steps,
};
use serde::Deserialize;
use temporalio_sdk::activities::ActivityError;

use super::WorkerState;
use crate::cli::{RunnerError, decode_structured_json};
use crate::config::ReviewerKind;
use crate::progress::ActivityRuntime;
use crate::runner::{
    FailureAction, JobSetup, classify_attempt_failure, failure_to_activity_error,
    non_retryable_invalid, prepare_cli_job, run_agy_cli_job,
};

const DEFAULT_PLANNER_MAX_ATTEMPTS: u32 = 2;

#[derive(Deserialize)]
struct RawPlannerSelected {
    lens: String,
    node_key: String,
    #[serde(default)]
    focus_bullets: Vec<String>,
    #[serde(default)]
    target_bundles: Vec<String>,
    #[serde(default)]
    assigned_skills: Vec<String>,
}

#[derive(Deserialize)]
struct RawPlannerOutput {
    #[serde(default)]
    summary: String,
    #[serde(default)]
    selected: Vec<RawPlannerSelected>,
    #[serde(default)]
    skipped: Vec<AuditPlanSkipped>,
}

impl From<RawPlannerOutput> for AuditPlan {
    fn from(raw: RawPlannerOutput) -> Self {
        Self {
            tiny_diff: false,
            planner_used_fallback: false,
            summary: raw.summary,
            selected: raw
                .selected
                .into_iter()
                .map(|item| AuditPlanSelected {
                    lens: item.lens,
                    node_key: item.node_key,
                    model: String::new(),
                    reasoning_effort: String::new(),
                    focus_bullets: item.focus_bullets,
                    target_bundles: item.target_bundles,
                    assigned_skills: item.assigned_skills,
                })
                .collect(),
            skipped: raw.skipped,
        }
    }
}

/// Runs the Stage 1 planner on `agy`, returning typed specialist steps or a deterministic fallback.
pub async fn run_plan_review<R: ActivityRuntime>(
    state: &WorkerState,
    rt: R,
    input: PlanReviewInput,
) -> Result<PlanOutcome, ActivityError> {
    let manifest_key = ArtifactKey::parse(&input.manifest_key)
        .map_err(|err| non_retryable_invalid(err.to_string()))?;
    let manifest: AuditManifest = state
        .artifacts
        .get_json(&manifest_key)
        .await
        .map_err(|err| {
            ActivityError::from(std::io::Error::other(format!(
                "load manifest {manifest_key}: {err}"
            )))
        })?;
    if manifest.gate.tiny_diff {
        let now = Utc::now();
        return Ok(PlanOutcome {
            summary: "Tiny-diff fast path".to_string(),
            used_fallback: false,
            error_message: String::new(),
            steps: Vec::new(),
            skipped: Vec::new(),
            prompt_key: String::new(),
            session_id: String::new(),
            started_at: Some(now),
            finished_at: Some(now),
        });
    }

    let job = prepare_cli_job(
        state,
        rt,
        ReviewerKind::Agy,
        JobSetup {
            review_id: &input.review_id,
            audit_id: &input.audit_id,
            step: ReviewStep::Planner,
            manifest_key: &input.manifest_key,
            mode: input.mode,
            base_revision: input.base_revision,
            prior_session_id: "",
            initial_stage: "Planning specialist graph",
            schema_filename: "planner_schema.json",
            schema_json: planner_output_schema_json(),
            extra_file: None,
            default_max_attempts: DEFAULT_PLANNER_MAX_ATTEMPTS,
            skill_filter: None,
            host_home_override: None,
        },
    )
    .await?;

    let prompt_input = job.prompt_input(input.mode, input.base_revision);
    let prompt = build_planner_prompt(&prompt_input, &job.manifest.gate, &job.manifest.skills);
    let exec = run_agy_cli_job(state, &job, prompt).await;

    let cli_res = match exec.result {
        Ok(res) => res,
        Err(RunnerError::Cancelled) => {
            job.cleanup(state).await;
            return Err(ActivityError::cancelled());
        }
        Err(RunnerError::Exit { message, result }) => {
            let action =
                classify_attempt_failure(job.attempt, job.max_attempts, &message, &result.stderr);
            let fallback = match action {
                FailureAction::Terminal(error) => {
                    let plan = build_deterministic_fallback_steps(
                        &job.manifest.gate,
                        &job.manifest.skills,
                        &error,
                    );
                    Ok(PlanOutcome {
                        summary: plan.summary,
                        used_fallback: plan.used_fallback,
                        error_message: error,
                        steps: plan.steps,
                        skipped: plan.skipped,
                        prompt_key: exec.prompt_key,
                        session_id: exec.session_id,
                        started_at: Some(exec.started_at),
                        finished_at: Some(exec.finished_at),
                    })
                }
                other => Err(failure_to_activity_error(other)),
            };
            job.cleanup(state).await;
            return fallback;
        }
        Err(err) => {
            let action =
                classify_attempt_failure(job.attempt, job.max_attempts, &err.to_string(), "");
            let fallback = match action {
                FailureAction::Terminal(error) => {
                    let plan = build_deterministic_fallback_steps(
                        &job.manifest.gate,
                        &job.manifest.skills,
                        &error,
                    );
                    Ok(PlanOutcome {
                        summary: plan.summary,
                        used_fallback: plan.used_fallback,
                        error_message: error,
                        steps: plan.steps,
                        skipped: plan.skipped,
                        prompt_key: exec.prompt_key,
                        session_id: exec.session_id,
                        started_at: Some(exec.started_at),
                        finished_at: Some(exec.finished_at),
                    })
                }
                other => Err(failure_to_activity_error(other)),
            };
            job.cleanup(state).await;
            return fallback;
        }
    };

    let outcome = match decode_structured_json::<RawPlannerOutput>(&cli_res.final_text)
        .map_err(|e| format!("{e}: {}", cli_res.final_text))
        .and_then(|raw| {
            let audit_plan: AuditPlan = raw.into();
            validate_plan_to_steps(&audit_plan, &job.manifest.gate, &job.manifest.skills)
        }) {
        Ok(valid) => PlanOutcome {
            summary: valid.summary,
            used_fallback: valid.used_fallback,
            error_message: String::new(),
            steps: valid.steps,
            skipped: valid.skipped,
            prompt_key: exec.prompt_key,
            session_id: exec.session_id,
            started_at: Some(exec.started_at),
            finished_at: Some(exec.finished_at),
        },
        Err(err) => {
            let fallback =
                build_deterministic_fallback_steps(&job.manifest.gate, &job.manifest.skills, &err);
            PlanOutcome {
                summary: fallback.summary,
                used_fallback: fallback.used_fallback,
                error_message: err,
                steps: fallback.steps,
                skipped: fallback.skipped,
                prompt_key: exec.prompt_key,
                session_id: exec.session_id,
                started_at: Some(exec.started_at),
                finished_at: Some(exec.finished_at),
            }
        }
    };

    job.cleanup(state).await;
    Ok(outcome)
}
