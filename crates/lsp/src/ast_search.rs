//! Structural code search backed by streaming `ast-grep`.

use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use krakozhia_protocol::lang::normalize_language;
use serde::Deserialize;
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, BufReader};
use tokio::process::Child;
use tokio::time::{Instant, timeout_at};

use crate::error::LspServiceError;
use crate::process::{
    CappedBuffer, CappedPipeTask, PIPE_DRAIN_TIMEOUT, ProcessGroupGuard, spawn_in_process_group,
    terminate_and_wait,
};
use crate::workspace::paths::to_repo_relative_posix_with_canon;

const DEFAULT_MATCH_LIMIT: usize = 50;
const MAX_MATCH_LIMIT: usize = 200;
const MAX_AST_GREP_LINE_BYTES: usize = 1024 * 1024;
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

/// Executes `ast-grep` inside `repo_dir`, stopping early once `limit + 1` matches arrive.
pub(crate) async fn run_ast_search(
    ast_grep_bin: &str,
    repo_dir: &Path,
    query: &AstSearchQuery,
    req_timeout: Duration,
) -> Result<AstSearchOutput, LspServiceError> {
    let args = build_ast_grep_args(repo_dir, query)?;
    let limit = query
        .limit
        .unwrap_or(DEFAULT_MATCH_LIMIT)
        .clamp(1, MAX_MATCH_LIMIT);
    let canon_root = tokio::task::spawn_blocking({
        let repo_dir = repo_dir.to_path_buf();
        move || fs::canonicalize(repo_dir).ok()
    })
    .await
    .ok()
    .flatten();

    let (mut child, mut pg_guard) = spawn_in_process_group(
        ast_grep_bin,
        &args,
        repo_dir,
        &[],
        Stdio::null(),
        Stdio::piped(),
        Stdio::piped(),
    )
    .map_err(|err| LspServiceError::Unavailable(format!("ast-grep unavailable: {err}")))?;

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| LspServiceError::Internal("ast-grep stdout pipe missing".to_string()))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| LspServiceError::Internal("ast-grep stderr pipe missing".to_string()))?;
    let stderr_task = CappedPipeTask::spawn(stderr, MAX_AST_GREP_STDERR_BYTES);
    let mut reader = BufReader::new(stdout);
    let mut line_buf = Vec::new();
    let mut path_cache: HashMap<String, Option<String>> = HashMap::new();
    let mut matches = Vec::new();
    let mut truncated = false;
    let deadline = Instant::now() + req_timeout;

    loop {
        line_buf.clear();
        let read_res = timeout_at(
            deadline,
            (&mut reader)
                .take(MAX_AST_GREP_LINE_BYTES as u64 + 1)
                .read_until(b'\n', &mut line_buf),
        )
        .await;
        match read_res {
            Err(_) => {
                drop(reader);
                stop_ast_grep(&mut child, &mut pg_guard, stderr_task).await;
                return Err(LspServiceError::Timeout(
                    "ast-grep search timed out".to_string(),
                ));
            }
            Ok(Err(err)) => {
                drop(reader);
                stop_ast_grep(&mut child, &mut pg_guard, stderr_task).await;
                return Err(LspServiceError::Internal(format!(
                    "ast-grep read failed: {err}"
                )));
            }
            Ok(Ok(0)) => break,
            Ok(Ok(_)) => {
                if line_buf.len() > MAX_AST_GREP_LINE_BYTES {
                    truncated = true;
                    break;
                }
                let Ok(line) = std::str::from_utf8(&line_buf) else {
                    continue;
                };
                if let Some(raw) = parse_raw_ast_grep_line(line)
                    && let Some(path) = resolve_match_path(
                        &raw.file,
                        repo_dir,
                        canon_root.as_deref(),
                        &mut path_cache,
                    )
                    .await
                {
                    if matches.len() >= limit {
                        truncated = true;
                        break;
                    }
                    matches.push(build_ast_search_match(raw, path));
                }
            }
        }
    }

    drop(reader);
    if truncated {
        stop_ast_grep(&mut child, &mut pg_guard, stderr_task).await;
        return Ok(AstSearchOutput { matches, truncated });
    }

    let status = match timeout_at(deadline, child.wait()).await {
        Ok(Ok(status)) => {
            pg_guard.disarm();
            status
        }
        Ok(Err(err)) => {
            stop_ast_grep(&mut child, &mut pg_guard, stderr_task).await;
            return Err(err.into());
        }
        Err(_) => {
            stop_ast_grep(&mut child, &mut pg_guard, stderr_task).await;
            return Err(LspServiceError::Timeout(
                "ast-grep search timed out".to_string(),
            ));
        }
    };
    let stderr_buf = stderr_task.drain(PIPE_DRAIN_TIMEOUT).await;
    classify_ast_grep_exit(
        status.code(),
        exit_signal(&status),
        matches,
        truncated,
        &stderr_buf,
    )
}

