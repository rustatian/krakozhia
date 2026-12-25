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

pub mod anchors;
pub mod audits;
pub mod kb;
pub mod migrate;
pub mod reviews;
pub mod skills;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
pub mod workspace;

pub use anchors::{NormalizedFinding, anchor_and_normalize_finding, verify_finding_anchor};
pub use audits::{
    AuditTransitionResult, CommitNodeResultParams, CreateAuditResult, PendingAuditWakeup,
    RecordNodeFailureParams, RecordedPrompt, ResetAuditRunResult, StoredPromptRecord,
};
pub use reviews::ReviewWatchState;
pub use skills::{SkillFilter, StoredSkill, UpsertSkillMetadataParams};

pub(crate) const MAX_CODE_REFERENCES: usize = 12;
pub(crate) const MAX_REFERENCE_SNIPPET_BYTES: usize = 8 * 1024;
const MAX_AUDIT_NODE_KEY_LEN: usize = 64;
const MAX_AUDIT_ERROR_CHARS: usize = 800;
const MAX_SNIPPET_LINES: usize = 30;
const MAX_SNIPPET_BYTES: usize = 4096;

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

/// Shared PostgreSQL connection pool wrapper for reviews, audits, skills, and KB.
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

pub(crate) struct ResolvedNode {
    pub(crate) node_key: String,
    pub(crate) reviewer: String,
}

pub(crate) fn api_err(err: ApiError) -> StoreError {
    match err.code {
        ErrorCode::InvalidArgument => StoreError::InvalidArgument(err.message),
        ErrorCode::NotFound => StoreError::NotFound(err.message),
        ErrorCode::Conflict => StoreError::Conflict(err.message),
        _ => StoreError::Other(err.message),
    }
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

pub(crate) fn normalize_repo_full_name(raw: &str) -> String {
    let trimmed = raw.trim();
    let clean = trimmed.strip_suffix(".git").unwrap_or(trimmed);
    let Some((owner, repo)) = clean.split_once('/') else {
        return String::new();
    };
    if is_safe_repo_segment(owner) && is_safe_repo_segment(repo) {
        format!("{owner}/{repo}")
    } else {
        String::new()
    }
}

fn is_safe_repo_segment(seg: &str) -> bool {
    !seg.is_empty()
        && seg != "."
        && seg != ".."
        && seg
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

pub(crate) fn normalize_node_key(raw: &str) -> Result<String, StoreError> {
    let clean = raw.trim().to_ascii_lowercase();
    if clean.is_empty() || clean.len() > MAX_AUDIT_NODE_KEY_LEN {
        return Err(StoreError::InvalidArgument(format!(
            "invalid node key \"{raw}\""
        )));
    }
    if !clean
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b':' | b'-' | b'_'))
    {
        return Err(StoreError::InvalidArgument(format!(
            "invalid node key \"{raw}\""
        )));
    }
    Ok(clean)
}

pub(crate) fn resolve_node_key_and_reviewer(
    raw_node_key: &str,
    raw_reviewer: &str,
) -> Result<ResolvedNode, StoreError> {
    let node_key = if raw_node_key.trim().is_empty() {
        let rev = raw_reviewer.trim().to_ascii_lowercase();
        match rev.as_str() {
            "codex" => "codex:full".to_string(),
            "agy" => "agy:general".to_string(),
            other => normalize_node_key(other)?,
        }
    } else {
        normalize_node_key(raw_node_key)?
    };
    let reviewer = if node_key == "codex"
        || node_key.starts_with("codex:")
        || raw_reviewer.trim().eq_ignore_ascii_case("codex")
    {
        "codex".to_string()
    } else {
        "agy".to_string()
    };
    Ok(ResolvedNode { node_key, reviewer })
}

pub(crate) fn sanitize_audit_error(raw: &str) -> String {
    let redacted = redact_error(raw, MAX_AUDIT_ERROR_CHARS);
    redacted.trim().to_string()
}

pub(crate) fn scan_labeled_secrets(label: &str, text: &str) -> Result<(), StoreError> {
    if let Some(found) = scan_secrets(text) {
        return Err(StoreError::InvalidArgument(format!(
            "{label} appears to contain a secret ({})",
            found.rule
        )));
    }
    Ok(())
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

pub(crate) fn split_lines(content: &str) -> Vec<&str> {
    if content.is_empty() {
        return Vec::new();
    }
    content
        .strip_suffix('\n')
        .unwrap_or(content)
        .split('\n')
        .collect()
}

pub(crate) fn count_lines(content: &str) -> usize {
    split_lines(content).len()
}

pub(crate) fn extract_line_snippet(content: &str, start_line: i32, end_line: i32) -> String {
    let lines = split_lines(content);
    if lines.is_empty() || start_line < 1 {
        return String::new();
    }
    let start_idx = (start_line as usize).saturating_sub(1).min(lines.len() - 1);
    let end_idx = (end_line.max(start_line) as usize)
        .min(lines.len())
        .min(start_idx + MAX_SNIPPET_LINES);
    let mut joined = lines[start_idx..end_idx].join("\n");
    if joined.len() > MAX_SNIPPET_BYTES {
        let mut cut = MAX_SNIPPET_BYTES;
        while !joined.is_char_boundary(cut) {
            cut -= 1;
        }
        joined.truncate(cut);
    }
    joined
}
