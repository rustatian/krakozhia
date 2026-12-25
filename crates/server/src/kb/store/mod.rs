//! PostgreSQL and `pgvector` knowledge base store, migrations, and isolated test harness.

use krakozhia_protocol::error::{ApiError, ErrorCode};
use krakozhia_protocol::review::StoreStats;
use krakozhia_protocol::secrets::scan_secrets;
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;
use thiserror::Error;

pub mod kb;
pub mod migrate;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;

pub use kb::{
    KbChunkWrite, KbDocUpsertInput, KbExistingDocCheck, KbSearchParams, KbUnchangedDocResult,
};

/// Error returned by PostgreSQL store operations.
#[derive(Debug, Error)]
pub enum StoreError {
    /// Requested record does not exist.
    #[error("{0}")]
    NotFound(String),
    /// Caller supplied invalid input.
    #[error("{0}")]
    InvalidArgument(String),
    /// Operation conflicts with the current record state.
    #[error("{0}")]
    Conflict(String),
    /// PostgreSQL driver or query error.
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),
    /// JSON encoding or decoding error.
    #[error("serialization error: {0}")]
    Serialization(#[from] serde_json::Error),
    /// Other unexpected store error.
    #[error("{0}")]
    Other(String),
}

impl StoreError {
    /// Converts a store error to a structured HTTP API error without exposing SQL internals.
    pub fn to_api_error(&self) -> ApiError {
        match self {
            Self::NotFound(msg) => ApiError::not_found(msg.clone()),
            Self::InvalidArgument(msg) => ApiError::invalid_argument(msg.clone()),
            Self::Conflict(msg) => ApiError::conflict(msg.clone()),
            Self::Database(_) => ApiError::internal("database error"),
            Self::Serialization(_) => ApiError::internal("serialization error"),
            Self::Other(msg) => ApiError::internal(msg.clone()),
        }
    }
}

/// Shared PostgreSQL connection pool wrapper for the 4 knowledge base tables.
#[derive(Clone)]
pub struct Store {
    pool: PgPool,
}

impl Store {
    /// Opens a PostgreSQL connection pool from `dsn`.
    pub async fn connect(dsn: &str) -> Result<Self, StoreError> {
        let pool = PgPoolOptions::new()
            .max_connections(16)
            .connect(dsn)
            .await?;
        Ok(Self { pool })
    }

    /// Wraps an existing PostgreSQL connection pool.
    pub fn from_pool(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Returns a reference to the inner PostgreSQL connection pool.
    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// Verifies database connectivity.
    pub async fn ping(&self) -> Result<(), StoreError> {
        sqlx::query("SELECT 1").execute(&self.pool).await?;
        Ok(())
    }

    /// Returns aggregate knowledge base row counts from PostgreSQL.
    pub async fn stats(&self) -> Result<StoreStats, StoreError> {
        let row = sqlx::query(
            "SELECT
                (SELECT COUNT(*) FROM kb_documents) AS kb_documents,
                (SELECT COUNT(*) FROM kb_benchmarks) AS kb_benchmarks",
        )
        .fetch_one(&self.pool)
        .await?;
        Ok(StoreStats {
            reviews: 0,
            kb_documents: sqlx::Row::get(&row, "kb_documents"),
            kb_benchmarks: sqlx::Row::get(&row, "kb_benchmarks"),
        })
    }
}

/// Converts a protocol `ApiError` into the matching `StoreError` variant.
pub fn api_err(err: ApiError) -> StoreError {
    match err.code {
        ErrorCode::InvalidArgument => StoreError::InvalidArgument(err.message),
        ErrorCode::NotFound => StoreError::NotFound(err.message),
        ErrorCode::Conflict => StoreError::Conflict(err.message),
        _ => StoreError::Other(err.message),
    }
}

/// Parses a string into a protocol enum implementing `FromStr<Err = ApiError>`.
pub(crate) fn parse_enum<T>(raw: &str) -> Result<T, StoreError>
where
    T: std::str::FromStr<Err = ApiError>,
{
    raw.parse().map_err(api_err)
}

/// Scans `text` for credentials and returns a labeled `InvalidArgument` error on match.
pub fn scan_labeled_secrets(label: &str, text: &str) -> Result<(), StoreError> {
    if let Some(found) = scan_secrets(text) {
        return Err(StoreError::InvalidArgument(format!(
            "{label} appears to contain a secret ({})",
            found.rule
        )));
    }
    Ok(())
}
