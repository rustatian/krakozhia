//! PostgreSQL storage for knowledge base projects, documents, hybrid search, and benchmarks.

use krakozhia_protocol::kb::{KB_EMBEDDING_DIMENSIONS, validate_kb_project_slug};

use crate::store::{StoreError, api_err};

/// Prepends the recursive `scope_projects` CTE expecting `$1 = project_slug`, `$2 = include_parents`, `$3 = include_children`.
macro_rules! with_project_scope_cte {
    ($($body:expr),+ $(,)?) => {
        concat!(
            "WITH RECURSIVE\n\
             ancestors AS (\n\
                 SELECT slug, parent_slug, ARRAY[slug] AS path\n\
                 FROM kb_projects\n\
                 WHERE slug = $1 AND $2\n\
                 UNION ALL\n\
                 SELECT p.slug, p.parent_slug, a.path || p.slug\n\
                 FROM kb_projects p\n\
                 JOIN ancestors a ON p.slug = a.parent_slug\n\
                 WHERE NOT p.slug = ANY(a.path)\n\
             ),\n\
             descendants AS (\n\
                 SELECT slug, ARRAY[slug] AS path\n\
                 FROM kb_projects\n\
                 WHERE slug = $1 AND $3\n\
                 UNION ALL\n\
                 SELECT p.slug, d.path || p.slug\n\
                 FROM kb_projects p\n\
                 JOIN descendants d ON p.parent_slug = d.slug\n\
                 WHERE NOT p.slug = ANY(d.path)\n\
             ),\n\
             scope_projects AS (\n\
                 SELECT $1::text AS slug WHERE $1::text IS NOT NULL\n\
                 UNION\n\
                 SELECT slug FROM ancestors\n\
                 UNION\n\
                 SELECT slug FROM descendants\n\
             )\n",
            $($body),+
        )
    };
}

mod benchmarks;
mod docs;
mod projects;
mod search;

pub use docs::{KbChunkWrite, KbDocUpsertInput, KbExistingDocCheck, KbUnchangedDocResult};
pub(crate) use projects::{find_kb_project_slug_by_repo_tx, lock_kb_projects_tx};
pub use search::KbSearchParams;

const PG_FOREIGN_KEY_VIOLATION: &str = "23503";

pub(crate) fn map_missing_project_fk(err: sqlx::Error, project_slug: &str) -> StoreError {
    let is_fk_violation = err
        .as_database_error()
        .and_then(|db_err| db_err.code())
        .is_some_and(|code| code == PG_FOREIGN_KEY_VIOLATION);
    if is_fk_violation {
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
    normalize_optional_trimmed(raw)
        .map(|s| validate_kb_project_slug(s).map_err(api_err))
        .transpose()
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
