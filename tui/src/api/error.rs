use thiserror::Error;
use tonic::Code;

/// Errors returned by the TUI gRPC API client and URL resolver.
#[derive(Debug, Error)]
pub enum ApiError {
    #[error("invalid grpc url: {0}")]
    InvalidUrl(String),
    #[error("transport error: {0}")]
    Transport(String),
    #[error("rpc failed ({code}): {message}")]
    Status { code: Code, message: String },
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

impl ApiError {
    /// Returns true when retrying the RPC or stream after backoff is appropriate.
    pub fn is_retryable(&self) -> bool {
        match self {
            Self::Transport(_) => true,
            Self::Status { code, .. } => matches!(
                code,
                Code::Unavailable
                    | Code::DeadlineExceeded
                    | Code::Aborted
                    | Code::Unknown
                    | Code::Internal
            ),
            Self::InvalidUrl(_) | Self::Io(_) => false,
        }
    }
}

impl From<tonic::Status> for ApiError {
    fn from(status: tonic::Status) -> Self {
        Self::Status {
            code: status.code(),
            message: status.message().to_string(),
        }
    }
}

impl From<tonic::transport::Error> for ApiError {
    fn from(err: tonic::transport::Error) -> Self {
        Self::Transport(err.to_string())
    }
}
