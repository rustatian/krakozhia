//! PostgreSQL storage for knowledge base projects, documents, hybrid search, and benchmarks.

use std::str::FromStr;

use chrono::{DateTime, Utc};
use krakozhia_api::kb::{
    KB_DEFAULT_LIST_LIMIT, KB_EMBEDDING_DIMENSIONS, KB_MAX_LIST_LIMIT, KB_MAX_SEARCH_LIMIT,
    KbBenchmark, KbBenchmarkComparison, KbDocumentDetail, KbDocumentKind, KbDocumentSummary,
    KbProject, KbSearchHit, ListKbDocsRequest, PatchKbProjectRequest, QueryKbBenchmarksRequest,
    QueryKbBenchmarksResponse, RecordKbBenchmarkRequest, UpsertKbProjectRequest, clamp_limit,
    compute_metric_deltas, normalize_kb_tags, validate_json_object, validate_kb_project_slug,
};
use pgvector::Vector;
use serde_json::Value;
use sqlx::postgres::PgRow;
use sqlx::{Postgres, Row, Transaction};
use uuid::Uuid;

use super::{Store, StoreError, api_err, normalize_repo_full_name, scan_labeled_secrets};

const PG_RESTRICT_VIOLATION: &str = "23001";
const PG_FOREIGN_KEY_VIOLATION: &str = "23503";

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

const LIST_DOCS_SQL: &str = "\
WITH RECURSIVE
ancestors AS (
    SELECT slug, parent_slug, ARRAY[slug] AS path
    FROM kb_projects
    WHERE slug = $1 AND $2
    UNION ALL
    SELECT p.slug, p.parent_slug, a.path || p.slug
    FROM kb_projects p
    JOIN ancestors a ON p.slug = a.parent_slug
    WHERE NOT p.slug = ANY(a.path)
),
descendants AS (
    SELECT slug, ARRAY[slug] AS path
    FROM kb_projects
    WHERE slug = $1 AND $3
    UNION ALL
    SELECT p.slug, d.path || p.slug
    FROM kb_projects p
    JOIN descendants d ON p.parent_slug = d.slug
    WHERE NOT p.slug = ANY(d.path)
),
scope_projects AS (
    SELECT $1::text AS slug WHERE $1::text IS NOT NULL
    UNION
    SELECT slug FROM ancestors
    UNION
    SELECT slug FROM descendants
)
SELECT d.id, d.project_slug, d.kind, d.title, d.source_ref, d.tags,
       d.content_sha256, d.embedding_model, d.created_at, d.updated_at
FROM kb_documents d
WHERE ($1::text IS NULL OR d.project_slug IN (SELECT slug FROM scope_projects))
  AND ($4::text IS NULL OR d.source_ref = $4::text)
  AND ($5::text IS NULL OR d.kind = $5::text)
  AND (cardinality($6::text[]) = 0 OR d.tags @> $6::text[])
ORDER BY d.updated_at DESC, d.id ASC
LIMIT $7";

