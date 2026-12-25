//! Command argument builder for reviewer CLI invocations.

use std::path::PathBuf;

/// Options used to build and run one reviewer CLI invocation.
#[derive(Debug, Clone, Default)]
pub struct ReviewerRunOptions {
    /// Resolved executable path.
    pub binary: PathBuf,
    /// Reviewer `--mode` flag value (defaults to `"plan"`).
    pub cli_mode: String,
    /// Optional extra constant CLI arguments configured on the worker.
    pub extra_args: Vec<String>,
    /// Model identifier override.
    pub model: String,
    /// Prompt text passed to the CLI.
    pub prompt: String,
    /// Working directory for the subprocess.
    pub work_dir: PathBuf,
    /// Read-only snapshot reference directory passed via `--add-dir`.
    pub ref_dir: PathBuf,
    /// Additional read-only skill directories passed via `--add-dir`.
    pub skill_dirs: Vec<PathBuf>,
    /// Optional JSON schema file path passed via `--json-schema`.
    pub schema_path: Option<PathBuf>,
    /// Optional session ID to resume.
    pub resume_session_id: String,
    /// Isolated environment overrides.
    pub env: Vec<(String, String)>,
    /// Optional sandbox flag forwarded when configured.
    pub sandbox_flag: Option<String>,
}

/// Builds exact CLI arguments for one reviewer invocation.
pub fn build_reviewer_command_args(opts: &ReviewerRunOptions) -> Vec<String> {
    let mode = if opts.cli_mode.trim().is_empty() {
        "plan"
    } else {
        opts.cli_mode.trim()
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
    for extra in &opts.extra_args {
        let trimmed = extra.trim();
        if !trimmed.is_empty() {
            args.push(trimmed.to_string());
        }
    }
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
    use super::*;

    #[test]
    fn reviewer_args_include_model_schema_dirs_extra_args_and_resume() {
        let args = build_reviewer_command_args(&ReviewerRunOptions {
            cli_mode: "plan".to_string(),
            extra_args: vec!["--no-telemetry".to_string()],
            model: "gemini-4-neon-high".to_string(),
            prompt: "check".to_string(),
            ref_dir: PathBuf::from("/work/job"),
            skill_dirs: vec![PathBuf::from("/work/skills/rust")],
            schema_path: Some(PathBuf::from("/work/schema.json")),
            resume_session_id: "conv-1".to_string(),
            ..Default::default()
        });
        assert!(
            args.windows(2)
                .any(|w| w == ["--model", "gemini-4-neon-high"])
        );
        assert!(args.contains(&"--no-telemetry".to_string()));
        assert!(args.windows(2).any(|w| w == ["--add-dir", "/work/job"]));
        assert!(
            args.windows(2)
                .any(|w| w == ["--add-dir", "/work/skills/rust"])
        );
        assert!(
            args.windows(2)
                .any(|w| w == ["--json-schema", "/work/schema.json"])
        );
        assert!(args.windows(2).any(|w| w == ["-r", "conv-1"]));
    }
}
