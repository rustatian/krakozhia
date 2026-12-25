//! Async subprocess executor with bounded pipes, env stripping, and PID-reuse-safe process-group kill.

use std::io;
use std::process::Stdio;
use std::time::{Duration, Instant};

use thiserror::Error;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, BufReader};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

use super::args::{ReviewerRunOptions, build_reviewer_command_args};
use super::stream::ReviewerStreamParser;
use crate::env::{FilterOptions, filter_env, kill_process_group, terminate_process_group};

/// Maximum JSONL line length accepted from reviewer stdout (4 MiB).
pub const MAX_REVIEWER_JSONL_LINE_BYTES: usize = 4 << 20;
/// Maximum stderr bytes captured from a reviewer subprocess (64 KiB).
pub const MAX_REVIEWER_STDERR_BYTES: usize = 64 << 10;

const PROCESS_TERM_GRACE: Duration = Duration::from_secs(5);
const PROCESS_POLL_INTERVAL: Duration = Duration::from_millis(25);
const STDERR_DRAIN_TIMEOUT: Duration = Duration::from_secs(2);

/// Error returned while preparing or executing reviewer CLI subprocesses.
#[derive(Debug, Error)]
pub enum RunnerError {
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
    /// Latest extracted session or conversation ID.
    pub session_id: String,
    /// Final response text.
    pub final_text: String,
    /// Captured stderr text (capped at 64 KiB).
    pub stderr: String,
}

struct ProcessGroupGuard {
    pid: Option<u32>,
}

impl ProcessGroupGuard {
    fn arm(pid: Option<u32>) -> Self {
        Self { pid }
    }

    fn disarm(&mut self) {
        self.pid = None;
    }
}

impl Drop for ProcessGroupGuard {
    fn drop(&mut self) {
        if let Some(pid) = self.pid {
            let _ = kill_process_group(pid);
        }
    }
}

/// Runs one reviewer CLI subprocess with strict env filtering and bounded stdout/stderr.
pub async fn run_reviewer_cli(
    opts: &ReviewerRunOptions,
    cancel: &CancellationToken,
    mut on_progress: impl FnMut(&str, &str) + Send,
) -> Result<ReviewerCliResult, RunnerError> {
    let args = build_reviewer_command_args(opts);

    let mut base_env: Vec<(String, String)> = std::env::vars().collect();
    let sandbox_val = opts
        .sandbox_flag
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty());
    if let Some(val) = sandbox_val {
        base_env.push((
            "AGY_CLI_ALLOW_AUTO_AGENT_MODE_WITHOUT_SANDBOX".to_string(),
            val.to_string(),
        ));
    }
    let filtered_env = filter_env(
        &base_env,
        &FilterOptions {
            allow_sandbox_flag: sandbox_val.is_some(),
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
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);

    let mut child = cmd.spawn()?;
    let pid = child.id();
    let mut pg_guard = ProcessGroupGuard::arm(pid);
    let Some(stdout) = child.stdout.take() else {
        return Err(RunnerError::Io(io::Error::other("missing stdout pipe")));
    };
    let Some(stderr) = child.stderr.take() else {
        return Err(RunnerError::Io(io::Error::other("missing stderr pipe")));
    };

    let mut stderr_task = tokio::spawn(read_stderr_capped(stderr));
    let mut parser = ReviewerStreamParser::default();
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

    let mut wait_err = None;
    let status = if cancelled || oversized || read_error.is_some() {
        let status = terminate_and_wait(&mut child, pid, PROCESS_TERM_GRACE).await;
        if status.is_some() {
            pg_guard.disarm();
        }
        status
    } else {
        tokio::select! {
            biased;
            () = cancel.cancelled() => {
                cancelled = true;
                let status = terminate_and_wait(&mut child, pid, PROCESS_TERM_GRACE).await;
                if status.is_some() {
                    pg_guard.disarm();
                }
                status
            }
            res = child.wait() => match res {
                Ok(status) => {
                    pg_guard.disarm();
                    Some(status)
                }
                Err(err) => {
                    wait_err = Some(err);
                    None
                }
            }
        }
    };

    let stderr_text = match tokio::time::timeout(STDERR_DRAIN_TIMEOUT, &mut stderr_task).await {
        Ok(Ok(text)) => text,
        Ok(Err(err)) => {
            tracing::warn!(error = %err, "reviewer stderr reader task failed");
            String::new()
        }
        Err(_) => {
            tracing::warn!("timed out draining reviewer stderr");
            stderr_task.abort();
            let _ = stderr_task.await;
            String::new()
        }
    };
    if let Some(err) = wait_err {
        return Err(RunnerError::Io(err));
    }
    if cancelled {
        return Err(RunnerError::Cancelled);
    }

    let parsed = parser.finish();
    let result = ReviewerCliResult {
        session_id: parsed.session_id,
        final_text: parsed.final_text.trim().to_string(),
        stderr: stderr_text.trim().to_string(),
    };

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
    let Some(child_pid) = pid else {
        let _ = child.kill().await;
        return tokio::time::timeout(grace, child.wait())
            .await
            .ok()
            .and_then(Result::ok);
    };
    let _ = terminate_process_group(child_pid);
    // Wait up to `grace` while keeping the direct child unreaped (`WNOWAIT`), then send
    // `SIGKILL` to the entire process group before reaping so `SIGTERM`-ignoring grandchildren
    // cannot survive and PID reuse cannot occur before `kill(-pid, SIGKILL)`.
    wait_for_exit_unreaped(child_pid, grace).await;
    let _ = kill_process_group(child_pid);
    tokio::time::timeout(grace, child.wait())
        .await
        .ok()
        .and_then(Result::ok)
}

