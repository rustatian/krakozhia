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
        "045_rustfs_artifacts.sql",
        include_str!("migrations/045_rustfs_artifacts.sql"),
    ),
    (
        "046_jsonb_reviews.sql",
        include_str!("migrations/046_jsonb_reviews.sql"),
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
        sqlx::query(
            "INSERT INTO kb_documents (project_slug, kind, title, body_md, content_sha256)
             VALUES ('krakozhia', 'doc', 'Keep Me', 'KB body', 'abc123')",
        )
        .execute(db.store.pool())
        .await
        .expect("insert kb_document");

        let (had_reviews,): (bool,) =
            sqlx::query_as("SELECT to_regclass(current_schema() || '.reviews') IS NOT NULL")
                .fetch_one(db.store.pool())
                .await
                .expect("check reviews exists");
        let (had_skills,): (bool,) =
            sqlx::query_as("SELECT to_regclass(current_schema() || '.review_skills') IS NOT NULL")
                .fetch_one(db.store.pool())
                .await
                .expect("check review_skills exists");
        assert!(had_reviews && had_skills);

        db.store.migrate().await.expect("run migration 047");

        let (has_reviews,): (bool,) =
            sqlx::query_as("SELECT to_regclass(current_schema() || '.reviews') IS NOT NULL")
                .fetch_one(db.store.pool())
                .await
                .expect("check reviews dropped");
        let (has_skills,): (bool,) =
            sqlx::query_as("SELECT to_regclass(current_schema() || '.review_skills') IS NOT NULL")
                .fetch_one(db.store.pool())
                .await
                .expect("check review_skills dropped");
        assert!(!has_reviews && !has_skills);

        let (kb_count,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM kb_documents")
            .fetch_one(db.store.pool())
            .await
            .expect("count kb_documents");
        assert_eq!(kb_count, 1);

        db.drop_schema().await;
    }
}
