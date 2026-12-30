//! CLI flags and environment configuration for `krakozhia-worker`.

use std::collections::HashMap;
use std::path::PathBuf;

use clap::Parser;
use krakozhia_protocol::lsp::normalize_lsp_base_url;
use krakozhia_protocol::temporal::{DEFAULT_TEMPORAL_NAMESPACE, REVIEW_WORKER_QUEUE};
use thiserror::Error;

const DEFAULT_WORK_ROOT: &str = "/work";
const DEFAULT_CLI_BIN: &str = "agy";
const DEFAULT_CLI_MODE: &str = "plan";
const DEFAULT_CONCURRENCY: usize = 1;

/// Configuration validation and parsing errors.
#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("{0}")]
    Parse(String),
    #[error("{0}")]
    Invalid(String),
}

/// Validated vendor-agnostic worker runtime configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerConfig {
    pub temporal_address: String,
    pub temporal_namespace: String,
    pub task_queue: String,
    pub concurrency: usize,
    pub work_root: PathBuf,
    pub cli_bin: String,
    pub cli_mode: String,
    pub cli_extra_args: Vec<String>,
    pub lsp_url: Option<String>,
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
    #[arg(long)]
    lsp_url: Option<String>,
}

/// Outcome of parsing CLI arguments and environment variables.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigOutcome {
    Run(Box<WorkerConfig>),
    /// Prints help or version text to stdout and exits with code 0.
    Display(String),
}

/// Parses CLI arguments using the current process arguments and environment.
pub fn parse_config() -> Result<ConfigOutcome, ConfigError> {
    let args: Vec<String> = std::env::args().collect();
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let env: HashMap<String, String> = std::env::vars().collect();
    parse_config_from(&arg_refs, &env)
}

fn parse_config_from(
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
        env,
        "KRAKOZHIA_TEMPORAL_ADDRESS",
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
        env,
        "KRAKOZHIA_TEMPORAL_NAMESPACE",
        DEFAULT_TEMPORAL_NAMESPACE,
    );
    let task_queue = resolve_non_empty(
        cli.task_queue.as_deref(),
        env,
        "KRAKOZHIA_WORKER_TASK_QUEUE",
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
        env,
        "KRAKOZHIA_CLI_BIN",
        DEFAULT_CLI_BIN,
    );
    let cli_mode = resolve_non_empty(
        cli.cli_mode.as_deref(),
        env,
        "KRAKOZHIA_CLI_MODE",
        DEFAULT_CLI_MODE,
    );
    let cli_extra_args: Vec<String> = cli
        .cli_extra_args
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    let lsp_url_raw = resolve_non_empty(cli.lsp_url.as_deref(), env, "KRAKOZHIA_LSP_URL", "");
    let lsp_url = if lsp_url_raw.is_empty() {
        None
    } else {
        Some(
            normalize_lsp_base_url(&lsp_url_raw)
                .map_err(|err| ConfigError::Invalid(err.message))?,
        )
    };

    Ok(ConfigOutcome::Run(Box::new(WorkerConfig {
        temporal_address,
        temporal_namespace,
        task_queue,
        concurrency: cli.concurrency,
        work_root: cli.work_root,
        cli_bin,
        cli_mode,
        cli_extra_args,
        lsp_url,
    })))
}

fn non_empty_trimmed(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then_some(trimmed)
}

fn resolve_non_empty(
    flag: Option<&str>,
    env: &HashMap<String, String>,
    env_key: &str,
    default: &str,
) -> String {
    flag.and_then(non_empty_trimmed)
        .or_else(|| {
            env.get(env_key)
                .map(String::as_str)
                .and_then(non_empty_trimmed)
        })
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
        ]);
        let ConfigOutcome::Run(cfg) =
            parse_config_from(&["krakozhia-worker", "--cli-arg", "--verbose"], &env).unwrap()
        else {
            panic!("expected ConfigOutcome::Run");
        };
        assert_eq!(cfg.temporal_address, "temporal.local:7233");
        assert_eq!(cfg.temporal_namespace, "custom");
        assert_eq!(cfg.task_queue, "custom-worker-q");
        assert_eq!(cfg.concurrency, 1);
        assert_eq!(cfg.cli_bin, "/usr/local/bin/reviewer-cli");
        assert_eq!(cfg.cli_extra_args, vec!["--verbose"]);
        assert_eq!(cfg.lsp_url, None);

        let mut env_with_lsp = env.clone();
        env_with_lsp.insert(
            "KRAKOZHIA_LSP_URL".to_string(),
            "http://krakozhia-lsp:8081///".to_string(),
        );
        let ConfigOutcome::Run(cfg_env_lsp) =
            parse_config_from(&["krakozhia-worker"], &env_with_lsp).unwrap()
        else {
            panic!("expected ConfigOutcome::Run");
        };
        assert_eq!(
            cfg_env_lsp.lsp_url.as_deref(),
            Some("http://krakozhia-lsp:8081")
        );

        let ConfigOutcome::Run(cfg_flag_lsp) = parse_config_from(
            &["krakozhia-worker", "--lsp-url", "https://lsp.example.com/"],
            &env_with_lsp,
        )
        .unwrap() else {
            panic!("expected ConfigOutcome::Run");
        };
        assert_eq!(
            cfg_flag_lsp.lsp_url.as_deref(),
            Some("https://lsp.example.com")
        );

        assert!(matches!(
            parse_config_from(&["krakozhia-worker", "--lsp-url", "ftp://bad"], &env),
            Err(ConfigError::Invalid(msg)) if msg.contains("http:// or https://")
        ));

        assert!(matches!(
            parse_config_from(&["krakozhia-worker", "--concurrency", "0"], &env),
            Err(ConfigError::Invalid(msg)) if msg.contains("concurrency")
        ));
    }
}
