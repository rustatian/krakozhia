use std::net::{IpAddr, Ipv6Addr};

use url::Url;

use super::error::ApiError;

/// Canonical tonic endpoint target and TLS flag derived from user configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalizedTarget {
    pub uri: String,
    pub use_tls: bool,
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

fn is_loopback_host(host: &str) -> bool {
    let unbracketed = host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host);
    if unbracketed.eq_ignore_ascii_case("localhost") {
        return true;
    }
    unbracketed
        .parse::<IpAddr>()
        .is_ok_and(|ip| ip.is_loopback())
}

struct HostPort<'a> {
    host: String,
    port_str: &'a str,
}

struct SchemeSpec {
    use_tls: bool,
    default_port: u16,
    normalized_scheme: &'static str,
}

fn parse_bare_host_port(raw: &str) -> Result<NormalizedTarget, ApiError> {
    if raw.contains('/') || raw.contains('?') || raw.contains('#') {
        return Err(ApiError::InvalidUrl(
            "invalid grpc target: expected host:port or url".to_string(),
        ));
    }
    let split = if let Some(rest) = raw.strip_prefix('[') {
        let (addr, port_part) = rest.split_once("]:").ok_or_else(|| {
            ApiError::InvalidUrl("invalid grpc target: expected [ipv6]:port".to_string())
        })?;
        addr.parse::<Ipv6Addr>()
            .map_err(|_| ApiError::InvalidUrl("invalid ipv6 host in target".to_string()))?;
        HostPort {
            host: format!("[{addr}]"),
            port_str: port_part,
        }
    } else {
        let (host, port_part) = raw.rsplit_once(':').ok_or_else(|| {
            ApiError::InvalidUrl("invalid grpc target: expected host:port or url".to_string())
        })?;
        if host.contains(':') || host.is_empty() {
            return Err(ApiError::InvalidUrl(
                "invalid grpc target: expected host:port or url".to_string(),
            ));
        }
        HostPort {
            host: host.to_string(),
            port_str: port_part,
        }
    };
    let port = parse_port(split.port_str)?;
    // Non-loopback bare targets default to TLS so Bearer tokens never go cleartext accidentally.
    let use_tls = port == 443 || !is_loopback_host(&split.host);
    let scheme = if use_tls { "https" } else { "http" };
    Ok(NormalizedTarget {
        uri: format!("{scheme}://{}:{port}", split.host),
        use_tls,
    })
}

fn has_empty_explicit_port(trimmed: &str) -> bool {
    let Some((_, after_scheme)) = trimmed.split_once("://") else {
        return false;
    };
    let authority = after_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default();
    if let Some(after_bracket) = authority.strip_prefix('[') {
        after_bracket.ends_with("]:")
    } else {
        authority.ends_with(':')
    }
}

