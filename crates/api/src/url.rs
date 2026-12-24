//! Server URL normalization and client configuration precedence.

use std::fmt::Write as _;
use std::fs;
use std::io::ErrorKind;
use std::net::{IpAddr, Ipv6Addr};
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::error::ApiError;

/// Default Krakozhia HTTP server URL.
pub const DEFAULT_SERVER_URL: &str = "https://kb.lab.rustatian.me";

#[derive(Deserialize)]
struct FileConfig {
    #[serde(default)]
    url: Option<String>,
}

struct ParsedAuthority {
    host: String,
    port: Option<u16>,
}

fn parse_port(raw: &str) -> Result<u16, ApiError> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(ApiError::invalid_argument(
            "invalid port: expected integer between 1 and 65535",
        ));
    }
    let port: u16 = raw
        .parse()
        .map_err(|_| ApiError::invalid_argument("invalid port: out of range"))?;
    if port == 0 {
        return Err(ApiError::invalid_argument(
            "port must be between 1 and 65535",
        ));
    }
    Ok(port)
}

fn is_valid_host(host: &str) -> bool {
    if host.is_empty() {
        return false;
    }
    if let Some(rest) = host.strip_prefix('[') {
        return rest
            .strip_suffix(']')
            .is_some_and(|addr| addr.parse::<Ipv6Addr>().is_ok());
    }
    if host.contains(':') || host.contains('[') || host.contains(']') {
        return false;
    }
    host.parse::<IpAddr>().is_ok()
        || host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
}

fn parse_authority(authority: &str) -> Result<ParsedAuthority, ApiError> {
    if authority.is_empty() {
        return Err(ApiError::invalid_argument("host is required"));
    }
    if let Some(rest) = authority.strip_prefix('[') {
        let Some((addr, after_bracket)) = rest.split_once(']') else {
            return Err(ApiError::invalid_argument("invalid ipv6 host in url"));
        };
        addr.parse::<Ipv6Addr>()
            .map_err(|_| ApiError::invalid_argument("invalid ipv6 host in url"))?;
        let host = format!("[{addr}]");
        if after_bracket.is_empty() {
            return Ok(ParsedAuthority { host, port: None });
        }
        let port_str = after_bracket
            .strip_prefix(':')
            .ok_or_else(|| ApiError::invalid_argument("invalid host or port in url"))?;
        return Ok(ParsedAuthority {
            host,
            port: Some(parse_port(port_str)?),
        });
    }
    if let Some((host, port_str)) = authority.rsplit_once(':') {
        if host.contains(':') || !is_valid_host(host) {
            return Err(ApiError::invalid_argument("invalid host in url"));
        }
        return Ok(ParsedAuthority {
            host: host.to_ascii_lowercase(),
            port: Some(parse_port(port_str)?),
        });
    }
    if !is_valid_host(authority) {
        return Err(ApiError::invalid_argument("invalid host in url"));
    }
    Ok(ParsedAuthority {
        host: authority.to_ascii_lowercase(),
        port: None,
    })
}

/// Validates and normalizes an `http://` or `https://` server base URL without a trailing slash.
pub fn normalize_server_url(raw: &str) -> Result<String, ApiError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ApiError::invalid_argument("server url is required"));
    }
    if trimmed.contains('@') {
        return Err(ApiError::invalid_argument("userinfo is not supported"));
    }
    if trimmed.chars().any(char::is_whitespace) {
        return Err(ApiError::invalid_argument("whitespace is not allowed"));
    }

    let Some((raw_scheme, after_scheme)) = trimmed.split_once("://") else {
        return Err(ApiError::invalid_argument(
            "unsupported url scheme (expected http or https)",
        ));
    };
    let scheme = raw_scheme.to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return Err(ApiError::invalid_argument(
            "unsupported url scheme (expected http or https)",
        ));
    }
    if after_scheme.contains('?') || after_scheme.contains('#') {
        return Err(ApiError::invalid_argument(
            "path, query, and fragment are not supported",
        ));
    }
    let authority = match after_scheme.split_once('/') {
        Some((auth, "")) => auth,
        Some(_) => {
            return Err(ApiError::invalid_argument(
                "path, query, and fragment are not supported",
            ));
        }
        None => after_scheme,
    };

    let parsed = parse_authority(authority)?;
    match parsed.port {
        Some(port) => Ok(format!("{scheme}://{}:{port}", parsed.host)),
        None => Ok(format!("{scheme}://{}", parsed.host)),
    }
}