#[cfg(unix)]
fn exit_signal(status: &ExitStatus) -> Option<i32> {
    use std::os::unix::process::ExitStatusExt as _;
    status.signal()
}

#[cfg(not(unix))]
fn exit_signal(_status: &ExitStatus) -> Option<i32> {
    None
}

#[cfg(unix)]
fn is_sigpipe(signal: Option<i32>) -> bool {
    signal == Some(libc::SIGPIPE)
}

#[cfg(not(unix))]
fn is_sigpipe(_signal: Option<i32>) -> bool {
    false
}

fn classify_ast_grep_exit(
    exit_code: Option<i32>,
    signal: Option<i32>,
    matches: Vec<AstSearchMatch>,
    truncated: bool,
    stderr_buf: &CappedBuffer,
) -> Result<AstSearchOutput, LspServiceError> {
    // ast-grep exits with code 1 when zero matches are found.
    match exit_code {
        Some(0 | 1) => Ok(AstSearchOutput { matches, truncated }),
        None if stderr_buf.discard_limit_hit && is_sigpipe(signal) => Ok(AstSearchOutput {
            matches,
            truncated: true,
        }),
        None => Err(LspServiceError::Internal(
            "ast-grep terminated by signal".to_string(),
        )),
        Some(_) => {
            let stderr_text = String::from_utf8_lossy(&stderr_buf.bytes);
            let detail = krakozhia_protocol::sanitize_inline(stderr_text.trim(), Some(300));
            Err(LspServiceError::InvalidArgument(format!(
                "ast-grep failed: {detail}"
            )))
        }
    }
}

async fn stop_ast_grep(
    child: &mut Child,
    pg_guard: &mut ProcessGroupGuard,
    stderr_task: CappedPipeTask,
) {
    terminate_and_wait(child, pg_guard).await;
    stderr_task.abort();
}

async fn resolve_match_path(
    raw_file: &str,
    repo_dir: &Path,
    canon_root: Option<&Path>,
    cache: &mut HashMap<String, Option<String>>,
) -> Option<String> {
    if let Some(cached) = cache.get(raw_file) {
        return cached.clone();
    }
    let trimmed = raw_file.trim();
    let resolved = if trimmed.is_empty() {
        None
    } else if Path::new(trimmed).is_absolute() {
        let repo_dir = repo_dir.to_path_buf();
        let canon_root = canon_root.map(Path::to_path_buf);
        let candidate = trimmed.to_string();
        tokio::task::spawn_blocking(move || {
            to_repo_relative_posix_with_canon(
                &repo_dir,
                canon_root.as_deref(),
                Path::new(&candidate),
            )
        })
        .await
        .ok()
        .flatten()
    } else {
        let mut rel = trimmed;
        while let Some(rest) = rel.strip_prefix("./") {
            rel = rest;
        }
        to_repo_relative_posix_with_canon(repo_dir, canon_root, Path::new(rel))
    };
    cache.insert(raw_file.to_string(), resolved.clone());
    resolved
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

fn parse_raw_ast_grep_line(line: &str) -> Option<RawAstGrepMatch> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    serde_json::from_str::<RawAstGrepMatch>(trimmed).ok()
}

