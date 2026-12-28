//! Review subcommand arguments (`push`, `watch`) over Temporal gRPC and RustFS.

mod push;
mod watch;

use anyhow::Result;
use clap::Args;
use krakozhia_protocol::error::validate_review_id;

pub(crate) use self::push::run_push;
pub(crate) use self::watch::run_watch;

#[derive(Debug, Args)]
pub(crate) struct PushArgs {
    /// Existing review ID to push revision N+1 into (auto-detected from the branch if omitted).
    pub(super) review_id: Option<String>,
    /// Base branch or ref override (defaults to origin/HEAD, main, or master).
    #[arg(long)]
    pub(super) base: Option<String>,
    /// Optional Markdown summary for revision 1 or step summary for revision N+1.
    #[arg(long)]
    pub(super) summary: Option<String>,
}

#[derive(Debug, Args)]
pub(crate) struct WatchArgs {
    /// Review identifier to watch.
    pub(super) id: String,
}

pub(super) fn parse_review_id(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    validate_review_id(trimmed)?;
    Ok(trimmed.to_string())
}
