use krakozhia_api::error::{ApiError as SharedApiError, ErrorCode};
use krakozhia_api::types::MAX_HTTP_BODY_BYTES;
use thiserror::Error;

/// Errors returned by the `ktui` HTTP/SSE client and URL resolver.
#[derive(Debug, Error)]
pub enum ApiError {
    #[error("invalid server url: {0}")]
    InvalidUrl(String),
    #[error("HTTP {status}: {message}")]
    Http {
        status: u16,
        code: Option<ErrorCode>,
        message: String,
    },
    #[error("response body exceeds {MAX_HTTP_BODY_BYTES} bytes")]
    ResponseTooLarge,
    #[error("transport error: {0}")]
    Transport(#[from] reqwest::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("stream error: {0}")]
    Stream(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

impl ApiError {
    /// Returns true when retrying the HTTP request or SSE stream after backoff is appropriate.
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
            Self::InvalidUrl(_) | Self::ResponseTooLarge | Self::Json(_) | Self::Io(_) => false,
        }
    }
}

impl From<SharedApiError> for ApiError {
    fn from(err: SharedApiError) -> Self {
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
