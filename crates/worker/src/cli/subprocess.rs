//! Async subprocess executor with bounded pipes, env stripping, and process-group kill.

use std::io;
use std::process::Stdio;
use std::time::Duration;

use thiserror::Error;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, BufReader};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

use super::args::{ReviewerRunOptions, build_reviewer_command_args, normalize_agent_kind};
use super::stream::{AgyStreamParser, CodexStreamParser, StreamLineParser};
use crate::env::{FilterOptions, filter_env, kill_process_group, terminate_process_group};

/// Maximum JSONL line length accepted from reviewer stdout (4 MiB).
pub const MAX_REVIEWER_JSONL_LINE_BYTES: usize = 4 << 20;
/// Maximum output file size read from reviewer `--output-last-message` (4 MiB).
pub const MAX_REVIEWER_OUTPUT_BYTES: u64 = 4 << 20;
/// Maximum stderr bytes captured from a reviewer subprocess (64 KiB).
pub const MAX_REVIEWER_STDERR_BYTES: usize = 64 << 10;

const PROCESS_TERM_GRACE: Duration = Duration::from_secs(5);
const STDERR_DRAIN_TIMEOUT: Duration = Duration::from_secs(2);

/// Error returned while preparing or executing reviewer CLI subprocesses.
#[derive(Debug, Error)]
pub enum RunnerError {
    /// Unsupported reviewer backend.
    #[error("unsupported reviewer {0}")]
    UnsupportedReviewer(String),
    /// Invalid effort or argument value.
    #[error("{0}")]
    Invalid(String),
    /// Structured JSON decoding failed.
    #[error("{0}")]
    Json(String),
    /// Subprocess was cancelled before completion.
    #[error("reviewer subprocess cancelled")]
    Cancelled,
    /// Subprocess exited with a failure status, stream error, or oversized stdout line.
    #[error("{message}")]
    Exit {
        /// Human-readable error message.
        message: String,
        /// Partial CLI result captured before failure.
        result: ReviewerCliResult,
    },
    /// Filesystem or process I/O error.
    #[error("{0}")]
    Io(#[from] io::Error),
}

/// Final output captured from one reviewer CLI subprocess run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReviewerCliResult {
    /// Latest extracted session or thread ID.
    pub session_id: String,
    /// Final response text (`out_file` overrides stdout when non-empty).
    pub final_text: String,
    /// Captured stderr text (capped at 64 KiB).
    pub stderr: String,
}

/// Runs one `agy` or `codex` subprocess with strict env filtering and bounded stdout/stderr.
pub async fn run_reviewer_cli(
    opts: &ReviewerRunOptions,
    cancel: &CancellationToken,
    mut on_progress: impl FnMut(&str, &str) + Send,
) -> Result<ReviewerCliResult, RunnerError> {
    let kind = normalize_agent_kind(&opts.reviewer, &opts.binary)?;
    let args = build_reviewer_command_args(opts)?;

    let mut base_env: Vec<(String, String)> = std::env::vars().collect();
    if kind == "agy"
        && let Some(val) = opts.agy_sandbox_flag.as_deref()
        && !val.trim().is_empty()
    {
        base_env.push((
            "AGY_CLI_ALLOW_AUTO_AGENT_MODE_WITHOUT_SANDBOX".to_string(),
            val.trim().to_string(),
        ));
    }
    let filtered_env = filter_env(
        &base_env,
        &FilterOptions {
            allow_agy_sandbox_flag: kind == "agy",
            extra: &opts.env,
        },
    );

    let mut cmd = Command::new(&opts.binary);
    cmd.args(&args)
        .current_dir(&opts.work_dir)
        .env_clear()
        .envs(filtered_env)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    cmd.process_group(0);

    let mut child = cmd.spawn()?;
    let pid = child.id();
    let Some(stdout) = child.stdout.take() else {
        return Err(RunnerError::Io(io::Error::other("missing stdout pipe")));
    };
    let Some(stderr) = child.stderr.take() else {
        return Err(RunnerError::Io(io::Error::other("missing stderr pipe")));
    };

    let mut stderr_task = tokio::spawn(read_stderr_capped(stderr));
    let mut parser: Box<dyn StreamLineParser> = if kind == "codex" {
        Box::new(CodexStreamParser::default())
    } else {
        Box::new(AgyStreamParser::default())
    };
    let mut stdout_reader = BufReader::new(stdout);
    let mut line_buf = Vec::new();
    let mut cancelled = false;
    let mut oversized = false;
    let mut read_error = None;

    loop {
        line_buf.clear();
        tokio::select! {
            biased;
            () = cancel.cancelled() => {
                cancelled = true;
                break;
            }
            read_res = read_bounded_line(&mut stdout_reader, &mut line_buf, MAX_REVIEWER_JSONL_LINE_BYTES) => {
                match read_res {
                    Ok(LineRead::Eof) => break,
                    Ok(LineRead::Oversized) => {
                        oversized = true;
                        break;
                    }
                    Err(err) => {
                        read_error = Some(err.to_string());
                        break;
                    }
                    Ok(LineRead::Line) => {
                        if let Ok(line) = std::str::from_utf8(&line_buf) {
                            parser.process_line(line, &mut on_progress);
                        }
                    }
                }
            }
        }
    }
    drop(stdout_reader);

    let status = if cancelled || oversized || read_error.is_some() {
        terminate_and_wait(&mut child, pid, PROCESS_TERM_GRACE).await
    } else {
        tokio::select! {
            biased;
            () = cancel.cancelled() => {
                cancelled = true;
                terminate_and_wait(&mut child, pid, PROCESS_TERM_GRACE).await
            }
            res = child.wait() => Some(res?),
        }
    };

    let stderr_text = match tokio::time::timeout(STDERR_DRAIN_TIMEOUT, &mut stderr_task).await {
        Ok(Ok(text)) => text,
        Ok(Err(_)) => String::new(),
        Err(_) => {
            stderr_task.abort();
            String::new()
        }
    };
    if cancelled {
        return Err(RunnerError::Cancelled);
    }

    let parsed = parser.finish();
    let mut final_text = parsed.final_text;
    let mut out_file_err = None;
    if let Some(out_file) = opts.out_file.clone() {
        match tokio::task::spawn_blocking(move || read_bounded_file(out_file)).await {
            Ok(Ok(raw)) => {
                let trimmed = raw.trim();
                if !trimmed.is_empty() {
                    final_text = trimmed.to_string();
                }
            }
            Ok(Err(err)) if err.kind() == io::ErrorKind::NotFound => {}
            Ok(Err(err)) => {
                out_file_err = Some(format!("failed to read reviewer output file: {err}"));
            }
            Err(err) => {
                out_file_err = Some(format!("output file reader failed: {err}"));
            }
        }
    }
    let result = ReviewerCliResult {
        session_id: parsed.session_id,
        final_text: final_text.trim().to_string(),
        stderr: stderr_text.trim().to_string(),
    };

    if let Some(err) = out_file_err {
        return Err(RunnerError::Exit {
            message: err,
            result,
        });
    }

    if let Some(err) = read_error {
        return Err(RunnerError::Exit {
            message: format!("stdout read error: {err}"),
            result,
        });
    }
    if oversized {
        return Err(RunnerError::Exit {
            message: format!("stdout line exceeded {MAX_REVIEWER_JSONL_LINE_BYTES} bytes limit"),
            result,
        });
    }
    let Some(exit_status) = status else {
        return Err(RunnerError::Cancelled);
    };
    if !exit_status.success() {
        let message = if parsed.stream_error.is_empty() {
            format!("exit status {exit_status}")
        } else {
            format!("exit status {exit_status}: {}", parsed.stream_error)
        };
        return Err(RunnerError::Exit { message, result });
    }
    if !parsed.stream_error.is_empty() {
        return Err(RunnerError::Exit {
            message: parsed.stream_error,
            result,
        });
    }
    Ok(result)
}

