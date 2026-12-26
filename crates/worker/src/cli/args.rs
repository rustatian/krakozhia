//! Command argument builder for reviewer CLI invocations.

use std::path::PathBuf;

/// Options used to build and run one reviewer CLI invocation.
#[derive(Debug, Clone, Default)]
pub struct ReviewerRunOptions {
    pub binary: PathBuf,
    /// Reviewer `--mode` flag value (defaults to `"plan"`).
    pub cli_mode: String,
    pub extra_args: Vec<String>,
    pub model: String,
    pub prompt: String,
    pub work_dir: PathBuf,
    /// Read-only snapshot reference directory passed via `--add-dir`.
    pub ref_dir: PathBuf,
    /// Additional read-only skill directories passed via `--add-dir`.
    pub skill_dirs: Vec<PathBuf>,
    /// Optional JSON schema file path passed via `--json-schema`.
    pub schema_path: Option<PathBuf>,
}

/// Builds exact CLI arguments for one reviewer invocation.
pub(super) fn build_reviewer_command_args(opts: &ReviewerRunOptions) -> Vec<String> {
    let raw_mode = opts.cli_mode.trim();
    let mode = if raw_mode.is_empty() {
        "plan"
    } else {
        raw_mode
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
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reviewer_args_include_model_schema_dirs_and_extra_args() {
        let args = build_reviewer_command_args(&ReviewerRunOptions {
            cli_mode: "plan".to_string(),
            extra_args: vec!["--no-telemetry".to_string()],
            model: "gemini-4-neon-high".to_string(),
            prompt: "check".to_string(),
            ref_dir: PathBuf::from("/work/job"),
            skill_dirs: vec![PathBuf::from("/work/skills/rust")],
            schema_path: Some(PathBuf::from("/work/schema.json")),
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
    }
}
