//! Unified error type for `krakozhia-client` HTTP and SSE operations.

use krakozhia_protocol::error::{ApiError as ProtocolApiError, ErrorCode};
use krakozhia_protocol::review::MAX_HTTP_BODY_BYTES;
use thiserror::Error;

/// Errors returned by HTTP, JSON, URL, and SSE operations against `krakozhia-server`.
#[derive(Debug, Error)]
pub enum ClientError {
    /// Endpoint or healthcheck URL failed validation.
    #[error("invalid server url: {0}")]
    InvalidUrl(String),
    /// Server returned a non-success HTTP status.
    #[error("HTTP {status}: {message}")]
    Http {
        /// HTTP status code.
        status: u16,
        /// Optional structured API error code.
        code: Option<ErrorCode>,
        /// Redacted error message.
        message: String,
    },
    /// Response body exceeded the 64 MiB safety cap.
    #[error("response body exceeds {MAX_HTTP_BODY_BYTES} bytes")]
    ResponseTooLarge,
    /// Network or TLS transport failure.
    #[error("transport error: {0}")]
    Transport(#[from] reqwest::Error),
    /// JSON decoding failure.
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    /// SSE stream error.
    #[error("stream error: {0}")]
    Stream(String),
}

impl ClientError {
    /// Returns true when retrying after backoff is appropriate.
    pub fn is_retryable(&self) -> bool {
        match self {
            Self::Transport(_) | Self::Stream(_) => true,
            Self::Http { status, code, .. } => {
                if matches!(
                    code,
                    Some(ErrorCode::InvalidArgument | ErrorCode::NotFound | ErrorCode::Conflict)
                ) {
                    return false;
                }
                matches!(*status, 408 | 429 | 500..=599)
            }
            Self::InvalidUrl(_) | Self::ResponseTooLarge | Self::Json(_) => false,
        }
    }

    /// Returns true when an agent watch stream should stop immediately.
    pub fn is_permanent_watch_error(&self) -> bool {
        matches!(
            self,
            Self::Http {
                status: 400 | 401 | 403 | 404 | 409,
                ..
            } | Self::Http {
                code: Some(ErrorCode::InvalidArgument | ErrorCode::NotFound | ErrorCode::Conflict),
                ..
            }
        )
    }
}

impl From<ProtocolApiError> for ClientError {
    fn from(err: ProtocolApiError) -> Self {
        match err.code {
            ErrorCode::InvalidArgument => Self::InvalidUrl(err.message),
            _ => Self::Http {
                status: err.code.http_status(),
                code: Some(err.code),
                message: err.message,
            },
        }
    }
}
