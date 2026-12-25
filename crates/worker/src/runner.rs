//! Focused `codex` and `agy` CLI job runners with inline Temporal results and cleanup.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use chrono::{DateTime, Utc};
use krakozhia_artifacts::{remove_read_only_file, write_file_atomic};
use krakozhia_protocol::audit::{ReviewAuditMode, ReviewStep};
use krakozhia_protocol::secrets::redact_error;
use krakozhia_protocol::skill::SkillsBundleEntry;
use krakozhia_protocol::temporal::{
    ERR_TYPE_INVALID_INPUT, ERR_TYPE_RATE_LIMITED, ReviewActivityContext, StepOutcome,
    VerifiedFinding,
};
use krakozhia_review_graph::AuditPromptInput;
use temporalio_sdk::ApplicationFailure;
use temporalio_sdk::activities::ActivityError;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::activities::WorkerState;
use crate::cli::{
    ReviewerCliResult, ReviewerRunOptions, RunnerError, classify_cli_failure_hints,
    ensure_codex_effort_profile_async, run_reviewer_cli,
};
use crate::config::ReviewerKind;
use crate::isolate::{IsolatedReviewerHome, prepare_isolated_reviewer_env_async};
use crate::progress::{ActivityRuntime, HeartbeatReporter};
use crate::workspace::{JobWorkspace, filter_bundle_skills, materialize_repo_job};

/// Minimum remaining deadline required before retrying with a fresh session (2 minutes).
pub const FRESH_FALLBACK_MIN_HEADROOM: Duration = Duration::from_secs(120);
/// Maximum length for redacted failure messages returned to Temporal.
pub const ERROR_EXCERPT_CHARS: usize = 800;

/// Setup parameters for one `codex` or `agy` CLI job.
pub struct JobSetup<'a> {
    /// Inline workflow review context passed to the activity.
    pub ctx: &'a ReviewActivityContext,
    /// Deterministic workflow step.
    pub step: ReviewStep,
    /// Optional prior CLI session ID to resume.
    pub prior_session_id: &'a str,
    /// Initial Temporal heartbeat stage description.
    pub initial_stage: &'a str,
    /// Schema filename written inside `job_dir`.
    pub schema_filename: &'a str,
    /// Strict JSON schema text.
    pub schema_json: &'a str,
    /// Optional extra file `(filename, bytes)` staged in `job_dir`.
    pub extra_file: Option<(String, Vec<u8>)>,
    /// Default max attempts when the retry policy omits `maximum_attempts`.
    pub default_max_attempts: u32,
    /// Optional subset of skill names to stage (`None` filters by project, language, path, and lens).
    pub skill_filter: Option<&'a [String]>,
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
    /// Inline activity context.
    pub ctx: ReviewActivityContext,
    /// Candidate skills matching project, languages, and touched paths.
    pub candidate_skills: Vec<SkillsBundleEntry>,
    /// Ephemeral extracted full-repo job directory.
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
    /// Active Temporal heartbeat reporter.
    pub reporter: HeartbeatReporter<R>,
    /// Runtime handle.
    pub rt: R,
}

impl<R: ActivityRuntime> CliJobHandle<R> {
    /// Deletes the ephemeral job directory and stops Temporal heartbeats.
    pub async fn cleanup(self) {
        self.ws.cleanup().await;
        self.reporter.close().await;
    }

