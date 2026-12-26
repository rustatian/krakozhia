mod runtime;

use std::io;

use anyhow::{Context as _, Result};
use clap::Parser;
use krakozhia_protocol::temporal::{DEFAULT_TEMPORAL_ADDRESS, DEFAULT_TEMPORAL_NAMESPACE};
use ktui::rex::RexResumeToken;
use tracing_subscriber::EnvFilter;

#[derive(Debug, Parser)]
#[command(name = "ktui", about = "Terminal workbench for Krakozhia reviews")]
struct Cli {
    /// Temporal Frontend gRPC endpoint URL.
    #[arg(
        long = "temporal-address",
        env = "KRAKOZHIA_TEMPORAL_ADDRESS",
        default_value = DEFAULT_TEMPORAL_ADDRESS
    )]
    temporal_address: String,

    /// Temporal namespace name.
    #[arg(
        long = "temporal-namespace",
        env = "KRAKOZHIA_TEMPORAL_NAMESPACE",
        default_value = DEFAULT_TEMPORAL_NAMESPACE
    )]
    temporal_namespace: String,

    /// Optional review ID to open directly on startup.
    review_id: Option<String>,
}

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(io::sink)
        .try_init();
}

fn main() -> Result<()> {
    // SAFETY: Invoked once during single-threaded startup before creating the
    // Tokio runtime, spawning threads, or spawning any child processes.
    let resume_token = unsafe { RexResumeToken::take_from_env() };
    let cli = Cli::parse();
    init_tracing();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("failed to build Tokio runtime")?;
    runtime.block_on(runtime::run(
        cli.temporal_address,
        cli.temporal_namespace,
        cli.review_id,
        resume_token,
    ))
}
