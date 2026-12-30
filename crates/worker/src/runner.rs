//! Stateless reviewer CLI job runner with inline Temporal results, failure classification, and cleanup.

use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{DateTime, Utc};
use krakozhia_artifacts::{ArtifactError, write_file_atomic};
use krakozhia_protocol::audit::{DEFAULT_REVIEW_MODEL, ReviewAuditMode, ReviewStep};
use krakozhia_protocol::lsp::lsp_mcp_url;
use krakozhia_protocol::temporal::{
    ERR_TYPE_AUTH_EXPIRED, ERR_TYPE_INVALID_INPUT, ERR_TYPE_RATE_LIMITED, ReviewActivityContext,
    StepOutcome, VerifiedFinding,
};
use krakozhia_protocol::truncate_utf8;
use temporalio_sdk::ApplicationFailure;
use temporalio_sdk::activities::ActivityError;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::activities::WorkerState;
use crate::cli::{
    CliFailureKind, ReviewerRunOptions, RunnerError, classify_cli_failure, decode_structured_json,
    run_reviewer_cli,
};
use crate::job_workspace::{JobWorkspace, MaterializeJobRequest, materialize_repo_job};
use crate::progress::{ActivityRuntime, HeartbeatReporter};
use crate::review::{AuditPromptInput, RawReviewOutput, verify_and_normalize_finding_on_disk};
use crate::skills_cache::WorkspaceError;

const ERROR_EXCERPT_BYTES: usize = 800;

/// Optional extra file staged inside the ephemeral `job_dir`.
pub struct ExtraJobFile {
    pub filename: String,
    pub bytes: Vec<u8>,
}

/// Setup parameters for one reviewer CLI job.
pub struct JobSetup<'a> {
    pub ctx: &'a ReviewActivityContext,
    pub step: ReviewStep,
    pub node_key_override: Option<&'a str>,
    pub initial_stage: &'a str,
    pub schema_filename: &'a str,
    pub schema_json: &'a str,
    pub extra_file: Option<ExtraJobFile>,
    pub default_max_attempts: u32,
    pub skill_filter: Option<&'a [String]>,
    pub use_delta_skill_scope: bool,
}

/// Activity start and finish timestamps for one CLI execution.
pub struct ExecutionTimes {
    pub started_at: DateTime<Utc>,
    pub finished_at: DateTime<Utc>,
}

/// Result of running and classifying one CLI subprocess with automatic cleanup on failure.
pub enum CliRunOutcome<R: ActivityRuntime, T> {
    /// CLI succeeded; caller owns `job` for parsing, heartbeating, and cleanup.
    Succeeded {
        job: Box<CliJobHandle<R>>,
        final_text: String,
        times: ExecutionTimes,
    },
    /// Terminal failure already mapped to the activity outcome after cleaning up `job`.
    Terminal(T),
}

