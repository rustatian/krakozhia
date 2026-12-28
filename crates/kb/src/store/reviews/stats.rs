//! SQL analytics queries computing resolution, verifier dismissal, and dispute escape rates.

use chrono::{DateTime, Duration, Utc};
use krakozhia_protocol::kb::{KbReviewBucketStats, KbReviewStatsRequest, KbReviewStatsResponse};
use sqlx::Row;
use sqlx::postgres::PgRow;

use crate::store::kb::normalize_optional_slug;
use crate::store::{Store, StoreError};

const MAX_STATS_DAYS: i64 = 3650;

macro_rules! bucket_select_sql {
    () => {
        "COUNT(*)::bigint AS total_primary_findings,
         COUNT(*) FILTER (WHERE f.verification_status = 'verified')::bigint AS verified_count,
         COUNT(*) FILTER (WHERE f.verification_status = 'verifier_dismissed')::bigint AS verifier_dismissed_count,
         COUNT(*) FILTER (WHERE f.verification_status = 'unverified')::bigint AS unverified_count,
         COUNT(*) FILTER (WHERE f.verification_status = 'disputed')::bigint AS disputed_count,
         COUNT(*) FILTER (WHERE f.verification_status = 'human_dismissed')::bigint AS human_dismissed_count,
         COUNT(*) FILTER (WHERE f.human_decision = 'approved')::bigint AS approved_fix_count,
         COUNT(*) FILTER (WHERE f.fixed_in_revision > 0)::bigint AS fixed_count"
    };
}

macro_rules! grouped_bucket_sql {
    ($group_col:literal) => {
        concat!(
            "SELECT ",
            $group_col,
            " AS bucket_key, ",
            bucket_select_sql!(),
            " FROM kb_review_findings f
              JOIN kb_reviews r ON r.id = f.review_id
              WHERE f.duplicate_of_id IS NULL
                AND ($1::text IS NULL OR r.project_slug = $1::text)
                AND ($2::timestamptz IS NULL OR r.created_at >= $2::timestamptz)
              GROUP BY ",
            $group_col,
            " ORDER BY COUNT(*) DESC, ",
            $group_col,
            " ASC"
        )
    };
}

const OVERALL_BUCKET_SQL: &str = concat!(
    "SELECT 'overall'::text AS bucket_key, ",
    bucket_select_sql!(),
    " FROM kb_review_findings f
      JOIN kb_reviews r ON r.id = f.review_id
      WHERE f.duplicate_of_id IS NULL
        AND ($1::text IS NULL OR r.project_slug = $1::text)
        AND ($2::timestamptz IS NULL OR r.created_at >= $2::timestamptz)"
);

const BY_PROJECT_SQL: &str = grouped_bucket_sql!("r.project_slug");
const BY_NODE_SQL: &str = grouped_bucket_sql!("f.node_key");
const BY_CATEGORY_SQL: &str = grouped_bucket_sql!("f.category");
const BY_SEVERITY_SQL: &str = grouped_bucket_sql!("f.severity");

impl Store {
    /// Computes aggregated review and finding resolution metrics from PostgreSQL.
    pub async fn query_kb_review_stats(
        &self,
        req: &KbReviewStatsRequest,
    ) -> Result<KbReviewStatsResponse, StoreError> {
        let project_slug = normalize_optional_slug(req.project_slug.as_deref())?;
        let since = match req.days {
            None => None,
            Some(days) if (1..=MAX_STATS_DAYS).contains(&days) => {
                Some(Utc::now() - Duration::days(days))
            }
            Some(_) => {
                return Err(StoreError::InvalidArgument(format!(
                    "days must be between 1 and {MAX_STATS_DAYS}"
                )));
            }
        };

        let summary_row = sqlx::query(
            "SELECT
                COUNT(*)::bigint AS total_reviews,
                COUNT(*) FILTER (WHERE status = 'approved')::bigint AS approved_reviews,
                COALESCE(AVG(current_revision::float8) FILTER (WHERE status = 'approved'), 0.0::float8)
                    AS mean_revisions_to_approval
             FROM kb_reviews
             WHERE ($1::text IS NULL OR project_slug = $1::text)
               AND ($2::timestamptz IS NULL OR created_at >= $2::timestamptz)",
        )
        .bind(project_slug.as_deref())
        .bind(since)
        .fetch_one(&self.pool)
        .await?;

        let overall_row = sqlx::query(OVERALL_BUCKET_SQL)
            .bind(project_slug.as_deref())
            .bind(since)
            .fetch_one(&self.pool)
            .await?;
        let overall = decode_bucket(&overall_row);

        let by_project = self
            .query_grouped_buckets(BY_PROJECT_SQL, project_slug.as_deref(), since)
            .await?;
        let by_node = self
            .query_grouped_buckets(BY_NODE_SQL, project_slug.as_deref(), since)
            .await?;
        let by_category = self
            .query_grouped_buckets(BY_CATEGORY_SQL, project_slug.as_deref(), since)
            .await?;
        let by_severity = self
            .query_grouped_buckets(BY_SEVERITY_SQL, project_slug.as_deref(), since)
            .await?;

        Ok(KbReviewStatsResponse {
            total_reviews: summary_row.get("total_reviews"),
            approved_reviews: summary_row.get("approved_reviews"),
            mean_revisions_to_approval: summary_row.get("mean_revisions_to_approval"),
            overall,
            by_project,
            by_node,
            by_category,
            by_severity,
        })
    }

    async fn query_grouped_buckets(
        &self,
        sql: &'static str,
        project_slug: Option<&str>,
        since: Option<DateTime<Utc>>,
    ) -> Result<Vec<KbReviewBucketStats>, StoreError> {
        let rows = sqlx::query(sql)
            .bind(project_slug)
            .bind(since)
            .fetch_all(&self.pool)
            .await?;
        Ok(rows.iter().map(decode_bucket).collect())
    }
}

fn decode_bucket(row: &PgRow) -> KbReviewBucketStats {
    let mut bucket = KbReviewBucketStats {
        key: row.get("bucket_key"),
        total_primary_findings: row.get("total_primary_findings"),
        verified_count: row.get("verified_count"),
        verifier_dismissed_count: row.get("verifier_dismissed_count"),
        unverified_count: row.get("unverified_count"),
        disputed_count: row.get("disputed_count"),
        human_dismissed_count: row.get("human_dismissed_count"),
        approved_fix_count: row.get("approved_fix_count"),
        fixed_count: row.get("fixed_count"),
        ..Default::default()
    };
    bucket.compute_rates();
    bucket
}
