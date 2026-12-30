//! Error types and HTTP status mapping for `krakozhia-lsp`.

use axum::http::StatusCode;
use krakozhia_artifacts::ArtifactError;
use thiserror::Error;

/// Errors produced by workspace sync, LSP sessions, diagnostics, and MCP tools.
#[derive(Debug, Error)]
pub enum LspServiceError {
    #[error("{0}")]
    InvalidArgument(String),
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    Unavailable(String),
    #[error("{0}")]
    Timeout(String),
    #[error("{0}")]
    Internal(String),
    #[error(transparent)]
    Artifact(#[from] ArtifactError),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

impl LspServiceError {
    /// Returns a low-cardinality error category label for structured logs.
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::InvalidArgument(_) => "invalid_argument",
            Self::NotFound(_) => "not_found",
            Self::Unavailable(_) => "unavailable",
            Self::Timeout(_) => "timeout",
            Self::Internal(_) => "internal",
            Self::Artifact(_) => "artifact",
            Self::Io(_) => "io",
        }
    }

    /// Returns the HTTP status code representing this error.
    pub const fn http_status(&self) -> StatusCode {
        match self {
            Self::InvalidArgument(_) => StatusCode::BAD_REQUEST,
            Self::NotFound(_) => StatusCode::NOT_FOUND,
            Self::Unavailable(_) => StatusCode::SERVICE_UNAVAILABLE,
            Self::Timeout(_) => StatusCode::GATEWAY_TIMEOUT,
            Self::Artifact(ArtifactError::InvalidKey(_) | ArtifactError::InvalidPath(_)) => {
                StatusCode::BAD_REQUEST
            }
            Self::Artifact(ArtifactError::NotFound(_)) => StatusCode::NOT_FOUND,
            Self::Artifact(_) | Self::Internal(_) | Self::Io(_) => {
                StatusCode::INTERNAL_SERVER_ERROR
            }
        }
    }

    /// Returns a client-safe error message without internal filesystem details.
    pub fn client_message(&self) -> &str {
        match self {
            Self::InvalidArgument(msg)
            | Self::NotFound(msg)
            | Self::Unavailable(msg)
            | Self::Timeout(msg) => msg.as_str(),
            Self::Artifact(ArtifactError::InvalidKey(msg) | ArtifactError::InvalidPath(msg)) => {
                msg.as_str()
            }
            Self::Artifact(ArtifactError::NotFound(_)) => "snapshot artifact not found",
            Self::Artifact(_) => "artifact storage error",
            Self::Internal(_) => "internal lsp service error",
            Self::Io(_) => "workspace filesystem error",
        }
    }
}
