//! Deterministic Stage 2 `synthesize_findings` activity implementation.

use std::collections::HashSet;

use krakozhia_protocol::audit::{ReviewStep, SynthesizerOutput};
use krakozhia_protocol::temporal::{SynthesisOutcome, SynthesizeInput};
use krakozhia_review_graph::{
    build_synthesizer_prompt, flatten_duplicate_edges, synthesizer_output_schema_json,
};
use temporalio_sdk::activities::ActivityError;

use super::WorkerState;
use crate::cli::decode_structured_json;
use crate::config::ReviewerKind;
use crate::progress::ActivityRuntime;
use crate::runner::{
    FailureAction, JobSetup, ResolvedCliFailure, classify_output_failure,
    failure_to_activity_error, prepare_cli_job, resolve_cli_result, run_agy_cli_job,
};

const DEFAULT_SYNTH_MAX_ATTEMPTS: u32 = 2;

/// Runs `agy` over workflow-supplied findings, flattens duplicate edges, and returns inline output.
pub async fn run_synthesize_findings<R: ActivityRuntime>(
    state: &WorkerState,
    rt: R,
    input: SynthesizeInput,
) -> Result<SynthesisOutcome, ActivityError> {
    if input.findings.is_empty() {
        return Ok(SynthesisOutcome::Skipped {
            reason: "no findings to synthesize".to_string(),
        });
    }

    let valid_ids: HashSet<i64> = input.findings.iter().map(|f| f.id).collect();
    let finding_count = input.findings.len();
    let raw_json = serde_json::to_vec_pretty(&input.findings)
        .map_err(|err| ActivityError::from(std::io::Error::other(err.to_string())))?;

    let job = prepare_cli_job(
        state,
        rt,
        ReviewerKind::Agy,
        JobSetup {
            ctx: &input.ctx,
            step: ReviewStep::Synthesizer,
            prior_session_id: "",
            initial_stage: "Synthesizing findings",
            schema_filename: "synthesizer_schema.json",
            schema_json: synthesizer_output_schema_json(),
            extra_file: Some(("RAW_FINDINGS.json".to_string(), raw_json)),
            default_max_attempts: DEFAULT_SYNTH_MAX_ATTEMPTS,
            skill_filter: None,
        },
    )
    .await?;

    let raw_path = job.ws.job_dir.join("RAW_FINDINGS.json");
    let prompt = build_synthesizer_prompt(&job.prompt_input(), &raw_path, finding_count);
    let exec = run_agy_cli_job(state, &job, prompt).await;

    let cli_res = match resolve_cli_result(job.attempt, job.max_attempts, exec.result) {
        Ok(res) => res,
        Err(ResolvedCliFailure::Cancelled) => {
            job.cleanup().await;
            return Err(ActivityError::cancelled());
        }
        Err(ResolvedCliFailure::Terminal(error)) => {
            job.cleanup().await;
            return Ok(SynthesisOutcome::Failed {
                error,
                session_id: exec.session_id,
                started_at: Some(exec.started_at),
                finished_at: Some(exec.finished_at),
            });
        }
        Err(ResolvedCliFailure::Retryable(err)) => {
            job.cleanup().await;
            return Err(err);
        }
    };

    let mut output: SynthesizerOutput =
        match decode_structured_json::<SynthesizerOutput>(&cli_res.final_text)
            .map_err(|e| format!("{e}: {}", cli_res.final_text))
            .and_then(|out| {
                validate_ids(&out, &valid_ids)?;
                Ok(out)
            }) {
            Ok(out) => out,
            Err(err) => {
                let action = classify_output_failure(job.attempt, job.max_attempts, &err);
                job.cleanup().await;
                return match action {
                    FailureAction::Terminal(error) => Ok(SynthesisOutcome::Failed {
                        error,
                        session_id: exec.session_id,
                        started_at: Some(exec.started_at),
                        finished_at: Some(exec.finished_at),
                    }),
                    other => Err(failure_to_activity_error(other)),
                };
            }
        };
    output.clusters = flatten_duplicate_edges(&output.clusters);

    job.reporter.push_now("Returning synthesis").await;
    job.cleanup().await;
    Ok(SynthesisOutcome::Succeeded {
        output,
        session_id: exec.session_id,
        started_at: Some(exec.started_at),
        finished_at: Some(exec.finished_at),
    })
}

fn validate_ids(synth: &SynthesizerOutput, valid_ids: &HashSet<i64>) -> Result<(), String> {
    for cluster in &synth.clusters {
        if !valid_ids.contains(&cluster.canonical_finding_id) {
            return Err(format!(
                "synthesizer returned unknown canonical_finding_id {}",
                cluster.canonical_finding_id
            ));
        }
        for dup_id in &cluster.duplicate_ids {
            if !valid_ids.contains(dup_id) {
                return Err(format!(
                    "synthesizer returned unknown duplicate_id {dup_id}"
                ));
            }
        }
    }
    for dismissal in &synth.dismissals {
        if !valid_ids.contains(&dismissal.finding_id) {
            return Err(format!(
                "synthesizer returned unknown dismissal finding_id {}",
                dismissal.finding_id
            ));
        }
    }
    Ok(())
}
