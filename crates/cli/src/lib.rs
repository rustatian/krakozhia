//! Command-line client for Krakozhia code reviews, review skills, and knowledge base.

pub mod client;
pub mod gitdiff;
pub mod impact;
pub mod kb;
pub mod review;
pub mod skills;

use std::fs;
use std::io::Write;
use std::path::Path;

use anyhow::Result;
use clap::{Parser, Subcommand};
use krakozhia_api::url::{default_config_candidates, resolve_server_url};
use serde::Deserialize;

use crate::client::CliClient;
use crate::kb::KbCommand;
use crate::review::ReviewCommand;
use crate::skills::SkillsCommand;

/// Execution context injected by `main` or integration tests.
pub struct RunEnv<'a> {
    /// Optional `KRAKOZHIA_URL` environment variable value.
    pub env_url: Option<&'a str>,
    /// Optional explicit config file path overriding default discovery.
    pub config_path: Option<&'a Path>,
    /// Standard output writer.
    pub stdout: &'a mut (dyn Write + Send),
    /// Standard error writer.
    pub stderr: &'a mut (dyn Write + Send),
}

#[derive(Debug, Parser)]
#[command(
    name = "krakozhia",
    about = "Code review, review skills, and knowledge base CLI",
    disable_help_subcommand = false
)]
struct Cli {
    /// Krakozhia server URL override (or health endpoint URL for healthcheck).
    #[arg(long, global = true)]
    url: Option<String>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Check the HTTP health endpoint of the krakozhia server.
    Healthcheck,
    /// Publish, list, watch, audit, and delete interactive code reviews.
    Review {
        #[command(subcommand)]
        command: ReviewCommand,
    },
    /// Sync and manage database-backed code review skills.
    Skills {
        #[command(subcommand)]
        command: SkillsCommand,
    },
    /// Manage knowledge base projects, documents, search, and benchmarks.
    Kb {
        #[command(subcommand)]
        command: KbCommand,
    },
}

#[derive(Debug, Deserialize)]
struct ClientFileConfig {
    #[serde(default)]
    source_agent: Option<String>,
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

    match cli.command {
        Command::Healthcheck => {
            let target =
                client::resolve_healthcheck_url(cli.url.as_deref(), env.env_url, env.config_path)?;
            client::healthcheck(&target).await?;
            Ok(())
        }
        Command::Review { command } => {
            if let ReviewCommand::Impact(impact_args) = command {
                return review::execute_impact(impact_args, env.stdout).await;
            }
            let base_url = resolve_server_url(cli.url.as_deref(), env.env_url, env.config_path)?;
            let api = CliClient::new(base_url)?;
            let default_agent = read_default_source_agent(env.config_path);
            review::execute(command, &api, default_agent.as_deref(), env.stdout).await
        }
        Command::Skills { command } => {
            if let SkillsCommand::Sync(sync_args) = &command
                && sync_args.dry_run
            {
                return skills::execute_dry_run_sync(sync_args, env.stdout);
            }
            let base_url = resolve_server_url(cli.url.as_deref(), env.env_url, env.config_path)?;
            let api = CliClient::new(base_url)?;
            skills::execute(command, &api, env.stdout).await
        }
        Command::Kb { command } => {
            let base_url = resolve_server_url(cli.url.as_deref(), env.env_url, env.config_path)?;
            let api = CliClient::new(base_url)?;
            kb::execute(command, &api, env.stdout).await
        }
    }
}

fn read_default_source_agent(config_path: Option<&Path>) -> Option<String> {
    let candidates = match config_path {
        Some(path) => vec![path.to_path_buf()],
        None => default_config_candidates(),
    };
    for candidate in candidates {
        let Ok(raw) = fs::read_to_string(candidate) else {
            continue;
        };
        let Ok(parsed) = serde_json::from_str::<ClientFileConfig>(&raw) else {
            continue;
        };
        if let Some(agent) = parsed
            .source_agent
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            return Some(agent.to_string());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn run_writes_help_to_stdout_and_returns_ok() {
        for flag in ["--help", "-h", "help"] {
            let args = vec![flag.to_string()];
            let mut stdout = Vec::new();
            let mut stderr = Vec::new();
            let res = {
                let mut env = RunEnv {
                    env_url: None,
                    config_path: None,
                    stdout: &mut stdout,
                    stderr: &mut stderr,
                };
                run(&args, &mut env).await
            };
            assert!(res.is_ok(), "flag {flag} failed: {res:?}");
            let out = String::from_utf8_lossy(&stdout);
            assert!(
                out.contains("Usage: krakozhia"),
                "flag {flag} missing usage in stdout: {out}"
            );
            assert!(
                stderr.is_empty(),
                "flag {flag} wrote unexpected stderr: {}",
                String::from_utf8_lossy(&stderr)
            );
        }
    }
}
