use std::fs;
use std::io::ErrorKind;
use std::net::{IpAddr, Ipv6Addr};
use std::path::{Path, PathBuf};

use serde::Deserialize;

use super::error::ApiError;

pub const DEFAULT_GRPC_URL: &str = "http://127.0.0.1:9090";

#[derive(Deserialize)]
struct FileConfig {
    #[serde(default)]
    grpc_url: Option<String>,
}

struct HostPort<'a> {
    host: String,
    port_str: &'a str,
}

fn parse_port(raw: &str) -> Result<u16, ApiError> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(ApiError::InvalidUrl(
            "invalid port: expected integer between 1 and 65535".to_string(),
        ));
    }
    let port: u16 = raw
        .parse()
        .map_err(|_| ApiError::InvalidUrl("invalid port: out of range".to_string()))?;
    if port == 0 {
        return Err(ApiError::InvalidUrl(
            "port must be between 1 and 65535".to_string(),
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

fn parse_authority_and_port(
    authority: &str,
    default_port: Option<u16>,
) -> Result<String, ApiError> {
    if authority.is_empty() {
        return Err(ApiError::InvalidUrl("host is required".to_string()));
    }
    let split = if let Some(rest) = authority.strip_prefix('[') {
        let Some((addr, after_bracket)) = rest.split_once(']') else {
            return Err(ApiError::InvalidUrl(
                "invalid ipv6 host in target".to_string(),
            ));
        };
        addr.parse::<Ipv6Addr>()
            .map_err(|_| ApiError::InvalidUrl("invalid ipv6 host in target".to_string()))?;
        let host = format!("[{addr}]");
        if after_bracket.is_empty() {
            let Some(port) = default_port else {
                return Err(ApiError::InvalidUrl(
                    "invalid grpc target: expected [ipv6]:port".to_string(),
                ));
            };
            return Ok(format!("http://{host}:{port}"));
        }
        let port_str = after_bracket.strip_prefix(':').ok_or_else(|| {
            ApiError::InvalidUrl("invalid grpc target: expected [ipv6]:port".to_string())
        })?;
        HostPort { host, port_str }
    } else if let Some((host, port_str)) = authority.rsplit_once(':') {
        if host.contains(':') || !is_valid_host(host) {
            return Err(ApiError::InvalidUrl(
                "invalid grpc target: expected host:port or url".to_string(),
            ));
        }
        HostPort {
            host: host.to_ascii_lowercase(),
            port_str,
        }
    } else {
        if !is_valid_host(authority) {
            return Err(ApiError::InvalidUrl("invalid host in target".to_string()));
        }
        let Some(port) = default_port else {
            return Err(ApiError::InvalidUrl(
                "invalid grpc target: expected host:port or url".to_string(),
            ));
        };
        return Ok(format!("http://{}:{port}", authority.to_ascii_lowercase()));
    };

    let port = parse_port(split.port_str)?;
    Ok(format!("http://{}:{port}", split.host))
}

/// Validates and normalizes a plaintext gRPC URL to `http://host:port`.
///
/// Accepts `grpc://`, `h2c://`, `http://`, and bare `host:port` targets.
/// Rejects TLS schemes (`https://`, `grpcs://`), userinfo, paths, queries,
/// fragments, and invalid ports without echoing the raw input.
pub fn normalize_grpc_url(raw: &str) -> Result<String, ApiError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ApiError::InvalidUrl("grpc url is required".to_string()));
    }
    if trimmed.contains('@') {
        return Err(ApiError::InvalidUrl(
            "userinfo is not supported".to_string(),
        ));
    }
    if trimmed.bytes().any(|b| b.is_ascii_whitespace()) {
        return Err(ApiError::InvalidUrl(
            "whitespace is not allowed".to_string(),
        ));
    }

    let Some((scheme, after_scheme)) = trimmed.split_once("://") else {
        if trimmed.contains('/') || trimmed.contains('?') || trimmed.contains('#') {
            return Err(ApiError::InvalidUrl(
                "invalid grpc target: expected host:port or url".to_string(),
            ));
        }
        return parse_authority_and_port(trimmed, None);
    };

    let default_port = match scheme.to_ascii_lowercase().as_str() {
        "grpc" | "h2c" => 9090,
        "http" => 80,
        _ => {
            return Err(ApiError::InvalidUrl(
                "unsupported scheme (expected grpc, h2c, or http)".to_string(),
            ));
        }
    };

    if after_scheme.contains('?') || after_scheme.contains('#') {
        return Err(ApiError::InvalidUrl(
            "path, query, and fragment are not supported".to_string(),
        ));
    }
    let authority = match after_scheme.split_once('/') {
        Some((auth, "")) => auth,
        Some(_) => {
            return Err(ApiError::InvalidUrl(
                "path, query, and fragment are not supported".to_string(),
            ));
        }
        None => after_scheme,
    };

    parse_authority_and_port(authority, Some(default_port))
}

