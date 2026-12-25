//! Unified activity execution pipeline backed by RustFS archives and `LocalCache`.

use std::collections::HashSet;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use krakozhia_artifacts::{ArtifactKey, remove_read_only_file, write_file_atomic};
use krakozhia_protocol::audit::ReviewAuditMode;
use krakozhia_protocol::secrets::redact_error;
use krakozhia_protocol::temporal::{
    AuditManifest, AuditManifestSkill, ERR_TYPE_INVALID_INPUT, ERR_TYPE_RATE_LIMITED,
    PromptArchive, WorkerActivityOutcome,
};
use krakozhia_review_graph::AuditPromptInput;
use temporalio_sdk::ApplicationFailure;
use temporalio_sdk::activities::ActivityError;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::WorkerState;
use crate::cli::{
    CliFailureHints, ReviewerRunOptions, RunnerError, classify_cli_failure_hints,
    ensure_codex_effort_profile_async, run_reviewer_cli,
};
use crate::config::ReviewerKind;
use crate::isolate::prepare_isolated_reviewer_env_async;
use crate::progress::{ActivityRuntime, ProgressReporter};
use crate::workspace::{JobWorkspace, prepare_job_workspace};

/// Minimum remaining deadline required before retrying with a fresh session (2 minutes).
pub const FRESH_FALLBACK_MIN_HEADROOM: Duration = Duration::from_secs(120);
const ERROR_EXCERPT_CHARS: usize = 800;

/// Controls which manifest skills are staged into a node workspace.
pub enum SkillSelection {
    /// Stage all skills listed in the audit manifest.
    All,
    /// Stage only skills matching `assigned_skills` (when non-empty) or `lens`.
    Filtered {
        /// Reviewer lens identifier.
        lens: String,
        /// Explicit planner-assigned skill names.
        assigned_skills: Vec<String>,
    },
}

/// Per-activity execution specification passed into [`execute_cli_activity`].
pub struct CliActivitySpec<'a> {
    /// Owning audit identifier.
    pub audit_id: &'a str,
    /// Graph node key.
    pub node_key: &'a str,
    /// Reviewer backend (`agy` or `codex`).
    pub kind: ReviewerKind,
    /// RustFS key for `AuditManifest`.
    pub manifest_key: &'a str,
    /// Selected model identifier.
    pub model: &'a str,
    /// Optional Codex reasoning effort override.
    pub reasoning_effort: &'a str,
    /// Optional Codex profile name.
    pub codex_profile: &'a str,
    /// Enables `--subagents` on fresh `codex` runs.
    pub enable_subagents: bool,
    /// Optional prior CLI session ID to resume.
    pub prior_session_id: &'a str,
    /// Strict JSON schema text written into `job_dir`.
    pub schema_json: &'a str,
    /// Schema filename inside `job_dir`.
    pub schema_filename: &'a str,
    /// Initial progress stage description.
    pub initial_stage: &'a str,
    /// Default max attempts when the retry policy omits `maximum_attempts`.
    pub default_max_attempts: u32,
    /// Audit mode (full or delta).
    pub mode: ReviewAuditMode,
    /// Base revision number for delta reviews.
    pub base_revision: i32,
    /// Optional extra file `(filename, bytes)` staged in `job_dir` (for example `RAW_FINDINGS.json`).
    pub extra_file: Option<(String, Vec<u8>)>,
    /// Selects eligible manifest skills from the single loaded `AuditManifest`.
    pub skill_selection: SkillSelection,
    /// Optional override for host HOME (used by isolated tests).
    pub host_home_override: Option<PathBuf>,
}

/// Decoded structured output ready to upload as `node_output`.
pub struct EncodedNodeOutput {
    /// Serialized JSON bytes uploaded to RustFS.
    pub json_bytes: Vec<u8>,
}

