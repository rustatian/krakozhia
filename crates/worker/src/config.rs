//! CLI flags and environment configuration for `krakozhia-worker`.

use std::collections::HashMap;
use std::path::PathBuf;

use clap::Parser;
use krakozhia_api::url::resolve_server_url;
use thiserror::Error;

/// Default Temporal namespace.
pub const DEFAULT_TEMPORAL_NAMESPACE: &str = "default";
/// Default Temporal reviewer task queue prefix.
pub const DEFAULT_REVIEWER_QUEUE_PREFIX: &str = "krakozhia-review";
/// Default isolated workspace root inside worker containers.
pub const DEFAULT_WORK_ROOT: &str = "/work";
/// Default `agy` mode flag.
pub const DEFAULT_AGY_MODE: &str = "plan";
/// Default concurrency for `agy` workers.
pub const DEFAULT_AGY_CONCURRENCY: usize = 2;
/// Default concurrency for `codex` workers.
pub const DEFAULT_CODEX_CONCURRENCY: usize = 1;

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

/// Supported reviewer backends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ReviewerKind {
    /// `agy` CLI reviewer.
    Agy,
    /// `codex` CLI reviewer.
    Codex,
}

impl ReviewerKind {
    /// Returns the lowercase queue and protocol slug.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Agy => "agy",
            Self::Codex => "codex",
        }
    }
}

/// Validated worker runtime configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerConfig {
    /// Temporal frontend gRPC address.
    pub temporal_address: String,
    /// Temporal namespace.
    pub temporal_namespace: String,
    /// Normalized Krakozhia HTTP server base URL.
    pub server_url: String,
    /// Prefix used to derive reviewer activity task queues.
    pub reviewer_queue_prefix: String,
    /// Enabled reviewer backends in deterministic order.
    pub reviewers: Vec<ReviewerKind>,
    /// Root directory for isolated homes, skill cache, and materialized snapshots.
    pub work_root: PathBuf,
    /// `agy` executable name or path.
    pub agy_cmd: String,
    /// `agy` `--mode` value.
    pub agy_mode: String,
    /// `codex` executable name or path.
    pub codex_cmd: String,
    /// Max concurrent activities on the `agy` queue.
    pub agy_concurrency: usize,
    /// Max concurrent activities on the `codex` queue.
    pub codex_concurrency: usize,
    /// Optional `AGY_CLI_ALLOW_AUTO_AGENT_MODE_WITHOUT_SANDBOX` forwarded to `agy`.
    pub agy_allow_auto_agent_mode_without_sandbox: Option<String>,
}

impl WorkerConfig {
    /// Returns the configured activity concurrency for `reviewer`.
    pub fn concurrency_for(&self, reviewer: ReviewerKind) -> usize {
        match reviewer {
            ReviewerKind::Agy => self.agy_concurrency,
            ReviewerKind::Codex => self.codex_concurrency,
        }
    }
}

/// Returns the Temporal activity task queue name for `reviewer` under `prefix`.
pub fn reviewer_task_queue(prefix: &str, reviewer: ReviewerKind) -> String {
    let clean = prefix.trim();
    let effective = if clean.is_empty() {
        DEFAULT_REVIEWER_QUEUE_PREFIX
    } else {
        clean
    };
    format!("{effective}-{}", reviewer.as_str())
}

#[derive(Debug, Parser)]
#[command(
    name = "krakozhia-worker",
    about = "Standalone Temporal reviewer worker for agy and codex"
)]
struct CliArgs {
    /// Temporal gRPC frontend address (fallback: KRAKOZHIA_TEMPORAL_ADDRESS).
    #[arg(long)]
    temporal_address: Option<String>,

    /// Temporal namespace (fallback: KRAKOZHIA_TEMPORAL_NAMESPACE, default: default).
    #[arg(long)]
    temporal_namespace: Option<String>,

    /// Krakozhia HTTP server base URL (fallback: KRAKOZHIA_URL).
    #[arg(long)]
    url: Option<String>,

