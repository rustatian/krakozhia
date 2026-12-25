//! Command argument builders and Codex reasoning-effort profile writer.

use std::fs;
use std::path::{Path, PathBuf};

use krakozhia_artifacts::fs::{create_dir_all_private, write_file_atomic};

use super::subprocess::RunnerError;
use crate::config::ReviewerKind;

/// Options used to build and run one `agy` or `codex` CLI invocation.
#[derive(Debug, Clone, Default)]
pub struct ReviewerRunOptions {
    /// Reviewer backend (`Agy` or `Codex`).
    pub reviewer: ReviewerKind,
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

/// Builds exact CLI arguments for `codex` or `agy`.
pub fn build_reviewer_command_args(opts: &ReviewerRunOptions) -> Result<Vec<String>, RunnerError> {
    match opts.reviewer {
        ReviewerKind::Codex => Ok(build_codex_args(opts)),
        ReviewerKind::Agy => Ok(build_agy_args(opts)),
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

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn codex_and_agy_args_and_effort_profile_match_contract() {
        let fresh_codex = build_reviewer_command_args(&ReviewerRunOptions {
            reviewer: ReviewerKind::Codex,
            model: "gpt-6.3-astra".to_string(),
            enable_subagents: true,
            codex_profile: "krakozhia-xhigh".to_string(),
            prompt: "review".to_string(),
            work_dir: PathBuf::from("/work/repo"),
            schema_path: Some(PathBuf::from("/work/schema.json")),
            out_file: Some(PathBuf::from("/work/out.json")),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(fresh_codex[0], "exec");
        assert!(!fresh_codex.contains(&"resume".to_string()));
        assert!(fresh_codex.windows(2).any(|w| w == ["-C", "/work/repo"]));
        assert!(fresh_codex.contains(&"--subagents".to_string()));
        assert!(
            fresh_codex
                .windows(2)
                .any(|w| w == ["-p", "krakozhia-xhigh"])
        );
        assert!(
            fresh_codex
                .windows(2)
                .any(|w| w == ["-o", "/work/out.json"])
        );

        let resume_codex = build_reviewer_command_args(&ReviewerRunOptions {
            reviewer: ReviewerKind::Codex,
            model: "gpt-6.3-astra".to_string(),
            enable_subagents: true,
            codex_profile: "krakozhia-xhigh".to_string(),
            prompt: "continue".to_string(),
            work_dir: PathBuf::from("/work/repo"),
            resume_session_id: "sess-1".to_string(),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(&resume_codex[..2], ["exec", "resume"]);
        assert!(!resume_codex.contains(&"-C".to_string()));
        assert!(!resume_codex.contains(&"--subagents".to_string()));
        assert_eq!(
            &resume_codex[resume_codex.len() - 2..],
            ["sess-1", "continue"]
        );

        let agy = build_reviewer_command_args(&ReviewerRunOptions {
            reviewer: ReviewerKind::Agy,
            agy_mode: "plan".to_string(),
            model: "gemini-helium-xhigh".to_string(),
            prompt: "check".to_string(),
            ref_dir: PathBuf::from("/work/job"),
            skill_dirs: vec![PathBuf::from("/work/skills/rust")],
            schema_path: Some(PathBuf::from("/work/schema.json")),
            resume_session_id: "conv-1".to_string(),
            ..Default::default()
        })
        .unwrap();
        assert!(agy.windows(2).any(|w| w == ["--add-dir", "/work/job"]));
        assert!(
            agy.windows(2)
                .any(|w| w == ["--add-dir", "/work/skills/rust"])
        );
        assert!(agy.windows(2).any(|w| w == ["-r", "conv-1"]));
        assert!(!agy.contains(&"-o".to_string()));

        let tmp = TempDir::new().unwrap();
        let profile = ensure_codex_effort_profile(tmp.path(), "XHigh").unwrap();
        assert_eq!(profile.as_deref(), Some("krakozhia-xhigh"));
        let toml = fs::read_to_string(tmp.path().join("krakozhia-xhigh.config.toml")).unwrap();
        assert_eq!(toml, "model_reasoning_effort = \"xhigh\"\n");
        assert!(matches!(
            ensure_codex_effort_profile(tmp.path(), "bad effort!"),
            Err(RunnerError::Invalid(_))
        ));
    }
}
