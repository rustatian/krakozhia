//! Focused `codex` and `agy` CLI job runners with lifecycle cleanup and auth sync-back.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use chrono::{DateTime, Utc};
use krakozhia_artifacts::{ArtifactKey, remove_read_only_file, write_file_atomic};
use krakozhia_protocol::audit::{ReviewAuditMode, ReviewStep};
use krakozhia_protocol::secrets::redact_error;
use krakozhia_protocol::temporal::{
    AuditManifest, AuditManifestSkill, ERR_TYPE_INVALID_INPUT, ERR_TYPE_RATE_LIMITED, PromptArchive,
};
use krakozhia_review_graph::AuditPromptInput;
use temporalio_sdk::ApplicationFailure;
use temporalio_sdk::activities::ActivityError;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::activities::WorkerState;
use crate::cli::{
    ReviewerCliResult, ReviewerRunOptions, RunnerError, classify_cli_failure_hints,
    ensure_codex_effort_profile_async, run_reviewer_cli,
};
use crate::config::ReviewerKind;
use crate::isolate::{IsolatedReviewerHome, prepare_isolated_reviewer_env_async};
use crate::progress::{ActivityRuntime, ProgressReporter};
use crate::workspace::{JobWorkspace, prepare_job_workspace};

/// Minimum remaining deadline required before retrying with a fresh session (2 minutes).
pub const FRESH_FALLBACK_MIN_HEADROOM: Duration = Duration::from_secs(120);
/// Maximum length for redacted failure messages returned to Temporal and PostgreSQL.
pub const ERROR_EXCERPT_CHARS: usize = 800;

/// Setup parameters for one `codex` or `agy` CLI job.
pub struct JobSetup<'a> {
    /// Owning review identifier.
    pub review_id: &'a str,
    /// Owning audit identifier.
    pub audit_id: &'a str,
    /// Deterministic workflow step.
    pub step: ReviewStep,
    /// RustFS key for `AuditManifest`.
    pub manifest_key: &'a str,
    /// Audit mode (full or delta).
    pub mode: ReviewAuditMode,
    /// Base revision number for delta audits.
    pub base_revision: i32,
    /// Optional prior CLI session ID to resume.
    pub prior_session_id: &'a str,
    /// Initial progress stage description.
    pub initial_stage: &'a str,
    /// Schema filename written inside `job_dir`.
    pub schema_filename: &'a str,
    /// Strict JSON schema text.
    pub schema_json: &'a str,
    /// Optional extra file `(filename, bytes)` staged in `job_dir`.
    pub extra_file: Option<(String, Vec<u8>)>,
    /// Default max attempts when the retry policy omits `maximum_attempts`.
    pub default_max_attempts: u32,
    /// Optional subset of manifest skills to stage (empty list stages none; `None` stages all).
    pub skill_filter: Option<Vec<String>>,
    /// Optional manifest already downloaded by the caller (avoids double RustFS fetch).
    pub preloaded_manifest: Option<AuditManifest>,
}

/// Prepared job resources with one deterministic cleanup method.
pub struct CliJobHandle<R: ActivityRuntime> {
    /// Reviewer backend (`codex` or `agy`).
    pub kind: ReviewerKind,
    /// Deterministic step.
    pub step: ReviewStep,
    /// Resolved CLI binary path.
    pub bin: PathBuf,
    /// 1-based activity attempt number.
    pub attempt: u32,
    /// Effective max attempts for failure classification.
    pub max_attempts: u32,
    /// Random attempt token for RustFS object keys.
    pub token: String,
    /// Loaded immutable audit manifest.
    pub manifest: AuditManifest,
    /// Leased workspace directory and injected context items.
    pub ws: JobWorkspace,
    /// Isolated HOME and credential copy for this subprocess.
    pub iso_home: IsolatedReviewerHome,
    /// Effective session ID to resume (heartbeat overrides prior session).
    pub resume_session: String,
    /// Written schema file path.
    pub schema_path: PathBuf,
    /// Output JSON file path inside `job_dir`.
    pub out_file: PathBuf,
    /// Activity start timestamp.
    pub started_at: DateTime<Utc>,
    /// Active progress reporter and heartbeat loop.
    pub reporter: ProgressReporter<R>,
    /// Runtime handle.
    pub rt: R,
}