fn non_empty_trimmed(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|value| !value.is_empty())
}

fn config_candidates_from(env_config: Option<&Path>, home_dir: Option<&Path>) -> Vec<PathBuf> {
    if let Some(path) = env_config.filter(|p| !p.as_os_str().is_empty()) {
        return vec![path.to_path_buf()];
    }
    let Some(home) = home_dir.filter(|p| !p.as_os_str().is_empty()) else {
        return Vec::new();
    };
    vec![
        home.join("Library/Application Support/krakozhia/config.json"),
        home.join(".config/krakozhia/config.json"),
    ]
}

/// Returns candidate config file paths checked when no explicit config path is supplied.
pub fn default_config_candidates() -> Vec<PathBuf> {
    let env_config = std::env::var_os("KRAKOZHIA_CONFIG").map(PathBuf::from);
    let home_dir = std::env::var_os("HOME").map(PathBuf::from);
    config_candidates_from(env_config.as_deref(), home_dir.as_deref())
}

fn read_url_from_config(path: &Path) -> Result<Option<String>, ApiError> {
    let raw = match fs::read_to_string(path) {
        Ok(content) => content,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(ApiError::internal("failed to read config file")),
    };
    let parsed: FileConfig = serde_json::from_str(&raw)
        .map_err(|_| ApiError::invalid_argument("failed to parse config file"))?;
    Ok(non_empty_trimmed(parsed.url.as_deref()).map(str::to_string))
}

/// Resolves the server URL using flag, environment variable, config file, and default fallback.
pub fn resolve_server_url(
    flag_url: Option<&str>,
    env_url: Option<&str>,
    config_path: Option<&Path>,
) -> Result<String, ApiError> {
    if let Some(raw) = non_empty_trimmed(flag_url) {
        return normalize_server_url(raw);
    }
    if let Some(raw) = non_empty_trimmed(env_url) {
        return normalize_server_url(raw);
    }
    let candidates = match config_path {
        Some(path) => vec![path.to_path_buf()],
        None => default_config_candidates(),
    };
    for candidate in candidates {
        if let Some(raw) = read_url_from_config(&candidate)? {
            return normalize_server_url(&raw);
        }
    }
    Ok(DEFAULT_SERVER_URL.to_string())
}

