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

use crate::review::{PushArgs, WatchArgs, run_push, run_watch};
use crate::skills::SkillsCommand;

const DEFAULT_S3_ENDPOINT: &str = "http://127.0.0.1:9000";

/// Execution context injected by `main` or integration tests.
pub struct RunEnv<'a> {
    pub temporal_address: Option<&'a str>,
    pub temporal_namespace: Option<&'a str>,
    pub temporal_task_queue: Option<&'a str>,
    pub s3_endpoint: Option<&'a str>,
    pub stdout: &'a mut (dyn Write + Send),
    pub stderr: &'a mut (dyn Write + Send),
}

#[derive(Debug, Parser)]
#[command(
    name = "krakozhia",
    about = "Temporal-native code review and skills bundle CLI"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Push a committed branch snapshot, start or update a review, and wait for human decision.
    Push(PushArgs),
    /// Wait for an existing review to reach fixes_approved, approved, or failed.
    Watch(WatchArgs),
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

    let temporal_addr = non_empty(env.temporal_address).unwrap_or(DEFAULT_TEMPORAL_ADDRESS);
    let temporal_ns = non_empty(env.temporal_namespace).unwrap_or(DEFAULT_TEMPORAL_NAMESPACE);
    let temporal_task_queue = non_empty(env.temporal_task_queue).unwrap_or(WORKFLOW_QUEUE);
    let s3_override = non_empty(env.s3_endpoint);

    match cli.command {
        Command::Skills {
            command: SkillsCommand::Upload(upload_args),
        } => {
            let artifacts = (!upload_args.dry_run)
                .then(|| load_artifact_store(s3_override))
                .transpose()?;
            skills::execute_upload(&upload_args, artifacts.as_ref(), env.stdout).await
        }
        Command::Push(push_args) => {
            let temporal = ReviewTemporalClient::connect(temporal_addr, temporal_ns)
                .await
                .with_context(|| format!("connect temporal {temporal_addr}"))?;
            let artifacts = load_artifact_store(s3_override)?;
            run_push(
                push_args,
                &temporal,
                temporal_task_queue,
                &artifacts,
                env.stdout,
                env.stderr,
            )
            .await
        }
        Command::Watch(watch_args) => {
            let temporal = ReviewTemporalClient::connect(temporal_addr, temporal_ns)
                .await
                .with_context(|| format!("connect temporal {temporal_addr}"))?;
            run_watch(watch_args, &temporal, env.stdout, env.stderr).await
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

/// Resolves `S3Config` using `s3_endpoint_override`, `KRAKOZHIA_S3_*` env vars, `DEFAULT_S3_ENDPOINT`, and `$XDG_CONFIG_HOME/krakozhia/` or `$HOME/.config/krakozhia/` credential files.
fn resolve_s3_config(
    s3_endpoint_override: Option<&str>,
    lookup: impl Fn(&str) -> Option<String>,
) -> Result<S3Config> {
    let explicit = non_empty(s3_endpoint_override);
    let var = |key: &str| lookup(key).and_then(|v| non_empty(Some(&v)).map(str::to_string));
    S3Config::from_lookup(|name| match name {
        "KRAKOZHIA_S3_ENDPOINT" => explicit
            .map(str::to_string)
            .or_else(|| var(name))
            .or_else(|| Some(DEFAULT_S3_ENDPOINT.to_string())),
        "KRAKOZHIA_S3_ACCESS_KEY_FILE" => {
            var(name).or_else(|| default_s3_credential_file(&var, "s3-access-key"))
        }
        "KRAKOZHIA_S3_SECRET_KEY_FILE" => {
            var(name).or_else(|| default_s3_credential_file(&var, "s3-secret-key"))
        }
        _ => lookup(name),
    })
    .context("invalid KRAKOZHIA_S3_* configuration")
}

fn default_s3_credential_file(
    var: &impl Fn(&str) -> Option<String>,
    filename: &str,
) -> Option<String> {
    let config_dir = var("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| var("HOME").map(|home| std::path::PathBuf::from(home).join(".config")))?;
    let path = config_dir.join("krakozhia").join(filename);
    path.is_file().then(|| path.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_s3_config_prefers_env_override_over_lookup_over_default() {
        let base_lookup = |env_ep: Option<&str>| {
            let owned = env_ep.map(str::to_string);
            move |key: &str| match key {
                "KRAKOZHIA_S3_ENDPOINT" => owned.clone(),
                "KRAKOZHIA_S3_ACCESS_KEY" => Some("ak".to_string()),
                "KRAKOZHIA_S3_SECRET_KEY" => Some("sk".to_string()),
                _ => None,
            }
        };

        let override_wins = resolve_s3_config(
            non_empty(Some("https://override.example")),
            base_lookup(Some("https://env.example")),
        )
        .unwrap();
        assert_eq!(override_wins.endpoint, "https://override.example");

        let empty_falls_back_to_lookup = resolve_s3_config(
            non_empty(Some("   ")),
            base_lookup(Some("https://env.example")),
        )
        .unwrap();
        assert_eq!(empty_falls_back_to_lookup.endpoint, "https://env.example");

        let default_used = resolve_s3_config(None, base_lookup(None)).unwrap();
        assert_eq!(default_used.endpoint, "http://127.0.0.1:9000");
    }

    #[test]
    fn resolve_s3_config_falls_back_to_xdg_or_home_credential_files() {
        let tmp = tempfile::TempDir::new().unwrap();
        let xdg_dir = tmp.path().join("xdg");
        let xdg_creds = xdg_dir.join("krakozhia");
        std::fs::create_dir_all(&xdg_creds).unwrap();
        std::fs::write(xdg_creds.join("s3-access-key"), "xdg-ak\n").unwrap();
        std::fs::write(xdg_creds.join("s3-secret-key"), "xdg-sk\n").unwrap();

        let empty_xdg_dir = tmp.path().join("empty-xdg");
        std::fs::create_dir_all(&empty_xdg_dir).unwrap();

        let dir_cred_xdg = tmp.path().join("dir-cred-xdg");
        std::fs::create_dir_all(dir_cred_xdg.join("krakozhia/s3-access-key")).unwrap();
        std::fs::write(dir_cred_xdg.join("krakozhia/s3-secret-key"), "xdg-sk\n").unwrap();

        let home_dir = tmp.path().join("home");
        let home_creds = home_dir.join(".config/krakozhia");
        std::fs::create_dir_all(&home_creds).unwrap();
        std::fs::write(home_creds.join("s3-access-key"), "home-ak\n").unwrap();
        std::fs::write(home_creds.join("s3-secret-key"), "home-sk\n").unwrap();

        let explicit_ak_file = tmp.path().join("explicit-ak");
        let explicit_sk_file = tmp.path().join("explicit-sk");
        std::fs::write(&explicit_ak_file, "file-ak\n").unwrap();
        std::fs::write(&explicit_sk_file, "file-sk\n").unwrap();

        let xdg_s = xdg_dir.to_string_lossy().into_owned();
        let empty_xdg_s = empty_xdg_dir.to_string_lossy().into_owned();
        let dir_cred_xdg_s = dir_cred_xdg.to_string_lossy().into_owned();
        let home_s = home_dir.to_string_lossy().into_owned();
        let explicit_ak_s = explicit_ak_file.to_string_lossy().into_owned();
        let explicit_sk_s = explicit_sk_file.to_string_lossy().into_owned();

        struct Case<'a> {
            name: &'a str,
            vars: &'a [(&'a str, &'a str)],
            expected: Result<(&'a str, &'a str), &'a str>,
        }

        let missing_access_key =
            "KRAKOZHIA_S3_ACCESS_KEY or KRAKOZHIA_S3_ACCESS_KEY_FILE is required";
        let cases = [
            Case {
                name: "xdg_takes_precedence_over_home",
                vars: &[("XDG_CONFIG_HOME", &xdg_s), ("HOME", &home_s)],
                expected: Ok(("xdg-ak", "xdg-sk")),
            },
            Case {
                name: "absent_xdg_falls_back_to_home",
                vars: &[("HOME", &home_s)],
                expected: Ok(("home-ak", "home-sk")),
            },
            Case {
                name: "whitespace_xdg_falls_back_to_home",
                vars: &[("XDG_CONFIG_HOME", "   "), ("HOME", &home_s)],
                expected: Ok(("home-ak", "home-sk")),
            },
            Case {
                name: "explicit_file_and_env_override_xdg",
                vars: &[
                    ("XDG_CONFIG_HOME", &xdg_s),
                    ("KRAKOZHIA_S3_ACCESS_KEY_FILE", &explicit_ak_s),
                    ("KRAKOZHIA_S3_SECRET_KEY", "env-sk"),
                ],
                expected: Ok(("file-ak", "env-sk")),
            },
            Case {
                name: "explicit_secret_file_and_env_access_key_override_xdg",
                vars: &[
                    ("XDG_CONFIG_HOME", &xdg_s),
                    ("KRAKOZHIA_S3_ACCESS_KEY", "env-ak"),
                    ("KRAKOZHIA_S3_SECRET_KEY_FILE", &explicit_sk_s),
                ],
                expected: Ok(("env-ak", "file-sk")),
            },
            Case {
                name: "whitespace_file_env_vars_fall_back_to_xdg",
                vars: &[
                    ("XDG_CONFIG_HOME", &xdg_s),
                    ("KRAKOZHIA_S3_ACCESS_KEY_FILE", "  "),
                    ("KRAKOZHIA_S3_SECRET_KEY_FILE", "\t"),
                ],
                expected: Ok(("xdg-ak", "xdg-sk")),
            },
            Case {
                name: "non_empty_xdg_without_files_does_not_fall_back_to_home",
                vars: &[("XDG_CONFIG_HOME", &empty_xdg_s), ("HOME", &home_s)],
                expected: Err(missing_access_key),
            },
            Case {
                name: "directory_at_default_credential_path_is_ignored",
                vars: &[("XDG_CONFIG_HOME", &dir_cred_xdg_s)],
                expected: Err(missing_access_key),
            },
            Case {
                name: "missing_credentials_returns_error",
                vars: &[],
                expected: Err(missing_access_key),
            },
        ];

        for case in cases {
            let res = resolve_s3_config(None, |key| {
                case.vars
                    .iter()
                    .find(|(k, _)| *k == key)
                    .map(|(_, v)| (*v).to_string())
            });
            match case.expected {
                Ok((ak, sk)) => {
                    let cfg = res.unwrap_or_else(|err| panic!("{}: {err}", case.name));
                    assert_eq!(cfg.access_key, ak, "{}", case.name);
                    assert_eq!(cfg.secret_key, sk, "{}", case.name);
                }
                Err(expected_err) => {
                    let err = res.expect_err(case.name);
                    assert!(
                        format!("{err:#}").contains(expected_err),
                        "{}: got {err:#}",
                        case.name
                    );
                }
            }
        }
    }

    #[test]
    fn cli_parses_minimal_commands_and_rejects_removed_flags() {
        assert!(Cli::try_parse_from(["krakozhia", "push"]).is_ok());
        let parsed = Cli::try_parse_from([
            "krakozhia",
            "push",
            "rev-1",
            "--base",
            "main",
            "--summary",
            "fix bug",
        ])
        .unwrap();
        match parsed.command {
            Command::Push(args) => {
                assert_eq!(args.review_id.as_deref(), Some("rev-1"));
                assert_eq!(args.base.as_deref(), Some("main"));
                assert_eq!(args.summary.as_deref(), Some("fix bug"));
            }
            _ => panic!("expected Push command"),
        }

        assert!(Cli::try_parse_from(["krakozhia", "watch", "rev-1"]).is_ok());
        assert!(
            Cli::try_parse_from([
                "krakozhia",
                "skills",
                "upload",
                "--manifest",
                "review-skills/manifest.json",
                "--dry-run",
            ])
            .is_ok()
        );

        let rejected = [
            vec!["krakozhia", "push", "--project", "demo"],
            vec!["krakozhia", "push", "--range", "a..b"],
            vec!["krakozhia", "push", "--working-tree"],
            vec!["krakozhia", "push", "--fixed", "1"],
            vec!["krakozhia", "push", "--depth", "deep"],
            vec!["krakozhia", "push", "--full"],
            vec!["krakozhia", "push", "--model", "m"],
            vec!["krakozhia", "push", "--json"],
            vec!["krakozhia", "push", "--timeout", "10m"],
            vec!["krakozhia", "push", "--no-wait"],
            vec!["krakozhia", "push", "--temporal-address", "http://x"],
            vec!["krakozhia", "watch", "rev-1", "--ignore-approved"],
            vec!["krakozhia", "skills", "upload", "--json"],
            vec!["krakozhia", "review", "push"],
            vec!["krakozhia", "dispute", "rev-1"],
            vec!["krakozhia", "list"],
        ];
        for argv in rejected {
            assert!(
                Cli::try_parse_from(&argv).is_err(),
                "expected rejection for {argv:?}"
            );
        }
    }
}
