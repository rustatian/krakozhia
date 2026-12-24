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
];

impl Store {
    /// Applies embedded SQL migrations in filename order under a schema-scoped advisory lock.
    pub async fn migrate(&self) -> Result<(), StoreError> {
        let mut conn = self.pool.acquire().await?;
        // Close this connection on drop so cancellation, lock errors, or session changes never poison the pool.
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
}

async fn apply_migrations(conn: &mut PgConnection) -> Result<(), StoreError> {
    conn.execute(
        "CREATE TABLE IF NOT EXISTS schema_migrations (
            version TEXT PRIMARY KEY,
            applied_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
        )",
    )
    .await?;

    for &(version, sql) in MIGRATIONS {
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
