//! Temporal activity host and worker polling bootstrap for `krakozhia-worker`.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use krakozhia_artifacts::{ArtifactError, ArtifactStore, create_dir_all_private};
use krakozhia_protocol::audit::SpecialistLens;
use krakozhia_protocol::temporal::{
    ACTIVITY_DEDUPLICATE_FINDINGS, ACTIVITY_PLAN_REVIEW, ACTIVITY_REVIEW_CORRECTNESS_SECURITY,
    ACTIVITY_REVIEW_GENERAL, ACTIVITY_REVIEW_INFRA_OPS, ACTIVITY_REVIEW_PERFORMANCE_SYSTEMS,
    ACTIVITY_REVIEW_STANDARDS_SIMPLIFICATION, ACTIVITY_REVIEW_TESTS_VERIFICATION,
    ACTIVITY_SYNTHESIZE_FINDINGS, ACTIVITY_VERIFY_FINDINGS, DeduplicateInput, DeduplicateOutcome,
    GeneralReviewInput, PlanOutcome, PlanReviewInput, SpecialistReviewInput, StepOutcome,
    SynthesisOutcome, SynthesizeInput, VerifyBatchInput, VerifyBatchOutcome,
};
use krakozhia_protocol::temporal_client::{TemporalClientError, connect_temporal_client};
use temporalio_macros::activities;
use temporalio_sdk::activities::{ActivityContext, ActivityError};
use temporalio_sdk::runtime::worker_tuner::{FixedSizeSlotSupplier, TunerHolder};
use temporalio_sdk::{Runtime, Worker, WorkerOptions};
use thiserror::Error;

use crate::config::WorkerConfig;
use crate::skills_cache::SkillsBundleCache;

pub mod deduplicator;
pub mod planner;
pub mod specialist;
pub mod synthesizer;
pub mod verifier;

const WORKER_GRACEFUL_SHUTDOWN: Duration = Duration::from_secs(20 * 60);

/// Error returned while initializing or running Temporal worker queue pollers.
#[derive(Debug, Error)]
pub enum WorkerRunError {
    #[error("{0}")]
    Artifact(#[from] ArtifactError),
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error("reviewer executable {command:?} not found: {source}")]
    ExecutableNotFound {
        command: String,
        #[source]
        source: std::io::Error,
    },
    #[error("{0}")]
    TemporalClient(#[from] TemporalClientError),
    #[error("{0}")]
    Runtime(String),
}

/// Shared worker dependencies registered as the Temporal activity host on `REVIEW_WORKER_QUEUE`.
pub struct WorkerState {
    pub artifacts: ArtifactStore,
    pub skills_cache: SkillsBundleCache,
    pub config: WorkerConfig,
    pub resolved_bin: PathBuf,
}

#[activities]
impl WorkerState {
    #[activity(name = ACTIVITY_PLAN_REVIEW)]
    pub async fn plan_review(
        self: Arc<Self>,
        ctx: ActivityContext,
        input: PlanReviewInput,
    ) -> Result<PlanOutcome, ActivityError> {
        planner::run_plan_review(&self, ctx, input).await
    }

    #[activity(name = ACTIVITY_REVIEW_GENERAL)]
    pub async fn review_general(
        self: Arc<Self>,
        ctx: ActivityContext,
        input: GeneralReviewInput,
    ) -> Result<StepOutcome, ActivityError> {
        specialist::run_general_review(&self, ctx, input).await
    }

    #[activity(name = ACTIVITY_REVIEW_CORRECTNESS_SECURITY)]
    pub async fn review_correctness_security(
        self: Arc<Self>,
        ctx: ActivityContext,
        input: SpecialistReviewInput,
    ) -> Result<StepOutcome, ActivityError> {
        specialist::run_specialist_review(&self, ctx, SpecialistLens::CorrectnessSecurity, input)
            .await
    }

    #[activity(name = ACTIVITY_REVIEW_STANDARDS_SIMPLIFICATION)]
    pub async fn review_standards_simplification(
        self: Arc<Self>,
        ctx: ActivityContext,
        input: SpecialistReviewInput,
    ) -> Result<StepOutcome, ActivityError> {
        specialist::run_specialist_review(
            &self,
            ctx,
            SpecialistLens::StandardsSimplification,
            input,
        )
        .await
    }

    #[activity(name = ACTIVITY_REVIEW_TESTS_VERIFICATION)]
    pub async fn review_tests_verification(
        self: Arc<Self>,
        ctx: ActivityContext,
        input: SpecialistReviewInput,
    ) -> Result<StepOutcome, ActivityError> {
        specialist::run_specialist_review(&self, ctx, SpecialistLens::TestsVerification, input)
            .await
    }

