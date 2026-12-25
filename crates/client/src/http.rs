//! Core HTTP client setup, bounded JSON decoding, query helpers, and healthcheck probe.

use std::path::Path;
use std::time::Duration;

use krakozhia_protocol::error::ErrorEnvelope;
use krakozhia_protocol::review::MAX_HTTP_BODY_BYTES;
use krakozhia_protocol::secrets::redact_error;
use krakozhia_protocol::url::{encode_path_segment, normalize_server_url, resolve_server_url};
use reqwest::redirect::Policy;
use reqwest::{Client, Response, StatusCode};
use serde::de::DeserializeOwned;

use crate::error::ClientError;

pub(crate) const MAX_ERROR_CHARS: usize = 512;
const DEFAULT_RPC_TIMEOUT: Duration = Duration::from_secs(60);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const TCP_KEEPALIVE: Duration = Duration::from_secs(30);
const MAX_HEALTHCHECK_BODY_BYTES: usize = 4096;

/// Shared async HTTP/JSON and SSE client for `krakozhia-server`.
#[derive(Clone)]
pub struct KrakozhiaClient {
    pub(crate) base_url: String,
    pub(crate) http: Client,
    pub(crate) stream_http: Client,
}

impl KrakozhiaClient {
    /// Creates a client targeting a validated `http://` or `https://` endpoint.
    pub fn connect(server_url: &str) -> Result<Self, ClientError> {
        Self::connect_with_timeout(server_url, DEFAULT_RPC_TIMEOUT)
    }

    /// Creates a client with a custom per-request RPC timeout.
    pub fn connect_with_timeout(server_url: &str, timeout: Duration) -> Result<Self, ClientError> {
        let base_url = normalize_server_url(server_url)?;
        let http = Client::builder().gzip(true).timeout(timeout).build()?;
        let stream_http = Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .tcp_keepalive(TCP_KEEPALIVE)
            .build()?;
        Ok(Self {
            base_url,
            http,
            stream_http,
        })
    }

    /// Returns the normalized base URL without a trailing slash.
    pub fn base_url(&self) -> &str {
        &self.base_url
    }
}

/// Resolves the target URL for `krakozhia healthcheck`.
pub fn resolve_healthcheck_url(
    flag_url: Option<&str>,
    env_url: Option<&str>,
    config_path: Option<&Path>,
) -> Result<String, ClientError> {
    let Some(raw) = flag_url.map(str::trim).filter(|v| !v.is_empty()) else {
        let base = resolve_server_url(None, env_url, config_path)
            .map_err(|err| ClientError::InvalidUrl(err.message))?;
        return Ok(format!("{base}/healthz"));
    };

    if raw.contains('@')
        || raw.contains('?')
        || raw.contains('#')
        || raw.chars().any(char::is_whitespace)
    {
        return Err(ClientError::InvalidUrl(
            "invalid --url: http or https URL without userinfo, query, fragment, or whitespace is required"
                .to_string(),
        ));
    }

    let Some((raw_scheme, after_scheme)) = raw.split_once("://") else {
        return Err(ClientError::InvalidUrl(
            "invalid --url: http or https URL with host is required".to_string(),
        ));
    };
    let scheme = raw_scheme.to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return Err(ClientError::InvalidUrl(
            "invalid --url: http or https URL with host is required".to_string(),
        ));
    }

    match after_scheme.split_once('/') {
        None => {
            let base =
                normalize_server_url(raw).map_err(|err| ClientError::InvalidUrl(err.message))?;
            Ok(format!("{base}/healthz"))
        }
        Some((authority, "")) => {
            let base = normalize_server_url(&format!("{scheme}://{authority}"))
                .map_err(|err| ClientError::InvalidUrl(err.message))?;
            Ok(format!("{base}/healthz"))
        }
        Some((authority, path)) => {
            let base = normalize_server_url(&format!("{scheme}://{authority}"))
                .map_err(|err| ClientError::InvalidUrl(err.message))?;
            Ok(format!("{base}/{path}"))
        }
    }
}

/// Probes `target_url` without following redirects and requires HTTP 200.
pub async fn healthcheck(target_url: &str) -> Result<(), ClientError> {
    let http = Client::builder()
        .redirect(Policy::none())
        .timeout(Duration::from_secs(3))
        .build()?;
    let mut resp = http.get(target_url).send().await?;
    let status = resp.status();

    let mut read_bytes = 0usize;
    while let Some(chunk) = resp.chunk().await? {
        read_bytes = read_bytes.saturating_add(chunk.len());
        if read_bytes >= MAX_HEALTHCHECK_BODY_BYTES {
            break;
        }
    }

    if status != StatusCode::OK {
        return Err(ClientError::Http {
            status: status.as_u16(),
            code: None,
            message: format!("healthcheck returned status {}", status.as_u16()),
        });
    }
    Ok(())
}

