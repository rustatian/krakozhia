//! Structural code search backed by `ast-grep`.

use std::path::Path;
use std::time::Duration;

use krakozhia_protocol::lang::normalize_language;
use serde::Deserialize;

use crate::error::LspServiceError;
use crate::process::run_command_bounded;
use crate::workspace::paths::to_repo_relative_posix;

const DEFAULT_MATCH_LIMIT: usize = 50;
const MAX_MATCH_LIMIT: usize = 200;
const MAX_AST_GREP_STDOUT_BYTES: usize = 8 * 1024 * 1024;
const MAX_AST_GREP_STDERR_BYTES: usize = 64 * 1024;

/// Parameters for one structural AST search invocation.
#[derive(Debug, Clone)]
pub(crate) struct AstSearchQuery {
    pub pattern: String,
    pub language: String,
    pub path_glob: Option<String>,
    pub limit: Option<usize>,
}

/// One structural AST match normalized to 1-based line and column coordinates.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct AstSearchMatch {
    pub path: String,
    pub line: u32,
    pub column: u32,
    pub end_line: u32,
    pub end_column: u32,
    pub text: String,
}

/// Result payload returned by `ast_search`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct AstSearchOutput {
    pub matches: Vec<AstSearchMatch>,
    pub truncated: bool,
}

#[derive(Deserialize)]
struct RawAstGrepMatch {
    file: String,
    text: String,
    range: RawRange,
}

#[derive(Deserialize)]
struct RawRange {
    start: RawPos,
    end: RawPos,
}

#[derive(Deserialize)]
struct RawPos {
    line: u32,
    column: u32,
}

/// Executes `ast-grep` inside `repo_dir` and returns bounded 1-based matches.
pub(crate) async fn run_ast_search(
    ast_grep_bin: &str,
    repo_dir: &Path,
    query: &AstSearchQuery,
    timeout: Duration,
) -> Result<AstSearchOutput, LspServiceError> {
    let args = build_ast_grep_args(repo_dir, query)?;
    let limit = query
        .limit
        .unwrap_or(DEFAULT_MATCH_LIMIT)
        .clamp(1, MAX_MATCH_LIMIT);
    let output = run_command_bounded(
        ast_grep_bin,
        &args,
        repo_dir,
        &[],
        MAX_AST_GREP_STDOUT_BYTES,
        MAX_AST_GREP_STDERR_BYTES,
        timeout,
    )
    .await
    .map_err(|err| LspServiceError::Unavailable(format!("ast-grep unavailable: {err}")))?;
    if output.timed_out {
        return Err(LspServiceError::Timeout(
            "ast-grep search timed out".to_string(),
        ));
    }
    // ast-grep exits with code 1 when zero matches are found.
    if !matches!(output.exit_code, Some(0 | 1)) {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = krakozhia_protocol::sanitize_inline(stderr.trim(), Some(300));
        return Err(LspServiceError::InvalidArgument(format!(
            "ast-grep failed: {detail}"
        )));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    Ok(parse_ast_grep_stream(&stdout, repo_dir, limit))
}

fn build_ast_grep_args(
    repo_dir: &Path,
    query: &AstSearchQuery,
) -> Result<Vec<String>, LspServiceError> {
    let pattern = query.pattern.trim();
    if pattern.is_empty() {
        return Err(LspServiceError::InvalidArgument(
            "pattern is required".to_string(),
        ));
    }
    let lang = map_ast_grep_language(&query.language)?;
    let mut args = vec![
        "run".to_string(),
        format!("--pattern={pattern}"),
        format!("--lang={lang}"),
        "--json=stream".to_string(),
    ];
    if let Some(raw_glob) = query.path_glob.as_deref() {
        let glob = validate_glob(raw_glob)?;
        args.push(format!("--globs={glob}"));
    }
    args.push("--".to_string());
    args.push(repo_dir.to_string_lossy().into_owned());
    Ok(args)
}

fn map_ast_grep_language(raw: &str) -> Result<&'static str, LspServiceError> {
    if raw.trim().eq_ignore_ascii_case("tsx") {
        return Ok("tsx");
    }
    let canonical =
        normalize_language(raw).map_err(|err| LspServiceError::InvalidArgument(err.message))?;
    let mapped = match canonical.as_str() {
        "rust" => "rust",
        "go" => "go",
        "typescript" => "typescript",
        "javascript" => "javascript",
        "c" => "c",
        "cpp" => "cpp",
        "swift" => "swift",
        "python" => "python",
        "yaml" => "yaml",
        "json" => "json",
        "html" => "html",
        "css" => "css",
        "shell" => "bash",
        "php" => "php",
        other => {
            return Err(LspServiceError::InvalidArgument(format!(
                "unsupported ast-grep language \"{other}\""
            )));
        }
    };
    Ok(mapped)
}

