//! Schema migration runner using `schema_migrations` and session advisory locks.

use std::time::Duration;

use sqlx::postgres::PgConnection;
use sqlx::{Connection, Executor};

use super::{Store, StoreError};

struct Migration {
    version: &'static str,
    sql: &'static str,
}

const MIGRATIONS: &[Migration] = &[
    Migration {
        version: "044_kb_schema.sql",
        sql: include_str!("migrations/044_kb_schema.sql"),
    },
    Migration {
        version: "045_review_history.sql",
        sql: include_str!("migrations/045_review_history.sql"),
    },
];

impl Store {
    /// Applies embedded SQL migrations in order under a schema-scoped advisory lock.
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
}

async fn apply_migrations(conn: &mut PgConnection) -> Result<(), StoreError> {
    conn.execute(
        "CREATE TABLE IF NOT EXISTS schema_migrations (
            version TEXT PRIMARY KEY,
            applied_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
        )",
    )
    .await?;

    for migration in MIGRATIONS {
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM schema_migrations WHERE version = $1)",
        )
        .bind(migration.version)
        .fetch_one(&mut *conn)
        .await?;
        if exists {
            continue;
        }

        let mut tx = conn.begin().await?;
        let applied = async {
            sqlx::raw_sql(migration.sql).execute(&mut *tx).await?;
            sqlx::query("INSERT INTO schema_migrations (version) VALUES ($1)")
                .bind(migration.version)
                .execute(&mut *tx)
                .await?;
            Ok::<_, sqlx::Error>(())
        }
        .await;
        if let Err(err) = applied {
            let _ = tx.rollback().await;
            return Err(StoreError::Database(err));
        }
        tx.commit().await?;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::store::test_support::TestDb;

    #[tokio::test]
    async fn migrate_creates_kb_tables_and_is_idempotent() {
        let db = TestDb::new().await;
        db.store
            .migrate()
            .await
            .expect("second migrate call must be idempotent");

        let names: Vec<String> = sqlx::query_scalar(
            "SELECT tablename FROM pg_tables WHERE schemaname = current_schema() ORDER BY tablename",
        )
        .fetch_all(db.store.pool())
        .await
        .expect("list tables");
        assert_eq!(
            names,
            vec![
                "kb_benchmarks",
                "kb_chunks",
                "kb_documents",
                "kb_projects",
                "kb_review_audits",
                "kb_review_findings",
                "kb_review_revisions",
                "kb_reviews",
                "schema_migrations",
            ]
        );
        db.drop_schema().await;
    }
}
