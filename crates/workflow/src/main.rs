//! Binary entry point for the Temporal workflow host.

use anyhow::{Context, Result, anyhow};
use krakozhia_protocol::temporal::{DEFAULT_TEMPORAL_NAMESPACE, WORKFLOW_QUEUE};
use krakozhia_protocol::temporal_client::connect_temporal_client;
use krakozhia_workflow::kb_sync::KbSyncActivities;
use krakozhia_workflow::lsp_sync::LspWorkspaceActivities;
use krakozhia_workflow::review::ReviewWorkflow;
use temporalio_sdk::{Runtime, Worker, WorkerOptions};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<()> {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt().with_env_filter(filter).init();

    let address = env_non_empty("KRAKOZHIA_TEMPORAL_ADDRESS")
        .context("KRAKOZHIA_TEMPORAL_ADDRESS environment variable is required")?;
    let namespace = env_non_empty("KRAKOZHIA_TEMPORAL_NAMESPACE")
        .unwrap_or_else(|| DEFAULT_TEMPORAL_NAMESPACE.to_string());
    let task_queue = env_non_empty("KRAKOZHIA_TEMPORAL_TASK_QUEUE")
        .unwrap_or_else(|| WORKFLOW_QUEUE.to_string());
    let kb_url = env_non_empty("KRAKOZHIA_KB_URL");
    let lsp_url = env_non_empty("KRAKOZHIA_LSP_URL");

    let kb_activities = KbSyncActivities::new(kb_url.clone())
        .context("failed to build krakozhia-kb HTTP client")?;
    let lsp_activities = LspWorkspaceActivities::new(lsp_url.clone())
        .context("failed to build krakozhia-lsp HTTP client")?;

    let runtime = Runtime::from_current_tokio(Default::default())
        .map_err(|err| anyhow!("init temporal runtime: {err}"))?;
    let client = connect_temporal_client(&address, &namespace)
        .await
        .context("failed to connect to Temporal")?;
    let worker_options = WorkerOptions::new(&task_queue)
        .register_workflow::<ReviewWorkflow>()
        .map_err(|err| anyhow!("register ReviewWorkflow: {err}"))?
        .register_activities(kb_activities)
        .register_activities(lsp_activities)
        .build();
    let worker = Worker::new(&runtime, client, worker_options)
        .map_err(|err| anyhow!("create temporal worker: {err}"))?;

    tracing::info!(
        temporal_address = %address,
        temporal_namespace = %namespace,
        task_queue = %task_queue,
        kb_sync_enabled = kb_url.is_some(),
        lsp_enabled = lsp_url.is_some(),
        "krakozhia-workflow polling"
    );

    worker
        .run_until(shutdown_signal())
        .await
        .map_err(|err| anyhow!("Temporal workflow worker exited with error: {err}"))
}

fn env_non_empty(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sigterm) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sigterm.recv().await;
        } else {
            std::future::pending::<()>().await;
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => tracing::info!("received SIGINT, shutting down"),
        () = terminate => tracing::info!("received SIGTERM, shutting down"),
    }
}