enum LineRead {
    Eof,
    Line,
    Oversized,
}

async fn terminate_and_wait(
    child: &mut tokio::process::Child,
    pid: Option<u32>,
    grace: Duration,
) -> Option<std::process::ExitStatus> {
    if let Some(child_pid) = pid {
        let _ = terminate_process_group(child_pid);
    }
    match tokio::time::timeout(grace, child.wait()).await {
        Ok(res) => res.ok(),
        Err(_) => {
            if let Some(child_pid) = pid {
                let _ = kill_process_group(child_pid);
            } else {
                let _ = child.kill().await;
            }
            tokio::time::timeout(grace, child.wait())
                .await
                .ok()
                .and_then(Result::ok)
        }
    }
}

fn read_bounded_file(path: std::path::PathBuf) -> io::Result<String> {
    use std::io::Read as _;
    let file = std::fs::File::open(path)?;
    let mut buf = Vec::new();
    file.take(MAX_REVIEWER_OUTPUT_BYTES + 1)
        .read_to_end(&mut buf)?;
    if buf.len() as u64 > MAX_REVIEWER_OUTPUT_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("output file exceeded {MAX_REVIEWER_OUTPUT_BYTES} bytes limit"),
        ));
    }
    String::from_utf8(buf).map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))
}

async fn read_bounded_line<R: AsyncRead + Unpin>(
    reader: &mut BufReader<R>,
    out: &mut Vec<u8>,
    limit: usize,
) -> io::Result<LineRead> {
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return Ok(if out.is_empty() {
                LineRead::Eof
            } else {
                LineRead::Line
            });
        }
        if let Some(pos) = available.iter().position(|b| *b == b'\n') {
            if out.len() + pos > limit {
                reader.consume(pos + 1);
                return Ok(LineRead::Oversized);
            }
            out.extend_from_slice(&available[..pos]);
            reader.consume(pos + 1);
            return Ok(LineRead::Line);
        }
        let len = available.len();
        if out.len() + len > limit {
            reader.consume(len);
            return Ok(LineRead::Oversized);
        }
        out.extend_from_slice(available);
        reader.consume(len);
    }
}

async fn read_stderr_capped(mut stderr: impl AsyncRead + Unpin) -> String {
    let mut captured = Vec::with_capacity(MAX_REVIEWER_STDERR_BYTES.min(8192));
    let mut chunk = [0u8; 4096];
    loop {
        match stderr.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let remain = MAX_REVIEWER_STDERR_BYTES.saturating_sub(captured.len());
                if remain > 0 {
                    captured.extend_from_slice(&chunk[..n.min(remain)]);
                }
            }
        }
    }
    String::from_utf8_lossy(&captured).into_owned()
}