impl<R: ActivityRuntime> CliJobHandle<R> {
    /// Releases workspace leases, deletes temp dirs, evicts excess cache entries, and stops heartbeats.
    pub async fn cleanup(self, state: &WorkerState) {
        self.ws.cleanup_and_evict(&state.cache).await;
        self.reporter.close().await;
    }

    /// Builds canonical prompt metadata paths referencing this job's materialized workspace.
    pub fn prompt_input(&self, mode: ReviewAuditMode, base_revision: i32) -> AuditPromptInput {
        let snap = self.ws.snapshot_dir.display().to_string();
        AuditPromptInput {
            review_id: self.manifest.review_id.clone(),
            title: self.manifest.title.clone(),
            project: self.manifest.project.clone(),
            repo_full_name: self.manifest.repo_full_name.clone(),
            branch: self.manifest.branch.clone(),
            base_ref: self.manifest.base_ref.clone(),
            base_sha: self.manifest.base_sha.clone(),
            revision: self.manifest.revision,
            base_revision: if mode == ReviewAuditMode::Delta {
                base_revision
            } else {
                0
            },
            snapshot_dir: snap.clone(),
            review_json_path: self.ws.review_json_path.display().to_string(),
            base_snapshot_dir: self
                .ws
                .base_snapshot_dir
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
            bundle_count_label: if self.manifest.bundle_count > 0 {
                self.manifest.bundle_count.to_string()
            } else {
                String::new()
            },
            bundles_md_path: if self.manifest.bundle_count > 0 {
                format!("{}/BUNDLES.md", snap.trim_end_matches('/'))
            } else {
                String::new()
            },
            design_doc_path: self
                .ws
                .design_doc_path
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
            impact_md_path: if self.manifest.has_impact_md {
                format!("{snap}/IMPACT.md")
            } else {
                String::new()
            },
            prior_triage_path: self
                .ws
                .prior_triage_path
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
            krakozhia_skill_path: self.ws.krakozhia_skill_path.display().to_string(),
            host_skill_count_label: (self.ws.skill_dirs.len() + 1).to_string(),
            host_skills_path: self.ws.host_skills_path.display().to_string(),
            skill_dirs: self
                .ws
                .skill_dirs
                .iter()
                .map(|p| p.display().to_string())
                .collect(),
        }
    }
}

/// Completed or failed CLI execution result with timestamps.
pub struct CliJobExecution {
    /// Result of the CLI subprocess (after optional fresh-session fallback).
    pub result: Result<ReviewerCliResult, RunnerError>,
    /// Latest captured CLI session ID.
    pub session_id: String,
    /// Activity start timestamp.
    pub started_at: DateTime<Utc>,
    /// Activity finish timestamp.
    pub finished_at: DateTime<Utc>,
}

/// Action chosen after classifying a CLI or decode failure.
pub enum FailureAction {
    /// Retry via Temporal backoff.
    Retryable(String),
    /// Retry via Temporal with explicit rate-limit delay.
    RateLimited {
        /// Redacted error message.
        error: String,
        /// Server-requested retry delay.
        delay: Duration,
    },
    /// Stop retrying and return a terminal outcome preserving prompt key and session ID.
    Terminal(String),
}

/// Outcome returned by `resolve_cli_result`.
pub enum ResolvedCliFailure {
    /// Subprocess was cancelled.
    Cancelled,
    /// Terminal redacted error preserving session ID and timestamps.
    Terminal(String),
    /// Retryable or rate-limited Temporal `ActivityError`.
    Retryable(ActivityError),
}

/// Downloads and validates an immutable `AuditManifest` from RustFS.
pub async fn load_audit_manifest(
    state: &WorkerState,
    raw_key: &str,
) -> Result<AuditManifest, ActivityError> {
    let manifest_key =
        ArtifactKey::parse(raw_key).map_err(|err| non_retryable_invalid(err.to_string()))?;
    state
        .artifacts
        .get_json(&manifest_key)
        .await
        .map_err(|err| {
            ActivityError::from(std::io::Error::other(format!(
                "load manifest {manifest_key}: {err}"
            )))
        })
}

