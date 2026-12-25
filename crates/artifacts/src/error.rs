//! Error types for RustFS artifact storage, keys, and archive operations.

use thiserror::Error;

/// Errors returned by artifact storage, key validation, and archive codecs.
#[derive(Debug, Error)]
pub enum ArtifactError {
    /// Invalid or missing S3 configuration.
    #[error("artifact store config error: {0}")]
    Config(String),
    /// Invalid S3 object key or path token.
    #[error("invalid artifact key: {0}")]
    InvalidKey(String),
    /// Unsafe or invalid relative path inside an archive or workspace.
    #[error("invalid relative path: {0}")]
    InvalidPath(String),
    /// Archive exceeded entry count, file size, or total size limits.
    #[error("archive limit exceeded: {0}")]
    ArchiveLimit(String),
    /// Requested artifact object does not exist.
    #[error("artifact not found: {0}")]
    NotFound(String),
    /// Conditional create failed because the artifact key already exists.
    #[error("artifact already exists: {0}")]
    AlreadyExists(String),
    /// Underlying object store failure.
    #[error("object store error: {0}")]
    ObjectStore(#[from] object_store::Error),
    /// Filesystem or compression I/O failure.
    #[error("artifact io error: {0}")]
    Io(#[from] std::io::Error),
    /// JSON serialization or deserialization failure.
    #[error("artifact json error: {0}")]
    Json(#[from] serde_json::Error),
    /// Blocking task panicked or was cancelled.
    #[error("artifact worker task failed: {0}")]
    Join(#[from] tokio::task::JoinError),
}

impl ArtifactError {
    /// Returns true when the error represents a missing object.
    pub fn is_not_found(&self) -> bool {
        matches!(
            self,
            Self::NotFound(_) | Self::ObjectStore(object_store::Error::NotFound { .. })
        )
    }

    /// Returns true when conditional creation rejected an existing key.
    pub fn is_already_exists(&self) -> bool {
        matches!(
            self,
            Self::AlreadyExists(_) | Self::ObjectStore(object_store::Error::AlreadyExists { .. })
        )
    }
}
