//! Temporal activity hosts and worker polling bootstrap for `agy` and `codex`.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use futures::future::{LocalBoxFuture, try_join_all};
use krakozhia_artifacts::{ArtifactError, ArtifactStore, create_dir_all_private};
use krakozhia_protocol::audit::SpecialistLens;
use krakozhia_protocol::temporal::{
    ACTIVITY_CODEX_REVIEW, ACTIVITY_PLAN_REVIEW, ACTIVITY_REVIEW_CORRECTNESS_SECURITY,
    ACTIVITY_REVIEW_GENERAL, ACTIVITY_REVIEW_INFRA_OPS, ACTIVITY_REVIEW_PERFORMANCE_SYSTEMS,
    ACTIVITY_REVIEW_STANDARDS_SIMPLIFICATION, ACTIVITY_REVIEW_TESTS_VERIFICATION,
    ACTIVITY_SYNTHESIZE_FINDINGS, CodexReviewInput, GeneralReviewInput, PlanOutcome,
    PlanReviewInput, SpecialistReviewInput, StepOutcome, SynthesisOutcome, SynthesizeInput,
};
use krakozhia_protocol::temporal_client::{TemporalClientError, connect_temporal_client};
use temporalio_macros::activities;
use temporalio_sdk::activities::{ActivityContext, ActivityError};
use temporalio_sdk::runtime::worker_tuner::{FixedSizeSlotSupplier, TunerHolder};
use temporalio_sdk::{Runtime, Worker, WorkerOptions};
use thiserror::Error;
use tokio_util::sync::CancellationToken;

use crate::config::{ReviewerKind, WorkerConfig, reviewer_task_queue};
use crate::progress::TemporalActivityRuntime;
use crate::workspace::SkillsBundleCache;

pub mod codex;
pub mod planner;
pub mod specialist;
pub mod synthesizer;

const WORKER_GRACEFUL_SHUTDOWN: Duration = Duration::from_secs(20 * 60);