/// Executes one reviewer, planner, or synthesizer activity end to end.
pub async fn execute_cli_activity<R, PromptFn, DecodeFn>(
    state: &WorkerState,
    rt: R,
    spec: CliActivitySpec<'_>,
    build_prompt: PromptFn,
    decode_output: DecodeFn,
) -> Result<WorkerActivityOutcome, ActivityError>
where
    R: ActivityRuntime,
    PromptFn: FnOnce(&AuditManifest, &AuditPromptInput, &JobWorkspace) -> String,
    DecodeFn: FnOnce(&str) -> Result<EncodedNodeOutput, String>,
{
    let bin = state
        .resolved_bins
        .get(&spec.kind)
        .cloned()
        .ok_or_else(|| {
            ActivityError::application(
                ApplicationFailure::builder(std::io::Error::other(format!(
                    "{} reviewer is not configured on this worker",
                    spec.kind.as_str()
                )))
                .type_name(ERR_TYPE_INVALID_INPUT.to_string())
                .non_retryable(true)
                .build(),
            )
        })?;

    let attempt = rt.attempt();
    let max_attempts = rt.max_attempts(spec.default_max_attempts);
    let hb_session = rt.last_heartbeat_session_id();
    let resume_session = if !hb_session.is_empty() {
        hb_session
    } else {
        spec.prior_session_id.trim().to_string()
    };

    let reporter = ProgressReporter::start(
        rt.clone(),
        state.progress_client.clone(),
        spec.audit_id.to_string(),
        spec.node_key.to_string(),
        resume_session.clone(),
        spec.initial_stage,
    )
    .await;

    let manifest_key = match ArtifactKey::parse(spec.manifest_key) {
        Ok(k) => k,
        Err(err) => {
            reporter.close().await;
            return Err(non_retryable_invalid(err.to_string()));
        }
    };
    let manifest: AuditManifest = match state.artifacts.get_json(&manifest_key).await {
        Ok(m) => m,
        Err(err) => {
            reporter.close().await;
            return Err(ActivityError::from(std::io::Error::other(format!(
                "load manifest {manifest_key}: {err}"
            ))));
        }
    };

    let skills = select_manifest_skills(&manifest.skills, &spec.skill_selection);
    let ws = match prepare_job_workspace(
        &state.config.work_root,
        &state.cache,
        &state.artifacts,
        &manifest,
        spec.node_key,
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

    let iso_home = match prepare_isolated_reviewer_env_async(
        state.config.work_root.clone(),
        spec.host_home_override.clone(),
        spec.kind,
    )
    .await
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

    let mut codex_profile = spec.codex_profile.trim().to_string();
    if spec.kind == ReviewerKind::Codex
        && let Some(codex_dir) = iso_home.codex_profile_dir()
        && let Ok(Some(profile)) = ensure_codex_effort_profile_async(
            codex_dir.to_path_buf(),
            spec.reasoning_effort.to_string(),
        )
        .await
    {
        codex_profile = profile;
    }

    let schema_path = ws.job_dir.join(spec.schema_filename);
    let schema_bytes = spec.schema_json.as_bytes().to_vec();
    let schema_target = schema_path.clone();
    let extra_file = spec.extra_file.clone();
    let job_dir_for_extra = ws.job_dir.clone();
    if let Err(err) = tokio::task::spawn_blocking(move || -> Result<(), String> {
        write_file_atomic(&schema_target, &schema_bytes, 0o600, true).map_err(|e| e.to_string())?;
        if let Some((name, bytes)) = extra_file {
            write_file_atomic(&job_dir_for_extra.join(name), &bytes, 0o600, true)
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

    let prompt_input = build_prompt_input(&manifest, spec.mode, spec.base_revision, &ws);
    let prompt = build_prompt(&manifest, &prompt_input, &ws);
    let token = Uuid::new_v4().simple().to_string();
    let prompt_key =
        match ArtifactKey::prompt_archive(spec.audit_id, spec.node_key, attempt, &token) {
            Ok(k) => k,
            Err(err) => {
                ws.cleanup_and_evict(&state.cache).await;
                reporter.close().await;
                return Err(non_retryable_invalid(err.to_string()));
            }
        };
    let archive = PromptArchive {
        prompt_md: prompt.clone(),
        injected_context: ws.injected_context.clone(),
    };
    let prompt_key_str = match state.artifacts.put_json_zst(&prompt_key, &archive).await {
        Ok(()) => prompt_key.to_string(),
        Err(err) => {
            tracing::warn!(audit_id = spec.audit_id, node_key = spec.node_key, error = %err, "failed to upload prompt archive");
            String::new()
        }
    };
    reporter.set_prompt_key(&prompt_key_str);

    let out_file = ws.job_dir.join("output.json");
    let mut opts = ReviewerRunOptions {
        reviewer: spec.kind.as_str().to_string(),
        binary: bin,
        agy_mode: state.config.agy_mode.clone(),
        model: spec.model.to_string(),
        enable_subagents: spec.enable_subagents,
        codex_profile,
        prompt,
        work_dir: ws.work_dir.clone(),
        ref_dir: ws.snapshot_dir.clone(),
        skill_dirs: ws.skill_dirs.clone(),
        schema_path: Some(schema_path),
        out_file: Some(out_file.clone()),
        resume_session_id: resume_session.clone(),
        env: iso_home.env.clone(),
        agy_sandbox_flag: state
            .config
            .agy_allow_auto_agent_mode_without_sandbox
            .clone(),
    };

    let (run_cancel, bridge) = spawn_cancel_bridge(&rt, &state.shutdown);
    let mut run_res = run_reviewer_cli(&opts, &run_cancel, |sid, stage| {
        reporter.note_progress(sid, stage);
    })
    .await;

    let mut session_id = match &run_res {
        Ok(res) if !res.session_id.is_empty() => res.session_id.clone(),
        Err(RunnerError::Exit { result, .. }) if !result.session_id.is_empty() => {
            result.session_id.clone()
        }
        _ => resume_session.clone(),
    };

    if let Err(RunnerError::Exit { message, result }) = &run_res
        && !resume_session.is_empty()
        && !rt.is_cancelled()
        && !state.shutdown.is_cancelled()
        && classify_cli_failure_hints(message, &result.stderr).can_fallback_to_fresh_session()
        && has_fresh_fallback_headroom(rt.deadline())
    {
        let out_rm = out_file.clone();
        let _ = tokio::task::spawn_blocking(move || remove_read_only_file(&out_rm)).await;
        reporter
            .reset_session("Previous session unavailable; starting fresh session")
            .await;
        if let Err(err) = iso_home.sync_back_auth_async().await {
            tracing::warn!(reviewer = spec.kind.as_str(), error = %err, "auth sync-back before fallback failed");
        }
        opts.resume_session_id.clear();
        run_res = run_reviewer_cli(&opts, &run_cancel, |sid, stage| {
            reporter.note_progress(sid, stage);
        })
        .await;
        match &run_res {
            Ok(res) if !res.session_id.is_empty() => session_id = res.session_id.clone(),
            Err(RunnerError::Exit { result, .. }) if !result.session_id.is_empty() => {
                session_id = result.session_id.clone();
            }
            _ => {}
        }
    }
    bridge.abort();
    if let Err(err) = iso_home.sync_back_auth_async().await {
        tracing::warn!(reviewer = spec.kind.as_str(), error = %err, "auth sync-back failed");
    }

    let cli_res = match run_res {
        Ok(res) => res,
        Err(RunnerError::Cancelled) => {
            ws.cleanup_and_evict(&state.cache).await;
            reporter.close().await;
            return Err(ActivityError::cancelled());
        }
        Err(RunnerError::Exit { message, result }) => {
            let hints = classify_cli_failure_hints(&message, &result.stderr);
            let detail = if result.stderr.is_empty() {
                message
            } else {
                format!("{message}: {}", result.stderr)
            };
            let redacted = redact_error(&detail, ERROR_EXCERPT_CHARS);
            ws.cleanup_and_evict(&state.cache).await;
            reporter.close().await;
            return handle_failure(
                attempt,
                max_attempts,
                redacted,
                prompt_key_str,
                session_id,
                hints,
            );
        }
        Err(err) => {
            let redacted = redact_error(&err.to_string(), ERROR_EXCERPT_CHARS);
            ws.cleanup_and_evict(&state.cache).await;
            reporter.close().await;
            return handle_failure(
                attempt,
                max_attempts,
                redacted,
                prompt_key_str,
                session_id,
                CliFailureHints::default(),
            );
        }
    };

    let encoded = match decode_output(&cli_res.final_text) {
        Ok(out) => out,
        Err(err) => {
            let redacted = redact_error(&err, ERROR_EXCERPT_CHARS);
            ws.cleanup_and_evict(&state.cache).await;
            reporter.close().await;
            return handle_failure(
                attempt,
                max_attempts,
                redacted,
                prompt_key_str,
                session_id,
                CliFailureHints::default(),
            );
        }
    };

    reporter.push_now("Uploading output").await;
    let output_key = match ArtifactKey::node_output(spec.audit_id, spec.node_key, attempt, &token) {
        Ok(k) => k,
        Err(err) => {
            ws.cleanup_and_evict(&state.cache).await;
            reporter.close().await;
            return Err(non_retryable_invalid(err.to_string()));
        }
    };
    if let Err(err) = state
        .artifacts
        .put_bytes(&output_key, bytes::Bytes::from(encoded.json_bytes))
        .await
    {
        ws.cleanup_and_evict(&state.cache).await;
        reporter.close().await;
        return Err(ActivityError::from(std::io::Error::other(format!(
            "upload node output: {err}"
        ))));
    }

    ws.cleanup_and_evict(&state.cache).await;
    reporter.close().await;
    Ok(WorkerActivityOutcome::Succeeded {
        output_key: output_key.to_string(),
        prompt_key: prompt_key_str,
        session_id,
    })
}

fn select_manifest_skills(
    skills: &[AuditManifestSkill],
    selection: &SkillSelection,
) -> Vec<AuditManifestSkill> {
    let SkillSelection::Filtered {
        lens,
        assigned_skills,
    } = selection
    else {
        return skills.to_vec();
    };
    if !assigned_skills.is_empty() {
        let wanted: HashSet<String> = assigned_skills
            .iter()
            .map(|s| s.trim().to_ascii_lowercase())
            .collect();
        return skills
            .iter()
            .filter(|sk| wanted.contains(&sk.name.trim().to_ascii_lowercase()))
            .cloned()
            .collect();
    }
    let clean_lens = lens.trim().to_ascii_lowercase();
    if clean_lens.is_empty() {
        return skills.to_vec();
    }
    skills
        .iter()
        .filter(|sk| {
            sk.lenses.is_empty()
                || sk
                    .lenses
                    .iter()
                    .any(|item| item.trim().eq_ignore_ascii_case(&clean_lens))
        })
        .cloned()
        .collect()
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

fn handle_failure(
    attempt: u32,
    max_attempts: u32,
    error: String,
    prompt_key: String,
    session_id: String,
    hints: CliFailureHints,
) -> Result<WorkerActivityOutcome, ActivityError> {
    if hints.auth_expired || hints.invalid_input || attempt >= max_attempts {
        return Ok(WorkerActivityOutcome::TerminalFailure {
            error,
            prompt_key,
            session_id,
        });
    }
    if let Some(delay) = hints.rate_limit_delay {
        return Err(ActivityError::application(
            ApplicationFailure::builder(std::io::Error::other(error))
                .type_name(ERR_TYPE_RATE_LIMITED.to_string())
                .next_retry_delay(delay)
                .build(),
        ));
    }
    Err(ActivityError::from(std::io::Error::other(error)))
}

fn non_retryable_invalid(message: String) -> ActivityError {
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

fn spawn_cancel_bridge<R: ActivityRuntime>(
    rt: &R,
    shutdown: &CancellationToken,
) -> (CancellationToken, JoinHandle<()>) {
    let run_cancel = CancellationToken::new();
    let bridged = run_cancel.clone();
    let rt_clone = rt.clone();
    let shutdown_clone = shutdown.clone();
    let handle = tokio::spawn(async move {
        tokio::select! {
            biased;
            () = rt_clone.cancelled() => bridged.cancel(),
            () = shutdown_clone.cancelled() => bridged.cancel(),
        }
    });
    (run_cancel, handle)
}

fn build_prompt_input(
    manifest: &AuditManifest,
    mode: ReviewAuditMode,
    base_revision: i32,
    ws: &JobWorkspace,
) -> AuditPromptInput {
    let snap = ws.snapshot_dir.display().to_string();
    AuditPromptInput {
        review_id: manifest.review_id.clone(),
        title: manifest.title.clone(),
        project: manifest.project.clone(),
        repo_full_name: manifest.repo_full_name.clone(),
        branch: manifest.branch.clone(),
        base_ref: manifest.base_ref.clone(),
        base_sha: manifest.base_sha.clone(),
        revision: manifest.revision,
        base_revision: if mode == ReviewAuditMode::Delta {
            base_revision
        } else {
            0
        },
        snapshot_dir: snap.clone(),
        base_snapshot_dir: ws
            .base_snapshot_dir
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_default(),
        bundle_count_label: if manifest.bundle_count > 0 {
            manifest.bundle_count.to_string()
        } else {
            String::new()
        },
        design_doc_path: if manifest.has_design_doc {
            format!("{snap}/DESIGN_DOC.md")
        } else {
            String::new()
        },
        impact_md_path: if manifest.has_impact_md {
            format!("{snap}/IMPACT.md")
        } else {
            String::new()
        },
        prior_triage_path: ws
            .prior_triage_path
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_default(),
        krakozhia_skill_path: ws.krakozhia_skill_path.display().to_string(),
        host_skill_count_label: (ws.skill_dirs.len() + 1).to_string(),
        host_skills_path: ws.host_skills_path.display().to_string(),
        skill_dirs: ws
            .skill_dirs
            .iter()
            .map(|p| p.display().to_string())
            .collect(),
    }
}
