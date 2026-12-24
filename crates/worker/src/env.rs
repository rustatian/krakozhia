//! Environment allowlist filtering and Unix process-group termination.

use std::io;

const AGY_SANDBOX_FLAG: &str = "AGY_CLI_ALLOW_AUTO_AGENT_MODE_WITHOUT_SANDBOX";

const BASE_ALLOWED_ENV_KEYS: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "TERM",
    "COLORTERM",
    "TMPDIR",
    "TMP",
    "TEMP",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "LC_COLLATE",
    "LC_MESSAGES",
    "TZ",
    "NO_COLOR",
    "CI",
    "SYSTEMROOT",
    "WINDIR",
    "COMSPEC",
    "PATHEXT",
    "USERPROFILE",
    "HOMEDRIVE",
    "HOMEPATH",
    "APPDATA",
    "LOCALAPPDATA",
    "PROGRAMDATA",
    "PROGRAMFILES",
    "PROGRAMFILES(X86)",
    "COMMONPROGRAMFILES",
    "NUMBER_OF_PROCESSORS",
    "PROCESSOR_ARCHITECTURE",
    "OS",
    "COMPUTERNAME",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "CURL_CA_BUNDLE",
    "NODE_EXTRA_CA_CERTS",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
    "KRAKOZHIA_CONFIG",
    "KRAKOZHIA_GRPC_URL",
    "KRAKOZHIA_URL",
    "KRAKOZHIA_STATE_DIR",
    "AGY_CLI_DISABLE_AUTO_UPDATE",
];

/// Options controlling subprocess environment filtering.
#[derive(Debug, Default)]
pub struct FilterOptions<'a> {
    /// Forward `AGY_CLI_ALLOW_AUTO_AGENT_MODE_WITHOUT_SANDBOX` when set (for `agy` only).
    pub allow_agy_sandbox_flag: bool,
    /// Explicit `(KEY, VALUE)` entries applied after filtering, replacing conflicting keys.
    pub extra: &'a [(String, String)],
}

/// Filters `environ` to the strict allowlist and merges `opts.extra`.
///
/// Host agent config variables (`ANTIGRAVITY_HOME`, `CLAUDE_CONFIG_DIR`, `CODEX_HOME`, `XDG_*`),
/// secrets (`KRAKOZHIA_DB_DSN`, `KRAKOZHIA_API_TOKEN`, `KRAKOZHIA_WORKER_GITHUB_TOKEN`), and build
/// toolchain variables are always excluded unless explicitly supplied in `opts.extra`.
pub fn filter_env(environ: &[(String, String)], opts: &FilterOptions<'_>) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::with_capacity(opts.extra.len() + 16);

    for (key, value) in environ {
        if key.is_empty() {
            continue;
        }
        let upper = key.to_ascii_uppercase();
        let allowed = BASE_ALLOWED_ENV_KEYS.contains(&upper.as_str())
            || (opts.allow_agy_sandbox_flag && upper == AGY_SANDBOX_FLAG);
        if !allowed {
            continue;
        }
        if let Some((_, slot)) = out.iter_mut().find(|(existing, _)| existing == key) {
            slot.clone_from(value);
        } else {
            out.push((key.clone(), value.clone()));
        }
    }

    for (key, value) in opts.extra {
        if key.is_empty() {
            continue;
        }
        out.retain(|(existing, _)| !existing.eq_ignore_ascii_case(key));
        out.push((key.clone(), value.clone()));
    }

    out
}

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
    // SAFETY: `pid` is verified to lie in `1..=i32::MAX`, so `pgid` is strictly negative and
    // cannot overflow or target process group `0` (self) or `-1` (all processes).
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

/// Returns `Unsupported` on non-Unix targets where POSIX process groups do not exist.
#[cfg(not(unix))]
pub fn terminate_process_group(_pid: u32) -> io::Result<()> {
    Err(io::Error::from(io::ErrorKind::Unsupported))
}

/// Returns `Unsupported` on non-Unix targets where POSIX process groups do not exist.
#[cfg(not(unix))]
pub fn kill_process_group(_pid: u32) -> io::Result<()> {
    Err(io::Error::from(io::ErrorKind::Unsupported))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_filter_strips_db_dsn_api_token_github_token_and_passes_agy_sandbox_flag() {
        let environ = vec![
            ("PATH".to_string(), "/usr/bin".to_string()),
            (
                "KRAKOZHIA_DB_DSN".to_string(),
                "postgres://secret".to_string(),
            ),
            ("KRAKOZHIA_API_TOKEN".to_string(), "tok".to_string()),
            (
                "KRAKOZHIA_WORKER_GITHUB_TOKEN".to_string(),
                "ghp_secret".to_string(),
            ),
            ("ANTIGRAVITY_HOME".to_string(), "/host/ag".to_string()),
            ("CLAUDE_CONFIG_DIR".to_string(), "/host/claude".to_string()),
            ("CODEX_HOME".to_string(), "/host/codex".to_string()),
            ("XDG_CONFIG_HOME".to_string(), "/host/cfg".to_string()),
            ("XDG_CACHE_HOME".to_string(), "/host/cache".to_string()),
            ("XDG_DATA_HOME".to_string(), "/host/data".to_string()),
            ("XDG_STATE_HOME".to_string(), "/host/state".to_string()),
            ("CARGO_HOME".to_string(), "/host/cargo".to_string()),
            ("GOPATH".to_string(), "/host/go".to_string()),
            (
                "AGY_CLI_ALLOW_AUTO_AGENT_MODE_WITHOUT_SANDBOX".to_string(),
                "1".to_string(),
            ),
        ];

        let extra = vec![("HOME".to_string(), "/work/_isolated_home/agy".to_string())];
        let agy_env = filter_env(
            &environ,
            &FilterOptions {
                allow_agy_sandbox_flag: true,
                extra: &extra,
            },
        );
        let key_exists = |env: &[(String, String)], key: &str| env.iter().any(|(k, _)| k == key);
        assert!(key_exists(&agy_env, "PATH"));
        assert!(key_exists(&agy_env, "HOME"));
        assert!(key_exists(
            &agy_env,
            "AGY_CLI_ALLOW_AUTO_AGENT_MODE_WITHOUT_SANDBOX"
        ));
        for stripped in [
            "KRAKOZHIA_DB_DSN",
            "KRAKOZHIA_API_TOKEN",
            "KRAKOZHIA_WORKER_GITHUB_TOKEN",
            "ANTIGRAVITY_HOME",
            "CLAUDE_CONFIG_DIR",
            "CODEX_HOME",
            "XDG_CONFIG_HOME",
            "XDG_CACHE_HOME",
            "XDG_DATA_HOME",
            "XDG_STATE_HOME",
            "CARGO_HOME",
            "GOPATH",
        ] {
            assert!(!key_exists(&agy_env, stripped), "{stripped} leaked");
        }

        let codex_env = filter_env(
            &environ,
            &FilterOptions {
                allow_agy_sandbox_flag: false,
                extra: &extra,
            },
        );
        assert!(!key_exists(
            &codex_env,
            "AGY_CLI_ALLOW_AUTO_AGENT_MODE_WITHOUT_SANDBOX"
        ));
    }
}
