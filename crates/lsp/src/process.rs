//! Bounded subprocess execution with POSIX process-group cleanup.

use std::io;
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt as _};
use tokio::process::{Child, Command};
use tokio::time::timeout;

#[cfg(unix)]
const PROCESS_TERM_GRACE: Duration = Duration::from_secs(3);
#[cfg(unix)]
const PROCESS_POLL_INTERVAL: Duration = Duration::from_millis(25);
const STDERR_DRAIN_TIMEOUT: Duration = Duration::from_secs(2);

/// Result of running one bounded command to completion or timeout.
pub(crate) struct CommandOutput {
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub stdout: Vec<u8>,
    pub stdout_truncated: bool,
    pub stderr: Vec<u8>,
    pub stderr_truncated: bool,
}

#[derive(Default)]
struct CappedBuffer {
    bytes: Vec<u8>,
    truncated: bool,
}

/// Ensures a spawned child process group is killed if its owner drops early.
pub(crate) struct ProcessGroupGuard {
    pid: Option<u32>,
}

impl ProcessGroupGuard {
    pub(crate) fn new(pid: Option<u32>) -> Self {
        Self { pid }
    }

    pub(crate) fn disarm(&mut self) {
        self.pid = None;
    }
}

impl Drop for ProcessGroupGuard {
    fn drop(&mut self) {
        if let Some(pid) = self.pid.take() {
            kill_process_group(pid, SignalKind::Kill);
        }
    }
}

#[cfg(unix)]
pub(crate) enum SignalKind {
    Term,
    Kill,
}

#[cfg(not(unix))]
pub(crate) enum SignalKind {
    Kill,
}

#[cfg(unix)]
pub(crate) fn kill_process_group(pid: u32, signal: SignalKind) {
    let Ok(pgid) = libc::pid_t::try_from(pid) else {
        return;
    };
    if pgid <= 0 {
        return;
    }
    let sig = match signal {
        SignalKind::Term => libc::SIGTERM,
        SignalKind::Kill => libc::SIGKILL,
    };
    // Safety: pgid is positive so -pgid targets the child's own process group created via process_group(0).
    unsafe {
        let _ = libc::kill(-pgid, sig);
    }
}

#[cfg(not(unix))]
pub(crate) fn kill_process_group(_pid: u32, _signal: SignalKind) {}

#[cfg(unix)]
fn is_child_exited_nowait(pid: u32) -> bool {
    let raw_pid: libc::id_t = pid;
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    // Safety: info is writable and initialized; WNOWAIT keeps the child unreaped until child.wait().
    let rc = unsafe {
        libc::waitid(
            libc::P_PID,
            raw_pid,
            &mut info,
            libc::WEXITED | libc::WNOWAIT | libc::WNOHANG,
        )
    };
    if rc != 0 {
        return io::Error::last_os_error().raw_os_error() != Some(libc::EINTR);
    }
    // Safety: si_pid is valid when waitid returns 0 (0 means child has not exited yet).
    unsafe { info.si_pid() != 0 }
}

/// Sends SIGTERM, waits up to `PROCESS_TERM_GRACE`, then sends SIGKILL and reaps the child.
pub(crate) async fn terminate_and_wait(child: &mut Child, pg_guard: &mut ProcessGroupGuard) {
    #[cfg(unix)]
    if let Some(pid) = child.id() {
        kill_process_group(pid, SignalKind::Term);
        let deadline = tokio::time::Instant::now() + PROCESS_TERM_GRACE;
        while tokio::time::Instant::now() < deadline {
            if is_child_exited_nowait(pid) {
                break;
            }
            tokio::time::sleep(PROCESS_POLL_INTERVAL).await;
        }
        kill_process_group(pid, SignalKind::Kill);
    }
    #[cfg(not(unix))]
    let _ = child.kill().await;

    if matches!(
        timeout(Duration::from_secs(3), child.wait()).await,
        Ok(Ok(_))
    ) {
        pg_guard.disarm();
    }
}