/// Percent-encodes one URL path or query segment using RFC 3986 unreserved characters.
pub fn encode_path_segment(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::TempDir;

    use super::*;

    #[test]
    fn normalize_server_url_handles_valid_and_invalid_inputs() {
        let cases = [
            (
                "https_default",
                "https://kb.lab.rustatian.me",
                Some("https://kb.lab.rustatian.me"),
            ),
            (
                "https_trailing_slash",
                "HTTPS://KB.Lab.Rustatian.Me/",
                Some("https://kb.lab.rustatian.me"),
            ),
            (
                "http_with_port",
                "http://127.0.0.1:8080/",
                Some("http://127.0.0.1:8080"),
            ),
            (
                "http_ipv6_with_port",
                "http://[::1]:8080",
                Some("http://[::1]:8080"),
            ),
            (
                "https_no_port",
                "https://example.com",
                Some("https://example.com"),
            ),
            ("http_no_port", "http://localhost", Some("http://localhost")),
            ("empty_rejected", "", None),
            ("whitespace_only_rejected", "   ", None),
            (
                "internal_whitespace_rejected",
                "https://bad host.test",
                None,
            ),
            ("grpcs_rejected", "grpcs://kb.lab.rustatian.me", None),
            ("grpc_rejected", "grpc://127.0.0.1:9090", None),
            ("bare_host_rejected", "127.0.0.1:8080", None),
            (
                "userinfo_rejected",
                "https://user:pass@kb.lab.rustatian.me",
                None,
            ),
            (
                "non_root_path_rejected",
                "https://kb.lab.rustatian.me/api",
                None,
            ),
            ("query_rejected", "https://kb.lab.rustatian.me?q=1", None),
            (
                "fragment_rejected",
                "https://kb.lab.rustatian.me#frag",
                None,
            ),
            ("empty_host_rejected", "https:///path", None),
            ("port_zero_rejected", "http://127.0.0.1:0", None),
            ("port_overflow_rejected", "http://127.0.0.1:70000", None),
            ("empty_explicit_port_rejected", "http://127.0.0.1:/", None),
        ];

        for (name, input, expected) in cases {
            let actual = normalize_server_url(input);
            match expected {
                Some(want) => {
                    let got = actual.unwrap_or_else(|err| panic!("case {name} failed: {err}"));
                    assert_eq!(got, want, "case {name}");
                }
                None => assert!(actual.is_err(), "case {name} expected err, got {actual:?}"),
            }
        }
    }

    #[test]
    fn normalize_server_url_does_not_echo_sensitive_input() {
        let secret = "super-secret-value";
        let inputs = [
            "https://user:super-secret-value@kb.lab.rustatian.me",
            "https://kb.lab.rustatian.me?token=super-secret-value",
            "https://kb.lab.rustatian.me#super-secret-value",
            "super-secret-value://kb.lab.rustatian.me",
        ];

        for input in inputs {
            let err = normalize_server_url(input).unwrap_err().to_string();
            assert!(!err.contains(secret), "error leaked secret: {err}");
        }
    }

    #[test]
    fn resolve_server_url_follows_precedence_and_ignores_legacy_keys() {
        let tmp = TempDir::new().expect("create tempdir");
        let cfg = tmp.path().join("config.json");
        fs::write(
            &cfg,
            r#"{"url":"https://cfg.example.test/","token":"legacy","grpc_url":"grpc://127.0.0.1:9090"}"#,
        )
        .expect("write config");

        let from_flag = resolve_server_url(
            Some("http://127.0.0.1:8081/"),
            Some("http://127.0.0.1:8082"),
            Some(&cfg),
        )
        .expect("flag precedence");
        assert_eq!(from_flag, "http://127.0.0.1:8081");

        let from_env = resolve_server_url(Some("  "), Some("http://127.0.0.1:8082/"), Some(&cfg))
            .expect("env precedence");
        assert_eq!(from_env, "http://127.0.0.1:8082");

        let from_cfg = resolve_server_url(None, Some(""), Some(&cfg)).expect("config precedence");
        assert_eq!(from_cfg, "https://cfg.example.test");

        let legacy_only = tmp.path().join("legacy.json");
        fs::write(
            &legacy_only,
            r#"{"token":"legacy","grpc_url":"grpc://127.0.0.1:9090"}"#,
        )
        .expect("write legacy config");
        let fallback = resolve_server_url(None, None, Some(&legacy_only)).expect("legacy fallback");
        assert_eq!(fallback, DEFAULT_SERVER_URL);

        let missing = tmp.path().join("missing.json");
        let from_missing =
            resolve_server_url(None, None, Some(&missing)).expect("missing config fallback");
        assert_eq!(from_missing, DEFAULT_SERVER_URL);
    }

    #[test]
    fn resolve_server_url_rejects_malformed_config_without_leaking_contents() {
        let tmp = TempDir::new().expect("create tempdir");
        let cfg = tmp.path().join("broken.json");
        fs::write(&cfg, r#"{"token":"secret-token-value""#).expect("write broken config");

        let err = resolve_server_url(None, None, Some(&cfg))
            .unwrap_err()
            .to_string();
        assert!(
            !err.contains("secret-token-value"),
            "error leaked secret: {err}"
        );
    }

    #[test]
    fn encode_path_segment_preserves_unreserved_and_encodes_others() {
        assert_eq!(encode_path_segment("abc-123_4.5~"), "abc-123_4.5~");
        assert_eq!(encode_path_segment("agy:general"), "agy%3Ageneral");
        assert_eq!(encode_path_segment("a/b c?d"), "a%2Fb%20c%3Fd");
    }
}
