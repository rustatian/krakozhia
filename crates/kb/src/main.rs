//! Binary entry point for the Krakozhia Knowledge Base HTTP/MCP server.

use std::sync::Arc;

use anyhow::{Context, Result};
use krakozhia_kb::Store;
use krakozhia_kb::config::KbConfig;
use krakozhia_kb::embedder::GeminiEmbedder;
use krakozhia_kb::http::{AppState, build_router_with_shutdown};
use krakozhia_kb::metrics::MetricsRegistry;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<()> {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt().with_env_filter(filter).init();

    let cfg = KbConfig::from_env()?;
    let store = Store::connect(&cfg.db_dsn)
        .await
        .context("failed to connect to PostgreSQL")?;
    store
        .migrate()
        .await
        .context("failed to run PostgreSQL migrations")?;

    let shutdown = CancellationToken::new();
    let version = env!("CARGO_PKG_VERSION").to_string();
    let metrics = Arc::new(MetricsRegistry::new());
    let embedder = Arc::new(
        GeminiEmbedder::from_env().context("failed to initialize Gemini embedding client")?,
    );
    tracing::info!(
        kb_embeddings_enabled = embedder.is_configured(),
        "kb dependencies initialized"
    );

    let state = AppState {
        store,
        metrics,
        embedder,
        version,
    };

    let router = build_router_with_shutdown(state, shutdown.clone());
    let listener = TcpListener::bind(&cfg.listen_addr)
        .await
        .with_context(|| format!("failed to bind {}", cfg.listen_addr))?;
    tracing::info!(address = %cfg.listen_addr, "krakozhia-kb listening");

    let signal_task = tokio::spawn(shutdown_signal(shutdown.clone()));
    let server_res = axum::serve(listener, router)
        .with_graceful_shutdown(shutdown.clone().cancelled_owned())
        .await;
    shutdown.cancel();
    signal_task.abort();
    server_res.context("HTTP server exited with error")?;
    Ok(())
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
