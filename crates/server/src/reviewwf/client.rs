//! Temporal client handle, workflow launcher trait, ID helpers, and worker bootstrap.

use std::fmt::Write as _;
use std::future::Future;
use std::str::FromStr;
use std::sync::Arc;

use futures::future::BoxFuture;
use krakozhia_api::types::WORKFLOW_QUEUE;
use temporalio_client::errors::{WorkflowInteractionError, WorkflowStartError};
use temporalio_client::{
    Client, ClientOptions, Connection, ConnectionOptions, UntypedWorkflow, Url,
    WorkflowCancelOptions, WorkflowIdConflictPolicy, WorkflowIdReusePolicy, WorkflowStartOptions,
    tonic,
};
use temporalio_sdk::{Runtime, Worker, WorkerOptions};
use thiserror::Error;

use super::activities::ServerActivities;
use super::service::ReviewGraphService;
use super::workflows::{
    RetryAuditNodeWorkflow, RetryAuditNodeWorkflowInput, ReviewAuditWorkflow,
    ReviewAuditWorkflowInput,
};
use crate::store::Store;

/// Error returned when launching, cancelling, or hosting Temporal audit workflows.
#[derive(Debug, Error)]
pub enum WorkflowError {
    /// A workflow execution with the same ID is already running.
    #[error("workflow is already running")]
    AlreadyRunning,
    /// The target workflow execution does not exist.
    #[error("workflow not found")]
    NotFound,
    /// Other Temporal client, runtime, or worker failure.
    #[error("{0}")]
    Other(String),
}

/// Metadata returned after starting a Temporal workflow execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartedWorkflow {
    /// Deterministic workflow identifier.
    pub workflow_id: String,
    /// Run identifier assigned by Temporal, if available.
    pub run_id: Option<String>,
}

/// Connection settings for a Temporal cluster frontend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TemporalConfig {
    /// Temporal gRPC endpoint URL (for example `http://127.0.0.1:7233` or `127.0.0.1:7233`).
    pub address: String,
    /// Temporal namespace name.
    pub namespace: String,
    /// Temporal workflow task queue name (defaults to `WORKFLOW_QUEUE` when empty).
    pub task_queue: String,
    /// Optional Temporal Web UI base URL.
    pub ui_url: String,
}

fn normalize_task_queue(raw: &str) -> &str {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        WORKFLOW_QUEUE
    } else {
        trimmed
    }
}

/// Returns the deterministic workflow ID for a bounded `ReviewAuditWorkflow`.
pub fn review_audit_workflow_id(audit_id: &str) -> String {
    format!("review-audit-{}", audit_id.trim())
}

/// Returns the deterministic workflow ID for a bounded `RetryAuditNodeWorkflow`.
pub fn retry_audit_workflow_id(audit_id: &str) -> String {
    format!("review-audit-{}-retry", audit_id.trim())
}

/// Builds start options for `ReviewAuditWorkflow`.
pub fn build_review_audit_start_options(audit_id: &str, task_queue: &str) -> WorkflowStartOptions {
    WorkflowStartOptions::new(
        normalize_task_queue(task_queue),
        review_audit_workflow_id(audit_id),
    )
    .build()
}

/// Builds start options for `RetryAuditNodeWorkflow`.
pub fn build_retry_node_start_options(audit_id: &str, task_queue: &str) -> WorkflowStartOptions {
    WorkflowStartOptions::new(
        normalize_task_queue(task_queue),
        retry_audit_workflow_id(audit_id),
    )
    .id_conflict_policy(WorkflowIdConflictPolicy::Fail)
    .id_reuse_policy(WorkflowIdReusePolicy::AllowDuplicate)
    .build()
}

/// Trait abstracting Temporal workflow launch and cancellation for testability.
pub trait WorkflowLauncher: Send + Sync {
    /// Starts a bounded `ReviewAuditWorkflow` execution.
    fn start_review_audit<'a>(
        &'a self,
        input: ReviewAuditWorkflowInput,
    ) -> BoxFuture<'a, Result<StartedWorkflow, WorkflowError>>;

    /// Starts a bounded `RetryAuditNodeWorkflow` execution.
    fn start_retry_node<'a>(
        &'a self,
        input: RetryAuditNodeWorkflowInput,
    ) -> BoxFuture<'a, Result<StartedWorkflow, WorkflowError>>;

    /// Requests cancellation of the audit and retry workflows for `audit_id`.
    fn cancel_audit_workflows<'a>(
        &'a self,
        audit_id: &'a str,
    ) -> BoxFuture<'a, Result<(), WorkflowError>>;
}