fn non_empty_trimmed(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|s| !s.is_empty())
}

fn read_grpc_url_from_file(path: &Path) -> Result<Option<String>, ApiError> {
    let raw = match fs::read_to_string(path) {
        Ok(content) => content,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(ApiError::Io(err)),
    };
    let parsed: FileConfig = serde_json::from_str(&raw)
        .map_err(|_| ApiError::InvalidUrl("failed to parse config file".to_string()))?;
    Ok(non_empty_trimmed(parsed.grpc_url.as_deref()).map(str::to_string))
}

fn config_candidates(env_config: Option<&Path>, home_dir: Option<&Path>) -> Vec<PathBuf> {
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

fn resolve_grpc_url_with(
    cli_override: Option<&str>,
    env_url: Option<&str>,
    env_config: Option<&Path>,
    home_dir: Option<&Path>,
) -> Result<String, ApiError> {
    if let Some(raw) = non_empty_trimmed(cli_override) {
        return normalize_grpc_url(raw);
    }
    if let Some(raw) = non_empty_trimmed(env_url) {
        return normalize_grpc_url(raw);
    }
    for candidate in config_candidates(env_config, home_dir) {
        if let Some(raw) = read_grpc_url_from_file(&candidate)? {
            return normalize_grpc_url(&raw);
        }
    }
    Ok(DEFAULT_GRPC_URL.to_string())
}

/// Resolves the gRPC endpoint URL using CLI override, env var, config file, then default.
///
/// Order: `cli_override` -> `KRAKOZHIA_GRPC_URL` -> config file (`KRAKOZHIA_CONFIG`,
/// then `~/Library/Application Support/krakozhia/config.json`, then
/// `~/.config/krakozhia/config.json`) -> `http://127.0.0.1:9090`.
pub fn resolve_grpc_url(cli_override: Option<&str>) -> Result<String, ApiError> {
    let env_url = std::env::var("KRAKOZHIA_GRPC_URL").ok();
    let env_config = std::env::var_os("KRAKOZHIA_CONFIG").map(PathBuf::from);
    let home_dir = std::env::var_os("HOME").map(PathBuf::from);
    resolve_grpc_url_with(
        cli_override,
        env_url.as_deref(),
        env_config.as_deref(),
        home_dir.as_deref(),
    )
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::TempDir;

    use super::*;

    #[test]
    fn normalize_grpc_url_handles_valid_and_invalid_inputs() {
        struct UrlCase {
            name: &'static str,
            input: &'static str,
            expected: Option<&'static str>,
        }

        let cases = [
            UrlCase {
                name: "grpc explicit port",
                input: "grpc://127.0.0.1:9090",
                expected: Some("http://127.0.0.1:9090"),
            },
            UrlCase {
                name: "grpc default port 9090",
                input: "grpc://localhost",
                expected: Some("http://localhost:9090"),
            },
            UrlCase {
                name: "h2c explicit port",
                input: "h2c://127.0.0.1:9091",
                expected: Some("http://127.0.0.1:9091"),
            },
            UrlCase {
                name: "http default port 80",
                input: "http://127.0.0.1",
                expected: Some("http://127.0.0.1:80"),
            },
            UrlCase {
                name: "http trailing slash trimmed",
                input: "HTTP://127.0.0.1:9090/",
                expected: Some("http://127.0.0.1:9090"),
            },
            UrlCase {
                name: "ipv6 loopback with scheme",
                input: "grpc://[::1]:9090",
                expected: Some("http://[::1]:9090"),
            },
            UrlCase {
                name: "ipv6 loopback default port",
                input: "grpc://[::1]",
                expected: Some("http://[::1]:9090"),
            },
            UrlCase {
                name: "bare loopback host port",
                input: "127.0.0.1:9090",
                expected: Some("http://127.0.0.1:9090"),
            },
            UrlCase {
                name: "bare ipv6 loopback",
                input: "[::1]:9090",
                expected: Some("http://[::1]:9090"),
            },
            UrlCase {
                name: "empty rejected",
                input: "",
                expected: None,
            },
            UrlCase {
                name: "whitespace rejected",
                input: "grpc://bad host:9090",
                expected: None,
            },
            UrlCase {
                name: "userinfo rejected",
                input: "grpc://user:pass@127.0.0.1:9090",
                expected: None,
            },
            UrlCase {
                name: "non-root path rejected",
                input: "http://127.0.0.1:9090/v1",
                expected: None,
            },
            UrlCase {
                name: "query rejected",
                input: "http://127.0.0.1:9090?foo=bar",
                expected: None,
            },
            UrlCase {
                name: "fragment rejected",
                input: "http://127.0.0.1:9090#frag",
                expected: None,
            },
            UrlCase {
                name: "port zero rejected",
                input: "http://127.0.0.1:0",
                expected: None,
            },
            UrlCase {
                name: "empty explicit port rejected",
                input: "http://127.0.0.1:/",
                expected: None,
            },
            UrlCase {
                name: "overflow port rejected",
                input: "127.0.0.1:99999",
                expected: None,
            },
            UrlCase {
                name: "bare host without port rejected",
                input: "localhost",
                expected: None,
            },
            UrlCase {
                name: "unbracketed ipv6 rejected",
                input: "::1:9090",
                expected: None,
            },
            UrlCase {
                name: "https rejected for plaintext client",
                input: "https://127.0.0.1:9090",
                expected: None,
            },
            UrlCase {
                name: "grpcs rejected for plaintext client",
                input: "grpcs://127.0.0.1:9090",
                expected: None,
            },
        ];

        for case in cases {
            let actual = normalize_grpc_url(case.input);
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
    fn normalize_grpc_url_does_not_echo_sensitive_input() {
        let secret = "super-secret-value";
        let inputs = [
            "grpc://user:super-secret-value@127.0.0.1:9090",
            "http://127.0.0.1:9090?token=super-secret-value",
            "http://127.0.0.1:9090#super-secret-value",
            "super-secret-value://127.0.0.1:9090",
            "[super-secret-value]:9090",
        ];
        for input in inputs {
            let err = normalize_grpc_url(input).unwrap_err().to_string();
            assert!(!err.contains(secret), "error leaked secret: {err}");
        }
    }

    #[test]
    fn resolve_grpc_url_respects_precedence_and_legacy_token() {
        let tmp = TempDir::new().expect("tempdir");
        let home = tmp.path();
        let app_support = home.join("Library/Application Support/krakozhia");
        let xdg = home.join(".config/krakozhia");
        fs::create_dir_all(&app_support).expect("create app support dir");
        fs::create_dir_all(&xdg).expect("create xdg dir");

        let explicit_cfg = tmp.path().join("explicit.json");
        fs::write(
            &explicit_cfg,
            r#"{"grpc_url":"grpc://127.0.0.1:9101","token":"legacy-ignored"}"#,
        )
        .expect("write explicit config");
        fs::write(
            app_support.join("config.json"),
            r#"{"grpc_url":"grpc://127.0.0.1:9102","token":"legacy"}"#,
        )
        .expect("write app support config");
        fs::write(
            xdg.join("config.json"),
            r#"{"grpc_url":"grpc://127.0.0.1:9103"}"#,
        )
        .expect("write xdg config");

        assert_eq!(
            resolve_grpc_url_with(
                Some("grpc://127.0.0.1:9100"),
                Some("grpc://127.0.0.1:9200"),
                Some(&explicit_cfg),
                Some(home),
            )
            .expect("cli override"),
            "http://127.0.0.1:9100"
        );
        assert_eq!(
            resolve_grpc_url_with(
                None,
                Some("grpc://127.0.0.1:9200"),
                Some(&explicit_cfg),
                Some(home),
            )
            .expect("env override"),
            "http://127.0.0.1:9200"
        );
        assert_eq!(
            resolve_grpc_url_with(None, None, Some(&explicit_cfg), Some(home))
                .expect("explicit config"),
            "http://127.0.0.1:9101"
        );
        assert_eq!(
            resolve_grpc_url_with(
                None,
                None,
                Some(&tmp.path().join("missing.json")),
                Some(home),
            )
            .expect("missing explicit config falls back to default"),
            DEFAULT_GRPC_URL
        );
        assert_eq!(
            resolve_grpc_url_with(None, None, None, Some(home)).expect("app support config"),
            "http://127.0.0.1:9102"
        );
        fs::remove_file(app_support.join("config.json")).expect("remove app support config");
        assert_eq!(
            resolve_grpc_url_with(None, None, None, Some(home)).expect("xdg config"),
            "http://127.0.0.1:9103"
        );
        fs::remove_file(xdg.join("config.json")).expect("remove xdg config");
        assert_eq!(
            resolve_grpc_url_with(None, None, None, Some(home)).expect("default url"),
            DEFAULT_GRPC_URL
        );
    }

    #[test]
    fn resolve_grpc_url_rejects_malformed_config_without_echoing_contents() {
        let tmp = TempDir::new().expect("tempdir");
        let cfg = tmp.path().join("broken.json");
        fs::write(&cfg, r#"{"token":"super-secret-token""#).expect("write broken json");
        let err = resolve_grpc_url_with(None, None, Some(&cfg), None)
            .unwrap_err()
            .to_string();
        assert!(!err.contains("super-secret-token"), "leaked secret: {err}");
    }
}
