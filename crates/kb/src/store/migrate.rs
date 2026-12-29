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
    Migration {
        version: "046_canonical_project_slugs.sql",
        sql: include_str!("migrations/046_canonical_project_slugs.sql"),
    },
    Migration {
        version: "047_simplify_review_schema.sql",
        sql: include_str!("migrations/047_simplify_review_schema.sql"),
    },
    Migration {
        version: "048_revision_eval_metadata.sql",
        sql: include_str!("migrations/048_revision_eval_metadata.sql"),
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

        let result = apply_migrations(&mut conn, MIGRATIONS).await;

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

async fn apply_migrations(
    conn: &mut PgConnection,
    migrations: &[Migration],
) -> Result<(), StoreError> {
    conn.execute(
        "CREATE TABLE IF NOT EXISTS schema_migrations (
            version TEXT PRIMARY KEY,
            applied_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
        )",
    )
    .await?;

    for migration in migrations {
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
    use sqlx::Row;

    use super::{MIGRATIONS, apply_migrations};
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

    #[tokio::test]
    async fn migrate_046_canonicalizes_and_merges_projects() {
        let db = TestDb::new_unmigrated().await;
        let mut conn = db.store.pool().acquire().await.expect("acquire conn");
        apply_migrations(&mut conn, &MIGRATIONS[..2])
            .await
            .expect("apply 044 and 045");
        drop(conn);

        sqlx::query(
            "INSERT INTO kb_projects (slug, name, parent_slug, description, repo_full_name, metadata_json, created_at, updated_at) VALUES
             ('rapira', 'Rapira', NULL, 'Rapira runtime', 'rapira-rs/rapira', '{}'::jsonb, '2026-12-20T00:00:00Z', '2026-12-20T00:00:00Z'),
             ('rapira-benchmarks', 'Rapira Benchmarks', 'rapira', 'Bench harness', 'rapira-rs/benchmarks', '{}'::jsonb, '2026-12-21T00:00:00Z', '2026-12-21T00:00:00Z'),
             ('redlamp-me', 'Redlamp.me', NULL, 'Algorithms platform', 'rustatian/redlamp.me', '{\"tier\":\"core\",\"donor_shared\":\"d1\",\"shared\":\"d1\"}'::jsonb, '2026-12-24T00:00:00Z', '2026-12-24T00:00:00Z'),
             ('redlamp-legacy', 'redlamp-legacy', 'rapira', '', 'Rustatian/Redlamp.Me', '{\"legacy\":\"kept\",\"donor_shared\":\"d2\",\"shared\":\"d2\"}'::jsonb, '2026-12-20T00:00:00Z', '2026-12-29T00:00:00Z'),
             ('redlamp.me', 'redlamp.me', NULL, '', 'rustatian/redlamp.me', '{\"extra\":\"yes\",\"shared\":\"target\"}'::jsonb, '2026-12-28T00:00:00Z', '2026-12-28T00:00:00Z'),
             ('parent-old', 'Parent Old', NULL, 'Parent desc', 'org/parent-repo', '{}'::jsonb, '2026-12-20T00:00:00Z', '2026-12-20T00:00:00Z'),
             ('child-old', 'Child Old', 'parent-old', 'Child desc', 'org/child-repo', '{}'::jsonb, '2026-12-21T00:00:00Z', '2026-12-21T00:00:00Z'),
             ('surviving-child', 'Surviving Child', 'parent-old', 'Non-repo child', '', '{}'::jsonb, '2026-12-22T00:00:00Z', '2026-12-22T00:00:00Z'),
             ('a-tools', 'A Tools', NULL, 'Org A tools', 'org-a/tools', '{}'::jsonb, '2026-12-22T00:00:00Z', '2026-12-22T00:00:00Z'),
             ('a-tools-dup', 'a-tools-dup', NULL, '', 'org-a/tools', '{}'::jsonb, '2026-12-23T00:00:00Z', '2026-12-23T00:00:00Z'),
             ('b-tools', 'B Tools', NULL, 'Org B tools', 'org-b/tools', '{}'::jsonb, '2026-12-22T00:00:00Z', '2026-12-22T00:00:00Z'),
             ('general', 'General', NULL, 'Non-repo general', '', '{}'::jsonb, '2026-12-20T00:00:00Z', '2026-12-20T00:00:00Z'),
             ('org-general', 'Org General', NULL, 'Repo named general', 'org/general', '{}'::jsonb, '2026-12-23T00:00:00Z', '2026-12-23T00:00:00Z'),
             ('cyc-a', 'cyc-a', NULL, '', 'org/cyc-a', '{}'::jsonb, '2026-12-23T00:00:00Z', '2026-12-23T00:00:00Z'),
             ('cyc-a-old', 'Cyc A', 'cyc-b', 'A', 'org/cyc-a', '{}'::jsonb, '2026-12-22T00:00:00Z', '2026-12-22T00:00:00Z'),
             ('cyc-b', 'cyc-b', NULL, '', 'org/cyc-b', '{}'::jsonb, '2026-12-23T00:00:00Z', '2026-12-23T00:00:00Z'),
             ('cyc-b-old', 'Cyc B', 'cyc-a', 'B', 'org/cyc-b', '{}'::jsonb, '2026-12-22T00:00:00Z', '2026-12-22T00:00:00Z'),
             ('self-repo', 'self-repo', NULL, '', 'org/self-repo', '{}'::jsonb, '2026-12-23T00:00:00Z', '2026-12-23T00:00:00Z'),
             ('self-old', 'Self', 'self-repo', 'Self desc', 'org/self-repo', '{}'::jsonb, '2026-12-22T00:00:00Z', '2026-12-22T00:00:00Z'),
             ('keep-b', 'keep-b', NULL, '', 'org/keep-b', '{}'::jsonb, '2026-12-23T00:00:00Z', '2026-12-23T00:00:00Z'),
             ('keep-a', 'Keep A', 'keep-b', 'Keep A desc', 'org/keep-a', '{}'::jsonb, '2026-12-22T00:00:00Z', '2026-12-22T00:00:00Z'),
             ('keep-b-old', 'Keep B', 'keep-a', 'Keep B desc', 'org/keep-b', '{}'::jsonb, '2026-12-22T00:00:00Z', '2026-12-22T00:00:00Z')",
        )
        .execute(db.store.pool())
        .await
        .expect("seed projects");

        let old_doc_id: uuid::Uuid = sqlx::query_scalar(
            "INSERT INTO kb_documents (project_slug, kind, title, source_ref, body_md, content_sha256, created_at, updated_at)
             VALUES ('redlamp-me', 'doc', 'Old Shared Doc', 'shared/doc', 'old', 'sha2', '2026-12-24T00:00:00Z', '2026-12-24T00:00:00Z')
             RETURNING id",
        )
        .fetch_one(db.store.pool())
        .await
        .expect("seed old shared doc");
        let new_doc_id: uuid::Uuid = sqlx::query_scalar(
            "INSERT INTO kb_documents (project_slug, kind, title, source_ref, body_md, content_sha256, created_at, updated_at)
             VALUES ('redlamp.me', 'doc', 'New Shared Doc', 'shared/doc', 'new', 'sha3', '2026-12-28T00:00:00Z', '2026-12-28T00:00:00Z')
             RETURNING id",
        )
        .fetch_one(db.store.pool())
        .await
        .expect("seed new shared doc");
        sqlx::query(
            "INSERT INTO kb_documents (project_slug, kind, title, source_ref, body_md, content_sha256, created_at, updated_at) VALUES
             ('rapira-benchmarks', 'doc', 'Bench Plan', 'benchmarks/plan', 'body', 'sha1', '2026-12-21T00:00:00Z', '2026-12-21T00:00:00Z'),
             ('redlamp-me', 'doc', 'Unique Redlamp Doc', 'redlamp/unique', 'uniq', 'sha4', '2026-12-24T00:00:00Z', '2026-12-24T00:00:00Z'),
             ('a-tools-dup', 'doc', 'Dup Tools Doc', 'tools/dup', 'dup', 'sha5', '2026-12-23T00:00:00Z', '2026-12-23T00:00:00Z')",
        )
        .execute(db.store.pool())
        .await
        .expect("seed docs");
        sqlx::query(
            "INSERT INTO kb_chunks (doc_id, chunk_index, heading, content) VALUES
             ($1, 0, 'Old', 'old chunk'),
             ($2, 0, 'New', 'new chunk')",
        )
        .bind(old_doc_id)
        .bind(new_doc_id)
        .execute(db.store.pool())
        .await
        .expect("seed chunks");

        sqlx::query(
            "INSERT INTO kb_benchmarks (project_slug, suite, name, metrics_json) VALUES
             ('rapira-benchmarks', 'ci', 'default', '{\"rps\":100}'::jsonb),
             ('redlamp-me', 'ui', 'fps', '{\"fps\":60}'::jsonb)",
        )
        .execute(db.store.pool())
        .await
        .expect("seed benchmarks");

        sqlx::query(
            "INSERT INTO kb_reviews (id, project_slug, repo_full_name, title, status, depth, created_at, updated_at) VALUES
             ('rev-bench-1', 'rapira-benchmarks', 'rapira-rs/benchmarks', 'Bench review', 'open', 'standard', '2026-12-28T00:00:00Z', '2026-12-28T00:00:00Z'),
             ('rev-redlamp-1', 'redlamp.me', 'rustatian/redlamp.me', 'Redlamp review', 'approved', 'standard', '2026-12-28T00:00:00Z', '2026-12-28T00:00:00Z')",
        )
        .execute(db.store.pool())
        .await
        .expect("seed reviews");

        db.store.migrate().await.expect("apply migration 046");
        db.store
            .migrate()
            .await
            .expect("re-running migrate must be idempotent");

        let slugs: Vec<String> =
            sqlx::query_scalar("SELECT slug FROM kb_projects ORDER BY slug COLLATE \"C\" ASC")
                .fetch_all(db.store.pool())
                .await
                .unwrap();
        assert_eq!(
            slugs,
            vec![
                "a-tools",
                "b-tools",
                "benchmarks",
                "child-repo",
                "cyc-a",
                "cyc-b",
                "general",
                "keep-a",
                "keep-b",
                "org-general",
                "parent-repo",
                "rapira",
                "redlamp.me",
                "self-repo",
                "surviving-child",
            ]
        );

        let bench = sqlx::query(
            "SELECT name, parent_slug, description FROM kb_projects WHERE slug = 'benchmarks'",
        )
        .fetch_one(db.store.pool())
        .await
        .unwrap();
        assert_eq!(bench.get::<String, _>("name"), "Rapira Benchmarks");
        assert_eq!(
            bench.get::<Option<String>, _>("parent_slug").as_deref(),
            Some("rapira")
        );
        assert_eq!(bench.get::<String, _>("description"), "Bench harness");

        let redlamp = sqlx::query(
            "SELECT name, parent_slug, description, metadata_json, created_at, updated_at
             FROM kb_projects WHERE slug = 'redlamp.me'",
        )
        .fetch_one(db.store.pool())
        .await
        .unwrap();
        assert_eq!(redlamp.get::<String, _>("name"), "Redlamp.me");
        assert_eq!(
            redlamp.get::<Option<String>, _>("parent_slug").as_deref(),
            Some("rapira")
        );
        assert_eq!(
            redlamp.get::<String, _>("description"),
            "Algorithms platform"
        );
        let meta: sqlx::types::Json<serde_json::Value> = redlamp.get("metadata_json");
        assert_eq!(
            meta.0,
            serde_json::json!({
                "tier": "core",
                "legacy": "kept",
                "donor_shared": "d1",
                "extra": "yes",
                "shared": "target"
            })
        );
        assert_eq!(
            redlamp
                .get::<chrono::DateTime<chrono::Utc>, _>("created_at")
                .to_rfc3339(),
            "2026-12-20T00:00:00+00:00"
        );
        assert_eq!(
            redlamp
                .get::<chrono::DateTime<chrono::Utc>, _>("updated_at")
                .to_rfc3339(),
            "2026-12-29T00:00:00+00:00"
        );

        let parents: Vec<(String, Option<String>)> = sqlx::query_as(
            "SELECT slug, parent_slug FROM kb_projects
             WHERE slug IN ('child-repo', 'surviving-child', 'cyc-a', 'cyc-b', 'self-repo', 'keep-a', 'keep-b')
             ORDER BY slug COLLATE \"C\" ASC",
        )
        .fetch_all(db.store.pool())
        .await
        .unwrap();
        assert_eq!(
            parents,
            vec![
                ("child-repo".to_string(), Some("parent-repo".to_string())),
                ("cyc-a".to_string(), None),
                ("cyc-b".to_string(), None),
                ("keep-a".to_string(), Some("keep-b".to_string())),
                ("keep-b".to_string(), None),
                ("self-repo".to_string(), None),
                (
                    "surviving-child".to_string(),
                    Some("parent-repo".to_string())
                ),
            ]
        );

        let redlamp_doc_titles: Vec<String> = sqlx::query_scalar(
            "SELECT title FROM kb_documents WHERE project_slug = 'redlamp.me' ORDER BY source_ref ASC",
        )
        .fetch_all(db.store.pool())
        .await
        .unwrap();
        assert_eq!(
            redlamp_doc_titles,
            vec!["Unique Redlamp Doc", "New Shared Doc"]
        );

        let chunk_contents: Vec<String> =
            sqlx::query_scalar("SELECT content FROM kb_chunks ORDER BY content ASC")
                .fetch_all(db.store.pool())
                .await
                .unwrap();
        assert_eq!(chunk_contents, vec!["new chunk"]);

        let bench_counts = sqlx::query(
            "SELECT
                (SELECT COUNT(*) FROM kb_documents WHERE project_slug = 'benchmarks') AS docs,
                (SELECT COUNT(*) FROM kb_documents WHERE project_slug = 'a-tools') AS tools_docs,
                (SELECT COUNT(*) FROM kb_benchmarks WHERE project_slug = 'benchmarks') AS benches,
                (SELECT COUNT(*) FROM kb_reviews WHERE project_slug = 'benchmarks') AS reviews,
                (SELECT COUNT(*) FROM kb_benchmarks WHERE project_slug = 'redlamp.me') AS rl_benches,
                (SELECT COUNT(*) FROM kb_reviews WHERE project_slug = 'redlamp.me') AS rl_reviews",
        )
        .fetch_one(db.store.pool())
        .await
        .unwrap();
        assert_eq!(bench_counts.get::<i64, _>("docs"), 1);
        assert_eq!(bench_counts.get::<i64, _>("tools_docs"), 1);
        assert_eq!(bench_counts.get::<i64, _>("benches"), 1);
        assert_eq!(bench_counts.get::<i64, _>("reviews"), 1);
        assert_eq!(bench_counts.get::<i64, _>("rl_benches"), 1);
        assert_eq!(bench_counts.get::<i64, _>("rl_reviews"), 1);

        let dup_err = sqlx::query(
            "INSERT INTO kb_projects (slug, name, repo_full_name) VALUES ('dup-bench', 'Dup', 'RAPIRA-RS/BENCHMARKS')",
        )
        .execute(db.store.pool())
        .await
        .expect_err("unique repo_full_name index must reject case-insensitive duplicate");
        let code = dup_err
            .as_database_error()
            .and_then(|e| e.code())
            .unwrap_or_default();
        assert_eq!(code.as_ref(), "23505");

        db.drop_schema().await;
    }

    #[tokio::test]
    async fn migrate_047_simplifies_review_schema_and_rebuilds_tsv() {
        let db = TestDb::new_unmigrated().await;
        let mut conn = db.store.pool().acquire().await.expect("acquire conn");
        apply_migrations(&mut conn, &MIGRATIONS[..3])
            .await
            .expect("apply 044, 045, and 046");
        drop(conn);

        sqlx::query(
            "INSERT INTO kb_projects (slug, name, repo_full_name) VALUES ('demo', 'Demo', 'org/demo')",
        )
        .execute(db.store.pool())
        .await
        .expect("seed project");
        sqlx::query(
            "INSERT INTO kb_reviews (id, project_slug, repo_full_name, title, status, depth, created_at, updated_at)
             VALUES ('rev-mig-47', 'demo', 'org/demo', 'Test', 'changes_requested', 'deep', '2026-12-28T00:00:00Z', '2026-12-28T00:00:00Z')",
        )
        .execute(db.store.pool())
        .await
        .expect("seed review");
        sqlx::query(
            "INSERT INTO kb_review_revisions (review_id, revision, snapshot_origin, depth, created_at)
             VALUES ('rev-mig-47', 1, 'working_tree', 'deep', '2026-12-28T00:00:00Z')",
        )
        .execute(db.store.pool())
        .await
        .expect("seed revision");
        sqlx::query(
            "INSERT INTO kb_review_audits (id, review_id, revision, mode, depth, status, created_at, updated_at)
             VALUES ('rev-mig-47-a1', 'rev-mig-47', 1, 'full', 'deep', 'awaiting_human', '2026-12-28T00:00:00Z', '2026-12-28T00:00:00Z')",
        )
        .execute(db.store.pool())
        .await
        .expect("seed audit");
        sqlx::query(
            "INSERT INTO kb_review_findings (
                review_id, finding_id, audit_id, revision, severity, likelihood, category,
                title, verification_status, verifier_note, dispute_note, created_at, updated_at
             ) VALUES (
                'rev-mig-47', 1, 'rev-mig-47-a1', 1, 'high', 'high', 'bug',
                'Race bug', 'disputed', 'quorum guard check', 'old dispute proof',
                '2026-12-28T00:00:00Z', '2026-12-28T00:00:00Z'
             )",
        )
        .execute(db.store.pool())
        .await
        .expect("seed disputed finding");

        db.store.migrate().await.expect("apply migration 047");
        db.store
            .migrate()
            .await
            .expect("re-running migrate must be idempotent");

        let review_status: String =
            sqlx::query_scalar("SELECT status FROM kb_reviews WHERE id = 'rev-mig-47'")
                .fetch_one(db.store.pool())
                .await
                .expect("read review status");
        assert_eq!(review_status, "open");

        let status: String = sqlx::query_scalar(
            "SELECT verification_status FROM kb_review_findings WHERE review_id = 'rev-mig-47' AND finding_id = 1",
        )
        .fetch_one(db.store.pool())
        .await
        .expect("read status");
        assert_eq!(status, "verified");

        let dropped_cols: i64 = sqlx::query_scalar(
            "SELECT COUNT(*)::bigint FROM information_schema.columns
             WHERE table_schema = current_schema()
               AND (
                   (table_name = 'kb_reviews' AND column_name = 'depth')
                   OR (table_name = 'kb_review_revisions' AND column_name IN ('snapshot_origin', 'depth'))
                   OR (table_name = 'kb_review_audits' AND column_name = 'depth')
                   OR (table_name = 'kb_review_findings' AND column_name = 'dispute_note')
               )",
        )
        .fetch_one(db.store.pool())
        .await
        .expect("check dropped columns");
        assert_eq!(dropped_cols, 0);

        let tsv_matches_verifier: bool = sqlx::query_scalar(
            "SELECT tsv @@ plainto_tsquery('english', 'quorum')
             FROM kb_review_findings
             WHERE review_id = 'rev-mig-47' AND finding_id = 1",
        )
        .fetch_one(db.store.pool())
        .await
        .expect("check rebuilt tsv");
        assert!(tsv_matches_verifier);

        let review_check_err = sqlx::query(
            "INSERT INTO kb_reviews (id, project_slug, repo_full_name, title, status, created_at, updated_at)
             VALUES ('rev-mig-47-bad', 'demo', 'org/demo', 'Bad', 'changes_requested', '2026-12-28T00:00:00Z', '2026-12-28T00:00:00Z')",
        )
        .execute(db.store.pool())
        .await
        .expect_err("changes_requested status must fail CHECK constraint");
        assert_eq!(
            review_check_err
                .as_database_error()
                .and_then(|e| e.code())
                .unwrap_or_default()
                .as_ref(),
            "23514"
        );

        let check_err = sqlx::query(
            "INSERT INTO kb_review_findings (
                review_id, finding_id, audit_id, revision, severity, likelihood, category,
                title, verification_status, created_at, updated_at
             ) VALUES (
                'rev-mig-47', 2, 'rev-mig-47-a1', 1, 'low', 'low', 'bug',
                'Rejected', 'disputed', '2026-12-28T00:00:00Z', '2026-12-28T00:00:00Z'
             )",
        )
        .execute(db.store.pool())
        .await
        .expect_err("disputed status must fail CHECK constraint");
        assert_eq!(
            check_err
                .as_database_error()
                .and_then(|e| e.code())
                .unwrap_or_default()
                .as_ref(),
            "23514"
        );

        db.drop_schema().await;
    }

    #[tokio::test]
    async fn migrate_048_adds_revision_eval_metadata_columns() {
        let db = TestDb::new_unmigrated().await;
        let mut conn = db.store.pool().acquire().await.expect("acquire conn");
        apply_migrations(&mut conn, &MIGRATIONS[..4])
            .await
            .expect("apply 044 through 047");
        drop(conn);

        sqlx::query(
            "INSERT INTO kb_projects (slug, name, repo_full_name) VALUES ('demo', 'Demo', 'org/demo')",
        )
        .execute(db.store.pool())
        .await
        .expect("seed project");
        sqlx::query(
            "INSERT INTO kb_reviews (id, project_slug, repo_full_name, title, status, created_at, updated_at)
             VALUES ('rev-mig-48', 'demo', 'org/demo', 'Test', 'open', '2026-12-28T00:00:00Z', '2026-12-28T00:00:00Z')",
        )
        .execute(db.store.pool())
        .await
        .expect("seed review");
        sqlx::query(
            "INSERT INTO kb_review_revisions (review_id, revision, created_at)
             VALUES ('rev-mig-48', 1, '2026-12-28T00:00:00Z')",
        )
        .execute(db.store.pool())
        .await
        .expect("seed pre-existing revision");

        db.store.migrate().await.expect("apply migration 048");
        db.store
            .migrate()
            .await
            .expect("re-running migrate must be idempotent");

        let row = sqlx::query(
            "SELECT snapshot_key, file_count, added_lines, deleted_lines, gate_json
             FROM kb_review_revisions
             WHERE review_id = 'rev-mig-48' AND revision = 1",
        )
        .fetch_one(db.store.pool())
        .await
        .expect("read migrated revision");
        assert_eq!(row.get::<String, _>("snapshot_key"), "");
        assert_eq!(row.get::<i32, _>("file_count"), 0);
        assert_eq!(row.get::<i32, _>("added_lines"), 0);
        assert_eq!(row.get::<i32, _>("deleted_lines"), 0);
        assert!(
            row.get::<Option<serde_json::Value>, _>("gate_json")
                .is_none()
        );

        db.drop_schema().await;
    }
}