const SEARCH_HYBRID_SQL: &str = "\
WITH RECURSIVE
ancestors AS (
    SELECT slug, parent_slug, ARRAY[slug] AS path
    FROM kb_projects
    WHERE slug = $2 AND $3
    UNION ALL
    SELECT p.slug, p.parent_slug, a.path || p.slug
    FROM kb_projects p
    JOIN ancestors a ON p.slug = a.parent_slug
    WHERE NOT p.slug = ANY(a.path)
),
descendants AS (
    SELECT slug, ARRAY[slug] AS path
    FROM kb_projects
    WHERE slug = $2 AND $4
    UNION ALL
    SELECT p.slug, d.path || p.slug
    FROM kb_projects p
    JOIN descendants d ON p.parent_slug = d.slug
    WHERE NOT p.slug = ANY(d.path)
),
scope_projects AS (
    SELECT $2::text AS slug WHERE $2::text IS NOT NULL
    UNION
    SELECT slug FROM ancestors
    UNION
    SELECT slug FROM descendants
),
filtered_docs AS MATERIALIZED (
    SELECT id, project_slug, kind, title, source_ref, tags, updated_at
    FROM kb_documents
    WHERE ($2::text IS NULL OR project_slug IN (SELECT slug FROM scope_projects))
      AND ($5::text IS NULL OR kind = $5::text)
      AND (cardinality($6::text[]) = 0 OR tags @> $6::text[])
),
query_ts AS (
    SELECT websearch_to_tsquery('english', $1) AS q
),
vec_raw AS MATERIALIZED (
    SELECT c.id, c.doc_id, c.chunk_index, c.heading, c.content,
           (c.embedding <=> $8::vector) AS dist
    FROM kb_chunks c
    WHERE c.embedding IS NOT NULL
      AND c.doc_id IN (SELECT id FROM filtered_docs)
    ORDER BY c.embedding <=> $8::vector ASC
    LIMIT 40
),
vec_hits AS (
    SELECT id, doc_id, chunk_index, heading, content,
           ROW_NUMBER() OVER (ORDER BY dist ASC, id ASC) AS rnk
    FROM vec_raw
),
fts_hits AS MATERIALIZED (
    SELECT c.id, c.doc_id, c.chunk_index, c.heading, c.content,
           ROW_NUMBER() OVER (
               ORDER BY ts_rank_cd(c.tsv, qt.q) DESC, c.id ASC
           ) AS rnk
    FROM kb_chunks c
    JOIN filtered_docs d ON d.id = c.doc_id
    CROSS JOIN query_ts qt
    WHERE c.tsv @@ qt.q
    ORDER BY ts_rank_cd(c.tsv, qt.q) DESC, c.id ASC
    LIMIT 40
),
trgm_hits AS (
    SELECT c.id, c.doc_id, c.chunk_index, c.heading, c.content,
           ROW_NUMBER() OVER (
               ORDER BY word_similarity($1, c.content) DESC, c.id ASC
           ) AS rnk
    FROM kb_chunks c
    JOIN filtered_docs d ON d.id = c.doc_id
    WHERE (SELECT COUNT(*) FROM fts_hits) < 10
      AND c.content %> $1
    ORDER BY word_similarity($1, c.content) DESC, c.id ASC
    LIMIT 20
),
fused AS (
    SELECT id, doc_id, chunk_index, heading, content, SUM(rrf) AS score
    FROM (
        SELECT id, doc_id, chunk_index, heading, content,
               (1.0::float8 / (60.0::float8 + rnk::float8)) AS rrf
        FROM vec_hits
        UNION ALL
        SELECT id, doc_id, chunk_index, heading, content,
               (1.0::float8 / (60.0::float8 + rnk::float8)) AS rrf
        FROM fts_hits
        UNION ALL
        SELECT id, doc_id, chunk_index, heading, content,
               (1.0::float8 / (60.0::float8 + rnk::float8)) AS rrf
        FROM trgm_hits
    ) branches
    GROUP BY id, doc_id, chunk_index, heading, content
),
deduped AS (
    SELECT doc_id, heading, content, score,
           ROW_NUMBER() OVER (PARTITION BY doc_id ORDER BY score DESC, chunk_index ASC) AS doc_rn
    FROM fused
)
SELECT d.id AS doc_id,
       d.project_slug,
       d.kind,
       d.title,
       d.source_ref,
       d.tags,
       dd.heading,
       dd.content AS excerpt,
       dd.score,
       d.updated_at
FROM deduped dd
JOIN filtered_docs d ON d.id = dd.doc_id
WHERE dd.doc_rn = 1
ORDER BY dd.score DESC, d.updated_at DESC, d.id ASC
LIMIT $7";

