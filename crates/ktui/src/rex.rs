use std::fmt::{self, Write as _};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use krakozhia_protocol::truncate_utf8;
use sha2::{Digest as _, Sha256};

const OSC_7501_MAX_BYTES: usize = 4096;
const OSC_7577_TOKEN_ENV: &str = "OSC7577_TOKEN";

const OSC_7501_PREFIX: &str = "\x1b]7501;";
const OSC_7577_PREFIX: &str = "\x1b]7577;";
const OSC_TERMINATOR: &str = "\x1b\\";
const MAX_APP_BYTES: usize = 32;
const MAX_TITLE_DECODED_BYTES: usize = 192;
const MAX_MSG_DECODED_BYTES: usize = 2048;

/// Program status state for `OSC 7501` reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RexStatusState {
    Idle,
    Working {
        progress: Option<u8>,
    },
    /// Waiting for human permission or action.
    Blocked,
    Done,
    Error,
    Clear,
}

impl RexStatusState {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Working { .. } => "working",
            Self::Blocked => "blocked",
            Self::Done => "done",
            Self::Error => "error",
            Self::Clear => "clear",
        }
    }
}

/// Payload for an `OSC 7501` status escape sequence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RexStatusReport {
    pub state: RexStatusState,
    pub app: Option<String>,
    pub title: Option<String>,
    pub msg: Option<String>,
}

fn strip_control_chars(input: &str) -> String {
    input.chars().filter(|ch| !ch.is_control()).collect()
}

fn sanitize_app_name(raw: &str) -> String {
    raw.chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
        .take(MAX_APP_BYTES)
        .collect()
}

/// Formats an `OSC 7501` escape sequence bounded to `4096` bytes.
pub fn format_osc_7501(report: &RexStatusReport) -> String {
    if matches!(report.state, RexStatusState::Clear) {
        return format!("{OSC_7501_PREFIX}state=clear{OSC_TERMINATOR}");
    }

    let mut body = format!("state={}", report.state.as_str());
    match report.state {
        RexStatusState::Working {
            progress: Some(pct),
        } => {
            let _ = write!(&mut body, ":progress={}", pct.min(100));
        }
        RexStatusState::Blocked => body.push_str(":kind=permission"),
        RexStatusState::Idle
        | RexStatusState::Working { progress: None }
        | RexStatusState::Done
        | RexStatusState::Error
        | RexStatusState::Clear => {}
    }

    if let Some(app) = &report.app {
        let clean = sanitize_app_name(app);
        if !clean.is_empty() {
            let _ = write!(&mut body, ":app={clean}");
        }
    }

    if let Some(title) = &report.title {
        let stripped = strip_control_chars(title);
        let bounded = truncate_utf8(&stripped, MAX_TITLE_DECODED_BYTES);
        if !bounded.is_empty() {
            body.push_str(":title=");
            STANDARD.encode_string(bounded.as_bytes(), &mut body);
        }
    }

    if let Some(msg) = &report.msg {
        let overhead = OSC_7501_PREFIX.len() + body.len() + ":msg=".len() + OSC_TERMINATOR.len();
        let remaining_encoded = OSC_7501_MAX_BYTES.saturating_sub(overhead);
        let max_decoded = (remaining_encoded / 4)
            .saturating_mul(3)
            .min(MAX_MSG_DECODED_BYTES);
        if max_decoded > 0 {
            let stripped = strip_control_chars(msg);
            let bounded = truncate_utf8(&stripped, max_decoded);
            if !bounded.is_empty() {
                body.push_str(":msg=");
                STANDARD.encode_string(bounded.as_bytes(), &mut body);
            }
        }
    }

    format!("{OSC_7501_PREFIX}{body}{OSC_TERMINATOR}")
}

fn has_control_chars(input: &str) -> bool {
    input.chars().any(char::is_control)
}

/// Secret session token that signs `OSC 7577` resume reports.
#[derive(Clone, PartialEq, Eq)]
pub struct RexResumeToken {
    token: String,
}

impl fmt::Debug for RexResumeToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RexResumeToken")
            .field("token", &"[REDACTED]")
            .finish()
    }
}

