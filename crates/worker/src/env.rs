//! POSIX process-group termination helpers for reviewer CLI subprocesses.

use std::io;

/// Sends `SIGTERM` to the child process group identified by `pid`.
#[cfg(unix)]
pub fn terminate_process_group(pid: u32) -> io::Result<()> {
    signal_process_group(pid, libc::SIGTERM)
}

/// Sends `SIGKILL` to the child process group identified by `pid`.
#[cfg(unix)]
pub fn kill_process_group(pid: u32) -> io::Result<()> {
    signal_process_group(pid, libc::SIGKILL)
}

#[cfg(unix)]
fn signal_process_group(pid: u32, signal: libc::c_int) -> io::Result<()> {
    if pid == 0 || pid > i32::MAX as u32 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid process group id",
        ));
    }
    let pgid = -(pid as libc::pid_t);
    // SAFETY: `pid` lies in `1..=i32::MAX`, so `pgid` is strictly negative and cannot target 0 or -1.
    let rc = unsafe { libc::kill(pgid, signal) };
    if rc == 0 {
        return Ok(());
    }
    let err = io::Error::last_os_error();
    if err.raw_os_error() == Some(libc::ESRCH) {
        return Ok(());
    }
    Err(err)
}

#[cfg(not(unix))]
pub fn terminate_process_group(_pid: u32) -> io::Result<()> {
    Err(io::Error::from(io::ErrorKind::Unsupported))
}

#[cfg(not(unix))]
pub fn kill_process_group(_pid: u32) -> io::Result<()> {
    Err(io::Error::from(io::ErrorKind::Unsupported))
}
