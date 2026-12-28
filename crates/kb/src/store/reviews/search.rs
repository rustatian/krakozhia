//! Hybrid vector, FTS, trigram, and SQL-filtered search over persisted review findings.

use krakozhia_protocol::finding::{
    FindingVerificationStatus, ReviewFindingCategory, ReviewFindingSeverity,
};
use krakozhia_protocol::kb::{KB_MAX_SEARCH_LIMIT, KbReviewSearchHit};
use pgvector::Vector;
use sqlx::Row;
use sqlx::postgres::PgRow;

use crate::store::kb::{normalize_optional_slug, normalize_optional_trimmed, validate_vector};
use crate::store::{Store, StoreError, parse_enum};

const FILTER_ONLY_SQL: &str = "\
SELECT f.review_id, r.project_slug, r.title AS review_title,
       f.finding_id, f.audit_id, f.revision, f.node_key, f.found_by_nodes,
       f.category, f.severity, f.original_severity, f.verification_status,
       f.human_decision, f.fixed_in_revision, f.file_path, f.start_line, f.end_line,
       f.title, f.body_md, f.verifier_note, f.dispute_note,
       1.0::float8 AS score, f.created_at
FROM kb_review_findings f
JOIN kb_reviews r ON r.id = f.review_id
WHERE f.duplicate_of_id IS NULL
  AND ($1::text IS NULL OR r.project_slug = $1::text)
  AND ($2::text IS NULL OR f.category = $2::text)
  AND ($3::text IS NULL OR f.severity = $3::text)
  AND ($4::text IS NULL OR f.verification_status = $4::text)
  AND ($5::text IS NULL OR f.node_key = $5::text OR $5::text = ANY(f.found_by_nodes))
ORDER BY f.created_at DESC, f.review_id ASC, f.finding_id ASC
LIMIT $6";

macro_rules! review_search_sql {
    ($vec_ctes:literal, $vec_branch:literal) => {
        concat!(
            "WITH filtered AS MATERIALIZED (
                SELECT f.review_id, r.project_slug, r.title AS review_title,
                       f.finding_id, f.audit_id, f.revision, f.node_key, f.found_by_nodes,
                       f.category, f.severity, f.original_severity, f.verification_status,
                       f.human_decision, f.fixed_in_revision, f.file_path, f.start_line, f.end_line,
                       f.title, f.body_md, f.verifier_note, f.dispute_note,
                       f.search_text, f.tsv, f.embedding, f.created_at
                FROM kb_review_findings f
                JOIN kb_reviews r ON r.id = f.review_id
                WHERE f.duplicate_of_id IS NULL
                  AND ($1::text IS NULL OR r.project_slug = $1::text)
                  AND ($2::text IS NULL OR f.category = $2::text)
                  AND ($3::text IS NULL OR f.severity = $3::text)
                  AND ($4::text IS NULL OR f.verification_status = $4::text)
                  AND ($5::text IS NULL OR f.node_key = $5::text OR $5::text = ANY(f.found_by_nodes))
            ),
            query_ts AS (
                SELECT websearch_to_tsquery('english', $6) AS q
            ),\n",
            $vec_ctes,
            "fts_hits AS MATERIALIZED (
                SELECT review_id, finding_id,
                       ROW_NUMBER() OVER (
                           ORDER BY ts_rank_cd(tsv, qt.q) DESC, review_id ASC, finding_id ASC
                       ) AS rnk
                FROM filtered
                CROSS JOIN query_ts qt
                WHERE tsv @@ qt.q
                ORDER BY ts_rank_cd(tsv, qt.q) DESC, review_id ASC, finding_id ASC
                LIMIT 40
            ),
            trgm_hits AS (
                SELECT review_id, finding_id,
                       ROW_NUMBER() OVER (
                           ORDER BY word_similarity($6, search_text) DESC, review_id ASC, finding_id ASC
                       ) AS rnk
                FROM filtered
                WHERE (SELECT COUNT(*) FROM fts_hits) < 10
                  AND search_text %> $6
                ORDER BY word_similarity($6, search_text) DESC, review_id ASC, finding_id ASC
                LIMIT 20
            ),
            fused AS (
                SELECT review_id, finding_id, SUM(rrf) AS score
                FROM (\n",
            $vec_branch,
            "        SELECT review_id, finding_id,
                           (1.0::float8 / (60.0::float8 + rnk::float8)) AS rrf
                    FROM fts_hits
                    UNION ALL
                    SELECT review_id, finding_id,
                           (1.0::float8 / (60.0::float8 + rnk::float8)) AS rrf
                    FROM trgm_hits
                ) branches
                GROUP BY review_id, finding_id
            )
            SELECT f.review_id, f.project_slug, f.review_title,
                   f.finding_id, f.audit_id, f.revision, f.node_key, f.found_by_nodes,
                   f.category, f.severity, f.original_severity, f.verification_status,
                   f.human_decision, f.fixed_in_revision, f.file_path, f.start_line, f.end_line,
                   f.title, f.body_md, f.verifier_note, f.dispute_note,
                   fu.score, f.created_at
            FROM fused fu
            JOIN filtered f
              ON f.review_id = fu.review_id AND f.finding_id = fu.finding_id
            ORDER BY fu.score DESC, f.created_at DESC, f.review_id ASC, f.finding_id ASC
            LIMIT $7"
        )
    };
}

