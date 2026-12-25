//! Shared PostgreSQL integration test harness using isolated per-test schemas.

use std::time::Duration;

use sqlx::postgres::{PgConnectOptions, PgConnection, PgPoolOptions};
use sqlx::{AssertSqlSafe, Connection as _, Executor as _, PgPool};
use uuid::Uuid;

use crate::Store;

/// Ephemeral schema-isolated database handle backed by `KRAKOZHIA_TEST_DSN`.
pub struct TestDb {
    /// Store connected with `search_path` pinned to this test's schema.
    pub store: Store,
    admin_pool: PgPool,
    base_opts: PgConnectOptions,
    schema: String,
    cleaned: bool,
}

impl TestDb {
    /// Connects to `KRAKOZHIA_TEST_DSN`, creates a fresh schema, and runs all migrations.
    ///
    /// Panics if `KRAKOZHIA_TEST_DSN` is unset or empty.
    pub async fn new() -> Self {
        Self::new_inner(None).await
    }

    /// Creates a fresh schema migrated strictly up to (and excluding) `stop_before`.
    ///
    /// Panics if `KRAKOZHIA_TEST_DSN` is unset or empty.
    pub async fn new_before(stop_before: &str) -> Self {
        Self::new_inner(Some(stop_before)).await
    }

    /// Returns the isolated PostgreSQL schema name for assertions in integration tests.
    pub fn schema_name(&self) -> &str {
        &self.schema
    }

    async fn new_inner(stop_before: Option<&str>) -> Self {
        let dsn = std::env::var("KRAKOZHIA_TEST_DSN")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .expect("KRAKOZHIA_TEST_DSN must be set for PostgreSQL integration tests");
        let base_opts: PgConnectOptions = dsn.parse().expect("parse KRAKOZHIA_TEST_DSN");
        let admin_pool = PgPoolOptions::new()
            .max_connections(2)
            .connect_with(base_opts.clone())
            .await
            .expect("connect admin pool");

        let mut ext_tx = admin_pool.begin().await.expect("begin extension setup tx");
        sqlx::query("SELECT pg_advisory_xact_lock(hashtext('krakozhia_test_extensions'))")
            .execute(&mut *ext_tx)
            .await
            .expect("lock test extensions");
        sqlx::query("CREATE EXTENSION IF NOT EXISTS vector WITH SCHEMA public")
            .execute(&mut *ext_tx)
            .await
            .expect("create vector extension");
        sqlx::query("CREATE EXTENSION IF NOT EXISTS pg_trgm WITH SCHEMA public")
            .execute(&mut *ext_tx)
            .await
            .expect("create pg_trgm extension");
        ext_tx.commit().await.expect("commit extension setup tx");

        // `schema` contains only `test_` followed by UUID simple hex digits.
        let schema = format!("test_{}", Uuid::new_v4().simple());
        admin_pool
            .execute(AssertSqlSafe(format!("CREATE SCHEMA \"{schema}\"")))
            .await
            .expect("create test schema");

        let schema_for_hook = schema.clone();
        let pool = PgPoolOptions::new()
            .max_connections(8)
            .after_connect(move |conn, _| {
                let s = schema_for_hook.clone();
                Box::pin(async move {
                    sqlx::query(AssertSqlSafe(format!("SET search_path TO \"{s}\", public")))
                        .execute(&mut *conn)
                        .await?;
                    Ok(())
                })
            })
            .connect_with(base_opts.clone())
            .await
            .expect("connect schema pool");

        let store = Store::from_pool(pool);
        match stop_before {
            Some(version) => store
                .migrate_before(version)
                .await
                .expect("migrate test schema partially"),
            None => store.migrate().await.expect("migrate test schema"),
        }
        Self {
            store,
            admin_pool,
            base_opts,
            schema,
            cleaned: false,
        }
    }

    /// Explicitly drops the temporary test schema and closes pools.
    pub async fn drop_schema(mut self) {
        self.cleaned = true;
        self.store.pool().close().await;
        let _ = self
            .admin_pool
            .execute(AssertSqlSafe(format!(
                "DROP SCHEMA IF EXISTS \"{}\" CASCADE",
                self.schema
            )))
            .await;
        self.admin_pool.close().await;
    }
}

impl Drop for TestDb {
    fn drop(&mut self) {
        if !self.cleaned {
            let base_opts = self.base_opts.clone();
            let schema = self.schema.clone();
            // Open a fresh connection on a dedicated runtime so unwinding a current-thread
            // #[tokio::test] never polls pools registered on the blocked test reactor.
            let _ = std::thread::spawn(move || {
                if let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    rt.block_on(async move {
                        let _ = tokio::time::timeout(Duration::from_secs(5), async {
                            if let Ok(mut conn) = PgConnection::connect_with(&base_opts).await {
                                let _ = conn
                                    .execute(AssertSqlSafe(format!(
                                        "DROP SCHEMA IF EXISTS \"{schema}\" CASCADE"
                                    )))
                                    .await;
                                let _ = conn.close().await;
                            }
                        })
                        .await;
                    });
                }
            })
            .join();
        }
    }
}
