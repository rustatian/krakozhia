//! Deterministic `codex_review` activity implementation.

use krakozhia_protocol::audit::ReviewStep;
use krakozhia_protocol::temporal::{CodexReviewInput, StepOutcome};
use krakozhia_review_graph::{build_audit_prompt, review_audit_output_schema_json};
use temporalio_sdk::activities::ActivityError;

use super::WorkerState;
use crate::config::ReviewerKind;
use crate::progress::ActivityRuntime;
use crate::runner::{JobSetup, finish_step_execution, prepare_cli_job, run_codex_cli_job};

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
            preloaded_manifest: None,
        },
    )
    .await?;

    let prompt = build_audit_prompt(&job.prompt_input(input.mode, input.base_revision));
    let exec = run_codex_cli_job(state, &job, prompt).await;
    finish_step_execution(state, job, exec, &input.audit_id).await
}