pub(crate) async fn read_bounded_bytes(
    mut resp: Response,
) -> Result<(StatusCode, Vec<u8>), ClientError> {
    let status = resp.status();
    let mut body = Vec::new();
    while let Some(chunk) = resp.chunk().await? {
        if body.len().saturating_add(chunk.len()) > MAX_HTTP_BODY_BYTES {
            return Err(ClientError::ResponseTooLarge);
        }
        body.extend_from_slice(&chunk);
    }
    Ok((status, body))
}

pub(crate) async fn read_http_error(resp: Response) -> ClientError {
    let status = resp.status();
    match read_bounded_bytes(resp).await {
        Ok((status, body)) => http_error_from_body(status, &body),
        Err(err) if !status.is_success() => ClientError::Http {
            status: status.as_u16(),
            code: None,
            message: redact_error(&err.to_string(), MAX_ERROR_CHARS),
        },
        Err(err) => err,
    }
}

pub(crate) fn http_error_from_body(status: StatusCode, body: &[u8]) -> ClientError {
    if let Ok(env) = serde_json::from_slice::<ErrorEnvelope>(body) {
        return ClientError::Http {
            status: status.as_u16(),
            code: Some(env.error.code),
            message: redact_error(&env.error.message, MAX_ERROR_CHARS),
        };
    }
    let fallback = String::from_utf8_lossy(body).trim().to_string();
    let message = if fallback.is_empty() {
        if status == StatusCode::NOT_FOUND {
            "not found".to_string()
        } else {
            status
                .canonical_reason()
                .unwrap_or("request failed")
                .to_string()
        }
    } else {
        redact_error(&fallback, MAX_ERROR_CHARS)
    };
    ClientError::Http {
        status: status.as_u16(),
        code: None,
        message,
    }
}

pub(crate) async fn ensure_success(resp: Response) -> Result<Vec<u8>, ClientError> {
    let (status, body) = read_bounded_bytes(resp).await?;
    if status.is_success() {
        return Ok(body);
    }
    Err(http_error_from_body(status, &body))
}

pub(crate) async fn decode_bounded_json<T: DeserializeOwned>(
    resp: Response,
) -> Result<T, ClientError> {
    let body = ensure_success(resp).await?;
    Ok(serde_json::from_slice(&body)?)
}

pub(crate) fn append_query_params(base: &str, params: &[(&str, String)]) -> String {
    if params.is_empty() {
        return base.to_string();
    }
    let mut url = String::from(base);
    for (idx, (key, value)) in params.iter().enumerate() {
        url.push(if idx == 0 { '?' } else { '&' });
        url.push_str(&encode_path_segment(key));
        url.push('=');
        url.push_str(&encode_path_segment(value));
    }
    url
}

pub(crate) fn push_non_empty<'a>(
    query: &mut Vec<(&'a str, String)>,
    key: &'a str,
    value: Option<&str>,
) {
    if let Some(trimmed) = value.map(str::trim).filter(|v| !v.is_empty()) {
        query.push((key, trimmed.to_string()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_healthcheck_url_handles_base_and_explicit_paths() {
        let cases = [
            (
                Some("http://127.0.0.1:8080"),
                Some("http://127.0.0.1:8080/healthz"),
            ),
            (
                Some("https://kb.lab.rustatian.me/"),
                Some("https://kb.lab.rustatian.me/healthz"),
            ),
            (
                Some("http://127.0.0.1:8080/readyz"),
                Some("http://127.0.0.1:8080/readyz"),
            ),
            (Some("https://u:p@example.com"), None),
            (Some("ftp://127.0.0.1:8080/healthz"), None),
        ];
        for (input, want) in cases {
            let got = resolve_healthcheck_url(input, None, None);
            match want {
                Some(expected) => assert_eq!(got.unwrap(), expected),
                None => assert!(got.is_err()),
            }
        }
    }

    #[tokio::test]
    async fn read_http_error_preserves_status_when_body_truncates() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut req_buf = [0u8; 1024];
            let _ = stream.read(&mut req_buf).await;
            let raw = b"HTTP/1.1 404 Not Found\r\nContent-Length: 100\r\nConnection: close\r\n\r\npartial";
            let _ = stream.write_all(raw).await;
            let _ = stream.shutdown().await;
        });

        let client = Client::new();
        let resp = client
            .get(format!("http://{addr}/api/v1/reviews/rev_1/events"))
            .send()
            .await
            .unwrap();
        let err = read_http_error(resp).await;
        assert!(matches!(err, ClientError::Http { status: 404, .. }));
        assert!(err.is_permanent_watch_error());
    }
}
