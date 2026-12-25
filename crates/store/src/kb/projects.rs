//! Knowledge base project CRUD and cycle-safe hierarchy operations.

use krakozhia_protocol::kb::{
    KbProject, PatchKbProjectRequest, UpsertKbProjectRequest, validate_json_object,
    validate_kb_project_slug,
};
use krakozhia_protocol::review::normalize_repo_full_name;
use serde_json::Value;
use sqlx::postgres::PgRow;
use sqlx::{Postgres, Row, Transaction};

use super::{
    PG_FOREIGN_KEY_VIOLATION, PG_RESTRICT_VIOLATION, is_pg_code, normalize_optional_slug,
    require_non_empty, scan_json_secrets,
};
use crate::{Store, StoreError, api_err, scan_labeled_secrets};

const CHECK_ANCESTOR_CYCLE_SQL: &str = "\
WITH RECURSIVE ancestors AS (
    SELECT slug, parent_slug, ARRAY[slug] AS path
    FROM kb_projects
    WHERE slug = $1
    UNION ALL
    SELECT p.slug, p.parent_slug, a.path || p.slug
    FROM kb_projects p
    JOIN ancestors a ON p.slug = a.parent_slug
    WHERE NOT p.slug = ANY(a.path)
)
SELECT EXISTS (SELECT 1 FROM ancestors WHERE slug = $2)";

impl Store {
    /// Lists knowledge base projects ordered by slug, optionally filtered by `parent_slug`.
    pub async fn list_kb_projects(
        &self,
        parent_slug: Option<&str>,
    ) -> Result<Vec<KbProject>, StoreError> {
        let parent = normalize_optional_slug(parent_slug)?;
        let rows = match parent {
            Some(parent_val) => {
                sqlx::query(
                    "SELECT slug, name, parent_slug, description, repo_full_name,
                            metadata_json, created_at, updated_at
                     FROM kb_projects
                     WHERE parent_slug = $1
                     ORDER BY slug ASC",
                )
                .bind(parent_val)
                .fetch_all(&self.pool)
                .await?
            }
            None => {
                sqlx::query(
                    "SELECT slug, name, parent_slug, description, repo_full_name,
                            metadata_json, created_at, updated_at
                     FROM kb_projects
                     ORDER BY slug ASC",
                )
                .fetch_all(&self.pool)
                .await?
            }
        };
        rows.into_iter().map(decode_project_row).collect()
    }

    /// Returns one knowledge base project by slug.
    pub async fn get_kb_project(&self, slug: &str) -> Result<KbProject, StoreError> {
        let clean_slug = validate_kb_project_slug(slug).map_err(api_err)?;
        let row = sqlx::query(
            "SELECT slug, name, parent_slug, description, repo_full_name,
                    metadata_json, created_at, updated_at
             FROM kb_projects
             WHERE slug = $1",
        )
        .bind(&clean_slug)
        .fetch_optional(&self.pool)
        .await?
        .ok_or_else(|| StoreError::NotFound(format!("kb project \"{clean_slug}\" not found")))?;
        decode_project_row(row)
    }

