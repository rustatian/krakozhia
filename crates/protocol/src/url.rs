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
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn normalize_server_url_validates_schemes_hosts_and_paths() {
        let cases = [
            (
                "https_slash",
                "HTTPS://KB.Lab.Rustatian.Me/",
                Ok("https://kb.lab.rustatian.me"),
            ),
            (
                "http_port",
                "http://127.0.0.1:8080",
                Ok("http://127.0.0.1:8080"),
            ),
            ("ipv6_port", "http://[::1]:8080/", Ok("http://[::1]:8080")),
            ("ftp_bad", "ftp://example.com", Err(())),
            ("userinfo_bad", "https://user:pass@example.com", Err(())),
            ("path_bad", "https://example.com/api", Err(())),
            ("query_bad", "https://example.com?a=1", Err(())),
            ("port_zero", "http://localhost:0", Err(())),
        ];
        for (name, input, want) in cases {
            let got = normalize_server_url(input);
            match want {
                Ok(expected) => assert_eq!(got.as_deref(), Ok(expected), "case {name}"),
                Err(()) => assert!(got.is_err(), "case {name} expected err, got {got:?}"),
            }
        }
    }

    #[test]
    fn resolve_server_url_enforces_precedence_and_ignores_legacy_keys() {
        let tmp = TempDir::new().expect("tempdir");
        let cfg = tmp.path().join("config.json");
        fs::write(
            &cfg,
            r#"{"url":"http://cfg.local:9000/","token":"legacy","grpc_url":"http://old"}"#,
        )
        .expect("write config");
        assert_eq!(
            resolve_server_url(
                Some("http://flag.local"),
                Some("http://env.local"),
                Some(&cfg)
            )
            .expect("flag"),
            "http://flag.local"
        );
        assert_eq!(
            resolve_server_url(None, Some("http://env.local"), Some(&cfg)).expect("env"),
            "http://env.local"
        );
        assert_eq!(
            resolve_server_url(None, None, Some(&cfg)).expect("cfg"),
            "http://cfg.local:9000"
        );
        assert_eq!(
            resolve_server_url(None, None, Some(&tmp.path().join("missing.json"))).expect("def"),
            DEFAULT_SERVER_URL
        );
    }

    #[test]
    fn encode_path_segment_encodes_reserved_bytes() {
        assert_eq!(
            encode_path_segment("agy:correctness-security"),
            "agy%3Acorrectness-security"
        );
        assert_eq!(encode_path_segment("a b/c?d"), "a%20b%2Fc%3Fd");
    }
}
