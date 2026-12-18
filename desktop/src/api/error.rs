use thiserror::Error;
use tonic::Code;

/// Errors returned by the desktop gRPC API client and URL normalizer.
#[derive(Debug, Clone, Error)]
pub enum ApiError {
    #[error("invalid grpc url: {0}")]
    InvalidUrl(String),
    #[error("grpc client is not configured")]
    NotConfigured,
    #[error("invalid api token metadata: {0}")]
    InvalidToken(String),
    #[error("transport error: {0}")]
    Transport(String),
    #[error("rpc failed ({code}): {message}")]
    Status { code: Code, message: String },
    #[error("response channel closed")]
    ChannelClosed,
}

impl ApiError {
    /// Returns true when authentication metadata was missing, malformed, or rejected.
    pub fn is_unauthenticated(&self) -> bool {
        matches!(
            self,
            Self::InvalidToken(_)
                | Self::Status {
                    code: Code::Unauthenticated,
                    ..
                }
        )
    }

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
            Self::InvalidUrl(_)
            | Self::NotConfigured
            | Self::InvalidToken(_)
            | Self::ChannelClosed => false,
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