/// Prepared job resources with deterministic cleanup.
pub struct CliJobHandle<R: ActivityRuntime> {
    step: ReviewStep,
    attempt: u32,
    max_attempts: u32,
    pub ctx: ReviewActivityContext,
    pub ws: JobWorkspace,
    schema_path: PathBuf,
    started_at: DateTime<Utc>,
    pub reporter: HeartbeatReporter<R>,
    rt: R,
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
            delta_patch_path: self
                .ws
                .delta_patch_path
                .as_ref()
                .filter(|_| base_revision > 0)
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
            review_json_path: self.ws.review_json_path.display().to_string(),
            base_snapshot_dir: self
                .ws
                .base_repo_dir
                .as_ref()
                .filter(|_| base_revision > 0)
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
            prior_decisions_path: self
                .ws
                .prior_decisions_path
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
            static_diagnostics_path: self
                .ws
                .static_diagnostics_path
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
            lsp_mcp_enabled: self.ws.lsp_mcp_enabled,
            active_lsps: self.ctx.active_lsps.clone(),
            host_skills_path: self.ws.host_skills_path.display().to_string(),
            skill_dirs: self
                .ws
                .skill_dirs
                .iter()
                .map(|p| p.display().to_string())
                .collect(),
        }
    }

    /// Runs the configured reviewer CLI and cleans up `self` on cancel or failure.
    pub async fn run_cli<T>(
        self,
        state: &WorkerState,
        prompt: String,
        on_terminal: impl FnOnce(&Self, String, ExecutionTimes) -> T,
    ) -> Result<CliRunOutcome<R, T>, ActivityError> {
        let opts = ReviewerRunOptions {
            binary: state.resolved_bin.clone(),
            cli_mode: state.config.cli_mode.clone(),
            extra_args: state.config.cli_extra_args.clone(),
            model: DEFAULT_REVIEW_MODEL.to_string(),
            prompt,
            work_dir: self.ws.repo_dir.clone(),
            ref_dir: self.ws.job_dir.clone(),
            skill_dirs: self.ws.skill_dirs.clone(),
            schema_path: Some(self.schema_path.clone()),
        };
        let bridge = CancelBridge::spawn(&self.rt);
        let result = run_reviewer_cli(&opts, &bridge.token, |stage| {
            self.reporter.note_progress(stage);
        })
        .await;
        bridge.stop().await;

        let times = ExecutionTimes {
            started_at: self.started_at,
            finished_at: Utc::now(),
        };
        let err = match result {
            Ok(cli_res) => {
                return Ok(CliRunOutcome::Succeeded {
                    job: Box::new(self),
                    final_text: cli_res.final_text,
                    times,
                });
            }
            Err(RunnerError::Cancelled) => {
                self.cleanup().await;
                return Err(ActivityError::cancelled());
            }
            Err(err) => err,
        };

        let (message, stderr) = match err {
            RunnerError::Exit { message, result } => (message, result.stderr),
            other => (other.to_string(), String::new()),
        };
        match classify_attempt_failure(self.attempt, self.max_attempts, &message, &stderr) {
            FailureAction::Terminal(error) => {
                let outcome = on_terminal(&self, error, times);
                self.cleanup().await;
                Ok(CliRunOutcome::Terminal(outcome))
            }
            action => {
                self.cleanup().await;
                Err(failure_to_activity_error(action))
            }
        }
    }

    /// Handles a decode or validation error after cleaning up `self`.
    pub async fn finish_output_error<T>(
        self,
        err: &str,
        times: ExecutionTimes,
        on_terminal: impl FnOnce(&Self, String, ExecutionTimes) -> T,
    ) -> Result<T, ActivityError> {
        let action = classify_output_failure(self.attempt, self.max_attempts, err);
        match action {
            FailureAction::Terminal(error) => {
                let outcome = on_terminal(&self, error, times);
                self.cleanup().await;
                Ok(outcome)
            }
            retryable => {
                self.cleanup().await;
                Err(failure_to_activity_error(retryable))
            }
        }
    }
}

enum FailureAction {
    Retryable(String),
    RateLimited {
        error: String,
        delay: Duration,
    },
    NonRetryable {
        err_type: &'static str,
        error: String,
    },
    Terminal(String),
}