    /// Temporal reviewer queue prefix (fallback: KRAKOZHIA_REVIEWER_QUEUE_PREFIX).
    #[arg(long)]
    reviewer_queue_prefix: Option<String>,

    /// Comma-separated reviewer backends (`agy`, `codex`, or `agy,codex`).
    #[arg(long, default_value = "agy,codex")]
    reviewers: String,

    /// Workspace root for isolated homes, skill cache, and snapshots.
    #[arg(long, default_value = DEFAULT_WORK_ROOT)]
    work_root: PathBuf,

    /// Executable name or path for `agy`.
    #[arg(long, default_value = "agy")]
    agy_cmd: String,

    /// Mode passed to `agy --mode`.
    #[arg(long, default_value = DEFAULT_AGY_MODE)]
    agy_mode: String,

    /// Executable name or path for `codex`.
    #[arg(long, default_value = "codex")]
    codex_cmd: String,

    /// Maximum concurrent activities for the `agy` worker queue.
    #[arg(long, default_value_t = DEFAULT_AGY_CONCURRENCY)]
    agy_concurrency: usize,

    /// Maximum concurrent activities for the `codex` worker queue.
    #[arg(long, default_value_t = DEFAULT_CODEX_CONCURRENCY)]
    codex_concurrency: usize,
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

    let env_url = env.get("KRAKOZHIA_URL").map(String::as_str);
    let server_url = resolve_server_url(cli.url.as_deref(), env_url, None)
        .map_err(|err| ConfigError::Invalid(format!("invalid server url: {err}")))?;

    let reviewer_queue_prefix = resolve_non_empty(
        cli.reviewer_queue_prefix.as_deref(),
        env.get("KRAKOZHIA_REVIEWER_QUEUE_PREFIX")
            .map(String::as_str),
        DEFAULT_REVIEWER_QUEUE_PREFIX,
    );

    let reviewers = parse_reviewers(&cli.reviewers)?;
    if cli.work_root.as_os_str().is_empty() {
        return Err(ConfigError::Invalid(
            "work-root must not be empty".to_string(),
        ));
    }

    let agy_cmd = non_empty_trimmed(&cli.agy_cmd).unwrap_or("agy").to_string();
    let agy_mode = non_empty_trimmed(&cli.agy_mode)
        .unwrap_or(DEFAULT_AGY_MODE)
        .to_string();
    let codex_cmd = non_empty_trimmed(&cli.codex_cmd)
        .unwrap_or("codex")
        .to_string();

    for &reviewer in &reviewers {
        let concurrency = match reviewer {
            ReviewerKind::Agy => cli.agy_concurrency,
            ReviewerKind::Codex => cli.codex_concurrency,
        };
        if concurrency == 0 {
            return Err(ConfigError::Invalid(format!(
                "{} concurrency must be positive",
                reviewer.as_str()
            )));
        }
    }

