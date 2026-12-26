//! Temporal activity host and worker polling bootstrap for `krakozhia-worker`.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use krakozhia_artifacts::{ArtifactError, ArtifactStore, create_dir_all_private};
use krakozhia_protocol::audit::SpecialistLens;
use krakozhia_protocol::temporal::{
    ACTIVITY_PLAN_REVIEW, ACTIVITY_REVIEW_CORRECTNESS_SECURITY, ACTIVITY_REVIEW_GENERAL,
    ACTIVITY_REVIEW_INFRA_OPS, ACTIVITY_REVIEW_PERFORMANCE_SYSTEMS,
    ACTIVITY_REVIEW_STANDARDS_SIMPLIFICATION, ACTIVITY_REVIEW_TESTS_VERIFICATION,
    ACTIVITY_SYNTHESIZE_FINDINGS, GeneralReviewInput, PlanOutcome, PlanReviewInput,
    SpecialistReviewInput, StepOutcome, SynthesisOutcome, SynthesizeInput,
};
use krakozhia_protocol::temporal_client::{TemporalClientError, connect_temporal_client};
use temporalio_macros::activities;
use temporalio_sdk::activities::{ActivityContext, ActivityError};
use temporalio_sdk::runtime::worker_tuner::{FixedSizeSlotSupplier, TunerHolder};
use temporalio_sdk::{Runtime, Worker, WorkerOptions};
use thiserror::Error;
use tokio_util::sync::CancellationToken;

use crate::config::WorkerConfig;
use crate::progress::TemporalActivityRuntime;
use crate::skills_cache::SkillsBundleCache;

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
    #[error("reviewer executable {command:?} not found: {source}")]
    ExecutableNotFound {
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
    /// Resolved reviewer CLI binary path.
    pub resolved_bin: PathBuf,
}

/// Activity host registered on `REVIEW_WORKER_QUEUE`.
pub struct ReviewActivities {
    state: Arc<WorkerState>,
}

#[activities]
impl ReviewActivities {
    /// Runs the Stage 1 specialist planner.
    #[activity(name = ACTIVITY_PLAN_REVIEW)]
    pub async fn plan_review(
        self: Arc<Self>,
        ctx: ActivityContext,
        input: PlanReviewInput,
    ) -> Result<PlanOutcome, ActivityError> {
        planner::run_plan_review(&self.state, TemporalActivityRuntime(ctx), input).await
    }

    /// Runs the tiny-diff or fallback general reviewer.
    #[activity(name = ACTIVITY_REVIEW_GENERAL)]
    pub async fn review_general(
        self: Arc<Self>,
        ctx: ActivityContext,
        input: GeneralReviewInput,
    ) -> Result<StepOutcome, ActivityError> {
        specialist::run_general_review(&self.state, TemporalActivityRuntime(ctx), input).await
    }

    /// Runs the correctness and security specialist.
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

    /// Runs the standards and simplification specialist.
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

    /// Runs the tests and verification specialist.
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

    /// Runs the performance and systems specialist.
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

    /// Runs the infrastructure and operations specialist.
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

    /// Runs the Stage 2 finding synthesizer.
    #[activity(name = ACTIVITY_SYNTHESIZE_FINDINGS)]
    pub async fn synthesize_findings(
        self: Arc<Self>,
        ctx: ActivityContext,
        input: SynthesizeInput,
    ) -> Result<SynthesisOutcome, ActivityError> {
        synthesizer::run_synthesize_findings(&self.state, TemporalActivityRuntime(ctx), input).await
    }
}

/// Connects to Temporal and polls the configured reviewer activity task queue until `shutdown`.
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

    let prune_root = work_root.clone();
    let _ =
        tokio::task::spawn_blocking(move || crate::job_workspace::prune_leftover_jobs(&prune_root))
            .await;

    let resolved_bin =
        resolve_executable(&cfg.cli_bin).map_err(|source| WorkerRunError::ExecutableNotFound {
            command: cfg.cli_bin.clone(),
            source,
        })?;

    let runtime = Runtime::from_current_tokio(Default::default())
        .map_err(|err| WorkerRunError::Runtime(err.to_string()))?;
    let temporal_client =
        connect_temporal_client(&cfg.temporal_address, &cfg.temporal_namespace).await?;

    let state = Arc::new(WorkerState {
        artifacts,
        skills_cache: SkillsBundleCache::new(&work_root),
        config: cfg.clone(),
        resolved_bin,
    });

    let tuner = TunerHolder::builder()
        .workflow_task_slot_supplier(FixedSizeSlotSupplier::new(1))
        .activity_task_slot_supplier(FixedSizeSlotSupplier::new(cfg.concurrency))
        .local_activity_task_slot_supplier(FixedSizeSlotSupplier::new(1))
        .nexus_task_slot_supplier(FixedSizeSlotSupplier::new(1))
        .build();
    let worker_options = WorkerOptions::new(cfg.task_queue.clone())
        .tuner(tuner)
        .graceful_shutdown_period(WORKER_GRACEFUL_SHUTDOWN)
        .register_activities(ReviewActivities { state })
        .build();
    let worker = Worker::new(&runtime, temporal_client, worker_options)
        .map_err(|err| WorkerRunError::Runtime(err.to_string()))?;

    tracing::info!(
        task_queue = %cfg.task_queue,
        cli_bin = %cfg.cli_bin,
        concurrency = cfg.concurrency,
        "starting krakozhia-worker queue poller"
    );
    worker.run_until(shutdown.cancelled()).await.map_err(|err| {
        WorkerRunError::Runtime(format!("worker queue {} stopped: {err}", cfg.task_queue))
    })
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