#[cfg(unix)]
async fn wait_for_exit_unreaped(pid: u32, grace: Duration) {
    if pid == 0 || pid > i32::MAX as u32 {
        return;
    }
    let deadline = Instant::now() + grace;
    loop {
        // SAFETY: `siginfo_t` is a C POD struct zero-initialized before `waitid` populates it;
        // `pid` is validated in `1..=i32::MAX` and `WNOWAIT | WNOHANG` does not reap or block.
        let exited_or_gone = unsafe {
            let mut info: libc::siginfo_t = std::mem::zeroed();
            let rc = libc::waitid(
                libc::P_PID,
                pid as libc::id_t,
                &mut info,
                libc::WEXITED | libc::WNOWAIT | libc::WNOHANG,
            );
            if rc == 0 {
                info.si_signo != 0
            } else {
                io::Error::last_os_error().raw_os_error() != Some(libc::EINTR)
            }
        };
        if exited_or_gone || Instant::now() >= deadline {
            return;
        }
        tokio::time::sleep(PROCESS_POLL_INTERVAL).await;
    }
}

#[cfg(not(unix))]
async fn wait_for_exit_unreaped(_pid: u32, grace: Duration) {
    tokio::time::sleep(grace).await;
}

async fn read_bounded_line<R: AsyncRead + Unpin>(
    reader: &mut BufReader<R>,
    out: &mut Vec<u8>,
    limit: usize,
) -> io::Result<LineRead> {
    let mut seen_any = false;
    loop {
        let buf = reader.fill_buf().await?;
        if buf.is_empty() {
            return Ok(if seen_any {
                LineRead::Line
            } else {
                LineRead::Eof
            });
        }
        seen_any = true;
        if let Some(nl) = buf.iter().position(|&b| b == b'\n') {
            if out.len().saturating_add(nl) > limit {
                reader.consume(nl + 1);
                return Ok(LineRead::Oversized);
            }
            out.extend_from_slice(&buf[..nl]);
            if out.last() == Some(&b'\r') {
                out.pop();
            }
            reader.consume(nl + 1);
            return Ok(LineRead::Line);
        }
        let avail = buf.len();
        if out.len().saturating_add(avail) > limit {
            reader.consume(avail);
            return Ok(LineRead::Oversized);
        }
        out.extend_from_slice(buf);
        reader.consume(avail);
    }
}