/// Validates and translates user-facing gRPC URLs into `http://` or `https://` URIs for tonic.
///
/// Tonic enables TLS only when the URI scheme is `https`, so `grpcs://` is rewritten to
/// `https://` and `grpc://` or `h2c://` are rewritten to `http://`. Bare `host:port`
/// targets use plaintext only for loopback hosts (`localhost`, `127.0.0.0/8`, `::1`).
pub fn normalize_grpc_url(raw: &str) -> Result<NormalizedTarget, ApiError> {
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
    if !trimmed.contains("://") {
        return parse_bare_host_port(trimmed);
    }
    if has_empty_explicit_port(trimmed) {
        return Err(ApiError::InvalidUrl("empty port".to_string()));
    }

    let parsed =
        Url::parse(trimmed).map_err(|err| ApiError::InvalidUrl(format!("parse error: {err}")))?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(ApiError::InvalidUrl(
            "userinfo is not supported".to_string(),
        ));
    }
    if parsed.query().is_some()
        || parsed.fragment().is_some()
        || (!parsed.path().is_empty() && parsed.path() != "/")
    {
        return Err(ApiError::InvalidUrl(
            "path, query, and fragment are not supported".to_string(),
        ));
    }

    let host = parsed
        .host_str()
        .filter(|h| !h.is_empty())
        .ok_or_else(|| ApiError::InvalidUrl("host is required".to_string()))?;

    let scheme_lower = parsed.scheme().to_ascii_lowercase();
    let spec = match scheme_lower.as_str() {
        "grpcs" | "https" => SchemeSpec {
            use_tls: true,
            default_port: 443,
            normalized_scheme: "https",
        },
        "grpc" | "h2c" => SchemeSpec {
            use_tls: false,
            default_port: 9090,
            normalized_scheme: "http",
        },
        "http" => SchemeSpec {
            use_tls: false,
            default_port: 80,
            normalized_scheme: "http",
        },
        _ => {
            return Err(ApiError::InvalidUrl(
                "unsupported scheme (expected grpcs, https, grpc, h2c, or http)".to_string(),
            ));
        }
    };

    let port = parsed.port().unwrap_or(spec.default_port);
    if port == 0 {
        return Err(ApiError::InvalidUrl(
            "port must be between 1 and 65535".to_string(),
        ));
    }

    Ok(NormalizedTarget {
        uri: format!("{}://{host}:{port}", spec.normalized_scheme),
        use_tls: spec.use_tls,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    enum ExpectedUrl {
        Ok { uri: &'static str, use_tls: bool },
        Err,
    }

    struct UrlCase {
        name: &'static str,
        input: &'static str,
        expected: ExpectedUrl,
    }

    #[test]
    fn normalize_grpc_url_table() {
        let cases = [
            UrlCase {
                name: "grpcs explicit port",
                input: "grpcs://kb-grpc.lab.rustatian.me:9090",
                expected: ExpectedUrl::Ok {
                    uri: "https://kb-grpc.lab.rustatian.me:9090",
                    use_tls: true,
                },
            },
            UrlCase {
                name: "grpcs default port 443",
                input: "grpcs://kb-grpc.lab.rustatian.me",
                expected: ExpectedUrl::Ok {
                    uri: "https://kb-grpc.lab.rustatian.me:443",
                    use_tls: true,
                },
            },
            UrlCase {
                name: "grpcs trailing root slash trimmed",
                input: "grpcs://kb-grpc.lab.rustatian.me/",
                expected: ExpectedUrl::Ok {
                    uri: "https://kb-grpc.lab.rustatian.me:443",
                    use_tls: true,
                },
            },
            UrlCase {
                name: "https uppercase scheme",
                input: "HTTPS://kb-grpc.lab.rustatian.me:8443",
                expected: ExpectedUrl::Ok {
                    uri: "https://kb-grpc.lab.rustatian.me:8443",
                    use_tls: true,
                },
            },
            UrlCase {
                name: "grpc default port 9090",
                input: "grpc://localhost",
                expected: ExpectedUrl::Ok {
                    uri: "http://localhost:9090",
                    use_tls: false,
                },
            },
            UrlCase {
                name: "h2c explicit port",
                input: "h2c://127.0.0.1:9091",
                expected: ExpectedUrl::Ok {
                    uri: "http://127.0.0.1:9091",
                    use_tls: false,
                },
            },
            UrlCase {
                name: "http default port 80",
                input: "http://127.0.0.1",
                expected: ExpectedUrl::Ok {
                    uri: "http://127.0.0.1:80",
                    use_tls: false,
                },
            },
            UrlCase {
                name: "grpcs ipv6 literal",
                input: "grpcs://[fd00:10:0:5::40]:9090",
                expected: ExpectedUrl::Ok {
                    uri: "https://[fd00:10:0:5::40]:9090",
                    use_tls: true,
                },
            },
            UrlCase {
                name: "bare host port 443 enables tls",
                input: "kb-grpc.lab.rustatian.me:443",
                expected: ExpectedUrl::Ok {
                    uri: "https://kb-grpc.lab.rustatian.me:443",
                    use_tls: true,
                },
            },
            UrlCase {
                name: "bare remote host port 9090 enables tls",
                input: "kb-grpc.lab.rustatian.me:9090",
                expected: ExpectedUrl::Ok {
                    uri: "https://kb-grpc.lab.rustatian.me:9090",
                    use_tls: true,
                },
            },
            UrlCase {
                name: "bare remote ipv6 port 9090 enables tls",
                input: "[fd00:10:0:5::40]:9090",
                expected: ExpectedUrl::Ok {
                    uri: "https://[fd00:10:0:5::40]:9090",
                    use_tls: true,
                },
            },
            UrlCase {
                name: "bare localhost port 443 enables tls",
                input: "localhost:443",
                expected: ExpectedUrl::Ok {
                    uri: "https://localhost:443",
                    use_tls: true,
                },
            },
            UrlCase {
                name: "bare localhost port 9090 plaintext",
                input: "localhost:9090",
                expected: ExpectedUrl::Ok {
                    uri: "http://localhost:9090",
                    use_tls: false,
                },
            },
            UrlCase {
                name: "bare 127.0.0.2 port 9090 plaintext",
                input: "127.0.0.2:9090",
                expected: ExpectedUrl::Ok {
                    uri: "http://127.0.0.2:9090",
                    use_tls: false,
                },
            },
            UrlCase {
                name: "bare host port 9090 plaintext",
                input: "127.0.0.1:9090",
                expected: ExpectedUrl::Ok {
                    uri: "http://127.0.0.1:9090",
                    use_tls: false,
                },
            },
            UrlCase {
                name: "bare bracketed ipv6 loopback",
                input: "[::1]:9090",
                expected: ExpectedUrl::Ok {
                    uri: "http://[::1]:9090",
                    use_tls: false,
                },
            },
            UrlCase {
                name: "empty",
                input: "",
                expected: ExpectedUrl::Err,
            },
            UrlCase {
                name: "whitespace only",
                input: "   ",
                expected: ExpectedUrl::Err,
            },
            UrlCase {
                name: "inner whitespace rejected",
                input: "grpcs://host name:9090",
                expected: ExpectedUrl::Err,
            },
            UrlCase {
                name: "unsupported scheme wss",
                input: "wss://kb.example.com:443",
                expected: ExpectedUrl::Err,
            },
            UrlCase {
                name: "userinfo rejected",
                input: "grpcs://user:pass@host:9090",
                expected: ExpectedUrl::Err,
            },
            UrlCase {
                name: "non-root path rejected",
                input: "grpcs://host:9090/v1",
                expected: ExpectedUrl::Err,
            },
            UrlCase {
                name: "query rejected",
                input: "grpcs://host:9090?foo=bar",
                expected: ExpectedUrl::Err,
            },
            UrlCase {
                name: "fragment rejected",
                input: "grpcs://host:9090#frag",
                expected: ExpectedUrl::Err,
            },
            UrlCase {
                name: "zero port rejected",
                input: "grpcs://host:0",
                expected: ExpectedUrl::Err,
            },
            UrlCase {
                name: "empty explicit port rejected",
                input: "grpcs://host:/",
                expected: ExpectedUrl::Err,
            },
            UrlCase {
                name: "bare host missing port rejected",
                input: "bare-no-port",
                expected: ExpectedUrl::Err,
            },
            UrlCase {
                name: "unbracketed ipv6 rejected",
                input: "::1:9090",
                expected: ExpectedUrl::Err,
            },
            UrlCase {
                name: "overflow port rejected",
                input: "host:99999",
                expected: ExpectedUrl::Err,
            },
        ];

        for case in cases {
            let actual = normalize_grpc_url(case.input);
            match case.expected {
                ExpectedUrl::Ok { uri, use_tls } => {
                    let target = actual.unwrap_or_else(|err| {
                        panic!("case '{}' failed unexpectedly: {err}", case.name)
                    });
                    assert_eq!(target.uri, uri, "case '{}' uri mismatch", case.name);
                    assert_eq!(
                        target.use_tls, use_tls,
                        "case '{}' use_tls mismatch",
                        case.name
                    );
                }
                ExpectedUrl::Err => {
                    assert!(
                        actual.is_err(),
                        "case '{}' expected error but got {:?}",
                        case.name,
                        actual
                    );
                }
            }
        }
    }

    #[test]
    fn validation_errors_never_echo_input_or_credentials() {
        struct SecretLeakCase {
            name: &'static str,
            input: &'static str,
        }

        let secret = "super-secret-value";
        let cases = [
            SecretLeakCase {
                name: "scheme userinfo",
                input: "grpcs://user:super-secret-value@host:9090",
            },
            SecretLeakCase {
                name: "bare target userinfo",
                input: "user:super-secret-value@host:9090",
            },
            SecretLeakCase {
                name: "whitespace with secret",
                input: "grpcs://super-secret-value host:9090",
            },
            SecretLeakCase {
                name: "empty port with secret",
                input: "grpcs://super-secret-value:/",
            },
            SecretLeakCase {
                name: "invalid port with secret",
                input: "host:super-secret-value",
            },
            SecretLeakCase {
                name: "query token with secret",
                input: "grpcs://host:9090?token=super-secret-value",
            },
            SecretLeakCase {
                name: "fragment with secret",
                input: "grpcs://host:9090#super-secret-value",
            },
            SecretLeakCase {
                name: "invalid ipv6 with secret",
                input: "[super-secret-value]:9090",
            },
            SecretLeakCase {
                name: "unsupported scheme with secret",
                input: "super-secret-value://host:9090",
            },
        ];

        for case in cases {
            let err = normalize_grpc_url(case.input).unwrap_err().to_string();
            assert!(
                !err.contains(secret),
                "case '{}' leaked raw input: {err}",
                case.name
            );
        }
    }
}
