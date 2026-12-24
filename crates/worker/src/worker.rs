//! Temporal activity workers for `agy` and `codex` task queues.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use futures::future::{LocalBoxFuture, try_join_all};
use krakozhia_api::secrets::redact_error;
use krakozhia_api::types::{
    ACTIVITY_RUN_PLANNER, ACTIVITY_RUN_REVIEWER, ACTIVITY_RUN_SYNTHESIZER, AuditPlan,
    AuditPlanSelected, AuditPlanSkipped, CompleteAuditRunRequest, FailAuditRunRequest,
    InjectedContextItem, PlannerActivityInput, PlannerActivityOutput, RawFindingInput,
    ReviewAuditDetailResponse, ReviewAuditMode, ReviewAuditPromptPhase, ReviewAuditRunStatus,
    ReviewDetail, ReviewSkillSummary, ReviewerActivityInput, ReviewerActivityOutput,
    SynthesizerActivityInput, SynthesizerActivityOutput, SynthesizerOutput,
    UpdateAuditRunStatusRequest,
};
use serde::{Deserialize, Serialize};
use temporalio_client::{Client, ClientOptions, Connection, ConnectionOptions, Url};
use temporalio_macros::activities;
use temporalio_sdk::activities::{ActivityContext, ActivityError};
use temporalio_sdk::runtime::worker_tuner::{FixedSizeSlotSupplier, TunerHolder};
use temporalio_sdk::{ApplicationFailure, Runtime, Worker, WorkerOptions};
use thiserror::Error;
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::client::{ApiClientError, ServerClient};
use crate::config::{ReviewerKind, WorkerConfig, reviewer_task_queue};
use crate::isolate::{IsolatedReviewerHome, prepare_isolated_reviewer_env};
use crate::runner::{
    AuditPromptInput, CliFailureHints, PLANNER_OUTPUT_SCHEMA_JSON, REVIEW_AUDIT_OUTPUT_SCHEMA_JSON,
    ReviewerRunOptions, RunnerError, SYNTHESIZER_OUTPUT_SCHEMA_JSON, build_audit_prompt,
    build_planner_prompt, build_specialist_audit_prompt, build_synthesizer_prompt,
    classify_cli_failure_hints, decode_structured_json, ensure_codex_effort_profile,
    run_reviewer_cli,
};
use crate::skills::{
    DEFAULT_LEASE_MAX_AGE, KRAKOZHIA_SKILL_MD, MaterializedSkillEntry, PinnedSkillDir,
    SkillCacheError, materialize_db_skills, materialize_instructions_and_skills,
    release_db_skill_pins,
};
use crate::snapshot::{
    build_review_file_bundles, create_dir_all_private, materialize_audit_kb_context,
    render_prior_triage_md, render_review_bundles_md, sanitize_path_token, write_file_atomic,
    write_review_snapshot_dir,
};

/// Non-retryable error type for expired reviewer credentials.
pub const ERR_TYPE_AUTH_EXPIRED: &str = "AuthExpired";
/// Non-retryable error type for invalid activity inputs.
pub const ERR_TYPE_INVALID_INPUT: &str = "InvalidInput";
/// Retryable error type for rate-limited reviewer calls.
pub const ERR_TYPE_RATE_LIMITED: &str = "RateLimited";

const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(15);
const STATUS_PUSH_MIN_GAP: Duration = Duration::from_secs(5);
const STATUS_PUSH_TIMEOUT: Duration = Duration::from_secs(3);
const PROMPT_PUSH_TIMEOUT: Duration = Duration::from_secs(15);
const WORKER_GRACEFUL_SHUTDOWN: Duration = Duration::from_secs(20 * 60);
const ERROR_EXCERPT_CHARS: usize = 800;
const MODEL_GEMINI_NEON_HIGH: &str = "gemini-4-neon-high";
const MODEL_GEMINI_HELIUM_MEDIUM: &str = "gemini-helium-medium";
const DEFAULT_MAX_ATTEMPTS: u32 = 3;

/// Heartbeat payload stored in Temporal and used to resume CLI sessions on retry.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct ReviewerHeartbeat {
    session_id: String,
    stage: String,
}

#[derive(Debug, Deserialize)]
struct ReviewerAuditPayload {
    #[serde(default)]
    summary_md: String,
    #[serde(default)]
    findings: Option<Vec<RawFindingInput>>,
}

#[derive(Debug, Deserialize)]
struct RawPlannerSelected {
    lens: String,
    node_key: String,
    #[serde(default)]
    focus_bullets: Vec<String>,
    #[serde(default)]
    target_bundles: Vec<String>,
    #[serde(default)]
    assigned_skills: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct RawPlannerOutput {
    #[serde(default)]
    summary: String,
    #[serde(default)]
    selected: Vec<RawPlannerSelected>,
    #[serde(default)]
    skipped: Vec<AuditPlanSkipped>,
}

impl From<RawPlannerOutput> for AuditPlan {
    fn from(raw: RawPlannerOutput) -> Self {
        Self {
            tiny_diff: false,
            planner_used_fallback: false,
            summary: raw.summary,
            selected: raw
                .selected
                .into_iter()
                .map(|item| AuditPlanSelected {
                    lens: item.lens,
                    node_key: item.node_key,
                    model: String::new(),
                    reasoning_effort: String::new(),
                    focus_bullets: item.focus_bullets,
                    target_bundles: item.target_bundles,
                    assigned_skills: item.assigned_skills,
                })
                .collect(),
            skipped: raw.skipped,
        }
    }
}

#[derive(Serialize)]
struct RawFindingForSynthesis<'a> {
    id: i64,
    node_key: &'a str,
    reviewer: &'a str,
    severity: krakozhia_api::types::ReviewFindingSeverity,
    likelihood: krakozhia_api::types::ReviewFindingLikelihood,
    category: krakozhia_api::types::ReviewFindingCategory,
    #[serde(skip_serializing_if = "str::is_empty")]
    file_path: &'a str,
    side: krakozhia_api::types::ReviewFindingSide,
    #[serde(skip_serializing_if = "is_zero_i32")]
    start_line: i32,
    #[serde(skip_serializing_if = "is_zero_i32")]
    end_line: i32,
    #[serde(skip_serializing_if = "str::is_empty")]
    code_snippet: &'a str,
    title: &'a str,
    body_md: &'a str,
    #[serde(skip_serializing_if = "str::is_empty")]
    trigger_md: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    anchor_verified: Option<bool>,
}

fn is_zero_i32(value: &i32) -> bool {
    *value == 0
}