const SEARCH_REVIEWS_HYBRID_SQL: &str = review_search_sql!(
    "vec_raw AS MATERIALIZED (
        SELECT review_id, finding_id, (embedding <=> $8::vector) AS dist
        FROM filtered
        WHERE embedding IS NOT NULL
        ORDER BY embedding <=> $8::vector ASC
        LIMIT 40
    ),
    vec_hits AS (
        SELECT review_id, finding_id,
               ROW_NUMBER() OVER (ORDER BY dist ASC, review_id ASC, finding_id ASC) AS rnk
        FROM vec_raw
    ),\n",
    "        SELECT review_id, finding_id,
                   (1.0::float8 / (60.0::float8 + rnk::float8)) AS rrf
            FROM vec_hits
            UNION ALL\n"
);

const SEARCH_REVIEWS_LEXICAL_SQL: &str = review_search_sql!("", "");

/// Parameters passed to [`Store::search_kb_reviews`].
#[derive(Debug, Clone)]
pub struct KbReviewSearchParams<'a> {
    pub query: &'a str,
    pub project_slug: Option<&'a str>,
    pub category: Option<ReviewFindingCategory>,
    pub severity: Option<ReviewFindingSeverity>,
    pub verification_status: Option<FindingVerificationStatus>,
    pub node_key: Option<&'a str>,
    pub limit: i64,
    pub query_embedding: Option<Vec<f32>>,
}

impl Store {
    /// Searches persisted review findings with optional query text and structured filters.
    pub async fn search_kb_reviews(
        &self,
        params: KbReviewSearchParams<'_>,
    ) -> Result<Vec<KbReviewSearchHit>, StoreError> {
        let query = params.query.trim();
        let project_slug = normalize_optional_slug(params.project_slug)?;
        let category = params.category.map(ReviewFindingCategory::as_str);
        let severity = params.severity.map(ReviewFindingSeverity::as_str);
        let verification_status = params
            .verification_status
            .map(FindingVerificationStatus::as_str);
        let node_key = normalize_optional_trimmed(params.node_key);

        if !(1..=KB_MAX_SEARCH_LIMIT).contains(&params.limit) {
            return Err(StoreError::InvalidArgument(format!(
                "limit must be between 1 and {KB_MAX_SEARCH_LIMIT}"
            )));
        }
        if let Some(vec) = params.query_embedding.as_deref() {
            validate_vector(vec)?;
        }

        let rows = if query.is_empty() {
            sqlx::query(FILTER_ONLY_SQL)
                .bind(project_slug.as_deref())
                .bind(category)
                .bind(severity)
                .bind(verification_status)
                .bind(node_key)
                .bind(params.limit)
                .fetch_all(&self.pool)
                .await?
        } else {
            let mut tx = self.pool.begin().await?;
            sqlx::query("SET LOCAL pg_trgm.word_similarity_threshold = 0.3")
                .execute(&mut *tx)
                .await?;
            let mut stmt = if params.query_embedding.is_some() {
                sqlx::query("SET LOCAL hnsw.iterative_scan = relaxed_order")
                    .execute(&mut *tx)
                    .await?;
                sqlx::query(SEARCH_REVIEWS_HYBRID_SQL)
            } else {
                sqlx::query(SEARCH_REVIEWS_LEXICAL_SQL)
            }
            .bind(project_slug.as_deref())
            .bind(category)
            .bind(severity)
            .bind(verification_status)
            .bind(node_key)
            .bind(query)
            .bind(params.limit);
            if let Some(vec) = params.query_embedding {
                stmt = stmt.bind(Vector::from(vec));
            }
            let fetched = stmt.fetch_all(&mut *tx).await?;
            tx.commit().await?;
            fetched
        };

        rows.iter().map(decode_search_hit).collect()
    }
}

fn decode_search_hit(row: &PgRow) -> Result<KbReviewSearchHit, StoreError> {
    let orig_sev_raw: Option<String> = row.get("original_severity");
    let original_severity = orig_sev_raw.as_deref().map(parse_enum).transpose()?;
    Ok(KbReviewSearchHit {
        review_id: row.get("review_id"),
        project_slug: row.get("project_slug"),
        review_title: row.get("review_title"),
        finding_id: row.get("finding_id"),
        audit_id: row.get("audit_id"),
        revision: row.get("revision"),
        node_key: row.get("node_key"),
        found_by_nodes: row.get("found_by_nodes"),
        category: parse_enum(row.get("category"))?,
        severity: parse_enum(row.get("severity"))?,
        original_severity,
        verification_status: parse_enum(row.get("verification_status"))?,
        human_decision: parse_enum(row.get("human_decision"))?,
        fixed_in_revision: row.get("fixed_in_revision"),
        file_path: row.get("file_path"),
        start_line: row.get("start_line"),
        end_line: row.get("end_line"),
        title: row.get("title"),
        body_md: row.get("body_md"),
        verifier_note: row.get("verifier_note"),
        dispute_note: row.get("dispute_note"),
        score: row.get("score"),
        created_at: row.get("created_at"),
    })
}
