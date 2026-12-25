//! Hybrid vector, FTS, and trigram RRF search over knowledge base chunks.

use chrono::{DateTime, Utc};
use krakozhia_protocol::kb::{KB_MAX_SEARCH_LIMIT, KbDocumentKind, KbSearchHit, normalize_kb_tags};
use pgvector::Vector;
use sqlx::Row;
use sqlx::postgres::PgRow;
use uuid::Uuid;

use super::{normalize_optional_slug, require_non_empty, validate_vector};
use crate::{Store, StoreError, api_err, parse_enum};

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
    /// Runs hybrid (vector + FTS + trigram) or lexical-only RRF search.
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
}

fn decode_search_hit_row(row: PgRow) -> Result<KbSearchHit, StoreError> {
    let doc_id: Uuid = row.get("doc_id");
    let kind_raw: String = row.get("kind");
    let excerpt: String = row.get("excerpt");
    let updated_at: DateTime<Utc> = row.get("updated_at");
    Ok(KbSearchHit {
        doc_id: doc_id.to_string(),
        project_slug: row.get("project_slug"),
        kind: parse_enum(&kind_raw)?,
        title: row.get("title"),
        source_ref: row.get("source_ref"),
        tags: row.get("tags"),
        heading: row.get("heading"),
        excerpt: excerpt.trim().to_string(),
        score: row.get("score"),
        updated_at,
    })
}
