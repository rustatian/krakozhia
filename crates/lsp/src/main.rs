//! Binary entry point for the `krakozhia-lsp` HTTP and MCP server.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use krakozhia_artifacts::{ArtifactStore, S3Config};
use krakozhia_lsp::config::LspConfig;
use krakozhia_lsp::http::build_router_with_shutdown;
use krakozhia_lsp::metrics::MetricsRegistry;
use krakozhia_lsp::workspace::WorkspaceManager;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use tracing_subscriber::EnvFilter;

const REAPER_INTERVAL: Duration = Duration::from_secs(60);

#[tokio::main]
async fn main() -> Result<()> {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt().with_env_filter(filter).init();

    let cfg = LspConfig::from_env().context("failed to load krakozhia-lsp config")?;
    let s3_cfg = S3Config::from_env().context("failed to load RustFS S3 config")?;
    let artifacts = ArtifactStore::from_s3(&s3_cfg).context("failed to initialize RustFS store")?;

    let shutdown = CancellationToken::new();
    let version = env!("CARGO_PKG_VERSION").to_string();
    let metrics = Arc::new(MetricsRegistry::new());
    let cfg_init = cfg.clone();
    match tokio::task::spawn_blocking(move || cfg_init.ensure_cache_dirs()).await {
        Ok(Ok(())) => {}
        Ok(Err(err)) => {
            tracing::warn!(error = %err, "failed to create krakozhia-lsp cache subdirectories");
        }
        Err(err) => {
            tracing::warn!(error = %err, "cache directory setup task failed");
        }
    }
    let manager = WorkspaceManager::new(artifacts, cfg.clone(), Arc::clone(&metrics));
    manager.load_existing_workspaces().await;

    let reaper_task = tokio::spawn(idle_reaper_loop(manager.clone(), shutdown.clone()));
    let router = build_router_with_shutdown(manager.clone(), metrics, version, shutdown.clone());
    let listener = TcpListener::bind(&cfg.listen_addr)
        .await
        .with_context(|| format!("failed to bind {}", cfg.listen_addr))?;
    tracing::info!(
        address = %cfg.listen_addr,
        cache_dir = %cfg.cache_dir.display(),
        max_jobs = cfg.max_jobs,
        "krakozhia-lsp listening"
    );

    let signal_task = tokio::spawn(shutdown_signal(shutdown.clone()));
    let server_res = axum::serve(listener, router)
        .with_graceful_shutdown(shutdown.clone().cancelled_owned())
        .await;
    shutdown.cancel();
    signal_task.abort();
    reaper_task.abort();
    manager.shutdown_all().await;
    server_res.context("HTTP server exited with error")?;
    Ok(())
}

async fn idle_reaper_loop(manager: WorkspaceManager, shutdown: CancellationToken) {
    let mut interval = tokio::time::interval(REAPER_INTERVAL);
    loop {
        tokio::select! {
            () = shutdown.cancelled() => break,
            _ = interval.tick() => {
                let reaped = manager.reap_idle_lsps().await;
                if reaped > 0 {
                    tracing::info!(reaped, "shut down idle lsp server processes");
                }
            }
        }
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