    let agy_allow_auto_agent_mode_without_sandbox = env
        .get("AGY_CLI_ALLOW_AUTO_AGENT_MODE_WITHOUT_SANDBOX")
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());

    Ok(ConfigOutcome::Run(Box::new(WorkerConfig {
        temporal_address,
        temporal_namespace,
        server_url,
        reviewer_queue_prefix,
        reviewers,
        work_root: cli.work_root,
        agy_cmd,
        agy_mode,
        codex_cmd,
        agy_concurrency: cli.agy_concurrency,
        codex_concurrency: cli.codex_concurrency,
        agy_allow_auto_agent_mode_without_sandbox,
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

fn parse_reviewers(raw: &str) -> Result<Vec<ReviewerKind>, ConfigError> {
    let mut out = Vec::new();
    for item in raw.split(',') {
        let clean = item.trim().to_ascii_lowercase();
        if clean.is_empty() {
            continue;
        }
        let kind = match clean.as_str() {
            "agy" => ReviewerKind::Agy,
            "codex" => ReviewerKind::Codex,
            other => {
                return Err(ConfigError::Invalid(format!(
                    "unsupported reviewer \"{other}\" (expected agy or codex)"
                )));
            }
        };
        if !out.contains(&kind) {
            out.push(kind);
        }
    }
    if out.is_empty() {
        return Err(ConfigError::Invalid(
            "at least one reviewer is required".to_string(),
        ));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_env_fallbacks_and_cli_override_and_rejects_removed_flags() {
        let env = HashMap::from([
            (
                "KRAKOZHIA_TEMPORAL_ADDRESS".to_string(),
                "temporal.internal:7233".to_string(),
            ),
            (
                "KRAKOZHIA_TEMPORAL_NAMESPACE".to_string(),
                "env-ns".to_string(),
            ),
            (
                "KRAKOZHIA_URL".to_string(),
                "http://env.local:8080/".to_string(),
            ),
            (
                "KRAKOZHIA_REVIEWER_QUEUE_PREFIX".to_string(),
                "env-prefix".to_string(),
            ),
            (
                "AGY_CLI_ALLOW_AUTO_AGENT_MODE_WITHOUT_SANDBOX".to_string(),
                "1".to_string(),
            ),
        ]);

        let ConfigOutcome::Run(from_env) =
            parse_config_from(&["krakozhia-worker"], &env).expect("env config")
        else {
            panic!("expected worker config");
        };
        assert_eq!(from_env.temporal_address, "temporal.internal:7233");
        assert_eq!(from_env.temporal_namespace, "env-ns");
        assert_eq!(from_env.server_url, "http://env.local:8080");
        assert_eq!(from_env.reviewer_queue_prefix, "env-prefix");
        assert_eq!(
            from_env
                .agy_allow_auto_agent_mode_without_sandbox
                .as_deref(),
            Some("1")
        );

        let ConfigOutcome::Run(overridden) = parse_config_from(
            &[
                "krakozhia-worker",
                "--temporal-address",
                "cli.local:7233",
                "--temporal-namespace",
                "cli-ns",
                "--url",
                "https://cli.local/",
                "--reviewer-queue-prefix",
                "cli-prefix",
                "--reviewers",
                "codex,agy",
                "--work-root",
                "/tmp/w",
                "--agy-concurrency",
                "3",
                "--codex-concurrency",
                "2",
            ],
            &env,
        )
        .expect("override config") else {
            panic!("expected worker config");
        };
        assert_eq!(overridden.temporal_address, "cli.local:7233");
        assert_eq!(overridden.temporal_namespace, "cli-ns");
        assert_eq!(overridden.server_url, "https://cli.local");
        assert_eq!(overridden.reviewer_queue_prefix, "cli-prefix");
        assert_eq!(
            overridden.reviewers,
            vec![ReviewerKind::Codex, ReviewerKind::Agy]
        );
        assert_eq!(overridden.work_root, PathBuf::from("/tmp/w"));
        assert_eq!(overridden.agy_concurrency, 3);
        assert_eq!(overridden.codex_concurrency, 2);

        for removed in [
            "--workflow-worker",
            "--repo-map",
            "--repo-root",
            "--skills-dir",
        ] {
            let res = parse_config_from(&["krakozhia-worker", removed, "x"], &env);
            assert!(res.is_err(), "expected removed flag {removed} to fail");
        }
    }

    #[test]
    fn parse_config_from_returns_display_text_for_help_flags() {
        let env = HashMap::new();
        for flag in ["--help", "-h"] {
            let outcome = parse_config_from(&["krakozhia-worker", flag], &env)
                .unwrap_or_else(|err| panic!("expected help outcome for {flag}: {err}"));
            match outcome {
                ConfigOutcome::Display(text) => {
                    assert!(
                        text.contains("Usage: krakozhia-worker"),
                        "missing usage for {flag}: {text}"
                    );
                }
                ConfigOutcome::Run(_) => panic!("expected display text for {flag}"),
            }
        }
    }
}
