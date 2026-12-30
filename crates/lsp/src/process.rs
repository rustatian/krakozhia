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
pub(crate) const PIPE_DRAIN_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_POST_CAP_DISCARD_BYTES: usize = 8 * 1024 * 1024;

/// Result of running one bounded command to completion or timeout.
pub(crate) struct CommandOutput {
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub stdout: Vec<u8>,
    pub stdout_truncated: bool,
    pub stdout_discard_limit_hit: bool,
    pub stderr: Vec<u8>,
    pub stderr_truncated: bool,
    pub stderr_discard_limit_hit: bool,
}

#[derive(Default)]
pub(crate) struct CappedBuffer {
    pub bytes: Vec<u8>,
    pub truncated: bool,
    pub discard_limit_hit: bool,
}

/// Spawned pipe reader task whose captured bytes stay available if draining times out.
pub(crate) struct CappedPipeTask {
    task: tokio::task::JoinHandle<()>,
    buffer: Arc<Mutex<CappedBuffer>>,
}

impl CappedPipeTask {
    pub(crate) fn spawn<R: AsyncRead + Unpin + Send + 'static>(reader: R, cap: usize) -> Self {
        Self::spawn_bounded(reader, cap, MAX_POST_CAP_DISCARD_BYTES)
    }

    fn spawn_bounded<R: AsyncRead + Unpin + Send + 'static>(
        reader: R,
        cap: usize,
        max_discard: usize,
    ) -> Self {
        let buffer = Arc::new(Mutex::new(CappedBuffer::default()));
        let task = tokio::spawn(read_stream_capped(
            reader,
            cap,
            max_discard,
            Arc::clone(&buffer),
        ));
        Self { task, buffer }
    }

    /// Waits up to `drain_timeout`, aborting on expiry while preserving captured bytes.
    pub(crate) async fn drain(mut self, drain_timeout: Duration) -> CappedBuffer {
        if timeout(drain_timeout, &mut self.task).await.is_err() {
            self.task.abort();
            let _ = (&mut self.task).await;
        }
        let mut guard = self.buffer.lock().unwrap_or_else(PoisonError::into_inner);
        std::mem::take(&mut *guard)
    }

    pub(crate) fn abort(self) {
        self.task.abort();
    }
}

/// Spawns `program` in its own Unix process group with configurable stdio streams.
pub(crate) fn spawn_in_process_group(
    program: &str,
    args: &[String],
    cwd: &Path,
    envs: &[(String, String)],
    stdin_cfg: Stdio,
    stdout_cfg: Stdio,
    stderr_cfg: Stdio,
) -> io::Result<(Child, ProcessGroupGuard)> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .current_dir(cwd)
        .stdin(stdin_cfg)
        .stdout(stdout_cfg)
        .stderr(stderr_cfg)
        .kill_on_drop(true);
    for (key, value) in envs {
        cmd.env(key, value);
    }
    #[cfg(unix)]
    cmd.process_group(0);

    let child = cmd.spawn()?;
    let pg_guard = ProcessGroupGuard::new(child.id());
    Ok((child, pg_guard))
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
    let stdout_cfg = if max_stdout_bytes == 0 {
        Stdio::null()
    } else {
        Stdio::piped()
    };
    let stderr_cfg = if max_stderr_bytes == 0 {
        Stdio::null()
    } else {
        Stdio::piped()
    };
    let (mut child, mut pg_guard) = spawn_in_process_group(
        program,
        args,
        cwd,
        envs,
        Stdio::null(),
        stdout_cfg,
        stderr_cfg,
    )?;

    let stdout_task = if max_stdout_bytes == 0 {
        None
    } else {
        let pipe = child
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("stdout pipe missing"))?;
        Some(CappedPipeTask::spawn(pipe, max_stdout_bytes))
    };
    let stderr_task = if max_stderr_bytes == 0 {
        None
    } else {
        let pipe = child
            .stderr
            .take()
            .ok_or_else(|| io::Error::other("stderr pipe missing"))?;
        Some(CappedPipeTask::spawn(pipe, max_stderr_bytes))
    };

    let (exit_code, timed_out) = match timeout(wall_timeout, child.wait()).await {
        Ok(Ok(status)) => {
            pg_guard.disarm();
            (status.code(), false)
        }
        Ok(Err(err)) => {
            terminate_and_wait(&mut child, &mut pg_guard).await;
            if let Some(task) = stdout_task {
                task.abort();
            }
            if let Some(task) = stderr_task {
                task.abort();
            }
            return Err(err);
        }
        Err(_) => {
            terminate_and_wait(&mut child, &mut pg_guard).await;
            (None, true)
        }
    };

    let stdout = match stdout_task {
        Some(task) => task.drain(PIPE_DRAIN_TIMEOUT).await,
        None => CappedBuffer::default(),
    };
    let stderr = match stderr_task {
        Some(task) => task.drain(PIPE_DRAIN_TIMEOUT).await,
        None => CappedBuffer::default(),
    };
    Ok(CommandOutput {
        exit_code,
        timed_out,
        stdout: stdout.bytes,
        stdout_truncated: stdout.truncated,
        stdout_discard_limit_hit: stdout.discard_limit_hit,
        stderr: stderr.bytes,
        stderr_truncated: stderr.truncated,
        stderr_discard_limit_hit: stderr.discard_limit_hit,
    })
}