#[derive(Debug, Error)]
enum WorkerError {
    #[error("{0}")]
    Api(#[from] ApiClientError),
    #[error("{0}")]
    Skills(#[from] SkillCacheError),
    #[error("{0}")]
    Snapshot(#[from] crate::snapshot::SnapshotError),
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error("{0}")]
    Json(#[from] serde_json::Error),
    #[error("{0}")]
    Isolate(#[from] crate::isolate::IsolateError),
    #[error("{0}")]
    Other(String),
}

struct WorkerState {
    client: ServerClient,
    config: WorkerConfig,
    resolved_bins: HashMap<ReviewerKind, PathBuf>,
    workspace_mu: tokio::sync::Mutex<()>,
    shutdown: CancellationToken,
}

/// Activity host registered on `krakozhia-review-agy`.
pub struct AgyActivities {
    state: Arc<WorkerState>,
}

#[activities]
impl AgyActivities {
    /// Runs a full, general, or specialist reviewer node.
    #[activity(name = ACTIVITY_RUN_REVIEWER)]
    pub async fn run_reviewer(
        self: Arc<Self>,
        ctx: ActivityContext,
        input: ReviewerActivityInput,
    ) -> Result<ReviewerActivityOutput, ActivityError> {
        run_reviewer_impl(&self.state, ctx, input).await
    }

    /// Runs the Stage 1 Planner on `agy`.
    #[activity(name = ACTIVITY_RUN_PLANNER)]
    pub async fn run_planner(
        self: Arc<Self>,
        ctx: ActivityContext,
        input: PlannerActivityInput,
    ) -> Result<PlannerActivityOutput, ActivityError> {
        run_planner_impl(&self.state, ctx, input).await
    }

    /// Runs the Stage 2 Synthesizer on `agy`.
    #[activity(name = ACTIVITY_RUN_SYNTHESIZER)]
    pub async fn run_synthesizer(
        self: Arc<Self>,
        ctx: ActivityContext,
        input: SynthesizerActivityInput,
    ) -> Result<SynthesizerActivityOutput, ActivityError> {
        run_synthesizer_impl(&self.state, ctx, input).await
    }
}

/// Activity host registered on `krakozhia-review-codex`.
pub struct CodexActivities {
    state: Arc<WorkerState>,
}

#[activities]
impl CodexActivities {
    /// Runs a full reviewer node on `codex`.
    #[activity(name = ACTIVITY_RUN_REVIEWER)]
    pub async fn run_reviewer(
        self: Arc<Self>,
        ctx: ActivityContext,
        input: ReviewerActivityInput,
    ) -> Result<ReviewerActivityOutput, ActivityError> {
        run_reviewer_impl(&self.state, ctx, input).await
    }
}

/// Connects to Temporal and polls enabled reviewer activity queues until `shutdown` triggers.
pub async fn run_workers(config: WorkerConfig, shutdown: CancellationToken) -> anyhow::Result<()> {
    create_dir_all_private(&config.work_root)?;
    let work_root = if config.work_root.is_absolute() {
        config.work_root.clone()
    } else {
        std::env::current_dir()?.join(&config.work_root)
    };
    let mut normalized_cfg = config;
    normalized_cfg.work_root = work_root;

    let mut resolved_bins = HashMap::with_capacity(normalized_cfg.reviewers.len());
    for &kind in &normalized_cfg.reviewers {
        let raw_cmd = match kind {
            ReviewerKind::Agy => &normalized_cfg.agy_cmd,
            ReviewerKind::Codex => &normalized_cfg.codex_cmd,
        };
        let path = resolve_executable(raw_cmd).map_err(|err| {
            anyhow::anyhow!(
                "reviewer {:?} executable {raw_cmd:?} not found: {err}",
                kind.as_str()
            )
        })?;
        resolved_bins.insert(kind, path);
    }

    let server_client = ServerClient::new(normalized_cfg.server_url.clone())?;
    let target_str = if normalized_cfg.temporal_address.contains("://") {
        normalized_cfg.temporal_address.clone()
    } else {
        format!("http://{}", normalized_cfg.temporal_address)
    };
    let target_url = Url::from_str(&target_str)?;
    let runtime = Runtime::from_current_tokio(Default::default())?;
    let connection = Connection::connect(ConnectionOptions::new(target_url).build()).await?;
    let temporal_client = Client::new(
        connection,
        ClientOptions::new(normalized_cfg.temporal_namespace.clone()).build(),
    )?;

    let state = Arc::new(WorkerState {
        client: server_client,
        config: normalized_cfg.clone(),
        resolved_bins,
        workspace_mu: tokio::sync::Mutex::new(()),
        shutdown: shutdown.clone(),
    });

    let mut worker_futures: Vec<LocalBoxFuture<'_, Result<(), anyhow::Error>>> = Vec::new();
    for &kind in &normalized_cfg.reviewers {
        let queue = reviewer_task_queue(&normalized_cfg.reviewer_queue_prefix, kind);
        let concurrency = normalized_cfg.concurrency_for(kind);
        let tuner = TunerHolder::builder()
            .workflow_task_slot_supplier(FixedSizeSlotSupplier::new(1))
            .activity_task_slot_supplier(FixedSizeSlotSupplier::new(concurrency))
            .local_activity_task_slot_supplier(FixedSizeSlotSupplier::new(1))
            .nexus_task_slot_supplier(FixedSizeSlotSupplier::new(1))
            .build();
        let builder = WorkerOptions::new(queue.clone())
            .tuner(tuner)
            .graceful_shutdown_period(WORKER_GRACEFUL_SHUTDOWN);
        let worker_options = match kind {
            ReviewerKind::Agy => builder
                .register_activities(AgyActivities {
                    state: Arc::clone(&state),
                })
                .build(),
            ReviewerKind::Codex => builder
                .register_activities(CodexActivities {
                    state: Arc::clone(&state),
                })
                .build(),
        };
        let worker = Worker::new(&runtime, temporal_client.clone(), worker_options)?;
        tracing::info!(
            task_queue = %queue,
            reviewer = kind.as_str(),
            concurrency,
            "starting krakozhia-worker queue poller"
        );
        let queue_shutdown = shutdown.clone();
        worker_futures.push(Box::pin(async move {
            let res = worker.run_until(queue_shutdown.cancelled()).await;
            if let Err(err) = res {
                queue_shutdown.cancel();
                return Err(anyhow::anyhow!("worker queue {queue} stopped: {err}"));
            }
            Ok(())
        }));
    }

    // Temporal SDK worker futures are !Send, so poll all enabled queues on the main task.
    try_join_all(worker_futures).await?;
    Ok(())
}

fn resolve_executable(raw: &str) -> std::io::Result<PathBuf> {
    let candidate = Path::new(raw);
    if raw.contains('/') {
        let meta = fs::metadata(candidate)?;
        if meta.is_file() {
            return Ok(candidate.to_path_buf());
        }
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "not a regular file",
        ));
    }
    let path_var = std::env::var_os("PATH").unwrap_or_default();
    for dir in std::env::split_paths(&path_var) {
        let full = dir.join(raw);
        if is_executable(&full) {
            return Ok(full);
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::NotFound,
        format!("{raw} not found in PATH"),
    ))
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path).is_ok_and(|meta| meta.is_file() && (meta.permissions().mode() & 0o111 != 0))
}

#[cfg(not(unix))]
fn is_executable(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|meta| meta.is_file())
}

struct HeartbeatState {
    session_id: String,
    stage: String,
    last_push_at: Option<Instant>,
    last_sent_sid: String,
    push_task: Option<JoinHandle<()>>,
    bg_task: Option<JoinHandle<()>>,
}

struct ActivityHeartbeater {
    ctx: ActivityContext,
    client: ServerClient,
    audit_id: String,
    node_key: String,
    state: Arc<Mutex<HeartbeatState>>,
    hb_notify: Arc<Notify>,
    stop: CancellationToken,
}

fn log_heartbeat_patch_result(
    res: Result<krakozhia_api::types::ReviewAuditRun, ApiClientError>,
    audit_id: &str,
    node_key: &str,
) {
    if let Err(err) = res {
        if err.is_conflict() {
            tracing::debug!(audit_id, node_key, error = %err, "ignoring 409 conflict from heartbeat status patch");
        } else {
            tracing::debug!(audit_id, node_key, error = %err, "heartbeat status patch failed");
        }
    }
}

fn spawn_status_push(
    stop: &CancellationToken,
    state: &Arc<Mutex<HeartbeatState>>,
    client: ServerClient,
    audit_id: String,
    node_key: String,
    snap: ReviewerHeartbeat,
) {
    let mut guard = state.lock().unwrap_or_else(PoisonError::into_inner);
    if stop.is_cancelled() {
        return;
    }
    let stop_token = stop.clone();
    let handle = tokio::spawn(async move {
        let req = UpdateAuditRunStatusRequest {
            status: Some(ReviewAuditRunStatus::Running),
            stage_message: snap.stage,
            session_id: snap.session_id,
            ..Default::default()
        };
        tokio::select! {
            biased;
            () = stop_token.cancelled() => {}
            res = client.update_audit_run(&audit_id, &node_key, &req, STATUS_PUSH_TIMEOUT) => {
                log_heartbeat_patch_result(res, &audit_id, &node_key);
            }
        }
    });
    if let Some(prev) = guard.push_task.replace(handle) {
        prev.abort();
    }
}

