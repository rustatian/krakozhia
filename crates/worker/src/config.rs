//! CLI flags and environment configuration for `krakozhia-worker`.

use std::collections::HashMap;
use std::path::PathBuf;

use clap::Parser;
use krakozhia_protocol::temporal::{DEFAULT_TEMPORAL_NAMESPACE, REVIEW_WORKER_QUEUE};
use thiserror::Error;

const DEFAULT_WORK_ROOT: &str = "/work";
const DEFAULT_CLI_BIN: &str = "agy";
const DEFAULT_CLI_MODE: &str = "plan";
const DEFAULT_CONCURRENCY: usize = 2;
const DEFAULT_AUTH_REL_PATH: &str = ".gemini/antigravity-cli/antigravity-oauth-token";

/// Configuration validation and parsing errors.
#[derive(Debug, Error)]
pub enum ConfigError {
    /// CLI parsing error.
    #[error("{0}")]
    Parse(String),
    /// Invalid flag or environment value.
    #[error("{0}")]
    Invalid(String),
}

/// Validated vendor-agnostic worker runtime configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerConfig {
    /// Temporal frontend gRPC address.
    pub temporal_address: String,
    /// Temporal namespace.
    pub temporal_namespace: String,
    /// Temporal activity task queue watched by this worker.
    pub task_queue: String,
    /// Maximum concurrent review activities executed by this worker.
    pub concurrency: usize,
    /// Root directory for isolated homes, cached skills bundle, and job workspaces.
    pub work_root: PathBuf,
    /// Reviewer CLI executable name or absolute path.
    pub cli_bin: String,
    /// Reviewer CLI `--mode` flag value.
    pub cli_mode: String,
    /// Optional extra constant CLI arguments forwarded on every invocation.
    pub cli_extra_args: Vec<String>,
    /// Host-HOME-relative auth files symlinked into the isolated worker HOME.
    pub auth_rel_paths: Vec<String>,
    /// Optional `AGY_CLI_ALLOW_AUTO_AGENT_MODE_WITHOUT_SANDBOX` value forwarded when set.
    pub allow_sandbox_flag: Option<String>,
}

#[derive(Debug, Parser)]
#[command(
    name = "krakozhia-worker",
    about = "Standalone Temporal reviewer activity worker"
)]
struct CliArgs {
    #[arg(long)]
    temporal_address: Option<String>,
    #[arg(long)]
    temporal_namespace: Option<String>,
    #[arg(long)]
    task_queue: Option<String>,
    #[arg(long, default_value_t = DEFAULT_CONCURRENCY)]
    concurrency: usize,
    #[arg(long, default_value = DEFAULT_WORK_ROOT)]
    work_root: PathBuf,
    #[arg(long)]
    cli_bin: Option<String>,
    #[arg(long)]
    cli_mode: Option<String>,
    #[arg(long = "cli-arg", allow_hyphen_values = true)]
    cli_extra_args: Vec<String>,
    #[arg(long = "auth-rel-path")]
    auth_rel_paths: Vec<String>,
}

/// Outcome of parsing CLI arguments and environment variables.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigOutcome {
    /// Run the worker with the validated configuration.
    Run(Box<WorkerConfig>),
    /// Print help or version text to stdout and exit with code 0.
    Display(String),
}

/// Parses CLI arguments using the current process arguments and environment.
pub fn parse_config() -> Result<ConfigOutcome, ConfigError> {
    let args: Vec<String> = std::env::args().collect();
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let env: HashMap<String, String> = std::env::vars().collect();
    parse_config_from(&arg_refs, &env)
}

