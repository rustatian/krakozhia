//! Hybrid vector, FTS, and trigram RRF search over knowledge base chunks.

use krakozhia_protocol::kb::{KB_MAX_SEARCH_LIMIT, KbDocumentKind, KbSearchHit, normalize_kb_tags};
use pgvector::Vector;
use sqlx::Row;
use sqlx::postgres::PgRow;
use uuid::Uuid;

use super::{normalize_optional_slug, require_non_empty, validate_vector};
use crate::store::{Store, StoreError, api_err, parse_enum};

macro_rules! search_sql {
    ($vec_ctes:literal, $vec_branch:literal) => {
        with_project_scope_cte!(
            ", filtered_docs AS MATERIALIZED (
                SELECT id, project_slug, kind, title, source_ref, tags, updated_at
                FROM kb_documents
                WHERE ($1::text IS NULL OR project_slug IN (SELECT slug FROM scope_projects))
                  AND ($5::text IS NULL OR kind = $5::text)
                  AND (cardinality($6::text[]) = 0 OR tags @> $6::text[])
            ),
            query_ts AS (
                SELECT websearch_to_tsquery('english', $4) AS q
            ),\n",
            $vec_ctes,
            "fts_hits AS MATERIALIZED (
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
                           ORDER BY word_similarity($4, c.content) DESC, c.id ASC
                       ) AS rnk
                FROM kb_chunks c
                JOIN filtered_docs d ON d.id = c.doc_id
                WHERE (SELECT COUNT(*) FROM fts_hits) < 10
                  AND c.content %> $4
                ORDER BY word_similarity($4, c.content) DESC, c.id ASC
                LIMIT 20
            ),
            fused AS (
                SELECT id, doc_id, chunk_index, heading, content, SUM(rrf) AS score
                FROM (\n",
            $vec_branch,
            "        SELECT id, doc_id, chunk_index, heading, content,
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
            LIMIT $7"
        )
    };
}

const SEARCH_HYBRID_SQL: &str = search_sql!(
    "vec_raw AS MATERIALIZED (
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
    ),\n",
    "        SELECT id, doc_id, chunk_index, heading, content,
                   (1.0::float8 / (60.0::float8 + rnk::float8)) AS rrf
            FROM vec_hits
            UNION ALL\n"
);

const SEARCH_LEXICAL_SQL: &str = search_sql!("", "");

/// Parameters passed to [`Store::search_kb`].
#[derive(Debug, Clone)]
pub struct KbSearchParams<'a> {
    pub query: &'a str,
    pub project_slug: Option<&'a str>,
    pub include_parents: bool,
    pub include_children: bool,
    pub kind: Option<KbDocumentKind>,
    pub tags: &'a [String],
    pub limit: i64,
    pub query_embedding: Option<Vec<f32>>,
}

impl Store {
    /// Runs hybrid (vector + FTS + trigram) or lexical-only RRF search.
    pub async fn search_kb(
        &self,
        params: KbSearchParams<'_>,
    ) -> Result<Vec<KbSearchHit>, StoreError> {
        let query = require_non_empty("query", params.query)?;
        let project_slug = normalize_optional_slug(params.project_slug)?;
        let kind = params.kind.map(KbDocumentKind::as_str);
        let tags = normalize_kb_tags(params.tags).map_err(api_err)?;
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

        let mut stmt = if params.query_embedding.is_some() {
            sqlx::query("SET LOCAL hnsw.iterative_scan = relaxed_order")
                .execute(&mut *tx)
                .await?;
            sqlx::query(SEARCH_HYBRID_SQL)
        } else {
            sqlx::query(SEARCH_LEXICAL_SQL)
        }
        .bind(project_slug.as_deref())
        .bind(params.include_parents)
        .bind(params.include_children)
        .bind(query)
        .bind(kind)
        .bind(&tags)
        .bind(params.limit);
        if let Some(vec) = params.query_embedding {
            stmt = stmt.bind(Vector::from(vec));
        }

        let rows = stmt.fetch_all(&mut *tx).await?;
        tx.commit().await?;
        rows.into_iter().map(decode_search_hit_row).collect()
    }
}

fn decode_search_hit_row(row: PgRow) -> Result<KbSearchHit, StoreError> {
    let doc_id: Uuid = row.get("doc_id");
    Ok(KbSearchHit {
        doc_id: doc_id.to_string(),
        project_slug: row.get("project_slug"),
        kind: parse_enum(row.get("kind"))?,
        title: row.get("title"),
        source_ref: row.get("source_ref"),
        tags: row.get("tags"),
        heading: row.get("heading"),
        excerpt: row.get::<&str, _>("excerpt").trim().to_string(),
        score: row.get("score"),
        updated_at: row.get("updated_at"),
    })
}
