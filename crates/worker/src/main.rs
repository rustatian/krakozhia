//! Binary entry point for the standalone `krakozhia-worker` Temporal reviewer worker.

use std::io::Write as _;

use anyhow::{Context, Result};
use krakozhia_worker::config::{ConfigOutcome, parse_config};
use krakozhia_worker::worker::run_workers;
use tokio_util::sync::CancellationToken;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<()> {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt().with_env_filter(filter).init();

    let cfg = match parse_config().context("failed to parse worker configuration")? {
        ConfigOutcome::Run(cfg) => *cfg,
        ConfigOutcome::Display(text) => {
            write!(std::io::stdout(), "{text}").context("failed to write help output")?;
            return Ok(());
        }
    };
    let shutdown = CancellationToken::new();
    let signal_task = tokio::spawn(shutdown_signal(shutdown.clone()));

    let res = run_workers(cfg, shutdown.clone()).await;
    shutdown.cancel();
    signal_task.abort();
    res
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
        () = ctrl_c => tracing::info!("received SIGINT, shutting down worker"),
        () = terminate => tracing::info!("received SIGTERM, shutting down worker"),
    }
    shutdown.cancel();
}
