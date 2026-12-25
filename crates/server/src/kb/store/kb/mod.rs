//! PostgreSQL storage for knowledge base projects, documents, hybrid search, and benchmarks.

use krakozhia_protocol::kb::{KB_EMBEDDING_DIMENSIONS, validate_kb_project_slug};
use serde_json::Value;

use crate::{StoreError, api_err, scan_labeled_secrets};

pub mod benchmarks;
pub mod docs;
pub mod projects;
pub mod search;

pub use docs::{KbChunkWrite, KbDocUpsertInput, KbExistingDocCheck, KbUnchangedDocResult};
pub use search::KbSearchParams;

const PG_RESTRICT_VIOLATION: &str = "23001";
const PG_FOREIGN_KEY_VIOLATION: &str = "23503";

pub(crate) fn is_pg_code(err: &sqlx::Error, target: &str) -> bool {
    err.as_database_error()
        .and_then(|db_err| db_err.code())
        .is_some_and(|code| code == target)
}

pub(crate) fn map_missing_project_fk(err: sqlx::Error, project_slug: &str) -> StoreError {
    if is_pg_code(&err, PG_FOREIGN_KEY_VIOLATION) {
        StoreError::NotFound(format!("kb project \"{project_slug}\" not found"))
    } else {
        StoreError::Database(err)
    }
}

pub(crate) fn require_non_empty<'a>(field: &str, raw: &'a str) -> Result<&'a str, StoreError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(StoreError::InvalidArgument(format!("{field} is required")));
    }
    Ok(trimmed)
}

pub(crate) fn normalize_optional_trimmed(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|s| !s.is_empty())
}

pub(crate) fn normalize_optional_slug(raw: Option<&str>) -> Result<Option<String>, StoreError> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| validate_kb_project_slug(s).map_err(api_err))
        .transpose()
}

pub(crate) fn scan_tags_secrets(tags: &[String]) -> Result<(), StoreError> {
    for tag in tags {
        scan_labeled_secrets("tags", tag)?;
    }
    Ok(())
}

pub(crate) fn scan_json_secrets(label: &str, value: &Value) -> Result<(), StoreError> {
    let encoded = serde_json::to_string(value)?;
    scan_labeled_secrets(label, &encoded)
}

pub(crate) fn validate_vector(vec: &[f32]) -> Result<(), StoreError> {
    if vec.len() != KB_EMBEDDING_DIMENSIONS {
        return Err(StoreError::InvalidArgument(format!(
            "embedding dimension mismatch: got {}, expected {KB_EMBEDDING_DIMENSIONS}",
            vec.len()
        )));
    }
    if vec.iter().any(|v| !v.is_finite()) {
        return Err(StoreError::InvalidArgument(
            "embedding vector must contain only finite numbers".to_string(),
        ));
    }
    Ok(())
}
