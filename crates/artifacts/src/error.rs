//! Error types for RustFS artifact storage, keys, and archive codecs.

use thiserror::Error;

/// Errors returned by artifact storage, key validation, and archive codecs.
#[derive(Debug, Error)]
pub enum ArtifactError {
    #[error("artifact store config error: {0}")]
    Config(String),
    #[error("invalid artifact key: {0}")]
    InvalidKey(String),
    #[error("invalid relative path: {0}")]
    InvalidPath(String),
    #[error("archive limit exceeded: {0}")]
    ArchiveLimit(String),
    #[error("artifact not found: {0}")]
    NotFound(String),
    #[error("artifact already exists: {0}")]
    AlreadyExists(String),
    #[error("object store error: {0}")]
    ObjectStore(#[from] object_store::Error),
    #[error("artifact io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("artifact json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("artifact worker task failed: {0}")]
    Join(#[from] tokio::task::JoinError),
}
