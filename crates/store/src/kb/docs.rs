//! Knowledge base document and chunk persistence.

use krakozhia_protocol::kb::{
    KB_DEFAULT_LIST_LIMIT, KB_MAX_LIST_LIMIT, KbDocumentDetail, KbDocumentKind, KbDocumentSummary,
    ListKbDocsRequest, clamp_limit, normalize_kb_tags, validate_kb_project_slug,
};
use pgvector::Vector;
use sqlx::Row;
use sqlx::postgres::PgRow;
use uuid::Uuid;

use super::{
    map_missing_project_fk, normalize_optional_slug, normalize_optional_trimmed, require_non_empty,
    scan_tags_secrets, validate_vector,
};
use crate::{Store, StoreError, api_err, parse_enum, scan_labeled_secrets};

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

impl Store {
    /// Looks up existing document metadata for `(project_slug, source_ref)`.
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
        Ok(Some(KbUnchangedDocResult {
            document: decode_document_detail_row(row)?,
            chunk_count: usize::try_from(chunk_count_i64).unwrap_or(0),
            embedded_chunks: usize::try_from(embedded_i64).unwrap_or(0),
        }))
    }

    /// Persists a knowledge base document and replaces its chunks in one transaction.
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
}

fn decode_document_summary_row(row: PgRow) -> Result<KbDocumentSummary, StoreError> {
    let id: Uuid = row.get("id");
    let kind_raw: String = row.get("kind");
    Ok(KbDocumentSummary {
        id: id.to_string(),
        project_slug: row.get("project_slug"),
        kind: parse_enum(&kind_raw)?,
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
        kind: parse_enum(&kind_raw)?,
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
