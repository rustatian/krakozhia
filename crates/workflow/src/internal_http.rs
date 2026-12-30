//! Shared no-redirect HTTP client, bounded body reading, and retryability classification.

use std::io;
use std::time::Duration;

use krakozhia_protocol::temporal::ERR_TYPE_INVALID_INPUT;
use krakozhia_protocol::truncate_utf8;
use reqwest::StatusCode;
use reqwest::redirect::Policy;
use temporalio_sdk::ApplicationFailure;
use temporalio_sdk::activities::ActivityError;

const MAX_ERROR_BODY_BYTES: usize = 800;

/// Builds a `reqwest::Client` that refuses redirects and applies an optional global timeout.
pub(crate) fn build_no_redirect_client(
    timeout: Option<Duration>,
) -> Result<reqwest::Client, reqwest::Error> {
    let mut builder = reqwest::Client::builder().redirect(Policy::none());
    if let Some(duration) = timeout {
        builder = builder.timeout(duration);
    }
    builder.build()
}

/// Reads at most `max_bytes` from `resp`, either truncating or returning an error on overflow.
pub(crate) async fn read_bounded_body(
    mut resp: reqwest::Response,
    max_bytes: usize,
    truncate: bool,
) -> Result<Vec<u8>, io::Error> {
    if !truncate
        && resp
            .content_length()
            .is_some_and(|len| len > max_bytes as u64)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("response body exceeded {max_bytes} byte limit"),
        ));
    }
    let mut buf = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|err| io::Error::other(err.without_url()))?
    {
        let remaining = max_bytes.saturating_sub(buf.len());
        if chunk.len() > remaining {
            if truncate {
                buf.extend_from_slice(&chunk[..remaining]);
                break;
            }
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("response body exceeded {max_bytes} byte limit"),
            ));
        }
        buf.extend_from_slice(&chunk);
        if truncate && buf.len() >= max_bytes {
            break;
        }
    }
    Ok(buf)
}

/// Reads a bounded error excerpt and maps a non-2xx HTTP status to a Temporal activity error.
pub(crate) async fn classify_http_error(op: &str, resp: reqwest::Response) -> ActivityError {
    let status = resp.status();
    let body_bytes = read_bounded_body(resp, MAX_ERROR_BODY_BYTES, true)
        .await
        .unwrap_or_default();
    let body = String::from_utf8_lossy(&body_bytes);
    let excerpt = truncate_utf8(body.trim(), MAX_ERROR_BODY_BYTES);
    let detail = format!("{op} returned HTTP {status}: {excerpt}");
    let is_non_retryable = status.is_client_error()
        && !matches!(
            status,
            StatusCode::REQUEST_TIMEOUT | StatusCode::TOO_MANY_REQUESTS
        );
    if is_non_retryable {
        non_retryable_invalid(detail)
    } else {
        ActivityError::from(io::Error::other(detail))
    }
}

/// Builds a non-retryable `InvalidInput` Temporal application failure.
pub(crate) fn non_retryable_invalid(detail: String) -> ActivityError {
    ActivityError::application(
        ApplicationFailure::builder(io::Error::other(detail))
            .type_name(ERR_TYPE_INVALID_INPUT.to_string())
            .non_retryable(true)
            .build(),
    )
}

#[cfg(test)]
pub(crate) mod test_http {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::sync::oneshot;

    const MAX_TEST_HEADER_BYTES: usize = 64 * 1024;

    /// Reads HTTP/1.1 headers through `\r\n\r\n`, drains `Content-Length`, and returns the request line.
    pub(crate) async fn drain_http_request(sock: &mut TcpStream) -> Option<String> {
        let mut raw = Vec::new();
        let mut chunk = [0u8; 4096];
        let end = loop {
            if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos + 4;
            }
            if raw.len() >= MAX_TEST_HEADER_BYTES {
                return None;
            }
            match sock.read(&mut chunk).await {
                Ok(0) | Err(_) => return None,
                Ok(n) => raw.extend_from_slice(&chunk[..n]),
            }
        };
        let head = String::from_utf8_lossy(&raw[..end]);
        let first_line = head.lines().next().unwrap_or("").to_string();
        let content_length = head
            .lines()
            .filter_map(|line| {
                let (name, val) = line.split_once(':')?;
                name.trim()
                    .eq_ignore_ascii_case("content-length")
                    .then(|| val.trim().parse::<usize>().ok())?
            })
            .next()
            .unwrap_or(0);
        let mut received_body = raw.len().saturating_sub(end);
        while received_body < content_length {
            match sock.read(&mut chunk).await {
                Ok(0) | Err(_) => break,
                Ok(n) => received_body += n,
            }
        }
        Some(first_line)
    }

    /// Serves one HTTP/1.1 response after reading full headers and draining `Content-Length`.
    pub(crate) async fn serve_one(
        status_line: &'static str,
        body: &'static str,
    ) -> (String, oneshot::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = oneshot::channel();
        tokio::spawn(async move {
            if let Ok((mut sock, _)) = listener.accept().await {
                if let Some(first_line) = drain_http_request(&mut sock).await {
                    let _ = tx.send(first_line);
                }
                let resp = format!(
                    "HTTP/1.1 {status_line}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.shutdown().await;
            }
        });
        (format!("http://{addr}"), rx)
    }
}

#[cfg(test)]
mod tests {
    use tokio::io::AsyncWriteExt as _;
    use tokio::net::TcpListener;

    use super::*;
    use crate::internal_http::test_http::drain_http_request;

    async fn serve_raw(raw_response: &'static [u8]) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            if let Ok((mut sock, _)) = listener.accept().await {
                let _ = drain_http_request(&mut sock).await;
                let _ = sock.write_all(raw_response).await;
                let _ = sock.shutdown().await;
            }
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn read_bounded_body_enforces_limits_and_truncation() {
        let client = build_no_redirect_client(Some(Duration::from_secs(5))).unwrap();

        let cl_url = serve_raw(
            b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\n0123456789",
        )
        .await;
        let cl_resp = client.get(&cl_url).send().await.unwrap();
        let cl_err = read_bounded_body(cl_resp, 8, false).await.unwrap_err();
        assert_eq!(cl_err.kind(), io::ErrorKind::InvalidData);
        assert!(cl_err.to_string().contains("exceeded 8 byte limit"));

        let chunked_raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n5\r\nhello\r\n5\r\nworld\r\n0\r\n\r\n";
        let chunked_url = serve_raw(chunked_raw).await;
        let chunked_err = client.get(&chunked_url).send().await.unwrap();
        let chunked_overflow = read_bounded_body(chunked_err, 8, false).await.unwrap_err();
        assert_eq!(chunked_overflow.kind(), io::ErrorKind::InvalidData);
        assert!(
            chunked_overflow
                .to_string()
                .contains("exceeded 8 byte limit")
        );

        let chunked_trunc_url = serve_raw(chunked_raw).await;
        let chunked_trunc = client.get(&chunked_trunc_url).send().await.unwrap();
        assert_eq!(
            read_bounded_body(chunked_trunc, 7, true).await.unwrap(),
            b"hellowo"
        );
    }
}
