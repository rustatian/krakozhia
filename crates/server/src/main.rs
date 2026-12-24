//! Binary entry point for the Krakozhia HTTP/JSON, SSE, MCP, and Temporal workflow server.

use std::sync::Arc;

use anyhow::{Context, Result};
use krakozhia_api::types::WORKFLOW_QUEUE;
use krakozhia_api::url::{DEFAULT_SERVER_URL, normalize_server_url};
use krakozhia_server::events::{EventHub, WorkspaceHealthMeta};
use krakozhia_server::http::{AppState, build_router_with_shutdown};
use krakozhia_server::kb::embedder::GeminiEmbedder;
use krakozhia_server::metrics::MetricsRegistry;
use krakozhia_server::reviewwf::client::{TemporalConfig, TemporalHandle, WorkflowLauncher};
use krakozhia_server::reviewwf::service::ReviewGraphService;
use krakozhia_server::store::Store;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<()> {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt().with_env_filter(filter).init();

    let dsn = std::env::var("KRAKOZHIA_DB_DSN")
        .context("KRAKOZHIA_DB_DSN environment variable is required")?;
    let listen = env_or_default("KRAKOZHIA_LISTEN", "127.0.0.1:8080");
    let raw_public_url = env_or_default("KRAKOZHIA_PUBLIC_URL", DEFAULT_SERVER_URL);
    let public_url =
        normalize_server_url(&raw_public_url).context("invalid KRAKOZHIA_PUBLIC_URL")?;
    let temporal_address = env_trimmed("KRAKOZHIA_TEMPORAL_ADDRESS");
    let temporal_namespace = env_or_default("KRAKOZHIA_TEMPORAL_NAMESPACE", "default");
    let temporal_task_queue = env_or_default("KRAKOZHIA_TEMPORAL_TASK_QUEUE", WORKFLOW_QUEUE);
    let temporal_ui_url = env_trimmed("KRAKOZHIA_TEMPORAL_UI_URL");

    let store = Store::connect(&dsn)
        .await
        .context("failed to connect to PostgreSQL")?;
    store
        .migrate()
        .await
        .context("failed to run PostgreSQL migrations")?;

    let shutdown = CancellationToken::new();
    let temporal_handle: Option<TemporalHandle> = if temporal_address.is_empty() {
        tracing::info!("Temporal is not configured; audit workflows are disabled");
        None
    } else {
        let handle = TemporalHandle::connect(TemporalConfig {
            address: temporal_address,
            namespace: temporal_namespace.clone(),
            task_queue: temporal_task_queue,
            ui_url: temporal_ui_url.clone(),
        })
        .await
        .context("failed to connect to Temporal")?;
        Some(handle)
    };
    let launcher: Option<Arc<dyn WorkflowLauncher>> = temporal_handle
        .as_ref()
        .map(|handle| Arc::new(handle.clone()) as Arc<dyn WorkflowLauncher>);

    let version = env!("CARGO_PKG_VERSION").to_string();
    let hub = Arc::new(EventHub::with_shutdown(
        WorkspaceHealthMeta {
            version: version.clone(),
            public_url: public_url.clone(),
            temporal_ui_url: temporal_ui_url.clone(),
            temporal_enabled: launcher.is_some(),
        },
        shutdown.child_token(),
    ));
    let metrics = Arc::new(MetricsRegistry::new());
    let embedder = Arc::new(
        GeminiEmbedder::from_env().context("failed to initialize Gemini embedding client")?,
    );
    tracing::info!(
        kb_embeddings_enabled = embedder.is_configured(),
        "knowledge base embedder initialized"
    );
    let state = AppState {
        store: store.clone(),
        hub,
        metrics,
        embedder,
        launcher,
        version,
        public_url,
        temporal_ui_url,
        temporal_namespace,
    };

    let audit_publisher = state.audit_publisher();
    let router = build_router_with_shutdown(state, shutdown.clone());
    let listener = TcpListener::bind(&listen)
        .await
        .with_context(|| format!("failed to bind {listen}"))?;
    tracing::info!(address = %listen, "krakozhia-server listening");

    let signal_task = tokio::spawn(shutdown_signal(shutdown.clone()));
    let server_shutdown = shutdown.clone();
    let server_task = tokio::spawn(async move {
        let res = axum::serve(listener, router)
            .with_graceful_shutdown(server_shutdown.clone().cancelled_owned())
            .await;
        server_shutdown.cancel();
        res
    });

    // Temporal SDK worker futures are !Send, so poll the worker directly on the main task.
    if let Some(handle) = temporal_handle {
        let graph_service = Arc::new(ReviewGraphService::new(store, audit_publisher));
        if let Err(err) = handle
            .run_workflow_worker(graph_service, shutdown.cancelled())
            .await
        {
            tracing::error!(error = %err, "Temporal workflow worker stopped with error");
            shutdown.cancel();
        }
    }

    let server_result = server_task.await.context("HTTP server task panicked")?;
    signal_task.abort();
    server_result.context("HTTP server exited with error")?;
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
