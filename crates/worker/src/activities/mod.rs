//! Temporal activity hosts and worker polling bootstrap for `agy` and `codex`.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use futures::future::{LocalBoxFuture, try_join_all};
use krakozhia_artifacts::{ArtifactStore, create_dir_all_private};
use krakozhia_protocol::temporal::{
    ACTIVITY_RUN_PLANNER, ACTIVITY_RUN_REVIEWER, ACTIVITY_RUN_SYNTHESIZER, PlannerActivityInput,
    ReviewerActivityInput, SynthesizerActivityInput, WorkerActivityOutcome,
};
use temporalio_client::{Client, ClientOptions, Connection, ConnectionOptions, Url};
use temporalio_macros::activities;
use temporalio_sdk::activities::{ActivityContext, ActivityError};
use temporalio_sdk::runtime::worker_tuner::{FixedSizeSlotSupplier, TunerHolder};
use temporalio_sdk::{Runtime, Worker, WorkerOptions};
use tokio_util::sync::CancellationToken;

use crate::config::{ReviewerKind, WorkerConfig, reviewer_task_queue};
use crate::progress::{ProgressClient, TemporalActivityRuntime};
use crate::workspace::LocalCache;

pub mod executor;
pub mod planner;
pub mod reviewer;
pub mod synthesizer;

const WORKER_GRACEFUL_SHUTDOWN: Duration = Duration::from_secs(20 * 60);

/// Shared worker dependencies cloned into every activity invocation.
#[derive(Clone)]
pub struct WorkerState {
    /// RustFS artifact store handle.
    pub artifacts: ArtifactStore,
    /// Shared extraction cache with refcount leases.
    pub cache: LocalCache,
    /// Best-effort server progress reporter client.
    pub progress_client: Option<ProgressClient>,
    /// Validated worker runtime configuration.
    pub config: WorkerConfig,
    /// Resolved CLI binary paths per reviewer backend.
    pub resolved_bins: Arc<HashMap<ReviewerKind, PathBuf>>,
    /// Global shutdown signal token.
    pub shutdown: CancellationToken,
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
    ) -> Result<WorkerActivityOutcome, ActivityError> {
        reviewer::run_reviewer(&self.state, TemporalActivityRuntime(ctx), input).await
    }

    /// Runs the Stage 1 planner on `agy`.
    #[activity(name = ACTIVITY_RUN_PLANNER)]
    pub async fn run_planner(
        self: Arc<Self>,
        ctx: ActivityContext,
        input: PlannerActivityInput,
    ) -> Result<WorkerActivityOutcome, ActivityError> {
        planner::run_planner(&self.state, TemporalActivityRuntime(ctx), input).await
    }

    /// Runs the Stage 2 synthesizer on `agy`.
    #[activity(name = ACTIVITY_RUN_SYNTHESIZER)]
    pub async fn run_synthesizer(
        self: Arc<Self>,
        ctx: ActivityContext,
        input: SynthesizerActivityInput,
    ) -> Result<WorkerActivityOutcome, ActivityError> {
        synthesizer::run_synthesizer(&self.state, TemporalActivityRuntime(ctx), input).await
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
    ) -> Result<WorkerActivityOutcome, ActivityError> {
        reviewer::run_reviewer(&self.state, TemporalActivityRuntime(ctx), input).await
    }
}

/// Connects to Temporal and polls enabled reviewer activity queues until `shutdown`.
pub async fn run_workers(
    config: WorkerConfig,
    artifacts: ArtifactStore,
    shutdown: CancellationToken,
) -> anyhow::Result<()> {
    create_dir_all_private(&config.work_root)?;
    let work_root = if config.work_root.is_absolute() {
        config.work_root.clone()
    } else {
        std::env::current_dir()?.join(&config.work_root)
    };
    let mut cfg = config;
    cfg.work_root = work_root.clone();

    let mut resolved_bins = HashMap::with_capacity(cfg.reviewers.len());
    for &kind in &cfg.reviewers {
        let raw_cmd = match kind {
            ReviewerKind::Agy => &cfg.agy_cmd,
            ReviewerKind::Codex => &cfg.codex_cmd,
        };
        let path = resolve_executable(raw_cmd).map_err(|err| {
            anyhow::anyhow!(
                "reviewer {:?} executable {raw_cmd:?} not found: {err}",
                kind.as_str()
            )
        })?;
        resolved_bins.insert(kind, path);
    }

    let progress_client = ProgressClient::new(&cfg.server_url).ok();
    let target_str = if cfg.temporal_address.contains("://") {
        cfg.temporal_address.clone()
    } else {
        format!("http://{}", cfg.temporal_address)
    };
    let target_url = Url::from_str(&target_str)?;
    let runtime = Runtime::from_current_tokio(Default::default())?;
    let connection = Connection::connect(ConnectionOptions::new(target_url).build()).await?;
    let temporal_client = Client::new(
        connection,
        ClientOptions::new(cfg.temporal_namespace.clone()).build(),
    )?;

    let state = Arc::new(WorkerState {
        artifacts,
        cache: LocalCache::new(&work_root),
        progress_client,
        config: cfg.clone(),
        resolved_bins: Arc::new(resolved_bins),
        shutdown: shutdown.clone(),
    });

    let mut worker_futures: Vec<LocalBoxFuture<'_, Result<(), anyhow::Error>>> = Vec::new();
    for &kind in &cfg.reviewers {
        let queue = reviewer_task_queue(&cfg.reviewer_queue_prefix, kind);
        let concurrency = cfg.concurrency_for(kind);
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
