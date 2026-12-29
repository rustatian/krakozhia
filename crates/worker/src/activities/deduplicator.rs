//! Deterministic Stage 2 `deduplicate_findings` activity implementation.

use std::collections::{BTreeSet, HashSet};

use krakozhia_protocol::audit::{DeduplicatorOutput, ReviewStep, flatten_duplicate_clusters};
use krakozhia_protocol::temporal::{DeduplicateInput, DeduplicateOutcome};
use temporalio_sdk::activities::ActivityError;

use super::WorkerState;
use crate::cli::decode_structured_json;
use crate::progress::ActivityRuntime;
use crate::review::{build_deduplicator_prompt, deduplicator_output_schema_json};
use crate::runner::{
    CliJobHandle, CliRunOutcome, ExecutionTimes, ExtraJobFile, JobSetup, prepare_cli_job,
};

const DEFAULT_DEDUP_MAX_ATTEMPTS: u32 = 2;

/// Groups duplicate raw findings sharing one root cause and drops unrecoverable broken anchors.
pub async fn run_deduplicate_findings<R: ActivityRuntime>(
    state: &WorkerState,
    rt: R,
    input: DeduplicateInput,
) -> Result<DeduplicateOutcome, ActivityError> {
    if input.findings.len() < 2 {
        return Ok(DeduplicateOutcome::Skipped {
            reason: "fewer than 2 findings to deduplicate".to_string(),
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
            step: ReviewStep::Deduplicator,
            node_key_override: None,
            initial_stage: "Deduplicating findings",
            schema_filename: "deduplicator_schema.json",
            schema_json: deduplicator_output_schema_json(),
            extra_file: Some(ExtraJobFile {
                filename: "RAW_FINDINGS.json".to_string(),
                bytes: raw_json,
            }),
            default_max_attempts: DEFAULT_DEDUP_MAX_ATTEMPTS,
            skill_filter: Some(&[]),
            use_delta_skill_scope: false,
        },
    )
    .await?;

    let raw_path = job.ws.job_dir.join("RAW_FINDINGS.json");
    let prompt = build_deduplicator_prompt(&job.prompt_input(), &raw_path, finding_count);
    let on_failed =
        |_job: &CliJobHandle<R>, error: String, times: ExecutionTimes| DeduplicateOutcome::Failed {
            error,
            started_at: Some(times.started_at),
            finished_at: Some(times.finished_at),
        };

    let (job, final_text, times) = match job.run_cli(state, prompt, on_failed).await? {
        CliRunOutcome::Succeeded {
            job,
            final_text,
            times,
        } => (*job, final_text, times),
        CliRunOutcome::Terminal(outcome) => return Ok(outcome),
    };

    let mut output = match decode_structured_json::<DeduplicatorOutput>(&final_text)
        .map_err(|e| format!("{e}: {final_text}"))
        .and_then(|out| validate_ids(&out, &valid_ids).map(|()| out))
    {
        Ok(out) => out,
        Err(err) => return job.finish_output_error(&err, times, on_failed).await,
    };
    let dismissed_ids: BTreeSet<i64> = output
        .broken_anchor_dismissals
        .iter()
        .map(|d| d.finding_id)
        .collect();
    output.clusters = flatten_duplicate_clusters(&output.clusters, &dismissed_ids, None);

    job.reporter.push_now("Returning deduplication").await;
    job.cleanup().await;
    Ok(DeduplicateOutcome::Succeeded {
        output,
        started_at: Some(times.started_at),
        finished_at: Some(times.finished_at),
    })
}

fn validate_ids(dedup: &DeduplicatorOutput, valid_ids: &HashSet<i64>) -> Result<(), String> {
    for cluster in &dedup.clusters {
        if !valid_ids.contains(&cluster.canonical_finding_id) {
            return Err(format!(
                "deduplicator returned unknown canonical_finding_id {}",
                cluster.canonical_finding_id
            ));
        }
        for dup_id in &cluster.duplicate_ids {
            if !valid_ids.contains(dup_id) {
                return Err(format!(
                    "deduplicator returned unknown duplicate_id {dup_id}"
                ));
            }
        }
    }
    for dismissal in &dedup.broken_anchor_dismissals {
        if !valid_ids.contains(&dismissal.finding_id) {
            return Err(format!(
                "deduplicator returned unknown dismissal finding_id {}",
                dismissal.finding_id
            ));
        }
    }
    Ok(())
}