    #[activity(name = ACTIVITY_REVIEW_PERFORMANCE_SYSTEMS)]
    pub async fn review_performance_systems(
        self: Arc<Self>,
        ctx: ActivityContext,
        input: SpecialistReviewInput,
    ) -> Result<StepOutcome, ActivityError> {
        specialist::run_specialist_review(&self, ctx, SpecialistLens::PerformanceSystems, input)
            .await
    }

    #[activity(name = ACTIVITY_REVIEW_INFRA_OPS)]
    pub async fn review_infra_ops(
        self: Arc<Self>,
        ctx: ActivityContext,
        input: SpecialistReviewInput,
    ) -> Result<StepOutcome, ActivityError> {
        specialist::run_specialist_review(&self, ctx, SpecialistLens::InfraOps, input).await
    }

    #[activity(name = ACTIVITY_DEDUPLICATE_FINDINGS)]
    pub async fn deduplicate_findings(
        self: Arc<Self>,
        ctx: ActivityContext,
        input: DeduplicateInput,
    ) -> Result<DeduplicateOutcome, ActivityError> {
        deduplicator::run_deduplicate_findings(&self, ctx, input).await
    }

    #[activity(name = ACTIVITY_VERIFY_FINDINGS)]
    pub async fn verify_findings(
        self: Arc<Self>,
        ctx: ActivityContext,
        input: VerifyBatchInput,
    ) -> Result<VerifyBatchOutcome, ActivityError> {
        verifier::run_verify_findings(&self, ctx, input).await
    }

    #[activity(name = ACTIVITY_SYNTHESIZE_FINDINGS)]
    pub async fn synthesize_findings(
        self: Arc<Self>,
        ctx: ActivityContext,
        input: SynthesizeInput,
    ) -> Result<SynthesisOutcome, ActivityError> {
        synthesizer::run_synthesize_findings(&self, ctx, input).await
    }
}

/// Connects to Temporal and polls the configured reviewer activity task queue until `shutdown`.
pub async fn run_workers(
    mut config: WorkerConfig,
    artifacts: ArtifactStore,
    shutdown: impl Future<Output = ()>,
) -> Result<(), WorkerRunError> {
    create_dir_all_private(&config.work_root)?;
    if !config.work_root.is_absolute() {
        config.work_root = std::env::current_dir()?.join(&config.work_root);
    }

    let prune_root = config.work_root.clone();
    let _ =
        tokio::task::spawn_blocking(move || crate::job_workspace::prune_leftover_jobs(&prune_root))
            .await;

    let resolved_bin = resolve_executable(&config.cli_bin).map_err(|source| {
        WorkerRunError::ExecutableNotFound {
            command: config.cli_bin.clone(),
            source,
        }
    })?;

    let runtime = Runtime::from_current_tokio(Default::default())
        .map_err(|err| WorkerRunError::Runtime(err.to_string()))?;
    let temporal_client =
        connect_temporal_client(&config.temporal_address, &config.temporal_namespace).await?;

    let task_queue = config.task_queue.clone();
    let cli_bin = config.cli_bin.clone();
    let concurrency = config.concurrency;
    let state = WorkerState {
        artifacts,
        skills_cache: SkillsBundleCache::new(&config.work_root),
        config,
        resolved_bin,
    };

    let tuner = TunerHolder::builder()
        .workflow_task_slot_supplier(FixedSizeSlotSupplier::new(1))
        .activity_task_slot_supplier(FixedSizeSlotSupplier::new(concurrency))
        .local_activity_task_slot_supplier(FixedSizeSlotSupplier::new(1))
        .nexus_task_slot_supplier(FixedSizeSlotSupplier::new(1))
        .build();
    let worker_options = WorkerOptions::new(task_queue.clone())
        .tuner(tuner)
        .graceful_shutdown_period(WORKER_GRACEFUL_SHUTDOWN)
        .register_activities(state)
        .build();
    let worker = Worker::new(&runtime, temporal_client, worker_options)
        .map_err(|err| WorkerRunError::Runtime(err.to_string()))?;

    tracing::info!(
        task_queue = %task_queue,
        cli_bin = %cli_bin,
        concurrency,
        "starting krakozhia-worker queue poller"
    );
    worker
        .run_until(shutdown)
        .await
        .map_err(|err| WorkerRunError::Runtime(format!("worker queue {task_queue} stopped: {err}")))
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
