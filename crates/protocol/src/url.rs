//! Server URL validation and normalization.

use std::net::{IpAddr, Ipv6Addr};

use crate::error::ApiError;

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

#[cfg(test)]
mod tests {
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
}