    /// Creates or replaces a knowledge base project while rejecting invalid parents and cycles.
    pub async fn upsert_kb_project(
        &self,
        req: &UpsertKbProjectRequest,
    ) -> Result<KbProject, StoreError> {
        let slug = validate_kb_project_slug(&req.slug).map_err(api_err)?;
        let name = require_non_empty("name", &req.name)?;
        let parent_slug = normalize_optional_slug(req.parent_slug.as_deref())?;
        let description = req.description.trim();
        let repo_full_name = normalize_repo_full_name(&req.repo_full_name);
        validate_json_object(&req.metadata_json, "metadata_json", false).map_err(api_err)?;
        scan_labeled_secrets("slug", &slug)?;
        scan_labeled_secrets("name", name)?;
        scan_labeled_secrets("description", description)?;
        scan_labeled_secrets("repo_full_name", &repo_full_name)?;
        scan_json_secrets("metadata_json", &req.metadata_json)?;

        let mut tx = self.pool.begin().await?;
        acquire_hierarchy_lock(&mut tx).await?;
        if let Some(parent) = parent_slug.as_deref() {
            ensure_valid_parent(&mut tx, &slug, parent).await?;
        }

        let row = sqlx::query(
            "INSERT INTO kb_projects (
                slug, name, parent_slug, description, repo_full_name, metadata_json
            ) VALUES ($1, $2, $3, $4, $5, $6)
            ON CONFLICT (slug) DO UPDATE SET
                name = EXCLUDED.name,
                parent_slug = EXCLUDED.parent_slug,
                description = EXCLUDED.description,
                repo_full_name = EXCLUDED.repo_full_name,
                metadata_json = EXCLUDED.metadata_json,
                updated_at = NOW()
            RETURNING slug, name, parent_slug, description, repo_full_name,
                      metadata_json, created_at, updated_at",
        )
        .bind(&slug)
        .bind(name)
        .bind(parent_slug.as_deref())
        .bind(description)
        .bind(&repo_full_name)
        .bind(sqlx::types::Json(&req.metadata_json))
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        decode_project_row(row)
    }

    /// Updates selected fields on an existing knowledge base project.
    pub async fn patch_kb_project(
        &self,
        slug: &str,
        req: &PatchKbProjectRequest,
    ) -> Result<KbProject, StoreError> {
        let clean_slug = validate_kb_project_slug(slug).map_err(api_err)?;
        let mut tx = self.pool.begin().await?;
        acquire_hierarchy_lock(&mut tx).await?;

        let existing_row = sqlx::query(
            "SELECT slug, name, parent_slug, description, repo_full_name,
                    metadata_json, created_at, updated_at
             FROM kb_projects
             WHERE slug = $1
             FOR UPDATE",
        )
        .bind(&clean_slug)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| StoreError::NotFound(format!("kb project \"{clean_slug}\" not found")))?;
        let existing = decode_project_row(existing_row)?;

        let name = match req.name.as_deref() {
            Some(raw) => require_non_empty("name", raw)?.to_string(),
            None => existing.name,
        };
        let parent_slug = match &req.parent_slug {
            None => existing.parent_slug.clone(),
            Some(None) => None,
            Some(Some(raw)) => Some(validate_kb_project_slug(raw).map_err(api_err)?),
        };
        let description = match req.description.as_deref() {
            Some(raw) => raw.trim().to_string(),
            None => existing.description,
        };
        let repo_full_name = match req.repo_full_name.as_deref() {
            Some(raw) => normalize_repo_full_name(raw),
            None => existing.repo_full_name,
        };
        let metadata_json = match &req.metadata_json {
            Some(value) => {
                validate_json_object(value, "metadata_json", false).map_err(api_err)?;
                value.clone()
            }
            None => existing.metadata_json,
        };

        scan_labeled_secrets("slug", &clean_slug)?;
        scan_labeled_secrets("name", &name)?;
        scan_labeled_secrets("description", &description)?;
        scan_labeled_secrets("repo_full_name", &repo_full_name)?;
        scan_json_secrets("metadata_json", &metadata_json)?;

        if parent_slug != existing.parent_slug
            && let Some(parent) = parent_slug.as_deref()
        {
            ensure_valid_parent(&mut tx, &clean_slug, parent).await?;
        }

        let row = sqlx::query(
            "UPDATE kb_projects
             SET name = $2,
                 parent_slug = $3,
                 description = $4,
                 repo_full_name = $5,
                 metadata_json = $6,
                 updated_at = NOW()
             WHERE slug = $1
             RETURNING slug, name, parent_slug, description, repo_full_name,
                       metadata_json, created_at, updated_at",
        )
        .bind(&clean_slug)
        .bind(&name)
        .bind(parent_slug.as_deref())
        .bind(&description)
        .bind(&repo_full_name)
        .bind(sqlx::types::Json(&metadata_json))
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        decode_project_row(row)
    }

    /// Deletes a leaf knowledge base project, returning `Conflict` if child projects exist.
    pub async fn delete_kb_project(&self, slug: &str) -> Result<(), StoreError> {
        let clean_slug = validate_kb_project_slug(slug).map_err(api_err)?;
        let res = sqlx::query("DELETE FROM kb_projects WHERE slug = $1")
            .bind(&clean_slug)
            .execute(&self.pool)
            .await
            .map_err(|err| {
                if is_pg_code(&err, PG_RESTRICT_VIOLATION)
                    || is_pg_code(&err, PG_FOREIGN_KEY_VIOLATION)
                {
                    StoreError::Conflict(format!(
                        "cannot delete project \"{clean_slug}\" with child projects"
                    ))
                } else {
                    StoreError::Database(err)
                }
            })?;
        if res.rows_affected() == 0 {
            return Err(StoreError::NotFound(format!(
                "kb project \"{clean_slug}\" not found"
            )));
        }
        Ok(())
    }

    /// Verifies that the named knowledge base project exists.
    pub async fn ensure_kb_project_exists(&self, slug: &str) -> Result<(), StoreError> {
        let clean_slug = validate_kb_project_slug(slug).map_err(api_err)?;
        let (exists,): (bool,) =
            sqlx::query_as("SELECT EXISTS (SELECT 1 FROM kb_projects WHERE slug = $1)")
                .bind(&clean_slug)
                .fetch_one(&self.pool)
                .await?;
        if !exists {
            return Err(StoreError::NotFound(format!(
                "kb project \"{clean_slug}\" not found"
            )));
        }
        Ok(())
    }
}

async fn acquire_hierarchy_lock(tx: &mut Transaction<'_, Postgres>) -> Result<(), StoreError> {
    sqlx::query(
        "SELECT pg_advisory_xact_lock(hashtext('krakozhia_kb_projects_hierarchy:' || current_schema()))",
    )
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn ensure_valid_parent(
    tx: &mut Transaction<'_, Postgres>,
    slug: &str,
    parent_slug: &str,
) -> Result<(), StoreError> {
    if parent_slug == slug {
        return Err(StoreError::InvalidArgument(
            "project cannot be its own parent".to_string(),
        ));
    }
    let (exists,): (bool,) =
        sqlx::query_as("SELECT EXISTS (SELECT 1 FROM kb_projects WHERE slug = $1)")
            .bind(parent_slug)
            .fetch_one(&mut **tx)
            .await?;
    if !exists {
        return Err(StoreError::NotFound(format!(
            "parent project \"{parent_slug}\" not found"
        )));
    }
    let (creates_cycle,): (bool,) = sqlx::query_as(CHECK_ANCESTOR_CYCLE_SQL)
        .bind(parent_slug)
        .bind(slug)
        .fetch_one(&mut **tx)
        .await?;
    if creates_cycle {
        return Err(StoreError::InvalidArgument(
            "project hierarchy cycle detected".to_string(),
        ));
    }
    Ok(())
}

fn decode_project_row(row: PgRow) -> Result<KbProject, StoreError> {
    let metadata_json: sqlx::types::Json<Value> = row.get("metadata_json");
    Ok(KbProject {
        slug: row.get("slug"),
        name: row.get("name"),
        parent_slug: row.get("parent_slug"),
        description: row.get("description"),
        repo_full_name: row.get("repo_full_name"),
        metadata_json: metadata_json.0,
        created_at: row.get("created_at"),
        updated_at: row.get("updated_at"),
    })
}