/// Runs a subprocess in its own process group with bounded stdout, stderr, and wall-clock time.
pub(crate) async fn run_command_bounded(
    program: &str,
    args: &[String],
    cwd: &Path,
    envs: &[(String, String)],
    max_stdout_bytes: usize,
    max_stderr_bytes: usize,
    wall_timeout: Duration,
) -> io::Result<CommandOutput> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    for (key, value) in envs {
        cmd.env(key, value);
    }
    #[cfg(unix)]
    cmd.process_group(0);

    let mut child = cmd.spawn()?;
    let mut pg_guard = ProcessGroupGuard::new(child.id());

    let stdout_pipe = child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("stdout pipe missing"))?;
    let stderr_pipe = child
        .stderr
        .take()
        .ok_or_else(|| io::Error::other("stderr pipe missing"))?;

    let stdout_buf = Arc::new(Mutex::new(CappedBuffer::default()));
    let stderr_buf = Arc::new(Mutex::new(CappedBuffer::default()));
    let mut stdout_task = tokio::spawn(read_stream_capped(
        stdout_pipe,
        max_stdout_bytes,
        Arc::clone(&stdout_buf),
    ));
    let mut stderr_task = tokio::spawn(read_stream_capped(
        stderr_pipe,
        max_stderr_bytes,
        Arc::clone(&stderr_buf),
    ));

    let (exit_code, timed_out) = match timeout(wall_timeout, child.wait()).await {
        Ok(Ok(status)) => {
            pg_guard.disarm();
            (status.code(), false)
        }
        Ok(Err(err)) => {
            terminate_and_wait(&mut child, &mut pg_guard).await;
            stdout_task.abort();
            stderr_task.abort();
            return Err(err);
        }
        Err(_) => {
            terminate_and_wait(&mut child, &mut pg_guard).await;
            (None, true)
        }
    };

    let stdout = drain_task(&mut stdout_task, &stdout_buf).await;
    let stderr = drain_task(&mut stderr_task, &stderr_buf).await;
    Ok(CommandOutput {
        exit_code,
        timed_out,
        stdout: stdout.bytes,
        stdout_truncated: stdout.truncated,
        stderr: stderr.bytes,
        stderr_truncated: stderr.truncated,
    })
}

/// Drains a spawned stream reader task, preserving captured bytes if the drain times out.
async fn drain_task(
    task: &mut tokio::task::JoinHandle<()>,
    buffer: &Arc<Mutex<CappedBuffer>>,
) -> CappedBuffer {
    if timeout(STDERR_DRAIN_TIMEOUT, &mut *task).await.is_err() {
        task.abort();
        let _ = (&mut *task).await;
    }
    let mut guard = buffer.lock().unwrap_or_else(PoisonError::into_inner);
    std::mem::take(&mut *guard)
}

async fn read_stream_capped<R: AsyncRead + Unpin>(
    mut reader: R,
    cap: usize,
    buffer: Arc<Mutex<CappedBuffer>>,
) {
    let mut chunk = [0u8; 8192];
    loop {
        match reader.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let mut guard = buffer.lock().unwrap_or_else(PoisonError::into_inner);
                if guard.bytes.len() < cap {
                    let take = n.min(cap - guard.bytes.len());
                    guard.bytes.extend_from_slice(&chunk[..take]);
                    if take < n {
                        guard.truncated = true;
                    }
                } else {
                    guard.truncated = true;
                }
            }
        }
    }
}

/// Reads bytes from an async reader into a capped buffer, returning captured text.
pub(crate) async fn read_pipe_capped<R: AsyncRead + Unpin>(mut reader: R, cap: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let mut chunk = [0u8; 4096];
    while let Ok(n) = reader.read(&mut chunk).await {
        if n == 0 {
            break;
        }
        if out.len() < cap {
            let take = n.min(cap - out.len());
            out.extend_from_slice(&chunk[..take]);
        }
    }
    out
}