const SEARCH_LEXICAL_SQL: &str = "\
WITH RECURSIVE
ancestors AS (
    SELECT slug, parent_slug, ARRAY[slug] AS path
    FROM kb_projects
    WHERE slug = $2 AND $3
    UNION ALL
    SELECT p.slug, p.parent_slug, a.path || p.slug
    FROM kb_projects p
    JOIN ancestors a ON p.slug = a.parent_slug
    WHERE NOT p.slug = ANY(a.path)
),
descendants AS (
    SELECT slug, ARRAY[slug] AS path
    FROM kb_projects
    WHERE slug = $2 AND $4
    UNION ALL
    SELECT p.slug, d.path || p.slug
    FROM kb_projects p
    JOIN descendants d ON p.parent_slug = d.slug
    WHERE NOT p.slug = ANY(d.path)
),
scope_projects AS (
    SELECT $2::text AS slug WHERE $2::text IS NOT NULL
    UNION
    SELECT slug FROM ancestors
    UNION
    SELECT slug FROM descendants
),
filtered_docs AS MATERIALIZED (
    SELECT id, project_slug, kind, title, source_ref, tags, updated_at
    FROM kb_documents
    WHERE ($2::text IS NULL OR project_slug IN (SELECT slug FROM scope_projects))
      AND ($5::text IS NULL OR kind = $5::text)
      AND (cardinality($6::text[]) = 0 OR tags @> $6::text[])
),
query_ts AS (
    SELECT websearch_to_tsquery('english', $1) AS q
),
fts_hits AS MATERIALIZED (
    SELECT c.id, c.doc_id, c.chunk_index, c.heading, c.content,
           ROW_NUMBER() OVER (
               ORDER BY ts_rank_cd(c.tsv, qt.q) DESC, c.id ASC
           ) AS rnk
    FROM kb_chunks c
    JOIN filtered_docs d ON d.id = c.doc_id
    CROSS JOIN query_ts qt
    WHERE c.tsv @@ qt.q
    ORDER BY ts_rank_cd(c.tsv, qt.q) DESC, c.id ASC
    LIMIT 40
),
trgm_hits AS (
    SELECT c.id, c.doc_id, c.chunk_index, c.heading, c.content,
           ROW_NUMBER() OVER (
               ORDER BY word_similarity($1, c.content) DESC, c.id ASC
           ) AS rnk
    FROM kb_chunks c
    JOIN filtered_docs d ON d.id = c.doc_id
    WHERE (SELECT COUNT(*) FROM fts_hits) < 10
      AND c.content %> $1
    ORDER BY word_similarity($1, c.content) DESC, c.id ASC
    LIMIT 20
),
fused AS (
    SELECT id, doc_id, chunk_index, heading, content, SUM(rrf) AS score
    FROM (
        SELECT id, doc_id, chunk_index, heading, content,
               (1.0::float8 / (60.0::float8 + rnk::float8)) AS rrf
        FROM fts_hits
        UNION ALL
        SELECT id, doc_id, chunk_index, heading, content,
               (1.0::float8 / (60.0::float8 + rnk::float8)) AS rrf
        FROM trgm_hits
    ) branches
    GROUP BY id, doc_id, chunk_index, heading, content
),
deduped AS (
    SELECT doc_id, heading, content, score,
           ROW_NUMBER() OVER (PARTITION BY doc_id ORDER BY score DESC, chunk_index ASC) AS doc_rn
    FROM fused
)
SELECT d.id AS doc_id,
       d.project_slug,
       d.kind,
       d.title,
       d.source_ref,
       d.tags,
       dd.heading,
       dd.content AS excerpt,
       dd.score,
       d.updated_at
FROM deduped dd
JOIN filtered_docs d ON d.id = dd.doc_id
WHERE dd.doc_rn = 1
ORDER BY dd.score DESC, d.updated_at DESC, d.id ASC
LIMIT $7";

/// One chunk record to insert for a knowledge base document.
#[derive(Debug, Clone)]
pub struct KbChunkWrite {
    /// Zero-based sequential chunk position within the document.
    pub chunk_index: i32,
    /// Nearest Markdown heading for the chunk.
    pub heading: String,
    /// Markdown chunk content.
    pub content: String,
    /// Optional 1536-dimensional embedding vector.
    pub embedding: Option<Vec<f32>>,
}

/// Persisted document payload with precomputed chunks and embeddings.
#[derive(Debug, Clone)]
pub struct KbDocUpsertInput<'a> {
    /// Owning project slug.
    pub project_slug: String,
    /// Entry classification.
    pub kind: KbDocumentKind,
    /// Document title.
    pub title: String,
    /// Logical source reference for idempotent upsert; empty creates a new row.
    pub source_ref: String,
    /// Markdown document body.
    pub body_md: &'a str,
    /// Normalized tags.
    pub tags: Vec<String>,
    /// Hex-encoded SHA-256 hash of `body_md`.
    pub content_sha256: String,
    /// Embedding model identifier when all chunks are embedded, otherwise empty.
    pub embedding_model: String,
    /// Ordered chunk payloads replacing existing chunks for the document.
    pub chunks: Vec<KbChunkWrite>,
}

/// Minimal existing document metadata used to skip redundant re-embedding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KbExistingDocCheck {
    /// Document identifier.
    pub id: Uuid,
    /// Stored document title.
    pub title: String,
    /// Stored hex-encoded SHA-256 hash of `body_md`.
    pub content_sha256: String,
    /// Stored embedding model identifier.
    pub embedding_model: String,
}

/// Result returned after updating metadata on an unchanged knowledge base document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KbUnchangedDocResult {
    /// Updated document detail.
    pub document: KbDocumentDetail,
    /// Existing chunk count for the document.
    pub chunk_count: usize,
    /// Existing count of chunks with non-null embeddings.
    pub embedded_chunks: usize,
}

