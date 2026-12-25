//! Command argument builders and Codex reasoning-effort profile writer.

use std::fs;
use std::path::{Path, PathBuf};

use krakozhia_artifacts::fs::{create_dir_all_private, write_file_atomic};

use super::subprocess::RunnerError;

/// Options used to build and run one `agy` or `codex` CLI invocation.
#[derive(Debug, Clone, Default)]
pub struct ReviewerRunOptions {
    /// Reviewer backend slug (`agy` or `codex`).
    pub reviewer: String,
    /// Resolved executable path.
    pub binary: PathBuf,
    /// `agy` `--mode` flag value.
    pub agy_mode: String,
    /// Model identifier override.
    pub model: String,
    /// Enables `--subagents` on fresh `codex` runs.
    pub enable_subagents: bool,
    /// Optional Codex profile name.
    pub codex_profile: String,
    /// Prompt text passed to the CLI.
    pub prompt: String,
    /// Working directory for the subprocess.
    pub work_dir: PathBuf,
    /// Read-only snapshot reference directory (`--add-dir` for `agy`).
    pub ref_dir: PathBuf,
    /// Additional read-only skill directories (`--add-dir` for `agy`).
    pub skill_dirs: Vec<PathBuf>,
    /// Optional JSON schema file path.
    pub schema_path: Option<PathBuf>,
    /// Optional output JSON file path (`-o` for `codex`).
    pub out_file: Option<PathBuf>,
    /// Optional session ID to resume.
    pub resume_session_id: String,
    /// Isolated environment overrides.
    pub env: Vec<(String, String)>,
    /// Optional `AGY_CLI_ALLOW_AUTO_AGENT_MODE_WITHOUT_SANDBOX` forwarded to `agy`.
    pub agy_sandbox_flag: Option<String>,
}

/// Normalizes reviewer kind to `"agy"` or `"codex"`, rejecting unsupported backends.
pub fn normalize_agent_kind(reviewer: &str, binary: &Path) -> Result<&'static str, RunnerError> {
    let clean = reviewer.trim().to_ascii_lowercase();
    match clean.as_str() {
        "codex" => return Ok("codex"),
        "agy" => return Ok("agy"),
        "" => {}
        other => return Err(RunnerError::UnsupportedReviewer(other.to_string())),
    }
    let name = binary
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match name.as_str() {
        "codex" => Ok("codex"),
        "agy" => Ok("agy"),
        other => Err(RunnerError::UnsupportedReviewer(other.to_string())),
    }
}

/// Builds exact CLI arguments for `codex` or `agy`.
pub fn build_reviewer_command_args(opts: &ReviewerRunOptions) -> Result<Vec<String>, RunnerError> {
    if normalize_agent_kind(&opts.reviewer, &opts.binary)? == "codex" {
        Ok(build_codex_args(opts))
    } else {
        Ok(build_agy_args(opts))
    }
}

/// Ensures `<codex_home>/krakozhia-<effort>.config.toml` exists on Tokio's blocking pool.
pub async fn ensure_codex_effort_profile_async(
    codex_home: PathBuf,
    effort: String,
) -> Result<Option<String>, RunnerError> {
    tokio::task::spawn_blocking(move || ensure_codex_effort_profile(&codex_home, &effort))
        .await
        .map_err(|err| RunnerError::Invalid(format!("codex profile task failed: {err}")))?
}

fn ensure_codex_effort_profile(
    codex_home: &Path,
    effort: &str,
) -> Result<Option<String>, RunnerError> {
    let clean = effort.trim().to_ascii_lowercase();
    if clean.is_empty() {
        return Ok(None);
    }
    if !clean
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
    {
        return Err(RunnerError::Invalid(format!(
            "invalid codex reasoning effort {effort:?}"
        )));
    }
    if codex_home.as_os_str().is_empty() {
        return Err(RunnerError::Invalid(
            "isolated codex home directory is required for codex profile".to_string(),
        ));
    }
    let profile_name = format!("krakozhia-{clean}");
    let target_path = codex_home.join(format!("{profile_name}.config.toml"));
    let want = format!("model_reasoning_effort = {clean:?}\n");
    if let Ok(existing) = fs::read(&target_path)
        && existing == want.as_bytes()
    {
        return Ok(Some(profile_name));
    }
    create_dir_all_private(codex_home)
        .map_err(|err| RunnerError::Invalid(format!("create codex home: {err}")))?;
    write_file_atomic(&target_path, want.as_bytes(), 0o600, false)
        .map_err(|err| RunnerError::Invalid(format!("write codex profile: {err}")))?;
    Ok(Some(profile_name))
}

fn build_codex_args(opts: &ReviewerRunOptions) -> Vec<String> {
    let mut args = vec!["exec".to_string()];
    if !opts.resume_session_id.is_empty() {
        args.push("resume".to_string());
    }
    args.extend([
        "--ignore-user-config".to_string(),
        "--ignore-rules".to_string(),
        "--dangerously-bypass-approvals-and-sandbox".to_string(),
        "--json".to_string(),
        "--skip-git-repo-check".to_string(),
    ]);
    if opts.resume_session_id.is_empty() {
        args.push("-C".to_string());
        args.push(opts.work_dir.to_string_lossy().into_owned());
    }
    let model = opts.model.trim();
    if !model.is_empty() {
        args.push("-m".to_string());
        args.push(model.to_string());
    }
    if opts.resume_session_id.is_empty() {
        if opts.enable_subagents {
            args.push("--subagents".to_string());
        }
        let profile = opts.codex_profile.trim();
        if !profile.is_empty() {
            args.push("-p".to_string());
            args.push(profile.to_string());
        }
    }
    if let Some(schema_path) = &opts.schema_path {
        args.push("--output-schema".to_string());
        args.push(schema_path.to_string_lossy().into_owned());
    }
    if let Some(out_file) = &opts.out_file {
        args.push("-o".to_string());
        args.push(out_file.to_string_lossy().into_owned());
    }
    if !opts.resume_session_id.is_empty() {
        args.push(opts.resume_session_id.clone());
    }
    args.push(opts.prompt.clone());
    args
}

fn build_agy_args(opts: &ReviewerRunOptions) -> Vec<String> {
    let mode = if opts.agy_mode.trim().is_empty() {
        "plan"
    } else {
        opts.agy_mode.trim()
    };
    let mut args = vec![
        "--no-server".to_string(),
        "-p".to_string(),
        opts.prompt.clone(),
        "--output-format".to_string(),
        "stream-json".to_string(),
        "--mode".to_string(),
        mode.to_string(),
        "--dangerously-skip-permissions".to_string(),
    ];
    let model = opts.model.trim();
    if !model.is_empty() {
        args.push("--model".to_string());
        args.push(model.to_string());
    }
    args.push("--add-dir".to_string());
    args.push(opts.ref_dir.to_string_lossy().into_owned());
    if let Some(schema_path) = &opts.schema_path {
        args.push("--json-schema".to_string());
        args.push(schema_path.to_string_lossy().into_owned());
    }
    for dir in &opts.skill_dirs {
        let raw = dir.to_string_lossy();
        if !raw.trim().is_empty() {
            args.push("--add-dir".to_string());
            args.push(raw.into_owned());
        }
    }
    if !opts.resume_session_id.is_empty() {
        args.push("-r".to_string());
        args.push(opts.resume_session_id.clone());
    }
    args
}