    /// Builds canonical prompt metadata paths referencing this job's materialized workspace.
    pub fn prompt_input(&self) -> AuditPromptInput {
        let base_revision = if self.ctx.mode == ReviewAuditMode::Delta {
            self.ctx.base_revision
        } else {
            0
        };
        AuditPromptInput {
            review_id: self.ctx.review_id.clone(),
            title: self.ctx.title.clone(),
            project: self.ctx.project.clone(),
            repo_full_name: self.ctx.repo_full_name.clone(),
            branch: self.ctx.branch.clone(),
            base_ref: self.ctx.base_ref.clone(),
            base_sha: self.ctx.base_sha.clone(),
            revision: self.ctx.revision,
            base_revision,
            snapshot_dir: self.ws.repo_dir.display().to_string(),
            review_json_path: self.ws.review_json_path.display().to_string(),
            base_snapshot_dir: String::new(),
            bundle_count_label: if self.ctx.gate.bundles.is_empty() {
                String::new()
            } else {
                self.ctx.gate.bundles.len().to_string()
            },
            bundles_md_path: self
                .ws
                .bundles_md_path
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
            design_doc_path: self
                .ws
                .design_doc_path
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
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
    /// Stop retrying and return a terminal outcome preserving session ID.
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

/// Sets up heartbeats, ETag-cached skills, full-repo workspace, isolated HOME, and schema files.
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

    let reporter =
        HeartbeatReporter::start(rt.clone(), resume_session.clone(), setup.initial_stage).await;

    let (bundle_root, manifest) = match state.skills_cache.refresh(&state.artifacts).await {
        Ok(res) => res,
        Err(err) => {
            reporter.close().await;
            return Err(ActivityError::from(std::io::Error::other(format!(
                "refresh skills bundle: {err}"
            ))));
        }
    };
    let candidate_skills = filter_bundle_skills(&manifest, setup.ctx, None, None);
    let lens_slug = setup.step.lens().map(|lens| lens.as_str());
    let staged_skills = filter_bundle_skills(&manifest, setup.ctx, setup.skill_filter, lens_slug);

    let ws = match materialize_repo_job(
        &state.config.work_root,
        &state.artifacts,
        &bundle_root,
        setup.ctx,
        setup.step.node_key(),
        &staged_skills,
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
                ws.cleanup().await;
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
        ws.cleanup().await;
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
        ctx: setup.ctx.clone(),
        candidate_skills,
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

/// Runs `codex` with reasoning-effort profile setup and fresh-session fallback.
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
        work_dir: job.ws.repo_dir.clone(),
        ref_dir: job.ws.job_dir.clone(),
        skill_dirs: job.ws.skill_dirs.clone(),
        schema_path: Some(job.schema_path.clone()),
        out_file: Some(job.out_file.clone()),
        resume_session_id: job.resume_session.clone(),
        env: job.iso_home.env.clone(),
        agy_sandbox_flag: None,
    };
    run_cli_with_fallback(job, opts).await
}

/// Runs `agy` with fresh-session fallback.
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
        work_dir: job.ws.repo_dir.clone(),
        ref_dir: job.ws.job_dir.clone(),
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
    run_cli_with_fallback(job, opts).await
}

async fn run_cli_with_fallback<R: ActivityRuntime>(
    job: &CliJobHandle<R>,
    mut opts: ReviewerRunOptions,
) -> CliJobExecution {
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

/// Verifies findings against `repo/` and `before/`, returns inline `StepOutcome`, and cleans up.
pub async fn finish_step_execution<R: ActivityRuntime>(
    job: CliJobHandle<R>,
    exec: CliJobExecution,
) -> Result<StepOutcome, ActivityError> {
    let step = job.step;
    let cli_res = match resolve_cli_result(job.attempt, job.max_attempts, exec.result) {
        Ok(res) => res,
        Err(ResolvedCliFailure::Cancelled) => {
            job.cleanup().await;
            return Err(ActivityError::cancelled());
        }
        Err(ResolvedCliFailure::Terminal(error)) => {
            job.cleanup().await;
            return Ok(StepOutcome::Failed {
                step,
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

    let (summary_md, findings) = match verify_findings_on_disk(&cli_res.final_text, &job.ws.job_dir)
    {
        Ok(out) => out,
        Err(err) => {
            let action = classify_output_failure(job.attempt, job.max_attempts, &err);
            job.cleanup().await;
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

    job.reporter.push_now("Returning findings").await;
    job.cleanup().await;
    Ok(StepOutcome::Succeeded {
        step,
        summary_md,
        findings,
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

/// Extracts and verifies raw reviewer findings against `repo/` and `before/` under `job_dir`.
pub fn verify_findings_on_disk(
    raw_text: &str,
    job_dir: &Path,
) -> Result<(String, Vec<VerifiedFinding>), String> {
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
        .map(|f| krakozhia_review_graph::verify_and_normalize_finding_on_disk(f, job_dir))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|err| err.message)?;
    Ok((parsed.summary_md.trim().to_string(), verified))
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