/// Parameters passed to [`Store::search_kb`].
#[derive(Debug, Clone)]
pub struct KbSearchParams {
    /// Search query text.
    pub query: String,
    /// Optional project slug scope.
    pub project_slug: Option<String>,
    /// Include ancestor projects when `project_slug` is set.
    pub include_parents: bool,
    /// Include descendant projects when `project_slug` is set.
    pub include_children: bool,
    /// Optional document kind filter.
    pub kind: Option<KbDocumentKind>,
    /// Normalized tags that matching documents must contain.
    pub tags: Vec<String>,
    /// Maximum number of deduplicated document hits to return.
    pub limit: i64,
    /// Optional query embedding vector for hybrid ranking.
    pub query_embedding: Option<Vec<f32>>,
}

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

    /// Looks up existing document metadata for `(project_slug, source_ref)` to detect unchanged saves.
    pub async fn find_kb_document_for_reembed_check(
        &self,
        project_slug: &str,
        source_ref: &str,
    ) -> Result<Option<KbExistingDocCheck>, StoreError> {
        let clean_slug = validate_kb_project_slug(project_slug).map_err(api_err)?;
        let clean_ref = source_ref.trim();
        if clean_ref.is_empty() {
            return Ok(None);
        }
        let row = sqlx::query(
            "SELECT id, title, content_sha256, embedding_model
             FROM kb_documents
             WHERE project_slug = $1 AND source_ref = $2",
        )
        .bind(&clean_slug)
        .bind(clean_ref)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|r| KbExistingDocCheck {
            id: r.get("id"),
            title: r.get("title"),
            content_sha256: r.get("content_sha256"),
            embedding_model: r.get("embedding_model"),
        }))
    }

    /// Updates metadata for an unchanged document if its guarded snapshot still matches.
    pub async fn touch_unchanged_kb_document(
        &self,
        expected: &KbExistingDocCheck,
        kind: KbDocumentKind,
        tags: &[String],
    ) -> Result<Option<KbUnchangedDocResult>, StoreError> {
        let clean_tags = normalize_kb_tags(tags).map_err(api_err)?;
        scan_tags_secrets(&clean_tags)?;

        let Some(row) = sqlx::query(
            "WITH updated AS (
                UPDATE kb_documents
                SET kind = $2, tags = $3, updated_at = NOW()
                WHERE id = $1
                  AND content_sha256 = $4
                  AND title = $5
                  AND embedding_model = $6
                RETURNING id, project_slug, kind, title, source_ref, body_md, tags,
                          content_sha256, embedding_model, created_at, updated_at
             )
             SELECT u.id, u.project_slug, u.kind, u.title, u.source_ref, u.body_md, u.tags,
                    u.content_sha256, u.embedding_model, u.created_at, u.updated_at,
                    (SELECT COUNT(*)::bigint FROM kb_chunks c WHERE c.doc_id = u.id) AS chunk_count,
                    (SELECT COUNT(*)::bigint FROM kb_chunks c
                     WHERE c.doc_id = u.id AND c.embedding IS NOT NULL) AS embedded_chunks
             FROM updated u",
        )
        .bind(expected.id)
        .bind(kind.as_str())
        .bind(&clean_tags)
        .bind(&expected.content_sha256)
        .bind(&expected.title)
        .bind(&expected.embedding_model)
        .fetch_optional(&self.pool)
        .await?
        else {
            return Ok(None);
        };

        let chunk_count_i64: i64 = row.get("chunk_count");
        let embedded_i64: i64 = row.get("embedded_chunks");
        let document = decode_document_detail_row(row)?;
        Ok(Some(KbUnchangedDocResult {
            document,
            chunk_count: usize::try_from(chunk_count_i64).unwrap_or(0),
            embedded_chunks: usize::try_from(embedded_i64).unwrap_or(0),
        }))
    }

    /// Persists a knowledge base document and replaces its chunks in a single transaction.
    pub async fn upsert_kb_document_with_chunks(
        &self,
        input: KbDocUpsertInput<'_>,
    ) -> Result<KbDocumentDetail, StoreError> {
        let project_slug = validate_kb_project_slug(&input.project_slug).map_err(api_err)?;
        let title = require_non_empty("title", &input.title)?;
        if input.body_md.trim().is_empty() {
            return Err(StoreError::InvalidArgument(
                "body_md is required".to_string(),
            ));
        }
        let source_ref = input.source_ref.trim();
        let tags = normalize_kb_tags(&input.tags).map_err(api_err)?;
        scan_labeled_secrets("title", title)?;
        scan_labeled_secrets("source_ref", source_ref)?;
        scan_tags_secrets(&tags)?;
        scan_labeled_secrets("body_md", input.body_md)?;

        for chunk in &input.chunks {
            if let Some(vec) = chunk.embedding.as_deref() {
                validate_vector(vec)?;
            }
        }

        let mut tx = self.pool.begin().await?;
        let doc_row = if !source_ref.is_empty() {
            sqlx::query(
                "INSERT INTO kb_documents (
                    project_slug, kind, title, source_ref, body_md, tags,
                    content_sha256, embedding_model
                 ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
                 ON CONFLICT (project_slug, source_ref) WHERE source_ref <> ''
                 DO UPDATE SET
                    kind = EXCLUDED.kind,
                    title = EXCLUDED.title,
                    body_md = EXCLUDED.body_md,
                    tags = EXCLUDED.tags,
                    content_sha256 = EXCLUDED.content_sha256,
                    embedding_model = EXCLUDED.embedding_model,
                    updated_at = NOW()
                 RETURNING id, project_slug, kind, title, source_ref, body_md, tags,
                           content_sha256, embedding_model, created_at, updated_at",
            )
            .bind(&project_slug)
            .bind(input.kind.as_str())
            .bind(title)
            .bind(source_ref)
            .bind(input.body_md)
            .bind(&tags)
            .bind(&input.content_sha256)
            .bind(&input.embedding_model)
            .fetch_one(&mut *tx)
            .await
        } else {
            sqlx::query(
                "INSERT INTO kb_documents (
                    project_slug, kind, title, source_ref, body_md, tags,
                    content_sha256, embedding_model
                 ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
                 RETURNING id, project_slug, kind, title, source_ref, body_md, tags,
                           content_sha256, embedding_model, created_at, updated_at",
            )
            .bind(&project_slug)
            .bind(input.kind.as_str())
            .bind(title)
            .bind(source_ref)
            .bind(input.body_md)
            .bind(&tags)
            .bind(&input.content_sha256)
            .bind(&input.embedding_model)
            .fetch_one(&mut *tx)
            .await
        }
        .map_err(|err| map_missing_project_fk(err, &project_slug))?;

        let doc_id: Uuid = doc_row.get("id");
        sqlx::query("DELETE FROM kb_chunks WHERE doc_id = $1")
            .bind(doc_id)
            .execute(&mut *tx)
            .await?;

        for chunk in input.chunks {
            let embedding = chunk.embedding.map(Vector::from);
            sqlx::query(
                "INSERT INTO kb_chunks (doc_id, chunk_index, heading, content, embedding)
                 VALUES ($1, $2, $3, $4, $5)",
            )
            .bind(doc_id)
            .bind(chunk.chunk_index)
            .bind(&chunk.heading)
            .bind(&chunk.content)
            .bind(embedding)
            .execute(&mut *tx)
            .await?;
        }

        tx.commit().await?;
        decode_document_detail_row(doc_row)
    }

    /// Returns one knowledge base document by UUID.
    pub async fn get_kb_document_by_id(&self, id: Uuid) -> Result<KbDocumentDetail, StoreError> {
        let row = sqlx::query(
            "SELECT id, project_slug, kind, title, source_ref, body_md, tags,
                    content_sha256, embedding_model, created_at, updated_at
             FROM kb_documents
             WHERE id = $1",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?
        .ok_or_else(|| StoreError::NotFound(format!("kb document \"{id}\" not found")))?;
        decode_document_detail_row(row)
    }

    /// Returns one knowledge base document by `(project_slug, source_ref)`.
    pub async fn get_kb_document_by_source_ref(
        &self,
        project_slug: &str,
        source_ref: &str,
    ) -> Result<KbDocumentDetail, StoreError> {
        let clean_slug = validate_kb_project_slug(project_slug).map_err(api_err)?;
        let clean_ref = require_non_empty("source_ref", source_ref)?;
        let row = sqlx::query(
            "SELECT id, project_slug, kind, title, source_ref, body_md, tags,
                    content_sha256, embedding_model, created_at, updated_at
             FROM kb_documents
             WHERE project_slug = $1 AND source_ref = $2",
        )
        .bind(&clean_slug)
        .bind(clean_ref)
        .fetch_optional(&self.pool)
        .await?
        .ok_or_else(|| {
            StoreError::NotFound(format!(
                "kb document with source_ref \"{clean_ref}\" in project \"{clean_slug}\" not found"
            ))
        })?;
        decode_document_detail_row(row)
    }

    /// Lists knowledge base document summaries matching optional scope and metadata filters.
    pub async fn list_kb_documents(
        &self,
        req: &ListKbDocsRequest,
    ) -> Result<Vec<KbDocumentSummary>, StoreError> {
        let project_slug = normalize_optional_slug(req.project_slug.as_deref())?;
        let source_ref = normalize_optional_trimmed(req.source_ref.as_deref());
        let kind = req.kind.map(KbDocumentKind::as_str);
        let tags = normalize_kb_tags(&req.tags).map_err(api_err)?;
        let limit =
            clamp_limit(req.limit, KB_DEFAULT_LIST_LIMIT, KB_MAX_LIST_LIMIT).map_err(api_err)?;

        let rows = sqlx::query(LIST_DOCS_SQL)
            .bind(project_slug.as_deref())
            .bind(req.include_parents)
            .bind(req.include_children)
            .bind(source_ref)
            .bind(kind)
            .bind(&tags)
            .bind(limit)
            .fetch_all(&self.pool)
            .await?;
        rows.into_iter().map(decode_document_summary_row).collect()
    }

    /// Deletes a knowledge base document and cascades to its chunks.
    pub async fn delete_kb_document(&self, id: Uuid) -> Result<(), StoreError> {
        let res = sqlx::query("DELETE FROM kb_documents WHERE id = $1")
            .bind(id)
            .execute(&self.pool)
            .await?;
        if res.rows_affected() == 0 {
            return Err(StoreError::NotFound(format!(
                "kb document \"{id}\" not found"
            )));
        }
        Ok(())
    }

    /// Runs hybrid (vector + FTS + trigram) or lexical-only RRF search over knowledge base chunks.
    pub async fn search_kb(&self, params: &KbSearchParams) -> Result<Vec<KbSearchHit>, StoreError> {
        let query = require_non_empty("query", &params.query)?;
        let project_slug = normalize_optional_slug(params.project_slug.as_deref())?;
        let kind = params.kind.map(KbDocumentKind::as_str);
        let tags = normalize_kb_tags(&params.tags).map_err(api_err)?;
        if !(1..=KB_MAX_SEARCH_LIMIT).contains(&params.limit) {
            return Err(StoreError::InvalidArgument(format!(
                "limit must be between 1 and {KB_MAX_SEARCH_LIMIT}"
            )));
        }
        if let Some(vec) = params.query_embedding.as_deref() {
            validate_vector(vec)?;
        }

        let mut tx = self.pool.begin().await?;
        sqlx::query("SET LOCAL pg_trgm.word_similarity_threshold = 0.3")
            .execute(&mut *tx)
            .await?;

        let rows = if let Some(vec) = params.query_embedding.clone() {
            sqlx::query("SET LOCAL hnsw.iterative_scan = relaxed_order")
                .execute(&mut *tx)
                .await?;
            sqlx::query(SEARCH_HYBRID_SQL)
                .bind(query)
                .bind(project_slug.as_deref())
                .bind(params.include_parents)
                .bind(params.include_children)
                .bind(kind)
                .bind(&tags)
                .bind(params.limit)
                .bind(Vector::from(vec))
                .fetch_all(&mut *tx)
                .await?
        } else {
            sqlx::query(SEARCH_LEXICAL_SQL)
                .bind(query)
                .bind(project_slug.as_deref())
                .bind(params.include_parents)
                .bind(params.include_children)
                .bind(kind)
                .bind(&tags)
                .bind(params.limit)
                .fetch_all(&mut *tx)
                .await?
        };
        tx.commit().await?;
        rows.into_iter().map(decode_search_hit_row).collect()
    }

    /// Inserts a benchmark result record for a knowledge base project.
    pub async fn record_kb_benchmark(
        &self,
        req: &RecordKbBenchmarkRequest,
    ) -> Result<KbBenchmark, StoreError> {
        let project_slug = validate_kb_project_slug(&req.project_slug).map_err(api_err)?;
        let suite = require_non_empty("suite", &req.suite)?;
        let name = require_non_empty("name", &req.name)?;
        validate_json_object(&req.metrics_json, "metrics_json", true).map_err(api_err)?;
        validate_json_object(&req.params_json, "params_json", false).map_err(api_err)?;
        let notes_md = req.notes_md.trim();
        let commit_sha = req.commit_sha.trim();
        let branch = req.branch.trim();
        let env_label = req.env_label.trim();
        scan_labeled_secrets("suite", suite)?;
        scan_labeled_secrets("name", name)?;
        scan_labeled_secrets("commit_sha", commit_sha)?;
        scan_labeled_secrets("branch", branch)?;
        scan_labeled_secrets("env_label", env_label)?;
        scan_labeled_secrets("notes_md", notes_md)?;
        scan_json_secrets("metrics_json", &req.metrics_json)?;
        scan_json_secrets("params_json", &req.params_json)?;

        let row = sqlx::query(
            "INSERT INTO kb_benchmarks (
                project_slug, suite, name, commit_sha, branch, env_label,
                metrics_json, params_json, notes_md
             ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
             RETURNING id, project_slug, suite, name, commit_sha, branch, env_label,
                       metrics_json, params_json, notes_md, recorded_at",
        )
        .bind(&project_slug)
        .bind(suite)
        .bind(name)
        .bind(commit_sha)
        .bind(branch)
        .bind(env_label)
        .bind(sqlx::types::Json(&req.metrics_json))
        .bind(sqlx::types::Json(&req.params_json))
        .bind(notes_md)
        .fetch_one(&self.pool)
        .await
        .map_err(|err| map_missing_project_fk(err, &project_slug))?;
        decode_benchmark_row(row)
    }

    /// Queries benchmarks with optional filtering and baseline metric comparisons.
    pub async fn query_kb_benchmarks(
        &self,
        req: &QueryKbBenchmarksRequest,
    ) -> Result<QueryKbBenchmarksResponse, StoreError> {
        let project_slug = validate_kb_project_slug(&req.project_slug).map_err(api_err)?;
        let limit =
            clamp_limit(req.limit, KB_DEFAULT_LIST_LIMIT, KB_MAX_LIST_LIMIT).map_err(api_err)?;
        let suite = normalize_optional_trimmed(req.suite.as_deref());
        let name = normalize_optional_trimmed(req.name.as_deref());
        let commit_sha = normalize_optional_trimmed(req.commit_sha.as_deref());
        let env_label = normalize_optional_trimmed(req.env_label.as_deref());
        let baseline_id = normalize_optional_trimmed(req.baseline_id.as_deref());
        let baseline_commit_sha = normalize_optional_trimmed(req.baseline_commit_sha.as_deref());

        if baseline_id.is_some() && baseline_commit_sha.is_some() {
            return Err(StoreError::InvalidArgument(
                "specify at most one of baseline_id or baseline_commit_sha".to_string(),
            ));
        }

        let rows = sqlx::query(
            "SELECT id, project_slug, suite, name, commit_sha, branch, env_label,
                    metrics_json, params_json, notes_md, recorded_at
             FROM kb_benchmarks
             WHERE project_slug = $1
               AND ($2::text IS NULL OR suite = $2::text)
               AND ($3::text IS NULL OR name = $3::text)
               AND ($4::text IS NULL OR commit_sha = $4::text)
               AND ($5::text IS NULL OR env_label = $5::text)
             ORDER BY recorded_at DESC, id DESC
             LIMIT $6",
        )
        .bind(&project_slug)
        .bind(suite)
        .bind(name)
        .bind(commit_sha)
        .bind(env_label)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        let benchmarks: Vec<KbBenchmark> = rows
            .into_iter()
            .map(decode_benchmark_row)
            .collect::<Result<_, _>>()?;

        let baseline = if let Some(raw_id) = baseline_id {
            let uuid = Uuid::parse_str(raw_id).map_err(|_| {
                StoreError::InvalidArgument(format!("invalid baseline_id UUID \"{raw_id}\""))
            })?;
            let row = sqlx::query(
                "SELECT id, project_slug, suite, name, commit_sha, branch, env_label,
                        metrics_json, params_json, notes_md, recorded_at
                 FROM kb_benchmarks
                 WHERE id = $1 AND project_slug = $2",
            )
            .bind(uuid)
            .bind(&project_slug)
            .fetch_optional(&self.pool)
            .await?
            .ok_or_else(|| {
                StoreError::NotFound(format!(
                    "baseline benchmark \"{uuid}\" in project \"{project_slug}\" not found"
                ))
            })?;
            Some(decode_benchmark_row(row)?)
        } else if let Some(sha) = baseline_commit_sha {
            let row = sqlx::query(
                "SELECT id, project_slug, suite, name, commit_sha, branch, env_label,
                        metrics_json, params_json, notes_md, recorded_at
                 FROM kb_benchmarks
                 WHERE project_slug = $1
                   AND ($2::text IS NULL OR suite = $2::text)
                   AND ($3::text IS NULL OR name = $3::text)
                   AND commit_sha = $4
                   AND ($5::text IS NULL OR env_label = $5::text)
                 ORDER BY recorded_at DESC, id DESC
                 LIMIT 1",
            )
            .bind(&project_slug)
            .bind(suite)
            .bind(name)
            .bind(sha)
            .bind(env_label)
            .fetch_optional(&self.pool)
            .await?
            .ok_or_else(|| {
                StoreError::NotFound(format!(
                    "baseline benchmark for commit \"{sha}\" in project \"{project_slug}\" not found"
                ))
            })?;
            Some(decode_benchmark_row(row)?)
        } else {
            None
        };

        let comparisons = match baseline.as_ref() {
            Some(base) => benchmarks
                .iter()
                .map(|bench| KbBenchmarkComparison {
                    benchmark_id: bench.id.clone(),
                    deltas: compute_metric_deltas(&base.metrics_json, &bench.metrics_json),
                })
                .collect(),
            None => Vec::new(),
        };

        Ok(QueryKbBenchmarksResponse {
            benchmarks,
            baseline,
            comparisons,
        })
    }
}