fn validate_glob(raw: &str) -> Result<String, LspServiceError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err(LspServiceError::InvalidArgument(
            "path_glob must not be empty or contain NUL bytes".to_string(),
        ));
    }
    if trimmed.starts_with('/') {
        return Err(LspServiceError::InvalidArgument(
            "path_glob must be relative".to_string(),
        ));
    }
    if trimmed.split('/').any(|seg| seg == "..") {
        return Err(LspServiceError::InvalidArgument(
            "path_glob must not contain '..' segments".to_string(),
        ));
    }
    Ok(trimmed.to_string())
}

fn parse_ast_grep_stream(stdout: &str, repo_dir: &Path, limit: usize) -> AstSearchOutput {
    let mut matches = Vec::new();
    let mut truncated = false;
    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(raw) = serde_json::from_str::<RawAstGrepMatch>(trimmed) else {
            continue;
        };
        if matches.len() >= limit {
            truncated = true;
            break;
        }
        let Some(path) = to_repo_relative_posix(repo_dir, Path::new(&raw.file)) else {
            continue;
        };
        matches.push(AstSearchMatch {
            path,
            line: raw.range.start.line.saturating_add(1),
            column: raw.range.start.column.saturating_add(1),
            end_line: raw.range.end.line.saturating_add(1),
            end_column: raw.range.end.column.saturating_add(1),
            text: krakozhia_protocol::truncate_utf8(&raw.text, 512).to_string(),
        });
    }
    AstSearchOutput { matches, truncated }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ast_grep_validation_and_stream_parsing_work() {
        assert_eq!(map_ast_grep_language("rs").unwrap(), "rust");
        assert_eq!(map_ast_grep_language("TSX").unwrap(), "tsx");
        assert_eq!(map_ast_grep_language("sh").unwrap(), "bash");
        assert!(map_ast_grep_language("terraform").is_err());

        let args = build_ast_grep_args(
            Path::new("/tmp/repo"),
            &AstSearchQuery {
                pattern: "--not-a-flag($A)".to_string(),
                language: "rust".to_string(),
                path_glob: Some("crates/**/*.rs".to_string()),
                limit: Some(10),
            },
        )
        .unwrap();
        assert!(args.contains(&"--pattern=--not-a-flag($A)".to_string()));
        assert!(args.contains(&"--globs=crates/**/*.rs".to_string()));
        assert!(args.contains(&"--".to_string()));

        assert!(validate_glob("../secret/**").is_err());
        assert!(validate_glob("/etc/**").is_err());

        let stream = concat!(
            r#"{"text":"foo(1)","range":{"start":{"line":4,"column":2},"end":{"line":4,"column":8}},"file":"src/lib.rs"}"#,
            "\n",
            r#"{"text":"foo(2)","range":{"start":{"line":9,"column":0},"end":{"line":9,"column":6}},"file":"src/main.rs"}"#,
            "\n"
        );
        let parsed = parse_ast_grep_stream(stream, Path::new("/tmp/repo"), 1);
        assert!(parsed.truncated);
        assert_eq!(parsed.matches.len(), 1);
        assert_eq!(parsed.matches[0].path, "src/lib.rs");
        assert_eq!(parsed.matches[0].line, 5);
        assert_eq!(parsed.matches[0].column, 3);
        assert_eq!(parsed.matches[0].end_line, 5);
        assert_eq!(parsed.matches[0].end_column, 9);
    }
}
