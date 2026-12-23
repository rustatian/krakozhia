use std::ffi::OsStr;
use std::fmt::{self, Write as _};
use std::io;
use std::process::{Command, Stdio};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use sha2::{Digest as _, Sha256};

pub const OSC_7501_MAX_BYTES: usize = 4096;
pub const OSC_7577_TOKEN_ENV: &str = "OSC7577_TOKEN";

const OSC_7501_PREFIX: &str = "\x1b]7501;";
const OSC_7577_PREFIX: &str = "\x1b]7577;";
const OSC_TERMINATOR: &str = "\x1b\\";
const MAX_APP_BYTES: usize = 32;
const MAX_TITLE_DECODED_BYTES: usize = 192;
const MAX_MSG_DECODED_BYTES: usize = 2048;

/// Reason a program is blocked in an `OSC 7501` status report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RexBlockedKind {
    Permission,
    Question,
    Auth,
}

impl RexBlockedKind {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Permission => "permission",
            Self::Question => "question",
            Self::Auth => "auth",
        }
    }
}

/// Program status state emitted via `OSC 7501`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RexStatusState {
    Idle,
    Working { progress: Option<u8> },
    Blocked { kind: RexBlockedKind },
    Done,
    Error,
    Clear,
}

impl RexStatusState {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Working { .. } => "working",
            Self::Blocked { .. } => "blocked",
            Self::Done => "done",
            Self::Error => "error",
            Self::Clear => "clear",
        }
    }
}

/// Payload for an `OSC 7501` program status escape sequence.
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

fn truncate_utf8_bytes(input: &str, max_bytes: usize) -> &str {
    if input.len() <= max_bytes {
        return input;
    }
    let mut end = max_bytes;
    while end > 0 && !input.is_char_boundary(end) {
        end -= 1;
    }
    &input[..end]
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
        RexStatusState::Blocked { kind } => {
            let _ = write!(&mut body, ":kind={}", kind.as_str());
        }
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
        let bounded = truncate_utf8_bytes(&stripped, MAX_TITLE_DECODED_BYTES);
        if !bounded.is_empty() {
            let encoded = STANDARD.encode(bounded.as_bytes());
            let _ = write!(&mut body, ":title={encoded}");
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
            let bounded = truncate_utf8_bytes(&stripped, max_decoded);
            if !bounded.is_empty() {
                let encoded = STANDARD.encode(bounded.as_bytes());
                let _ = write!(&mut body, ":msg={encoded}");
            }
        }
    }

    format!("{OSC_7501_PREFIX}{body}{OSC_TERMINATOR}")
}

fn has_control_chars(input: &str) -> bool {
    input.chars().any(char::is_control)
}

fn parse_resume_token(raw: Option<String>) -> Option<RexResumeToken> {
    let value = raw?;
    if value.trim().is_empty() || has_control_chars(&value) {
        return None;
    }
    Some(RexResumeToken { token: value })
}