/// Sets up heartbeats, ETag-cached skills, full-repo workspace, and schema files.
pub async fn prepare_cli_job<R: ActivityRuntime>(
    state: &WorkerState,
    rt: R,
    setup: JobSetup<'_>,
) -> Result<CliJobHandle<R>, ActivityError> {
    let started_at = Utc::now();
    let attempt = rt.attempt();
    let max_attempts = rt.max_attempts(setup.default_max_attempts);

    let reporter = HeartbeatReporter::start(rt.clone(), setup.initial_stage).await;

    let bundle = match state.skills_cache.refresh(&state.artifacts).await {
        Ok(res) => res,
        Err(err) => {
            reporter.close().await;
            return Err(ActivityError::from(std::io::Error::other(format!(
                "refresh skills bundle: {err}"
            ))));
        }
    };

    let lens_slug = setup.step.lens().map(|lens| lens.as_str());
    let node_key = setup.node_key_override.unwrap_or(setup.step.node_key());
    let stage_static_diagnostics = matches!(
        setup.step,
        ReviewStep::Planner | ReviewStep::General | ReviewStep::Verifier
    ) || setup.step.lens().is_some();
    let lsp_step_enabled = matches!(setup.step, ReviewStep::General | ReviewStep::Verifier)
        || setup.step.lens().is_some();
    let mcp_url = if lsp_step_enabled && setup.ctx.lsp_workspace_ready {
        state.config.lsp_url.as_deref().and_then(|base| {
            match lsp_mcp_url(base, &setup.ctx.review_id) {
                Ok(url) => Some(url),
                Err(err) => {
                    tracing::warn!(
                        error = %err,
                        review_id = %setup.ctx.review_id,
                        "invalid LSP MCP URL; disabling MCP config"
                    );
                    None
                }
            }
        })
    } else {
        None
    };
    let ws = match materialize_repo_job(MaterializeJobRequest {
        work_root: &state.config.work_root,
        artifacts: &state.artifacts,
        bundle_root: &bundle.dir,
        bundle_manifest: &bundle.manifest,
        bundle_lease: bundle.lease,
        ctx: setup.ctx,
        node_key,
        skill_filter: setup.skill_filter,
        lens_slug,
        use_delta_skill_scope: setup.use_delta_skill_scope,
        stage_static_diagnostics,
        lsp_mcp_url: mcp_url.as_deref(),
    })
    .await
    {
        Ok(ws) => ws,
        Err(err) => {
            reporter.close().await;
            let non_retryable = matches!(
                err,
                WorkspaceError::Artifact(
                    ArtifactError::InvalidKey(_)
                        | ArtifactError::InvalidPath(_)
                        | ArtifactError::ArchiveLimit(_)
                        | ArtifactError::Json(_)
                )
            );
            if non_retryable {
                return Err(failure_to_activity_error(FailureAction::NonRetryable {
                    err_type: ERR_TYPE_INVALID_INPUT,
                    error: truncate_error(&format!("prepare workspace: {err}")),
                }));
            }
            return Err(ActivityError::from(std::io::Error::other(format!(
                "prepare workspace: {err}"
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
        if let Some(extra) = extra_file {
            write_file_atomic(&job_dir.join(extra.filename), &extra.bytes, 0o600, true)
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

    Ok(CliJobHandle {
        step: setup.step,
        attempt,
        max_attempts,
        ctx: setup.ctx.clone(),
        ws,
        schema_path,
        started_at,
        reporter,
        rt,
    })
}

/// Runs a review step, verifies findings against `repo/` and `before/`, and cleans up.
pub async fn run_review_step<R: ActivityRuntime>(
    state: &WorkerState,
    job: CliJobHandle<R>,
    prompt: String,
) -> Result<StepOutcome, ActivityError> {
    let on_failed =
        |job: &CliJobHandle<R>, error: String, times: ExecutionTimes| StepOutcome::Failed {
            step: job.step,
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

    let job_dir = job.ws.job_dir.clone();
    let findings =
        match tokio::task::spawn_blocking(move || verify_findings_on_disk(&final_text, &job_dir))
            .await
            .map_err(|err| format!("verify findings task failed: {err}"))
            .and_then(|res| res)
        {
            Ok(out) => out,
            Err(err) => return job.finish_output_error(&err, times, on_failed).await,
        };

    let step = job.step;
    job.reporter.push_now("Returning findings").await;
    job.cleanup().await;
    Ok(StepOutcome::Succeeded {
        step,
        findings,
        started_at: Some(times.started_at),
        finished_at: Some(times.finished_at),
    })
}

fn classify_output_failure(attempt: u32, max_attempts: u32, err: &str) -> FailureAction {
    let error = truncate_error(err);
    if attempt >= max_attempts {
        FailureAction::Terminal(error)
    } else {
        FailureAction::Retryable(error)
    }
}

fn classify_attempt_failure(
    attempt: u32,
    max_attempts: u32,
    message: &str,
    stderr: &str,
) -> FailureAction {
    let detail = if stderr.is_empty() {
        message.to_string()
    } else {
        format!("{message}: {stderr}")
    };
    let error = truncate_error(&detail);
    match classify_cli_failure(message, stderr) {
        CliFailureKind::AuthExpired => FailureAction::NonRetryable {
            err_type: ERR_TYPE_AUTH_EXPIRED,
            error,
        },
        CliFailureKind::InvalidInput => FailureAction::NonRetryable {
            err_type: ERR_TYPE_INVALID_INPUT,
            error,
        },
        _ if attempt >= max_attempts => FailureAction::Terminal(error),
        CliFailureKind::RateLimited(delay) => FailureAction::RateLimited { error, delay },
        CliFailureKind::Transient => FailureAction::Retryable(error),
    }
}

fn failure_to_activity_error(action: FailureAction) -> ActivityError {
    match action {
        FailureAction::NonRetryable { err_type, error } => ActivityError::application(
            ApplicationFailure::builder(std::io::Error::other(error))
                .type_name(err_type.to_string())
                .non_retryable(true)
                .build(),
        ),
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

fn verify_findings_on_disk(raw_text: &str, job_dir: &Path) -> Result<Vec<VerifiedFinding>, String> {
    let parsed: RawReviewOutput =
        decode_structured_json(raw_text).map_err(|e| format!("{e}: {raw_text}"))?;
    parsed
        .findings
        .iter()
        .map(|f| verify_and_normalize_finding_on_disk(f, job_dir))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|err| err.message)
}

fn truncate_error(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() <= ERROR_EXCERPT_BYTES {
        trimmed.to_string()
    } else {
        format!("{}...", truncate_utf8(trimmed, ERROR_EXCERPT_BYTES - 3))
    }
}

struct CancelBridge {
    token: CancellationToken,
    task: Option<JoinHandle<()>>,
}

impl CancelBridge {
    fn spawn<R: ActivityRuntime>(rt: &R) -> Self {
        let token = CancellationToken::new();
        let bridged = token.clone();
        let rt_clone = rt.clone();
        let task = tokio::spawn(async move {
            rt_clone.cancelled().await;
            bridged.cancel();
        });
        Self {
            token,
            task: Some(task),
        }
    }

    async fn stop(mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
            let _ = task.await;
        }
    }
}

impl Drop for CancelBridge {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_attempt_and_output_failures_enforce_non_retryable_and_bounds() {
        assert!(matches!(
            classify_attempt_failure(1, 3, "HTTP 401 unauthorized", ""),
            FailureAction::NonRetryable {
                err_type: ERR_TYPE_AUTH_EXPIRED,
                ..
            }
        ));
        assert!(matches!(
            classify_attempt_failure(1, 3, "", "unknown flag --bad"),
            FailureAction::NonRetryable {
                err_type: ERR_TYPE_INVALID_INPUT,
                ..
            }
        ));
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

    #[tokio::test]
    async fn prepare_cli_job_stages_diagnostics_and_mcp_config_per_step_with_0400_modes() {
        use std::fs;
        use std::os::unix::fs::PermissionsExt;

        use krakozhia_artifacts::{
            ArtifactKey, ArtifactStore, RepoSnapshotInput, SnapshotFileEntry,
            pack_repo_snapshot_tar_zst,
        };
        use krakozhia_protocol::lsp::{
            LSP_MCP_SERVER_NAME, LSP_MCP_TOOL_NAMES, LspServerState, LspServerStatus,
        };
        use krakozhia_protocol::temporal::REVIEW_WORKER_QUEUE;
        use tempfile::TempDir;

        use crate::config::WorkerConfig;
        use crate::progress::ReviewerHeartbeat;
        use crate::skills_cache::SkillsBundleCache;

        #[derive(Clone)]
        struct TestActivityRuntime {
            cancel: CancellationToken,
        }

        impl ActivityRuntime for TestActivityRuntime {
            fn attempt(&self) -> u32 {
                1
            }

            fn max_attempts(&self, _default_max: u32) -> u32 {
                2
            }

            async fn cancelled(&self) {
                self.cancel.cancelled().await;
            }

            async fn record_heartbeat(&self, _hb: ReviewerHeartbeat) {}
        }

        let tmp = TempDir::new().unwrap();
        let artifacts = ArtifactStore::in_memory();
        let snap_key = ArtifactKey::revision_snapshot_attempt("rev_1", 1, "a1").unwrap();
        let snap_bytes = pack_repo_snapshot_tar_zst(&RepoSnapshotInput {
            repo_files: vec![SnapshotFileEntry {
                rel_path: "src/lib.rs".to_string(),
                content: b"pub fn ok() {}\n".to_vec(),
            }],
            ..Default::default()
        })
        .unwrap();
        artifacts.put_bytes(&snap_key, snap_bytes).await.unwrap();

        let ctx = ReviewActivityContext {
            review_id: "rev_1".to_string(),
            audit_id: "aud_1".to_string(),
            title: "LSP staging test".to_string(),
            project: "krakozhia".to_string(),
            revision: 1,
            snapshot_key: snap_key.to_string(),
            lsp_workspace_ready: true,
            active_lsps: vec![LspServerStatus {
                language: "rust".to_string(),
                server: "rust-analyzer".to_string(),
                state: LspServerState::Ready,
                ..Default::default()
            }],
            static_diagnostics_md: "# Static Compiler and Linter Diagnostics\n- ok\n".to_string(),
            ..Default::default()
        };

        let dummy_bin = tmp.path().join("dummy-cli");
        fs::write(&dummy_bin, "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&dummy_bin, fs::Permissions::from_mode(0o755)).unwrap();

        let make_state = |lsp_url: Option<&str>| WorkerState {
            artifacts: artifacts.clone(),
            skills_cache: SkillsBundleCache::new(tmp.path()),
            config: WorkerConfig {
                temporal_address: "127.0.0.1:7233".to_string(),
                temporal_namespace: "default".to_string(),
                task_queue: REVIEW_WORKER_QUEUE.to_string(),
                concurrency: 1,
                work_root: tmp.path().to_path_buf(),
                cli_bin: dummy_bin.display().to_string(),
                cli_mode: "plan".to_string(),
                cli_extra_args: Vec::new(),
                lsp_url: lsp_url.map(str::to_string),
            },
            resolved_bin: dummy_bin.clone(),
        };
        let rt = TestActivityRuntime {
            cancel: CancellationToken::new(),
        };

        let cases = [
            (ReviewStep::Planner, true, false),
            (ReviewStep::Deduplicator, false, false),
            (ReviewStep::General, true, true),
            (ReviewStep::CorrectnessSecurity, true, true),
            (ReviewStep::Verifier, true, true),
        ];
        let state = make_state(Some("http://krakozhia-lsp:8081"));
        for (step, want_diag, want_mcp) in cases {
            let job = prepare_cli_job(
                &state,
                rt.clone(),
                JobSetup {
                    ctx: &ctx,
                    step,
                    node_key_override: None,
                    initial_stage: "test",
                    schema_filename: "schema.json",
                    schema_json: "{}",
                    extra_file: None,
                    default_max_attempts: 1,
                    skill_filter: None,
                    use_delta_skill_scope: false,
                },
            )
            .await
            .unwrap();

            let diag_path = job.ws.job_dir.join("STATIC_DIAGNOSTICS.md");
            let mcp_path = job.ws.job_dir.join(".agents/mcp_config.json");
            let prompt_input = job.prompt_input();
            assert_eq!(diag_path.exists(), want_diag, "step={step:?}");
            assert_eq!(
                job.ws.static_diagnostics_path.is_some(),
                want_diag,
                "step={step:?}"
            );
            assert_eq!(mcp_path.exists(), want_mcp, "step={step:?}");
            assert_eq!(job.ws.lsp_mcp_enabled, want_mcp, "step={step:?}");
            assert_eq!(prompt_input.lsp_mcp_enabled, want_mcp, "step={step:?}");
            assert_eq!(
                prompt_input
                    .static_diagnostics_path
                    .ends_with("STATIC_DIAGNOSTICS.md"),
                want_diag,
                "step={step:?}"
            );
            assert_eq!(prompt_input.active_lsps, ctx.active_lsps);

            if want_diag {
                assert_eq!(
                    fs::metadata(&diag_path).unwrap().permissions().mode() & 0o777,
                    0o400
                );
            }
            if want_mcp {
                assert_eq!(
                    fs::metadata(&mcp_path).unwrap().permissions().mode() & 0o777,
                    0o400
                );
                let parsed: serde_json::Value =
                    serde_json::from_slice(&fs::read(&mcp_path).unwrap()).unwrap();
                let servers = parsed["mcpServers"].as_object().unwrap();
                assert_eq!(servers.len(), 1);
                let server = &servers[LSP_MCP_SERVER_NAME];
                assert_eq!(
                    server["serverUrl"].as_str(),
                    Some("http://krakozhia-lsp:8081/mcp/rev_1")
                );
                let tools = server["tools"].as_object().unwrap();
                assert_eq!(tools.len(), LSP_MCP_TOOL_NAMES.len());
                for name in LSP_MCP_TOOL_NAMES {
                    assert_eq!(tools[name], serde_json::json!({ "eager": true }));
                }
            }
            job.cleanup().await;
        }

        // Disabled when lsp_workspace_ready is false, lsp_url is None, or diagnostics text is empty.
        let mut not_ready = ctx.clone();
        not_ready.lsp_workspace_ready = false;
        not_ready.static_diagnostics_md = "   \n".to_string();
        let job_not_ready = prepare_cli_job(
            &state,
            rt.clone(),
            JobSetup {
                ctx: &not_ready,
                step: ReviewStep::General,
                node_key_override: None,
                initial_stage: "test",
                schema_filename: "schema.json",
                schema_json: "{}",
                extra_file: None,
                default_max_attempts: 1,
                skill_filter: None,
                use_delta_skill_scope: false,
            },
        )
        .await
        .unwrap();
        assert!(!job_not_ready.ws.lsp_mcp_enabled);
        assert!(
            !job_not_ready
                .ws
                .job_dir
                .join(".agents/mcp_config.json")
                .exists()
        );
        assert!(
            !job_not_ready
                .ws
                .job_dir
                .join("STATIC_DIAGNOSTICS.md")
                .exists()
        );
        job_not_ready.cleanup().await;

        let no_url_state = make_state(None);
        let job_no_url = prepare_cli_job(
            &no_url_state,
            rt,
            JobSetup {
                ctx: &ctx,
                step: ReviewStep::General,
                node_key_override: None,
                initial_stage: "test",
                schema_filename: "schema.json",
                schema_json: "{}",
                extra_file: None,
                default_max_attempts: 1,
                skill_filter: None,
                use_delta_skill_scope: false,
            },
        )
        .await
        .unwrap();
        assert!(!job_no_url.ws.lsp_mcp_enabled);
        assert!(
            !job_no_url
                .ws
                .job_dir
                .join(".agents/mcp_config.json")
                .exists()
        );
        job_no_url.cleanup().await;
    }
}
