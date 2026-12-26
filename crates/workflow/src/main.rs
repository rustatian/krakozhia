//! Binary entry point for the always-on Temporal workflow host (`ReviewWorkflow` and `AuditPassWorkflow`).

use anyhow::{Context, Result};
use krakozhia_protocol::temporal::{DEFAULT_TEMPORAL_NAMESPACE, WORKFLOW_QUEUE};
use krakozhia_workflow::client::{TemporalConfig, TemporalHandle};
use tokio_util::sync::CancellationToken;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<()> {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt().with_env_filter(filter).init();

    let address = env_trimmed("KRAKOZHIA_TEMPORAL_ADDRESS");
    if address.is_empty() {
        anyhow::bail!("KRAKOZHIA_TEMPORAL_ADDRESS environment variable is required");
    }
    let namespace = env_or_default("KRAKOZHIA_TEMPORAL_NAMESPACE", DEFAULT_TEMPORAL_NAMESPACE);
    let task_queue = env_or_default("KRAKOZHIA_TEMPORAL_TASK_QUEUE", WORKFLOW_QUEUE);

    let handle = TemporalHandle::connect(TemporalConfig {
        address: address.clone(),
        namespace: namespace.clone(),
        task_queue: task_queue.clone(),
    })
    .await
    .context("failed to connect to Temporal")?;

    tracing::info!(
        temporal_address = %address,
        temporal_namespace = %namespace,
        task_queue = %task_queue,
        "krakozhia-workflow polling"
    );

    let shutdown = CancellationToken::new();
    let signal_task = tokio::spawn(shutdown_signal(shutdown.clone()));
    let worker_res = handle.run_workflow_worker(shutdown.cancelled()).await;
    signal_task.abort();
    worker_res.context("Temporal workflow worker exited with error")?;
    Ok(())
}

fn env_trimmed(key: &str) -> String {
    std::env::var(key)
        .map(|value| value.trim().to_string())
        .unwrap_or_default()
}

fn env_or_default(key: &str, default: &str) -> String {
    let value = env_trimmed(key);
    if value.is_empty() {
        default.to_string()
    } else {
        value
    }
}

async fn shutdown_signal(shutdown: CancellationToken) {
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
    shutdown.cancel();
}