async fn read_stream_capped<R: AsyncRead + Unpin>(
    mut reader: R,
    cap: usize,
    max_discard: usize,
    buffer: Arc<Mutex<CappedBuffer>>,
) {
    let mut chunk = [0u8; 8192];
    let mut captured = 0usize;
    let mut truncated = false;
    let mut discarded = 0usize;

    loop {
        match reader.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if captured < cap {
                    let take = n.min(cap - captured);
                    let overflow = n - take;
                    {
                        let mut guard = buffer.lock().unwrap_or_else(PoisonError::into_inner);
                        guard.bytes.extend_from_slice(&chunk[..take]);
                        if overflow > 0 {
                            guard.truncated = true;
                        }
                    }
                    captured += take;
                    if overflow > 0 {
                        truncated = true;
                        discarded = discarded.saturating_add(overflow);
                        if discarded >= max_discard {
                            let mut guard = buffer.lock().unwrap_or_else(PoisonError::into_inner);
                            guard.discard_limit_hit = true;
                            break;
                        }
                    }
                } else {
                    if !truncated {
                        let mut guard = buffer.lock().unwrap_or_else(PoisonError::into_inner);
                        guard.truncated = true;
                        truncated = true;
                    }
                    discarded = discarded.saturating_add(n);
                    if discarded >= max_discard {
                        let mut guard = buffer.lock().unwrap_or_else(PoisonError::into_inner);
                        guard.discard_limit_hit = true;
                        break;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;
    use tokio::io::AsyncWriteExt as _;

    use super::*;

    #[tokio::test]
    async fn run_command_bounded_caps_output_sets_truncation_flags_and_handles_timeout() {
        let tmp = TempDir::new().unwrap();
        let out = run_command_bounded(
            "sh",
            &[
                "-c".to_string(),
                "printf '0123456789abcdefghij'; printf 'ABCDEFGHIJ0123456789' >&2".to_string(),
            ],
            tmp.path(),
            &[],
            16,
            16,
            Duration::from_secs(5),
        )
        .await
        .unwrap();
        assert_eq!(out.exit_code, Some(0));
        assert!(!out.timed_out);
        assert_eq!(out.stdout.len(), 16);
        assert!(out.stdout_truncated);
        assert_eq!(out.stderr.len(), 16);
        assert!(out.stderr_truncated);

        let small = run_command_bounded(
            "sh",
            &["-c".to_string(), "printf 'ok'".to_string()],
            tmp.path(),
            &[],
            16,
            16,
            Duration::from_secs(5),
        )
        .await
        .unwrap();
        assert_eq!(small.stdout, b"ok");
        assert!(!small.stdout_truncated);
        assert!(!small.stderr_truncated);

        let timed = run_command_bounded(
            "sh",
            &["-c".to_string(), "sleep 30".to_string()],
            tmp.path(),
            &[],
            16,
            16,
            Duration::from_millis(100),
        )
        .await
        .unwrap();
        assert!(timed.timed_out);
        assert_eq!(timed.exit_code, None);

        let discarded = run_command_bounded(
            "sh",
            &[
                "-c".to_string(),
                "printf 'noisy-out'; printf 'noisy-err' >&2".to_string(),
            ],
            tmp.path(),
            &[],
            0,
            0,
            Duration::from_secs(5),
        )
        .await
        .unwrap();
        assert_eq!(discarded.exit_code, Some(0));
        assert!(discarded.stdout.is_empty());
        assert!(discarded.stderr.is_empty());
        assert!(!discarded.stdout_discard_limit_hit);
        assert!(!discarded.stderr_discard_limit_hit);
    }

    #[tokio::test]
    async fn capped_pipe_task_preserves_bytes_on_drain_timeout_and_stops_after_discard_limit() {
        let (mut writer, reader) = tokio::io::duplex(64);
        let task = CappedPipeTask::spawn_bounded(reader, 64, 64);
        writer.write_all(b"partial-bytes").await.unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        let drained = task.drain(Duration::from_millis(50)).await;
        assert_eq!(drained.bytes, b"partial-bytes");
        assert!(!drained.truncated);
        assert!(!drained.discard_limit_hit);
        drop(writer);

        let (mut overflow_writer, overflow_reader) = tokio::io::duplex(64);
        let overflow_task = CappedPipeTask::spawn_bounded(overflow_reader, 16, 32);
        let mut saw_broken_pipe = false;
        for _ in 0..64 {
            if overflow_writer.write_all(&[b'x'; 32]).await.is_err() {
                saw_broken_pipe = true;
                break;
            }
            tokio::task::yield_now().await;
        }
        assert!(saw_broken_pipe);
        let overflow = overflow_task.drain(Duration::from_secs(1)).await;
        assert_eq!(overflow.bytes.len(), 16);
        assert!(overflow.truncated);
        assert!(overflow.discard_limit_hit);
    }
}
