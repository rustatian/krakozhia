mod runtime;

use std::io;

use anyhow::{Context as _, Result};
use clap::Parser;
use krakozhia_tui::rex::RexResumeToken;
use tracing_subscriber::EnvFilter;

#[derive(Debug, Parser)]
#[command(
    name = "krakozhia-tui",
    about = "Terminal workbench for Krakozhia reviews"
)]
struct Cli {
    /// Optional gRPC server URL override.
    #[arg(long)]
    grpc_url: Option<String>,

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
    runtime.block_on(runtime::run(cli.grpc_url, cli.review_id, resume_token))
}
