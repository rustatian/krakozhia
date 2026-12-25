//! Deterministic Stage 2 `synthesize_findings` activity implementation.

use std::collections::HashSet;

use chrono::Utc;
use futures::stream::{self, StreamExt as _, TryStreamExt as _};
use krakozhia_artifacts::ArtifactKey;
use krakozhia_protocol::audit::{ReviewStep, SynthesizerOutput};
use krakozhia_protocol::finding::{
    ReviewFinding, ReviewFindingHumanDecision, ReviewFindingTriageStatus,
};
use krakozhia_protocol::temporal::{StepFindingsOutput, SynthesisOutcome, SynthesizeInput};
use krakozhia_review_graph::{build_synthesizer_prompt, synthesizer_output_schema_json};
use temporalio_sdk::activities::ActivityError;

use super::WorkerState;
use crate::cli::{RunnerError, decode_structured_json};
use crate::config::ReviewerKind;
use crate::progress::ActivityRuntime;
use crate::runner::{
    FailureAction, JobSetup, classify_attempt_failure, failure_to_activity_error,
    non_retryable_invalid, prepare_cli_job, run_agy_cli_job,
};

const DEFAULT_SYNTH_MAX_ATTEMPTS: u32 = 2;
const MAX_CONCURRENT_STEP_FETCHES: usize = 8;

/// Merges step outputs (and optional existing retry findings), runs `agy`, and uploads synthesis JSON.
pub async fn run_synthesize_findings<R: ActivityRuntime>(
    state: &WorkerState,
    rt: R,
    input: SynthesizeInput,
) -> Result<SynthesisOutcome, ActivityError> {
    let mut findings: Vec<ReviewFinding> = Vec::new();
    if let Some(existing_key_raw) = input
        .existing_findings_key
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        let existing_key = ArtifactKey::parse(existing_key_raw)
            .map_err(|err| non_retryable_invalid(err.to_string()))?;
        let existing: Vec<ReviewFinding> =
            state
                .artifacts
                .get_json(&existing_key)
                .await
                .map_err(|err| {
                    ActivityError::from(std::io::Error::other(format!(
                        "load existing findings {existing_key}: {err}"
                    )))
                })?;
        findings.extend(existing);
    }

    let step_blobs = stream::iter(input.step_outputs.iter().cloned())
        .map(|step_ref| {
            let artifacts = state.artifacts.clone();
            async move {
                let key = ArtifactKey::parse(&step_ref.output_key)
                    .map_err(|err| non_retryable_invalid(err.to_string()))?;
                let parsed: StepFindingsOutput = artifacts.get_json(&key).await.map_err(|err| {
                    ActivityError::from(std::io::Error::other(format!(
                        "load step output {key}: {err}"
                    )))
                })?;
                Ok::<_, ActivityError>((step_ref.step, parsed))
            }
        })
        .buffered(MAX_CONCURRENT_STEP_FETCHES)
        .try_collect::<Vec<_>>()
        .await?;

    let now = Utc::now();
    let mut next_id = input.next_local_id.max(1);
    for (step, blob) in step_blobs {
        for vf in blob.findings {
            let id = next_id;
            next_id += 1;
            findings.push(ReviewFinding {
                id,
                audit_id: input.audit_id.clone(),
                review_id: input.review_id.clone(),
                revision: input.revision,
                reviewer: step.reviewer().to_string(),
                node_key: step.node_key().to_string(),
                found_by_nodes: vec![step.node_key().to_string()],
                anchor_verified: Some(vf.anchor_verified),
                duplicate_of_id: None,
                severity: vf.severity,
                likelihood: vf.likelihood,
                category: vf.category,
                file_path: vf.file_path,
                side: vf.side,
                start_line: vf.start_line,
                end_line: vf.end_line,
                code_snippet: vf.code_snippet,
                title: vf.title,
                body_md: vf.body_md,
                trigger_md: vf.trigger_md,
                suggested_fix_md: vf.suggested_fix_md,
                references: vf.references,
                triage_status: ReviewFindingTriageStatus::Pending,
                main_agent_note: String::new(),
                human_decision: ReviewFindingHumanDecision::Pending,
                fixed_in_revision: 0,
                created_at: now,
                updated_at: now,
            });
        }
    }

    if findings.is_empty() {
        return Ok(SynthesisOutcome::Skipped {
            reason: "no findings to synthesize".to_string(),
        });
    }

    let valid_ids: HashSet<i64> = findings.iter().map(|f| f.id).collect();
    let finding_count = findings.len();
    let raw_json = serde_json::to_vec_pretty(&findings)
        .map_err(|err| ActivityError::from(std::io::Error::other(err.to_string())))?;

    let job = prepare_cli_job(
        state,
        rt,
        ReviewerKind::Agy,
        JobSetup {
            review_id: &input.review_id,
            audit_id: &input.audit_id,
            step: ReviewStep::Synthesizer,
            manifest_key: &input.manifest_key,
            mode: input.mode,
            base_revision: input.base_revision,
            prior_session_id: "",
            initial_stage: "Synthesizing findings",
            schema_filename: "synthesizer_schema.json",
            schema_json: synthesizer_output_schema_json(),
            extra_file: Some(("RAW_FINDINGS.json".to_string(), raw_json)),
            default_max_attempts: DEFAULT_SYNTH_MAX_ATTEMPTS,
            skill_filter: None,
            host_home_override: None,
        },
    )
    .await?;

    let raw_path = job.ws.job_dir.join("RAW_FINDINGS.json");
    let prompt = build_synthesizer_prompt(
        &job.prompt_input(input.mode, input.base_revision),
        &raw_path,
        finding_count,
    );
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
            job.cleanup(state).await;
            return match action {
                FailureAction::Terminal(error) => Ok(SynthesisOutcome::Failed {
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
                FailureAction::Terminal(error) => Ok(SynthesisOutcome::Failed {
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

    let mut output: SynthesizerOutput =
        match decode_structured_json::<SynthesizerOutput>(&cli_res.final_text)
            .map_err(|e| format!("{e}: {}", cli_res.final_text))
            .and_then(|out| {
                validate_ids(&out, &valid_ids)?;
                Ok(out)
            }) {
            Ok(out) => out,
            Err(err) => {
                let action = classify_attempt_failure(job.attempt, job.max_attempts, &err, "");
                job.cleanup(state).await;
                return match action {
                    FailureAction::Terminal(error) => Ok(SynthesisOutcome::Failed {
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
    output.failed_message.clear();

    job.reporter.push_now("Uploading synthesis").await;
    let output_key = match ArtifactKey::audit_synthesis(&input.audit_id, &job.token) {
        Ok(k) => k,
        Err(err) => {
            job.cleanup(state).await;
            return Err(non_retryable_invalid(err.to_string()));
        }
    };
    let encoded = match serde_json::to_vec(&output) {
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
            "upload synthesis output: {err}"
        ))));
    }

    job.cleanup(state).await;
    Ok(SynthesisOutcome::Succeeded {
        output_key: output_key.to_string(),
        prompt_key: exec.prompt_key,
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