/// Error returned while initializing or running Temporal worker queue pollers.
#[derive(Debug, Error)]
pub enum WorkerRunError {
    /// Work root setup error.
    #[error("{0}")]
    Artifact(#[from] ArtifactError),
    /// Filesystem I/O failure.
    #[error("{0}")]
    Io(#[from] std::io::Error),
    /// Configured reviewer CLI executable could not be resolved.
    #[error("reviewer {reviewer:?} executable {command:?} not found: {source}")]
    ExecutableNotFound {
        /// Reviewer backend name.
        reviewer: &'static str,
        /// Configured command or path.
        command: String,
        /// Underlying lookup error.
        #[source]
        source: std::io::Error,
    },
    /// Temporal client connection error.
    #[error("{0}")]
    TemporalClient(#[from] TemporalClientError),
    /// Temporal SDK runtime or worker failure.
    #[error("{0}")]
    Runtime(String),
}

/// Shared worker dependencies cloned into every activity invocation.
#[derive(Clone)]
pub struct WorkerState {
    /// RustFS artifact store handle.
    pub artifacts: ArtifactStore,
    /// Single-bundle ETag-cached skills store.
    pub skills_cache: SkillsBundleCache,
    /// Validated worker runtime configuration.
    pub config: WorkerConfig,
    /// Resolved CLI binary paths per reviewer backend.
    pub resolved_bins: Arc<HashMap<ReviewerKind, PathBuf>>,
}

/// Activity host registered on `krakozhia-review-agy`.
pub struct AgyActivities {
    state: Arc<WorkerState>,
}

#[activities]
impl AgyActivities {
    /// Runs the Stage 1 planner on `agy`.
    #[activity(name = ACTIVITY_PLAN_REVIEW)]
    pub async fn plan_review(
        self: Arc<Self>,
        ctx: ActivityContext,
        input: PlanReviewInput,
    ) -> Result<PlanOutcome, ActivityError> {
        planner::run_plan_review(&self.state, TemporalActivityRuntime(ctx), input).await
    }

    /// Runs the tiny-diff general reviewer on `agy`.
    #[activity(name = ACTIVITY_REVIEW_GENERAL)]
    pub async fn review_general(
        self: Arc<Self>,
        ctx: ActivityContext,
        input: GeneralReviewInput,
    ) -> Result<StepOutcome, ActivityError> {
        specialist::run_general_review(&self.state, TemporalActivityRuntime(ctx), input).await
    }

    /// Runs the correctness and security specialist on `agy`.
    #[activity(name = ACTIVITY_REVIEW_CORRECTNESS_SECURITY)]
    pub async fn review_correctness_security(
        self: Arc<Self>,
        ctx: ActivityContext,
        input: SpecialistReviewInput,
    ) -> Result<StepOutcome, ActivityError> {
        specialist::run_specialist_review(
            &self.state,
            TemporalActivityRuntime(ctx),
            SpecialistLens::CorrectnessSecurity,
            input,
        )
        .await
    }

    /// Runs the standards and simplification specialist on `agy`.
    #[activity(name = ACTIVITY_REVIEW_STANDARDS_SIMPLIFICATION)]
    pub async fn review_standards_simplification(
        self: Arc<Self>,
        ctx: ActivityContext,
        input: SpecialistReviewInput,
    ) -> Result<StepOutcome, ActivityError> {
        specialist::run_specialist_review(
            &self.state,
            TemporalActivityRuntime(ctx),
            SpecialistLens::StandardsSimplification,
            input,
        )
        .await
    }

    /// Runs the tests and verification specialist on `agy`.
    #[activity(name = ACTIVITY_REVIEW_TESTS_VERIFICATION)]
    pub async fn review_tests_verification(
        self: Arc<Self>,
        ctx: ActivityContext,
        input: SpecialistReviewInput,
    ) -> Result<StepOutcome, ActivityError> {
        specialist::run_specialist_review(
            &self.state,
            TemporalActivityRuntime(ctx),
            SpecialistLens::TestsVerification,
            input,
        )
        .await
    }

    /// Runs the performance and systems specialist on `agy`.
    #[activity(name = ACTIVITY_REVIEW_PERFORMANCE_SYSTEMS)]
    pub async fn review_performance_systems(
        self: Arc<Self>,
        ctx: ActivityContext,
        input: SpecialistReviewInput,
    ) -> Result<StepOutcome, ActivityError> {
        specialist::run_specialist_review(
            &self.state,
            TemporalActivityRuntime(ctx),
            SpecialistLens::PerformanceSystems,
            input,
        )
        .await
    }

    /// Runs the infrastructure and operations specialist on `agy`.
    #[activity(name = ACTIVITY_REVIEW_INFRA_OPS)]
    pub async fn review_infra_ops(
        self: Arc<Self>,
        ctx: ActivityContext,
        input: SpecialistReviewInput,
    ) -> Result<StepOutcome, ActivityError> {
        specialist::run_specialist_review(
            &self.state,
            TemporalActivityRuntime(ctx),
            SpecialistLens::InfraOps,
            input,
        )
        .await
    }

    /// Runs the Stage 2 finding synthesizer on `agy`.
    #[activity(name = ACTIVITY_SYNTHESIZE_FINDINGS)]
    pub async fn synthesize_findings(
        self: Arc<Self>,
        ctx: ActivityContext,
        input: SynthesizeInput,
    ) -> Result<SynthesisOutcome, ActivityError> {
        synthesizer::run_synthesize_findings(&self.state, TemporalActivityRuntime(ctx), input).await
    }
}

/// Activity host registered on `krakozhia-review-codex`.
pub struct CodexActivities {
    state: Arc<WorkerState>,
}

#[activities]
impl CodexActivities {
    /// Runs a full independent review on `codex`.
    #[activity(name = ACTIVITY_CODEX_REVIEW)]
    pub async fn codex_review(
        self: Arc<Self>,
        ctx: ActivityContext,
        input: CodexReviewInput,
    ) -> Result<StepOutcome, ActivityError> {
        codex::run_codex_review(&self.state, TemporalActivityRuntime(ctx), input).await
    }
}

/// Connects to Temporal and polls enabled reviewer activity queues until `shutdown`.
pub async fn run_workers(
    config: WorkerConfig,
    artifacts: ArtifactStore,
    shutdown: CancellationToken,
) -> Result<(), WorkerRunError> {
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
        let path =
            resolve_executable(raw_cmd).map_err(|source| WorkerRunError::ExecutableNotFound {
                reviewer: kind.as_str(),
                command: raw_cmd.clone(),
                source,
            })?;
        resolved_bins.insert(kind, path);
    }

    let runtime = Runtime::from_current_tokio(Default::default())
        .map_err(|err| WorkerRunError::Runtime(err.to_string()))?;
    let temporal_client =
        connect_temporal_client(&cfg.temporal_address, &cfg.temporal_namespace).await?;

    let state = Arc::new(WorkerState {
        artifacts,
        skills_cache: SkillsBundleCache::new(&work_root),
        config: cfg.clone(),
        resolved_bins: Arc::new(resolved_bins),
    });

    let mut worker_futures: Vec<LocalBoxFuture<'_, Result<(), WorkerRunError>>> = Vec::new();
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
        let worker = Worker::new(&runtime, temporal_client.clone(), worker_options)
            .map_err(|err| WorkerRunError::Runtime(err.to_string()))?;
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
                return Err(WorkerRunError::Runtime(format!(
                    "worker queue {queue} stopped: {err}"
                )));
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