/// Parses CLI arguments using an explicit environment map.
pub fn parse_config_from(
    args: &[&str],
    env: &HashMap<String, String>,
) -> Result<ConfigOutcome, ConfigError> {
    let cli = match CliArgs::try_parse_from(args) {
        Ok(cli) => cli,
        Err(err) if !err.use_stderr() => {
            return Ok(ConfigOutcome::Display(err.render().to_string()));
        }
        Err(err) => return Err(ConfigError::Parse(err.to_string())),
    };

    let temporal_address = resolve_non_empty(
        cli.temporal_address.as_deref(),
        env.get("KRAKOZHIA_TEMPORAL_ADDRESS").map(String::as_str),
        "",
    );
    if temporal_address.is_empty() {
        return Err(ConfigError::Invalid(
            "temporal address is required (--temporal-address or KRAKOZHIA_TEMPORAL_ADDRESS)"
                .to_string(),
        ));
    }

    let temporal_namespace = resolve_non_empty(
        cli.temporal_namespace.as_deref(),
        env.get("KRAKOZHIA_TEMPORAL_NAMESPACE").map(String::as_str),
        DEFAULT_TEMPORAL_NAMESPACE,
    );
    let task_queue = resolve_non_empty(
        cli.task_queue.as_deref(),
        env.get("KRAKOZHIA_WORKER_TASK_QUEUE").map(String::as_str),
        REVIEW_WORKER_QUEUE,
    );
    if cli.work_root.as_os_str().is_empty() {
        return Err(ConfigError::Invalid(
            "work-root must not be empty".to_string(),
        ));
    }
    if cli.concurrency == 0 {
        return Err(ConfigError::Invalid(
            "concurrency must be positive".to_string(),
        ));
    }

    let cli_bin = resolve_non_empty(
        cli.cli_bin.as_deref(),
        env.get("KRAKOZHIA_CLI_BIN").map(String::as_str),
        DEFAULT_CLI_BIN,
    );
    let cli_mode = resolve_non_empty(
        cli.cli_mode.as_deref(),
        env.get("KRAKOZHIA_CLI_MODE").map(String::as_str),
        DEFAULT_CLI_MODE,
    );
    let cli_extra_args: Vec<String> = cli
        .cli_extra_args
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    let auth_rel_paths: Vec<String> = if cli.auth_rel_paths.is_empty() {
        vec![DEFAULT_AUTH_REL_PATH.to_string()]
    } else {
        cli.auth_rel_paths
            .into_iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect()
    };

    let allow_sandbox_flag = env
        .get("AGY_CLI_ALLOW_AUTO_AGENT_MODE_WITHOUT_SANDBOX")
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());

    Ok(ConfigOutcome::Run(Box::new(WorkerConfig {
        temporal_address,
        temporal_namespace,
        task_queue,
        concurrency: cli.concurrency,
        work_root: cli.work_root,
        cli_bin,
        cli_mode,
        cli_extra_args,
        auth_rel_paths,
        allow_sandbox_flag,
    })))
}

fn non_empty_trimmed(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then_some(trimmed)
}

fn resolve_non_empty(flag: Option<&str>, env_val: Option<&str>, default: &str) -> String {
    flag.and_then(non_empty_trimmed)
        .or_else(|| env_val.and_then(non_empty_trimmed))
        .unwrap_or(default)
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_config_supports_help_env_fallback_and_validation() {
        let empty = HashMap::new();
        assert!(matches!(
            parse_config_from(&["krakozhia-worker", "--help"], &empty),
            Ok(ConfigOutcome::Display(text)) if text.contains("krakozhia-worker")
        ));
        assert!(matches!(
            parse_config_from(&["krakozhia-worker"], &empty),
            Err(ConfigError::Invalid(msg)) if msg.contains("temporal address")
        ));

        let env = HashMap::from([
            (
                "KRAKOZHIA_TEMPORAL_ADDRESS".to_string(),
                "temporal.local:7233".to_string(),
            ),
            (
                "KRAKOZHIA_TEMPORAL_NAMESPACE".to_string(),
                "custom".to_string(),
            ),
            (
                "KRAKOZHIA_WORKER_TASK_QUEUE".to_string(),
                "custom-worker-q".to_string(),
            ),
            (
                "KRAKOZHIA_CLI_BIN".to_string(),
                "/usr/local/bin/reviewer-cli".to_string(),
            ),
            (
                "AGY_CLI_ALLOW_AUTO_AGENT_MODE_WITHOUT_SANDBOX".to_string(),
                "1".to_string(),
            ),
        ]);
        let ConfigOutcome::Run(cfg) = parse_config_from(
            &[
                "krakozhia-worker",
                "--concurrency",
                "3",
                "--cli-arg",
                "--verbose",
            ],
            &env,
        )
        .unwrap() else {
            panic!("expected ConfigOutcome::Run");
        };
        assert_eq!(cfg.temporal_address, "temporal.local:7233");
        assert_eq!(cfg.temporal_namespace, "custom");
        assert_eq!(cfg.task_queue, "custom-worker-q");
        assert_eq!(cfg.concurrency, 3);
        assert_eq!(cfg.cli_bin, "/usr/local/bin/reviewer-cli");
        assert_eq!(cfg.cli_extra_args, vec!["--verbose"]);
        assert_eq!(cfg.allow_sandbox_flag.as_deref(), Some("1"));

        assert!(matches!(
            parse_config_from(&["krakozhia-worker", "--concurrency", "0"], &env),
            Err(ConfigError::Invalid(msg)) if msg.contains("concurrency")
        ));
    }
}
