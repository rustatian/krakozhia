//! Schema migration runner using `schema_migrations` and session advisory locks.

use std::time::Duration;

use sqlx::postgres::PgConnection;
use sqlx::{Connection, Executor};

use super::{Store, StoreError};

const MIGRATIONS: &[(&str, &str)] = &[
    (
        "001_reviews_schema.sql",
        include_str!("migrations/001_reviews_schema.sql"),
    ),
    (
        "041_drop_non_review_tables.sql",
        include_str!("migrations/041_drop_non_review_tables.sql"),
    ),
    (
        "042_drop_discussions_and_followups.sql",
        include_str!("migrations/042_drop_discussions_and_followups.sql"),
    ),
    (
        "043_impact_md.sql",
        include_str!("migrations/043_impact_md.sql"),
    ),
    (
        "044_kb_schema.sql",
        include_str!("migrations/044_kb_schema.sql"),
    ),
    (
        "047_drop_reviews_and_skills.sql",
        include_str!("migrations/047_drop_reviews_and_skills.sql"),
    ),
];

impl Store {
    /// Applies embedded SQL migrations in filename order under a schema-scoped advisory lock.
    pub async fn migrate(&self) -> Result<(), StoreError> {
        let mut conn = self.pool.acquire().await?;
        conn.close_on_drop();

        sqlx::query("SELECT pg_advisory_lock(hashtext('krakozhia_migrate:' || current_schema()))")
            .execute(&mut *conn)
            .await?;

        let result = apply_migrations(&mut conn).await;

        let unlock_res = tokio::time::timeout(
            Duration::from_secs(5),
            sqlx::query(
                "SELECT pg_advisory_unlock(hashtext('krakozhia_migrate:' || current_schema()))",
            )
            .execute(&mut *conn),
        )
        .await;
        match unlock_res {
            Ok(Ok(_)) => {}
            Ok(Err(err)) => {
                tracing::warn!(error = %err, "failed to release schema migration advisory lock");
                drop(conn.detach());
            }
            Err(_) => {
                tracing::warn!("timed out releasing schema migration advisory lock");
                drop(conn.detach());
            }
        }

        result
    }

    /// Applies migrations strictly up to (and excluding) `stop_before` for migration tests.
    #[cfg(any(test, feature = "test-support"))]
    pub async fn migrate_before(&self, stop_before: &str) -> Result<(), StoreError> {
        let mut conn = self.pool.acquire().await?;
        conn.close_on_drop();
        apply_migrations_filtered(&mut conn, Some(stop_before)).await
    }
}

async fn apply_migrations(conn: &mut PgConnection) -> Result<(), StoreError> {
    apply_migrations_filtered(conn, None).await
}

async fn apply_migrations_filtered(
    conn: &mut PgConnection,
    stop_before: Option<&str>,
) -> Result<(), StoreError> {
    conn.execute(
        "CREATE TABLE IF NOT EXISTS schema_migrations (
            version TEXT PRIMARY KEY,
            applied_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
        )",
    )
    .await?;

    for &(version, sql) in MIGRATIONS {
        if stop_before == Some(version) {
            break;
        }
        let (exists,): (bool,) =
            sqlx::query_as("SELECT EXISTS (SELECT 1 FROM schema_migrations WHERE version = $1)")
                .bind(version)
                .fetch_one(&mut *conn)
                .await?;
        if exists {
            continue;
        }

        let mut tx = conn.begin().await?;
        if let Err(err) = sqlx::raw_sql(sql).execute(&mut *tx).await {
            let _ = tx.rollback().await;
            return Err(StoreError::Database(err));
        }
        if let Err(err) = sqlx::query("INSERT INTO schema_migrations (version) VALUES ($1)")
            .bind(version)
            .execute(&mut *tx)
            .await
        {
            let _ = tx.rollback().await;
            return Err(StoreError::Database(err));
        }
        tx.commit().await?;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::kb::store::test_support::TestDb;

    #[tokio::test]
    async fn migration_047_drops_review_tables_and_preserves_kb_data() {
        let db = TestDb::new_before("047_drop_reviews_and_skills.sql").await;
        sqlx::query("INSERT INTO kb_projects (slug, name) VALUES ('krakozhia', 'Krakozhia')")
            .execute(db.store.pool())
            .await
            .expect("insert kb_project");
        let (doc_id,): (uuid::Uuid,) = sqlx::query_as(
            "INSERT INTO kb_documents (project_slug, kind, title, body_md, content_sha256)
             VALUES ('krakozhia', 'doc', 'Keep Me', 'KB body', 'abc123')
             RETURNING id",
        )
        .fetch_one(db.store.pool())
        .await
        .expect("insert kb_document");
        sqlx::query(
            "INSERT INTO kb_chunks (doc_id, chunk_index, heading, content)
             VALUES ($1, 0, 'Intro', 'Chunk content')",
        )
        .bind(doc_id)
        .execute(db.store.pool())
        .await
        .expect("insert kb_chunk");
        sqlx::query(
            "INSERT INTO kb_benchmarks (project_slug, suite, name, commit_sha, metrics_json)
             VALUES ('krakozhia', 'bench', 'startup', 'deadbeef', '{\"ms\": 10}'::jsonb)",
        )
        .execute(db.store.pool())
        .await
        .expect("insert kb_benchmark");

        let legacy_tables = [
            "reviews",
            "review_revisions",
            "review_files",
            "review_audits",
            "review_audit_runs",
            "review_findings",
            "review_audit_prompt_history",
            "review_skills",
            "review_skill_files",
        ];
        for table in legacy_tables {
            let (exists,): (bool,) =
                sqlx::query_as("SELECT to_regclass(current_schema() || '.' || $1) IS NOT NULL")
                    .bind(table)
                    .fetch_one(db.store.pool())
                    .await
                    .expect("check legacy table exists");
            assert!(exists, "expected legacy table {table} before migration 047");
        }

        db.store.migrate().await.expect("run migration 047");
        db.store
            .migrate()
            .await
            .expect("second migrate call must be idempotent");

        let remaining: Vec<(String,)> = sqlx::query_as(
            "SELECT tablename FROM pg_tables WHERE schemaname = current_schema() ORDER BY tablename",
        )
        .fetch_all(db.store.pool())
        .await
        .expect("list remaining tables");
        let remaining_names: Vec<&str> = remaining.iter().map(|(t,)| t.as_str()).collect();
        assert_eq!(
            remaining_names,
            vec![
                "kb_benchmarks",
                "kb_chunks",
                "kb_documents",
                "kb_projects",
                "schema_migrations",
            ]
        );

        for (table, sql) in [
            ("kb_projects", "SELECT COUNT(*) FROM kb_projects"),
            ("kb_documents", "SELECT COUNT(*) FROM kb_documents"),
            ("kb_chunks", "SELECT COUNT(*) FROM kb_chunks"),
            ("kb_benchmarks", "SELECT COUNT(*) FROM kb_benchmarks"),
        ] {
            let (count,): (i64,) = sqlx::query_as(sql)
                .fetch_one(db.store.pool())
                .await
                .expect("count preserved kb table");
            assert_eq!(count, 1, "expected 1 preserved row in {table}");
        }

        db.drop_schema().await;
    }
}