fn sha256_hex(input: &[u8]) -> String {
    let digest = Sha256::digest(input);
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

/// Secret session token used to sign `OSC 7577` resume reports.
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
    /// Captures and immediately removes `OSC7577_TOKEN` from the process environment.
    ///
    /// # Safety
    ///
    /// The caller must invoke this function once during single-threaded process
    /// startup before spawning any threads, Tokio runtimes, or child processes.
    /// Concurrent environment access from other threads is undefined behavior on POSIX.
    pub unsafe fn take_from_env() -> Option<Self> {
        let raw = std::env::var(OSC_7577_TOKEN_ENV).ok();
        // SAFETY: Caller guarantees single-threaded startup before spawning
        // any threads, Tokio runtimes, or child processes.
        unsafe {
            std::env::remove_var(OSC_7577_TOKEN_ENV);
        }
        parse_resume_token(raw)
    }

    /// Creates a token from a raw string if it is non-empty and has no control chars.
    pub fn from_raw(raw: impl Into<String>) -> Option<Self> {
        parse_resume_token(Some(raw.into()))
    }

    /// Formats a signed `OSC 7577` resume report with `mac=<sha256>` appended last.
    pub fn format_osc_7577(
        &self,
        pid: u32,
        unix_secs: u64,
        argv: &[&str],
        cwd: Option<&str>,
    ) -> String {
        let encoded_args: Vec<String> = argv
            .iter()
            .map(|arg| STANDARD.encode(arg.as_bytes()))
            .collect();
        let mut body = format!("pid={pid}:time={unix_secs}:argv={}", encoded_args.join(","));
        if let Some(dir) = cwd
            && dir.starts_with('/')
            && !has_control_chars(dir)
        {
            let _ = write!(&mut body, ":cwd={}", STANDARD.encode(dir.as_bytes()));
        }
        self.sign_body(&body)
    }

    /// Formats a signed `OSC 7577` clear report with `clear=1` and without `argv`.
    pub fn format_clear(&self, pid: u32, unix_secs: u64) -> String {
        let body = format!("pid={pid}:time={unix_secs}:clear=1");
        self.sign_body(&body)
    }

    fn sign_body(&self, body: &str) -> String {
        let mac_input = format!("{body}:{}", self.token);
        let mac = sha256_hex(mac_input.as_bytes());
        format!("{OSC_7577_PREFIX}{body}:mac={mac}{OSC_TERMINATOR}")
    }
}

#[derive(Debug, PartialEq, Eq)]
struct OpenCommand {
    program: &'static str,
    args: Vec<String>,
}

fn is_valid_http_url(url: &str) -> bool {
    if url.is_empty()
        || url.starts_with('-')
        || url.bytes().any(|b| b.is_ascii_whitespace())
        || has_control_chars(url)
    {
        return false;
    }
    let Some((scheme, rest)) = url.split_once("://") else {
        return false;
    };
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return false;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, hp)| hp);
    if host_port.is_empty() {
        return false;
    }
    if let Some(after_open) = host_port.strip_prefix('[') {
        let Some((addr, after_close)) = after_open.split_once(']') else {
            return false;
        };
        if addr.is_empty() {
            return false;
        }
        after_close.is_empty() || after_close.starts_with(':')
    } else {
        let host = host_port.split(':').next().unwrap_or_default();
        !host.is_empty()
    }
}

fn build_open_command(url: &str, rex_block: Option<&OsStr>) -> Result<OpenCommand, io::Error> {
    if !is_valid_http_url(url) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "url must be a valid http:// or https:// URL",
        ));
    }
    let in_rex = rex_block.is_some_and(|value| !value.is_empty());
    if in_rex {
        Ok(OpenCommand {
            program: "rex",
            args: vec!["open".to_string(), url.to_string()],
        })
    } else {
        Ok(OpenCommand {
            program: "open",
            args: vec![url.to_string()],
        })
    }
}

