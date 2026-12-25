//! Temporal client handle hosting the always-on `ReviewWorkflow` worker.

use std::future::Future;
use std::str::FromStr;
use std::sync::Arc;

use krakozhia_protocol::temporal::{DEFAULT_TEMPORAL_NAMESPACE, WORKFLOW_QUEUE};
use temporalio_client::{Client, ClientOptions, Connection, ConnectionOptions, TlsOptions, Url};
use temporalio_sdk::{Runtime, Worker, WorkerOptions};
use thiserror::Error;

use super::review::ReviewWorkflow;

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

/// Live Temporal runtime and client handle used by the server workflow worker.
#[derive(Clone)]
pub struct TemporalHandle {
    runtime: Arc<Runtime>,
    client: Client,
    task_queue: String,
}

impl TemporalHandle {
    /// Connects to Temporal using `config`.
    pub async fn connect(config: TemporalConfig) -> Result<Self, WorkflowError> {
        let addr = config.address.trim();
        if addr.is_empty() {
            return Err(WorkflowError::Other(
                "temporal address is required".to_string(),
            ));
        }
        let target_str = if addr.contains("://") {
            addr.to_string()
        } else {
            format!("http://{addr}")
        };
        let target_url = Url::from_str(&target_str)
            .map_err(|err| WorkflowError::Other(format!("invalid temporal url: {err}")))?;
        let namespace = if config.namespace.trim().is_empty() {
            DEFAULT_TEMPORAL_NAMESPACE.to_string()
        } else {
            config.namespace.trim().to_string()
        };

        let runtime = Runtime::from_current_tokio(Default::default())
            .map_err(|err| WorkflowError::Other(format!("init temporal runtime: {err}")))?;
        let conn_opts = if target_url.scheme() == "https" {
            ConnectionOptions::new(target_url)
                .tls_options(TlsOptions::default())
                .build()
        } else {
            ConnectionOptions::new(target_url).build()
        };
        let conn = Connection::connect(conn_opts)
            .await
            .map_err(|err| WorkflowError::Other(format!("connect temporal {addr}: {err}")))?;
        let client = Client::new(conn, ClientOptions::new(namespace).build())
            .map_err(|err| WorkflowError::Other(format!("create temporal client: {err}")))?;

        Ok(Self {
            runtime: Arc::new(runtime),
            client,
            task_queue: normalize_task_queue(&config.task_queue).to_string(),
        })
    }

    /// Hosts the workflow task queue worker serving only `ReviewWorkflow`.
    pub async fn run_workflow_worker(
        self,
        shutdown: impl Future<Output = ()>,
    ) -> Result<(), WorkflowError> {
        let worker_options = WorkerOptions::new(&self.task_queue)
            .register_workflow::<ReviewWorkflow>()
            .map_err(|err| WorkflowError::Other(format!("register ReviewWorkflow: {err}")))?
            .build();

        let worker = Worker::new(&self.runtime, self.client, worker_options)
            .map_err(|err| WorkflowError::Other(format!("create temporal worker: {err}")))?;
        worker
            .run_until(shutdown)
            .await
            .map_err(|err| WorkflowError::Other(format!("temporal worker stopped: {err}")))
    }
}