impl RexResumeToken {
    /// Captures and removes `OSC7577_TOKEN` from the process environment.
    ///
    /// # Safety
    ///
    /// Call this function once during single-threaded process startup before
    /// spawning threads, Tokio runtimes, or child processes.
    pub unsafe fn take_from_env() -> Option<Self> {
        let raw = std::env::var(OSC_7577_TOKEN_ENV).ok();
        // SAFETY: The caller guarantees single-threaded startup before spawning
        // threads, Tokio runtimes, or child processes.
        unsafe {
            std::env::remove_var(OSC_7577_TOKEN_ENV);
        }
        raw.and_then(Self::from_raw)
    }

    pub fn from_raw(raw: impl Into<String>) -> Option<Self> {
        let value = raw.into();
        if value.trim().is_empty() || has_control_chars(&value) {
            return None;
        }
        Some(Self { token: value })
    }

    /// Formats a signed `OSC 7577` resume report and appends `mac=<sha256>` last.
    pub fn format_osc_7577(
        &self,
        pid: u32,
        unix_secs: u64,
        argv: &[&str],
        cwd: Option<&str>,
    ) -> String {
        let mut body = format!("pid={pid}:time={unix_secs}:argv=");
        for (idx, arg) in argv.iter().enumerate() {
            if idx > 0 {
                body.push(',');
            }
            STANDARD.encode_string(arg.as_bytes(), &mut body);
        }
        if let Some(dir) = cwd
            && dir.starts_with('/')
            && !has_control_chars(dir)
        {
            body.push_str(":cwd=");
            STANDARD.encode_string(dir.as_bytes(), &mut body);
        }
        self.sign_body(&body)
    }

    /// Formats a signed `OSC 7577` clear report with `clear=1` and no `argv`.
    pub fn format_clear(&self, pid: u32, unix_secs: u64) -> String {
        let body = format!("pid={pid}:time={unix_secs}:clear=1");
        self.sign_body(&body)
    }

    fn sign_body(&self, body: &str) -> String {
        let mut hasher = Sha256::new();
        hasher.update(body.as_bytes());
        hasher.update(b":");
        hasher.update(self.token.as_bytes());
        let digest = hasher.finalize();

        let mut seq = String::with_capacity(
            OSC_7577_PREFIX.len()
                + body.len()
                + ":mac=".len()
                + digest.len() * 2
                + OSC_TERMINATOR.len(),
        );
        let _ = write!(&mut seq, "{OSC_7577_PREFIX}{body}:mac=");
        for byte in digest {
            let _ = write!(&mut seq, "{byte:02x}");
        }
        seq.push_str(OSC_TERMINATOR);
        seq
    }
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use super::*;

    fn expected_mac(body: &str, token: &str) -> String {
        let digest = Sha256::digest(format!("{body}:{token}").as_bytes());
        let mut hex = String::with_capacity(digest.len() * 2);
        for byte in digest {
            let _ = write!(&mut hex, "{byte:02x}");
        }
        hex
    }

    #[test]
    fn format_osc_7501_strips_controls_encodes_base64_and_omits_absent_progress() {
        let report = RexStatusReport {
            state: RexStatusState::Working { progress: None },
            app: Some("ktui".to_string()),
            title: Some("Audit\n\x1b[31m\x7f\u{0085}Run".to_string()),
            msg: Some("Checking\tfiles\x00now".to_string()),
        };
        let seq = format_osc_7501(&report);
        assert!(seq.starts_with("\x1b]7501;"));
        assert!(seq.ends_with("\x1b\\"));
        assert!(!seq.contains("progress="));
        assert!(seq.contains("state=working"));
        assert!(seq.contains("app=ktui"));

        let title_b64 = STANDARD.encode("Audit[31mRun");
        let msg_b64 = STANDARD.encode("Checkingfilesnow");
        assert!(seq.contains(&format!("title={title_b64}")));
        assert!(seq.contains(&format!("msg={msg_b64}")));
    }