/// Opens an external URL via `rex open` when `REX_BLOCK` is set, else `open`.
pub fn open_external_url(url: &str) -> Result<(), io::Error> {
    let cmd = build_open_command(url, std::env::var_os("REX_BLOCK").as_deref())?;
    Command::new(cmd.program)
        .args(&cmd.args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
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
            app: Some("krakozhia-tui".to_string()),
            title: Some("Audit\n\x1b[31m\x7f\u{0085}Run".to_string()),
            msg: Some("Checking\tfiles\x00now".to_string()),
        };
        let seq = format_osc_7501(&report);
        assert!(seq.starts_with("\x1b]7501;"));
        assert!(seq.ends_with("\x1b\\"));
        assert!(!seq.contains("progress="));
        assert!(seq.contains("state=working"));
        assert!(seq.contains("app=krakozhia-tui"));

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
            app: Some("krakozhia-tui".to_string()),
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
            state: RexStatusState::Blocked {
                kind: RexBlockedKind::Permission,
            },
            app: None,
            title: None,
            msg: None,
        });
        assert_eq!(blocked, "\x1b]7501;state=blocked:kind=permission\x1b\\");

        let clear = format_osc_7501(&RexStatusReport {
            state: RexStatusState::Clear,
            app: Some("krakozhia-tui".to_string()),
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
            &["krakozhia-tui", "rev_42"],
            Some("/tmp/project"),
        );
        let argv_b64 = format!(
            "{},{}",
            STANDARD.encode("krakozhia-tui"),
            STANDARD.encode("rev_42")
        );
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
        let rel = token.format_osc_7577(1, 2, &["krakozhia-tui"], Some("relative/path"));
        assert!(!rel.contains(":cwd="));
        let ctrl = token.format_osc_7577(1, 2, &["krakozhia-tui"], Some("/tmp/bad\npath"));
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
    fn build_open_command_selects_rex_or_open_and_validates_http_urls() {
        struct UrlCase {
            name: &'static str,
            url: &'static str,
            rex_block: Option<&'static str>,
            expected: Option<OpenCommand>,
        }

        let cases = [
            UrlCase {
                name: "http inside rex",
                url: "http://127.0.0.1:8233",
                rex_block: Some("blk_1"),
                expected: Some(OpenCommand {
                    program: "rex",
                    args: vec!["open".to_string(), "http://127.0.0.1:8233".to_string()],
                }),
            },
            UrlCase {
                name: "mixed-case https outside rex",
                url: "HtTpS://example.com/reviews/1?tab=graph#top",
                rex_block: None,
                expected: Some(OpenCommand {
                    program: "open",
                    args: vec!["HtTpS://example.com/reviews/1?tab=graph#top".to_string()],
                }),
            },
            UrlCase {
                name: "empty REX_BLOCK falls back to open",
                url: "http://[::1]:8233/path",
                rex_block: Some(""),
                expected: Some(OpenCommand {
                    program: "open",
                    args: vec!["http://[::1]:8233/path".to_string()],
                }),
            },
            UrlCase {
                name: "rejects file scheme",
                url: "file:///etc/passwd",
                rex_block: Some("blk_1"),
                expected: None,
            },
            UrlCase {
                name: "rejects javascript scheme",
                url: "javascript:alert(1)",
                rex_block: None,
                expected: None,
            },
            UrlCase {
                name: "rejects bare local path",
                url: "/Applications/Calculator.app",
                rex_block: None,
                expected: None,
            },
            UrlCase {
                name: "rejects missing host on https",
                url: "https://",
                rex_block: Some("blk_1"),
                expected: None,
            },
            UrlCase {
                name: "rejects missing host before path",
                url: "http:///path",
                rex_block: None,
                expected: None,
            },
            UrlCase {
                name: "rejects missing host before port",
                url: "http://:8080/path",
                rex_block: None,
                expected: None,
            },
            UrlCase {
                name: "rejects leading dash",
                url: "--flag",
                rex_block: Some("blk_1"),
                expected: None,
            },
            UrlCase {
                name: "rejects ascii whitespace",
                url: "https://example.com/a b",
                rex_block: Some("blk_1"),
                expected: None,
            },
            UrlCase {
                name: "rejects control character",
                url: "https://example.com/a\nb",
                rex_block: None,
                expected: None,
            },
            UrlCase {
                name: "rejects del control character",
                url: "https://example.com/a\x7fb",
                rex_block: None,
                expected: None,
            },
        ];

        for case in cases {
            let actual = build_open_command(case.url, case.rex_block.map(OsStr::new));
            match case.expected {
                Some(expected) => {
                    let got = actual.unwrap_or_else(|err| {
                        panic!("case '{}' failed unexpectedly: {err}", case.name)
                    });
                    assert_eq!(got, expected, "case '{}'", case.name);
                }
                None => {
                    assert!(
                        actual.is_err(),
                        "case '{}' expected error, got {actual:?}",
                        case.name
                    );
                }
            }
        }
    }

    #[test]
    fn take_from_env_captures_and_removes_token_before_child_spawn() {
        if std::env::var_os("KRAKOZHIA_REX_ENV_CHILD").is_some() {
            // SAFETY: This branch runs in an isolated child process invoked with
            // `--exact` and `--test-threads=1`, before spawning any child process.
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