async fn read_stderr_capped<R: AsyncRead + Unpin>(mut reader: R) -> String {
    let mut captured = Vec::new();
    let mut chunk = [0u8; 4096];
    while let Ok(n) = reader.read(&mut chunk).await {
        if n == 0 {
            break;
        }
        if captured.len() < MAX_REVIEWER_STDERR_BYTES {
            let take = (MAX_REVIEWER_STDERR_BYTES - captured.len()).min(n);
            captured.extend_from_slice(&chunk[..take]);
        }
    }
    String::from_utf8_lossy(&captured).into_owned()
}

#[cfg(all(test, unix))]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    use tempfile::TempDir;

    use super::*;

    fn write_exec(dir: &std::path::Path, name: &str, body: &str) -> std::path::PathBuf {
        let path = dir.join(name);
        fs::write(&path, body).unwrap();
        let mut perms = fs::metadata(&path).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&path, perms).unwrap();
        path
    }

    async fn wait_for_pid_file(path: &std::path::Path, timeout: Duration) -> libc::pid_t {
        let deadline = Instant::now() + timeout;
        loop {
            if let Ok(raw) = fs::read_to_string(path)
                && let Ok(pid) = raw.trim().parse::<libc::pid_t>()
                && pid > 0
            {
                return pid;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for valid grandchild PID in {}",
                path.display()
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    async fn assert_pid_exits(pid: libc::pid_t, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        loop {
            // SAFETY: kill(pid, 0) only probes whether the process still exists.
            if unsafe { libc::kill(pid, 0) } == -1 {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "grandchild {pid} still alive after {timeout:?}"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    #[tokio::test]
    async fn cancel_kills_sigterm_ignoring_grandchild_even_when_direct_child_exits_on_sigterm() {
        let tmp = TempDir::new().unwrap();
        let pid_file = tmp.path().join("grandchild.pid");
        // Direct child handles SIGTERM and exits immediately; grandchild ignores SIGTERM.
        let script = write_exec(
            tmp.path(),
            "parent-exits-child-ignores",
            &format!(
                "#!/bin/sh\ntrap 'exit 0' TERM\nsh -c 'trap \"\" TERM; echo $$ > \"{}\"; while true; do sleep 1; done' &\necho '{{\"type\":\"init\",\"conversation_id\":\"c1\"}}'\nwhile true; do sleep 1; done\n",
                pid_file.display()
            ),
        );
        let opts = ReviewerRunOptions {
            binary: script,
            prompt: "hi".to_string(),
            work_dir: tmp.path().to_path_buf(),
            ref_dir: tmp.path().to_path_buf(),
            ..Default::default()
        };
        let cancel = CancellationToken::new();
        let cancel_trigger = cancel.clone();
        let pid_check = pid_file.clone();
        let trigger_task = tokio::spawn(async move {
            let pid = wait_for_pid_file(&pid_check, Duration::from_secs(5)).await;
            cancel_trigger.cancel();
            pid
        });

        let err = tokio::time::timeout(
            Duration::from_secs(10),
            run_reviewer_cli(&opts, &cancel, |_, _| {}),
        )
        .await
        .expect("cancel must not hang")
        .unwrap_err();
        let grandchild_pid = trigger_task.await.expect("grandchild PID must be written");
        assert!(matches!(err, RunnerError::Cancelled), "got {err:?}");
        assert_pid_exits(grandchild_pid, Duration::from_secs(2)).await;
    }

    #[tokio::test]
    async fn oversized_stdout_without_newline_terminates_child_with_limit_error() {
        let tmp = TempDir::new().unwrap();
        let no_nl = write_exec(
            tmp.path(),
            "no-newline-reviewer",
            &format!(
                "#!/bin/sh\nhead -c {} /dev/zero | tr '\\0' 'x'\n",
                MAX_REVIEWER_JSONL_LINE_BYTES + 2048
            ),
        );
        let opts = ReviewerRunOptions {
            binary: no_nl,
            prompt: "hi".to_string(),
            work_dir: tmp.path().to_path_buf(),
            ref_dir: tmp.path().to_path_buf(),
            ..Default::default()
        };
        let err = tokio::time::timeout(
            Duration::from_secs(10),
            run_reviewer_cli(&opts, &CancellationToken::new(), |_, _| {}),
        )
        .await
        .expect("no-newline oversized line must not hang")
        .unwrap_err();
        assert!(err.to_string().contains("exceeded"), "got {err}");
    }
}