/// Live Temporal client and runtime handle used by the server and workflow worker.
#[derive(Clone)]
pub struct TemporalHandle {
    runtime: Arc<Runtime>,
    client: Client,
    task_queue: String,
    ui_url: String,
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
            "default".to_string()
        } else {
            config.namespace.trim().to_string()
        };

        let runtime = Runtime::from_current_tokio(Default::default())
            .map_err(|err| WorkflowError::Other(format!("init temporal runtime: {err}")))?;
        let conn = Connection::connect(ConnectionOptions::new(target_url).build())
            .await
            .map_err(|err| WorkflowError::Other(format!("connect temporal {addr}: {err}")))?;
        let client = Client::new(conn, ClientOptions::new(namespace).build())
            .map_err(|err| WorkflowError::Other(format!("create temporal client: {err}")))?;

        Ok(Self::from_parts(
            Arc::new(runtime),
            client,
            config.task_queue,
            config.ui_url,
        ))
    }

    /// Constructs a handle from an existing SDK runtime and client.
    pub fn from_parts(
        runtime: Arc<Runtime>,
        client: Client,
        task_queue: String,
        ui_url: String,
    ) -> Self {
        Self {
            runtime,
            client,
            task_queue: normalize_task_queue(&task_queue).to_string(),
            ui_url: ui_url.trim().trim_end_matches('/').to_string(),
        }
    }

    /// Returns the configured Temporal workflow task queue name.
    pub fn task_queue(&self) -> &str {
        &self.task_queue
    }

    /// Returns a reference to the underlying Temporal client.
    pub fn client(&self) -> &Client {
        &self.client
    }

    /// Builds a Temporal Web UI URL for one workflow execution when `ui_url` is configured.
    pub fn workflow_url(&self, workflow_id: &str, run_id: &str) -> String {
        let wf = workflow_id.trim();
        if self.ui_url.is_empty() || wf.is_empty() {
            return String::new();
        }
        let ns = self.client.options().namespace.as_str();
        let ns_encoded = encode_path_segment(if ns.is_empty() { "default" } else { ns });
        let wf_encoded = encode_path_segment(wf);
        let rid = run_id.trim();
        if !rid.is_empty() {
            format!(
                "{}/namespaces/{ns_encoded}/workflows/{wf_encoded}/{}/history",
                self.ui_url,
                encode_path_segment(rid)
            )
        } else {
            format!(
                "{}/namespaces/{ns_encoded}/workflows/{wf_encoded}",
                self.ui_url
            )
        }
    }

    /// Hosts the configured workflow task queue worker serving server activities and bounded review workflows.
    pub async fn run_workflow_worker(
        self,
        _store: Store,
        graph_service: Arc<ReviewGraphService>,
        shutdown: impl Future<Output = ()>,
    ) -> Result<(), WorkflowError> {
        let worker_options = WorkerOptions::new(&self.task_queue)
            .register_activities(ServerActivities::new(graph_service))
            .register_workflow::<ReviewAuditWorkflow>()
            .map_err(|err| WorkflowError::Other(format!("register ReviewAuditWorkflow: {err}")))?
            .register_workflow::<RetryAuditNodeWorkflow>()
            .map_err(|err| WorkflowError::Other(format!("register RetryAuditNodeWorkflow: {err}")))?
            .build();

        let worker = Worker::new(&self.runtime, self.client, worker_options)
            .map_err(|err| WorkflowError::Other(format!("create temporal worker: {err}")))?;
        worker
            .run_until(shutdown)
            .await
            .map_err(|err| WorkflowError::Other(format!("temporal worker stopped: {err}")))
    }
}

fn map_start_error(err: WorkflowStartError) -> WorkflowError {
    match err {
        WorkflowStartError::AlreadyStarted { .. } => WorkflowError::AlreadyRunning,
        other => WorkflowError::Other(other.to_string()),
    }
}

fn is_ignorable_cancel_error(err: &WorkflowInteractionError) -> bool {
    match err {
        WorkflowInteractionError::NotFound(_) => true,
        WorkflowInteractionError::Rpc(status) => {
            if status.code() == tonic::Code::NotFound {
                return true;
            }
            let msg = status.message().to_ascii_lowercase();
            msg.contains("already requested")
                || msg.contains("already completed")
                || msg.contains("already closed")
        }
        _ => false,
    }
}

fn encode_path_segment(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

impl WorkflowLauncher for TemporalHandle {
    fn start_review_audit<'a>(
        &'a self,
        input: ReviewAuditWorkflowInput,
    ) -> BoxFuture<'a, Result<StartedWorkflow, WorkflowError>> {
        Box::pin(async move {
            let opts = build_review_audit_start_options(&input.audit_id, &self.task_queue);
            let workflow_id = opts.workflow_id.clone();
            let handle = self
                .client
                .start_workflow(ReviewAuditWorkflow, input, opts)
                .await
                .map_err(map_start_error)?;
            Ok(StartedWorkflow {
                workflow_id,
                run_id: handle.run_id().map(str::to_owned),
            })
        })
    }

    fn start_retry_node<'a>(
        &'a self,
        input: RetryAuditNodeWorkflowInput,
    ) -> BoxFuture<'a, Result<StartedWorkflow, WorkflowError>> {
        Box::pin(async move {
            let opts = build_retry_node_start_options(&input.audit_id, &self.task_queue);
            let workflow_id = opts.workflow_id.clone();
            let handle = self
                .client
                .start_workflow(RetryAuditNodeWorkflow, input, opts)
                .await
                .map_err(map_start_error)?;
            Ok(StartedWorkflow {
                workflow_id,
                run_id: handle.run_id().map(str::to_owned),
            })
        })
    }

    fn cancel_audit_workflows<'a>(
        &'a self,
        audit_id: &'a str,
    ) -> BoxFuture<'a, Result<(), WorkflowError>> {
        Box::pin(async move {
            for wf_id in [
                review_audit_workflow_id(audit_id),
                retry_audit_workflow_id(audit_id),
            ] {
                let handle = self.client.get_workflow_handle::<UntypedWorkflow>(wf_id);
                if let Err(err) = handle.cancel(WorkflowCancelOptions::default()).await
                    && !is_ignorable_cancel_error(&err)
                {
                    return Err(WorkflowError::Other(err.to_string()));
                }
            }
            Ok(())
        })
    }
}
