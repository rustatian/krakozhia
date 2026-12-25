//! PostgreSQL and `pgvector` repositories, migrations, and shared test harness.

use std::collections::BTreeSet;

use krakozhia_protocol::error::{ApiError, ErrorCode};
use krakozhia_protocol::finding::ReviewFindingReference;
use krakozhia_protocol::review::StoreStats;
use krakozhia_protocol::secrets::{redact_error, scan_secrets};
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;
use thiserror::Error;
use uuid::Uuid;

pub mod kb;
pub mod migrate;
pub mod reviews;
pub mod skills;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
pub mod workspace;

pub use reviews::{
    AuditTransitionResult, CreateAuditResult, DeletedReviewArtifacts, MarkFindingsFixedResult,
    NewRevisionParams, PendingAuditWakeup, RecordedPrompt, ResetStepResult, ReviewState,
    ReviewWatchState, SaveAuditResultInput, SavePlanResult, SaveStepResult, SaveSynthesisResult,
    StepFindingRecord, StoredAudit, StoredPromptRecord, StoredRevision,
};
pub use skills::{
    SkillFilter, StoredSkill, UpsertSkillMetadataParams, UpsertSkillOutcome,
    ValidatedSkillMetadata, validate_skill_metadata_inputs,
};

const MAX_CODE_REFERENCES: usize = 12;
const MAX_REFERENCE_SNIPPET_BYTES: usize = 8 * 1024;
const MAX_AUDIT_ERROR_CHARS: usize = 800;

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

/// Shared PostgreSQL connection pool wrapper for JSONB reviews, skills, and KB.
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

    /// Returns aggregate row counts from PostgreSQL.
    pub async fn stats(&self) -> Result<StoreStats, StoreError> {
        let row = sqlx::query(
            "SELECT
                (SELECT COUNT(*) FROM reviews) AS reviews,
                (SELECT COUNT(*) FROM kb_documents) AS kb_documents,
                (SELECT COUNT(*) FROM kb_benchmarks) AS kb_benchmarks",
        )
        .fetch_one(&self.pool)
        .await?;
        Ok(StoreStats {
            reviews: sqlx::Row::get(&row, "reviews"),
            kb_documents: sqlx::Row::get(&row, "kb_documents"),
            kb_benchmarks: sqlx::Row::get(&row, "kb_benchmarks"),
        })
    }
}

/// Formats a canonical review URL from an optional public base URL and review identifier.
pub fn format_review_url(public_url: &str, review_id: &str) -> String {
    let base = public_url.trim().trim_end_matches('/');
    format!("{base}/reviews/{review_id}")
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

pub(crate) fn parse_enum<T>(raw: &str) -> Result<T, StoreError>
where
    T: std::str::FromStr<Err = ApiError>,
{
    raw.parse().map_err(api_err)
}

pub(crate) fn generate_prefixed_id(prefix: &str) -> String {
    let hex_id = Uuid::new_v4().simple().to_string();
    format!("{prefix}{}", &hex_id[..16])
}

pub(crate) fn validate_project_name(raw: &str) -> Result<String, StoreError> {
    let clean = raw.trim();
    if clean.is_empty() {
        return Err(StoreError::InvalidArgument(
            "project name is required".to_string(),
        ));
    }
    if clean
        .chars()
        .any(|c| matches!(c, '/' | '#' | ' ' | '\t' | '\r' | '\n'))
    {
        return Err(StoreError::InvalidArgument(format!(
            "project name \"{clean}\" cannot contain '/', '#', or whitespace"
        )));
    }
    Ok(clean.to_string())
}

pub(crate) fn normalize_project(raw: &str) -> Result<String, StoreError> {
    let clean = raw.trim();
    if clean.is_empty() || clean.eq_ignore_ascii_case("general") {
        return Ok(String::new());
    }
    validate_project_name(clean)
}

pub(crate) fn normalize_review_path(raw: &str) -> Result<String, StoreError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(StoreError::InvalidArgument(
            "file path is required".to_string(),
        ));
    }
    if trimmed.contains('\0') || trimmed.contains('\\') {
        return Err(StoreError::InvalidArgument(format!(
            "invalid file path \"{raw}\""
        )));
    }
    if trimmed.starts_with('/') {
        return Err(StoreError::InvalidArgument(format!(
            "file path \"{raw}\" must be repository-relative"
        )));
    }
    let mut stack = Vec::new();
    for seg in trimmed.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            if stack.pop().is_none() {
                return Err(StoreError::InvalidArgument(format!(
                    "invalid relative file path \"{raw}\""
                )));
            }
            continue;
        }
        stack.push(seg);
    }
    if stack.is_empty() {
        return Err(StoreError::InvalidArgument(format!(
            "invalid relative file path \"{raw}\""
        )));
    }
    Ok(stack.join("/"))
}

pub(crate) fn sanitize_audit_error(raw: &str) -> String {
    redact_error(raw, MAX_AUDIT_ERROR_CHARS).trim().to_string()
}

pub(crate) fn normalize_code_references(
    refs: &[ReviewFindingReference],
) -> Result<Vec<ReviewFindingReference>, StoreError> {
    let mut out = Vec::with_capacity(refs.len().min(MAX_CODE_REFERENCES));
    for item in refs.iter().take(MAX_CODE_REFERENCES) {
        let file_path = item.file_path.trim();
        if file_path.is_empty() {
            continue;
        }
        let clean_path = normalize_review_path(file_path)?;
        let mut snippet = item.snippet.clone();
        if snippet.len() > MAX_REFERENCE_SNIPPET_BYTES {
            let mut cut = MAX_REFERENCE_SNIPPET_BYTES;
            while !snippet.is_char_boundary(cut) {
                cut -= 1;
            }
            snippet.truncate(cut);
        }
        let start_line = item.start_line.max(0);
        let end_line = if item.end_line > 0 {
            item.end_line.max(start_line)
        } else {
            start_line
        };
        out.push(ReviewFindingReference {
            file_path: clean_path,
            symbol: item.symbol.trim().to_string(),
            start_line,
            end_line,
            snippet,
        });
    }
    Ok(out)
}

pub(crate) fn normalize_string_list(values: &[String]) -> Vec<String> {
    let mut seen = BTreeSet::new();
    for raw in values {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            seen.insert(trimmed.to_string());
        }
    }
    seen.into_iter().collect()
}
