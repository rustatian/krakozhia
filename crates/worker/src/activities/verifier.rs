//! Deterministic Stage 3 adversarial `verify_findings` batch activity implementation.

use std::collections::HashSet;

use chrono::Utc;
use krakozhia_protocol::audit::{ReviewStep, VerifierBatchOutput};
use krakozhia_protocol::temporal::{VerifyBatchInput, VerifyBatchOutcome};
use temporalio_sdk::activities::ActivityError;

use super::WorkerState;
use crate::cli::decode_structured_json;
use crate::progress::ActivityRuntime;
use crate::review::{build_verifier_prompt, verifier_batch_output_schema_json};
use crate::runner::{
    CliJobHandle, CliRunOutcome, ExecutionTimes, ExtraJobFile, JobSetup, prepare_cli_job,
};

const DEFAULT_VERIFIER_MAX_ATTEMPTS: u32 = 2;

/// Runs one adversarial verifier worker batch against `repo/` and returns per-finding verdicts.
pub async fn run_verify_findings<R: ActivityRuntime>(
    state: &WorkerState,
    rt: R,
    input: VerifyBatchInput,
) -> Result<VerifyBatchOutcome, ActivityError> {
    if input.findings.is_empty() {
        let now = Utc::now();
        return Ok(VerifyBatchOutcome::Succeeded {
            batch_index: input.batch_index,
            output: VerifierBatchOutput {
                summary_md: "Empty verification batch".to_string(),
                verdicts: Vec::new(),
            },
            started_at: Some(now),
            finished_at: Some(now),
        });
    }

    let valid_ids: HashSet<i64> = input.findings.iter().map(|f| f.id).collect();
    let finding_count = input.findings.len();
    let batch_json = serde_json::to_vec_pretty(&input.findings)
        .map_err(|err| ActivityError::from(std::io::Error::other(err.to_string())))?;
    let batch_node_key = format!("verifier-{}", input.batch_index);
    let initial_stage = format!("Verifying batch #{}", input.batch_index);

    let job = prepare_cli_job(
        state,
        rt,
        JobSetup {
            ctx: &input.ctx,
            step: ReviewStep::Verifier,
            node_key_override: Some(&batch_node_key),
            initial_stage: &initial_stage,
            schema_filename: "verifier_schema.json",
            schema_json: verifier_batch_output_schema_json(),
            extra_file: Some(ExtraJobFile {
                filename: "VERIFY_BATCH.json".to_string(),
                bytes: batch_json,
            }),
            default_max_attempts: DEFAULT_VERIFIER_MAX_ATTEMPTS,
            skill_filter: None,
            use_delta_skill_scope: false,
        },
    )
    .await?;

    let batch_path = job.ws.job_dir.join("VERIFY_BATCH.json");
    let prompt = build_verifier_prompt(
        &job.prompt_input(),
        &batch_path,
        input.batch_index,
        finding_count,
    );
    let batch_index = input.batch_index;
    let on_failed =
        |_job: &CliJobHandle<R>, error: String, times: ExecutionTimes| VerifyBatchOutcome::Failed {
            batch_index,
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

    let output = match decode_structured_json::<VerifierBatchOutput>(&final_text)
        .map_err(|e| format!("{e}: {final_text}"))
        .and_then(|out| validate_verdicts(&out, &valid_ids).map(|()| out))
    {
        Ok(out) => out,
        Err(err) => return job.finish_output_error(&err, times, on_failed).await,
    };

    job.reporter
        .push_now("Returning verification verdicts")
        .await;
    job.cleanup().await;
    Ok(VerifyBatchOutcome::Succeeded {
        batch_index,
        output,
        started_at: Some(times.started_at),
        finished_at: Some(times.finished_at),
    })
}

fn validate_verdicts(out: &VerifierBatchOutput, valid_ids: &HashSet<i64>) -> Result<(), String> {
    let mut seen = HashSet::with_capacity(out.verdicts.len());
    for verdict in &out.verdicts {
        if !valid_ids.contains(&verdict.finding_id) {
            return Err(format!(
                "verifier returned unknown finding_id {}",
                verdict.finding_id
            ));
        }
        if !seen.insert(verdict.finding_id) {
            return Err(format!(
                "verifier returned duplicate verdict for finding_id {}",
                verdict.finding_id
            ));
        }
    }
    if seen.len() != valid_ids.len() {
        let mut missing: Vec<i64> = valid_ids.difference(&seen).copied().collect();
        missing.sort_unstable();
        return Err(format!(
            "verifier omitted verdicts for finding_id(s): {missing:?}"
        ));
    }
    Ok(())
}
