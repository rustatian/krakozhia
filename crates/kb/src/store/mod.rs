//! PostgreSQL and `pgvector` knowledge base store, migrations, and isolated test harness.

use krakozhia_protocol::error::{ApiError, ErrorCode};
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;
use thiserror::Error;

pub(crate) mod kb;
mod migrate;
pub(crate) mod reviews;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;

pub use kb::{
    KbChunkWrite, KbDocUpsertInput, KbExistingDocCheck, KbSearchParams, KbUnchangedDocResult,
};
pub use reviews::{ExistingFindingEmbedding, FindingEmbeddingUpdate, KbReviewSearchParams};

/// Aggregate row counts returned by knowledge base store stats.
#[derive(Debug, Clone, Copy)]
pub(crate) struct StoreStats {
    pub kb_documents: i64,
    pub kb_benchmarks: i64,
    pub kb_reviews: i64,
    pub kb_review_findings: i64,
}

/// Error returned by PostgreSQL store operations.
#[derive(Debug, Error)]
pub enum StoreError {
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    InvalidArgument(String),
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),
    #[error("{0}")]
    Other(String),
}

impl StoreError {
    /// Returns a client-safe error message that hides database internals.
    pub(crate) fn client_message(&self) -> &str {
        match self {
            Self::NotFound(msg) | Self::InvalidArgument(msg) | Self::Other(msg) => msg,
            Self::Database(_) => "database error",
        }
    }
}

/// Shared PostgreSQL connection pool for the 4 knowledge base tables.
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
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn from_pool(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Returns a reference to the inner PostgreSQL connection pool.
    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// Verifies database connectivity.
    pub(crate) async fn ping(&self) -> Result<(), StoreError> {
        sqlx::query("SELECT 1").execute(&self.pool).await?;
        Ok(())
    }

    /// Returns aggregate knowledge base and review history row counts from PostgreSQL.
    pub(crate) async fn stats(&self) -> Result<StoreStats, StoreError> {
        let row = sqlx::query(
            "SELECT
                (SELECT COUNT(*) FROM kb_documents) AS kb_documents,
                (SELECT COUNT(*) FROM kb_benchmarks) AS kb_benchmarks,
                (SELECT COUNT(*) FROM kb_reviews) AS kb_reviews,
                (SELECT COUNT(*) FROM kb_review_findings) AS kb_review_findings",
        )
        .fetch_one(&self.pool)
        .await?;
        Ok(StoreStats {
            kb_documents: sqlx::Row::get(&row, "kb_documents"),
            kb_benchmarks: sqlx::Row::get(&row, "kb_benchmarks"),
            kb_reviews: sqlx::Row::get(&row, "kb_reviews"),
            kb_review_findings: sqlx::Row::get(&row, "kb_review_findings"),
        })
    }
}

/// Converts a protocol `ApiError` into the matching `StoreError` variant.
pub(crate) fn api_err(err: ApiError) -> StoreError {
    match err.code {
        ErrorCode::InvalidArgument => StoreError::InvalidArgument(err.message),
        ErrorCode::NotFound => StoreError::NotFound(err.message),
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