/// Sets up progress reporting, manifest loading, workspace caching, isolated HOME, and schema files.
pub async fn prepare_cli_job<R: ActivityRuntime>(
    state: &WorkerState,
    rt: R,
    kind: ReviewerKind,
    setup: JobSetup<'_>,
) -> Result<CliJobHandle<R>, ActivityError> {
    let bin = state.resolved_bins.get(&kind).cloned().ok_or_else(|| {
        non_retryable_invalid(format!(
            "{} reviewer is not configured on this worker",
            kind.as_str()
        ))
    })?;
    let started_at = Utc::now();
    let attempt = rt.attempt();
    let max_attempts = rt.max_attempts(setup.default_max_attempts);
    let hb_session = rt.last_heartbeat_session_id();
    let resume_session = if !hb_session.is_empty() {
        hb_session
    } else {
        setup.prior_session_id.trim().to_string()
    };

    let reporter = ProgressReporter::start(
        rt.clone(),
        state.progress_client.clone(),
        setup.review_id.to_string(),
        setup.audit_id.to_string(),
        setup.step,
        resume_session.clone(),
        setup.initial_stage,
    )
    .await;

    let manifest = match setup.preloaded_manifest {
        Some(m) => m,
        None => match load_audit_manifest(state, setup.manifest_key).await {
            Ok(m) => m,
            Err(err) => {
                reporter.close().await;
                return Err(err);
            }
        },
    };

    let skills = select_skills(&manifest.skills, setup.step, setup.skill_filter.as_deref());
    let ws = match prepare_job_workspace(
        &state.config.work_root,
        &state.cache,
        &state.artifacts,
        &manifest,
        setup.step.node_key(),
        &skills,
    )
    .await
    {
        Ok(ws) => ws,
        Err(err) => {
            reporter.close().await;
            return Err(ActivityError::from(std::io::Error::other(format!(
                "prepare workspace: {err}"
            ))));
        }
    };

    let iso_home =
        match prepare_isolated_reviewer_env_async(state.config.work_root.clone(), None, kind).await
        {
            Ok(home) => home,
            Err(err) => {
                ws.cleanup_and_evict(&state.cache).await;
                reporter.close().await;
                return Err(ActivityError::from(std::io::Error::other(format!(
                    "prepare isolated home: {err}"
                ))));
            }
        };

    let schema_path = ws.job_dir.join(setup.schema_filename);
    let schema_bytes = setup.schema_json.as_bytes().to_vec();
    let schema_target = schema_path.clone();
    let extra_file = setup.extra_file;
    let job_dir = ws.job_dir.clone();
    if let Err(err) = tokio::task::spawn_blocking(move || -> Result<(), String> {
        write_file_atomic(&schema_target, &schema_bytes, 0o600, true).map_err(|e| e.to_string())?;
        if let Some((name, bytes)) = extra_file {
            write_file_atomic(&job_dir.join(name), &bytes, 0o600, true)
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())
    .and_then(|r| r)
    {
        ws.cleanup_and_evict(&state.cache).await;
        reporter.close().await;
        return Err(ActivityError::from(std::io::Error::other(err)));
    }

    let out_file = ws.job_dir.join("output.json");
    Ok(CliJobHandle {
        kind,
        step: setup.step,
        bin,
        attempt,
        max_attempts,
        token: Uuid::new_v4().simple().to_string(),
        manifest,
        ws,
        iso_home,
        resume_session,
        schema_path,
        out_file,
        started_at,
        reporter,
        rt,
    })
}

/// Uploads the prompt archive, pushes progress immediately, and runs `codex` with profile setup.
pub async fn run_codex_cli_job<R: ActivityRuntime>(
    state: &WorkerState,
    job: &CliJobHandle<R>,
    prompt: String,
) -> CliJobExecution {
    let mut codex_profile = String::new();
    if let Some(codex_dir) = job.iso_home.codex_home.as_deref()
        && let Ok(Some(profile)) = ensure_codex_effort_profile_async(
            codex_dir.to_path_buf(),
            job.step.reasoning_effort().to_string(),
        )
        .await
    {
        codex_profile = profile;
    }
    let opts = ReviewerRunOptions {
        reviewer: ReviewerKind::Codex,
        binary: job.bin.clone(),
        agy_mode: state.config.agy_mode.clone(),
        model: job.step.model().to_string(),
        enable_subagents: true,
        codex_profile,
        prompt,
        work_dir: job.ws.work_dir.clone(),
        ref_dir: job.ws.snapshot_dir.clone(),
        skill_dirs: job.ws.skill_dirs.clone(),
        schema_path: Some(job.schema_path.clone()),
        out_file: Some(job.out_file.clone()),
        resume_session_id: job.resume_session.clone(),
        env: job.iso_home.env.clone(),
        agy_sandbox_flag: None,
    };
    run_cli_with_archive_and_fallback(state, job, opts).await
}

/// Uploads the prompt archive, pushes progress immediately, and runs `agy`.
pub async fn run_agy_cli_job<R: ActivityRuntime>(
    state: &WorkerState,
    job: &CliJobHandle<R>,
    prompt: String,
) -> CliJobExecution {
    let opts = ReviewerRunOptions {
        reviewer: ReviewerKind::Agy,
        binary: job.bin.clone(),
        agy_mode: state.config.agy_mode.clone(),
        model: job.step.model().to_string(),
        enable_subagents: false,
        codex_profile: String::new(),
        prompt,
        work_dir: job.ws.work_dir.clone(),
        ref_dir: job.ws.snapshot_dir.clone(),
        skill_dirs: job.ws.skill_dirs.clone(),
        schema_path: Some(job.schema_path.clone()),
        out_file: Some(job.out_file.clone()),
        resume_session_id: job.resume_session.clone(),
        env: job.iso_home.env.clone(),
        agy_sandbox_flag: state
            .config
            .agy_allow_auto_agent_mode_without_sandbox
            .clone(),
    };
    run_cli_with_archive_and_fallback(state, job, opts).await
}

async fn run_cli_with_archive_and_fallback<R: ActivityRuntime>(
    state: &WorkerState,
    job: &CliJobHandle<R>,
    mut opts: ReviewerRunOptions,
) -> CliJobExecution {
    let prompt_key = archive_prompt(state, job, opts.prompt.clone()).await;
    if !prompt_key.is_empty() {
        tracing::debug!(
            audit_id = %job.manifest.audit_id,
            step = job.step.node_key(),
            prompt_key = %prompt_key,
            "archived prompt in RustFS"
        );
    }

    let (run_cancel, bridge) = spawn_cancel_bridge(&job.rt);
    let mut run_res = run_reviewer_cli(&opts, &run_cancel, |sid, stage| {
        job.reporter.note_progress(sid, stage);
    })
    .await;

    let mut session_id = extract_session_id(&run_res, &job.resume_session);

    if let Err(RunnerError::Exit { message, result }) = &run_res
        && !job.resume_session.is_empty()
        && !job.rt.is_cancelled()
        && classify_cli_failure_hints(message, &result.stderr).can_fallback_to_fresh_session()
        && has_fresh_fallback_headroom(job.rt.deadline())
    {
        let out_rm = job.out_file.clone();
        let _ = tokio::task::spawn_blocking(move || remove_read_only_file(&out_rm)).await;
        job.reporter
            .reset_session("Previous session unavailable; starting fresh session")
            .await;
        if let Err(err) = job.iso_home.sync_back_auth_async().await {
            tracing::warn!(reviewer = job.kind.as_str(), error = %err, "auth sync-back before fallback failed");
        }
        opts.resume_session_id.clear();
        run_res = run_reviewer_cli(&opts, &run_cancel, |sid, stage| {
            job.reporter.note_progress(sid, stage);
        })
        .await;
        session_id = extract_session_id(&run_res, &session_id);
    }

    bridge.abort();
    if let Err(err) = job.iso_home.sync_back_auth_async().await {
        tracing::warn!(reviewer = job.kind.as_str(), error = %err, "auth sync-back failed");
    }

    CliJobExecution {
        result: run_res,
        session_id,
        started_at: job.started_at,
        finished_at: Utc::now(),
    }
}

/// Classifies an LLM output decode or validation error without scanning model text for CLI markers.
pub fn classify_output_failure(attempt: u32, max_attempts: u32, err: &str) -> FailureAction {
    let error = redact_error(err, ERROR_EXCERPT_CHARS);
    if attempt >= max_attempts {
        FailureAction::Terminal(error)
    } else {
        FailureAction::Retryable(error)
    }
}

/// Maps a CLI subprocess result into either stdout output or a classified failure action.
pub fn resolve_cli_result(
    attempt: u32,
    max_attempts: u32,
    exec_result: Result<ReviewerCliResult, RunnerError>,
) -> Result<ReviewerCliResult, ResolvedCliFailure> {
    match exec_result {
        Ok(res) => Ok(res),
        Err(RunnerError::Cancelled) => Err(ResolvedCliFailure::Cancelled),
        Err(RunnerError::Exit { message, result }) => {
            match classify_attempt_failure(attempt, max_attempts, &message, &result.stderr) {
                FailureAction::Terminal(error) => Err(ResolvedCliFailure::Terminal(error)),
                other => Err(ResolvedCliFailure::Retryable(failure_to_activity_error(
                    other,
                ))),
            }
        }
        Err(err) => match classify_attempt_failure(attempt, max_attempts, &err.to_string(), "") {
            FailureAction::Terminal(error) => Err(ResolvedCliFailure::Terminal(error)),
            other => Err(ResolvedCliFailure::Retryable(failure_to_activity_error(
                other,
            ))),
        },
    }
}

/// Verifies reviewer findings against the snapshot on disk, uploads output JSON, and cleans up.
pub async fn finish_step_execution<R: ActivityRuntime>(
    state: &WorkerState,
    job: CliJobHandle<R>,
    exec: CliJobExecution,
    audit_id: &str,
) -> Result<krakozhia_protocol::temporal::StepOutcome, ActivityError> {
    use krakozhia_protocol::temporal::{StepFindingsOutput, StepOutcome};

    let step = job.step;
    let cli_res = match resolve_cli_result(job.attempt, job.max_attempts, exec.result) {
        Ok(res) => res,
        Err(ResolvedCliFailure::Cancelled) => {
            job.cleanup(state).await;
            return Err(ActivityError::cancelled());
        }
        Err(ResolvedCliFailure::Terminal(error)) => {
            job.cleanup(state).await;
            return Ok(StepOutcome::Failed {
                step,
                error,
                session_id: exec.session_id,
                started_at: Some(exec.started_at),
                finished_at: Some(exec.finished_at),
            });
        }
        Err(ResolvedCliFailure::Retryable(err)) => {
            job.cleanup(state).await;
            return Err(err);
        }
    };

    let (summary_md, findings) =
        match verify_findings_on_disk(&cli_res.final_text, &job.ws.snapshot_dir) {
            Ok(out) => out,
            Err(err) => {
                let action = classify_output_failure(job.attempt, job.max_attempts, &err);
                job.cleanup(state).await;
                return match action {
                    FailureAction::Terminal(error) => Ok(StepOutcome::Failed {
                        step,
                        error,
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
    if let Err(err) = state.artifacts.put_json(&output_key, &payload).await {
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
        session_id: exec.session_id,
        started_at: Some(exec.started_at),
        finished_at: Some(exec.finished_at),
    })
}

/// Classifies a CLI failure into retryable, rate-limited, or terminal failure action.
pub fn classify_attempt_failure(
    attempt: u32,
    max_attempts: u32,
    message: &str,
    stderr: &str,
) -> FailureAction {
    let hints = classify_cli_failure_hints(message, stderr);
    let detail = if stderr.is_empty() {
        message.to_string()
    } else {
        format!("{message}: {stderr}")
    };
    let error = redact_error(&detail, ERROR_EXCERPT_CHARS);
    if hints.auth_expired || hints.invalid_input || attempt >= max_attempts {
        return FailureAction::Terminal(error);
    }
    if let Some(delay) = hints.rate_limit_delay {
        return FailureAction::RateLimited { error, delay };
    }
    FailureAction::Retryable(error)
}

/// Converts a retryable or rate-limited failure into a Temporal `ActivityError`.
pub fn failure_to_activity_error(action: FailureAction) -> ActivityError {
    match action {
        FailureAction::RateLimited { error, delay } => ActivityError::application(
            ApplicationFailure::builder(std::io::Error::other(error))
                .type_name(ERR_TYPE_RATE_LIMITED.to_string())
                .next_retry_delay(delay)
                .build(),
        ),
        FailureAction::Retryable(error) | FailureAction::Terminal(error) => {
            ActivityError::from(std::io::Error::other(error))
        }
    }
}

/// Returns true when the remaining activity deadline exceeds 120 seconds (or no deadline is set).
pub fn has_fresh_fallback_headroom(deadline: Option<SystemTime>) -> bool {
    let Some(deadline) = deadline else {
        return true;
    };
    deadline
        .duration_since(SystemTime::now())
        .is_ok_and(|rem| rem > FRESH_FALLBACK_MIN_HEADROOM)
}

/// Builds a non-retryable `InvalidInput` Temporal activity error.
pub fn non_retryable_invalid(message: String) -> ActivityError {
    ActivityError::application(
        ApplicationFailure::builder(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            message,
        ))
        .type_name(ERR_TYPE_INVALID_INPUT.to_string())
        .non_retryable(true)
        .build(),
    )
}

/// Extracts and verifies raw reviewer findings against the snapshot on disk.
pub fn verify_findings_on_disk(
    raw_text: &str,
    snapshot_dir: &Path,
) -> Result<(String, Vec<krakozhia_protocol::temporal::VerifiedFinding>), String> {
    #[derive(serde::Deserialize)]
    struct RawReviewOutput {
        #[serde(default)]
        summary_md: String,
        #[serde(default)]
        findings: Vec<krakozhia_protocol::finding::RawFindingInput>,
    }
    let parsed: RawReviewOutput =
        crate::cli::decode_structured_json(raw_text).map_err(|e| format!("{e}: {raw_text}"))?;
    let verified = parsed
        .findings
        .iter()
        .map(|f| krakozhia_review_graph::verify_and_normalize_finding_on_disk(f, snapshot_dir))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|err| err.message)?;
    Ok((parsed.summary_md.trim().to_string(), verified))
}

async fn archive_prompt<R: ActivityRuntime>(
    state: &WorkerState,
    job: &CliJobHandle<R>,
    prompt_md: String,
) -> String {
    let Ok(key) = ArtifactKey::prompt_archive(
        &job.manifest.audit_id,
        job.step.node_key(),
        job.attempt,
        &job.token,
    ) else {
        return String::new();
    };
    let archive = PromptArchive {
        prompt_md,
        injected_context: job.ws.injected_context.clone(),
    };
    match state.artifacts.put_json_zst(&key, archive).await {
        Ok(()) => key.to_string(),
        Err(err) => {
            tracing::warn!(
                audit_id = %job.manifest.audit_id,
                step = job.step.node_key(),
                error = %err,
                "failed to upload prompt archive"
            );
            String::new()
        }
    }
}

fn select_skills(
    skills: &[AuditManifestSkill],
    step: ReviewStep,
    explicit_assigned: Option<&[String]>,
) -> Vec<AuditManifestSkill> {
    if let Some(assigned) = explicit_assigned
        && !assigned.is_empty()
    {
        return skills
            .iter()
            .filter(|sk| {
                assigned
                    .iter()
                    .any(|name| name.trim().eq_ignore_ascii_case(sk.name.trim()))
            })
            .cloned()
            .collect();
    }
    let Some(lens) = step.lens() else {
        return skills.to_vec();
    };
    let slug = lens.as_str();
    skills
        .iter()
        .filter(|sk| {
            sk.lenses.is_empty()
                || sk
                    .lenses
                    .iter()
                    .any(|item| item.trim().eq_ignore_ascii_case(slug))
        })
        .cloned()
        .collect()
}

fn extract_session_id(run_res: &Result<ReviewerCliResult, RunnerError>, fallback: &str) -> String {
    match run_res {
        Ok(res) if !res.session_id.is_empty() => res.session_id.clone(),
        Err(RunnerError::Exit { result, .. }) if !result.session_id.is_empty() => {
            result.session_id.clone()
        }
        _ => fallback.to_string(),
    }
}

fn spawn_cancel_bridge<R: ActivityRuntime>(rt: &R) -> (CancellationToken, JoinHandle<()>) {
    let run_cancel = CancellationToken::new();
    let bridged = run_cancel.clone();
    let rt_clone = rt.clone();
    let handle = tokio::spawn(async move {
        rt_clone.cancelled().await;
        bridged.cancel();
    });
    (run_cancel, handle)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_output_failure_ignores_auth_and_rate_limit_markers_in_model_text() {
        let noisy = "invalid json: model quoted 401 unauthorized and rate limit in diff";
        assert!(matches!(
            classify_output_failure(1, 3, noisy),
            FailureAction::Retryable(_)
        ));
        assert!(matches!(
            classify_output_failure(3, 3, noisy),
            FailureAction::Terminal(_)
        ));
    }
}