fn is_pg_code(err: &sqlx::Error, target: &str) -> bool {
    err.as_database_error()
        .and_then(|db_err| db_err.code())
        .is_some_and(|code| code == target)
}

fn map_missing_project_fk(err: sqlx::Error, project_slug: &str) -> StoreError {
    if is_pg_code(&err, PG_FOREIGN_KEY_VIOLATION) {
        StoreError::NotFound(format!("kb project \"{project_slug}\" not found"))
    } else {
        StoreError::Database(err)
    }
}

fn require_non_empty<'a>(field: &str, raw: &'a str) -> Result<&'a str, StoreError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(StoreError::InvalidArgument(format!("{field} is required")));
    }
    Ok(trimmed)
}

fn normalize_optional_trimmed(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|s| !s.is_empty())
}

fn normalize_optional_slug(raw: Option<&str>) -> Result<Option<String>, StoreError> {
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

fn scan_json_secrets(label: &str, value: &Value) -> Result<(), StoreError> {
    let encoded = serde_json::to_string(value)?;
    scan_labeled_secrets(label, &encoded)
}

fn validate_vector(vec: &[f32]) -> Result<(), StoreError> {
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

fn decode_document_summary_row(row: PgRow) -> Result<KbDocumentSummary, StoreError> {
    let id: Uuid = row.get("id");
    let kind_raw: String = row.get("kind");
    Ok(KbDocumentSummary {
        id: id.to_string(),
        project_slug: row.get("project_slug"),
        kind: KbDocumentKind::from_str(&kind_raw).map_err(api_err)?,
        title: row.get("title"),
        source_ref: row.get("source_ref"),
        tags: row.get("tags"),
        content_sha256: row.get("content_sha256"),
        embedding_model: row.get("embedding_model"),
        created_at: row.get("created_at"),
        updated_at: row.get("updated_at"),
    })
}

fn decode_document_detail_row(row: PgRow) -> Result<KbDocumentDetail, StoreError> {
    let id: Uuid = row.get("id");
    let kind_raw: String = row.get("kind");
    Ok(KbDocumentDetail {
        id: id.to_string(),
        project_slug: row.get("project_slug"),
        kind: KbDocumentKind::from_str(&kind_raw).map_err(api_err)?,
        title: row.get("title"),
        source_ref: row.get("source_ref"),
        body_md: row.get("body_md"),
        tags: row.get("tags"),
        content_sha256: row.get("content_sha256"),
        embedding_model: row.get("embedding_model"),
        created_at: row.get("created_at"),
        updated_at: row.get("updated_at"),
    })
}

fn decode_search_hit_row(row: PgRow) -> Result<KbSearchHit, StoreError> {
    let doc_id: Uuid = row.get("doc_id");
    let kind_raw: String = row.get("kind");
    let excerpt: String = row.get("excerpt");
    let updated_at: DateTime<Utc> = row.get("updated_at");
    Ok(KbSearchHit {
        doc_id: doc_id.to_string(),
        project_slug: row.get("project_slug"),
        kind: KbDocumentKind::from_str(&kind_raw).map_err(api_err)?,
        title: row.get("title"),
        source_ref: row.get("source_ref"),
        tags: row.get("tags"),
        heading: row.get("heading"),
        excerpt: excerpt.trim().to_string(),
        score: row.get("score"),
        updated_at,
    })
}

fn decode_benchmark_row(row: PgRow) -> Result<KbBenchmark, StoreError> {
    let id: Uuid = row.get("id");
    let metrics_json: sqlx::types::Json<Value> = row.get("metrics_json");
    let params_json: sqlx::types::Json<Value> = row.get("params_json");
    Ok(KbBenchmark {
        id: id.to_string(),
        project_slug: row.get("project_slug"),
        suite: row.get("suite"),
        name: row.get("name"),
        commit_sha: row.get("commit_sha"),
        branch: row.get("branch"),
        env_label: row.get("env_label"),
        metrics_json: metrics_json.0,
        params_json: params_json.0,
        notes_md: row.get("notes_md"),
        recorded_at: row.get("recorded_at"),
    })
}
