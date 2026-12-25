//! Command-line client for Krakozhia Temporal-native code reviews and skills bundle uploads.

pub mod gitdiff;
pub mod review;
pub mod skills;

use std::io::Write;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use krakozhia_artifacts::{ArtifactStore, S3Config};
use krakozhia_protocol::temporal::{DEFAULT_TEMPORAL_ADDRESS, DEFAULT_TEMPORAL_NAMESPACE};
use krakozhia_protocol::temporal_client::ReviewTemporalClient;

use crate::review::ReviewCommand;
use crate::skills::SkillsCommand;

/// Default RustFS S3 endpoint on the `wodka` LAN.
pub const DEFAULT_S3_ENDPOINT: &str = "https://s3.lab.rustatian.me";

/// Execution context injected by `main` or integration tests.
pub struct RunEnv<'a> {
    /// Optional `KRAKOZHIA_TEMPORAL_ADDRESS` environment variable value.
    pub temporal_address: Option<&'a str>,
    /// Optional `KRAKOZHIA_TEMPORAL_NAMESPACE` environment variable value.
    pub temporal_namespace: Option<&'a str>,
    /// Optional `KRAKOZHIA_S3_ENDPOINT` environment variable value.
    pub s3_endpoint: Option<&'a str>,
    /// Standard output writer.
    pub stdout: &'a mut (dyn Write + Send),
    /// Standard error writer.
    pub stderr: &'a mut (dyn Write + Send),
}

#[derive(Debug, Parser)]
#[command(
    name = "krakozhia",
    about = "Temporal-native code review and skills bundle CLI",
    disable_help_subcommand = false
)]
struct Cli {
    /// Temporal Frontend gRPC endpoint override.
    #[arg(long = "temporal-address", global = true)]
    temporal_address: Option<String>,

    /// Temporal namespace override.
    #[arg(long = "temporal-namespace", global = true)]
    temporal_namespace: Option<String>,

    /// RustFS S3 endpoint override.
    #[arg(long = "s3-endpoint", global = true)]
    s3_endpoint: Option<String>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Push, triage, watch, list, and delete code reviews backed by Temporal workflows.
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

/// Parses `args` (excluding argv[0]) and runs the requested CLI command.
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

    let temporal_addr = resolve_value(
        cli.temporal_address.as_deref(),
        env.temporal_address,
        DEFAULT_TEMPORAL_ADDRESS,
    );
    let temporal_ns = resolve_value(
        cli.temporal_namespace.as_deref(),
        env.temporal_namespace,
        DEFAULT_TEMPORAL_NAMESPACE,
    );
    let s3_override = cli.s3_endpoint.as_deref().or(env.s3_endpoint);

    match cli.command {
        Command::Skills { command } => match command {
            SkillsCommand::Upload(upload_args) if upload_args.dry_run => {
                skills::execute_upload_dry_run(&upload_args, env.stdout)
            }
            SkillsCommand::Upload(upload_args) => {
                let artifacts = load_artifact_store(s3_override)?;
                skills::execute_upload(&upload_args, &artifacts, env.stdout).await
            }
        },
        Command::Review { command } => {
            let temporal = ReviewTemporalClient::connect(&temporal_addr, &temporal_ns)
                .await
                .with_context(|| format!("connect temporal {temporal_addr}"))?;
            let artifacts = if review::command_needs_s3(&command) {
                Some(load_artifact_store(s3_override)?)
            } else {
                None
            };
            review::execute(command, &temporal, artifacts.as_ref(), env.stdout).await
        }
    }
}

/// Initializes the RustFS S3 store with `DEFAULT_S3_ENDPOINT` as the endpoint fallback.
pub fn load_artifact_store(s3_endpoint_override: Option<&str>) -> Result<ArtifactStore> {
    let endpoint_fallback = s3_endpoint_override
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .unwrap_or(DEFAULT_S3_ENDPOINT)
        .to_string();
    let cfg = S3Config::from_lookup(|name| match name {
        "KRAKOZHIA_S3_ENDPOINT" => std::env::var(name)
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| Some(endpoint_fallback.clone())),
        _ => std::env::var(name).ok(),
    })
    .context("invalid KRAKOZHIA_S3_* configuration")?;
    ArtifactStore::from_s3(&cfg).context("initialize RustFS store")
}

fn resolve_value(flag: Option<&str>, env_val: Option<&str>, default: &str) -> String {
    flag.map(str::trim)
        .filter(|v| !v.is_empty())
        .or_else(|| env_val.map(str::trim).filter(|v| !v.is_empty()))
        .unwrap_or(default)
        .to_string()
}
