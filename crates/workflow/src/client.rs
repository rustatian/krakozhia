//! Temporal client handle hosting the always-on workflow worker (`ReviewWorkflow` and `AuditPassWorkflow`).

use std::future::Future;
use std::sync::Arc;

use krakozhia_protocol::temporal::WORKFLOW_QUEUE;
use krakozhia_protocol::temporal_client::connect_temporal_client;
use temporalio_client::Client;
use temporalio_sdk::{Runtime, Worker, WorkerOptions};
use thiserror::Error;

use crate::audit_pass::AuditPassWorkflow;
use crate::review::ReviewWorkflow;

/// Error returned when connecting to Temporal or running the workflow worker.
#[derive(Debug, Error)]
pub enum WorkflowError {
    /// Temporal client, runtime, or worker failure.
    #[error("{0}")]
    Other(String),
}

/// Connection settings for a Temporal cluster frontend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TemporalConfig {
    /// Temporal gRPC endpoint URL.
    pub address: String,
    /// Temporal namespace name.
    pub namespace: String,
    /// Temporal workflow task queue name (defaults to `WORKFLOW_QUEUE` when empty).
    pub task_queue: String,
}

fn normalize_task_queue(raw: &str) -> &str {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        WORKFLOW_QUEUE
    } else {
        trimmed
    }
}

/// Live Temporal runtime and client handle used by the workflow worker process.
#[derive(Clone)]
pub struct TemporalHandle {
    runtime: Arc<Runtime>,
    client: Client,
    task_queue: String,
}

impl TemporalHandle {
    /// Connects to Temporal using `config`.
    pub async fn connect(config: TemporalConfig) -> Result<Self, WorkflowError> {
        let runtime = Runtime::from_current_tokio(Default::default())
            .map_err(|err| WorkflowError::Other(format!("init temporal runtime: {err}")))?;
        let client = connect_temporal_client(&config.address, &config.namespace)
            .await
            .map_err(|err| WorkflowError::Other(err.to_string()))?;

        Ok(Self {
            runtime: Arc::new(runtime),
            client,
            task_queue: normalize_task_queue(&config.task_queue).to_string(),
        })
    }

    /// Hosts the workflow task queue worker serving `ReviewWorkflow` and `AuditPassWorkflow`.
    pub async fn run_workflow_worker(
        self,
        shutdown: impl Future<Output = ()>,
    ) -> Result<(), WorkflowError> {
        let worker_options = WorkerOptions::new(&self.task_queue)
            .register_workflow::<ReviewWorkflow>()
            .map_err(|err| WorkflowError::Other(format!("register ReviewWorkflow: {err}")))?
            .register_workflow::<AuditPassWorkflow>()
            .map_err(|err| WorkflowError::Other(format!("register AuditPassWorkflow: {err}")))?
            .build();

        let worker = Worker::new(&self.runtime, self.client, worker_options)
            .map_err(|err| WorkflowError::Other(format!("create temporal worker: {err}")))?;
        worker
            .run_until(shutdown)
            .await
            .map_err(|err| WorkflowError::Other(format!("temporal worker stopped: {err}")))
    }
}