async fn close_heartbeat_state(stop: &CancellationToken, state: &Arc<Mutex<HeartbeatState>>) {
    stop.cancel();
    let (pending_push, pending_bg) = {
        let mut guard = state.lock().unwrap_or_else(PoisonError::into_inner);
        (guard.push_task.take(), guard.bg_task.take())
    };
    if let Some(handle) = pending_push {
        handle.abort();
        let _ = handle.await;
    }
    if let Some(handle) = pending_bg {
        let _ = handle.await;
    }
}

impl ActivityHeartbeater {
    async fn start(
        ctx: ActivityContext,
        client: ServerClient,
        audit_id: String,
        node_key: String,
        session_id: String,
        stage: &str,
    ) -> Self {
        let initial = ReviewerHeartbeat {
            session_id: session_id.clone(),
            stage: stage.to_string(),
        };
        let _ = ctx.record_heartbeat(initial).await;

        let state = Arc::new(Mutex::new(HeartbeatState {
            session_id: session_id.clone(),
            stage: stage.to_string(),
            last_push_at: None,
            last_sent_sid: session_id,
            push_task: None,
            bg_task: None,
        }));
        let stop = CancellationToken::new();
        let hb_notify = Arc::new(Notify::new());
        let bg_stop = stop.clone();
        let bg_state = Arc::clone(&state);
        let bg_notify = Arc::clone(&hb_notify);
        let bg_ctx = ctx.clone();

        let task = tokio::spawn(async move {
            let mut interval = tokio::time::interval(HEARTBEAT_INTERVAL);
            interval.tick().await;
            loop {
                tokio::select! {
                    biased;
                    () = bg_stop.cancelled() => return,
                    _ = interval.tick() => {}
                    () = bg_notify.notified() => {}
                }
                if bg_stop.is_cancelled() {
                    return;
                }
                let snap = {
                    let guard = bg_state.lock().unwrap_or_else(PoisonError::into_inner);
                    ReviewerHeartbeat {
                        session_id: guard.session_id.clone(),
                        stage: guard.stage.clone(),
                    }
                };
                let _ = bg_ctx.record_heartbeat(snap).await;
            }
        });
        state.lock().unwrap_or_else(PoisonError::into_inner).bg_task = Some(task);

        let hb = Self {
            ctx,
            client,
            audit_id,
            node_key,
            state,
            hb_notify,
            stop,
        };
        hb.push_status(stage).await;
        hb
    }

    fn note_progress(&self, session_id: &str, stage: &str) {
        if self.stop.is_cancelled() {
            return;
        }
        let (snap, session_changed, should_push) = {
            let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if self.stop.is_cancelled() {
                return;
            }
            let session_changed = !session_id.is_empty() && session_id != guard.session_id;
            if !session_id.is_empty() {
                guard.session_id = session_id.to_string();
            }
            if !stage.is_empty() {
                guard.stage = stage.to_string();
            }
            let elapsed_ok = guard
                .last_push_at
                .is_none_or(|prev| prev.elapsed() >= STATUS_PUSH_MIN_GAP);
            let sid_changed_push =
                !guard.session_id.is_empty() && guard.session_id != guard.last_sent_sid;
            let should_push = sid_changed_push || elapsed_ok;
            if should_push {
                let state = &mut *guard;
                state.last_push_at = Some(Instant::now());
                state.last_sent_sid.clone_from(&state.session_id);
            }
            (
                ReviewerHeartbeat {
                    session_id: guard.session_id.clone(),
                    stage: guard.stage.clone(),
                },
                session_changed,
                should_push,
            )
        };

        if session_changed || !self.ctx.is_cancelled() {
            self.hb_notify.notify_one();
        }
        if should_push {
            spawn_status_push(
                &self.stop,
                &self.state,
                self.client.clone(),
                self.audit_id.clone(),
                self.node_key.clone(),
                snap,
            );
        }
    }

    async fn reset_session(&self, stage: &str) {
        let snap = {
            let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            guard.session_id.clear();
            if !stage.is_empty() {
                guard.stage = stage.to_string();
            }
            guard.last_push_at = Some(Instant::now());
            guard.last_sent_sid.clear();
            if let Some(prev) = guard.push_task.take() {
                prev.abort();
            }
            ReviewerHeartbeat {
                session_id: String::new(),
                stage: guard.stage.clone(),
            }
        };
        let _ = self.ctx.record_heartbeat(snap.clone()).await;
        let res = self
            .client
            .update_audit_run(
                &self.audit_id,
                &self.node_key,
                &UpdateAuditRunStatusRequest {
                    status: Some(ReviewAuditRunStatus::Running),
                    stage_message: snap.stage,
                    ..Default::default()
                },
                STATUS_PUSH_TIMEOUT,
            )
            .await;
        log_heartbeat_patch_result(res, &self.audit_id, &self.node_key);
    }

    async fn push_status(&self, stage: &str) {
        let snap = {
            let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if !stage.is_empty() {
                guard.stage = stage.to_string();
            }
            let state = &mut *guard;
            state.last_push_at = Some(Instant::now());
            state.last_sent_sid.clone_from(&state.session_id);
            if let Some(prev) = state.push_task.take() {
                prev.abort();
            }
            ReviewerHeartbeat {
                session_id: guard.session_id.clone(),
                stage: guard.stage.clone(),
            }
        };
        let _ = self.ctx.record_heartbeat(snap.clone()).await;
        let res = self
            .client
            .update_audit_run(
                &self.audit_id,
                &self.node_key,
                &UpdateAuditRunStatusRequest {
                    status: Some(ReviewAuditRunStatus::Running),
                    stage_message: snap.stage,
                    session_id: snap.session_id,
                    ..Default::default()
                },
                STATUS_PUSH_TIMEOUT,
            )
            .await;
        log_heartbeat_patch_result(res, &self.audit_id, &self.node_key);
    }

    async fn close(&self) {
        close_heartbeat_state(&self.stop, &self.state).await;
    }
}

struct AuditWorkspace {
    job_dir: PathBuf,
    work_dir: PathBuf,
    ref_dir: PathBuf,
    skill_dirs: Vec<PathBuf>,
    host_skills_path: PathBuf,
    host_skill_count: usize,
    has_design_doc: bool,
    has_impact_md: bool,
    bundle_count: usize,
    has_prior_triage: bool,
    injected_context: Vec<InjectedContextItem>,
    db_skill_pins: Vec<PinnedSkillDir>,
}

impl Drop for AuditWorkspace {
    fn drop(&mut self) {
        release_db_skill_pins(&self.db_skill_pins, DEFAULT_LEASE_MAX_AGE);
        if !self.job_dir.as_os_str().is_empty() {
            let _ = fs::remove_dir_all(&self.job_dir);
        }
    }
}

struct IsolatedHomeGuard {
    reviewer: &'static str,
    home: IsolatedReviewerHome,
}

impl Drop for IsolatedHomeGuard {
    fn drop(&mut self) {
        if let Err(err) = self.home.sync_back_auth() {
            tracing::warn!(
                reviewer = self.reviewer,
                error = %err,
                "failed to sync back isolated reviewer auth"
            );
        }
    }
}

struct WorkspaceRequest<'a> {
    audit_id: &'a str,
    node_key: &'a str,
    lens: &'a str,
    filter_skills: bool,
    assigned_skills: &'a [String],
}

fn spawn_cancel_bridge(
    ctx: &ActivityContext,
    shutdown: &CancellationToken,
) -> (CancellationToken, JoinHandle<()>) {
    let run_cancel = CancellationToken::new();
    let bridge_cancel = run_cancel.clone();
    let ctx_clone = ctx.clone();
    let shutdown_clone = shutdown.clone();
    let handle = tokio::spawn(async move {
        tokio::select! {
            biased;
            () = ctx_clone.cancelled() => bridge_cancel.cancel(),
            () = shutdown_clone.cancelled() => bridge_cancel.cancel(),
        }
    });
    (run_cancel, handle)
}