fn build_ast_search_match(raw: RawAstGrepMatch, path: String) -> AstSearchMatch {
    AstSearchMatch {
        path,
        line: raw.range.start.line.saturating_add(1),
        column: raw.range.start.column.saturating_add(1),
        end_line: raw.range.end.line.saturating_add(1),
        end_column: raw.range.end.column.saturating_add(1),
        text: krakozhia_protocol::truncate_utf8(&raw.text, 512).to_string(),
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use tempfile::TempDir;

    use super::*;

    fn write_script(dir: &Path, name: &str, body: &str) -> String {
        let path = dir.join(name);
        fs::write(&path, body).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path.to_string_lossy().into_owned()
    }

    fn test_query(limit: Option<usize>) -> AstSearchQuery {
        AstSearchQuery {
            pattern: "foo($A)".to_string(),
            language: "rust".to_string(),
            path_glob: None,
            limit,
        }
    }

    #[test]
    fn ast_grep_validation_and_line_parsing_work() {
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

        let line = r#"{"text":"foo(1)","range":{"start":{"line":4,"column":2},"end":{"line":4,"column":8}},"file":"src/lib.rs"}"#;
        let raw = parse_raw_ast_grep_line(line).unwrap();
        let path =
            to_repo_relative_posix_with_canon(Path::new("/tmp/repo"), None, Path::new(&raw.file))
                .unwrap();
        let parsed = build_ast_search_match(raw, path);
        assert_eq!(parsed.path, "src/lib.rs");
        assert_eq!(parsed.line, 5);
        assert_eq!(parsed.column, 3);
        assert_eq!(parsed.end_line, 5);
        assert_eq!(parsed.end_column, 9);
    }

    #[tokio::test]
    async fn run_ast_search_handles_early_stop_oversized_line_timeout_and_exit_codes() {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        fs::create_dir_all(repo.join("src")).unwrap();
        fs::write(repo.join("src/lib.rs"), "fn foo() {}\n").unwrap();

        let early_stop_bin = write_script(
            tmp.path(),
            "early-stop.sh",
            "#!/bin/sh\n\
             printf '%s\\n' '{\"text\":\"foo(1)\",\"range\":{\"start\":{\"line\":0,\"column\":0},\"end\":{\"line\":0,\"column\":6}},\"file\":\"./src/lib.rs\"}'\n\
             printf '%s\\n' '{\"text\":\"foo(2)\",\"range\":{\"start\":{\"line\":1,\"column\":0},\"end\":{\"line\":1,\"column\":6}},\"file\":\"./src/lib.rs\"}'\n\
             printf '%s\\n' '{\"text\":\"foo(3)\",\"range\":{\"start\":{\"line\":2,\"column\":0},\"end\":{\"line\":2,\"column\":6}},\"file\":\"./src/lib.rs\"}'\n\
             sleep 30\n",
        );
        let early = run_ast_search(
            &early_stop_bin,
            &repo,
            &test_query(Some(2)),
            Duration::from_secs(2),
        )
        .await
        .unwrap();
        assert_eq!(early.matches.len(), 2);
        assert!(early.truncated);
        assert_eq!(early.matches[0].path, "src/lib.rs");

        let huge_line = "x".repeat(MAX_AST_GREP_LINE_BYTES + 16);
        let oversized_path = tmp.path().join("oversized.sh");
        let oversized_body = format!(
            "#!/bin/sh\n\
             printf '%s\\n' '{{\"text\":\"foo(1)\",\"range\":{{\"start\":{{\"line\":0,\"column\":0}},\"end\":{{\"line\":0,\"column\":6}}}},\"file\":\"src/lib.rs\"}}'\n\
             printf '%s\\n' '{huge_line}'\n"
        );
        fs::write(&oversized_path, oversized_body).unwrap();
        fs::set_permissions(&oversized_path, fs::Permissions::from_mode(0o755)).unwrap();
        let oversized = run_ast_search(
            &oversized_path.to_string_lossy(),
            &repo,
            &test_query(Some(10)),
            Duration::from_secs(5),
        )
        .await
        .unwrap();
        assert_eq!(oversized.matches.len(), 1);
        assert!(oversized.truncated);

        let timeout_bin = write_script(tmp.path(), "timeout.sh", "#!/bin/sh\nsleep 30\n");
        let timeout_res = run_ast_search(
            &timeout_bin,
            &repo,
            &test_query(Some(10)),
            Duration::from_millis(150),
        )
        .await;
        assert!(matches!(timeout_res, Err(LspServiceError::Timeout(_))));

        let no_match_bin = write_script(tmp.path(), "nomatch.sh", "#!/bin/sh\nexit 1\n");
        let empty = run_ast_search(
            &no_match_bin,
            &repo,
            &test_query(Some(10)),
            Duration::from_secs(2),
        )
        .await
        .unwrap();
        assert!(empty.matches.is_empty());
        assert!(!empty.truncated);

        let fail_bin = write_script(
            tmp.path(),
            "fail.sh",
            "#!/bin/sh\nprintf 'bad pattern syntax\\n' >&2\nexit 2\n",
        );
        let fail_res = run_ast_search(
            &fail_bin,
            &repo,
            &test_query(Some(10)),
            Duration::from_secs(2),
        )
        .await;
        match fail_res {
            Err(LspServiceError::InvalidArgument(msg)) => {
                assert!(
                    msg.contains("bad pattern syntax"),
                    "unexpected error: {msg}"
                );
            }
            other => panic!("expected InvalidArgument, got {other:?}"),
        }

        let signal_bin = write_script(tmp.path(), "signal.sh", "#!/bin/sh\nkill -KILL $$\n");
        let signal_res = run_ast_search(
            &signal_bin,
            &repo,
            &test_query(Some(10)),
            Duration::from_secs(2),
        )
        .await;
        match signal_res {
            Err(LspServiceError::Internal(msg)) => {
                assert!(
                    msg.contains("terminated by signal"),
                    "unexpected error: {msg}"
                );
            }
            other => panic!("expected Internal signal error, got {other:?}"),
        }
    }

    #[cfg(unix)]
    #[test]
    fn classify_ast_grep_exit_handles_codes_sigpipe_and_crashes() {
        let sample = vec![AstSearchMatch {
            path: "src/lib.rs".to_string(),
            line: 1,
            column: 1,
            end_line: 1,
            end_column: 5,
            text: "foo()".to_string(),
        }];
        let cases = [
            (Some(0), None, false, b"".as_slice(), "ok_false"),
            (Some(1), None, false, b"".as_slice(), "ok_false"),
            (Some(2), None, false, b"bad syntax".as_slice(), "invalid"),
            (None, Some(libc::SIGPIPE), true, b"".as_slice(), "ok_true"),
            (None, Some(libc::SIGPIPE), false, b"".as_slice(), "internal"),
            (None, Some(libc::SIGKILL), true, b"".as_slice(), "internal"),
        ];
        for (code, sig, discard_hit, stderr, expected) in cases {
            let buf = CappedBuffer {
                bytes: stderr.to_vec(),
                truncated: discard_hit,
                discard_limit_hit: discard_hit,
            };
            let res = classify_ast_grep_exit(code, sig, sample.clone(), false, &buf);
            match (expected, res) {
                ("ok_false", Ok(out)) => {
                    assert_eq!(out.matches.len(), 1);
                    assert!(!out.truncated);
                }
                ("ok_true", Ok(out)) => {
                    assert_eq!(out.matches.len(), 1);
                    assert!(out.truncated);
                }
                ("invalid", Err(LspServiceError::InvalidArgument(msg))) => {
                    assert!(msg.contains("bad syntax"), "unexpected error: {msg}");
                }
                ("internal", Err(LspServiceError::Internal(msg))) => {
                    assert!(
                        msg.contains("terminated by signal"),
                        "unexpected error: {msg}"
                    );
                }
                (_, other) => panic!("case ({code:?}, {sig:?}, {discard_hit}) got {other:?}"),
            }
        }
    }
}