    #[test]
    fn format_osc_7501_enforces_4096_byte_limit_and_progress_clamping() {
        let report = RexStatusReport {
            state: RexStatusState::Working {
                progress: Some(150),
            },
            app: Some("ktui".to_string()),
            title: Some("T".repeat(400)),
            msg: Some("é".repeat(3000)),
        };
        let seq = format_osc_7501(&report);
        assert!(seq.len() <= OSC_7501_MAX_BYTES, "len={}", seq.len());
        assert!(seq.contains("progress=100"));
        assert!(seq.starts_with("\x1b]7501;"));
        assert!(seq.ends_with("\x1b\\"));
    }

    #[test]
    fn format_osc_7501_blocked_and_clear() {
        let blocked = format_osc_7501(&RexStatusReport {
            state: RexStatusState::Blocked,
            app: None,
            title: None,
            msg: None,
        });
        assert_eq!(blocked, "\x1b]7501;state=blocked:kind=permission\x1b\\");

        let clear = format_osc_7501(&RexStatusReport {
            state: RexStatusState::Clear,
            app: Some("ktui".to_string()),
            title: Some("ignored".to_string()),
            msg: Some("ignored".to_string()),
        });
        assert_eq!(clear, "\x1b]7501;state=clear\x1b\\");
    }

    #[test]
    fn format_osc_7577_appends_exact_sha256_mac_last() {
        let token = RexResumeToken::from_raw("tok-123").expect("token");
        let seq = token.format_osc_7577(
            74877,
            1_760_000_000,
            &["ktui", "rev_42"],
            Some("/tmp/project"),
        );
        let argv_b64 = format!("{},{}", STANDARD.encode("ktui"), STANDARD.encode("rev_42"));
        let cwd_b64 = STANDARD.encode("/tmp/project");
        let body = format!("pid=74877:time=1760000000:argv={argv_b64}:cwd={cwd_b64}");
        let mac = expected_mac(&body, "tok-123");
        assert_eq!(mac.len(), 64);
        assert_eq!(seq, format!("\x1b]7577;{body}:mac={mac}\x1b\\"));
        assert!(!format!("{token:?}").contains("tok-123"));
    }

    #[test]
    fn format_osc_7577_omits_relative_or_control_cwd() {
        let token = RexResumeToken::from_raw("tok-789").expect("token");
        let rel = token.format_osc_7577(1, 2, &["ktui"], Some("relative/path"));
        assert!(!rel.contains(":cwd="));
        let ctrl = token.format_osc_7577(1, 2, &["ktui"], Some("/tmp/bad\npath"));
        assert!(!ctrl.contains(":cwd="));
    }

    #[test]
    fn format_clear_sets_clear_without_argv_or_cwd() {
        let token = RexResumeToken::from_raw("tok-456").expect("token");
        let seq = token.format_clear(99, 1_760_000_123);
        let body = "pid=99:time=1760000123:clear=1";
        let mac = expected_mac(body, "tok-456");
        assert!(!seq.contains("argv="));
        assert!(!seq.contains("cwd="));
        assert_eq!(seq, format!("\x1b]7577;{body}:mac={mac}\x1b\\"));
    }

    #[test]
    fn take_from_env_captures_and_removes_token_before_child_spawn() {
        if std::env::var_os("KRAKOZHIA_REX_ENV_CHILD").is_some() {
            // SAFETY: Run this branch in an isolated child process with `--exact`
            // and `--test-threads=1` before spawning any child process.
            let token = unsafe { RexResumeToken::take_from_env() };
            assert!(token.is_some());
            assert!(std::env::var_os(OSC_7577_TOKEN_ENV).is_none());
            let output = Command::new("/usr/bin/env")
                .output()
                .expect("spawn env check");
            let env_dump = String::from_utf8_lossy(&output.stdout);
            assert!(!env_dump.contains(OSC_7577_TOKEN_ENV));
            return;
        }

        let exe = std::env::current_exe().expect("current test exe");
        let status = Command::new(exe)
            .args([
                "--exact",
                "rex::tests::take_from_env_captures_and_removes_token_before_child_spawn",
                "--test-threads=1",
            ])
            .env("KRAKOZHIA_REX_ENV_CHILD", "1")
            .env(OSC_7577_TOKEN_ENV, "secret-env-token")
            .status()
            .expect("run isolated env child test");
        assert!(status.success());
    }
}
