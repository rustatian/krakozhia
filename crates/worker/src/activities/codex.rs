//! Deterministic `codex_review` activity implementation.

use krakozhia_artifacts::ArtifactKey;
use krakozhia_protocol::audit::ReviewStep;
use krakozhia_protocol::temporal::{CodexReviewInput, StepFindingsOutput, StepOutcome};
use krakozhia_review_graph::{build_audit_prompt, review_audit_output_schema_json};
use temporalio_sdk::activities::ActivityError;

use super::WorkerState;
use crate::cli::RunnerError;
use crate::config::ReviewerKind;
use crate::progress::ActivityRuntime;
use crate::runner::{
    FailureAction, JobSetup, classify_attempt_failure, failure_to_activity_error,
    non_retryable_invalid, prepare_cli_job, run_codex_cli_job, verify_findings_on_disk,
};

const DEFAULT_CODEX_MAX_ATTEMPTS: u32 = 3;

/// Runs a full independent Codex code review, verifies anchors on disk, and uploads output.
pub async fn run_codex_review<R: ActivityRuntime>(
    state: &WorkerState,
    rt: R,
    input: CodexReviewInput,
) -> Result<StepOutcome, ActivityError> {
    let job = prepare_cli_job(
        state,
        rt,
        ReviewerKind::Codex,
        JobSetup {
            review_id: &input.review_id,
            audit_id: &input.audit_id,
            step: ReviewStep::Codex,
            manifest_key: &input.manifest_key,
            mode: input.mode,
            base_revision: input.base_revision,
            prior_session_id: &input.prior_session_id,
            initial_stage: "Running Codex review",
            schema_filename: "review_schema.json",
            schema_json: review_audit_output_schema_json(),
            extra_file: None,
            default_max_attempts: DEFAULT_CODEX_MAX_ATTEMPTS,
            skill_filter: None,
            host_home_override: None,
        },
    )
    .await?;

    let prompt = build_audit_prompt(&job.prompt_input(input.mode, input.base_revision));
    let exec = run_codex_cli_job(state, &job, prompt).await;
    finish_step_execution(state, job, exec, &input.audit_id).await
}

pub(crate) async fn finish_step_execution<R: ActivityRuntime>(
    state: &WorkerState,
    job: crate::runner::CliJobHandle<R>,
    exec: crate::runner::CliJobExecution,
    audit_id: &str,
) -> Result<StepOutcome, ActivityError> {
    let step = job.step;
    let cli_res = match exec.result {
        Ok(res) => res,
        Err(RunnerError::Cancelled) => {
            job.cleanup(state).await;
            return Err(ActivityError::cancelled());
        }
        Err(RunnerError::Exit { message, result }) => {
            let action =
                classify_attempt_failure(job.attempt, job.max_attempts, &message, &result.stderr);
            job.cleanup(state).await;
            return match action {
                FailureAction::Terminal(error) => Ok(StepOutcome::Failed {
                    step,
                    error,
                    prompt_key: exec.prompt_key,
                    session_id: exec.session_id,
                    started_at: Some(exec.started_at),
                    finished_at: Some(exec.finished_at),
                }),
                other => Err(failure_to_activity_error(other)),
            };
        }
        Err(err) => {
            let action =
                classify_attempt_failure(job.attempt, job.max_attempts, &err.to_string(), "");
            job.cleanup(state).await;
            return match action {
                FailureAction::Terminal(error) => Ok(StepOutcome::Failed {
                    step,
                    error,
                    prompt_key: exec.prompt_key,
                    session_id: exec.session_id,
                    started_at: Some(exec.started_at),
                    finished_at: Some(exec.finished_at),
                }),
                other => Err(failure_to_activity_error(other)),
            };
        }
    };

    let (summary_md, findings) =
        match verify_findings_on_disk(&cli_res.final_text, &job.ws.snapshot_dir) {
            Ok(out) => out,
            Err(err) => {
                let action = classify_attempt_failure(job.attempt, job.max_attempts, &err, "");
                job.cleanup(state).await;
                return match action {
                    FailureAction::Terminal(error) => Ok(StepOutcome::Failed {
                        step,
                        error,
                        prompt_key: exec.prompt_key,
                        session_id: exec.session_id,
                        started_at: Some(exec.started_at),
                        finished_at: Some(exec.finished_at),
                    }),
                    other => Err(failure_to_activity_error(other)),
                };
            }
        };

    job.reporter.push_now("Uploading findings").await;
    let output_key =
        match ArtifactKey::step_output(audit_id, step.node_key(), job.attempt, &job.token) {
            Ok(k) => k,
            Err(err) => {
                job.cleanup(state).await;
                return Err(non_retryable_invalid(err.to_string()));
            }
        };
    let finding_count = findings.len();
    let payload = StepFindingsOutput {
        summary_md,
        findings,
    };
    let encoded = match serde_json::to_vec(&payload) {
        Ok(bytes) => bytes,
        Err(err) => {
            job.cleanup(state).await;
            return Err(ActivityError::from(std::io::Error::other(err.to_string())));
        }
    };
    if let Err(err) = state
        .artifacts
        .put_bytes(&output_key, bytes::Bytes::from(encoded))
        .await
    {
        job.cleanup(state).await;
        return Err(ActivityError::from(std::io::Error::other(format!(
            "upload step output: {err}"
        ))));
    }

    job.cleanup(state).await;
    Ok(StepOutcome::Succeeded {
        step,
        output_key: output_key.to_string(),
        finding_count,
        prompt_key: exec.prompt_key,
        session_id: exec.session_id,
        started_at: Some(exec.started_at),
        finished_at: Some(exec.finished_at),
    })
}
