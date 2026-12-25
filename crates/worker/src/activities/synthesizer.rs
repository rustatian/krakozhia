//! Deterministic Stage 2 `synthesize_findings` activity implementation.

use std::collections::{BTreeSet, HashSet};

use krakozhia_protocol::audit::{ReviewStep, SynthesizerOutput, flatten_duplicate_clusters};
use krakozhia_protocol::temporal::{SynthesisOutcome, SynthesizeInput};
use temporalio_sdk::activities::ActivityError;

use super::WorkerState;
use crate::cli::decode_structured_json;
use crate::progress::ActivityRuntime;
use crate::review::{build_synthesizer_prompt, synthesizer_output_schema_json};
use crate::runner::{
    ExtraJobFile, FailureAction, JobSetup, ResolvedJobCli, classify_output_failure,
    failure_to_activity_error, prepare_cli_job, resolve_job_cli, run_reviewer_cli_job,
};

const DEFAULT_SYNTH_MAX_ATTEMPTS: u32 = 2;

/// Runs the synthesizer over workflow-supplied findings, flattens duplicate edges, and returns inline output.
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
        JobSetup {
            ctx: &input.ctx,
            step: ReviewStep::Synthesizer,
            prior_session_id: "",
            initial_stage: "Synthesizing findings",
            schema_filename: "synthesizer_schema.json",
            schema_json: synthesizer_output_schema_json(),
            extra_file: Some(ExtraJobFile {
                filename: "RAW_FINDINGS.json".to_string(),
                bytes: raw_json,
            }),
            default_max_attempts: DEFAULT_SYNTH_MAX_ATTEMPTS,
            skill_filter: None,
        },
    )
    .await?;

    let raw_path = job.ws.job_dir.join("RAW_FINDINGS.json");
    let prompt = build_synthesizer_prompt(&job.prompt_input(), &raw_path, finding_count);
    let exec = run_reviewer_cli_job(state, &job, prompt).await;

    let (job, cli_res, meta) =
        match resolve_job_cli(job, exec, |_job, error, meta| SynthesisOutcome::Failed {
            error,
            session_id: meta.session_id,
            started_at: Some(meta.started_at),
            finished_at: Some(meta.finished_at),
        })
        .await?
        {
            ResolvedJobCli::Succeeded { job, cli_res, meta } => (job, cli_res, meta),
            ResolvedJobCli::Terminal(outcome) => return Ok(outcome),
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
                        session_id: meta.session_id,
                        started_at: Some(meta.started_at),
                        finished_at: Some(meta.finished_at),
                    }),
                    other => Err(failure_to_activity_error(other)),
                };
            }
        };
    let dismissed_ids: BTreeSet<i64> = output.dismissals.iter().map(|d| d.finding_id).collect();
    output.clusters = flatten_duplicate_clusters(&output.clusters, &dismissed_ids, None);

    job.reporter.push_now("Returning synthesis").await;
    job.cleanup().await;
    Ok(SynthesisOutcome::Succeeded {
        output,
        session_id: meta.session_id,
        started_at: Some(meta.started_at),
        finished_at: Some(meta.finished_at),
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