async fn run_reviewer_impl(
    state: &WorkerState,
    ctx: ActivityContext,
    input: ReviewerActivityInput,
) -> Result<ReviewerActivityOutput, ActivityError> {
    let kind = parse_reviewer_kind(&input.reviewer).map_err(non_retryable_invalid)?;
    let bin = state.resolved_bins.get(&kind).cloned().ok_or_else(|| {
        non_retryable_invalid(format!(
            "reviewer {:?} is not configured on this worker",
            kind.as_str()
        ))
    })?;
    let node_key = if input.node_key.trim().is_empty() {
        kind.as_str().to_string()
    } else {
        input.node_key.trim().to_string()
    };
    let lens = if input.lens.trim().is_empty() {
        lens_slug_for_node_key(&node_key)
    } else {
        input.lens.trim().to_string()
    };
    let filter_skills = !input.lens.trim().is_empty()
        && !matches!(
            node_key.as_str(),
            "codex:full" | "agy:general" | "planner" | "synthesizer"
        );

    let resume_session = load_heartbeat_session(&ctx, &input.prior_session_id);
    let hb = ActivityHeartbeater::start(
        ctx.clone(),
        state.client.clone(),
        input.audit_id.clone(),
        node_key.clone(),
        resume_session.clone(),
        "Fetching review snapshot",
    )
    .await;

    let (ws, detail) = match materialize_workspace(
        state,
        WorkspaceRequest {
            audit_id: &input.audit_id,
            node_key: &node_key,
            lens: &lens,
            filter_skills,
            assigned_skills: &input.assigned_skills,
        },
    )
    .await
    {
        Ok(res) => res,
        Err(err) => {
            hb.close().await;
            return Err(handle_reviewer_error(
                state,
                &ctx,
                &input.audit_id,
                &node_key,
                &resume_session,
                err,
                CliFailureHints::default(),
            )
            .await);
        }
    };

    let iso_home = match prepare_isolated_reviewer_env(&state.config.work_root, None, kind) {
        Ok(home) => IsolatedHomeGuard {
            reviewer: kind.as_str(),
            home,
        },
        Err(err) => {
            hb.close().await;
            return Err(handle_reviewer_error(
                state,
                &ctx,
                &input.audit_id,
                &node_key,
                &resume_session,
                WorkerError::Isolate(err),
                CliFailureHints::default(),
            )
            .await);
        }
    };

    let schema_path = ws.job_dir.join("audit_schema.json");
    if let Err(err) = write_file_atomic(
        &schema_path,
        REVIEW_AUDIT_OUTPUT_SCHEMA_JSON.as_bytes(),
        0o600,
        true,
    ) {
        hb.close().await;
        return Err(handle_reviewer_error(
            state,
            &ctx,
            &input.audit_id,
            &node_key,
            &resume_session,
            WorkerError::Io(err),
            CliFailureHints::default(),
        )
        .await);
    }
    let out_file = ws.job_dir.join("audit_output.json");

    let mut codex_profile = input.codex_profile.trim().to_string();
    if resume_session.is_empty() && kind == ReviewerKind::Codex {
        match resolve_codex_profile(
            iso_home.home.codex_profile_dir(),
            &input.reasoning_effort,
            &codex_profile,
        ) {
            Ok(profile) => codex_profile = profile,
            Err(err) => {
                hb.close().await;
                return Err(handle_reviewer_error(
                    state,
                    &ctx,
                    &input.audit_id,
                    &node_key,
                    &resume_session,
                    WorkerError::Other(err.to_string()),
                    CliFailureHints::default(),
                )
                .await);
            }
        }
    }

    let prompt_input = build_audit_prompt_input(&detail, input.mode, input.base_revision, &ws);
    let prompt = if !input.lens.trim().is_empty() && kind != ReviewerKind::Codex {
        build_specialist_audit_prompt(
            &prompt_input,
            input.lens.trim(),
            &input.focus_md,
            &input.target_bundles,
            &input.assigned_skills,
        )
    } else {
        build_audit_prompt(&prompt_input)
    };

    let stage_msg = format!("Running {node_key}");
    hb.push_status(&stage_msg).await;
    if let Err(err) = state
        .client
        .update_audit_run(
            &input.audit_id,
            &node_key,
            &UpdateAuditRunStatusRequest {
                status: Some(ReviewAuditRunStatus::Running),
                stage_message: stage_msg.clone(),
                session_id: resume_session.clone(),
                prompt_md: prompt.clone(),
                injected_context: ws.injected_context.clone(),
                ..Default::default()
            },
            PROMPT_PUSH_TIMEOUT,
        )
        .await
    {
        hb.close().await;
        return Err(handle_reviewer_error(
            state,
            &ctx,
            &input.audit_id,
            &node_key,
            &resume_session,
            WorkerError::Api(err),
            CliFailureHints::default(),
        )
        .await);
    }

    let (run_cancel, bridge) = spawn_cancel_bridge(&ctx, &state.shutdown);
    let mut opts = ReviewerRunOptions {
        reviewer: kind.as_str().to_string(),
        binary: bin,
        agy_mode: state.config.agy_mode.clone(),
        model: input.model.clone(),
        enable_subagents: input.enable_subagents,
        codex_profile: codex_profile.clone(),
        prompt,
        work_dir: ws.work_dir.clone(),
        ref_dir: ws.ref_dir.clone(),
        skill_dirs: ws.skill_dirs.clone(),
        schema_path: Some(schema_path),
        out_file: Some(out_file.clone()),
        resume_session_id: resume_session.clone(),
        env: iso_home.home.env.clone(),
        agy_sandbox_flag: state
            .config
            .agy_allow_auto_agent_mode_without_sandbox
            .clone(),
    };

    let mut run_res = run_reviewer_cli(&opts, &run_cancel, |sid, stage| {
        hb.note_progress(sid, stage);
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
        && !ctx.is_cancelled()
        && !state.shutdown.is_cancelled()
        && classify_cli_failure_hints(message, &result.stderr, &result.final_text)
            .can_fallback_to_fresh_session()
    {
        let _ = fs::remove_file(&out_file);
        hb.reset_session("Previous session unavailable; starting fresh review session")
            .await;
        if let Err(err) = iso_home.home.sync_back_auth() {
            tracing::warn!(
                reviewer = kind.as_str(),
                error = %err,
                "failed to sync back auth before fresh session fallback"
            );
        }
        if kind == ReviewerKind::Codex {
            match resolve_codex_profile(
                iso_home.home.codex_profile_dir(),
                &input.reasoning_effort,
                &codex_profile,
            ) {
                Ok(fresh_profile) => opts.codex_profile = fresh_profile,
                Err(err) => {
                    bridge.abort();
                    hb.close().await;
                    return Err(handle_reviewer_error(
                        state,
                        &ctx,
                        &input.audit_id,
                        &node_key,
                        "",
                        WorkerError::Other(err.to_string()),
                        CliFailureHints::default(),
                    )
                    .await);
                }
            }
        }
        opts.resume_session_id.clear();
        run_res = run_reviewer_cli(&opts, &run_cancel, |sid, stage| {
            hb.note_progress(sid, stage);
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

    let cli_res = match run_res {
        Ok(res) => res,
        Err(RunnerError::Cancelled) => {
            hb.close().await;
            return Err(ActivityError::cancelled());
        }
        Err(RunnerError::Exit { message, result }) => {
            let hints = classify_cli_failure_hints(&message, &result.stderr, &result.final_text);
            let detail_text = if !result.stderr.is_empty() {
                format!("{message}: {}", result.stderr)
            } else if !result.final_text.is_empty() {
                format!("{message}: {}", result.final_text)
            } else {
                message
            };
            let redacted = redact_error(&detail_text, ERROR_EXCERPT_CHARS);
            hb.close().await;
            return Err(handle_reviewer_error(
                state,
                &ctx,
                &input.audit_id,
                &node_key,
                &session_id,
                WorkerError::Other(redacted),
                hints,
            )
            .await);
        }
        Err(err) => {
            let redacted = redact_error(&err.to_string(), ERROR_EXCERPT_CHARS);
            hb.close().await;
            return Err(handle_reviewer_error(
                state,
                &ctx,
                &input.audit_id,
                &node_key,
                &session_id,
                WorkerError::Other(redacted),
                CliFailureHints::default(),
            )
            .await);
        }
    };

    let payload: ReviewerAuditPayload = match decode_structured_json(&cli_res.final_text) {
        Ok(payload) => payload,
        Err(err) => {
            let redacted = redact_error(
                &format!("{err}: {}", cli_res.final_text),
                ERROR_EXCERPT_CHARS,
            );
            hb.close().await;
            return Err(handle_reviewer_error(
                state,
                &ctx,
                &input.audit_id,
                &node_key,
                &session_id,
                WorkerError::Other(redacted),
                CliFailureHints::default(),
            )
            .await);
        }
    };
    if payload.summary_md.trim().is_empty() && payload.findings.is_none() {
        let redacted = redact_error(
            &format!(
                "reviewer returned incomplete audit payload: {}",
                cli_res.final_text
            ),
            ERROR_EXCERPT_CHARS,
        );
        hb.close().await;
        return Err(handle_reviewer_error(
            state,
            &ctx,
            &input.audit_id,
            &node_key,
            &session_id,
            WorkerError::Other(redacted),
            CliFailureHints::default(),
        )
        .await);
    }

    hb.push_status("Uploading findings").await;
    let summary_md = if payload.summary_md.trim().is_empty() {
        "Review completed.".to_string()
    } else {
        payload.summary_md.trim().to_string()
    };
    if let Err(err) = state
        .client
        .complete_audit_run(
            &input.audit_id,
            &node_key,
            &CompleteAuditRunRequest {
                session_id: session_id.clone(),
                summary_md,
                findings: payload.findings.unwrap_or_default(),
            },
        )
        .await
    {
        hb.close().await;
        return Err(handle_reviewer_error(
            state,
            &ctx,
            &input.audit_id,
            &node_key,
            &session_id,
            WorkerError::Api(err),
            CliFailureHints::default(),
        )
        .await);
    }

    hb.close().await;
    Ok(ReviewerActivityOutput {
        reviewer: kind.as_str().to_string(),
        node_key,
        session_id,
    })
}

async fn run_planner_impl(
    state: &WorkerState,
    ctx: ActivityContext,
    input: PlannerActivityInput,
) -> Result<PlannerActivityOutput, ActivityError> {
    let bin = state
        .resolved_bins
        .get(&ReviewerKind::Agy)
        .cloned()
        .ok_or_else(|| non_retryable_invalid("agy reviewer is not configured on this worker"))?;
    let model = if input.model.trim().is_empty() {
        MODEL_GEMINI_NEON_HIGH.to_string()
    } else {
        input.model.trim().to_string()
    };

    let hb = ActivityHeartbeater::start(
        ctx.clone(),
        state.client.clone(),
        input.audit_id.clone(),
        "planner".to_string(),
        String::new(),
        "Planning specialist graph",
    )
    .await;

    let (ws, detail) = match materialize_workspace(
        state,
        WorkspaceRequest {
            audit_id: &input.audit_id,
            node_key: "planner",
            lens: "",
            filter_skills: false,
            assigned_skills: &[],
        },
    )
    .await
    {
        Ok(res) => res,
        Err(err) => {
            hb.close().await;
            return Err(classify_worker_error(&ctx, err));
        }
    };

    let iso_home =
        match prepare_isolated_reviewer_env(&state.config.work_root, None, ReviewerKind::Agy) {
            Ok(home) => IsolatedHomeGuard {
                reviewer: "agy",
                home,
            },
            Err(err) => {
                hb.close().await;
                return Err(ActivityError::from(err));
            }
        };

    let schema_path = ws.job_dir.join("planner_schema.json");
    if let Err(err) = write_file_atomic(
        &schema_path,
        PLANNER_OUTPUT_SCHEMA_JSON.as_bytes(),
        0o600,
        true,
    ) {
        hb.close().await;
        return Err(ActivityError::from(err));
    }
    let out_file = ws.job_dir.join("planner_output.json");

    let prompt_input = build_audit_prompt_input(&detail, input.mode, input.base_revision, &ws);
    let prompt = build_planner_prompt(
        &prompt_input,
        &input.bundles,
        &input.candidate_skills,
        input.docs_only,
        input.non_doc_files,
        input.changed_lines,
    );
    if let Err(err) = state
        .client
        .record_audit_prompt(
            &input.audit_id,
            "planner",
            ReviewAuditPromptPhase::Planner,
            &prompt,
            &ws.injected_context,
            PROMPT_PUSH_TIMEOUT,
        )
        .await
    {
        hb.close().await;
        return Err(classify_worker_error(&ctx, WorkerError::Api(err)));
    }

    let (run_cancel, bridge) = spawn_cancel_bridge(&ctx, &state.shutdown);
    let run_res = run_reviewer_cli(
        &ReviewerRunOptions {
            reviewer: "agy".to_string(),
            binary: bin,
            agy_mode: state.config.agy_mode.clone(),
            model,
            prompt,
            work_dir: ws.work_dir.clone(),
            ref_dir: ws.ref_dir.clone(),
            skill_dirs: ws.skill_dirs.clone(),
            schema_path: Some(schema_path),
            out_file: Some(out_file),
            env: iso_home.home.env.clone(),
            agy_sandbox_flag: state
                .config
                .agy_allow_auto_agent_mode_without_sandbox
                .clone(),
            ..Default::default()
        },
        &run_cancel,
        |sid, stage| hb.note_progress(sid, stage),
    )
    .await;
    bridge.abort();
    hb.close().await;

    let cli_res = map_cli_run_result(run_res)?;
    let raw_plan: RawPlannerOutput =
        decode_structured_json(&cli_res.final_text).map_err(|err| {
            ActivityError::from(anyhow::anyhow!(
                "{}",
                redact_error(
                    &format!("{err}: {}", cli_res.final_text),
                    ERROR_EXCERPT_CHARS
                )
            ))
        })?;
    Ok(PlannerActivityOutput {
        session_id: cli_res.session_id,
        plan: raw_plan.into(),
    })
}

async fn run_synthesizer_impl(
    state: &WorkerState,
    ctx: ActivityContext,
    input: SynthesizerActivityInput,
) -> Result<SynthesizerActivityOutput, ActivityError> {
    let bin = state
        .resolved_bins
        .get(&ReviewerKind::Agy)
        .cloned()
        .ok_or_else(|| non_retryable_invalid("agy reviewer is not configured on this worker"))?;
    let model = if input.model.trim().is_empty() {
        MODEL_GEMINI_HELIUM_MEDIUM.to_string()
    } else {
        input.model.trim().to_string()
    };

    let hb = ActivityHeartbeater::start(
        ctx.clone(),
        state.client.clone(),
        input.audit_id.clone(),
        "synthesizer".to_string(),
        String::new(),
        "Synthesizing raw findings",
    )
    .await;

    let audit_detail = match state.client.get_audit(&input.audit_id).await {
        Ok(detail) => detail,
        Err(err) => {
            hb.close().await;
            return Err(classify_worker_error(&ctx, WorkerError::Api(err)));
        }
    };

    let (ws, detail) = match materialize_workspace(
        state,
        WorkspaceRequest {
            audit_id: &input.audit_id,
            node_key: "synthesizer",
            lens: "",
            filter_skills: false,
            assigned_skills: &[],
        },
    )
    .await
    {
        Ok(res) => res,
        Err(err) => {
            hb.close().await;
            return Err(classify_worker_error(&ctx, err));
        }
    };

    let iso_home =
        match prepare_isolated_reviewer_env(&state.config.work_root, None, ReviewerKind::Agy) {
            Ok(home) => IsolatedHomeGuard {
                reviewer: "agy",
                home,
            },
            Err(err) => {
                hb.close().await;
                return Err(ActivityError::from(err));
            }
        };

    let mut valid_ids = HashSet::with_capacity(audit_detail.findings.len());
    let mut raw_findings = Vec::with_capacity(audit_detail.findings.len());
    for f in &audit_detail.findings {
        valid_ids.insert(f.id);
        let node_key = if f.node_key.is_empty() {
            f.reviewer.as_str()
        } else {
            f.node_key.as_str()
        };
        raw_findings.push(RawFindingForSynthesis {
            id: f.id,
            node_key,
            reviewer: &f.reviewer,
            severity: f.severity,
            likelihood: f.likelihood,
            category: f.category,
            file_path: &f.file_path,
            side: f.side,
            start_line: f.start_line,
            end_line: f.end_line,
            code_snippet: &f.code_snippet,
            title: &f.title,
            body_md: &f.body_md,
            trigger_md: &f.trigger_md,
            anchor_verified: f.anchor_verified,
        });
    }
    let raw_json = match serde_json::to_vec_pretty(&raw_findings) {
        Ok(bytes) => bytes,
        Err(err) => {
            hb.close().await;
            return Err(ActivityError::from(err));
        }
    };
    let raw_path = ws.job_dir.join("RAW_FINDINGS.json");
    if let Err(err) = write_file_atomic(&raw_path, &raw_json, 0o600, true) {
        hb.close().await;
        return Err(ActivityError::from(err));
    }

    let schema_path = ws.job_dir.join("synthesizer_schema.json");
    if let Err(err) = write_file_atomic(
        &schema_path,
        SYNTHESIZER_OUTPUT_SCHEMA_JSON.as_bytes(),
        0o600,
        true,
    ) {
        hb.close().await;
        return Err(ActivityError::from(err));
    }
    let out_file = ws.job_dir.join("synthesizer_output.json");

    let prompt_input = build_audit_prompt_input(&detail, input.mode, input.base_revision, &ws);
    let prompt = build_synthesizer_prompt(&prompt_input, &raw_path, raw_findings.len());
    if let Err(err) = state
        .client
        .record_audit_prompt(
            &input.audit_id,
            "synthesizer",
            ReviewAuditPromptPhase::Synthesizer,
            &prompt,
            &ws.injected_context,
            PROMPT_PUSH_TIMEOUT,
        )
        .await
    {
        hb.close().await;
        return Err(classify_worker_error(&ctx, WorkerError::Api(err)));
    }

    let (run_cancel, bridge) = spawn_cancel_bridge(&ctx, &state.shutdown);
    let run_res = run_reviewer_cli(
        &ReviewerRunOptions {
            reviewer: "agy".to_string(),
            binary: bin,
            agy_mode: state.config.agy_mode.clone(),
            model,
            prompt,
            work_dir: ws.work_dir.clone(),
            ref_dir: ws.ref_dir.clone(),
            skill_dirs: ws.skill_dirs.clone(),
            schema_path: Some(schema_path),
            out_file: Some(out_file),
            env: iso_home.home.env.clone(),
            agy_sandbox_flag: state
                .config
                .agy_allow_auto_agent_mode_without_sandbox
                .clone(),
            ..Default::default()
        },
        &run_cancel,
        |sid, stage| hb.note_progress(sid, stage),
    )
    .await;
    bridge.abort();
    hb.close().await;

    let cli_res = map_cli_run_result(run_res)?;
    let mut output: SynthesizerOutput =
        decode_structured_json(&cli_res.final_text).map_err(|err| {
            ActivityError::from(anyhow::anyhow!(
                "{}",
                redact_error(
                    &format!("{err}: {}", cli_res.final_text),
                    ERROR_EXCERPT_CHARS
                )
            ))
        })?;
    if let Err(err) = validate_synthesis_finding_ids(&output, &valid_ids) {
        return Err(ActivityError::from(anyhow::anyhow!(
            "{}",
            redact_error(
                &format!("{err}: {}", cli_res.final_text),
                ERROR_EXCERPT_CHARS
            )
        )));
    }
    output.failed_message.clear();
    output.session_id = cli_res.session_id;
    Ok(SynthesizerActivityOutput { output })
}

fn validate_synthesis_finding_ids(
    synth: &SynthesizerOutput,
    valid_ids: &HashSet<i64>,
) -> Result<(), String> {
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

async fn materialize_workspace(
    state: &WorkerState,
    req: WorkspaceRequest<'_>,
) -> Result<(AuditWorkspace, ReviewDetail), WorkerError> {
    let mut attempt = 0;
    let (bundle, db_skill_pins, db_skills) = loop {
        attempt += 1;
        let bundle = state.client.get_audit_context(req.audit_id).await?;
        let filtered_skills = filter_review_skills(
            &bundle.review_skills,
            req.lens,
            req.filter_skills,
            req.assigned_skills,
        );
        match materialize_db_skills(
            &state.client,
            &state.config.work_root,
            &filtered_skills,
            DEFAULT_LEASE_MAX_AGE,
        )
        .await
        {
            Ok((pins, entries)) => break (bundle, pins, entries),
            Err(SkillCacheError::Changed(_)) if attempt == 1 => continue,
            Err(err) => return Err(WorkerError::Skills(err)),
        }
    };

    let detail = bundle.review_detail;
    let shared_review_dir = state
        .config
        .work_root
        .join(sanitize_path_token(&detail.review.id));
    let work_dir = shared_review_dir.join(format!("agent-{}", sanitize_path_token(req.node_key)));
    create_dir_all_private(&work_dir).inspect_err(|_| {
        release_db_skill_pins(&db_skill_pins, DEFAULT_LEASE_MAX_AGE);
    })?;
    let job_dir = work_dir.join(format!("job-{}", Uuid::new_v4().simple()));
    create_dir_all_private(&job_dir).inspect_err(|_| {
        release_db_skill_pins(&db_skill_pins, DEFAULT_LEASE_MAX_AGE);
    })?;

    let ref_dir = shared_review_dir.join(format!("rev-{}", detail.revision.revision));
    let review_snapshot_dir = ref_dir.join("review");
    let design_doc_md = detail.review.design_doc_md.trim();
    let impact_md = detail.revision.impact_md.trim();
    let bundled = build_review_file_bundles(&detail.files);
    let bundles_md = render_review_bundles_md(&bundled.bundles, &bundled.skipped);
    let bundles_trimmed = bundles_md.trim();
    let skill_dirs: Vec<PathBuf> = db_skill_pins.iter().map(|pin| pin.dir.clone()).collect();

    let mut injected = build_initial_injected_context(
        &bundled,
        bundles_trimmed,
        design_doc_md,
        impact_md,
        bundle.prior_audit.as_ref(),
    );

    let mut ws = AuditWorkspace {
        job_dir,
        work_dir: work_dir.clone(),
        ref_dir: ref_dir.clone(),
        skill_dirs: skill_dirs.clone(),
        host_skills_path: work_dir.join("HOST_SKILLS.md"),
        host_skill_count: db_skills.len() + 1,
        has_design_doc: !design_doc_md.is_empty(),
        has_impact_md: !impact_md.is_empty(),
        bundle_count: bundled.bundles.len(),
        has_prior_triage: bundle.prior_audit.is_some(),
        injected_context: Vec::new(),
        db_skill_pins,
    };

    let marker_path = ref_dir.join(format!(
        ".snapshot-complete-{}",
        sanitize_path_token(req.audit_id)
    ));
    let catalog_md = {
        let _guard = state.workspace_mu.lock().await;
        if !marker_path.exists() {
            write_review_snapshot_dir(&review_snapshot_dir, &detail, 0o400)?;
            if let Some(base_detail) = &bundle.base_detail {
                let _ =
                    write_review_snapshot_dir(&ref_dir.join("base_revision"), base_detail, 0o400);
            }
            write_file_atomic(&marker_path, b"", 0o600, true)?;
        }
        let catalog = materialize_instructions_and_skills(
            &work_dir,
            &review_snapshot_dir,
            &skill_dirs,
            &db_skills,
        )?;
        materialize_audit_kb_context(
            &review_snapshot_dir,
            design_doc_md,
            bundles_trimmed,
            impact_md,
            bundle.prior_audit.as_ref(),
        )?;
        catalog
    };

    injected.extend(delivered_skill_context_items(&catalog_md, &db_skills));
    ws.injected_context = injected;
    Ok((ws, detail))
}

fn filter_review_skills(
    skills: &[ReviewSkillSummary],
    lens: &str,
    filter_skills: bool,
    assigned_skills: &[String],
) -> Vec<ReviewSkillSummary> {
    if filter_skills && !assigned_skills.is_empty() {
        let wanted: HashSet<String> = assigned_skills
            .iter()
            .map(|name| name.trim().to_ascii_lowercase())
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

fn build_initial_injected_context(
    bundled: &crate::snapshot::ReviewBundles,
    bundles_md: &str,
    design_doc_md: &str,
    impact_md: &str,
    prior_audit: Option<&ReviewAuditDetailResponse>,
) -> Vec<InjectedContextItem> {
    let mut injected = Vec::new();
    if !bundles_md.is_empty() {
        let file_count: usize = bundled.bundles.iter().map(|b| b.files.len()).sum();
        injected.push(InjectedContextItem {
            name: "BUNDLES.md".to_string(),
            kind: "bundles".to_string(),
            description: format!(
                "{} logical file bundle(s) covering {file_count} file(s)",
                bundled.bundles.len()
            ),
            content_md: bundles_md.to_string(),
        });
    }
    if !design_doc_md.is_empty() {
        injected.push(InjectedContextItem {
            name: "DESIGN_DOC.md".to_string(),
            kind: "design_doc".to_string(),
            description: "Inline design document".to_string(),
            content_md: design_doc_md.to_string(),
        });
    }
    if !impact_md.is_empty() {
        injected.push(InjectedContextItem {
            name: "IMPACT.md".to_string(),
            kind: "impact".to_string(),
            description: "Untouched callers, consumers, and tests".to_string(),
            content_md: impact_md.to_string(),
        });
    }
    if let Some(prior) = prior_audit {
        let prior_md = render_prior_triage_md(prior);
        if !prior_md.trim().is_empty() {
            injected.push(InjectedContextItem {
                name: "PRIOR_TRIAGE.md".to_string(),
                kind: "prior_triage".to_string(),
                description: format!(
                    "Prior revision r{} audit triage verdicts",
                    prior.audit.revision
                ),
                content_md: prior_md.trim().to_string(),
            });
        }
    }
    injected.push(InjectedContextItem {
        name: "krakozhia".to_string(),
        kind: "skill".to_string(),
        description: "Bundled skill materialized into every reviewer workspace.".to_string(),
        content_md: KRAKOZHIA_SKILL_MD.trim().to_string(),
    });
    injected
}

fn delivered_skill_context_items(
    catalog_md: &str,
    entries: &[MaterializedSkillEntry],
) -> Vec<InjectedContextItem> {
    let mut out = Vec::with_capacity(entries.len() + 1);
    if !catalog_md.is_empty() {
        out.push(InjectedContextItem {
            name: "HOST_SKILLS.md".to_string(),
            kind: "skills_catalog".to_string(),
            description: format!("{} skill(s) available", entries.len() + 1),
            content_md: catalog_md.to_string(),
        });
    }
    for entry in entries {
        let has_overlay = !entry.overlay_md.trim().is_empty();
        let mut body = entry.description.trim().to_string();
        if !entry.path_patterns.is_empty() {
            body.push_str("\n\npath_patterns: ");
            body.push_str(&entry.path_patterns.join(", "));
        }
        if !entry.lenses.is_empty() {
            body.push_str("\n\nlenses: ");
            body.push_str(&entry.lenses.join(", "));
        }
        if has_overlay {
            body.push_str("\n\n## Overlay\n");
            body.push_str(entry.overlay_md.trim());
        }
        let hash_prefix = &entry.content_hash[..entry.content_hash.len().min(12)];
        out.push(InjectedContextItem {
            name: entry.name.clone(),
            kind: "skill".to_string(),
            description: format!("source=db hash={hash_prefix} overlay={has_overlay}"),
            content_md: body.trim().to_string(),
        });
    }
    out
}

fn build_audit_prompt_input(
    detail: &ReviewDetail,
    mode: ReviewAuditMode,
    base_revision: i32,
    ws: &AuditWorkspace,
) -> AuditPromptInput {
    let review_snapshot_dir = ws.ref_dir.join("review");
    let base_rev = if mode == ReviewAuditMode::Delta && base_revision > 0 {
        base_revision
    } else {
        0
    };
    AuditPromptInput {
        review_id: detail.review.id.clone(),
        title: detail.review.title.clone(),
        project: detail.review.project.clone(),
        repo_full_name: detail.review.repo_full_name.clone(),
        branch: detail.review.branch.clone(),
        base_ref: detail.review.base_ref.clone(),
        base_sha: detail.revision.base_sha.clone(),
        revision: detail.revision.revision,
        base_revision: base_rev,
        snapshot_dir: review_snapshot_dir.to_string_lossy().into_owned(),
        base_snapshot_dir: if base_rev > 0 {
            ws.ref_dir
                .join("base_revision")
                .to_string_lossy()
                .into_owned()
        } else {
            String::new()
        },
        bundle_count_label: if ws.bundle_count > 0 {
            ws.bundle_count.to_string()
        } else {
            String::new()
        },
        design_doc_path: if ws.has_design_doc {
            review_snapshot_dir
                .join("DESIGN_DOC.md")
                .to_string_lossy()
                .into_owned()
        } else {
            String::new()
        },
        impact_md_path: if ws.has_impact_md {
            review_snapshot_dir
                .join("IMPACT.md")
                .to_string_lossy()
                .into_owned()
        } else {
            String::new()
        },
        prior_triage_path: if ws.has_prior_triage {
            review_snapshot_dir
                .join("PRIOR_TRIAGE.md")
                .to_string_lossy()
                .into_owned()
        } else {
            String::new()
        },
        krakozhia_skill_path: review_snapshot_dir
            .join("KRAKOZHIA_SKILL.md")
            .to_string_lossy()
            .into_owned(),
        host_skill_count_label: ws.host_skill_count.to_string(),
        host_skills_path: ws.host_skills_path.to_string_lossy().into_owned(),
        skill_dirs: ws
            .skill_dirs
            .iter()
            .map(|dir| dir.to_string_lossy().into_owned())
            .collect(),
    }
}

fn resolve_codex_profile(
    codex_home: Option<&Path>,
    effort: &str,
    fallback: &str,
) -> Result<String, RunnerError> {
    let Some(dir) = codex_home else {
        return Ok(fallback.trim().to_string());
    };
    if effort.trim().is_empty() {
        return Ok(fallback.trim().to_string());
    }
    Ok(ensure_codex_effort_profile(dir, effort)?.unwrap_or_else(|| fallback.trim().to_string()))
}

fn parse_reviewer_kind(raw: &str) -> Result<ReviewerKind, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "agy" => Ok(ReviewerKind::Agy),
        "codex" => Ok(ReviewerKind::Codex),
        other => Err(format!("unsupported reviewer {other:?}")),
    }
}

fn lens_slug_for_node_key(node_key: &str) -> String {
    let clean = node_key.trim().to_ascii_lowercase();
    if clean == "codex:full" || clean == "codex" || clean.starts_with("codex:") {
        return "codex".to_string();
    }
    if let Some(lens) = clean.strip_prefix("agy:") {
        if lens == "general" {
            return String::new();
        }
        return lens.to_string();
    }
    String::new()
}

fn load_heartbeat_session(ctx: &ActivityContext, fallback: &str) -> String {
    if let Ok(Some(prev)) = ctx.heartbeat_details().deserialize::<ReviewerHeartbeat>() {
        return prev.session_id.trim().to_string();
    }
    fallback.trim().to_string()
}

fn activity_attempt_info(ctx: &ActivityContext) -> (u32, u32) {
    let info = ctx.info();
    let attempt = info.attempt.max(1);
    let max_attempts = info
        .retry_policy
        .as_ref()
        .map_or(DEFAULT_MAX_ATTEMPTS, |policy| policy.maximum_attempts());
    (attempt, max_attempts)
}

fn merge_api_hints(err: &WorkerError, mut hints: CliFailureHints) -> CliFailureHints {
    match err {
        WorkerError::Api(api_err) => {
            if api_err.is_auth_error() {
                hints.auth_expired = true;
            }
            if api_err.is_invalid_input() {
                hints.invalid_input = true;
            }
        }
        WorkerError::Snapshot(crate::snapshot::SnapshotError::InvalidPath(_))
        | WorkerError::Skills(SkillCacheError::Invalid(_)) => {
            hints.invalid_input = true;
        }
        _ => {}
    }
    hints
}

async fn handle_reviewer_error(
    state: &WorkerState,
    ctx: &ActivityContext,
    audit_id: &str,
    node_key: &str,
    session_id: &str,
    err: WorkerError,
    hints: CliFailureHints,
) -> ActivityError {
    if ctx.is_cancelled() {
        return ActivityError::cancelled();
    }
    let merged = merge_api_hints(&err, hints);
    let (attempt, max_attempts) = activity_attempt_info(ctx);
    let is_final = merged.auth_expired
        || merged.invalid_input
        || (max_attempts > 0 && attempt >= max_attempts);
    let err_msg = redact_error(&err.to_string(), ERROR_EXCERPT_CHARS);

    if is_final {
        let _ = state
            .client
            .fail_audit_run(
                audit_id,
                node_key,
                &FailAuditRunRequest {
                    session_id: session_id.to_string(),
                    error_message: err_msg.clone(),
                },
                STATUS_PUSH_TIMEOUT,
            )
            .await;
    } else {
        let res = state
            .client
            .update_audit_run(
                audit_id,
                node_key,
                &UpdateAuditRunStatusRequest {
                    status: Some(ReviewAuditRunStatus::Running),
                    stage_message: format!("Attempt {attempt} failed; retrying"),
                    session_id: session_id.to_string(),
                    ..Default::default()
                },
                STATUS_PUSH_TIMEOUT,
            )
            .await;
        log_heartbeat_patch_result(res, audit_id, node_key);
    }

    wrap_failure_error(&err_msg, merged)
}

fn classify_worker_error(ctx: &ActivityContext, err: WorkerError) -> ActivityError {
    if ctx.is_cancelled() {
        return ActivityError::cancelled();
    }
    let hints = merge_api_hints(&err, CliFailureHints::default());
    wrap_failure_error(&redact_error(&err.to_string(), ERROR_EXCERPT_CHARS), hints)
}

fn map_cli_run_result(
    res: Result<crate::runner::ReviewerCliResult, RunnerError>,
) -> Result<crate::runner::ReviewerCliResult, ActivityError> {
    match res {
        Ok(ok) => Ok(ok),
        Err(RunnerError::Cancelled) => Err(ActivityError::cancelled()),
        Err(RunnerError::Exit { message, result }) => {
            let hints = classify_cli_failure_hints(&message, &result.stderr, &result.final_text);
            let detail = if !result.stderr.is_empty() {
                format!("{message}: {}", result.stderr)
            } else if !result.final_text.is_empty() {
                format!("{message}: {}", result.final_text)
            } else {
                message
            };
            Err(wrap_failure_error(
                &redact_error(&detail, ERROR_EXCERPT_CHARS),
                hints,
            ))
        }
        Err(err) => Err(ActivityError::from(anyhow::anyhow!(
            "{}",
            redact_error(&err.to_string(), ERROR_EXCERPT_CHARS)
        ))),
    }
}

fn non_retryable_invalid(message: impl Into<String>) -> ActivityError {
    let msg = message.into();
    ActivityError::application(
        ApplicationFailure::builder(std::io::Error::new(std::io::ErrorKind::InvalidInput, msg))
            .type_name(ERR_TYPE_INVALID_INPUT.to_string())
            .non_retryable(true)
            .build(),
    )
}

fn wrap_failure_error(message: &str, hints: CliFailureHints) -> ActivityError {
    if hints.auth_expired {
        return ActivityError::application(
            ApplicationFailure::builder(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                message,
            ))
            .type_name(ERR_TYPE_AUTH_EXPIRED.to_string())
            .non_retryable(true)
            .build(),
        );
    }
    if hints.invalid_input {
        return non_retryable_invalid(message);
    }
    if let Some(delay) = hints.rate_limit_delay {
        return ActivityError::application(
            ApplicationFailure::builder(std::io::Error::other(message))
                .type_name(ERR_TYPE_RATE_LIMITED.to_string())
                .next_retry_delay(delay)
                .build(),
        );
    }
    ActivityError::from(anyhow::anyhow!("{message}"))
}

#[cfg(test)]
mod tests {
    use tokio::net::TcpListener;
    use tokio::sync::Notify;

    use super::*;

    #[tokio::test]
    async fn heartbeat_close_aborts_inflight_status_push_and_is_idempotent() {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind listener");
        let addr = listener.local_addr().expect("local addr");
        let accepted = Arc::new(Notify::new());
        let accepted_bg = Arc::clone(&accepted);
        let accept_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count_bg = Arc::clone(&accept_count);

        let server = tokio::spawn(async move {
            loop {
                let Ok((_stream, _)) = listener.accept().await else {
                    break;
                };
                count_bg.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                accepted_bg.notify_one();
                tokio::time::sleep(Duration::from_secs(10)).await;
            }
        });

        let client = ServerClient::new(format!("http://{addr}")).expect("server client");
        let stop = CancellationToken::new();
        let bg_stop = stop.clone();
        let bg_task = tokio::spawn(async move {
            bg_stop.cancelled().await;
        });
        let state = Arc::new(Mutex::new(HeartbeatState {
            session_id: "sess_1".to_string(),
            stage: "Running".to_string(),
            last_push_at: None,
            last_sent_sid: String::new(),
            push_task: None,
            bg_task: Some(bg_task),
        }));

        spawn_status_push(
            &stop,
            &state,
            client.clone(),
            "aud_1".to_string(),
            "agy:general".to_string(),
            ReviewerHeartbeat {
                session_id: "sess_1".to_string(),
                stage: "Running".to_string(),
            },
        );
        tokio::time::timeout(Duration::from_secs(2), accepted.notified())
            .await
            .expect("server accepted in-flight PATCH");

        let started = Instant::now();
        close_heartbeat_state(&stop, &state).await;
        close_heartbeat_state(&stop, &state).await;
        assert!(started.elapsed() < Duration::from_secs(1));
        assert!(stop.is_cancelled());
        {
            let guard = state.lock().unwrap_or_else(PoisonError::into_inner);
            assert!(guard.push_task.is_none());
            assert!(guard.bg_task.is_none());
        }

        // Subsequent pushes after close must be ignored.
        spawn_status_push(
            &stop,
            &state,
            client,
            "aud_1".to_string(),
            "agy:general".to_string(),
            ReviewerHeartbeat {
                session_id: "sess_2".to_string(),
                stage: "Late".to_string(),
            },
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(accept_count.load(std::sync::atomic::Ordering::SeqCst), 1);
        server.abort();
    }
}
