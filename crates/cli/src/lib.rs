//! Command-line client for Krakozhia code reviews and skills bundle uploads.

pub mod gitdiff;
mod review;
mod skills;

use std::io::Write;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use krakozhia_artifacts::{ArtifactStore, S3Config};
use krakozhia_protocol::temporal::{
    DEFAULT_TEMPORAL_ADDRESS, DEFAULT_TEMPORAL_NAMESPACE, WORKFLOW_QUEUE,
};
use krakozhia_protocol::temporal_client::ReviewTemporalClient;

use crate::review::ReviewCommand;
use crate::skills::SkillsCommand;

const DEFAULT_S3_ENDPOINT: &str = "https://s3.lab.rustatian.me";

/// Execution context injected by `main` or integration tests.
pub struct RunEnv<'a> {
    pub temporal_address: Option<&'a str>,
    pub temporal_namespace: Option<&'a str>,
    pub temporal_task_queue: Option<&'a str>,
    pub s3_endpoint: Option<&'a str>,
    pub stdout: &'a mut (dyn Write + Send),
}

#[derive(Debug, Parser)]
#[command(
    name = "krakozhia",
    about = "Temporal-native code review and skills bundle CLI"
)]
struct Cli {
    /// Temporal Frontend gRPC endpoint override.
    #[arg(long = "temporal-address", global = true)]
    temporal_address: Option<String>,

    /// Temporal namespace override.
    #[arg(long = "temporal-namespace", global = true)]
    temporal_namespace: Option<String>,

    /// Temporal workflow task queue override.
    #[arg(long = "temporal-task-queue", global = true)]
    temporal_task_queue: Option<String>,

    /// RustFS S3 endpoint override.
    #[arg(long = "s3-endpoint", global = true)]
    s3_endpoint: Option<String>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Push, triage, watch, and list code reviews backed by Temporal workflows.
    Review {
        #[command(subcommand)]
        command: ReviewCommand,
    },
    /// Package and upload the single review skills bundle to RustFS.
    Skills {
        #[command(subcommand)]
        command: SkillsCommand,
    },
}

/// Parses `args` without `argv[0]` and runs the requested CLI command.
pub async fn run(args: &[String], env: &mut RunEnv<'_>) -> Result<()> {
    let iter = std::iter::once("krakozhia").chain(args.iter().map(String::as_str));
    let cli = match Cli::try_parse_from(iter) {
        Ok(cli) => cli,
        Err(err) if !err.use_stderr() => {
            write!(env.stdout, "{}", err.render())?;
            return Ok(());
        }
        Err(err) => return Err(err.into()),
    };

    let temporal_addr = resolve_optional(cli.temporal_address.as_deref(), env.temporal_address)
        .unwrap_or(DEFAULT_TEMPORAL_ADDRESS);
    let temporal_ns = resolve_optional(cli.temporal_namespace.as_deref(), env.temporal_namespace)
        .unwrap_or(DEFAULT_TEMPORAL_NAMESPACE);
    let temporal_task_queue =
        resolve_optional(cli.temporal_task_queue.as_deref(), env.temporal_task_queue)
            .unwrap_or(WORKFLOW_QUEUE);
    let s3_override = resolve_optional(cli.s3_endpoint.as_deref(), env.s3_endpoint);

    match cli.command {
        Command::Skills {
            command: SkillsCommand::Upload(upload_args),
        } => {
            let artifacts = (!upload_args.dry_run)
                .then(|| load_artifact_store(s3_override))
                .transpose()?;
            skills::execute_upload(&upload_args, artifacts.as_ref(), env.stdout).await
        }
        Command::Review { command } => {
            let temporal = ReviewTemporalClient::connect(temporal_addr, temporal_ns)
                .await
                .with_context(|| format!("connect temporal {temporal_addr}"))?;
            let artifacts = matches!(command, ReviewCommand::Push(_))
                .then(|| load_artifact_store(s3_override))
                .transpose()?;
            review::execute(
                command,
                &temporal,
                temporal_task_queue,
                artifacts.as_ref(),
                env.stdout,
            )
            .await
        }
    }
}

pub(crate) fn non_empty(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|v| !v.is_empty())
}

fn load_artifact_store(s3_endpoint_override: Option<&str>) -> Result<ArtifactStore> {
    let cfg = resolve_s3_config(s3_endpoint_override, |name| std::env::var(name).ok())?;
    ArtifactStore::from_s3(&cfg).context("initialize RustFS store")
}

/// Resolves `S3Config` using flag override, then `KRAKOZHIA_S3_ENDPOINT`, then `DEFAULT_S3_ENDPOINT`.
fn resolve_s3_config(
    s3_endpoint_override: Option<&str>,
    lookup: impl Fn(&str) -> Option<String>,
) -> Result<S3Config> {
    let explicit = non_empty(s3_endpoint_override);
    S3Config::from_lookup(|name| match name {
        "KRAKOZHIA_S3_ENDPOINT" => explicit
            .map(str::to_string)
            .or_else(|| lookup(name).filter(|v| !v.trim().is_empty()))
            .or_else(|| Some(DEFAULT_S3_ENDPOINT.to_string())),
        _ => lookup(name),
    })
    .context("invalid KRAKOZHIA_S3_* configuration")
}

fn resolve_optional<'a>(flag: Option<&'a str>, env_val: Option<&'a str>) -> Option<&'a str> {
    non_empty(flag).or_else(|| non_empty(env_val))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_s3_config_prefers_flag_over_env_over_default() {
        let base_lookup = |env_ep: Option<&str>| {
            let owned = env_ep.map(str::to_string);
            move |key: &str| match key {
                "KRAKOZHIA_S3_ENDPOINT" => owned.clone(),
                "KRAKOZHIA_S3_ACCESS_KEY" => Some("ak".to_string()),
                "KRAKOZHIA_S3_SECRET_KEY" => Some("sk".to_string()),
                _ => None,
            }
        };

        let flag_wins = resolve_s3_config(
            resolve_optional(Some("https://flag.example"), Some("https://env.example")),
            base_lookup(Some("https://env.example")),
        )
        .unwrap();
        assert_eq!(flag_wins.endpoint, "https://flag.example");

        let empty_flag_falls_back_to_env = resolve_s3_config(
            resolve_optional(Some("   "), Some("https://env.example")),
            base_lookup(Some("https://env.example")),
        )
        .unwrap();
        assert_eq!(empty_flag_falls_back_to_env.endpoint, "https://env.example");

        let default_used = resolve_s3_config(None, base_lookup(None)).unwrap();
        assert_eq!(default_used.endpoint, DEFAULT_S3_ENDPOINT);
    }
}
