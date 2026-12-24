//! PostgreSQL integration tests for the 044 KB schema, store, hybrid search, and orchestration.

use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use krakozhia_api::kb::{
    KB_EMBEDDING_DIMENSIONS, KB_EMBEDDING_MODEL, KB_MAX_DOC_BYTES, KbDocumentKind, KbSearchRequest,
    ListKbDocsRequest, PatchKbProjectRequest, QueryKbBenchmarksRequest, RecordKbBenchmarkRequest,
    SaveKbDocRequest, UpsertKbProjectRequest,
};
use krakozhia_api::types::{CreateReviewRequest, FileChangeType, ReviewFileInput};
use krakozhia_server::kb::embedder::GeminiEmbedder;
use krakozhia_server::kb::{save_document, search_documents};
use krakozhia_server::store::kb::{
    KbChunkWrite, KbDocUpsertInput, KbExistingDocCheck, KbSearchParams,
};
use krakozhia_server::store::{Store, StoreError};
use pgvector::Vector;
use serde_json::json;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{AssertSqlSafe, PgPool, Row};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use uuid::Uuid;

struct TestDb {
    schema: String,
    admin_pool: PgPool,
    store: Store,
}

impl TestDb {
    async fn migrated() -> Self {
        let dsn = std::env::var("KRAKOZHIA_TEST_DSN")
            .expect("KRAKOZHIA_TEST_DSN must be set for KB store integration tests");
        let schema = format!("test_{}", Uuid::new_v4().simple());
        assert!(
            schema
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'),
            "invalid test schema: {schema}"
        );

        let admin_pool = PgPoolOptions::new()
            .max_connections(2)
            .connect(&dsn)
            .await
            .expect("connect admin pool");
        let mut ext_tx = admin_pool.begin().await.expect("begin extensions tx");
        sqlx::query("SELECT pg_advisory_xact_lock(hashtext('krakozhia_test_extensions'))")
            .execute(&mut *ext_tx)
            .await
            .expect("lock test extensions");
        sqlx::query("CREATE EXTENSION IF NOT EXISTS vector SCHEMA public")
            .execute(&mut *ext_tx)
            .await
            .expect("create vector extension");
        sqlx::query("CREATE EXTENSION IF NOT EXISTS pg_trgm SCHEMA public")
            .execute(&mut *ext_tx)
            .await
            .expect("create pg_trgm extension");
        ext_tx.commit().await.expect("commit extensions tx");

        let create_sql = format!("CREATE SCHEMA \"{schema}\"");
        sqlx::query(AssertSqlSafe(create_sql))
            .execute(&admin_pool)
            .await
            .expect("create isolated test schema");

        let connect_opts = PgConnectOptions::from_str(&dsn).expect("parse KRAKOZHIA_TEST_DSN");
        let schema_for_hook = schema.clone();
        let pool = PgPoolOptions::new()
            .max_connections(4)
            .after_connect(move |conn, _meta| {
                let target = schema_for_hook.clone();
                Box::pin(async move {
                    let set_sql = format!("SET search_path TO \"{target}\", public");
                    sqlx::query(AssertSqlSafe(set_sql)).execute(conn).await?;
                    Ok(())
                })
            })
            .connect_with(connect_opts)
            .await
            .expect("connect schema-scoped pool");

        let store = Store::from_pool(pool);
        store.migrate().await.expect("run migrations");
        Self {
            schema,
            admin_pool,
            store,
        }
    }

    async fn teardown(self) {
        self.store.pool().close().await;
        let drop_sql = format!("DROP SCHEMA IF EXISTS \"{}\" CASCADE", self.schema);
        sqlx::query(AssertSqlSafe(drop_sql))
            .execute(&self.admin_pool)
            .await
            .expect("drop isolated test schema");
        self.admin_pool.close().await;
    }
}

fn basis_vec(axis: usize) -> Vec<f32> {
    let mut v = vec![0.0_f32; KB_EMBEDDING_DIMENSIONS];
    v[axis] = 1.0;
    v
}

fn blended_vec(primary_axis: usize, secondary_axis: usize, secondary_weight: f32) -> Vec<f32> {
    let mut v = vec![0.0_f32; KB_EMBEDDING_DIMENSIONS];
    v[primary_axis] = 1.0;
    v[secondary_axis] = secondary_weight;
    let norm = (1.0 + secondary_weight * secondary_weight).sqrt();
    v[primary_axis] /= norm;
    v[secondary_axis] /= norm;
    v
}

fn project_req(slug: &str, name: &str, parent_slug: Option<&str>) -> UpsertKbProjectRequest {
    UpsertKbProjectRequest {
        slug: slug.to_string(),
        name: name.to_string(),
        parent_slug: parent_slug.map(str::to_string),
        description: String::new(),
        repo_full_name: String::new(),
        metadata_json: json!({}),
    }
}

fn test_api_key() -> String {
    concat!("AIzaSy", "TestKey", "0123456789abcdef").to_string()
}

fn synthetic_github_secret() -> String {
    concat!("ghp_", "ABCDEFGHIJKLMNOPQRSTUVWXYZ", "1234567890").to_string()
}

struct MockGeminiServer {
    base_url: String,
    calls: Arc<AtomicUsize>,
    fail_on_marker: Arc<AtomicBool>,
    handle: tokio::task::JoinHandle<()>,
}

impl MockGeminiServer {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock");
        let addr = listener.local_addr().expect("mock addr");
        let calls = Arc::new(AtomicUsize::new(0));
        let fail_on_marker = Arc::new(AtomicBool::new(false));
        let calls_ref = Arc::clone(&calls);
        let fail_ref = Arc::clone(&fail_on_marker);

        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                calls_ref.fetch_add(1, Ordering::SeqCst);
                let should_fail = fail_ref.load(Ordering::SeqCst);
                tokio::spawn(async move {
                    let body_text = read_http_body(&mut stream).await;
                    if should_fail && body_text.contains("FAIL_EMBED") {
                        let resp = r#"{"error":{"message":"simulated embed failure"}}"#;
                        write_http_response(&mut stream, "500 Internal Server Error", resp).await;
                    } else {
                        let values = basis_vec(0);
                        let resp = json!({ "embedding": { "values": values } }).to_string();
                        write_http_response(&mut stream, "200 OK", &resp).await;
                    }
                });
            }
        });

        Self {
            base_url: format!("http://{addr}"),
            calls,
            fail_on_marker,
            handle,
        }
    }

    fn call_count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn stop(self) {
        self.handle.abort();
    }
}

async fn read_http_body(stream: &mut TcpStream) -> String {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let header_end = loop {
        let n = stream.read(&mut tmp).await.expect("read request");
        if n == 0 {
            return String::new();
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
    };
    let headers = String::from_utf8_lossy(&buf[..header_end]);
    let content_length = headers
        .split("\r\n")
        .find_map(|line| {
            let (k, v) = line.split_once(':')?;
            k.eq_ignore_ascii_case("content-length")
                .then(|| v.trim().parse::<usize>().ok())
                .flatten()
        })
        .unwrap_or(0);
    while buf.len() < header_end + content_length {
        let n = stream.read(&mut tmp).await.expect("read body");
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
    }
    String::from_utf8_lossy(&buf[header_end..]).to_string()
}

async fn write_http_response(stream: &mut TcpStream, status: &str, body: &str) {
    let raw = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(raw.as_bytes()).await;
    let _ = stream.shutdown().await;
}

#[tokio::test]
async fn migration_is_idempotent_and_creates_extensions_tables_and_indexes() {
    let db = TestDb::migrated().await;
    db.store.migrate().await.expect("second migrate succeeds");

    let exts: Vec<String> = sqlx::query_scalar(
        "SELECT extname FROM pg_extension WHERE extname IN ('vector', 'pg_trgm') ORDER BY extname",
    )
    .fetch_all(db.store.pool())
    .await
    .expect("query extensions");
    assert_eq!(exts, vec!["pg_trgm", "vector"]);

    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT tablename FROM pg_tables
         WHERE schemaname = current_schema() AND tablename LIKE 'kb_%'
         ORDER BY tablename",
    )
    .fetch_all(db.store.pool())
    .await
    .expect("query tables");
    assert_eq!(
        tables,
        vec!["kb_benchmarks", "kb_chunks", "kb_documents", "kb_projects"]
    );

    let indexes: Vec<String> = sqlx::query_scalar(
        "SELECT indexname FROM pg_indexes
         WHERE schemaname = current_schema() AND indexname LIKE 'kb_%'
         ORDER BY indexname",
    )
    .fetch_all(db.store.pool())
    .await
    .expect("query indexes");
    for expected in [
        "kb_benchmarks_commit_idx",
        "kb_benchmarks_lookup_idx",
        "kb_chunks_content_trgm_idx",
        "kb_chunks_embedding_hnsw_idx",
        "kb_chunks_tsv_gin_idx",
        "kb_documents_project_source_ref_uidx",
        "kb_documents_project_updated_idx",
        "kb_documents_tags_gin_idx",
        "kb_projects_parent_slug_idx",
    ] {
        assert!(
            indexes.iter().any(|idx| idx == expected),
            "missing index {expected} in {indexes:?}"
        );
    }

    db.teardown().await;
}

#[tokio::test]
async fn project_crud_enforces_hierarchy_cycles_and_delete_restrict() {
    let db = TestDb::migrated().await;

    let root = db
        .store
        .upsert_kb_project(&UpsertKbProjectRequest {
            slug: "Root".to_string(),
            name: "Root Org".to_string(),
            parent_slug: None,
            description: "top level".to_string(),
            repo_full_name: "owner/root.git".to_string(),
            metadata_json: json!({"tier": 1}),
        })
        .await
        .expect("create root");
    assert_eq!(root.slug, "root");
    assert_eq!(root.repo_full_name, "owner/root");

    let fetched = db.store.get_kb_project("ROOT").await.expect("get root");
    assert_eq!(fetched.name, "Root Org");

    let mid = db
        .store
        .upsert_kb_project(&project_req("mid", "Middle", Some("root")))
        .await
        .expect("create mid");
    assert_eq!(mid.parent_slug.as_deref(), Some("root"));

    let leaf = db
        .store
        .upsert_kb_project(&project_req("leaf", "Leaf", Some("mid")))
        .await
        .expect("create leaf");
    assert_eq!(leaf.parent_slug.as_deref(), Some("mid"));

    let all = db.store.list_kb_projects(None).await.expect("list all");
    assert_eq!(
        all.iter().map(|p| p.slug.as_str()).collect::<Vec<_>>(),
        vec!["leaf", "mid", "root"]
    );
    let children = db
        .store
        .list_kb_projects(Some("root"))
        .await
        .expect("list children");
    assert_eq!(
        children.iter().map(|p| p.slug.as_str()).collect::<Vec<_>>(),
        vec!["mid"]
    );

    // Omitted parent_slug preserves the existing parent.
    let kept = db
        .store
        .patch_kb_project(
            "leaf",
            &PatchKbProjectRequest {
                name: Some("Leaf Renamed".to_string()),
                ..Default::default()
            },
        )
        .await
        .expect("patch leaf name");
    assert_eq!(kept.name, "Leaf Renamed");
    assert_eq!(kept.parent_slug.as_deref(), Some("mid"));

    // Explicit null clears parent_slug; setting it back works.
    let cleared = db
        .store
        .patch_kb_project(
            "leaf",
            &PatchKbProjectRequest {
                parent_slug: Some(None),
                ..Default::default()
            },
        )
        .await
        .expect("clear parent");
    assert_eq!(cleared.parent_slug, None);

    let reattached = db
        .store
        .patch_kb_project(
            "leaf",
            &PatchKbProjectRequest {
                parent_slug: Some(Some("mid".to_string())),
                ..Default::default()
            },
        )
        .await
        .expect("reattach parent");
    assert_eq!(reattached.parent_slug.as_deref(), Some("mid"));

    // Empty string parent_slug in patch is rejected.
    let empty_parent = db
        .store
        .patch_kb_project(
            "leaf",
            &PatchKbProjectRequest {
                parent_slug: Some(Some("   ".to_string())),
                ..Default::default()
            },
        )
        .await
        .expect_err("empty parent rejected");
    assert!(matches!(empty_parent, StoreError::InvalidArgument(_)));

    // Self-parent is rejected.
    let self_parent = db
        .store
        .upsert_kb_project(&project_req("root", "Root", Some("root")))
        .await
        .expect_err("self-parent rejected");
    assert!(matches!(self_parent, StoreError::InvalidArgument(_)));

    // Indirect cycle root -> leaf -> mid -> root is rejected.
    let cycle = db
        .store
        .patch_kb_project(
            "root",
            &PatchKbProjectRequest {
                parent_slug: Some(Some("leaf".to_string())),
                ..Default::default()
            },
        )
        .await
        .expect_err("indirect cycle rejected");
    assert!(matches!(cycle, StoreError::InvalidArgument(_)));

    // Missing parent returns NotFound.
    let missing_parent = db
        .store
        .upsert_kb_project(&project_req("orphan", "Orphan", Some("ghost")))
        .await
        .expect_err("missing parent rejected");
    assert!(matches!(missing_parent, StoreError::NotFound(_)));

    // ON DELETE RESTRICT maps to StoreError::Conflict.
    let delete_parent = db
        .store
        .delete_kb_project("root")
        .await
        .expect_err("parent delete blocked");
    assert!(
        matches!(delete_parent, StoreError::Conflict(_)),
        "expected Conflict, got {delete_parent:?}"
    );

    // Secret in project description is rejected without echoing the secret.
    let secret = synthetic_github_secret();
    let secret_err = db
        .store
        .upsert_kb_project(&UpsertKbProjectRequest {
            slug: "sec".to_string(),
            name: "Sec".to_string(),
            parent_slug: None,
            description: format!("leaked {secret}"),
            repo_full_name: String::new(),
            metadata_json: json!({}),
        })
        .await
        .expect_err("secret rejected");
    assert!(matches!(secret_err, StoreError::InvalidArgument(_)));
    assert!(!secret_err.to_string().contains(&secret));

    db.store.delete_kb_project("leaf").await.expect("del leaf");
    db.store.delete_kb_project("mid").await.expect("del mid");
    db.store.delete_kb_project("root").await.expect("del root");
    db.teardown().await;
}

#[tokio::test]
async fn document_crud_reembed_reuse_partial_failure_and_secret_scan() {
    let db = TestDb::migrated().await;
    let mock = MockGeminiServer::start().await;
    let embedder = GeminiEmbedder::new(&mock.base_url, Some(test_api_key())).expect("embedder");

    db.store
        .upsert_kb_project(&project_req("org", "Org", None))
        .await
        .expect("org");
    db.store
        .upsert_kb_project(&project_req("team", "Team", Some("org")))
        .await
        .expect("team");
    db.store
        .upsert_kb_project(&project_req("svc", "Service", Some("team")))
        .await
        .expect("svc");

    let saved = save_document(
        &db.store,
        &embedder,
        &SaveKbDocRequest {
            project_slug: "team".to_string(),
            kind: KbDocumentKind::Doc,
            title: "Runbook".to_string(),
            body_md: "# Start\n\nFirst section.\n\n## Stop\n\nSecond section.".to_string(),
            source_ref: "docs/runbook.md".to_string(),
            tags: vec![" Ops ".to_string(), "ops".to_string(), "Go".to_string()],
        },
    )
    .await
    .expect("save doc");
    assert_eq!(saved.chunk_count, 2);
    assert_eq!(saved.embedded_chunks, 2);
    assert_eq!(saved.document.embedding_model, KB_EMBEDDING_MODEL);
    assert_eq!(saved.document.tags, vec!["go", "ops"]);
    assert!(saved.warning.is_none());
    let calls_after_first = mock.call_count();
    assert_eq!(calls_after_first, 2);

    // Unchanged source_ref reuses existing embeddings without calling Gemini again.
    let reused = save_document(
        &db.store,
        &embedder,
        &SaveKbDocRequest {
            project_slug: "team".to_string(),
            kind: KbDocumentKind::Note,
            title: "Runbook".to_string(),
            body_md: "# Start\n\nFirst section.\n\n## Stop\n\nSecond section.".to_string(),
            source_ref: "docs/runbook.md".to_string(),
            tags: vec!["ops".to_string(), "go".to_string(), "updated".to_string()],
        },
    )
    .await
    .expect("save unchanged doc");
    assert_eq!(mock.call_count(), calls_after_first);
    assert_eq!(reused.document.id, saved.document.id);
    assert_eq!(reused.document.kind, KbDocumentKind::Note);
    assert_eq!(reused.document.tags, vec!["go", "ops", "updated"]);
    assert_eq!(reused.chunk_count, 2);
    assert_eq!(reused.embedded_chunks, 2);

    // Upsert with changed body replaces chunks cleanly.
    let replaced = save_document(
        &db.store,
        &embedder,
        &SaveKbDocRequest {
            project_slug: "team".to_string(),
            kind: KbDocumentKind::Doc,
            title: "Runbook".to_string(),
            body_md: "# Only One\n\nSingle replacement section.".to_string(),
            source_ref: "docs/runbook.md".to_string(),
            tags: vec!["ops".to_string()],
        },
    )
    .await
    .expect("replace doc");
    assert_eq!(replaced.document.id, saved.document.id);
    assert_eq!(replaced.chunk_count, 1);
    let doc_uuid = Uuid::parse_str(&saved.document.id).expect("uuid");
    let chunk_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM kb_chunks WHERE doc_id = $1")
        .bind(doc_uuid)
        .fetch_one(db.store.pool())
        .await
        .expect("count chunks");
    assert_eq!(chunk_count, 1);

    let by_id = db
        .store
        .get_kb_document_by_id(doc_uuid)
        .await
        .expect("get by id");
    let by_ref = db
        .store
        .get_kb_document_by_source_ref("team", "docs/runbook.md")
        .await
        .expect("get by source_ref");
    assert_eq!(by_id, by_ref);

    // Hierarchy listing + kind/tag/source_ref/limit filters.
    save_document(
        &db.store,
        &embedder,
        &SaveKbDocRequest {
            project_slug: "org".to_string(),
            kind: KbDocumentKind::Doc,
            title: "Org Policy".to_string(),
            body_md: "Org wide guidance.".to_string(),
            source_ref: "org/policy.md".to_string(),
            tags: vec!["policy".to_string()],
        },
    )
    .await
    .expect("org doc");
    save_document(
        &db.store,
        &embedder,
        &SaveKbDocRequest {
            project_slug: "svc".to_string(),
            kind: KbDocumentKind::Note,
            title: "Svc Note".to_string(),
            body_md: "Service detail.".to_string(),
            source_ref: "svc/note.md".to_string(),
            tags: vec!["ops".to_string()],
        },
    )
    .await
    .expect("svc doc");

    let scoped = db
        .store
        .list_kb_documents(&ListKbDocsRequest {
            project_slug: Some("team".to_string()),
            include_parents: true,
            include_children: true,
            ..Default::default()
        })
        .await
        .expect("list scoped");
    assert_eq!(scoped.len(), 3);

    let parents_only = db
        .store
        .list_kb_documents(&ListKbDocsRequest {
            project_slug: Some("team".to_string()),
            include_parents: true,
            ..Default::default()
        })
        .await
        .expect("list parents");
    assert_eq!(parents_only.len(), 2);

    let filtered = db
        .store
        .list_kb_documents(&ListKbDocsRequest {
            project_slug: Some("team".to_string()),
            include_children: true,
            kind: Some(KbDocumentKind::Note),
            tags: vec!["ops".to_string()],
            source_ref: Some("svc/note.md".to_string()),
            limit: Some(1),
            ..Default::default()
        })
        .await
        .expect("list filtered");
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0].project_slug, "svc");

    // Partial embedding failure clears embedding_model and returns a warning.
    mock.fail_on_marker.store(true, Ordering::SeqCst);
    let partial = save_document(
        &db.store,
        &embedder,
        &SaveKbDocRequest {
            project_slug: "svc".to_string(),
            kind: KbDocumentKind::Doc,
            title: "Partial".to_string(),
            body_md: "# Good\n\nHealthy text.\n\n## Bad\n\nFAIL_EMBED chunk.".to_string(),
            source_ref: "svc/partial.md".to_string(),
            tags: vec![],
        },
    )
    .await
    .expect("save partial");
    assert_eq!(partial.chunk_count, 2);
    assert_eq!(partial.embedded_chunks, 1);
    assert_eq!(partial.document.embedding_model, "");
    assert!(partial.warning.is_some());

    // Saving the same partial doc retries embedding because embedding_model is empty.
    mock.fail_on_marker.store(false, Ordering::SeqCst);
    let retried = save_document(
        &db.store,
        &embedder,
        &SaveKbDocRequest {
            project_slug: "svc".to_string(),
            kind: KbDocumentKind::Doc,
            title: "Partial".to_string(),
            body_md: "# Good\n\nHealthy text.\n\n## Bad\n\nFAIL_EMBED chunk.".to_string(),
            source_ref: "svc/partial.md".to_string(),
            tags: vec![],
        },
    )
    .await
    .expect("retry partial");
    assert_eq!(retried.embedded_chunks, 2);
    assert_eq!(retried.document.embedding_model, KB_EMBEDDING_MODEL);
    assert!(retried.warning.is_none());

    // Secret in body_md is rejected without echoing the secret.
    let secret = synthetic_github_secret();
    let err = save_document(
        &db.store,
        &embedder,
        &SaveKbDocRequest {
            project_slug: "svc".to_string(),
            kind: KbDocumentKind::Note,
            title: "Leak".to_string(),
            body_md: format!("token={secret}"),
            source_ref: String::new(),
            tags: vec![],
        },
    )
    .await
    .expect_err("secret rejected");
    assert!(matches!(err, StoreError::InvalidArgument(_)));
    assert!(!err.to_string().contains(&secret));

    // Secrets in source_ref and tags are rejected without echoing them.
    let source_ref_err = save_document(
        &db.store,
        &embedder,
        &SaveKbDocRequest {
            project_slug: "svc".to_string(),
            kind: KbDocumentKind::Note,
            title: "Clean".to_string(),
            body_md: "clean body".to_string(),
            source_ref: format!("docs/{secret}.md"),
            tags: vec![],
        },
    )
    .await
    .expect_err("secret in source_ref rejected");
    assert!(matches!(source_ref_err, StoreError::InvalidArgument(_)));
    assert!(!source_ref_err.to_string().contains(&secret));

    let tag_err = save_document(
        &db.store,
        &embedder,
        &SaveKbDocRequest {
            project_slug: "svc".to_string(),
            kind: KbDocumentKind::Note,
            title: "Clean".to_string(),
            body_md: "clean body".to_string(),
            source_ref: String::new(),
            tags: vec![secret.clone()],
        },
    )
    .await
    .expect_err("secret in tag rejected");
    assert!(matches!(tag_err, StoreError::InvalidArgument(_)));
    assert!(!tag_err.to_string().contains(&secret));

    // Oversized body_md is rejected before chunking or embedding.
    let calls_before_oversized = mock.call_count();
    let oversized_err = save_document(
        &db.store,
        &embedder,
        &SaveKbDocRequest {
            project_slug: "svc".to_string(),
            kind: KbDocumentKind::Doc,
            title: "Oversized".to_string(),
            body_md: "a".repeat(KB_MAX_DOC_BYTES + 1),
            source_ref: "svc/oversized.md".to_string(),
            tags: vec![],
        },
    )
    .await
    .expect_err("oversized body rejected");
    assert!(matches!(oversized_err, StoreError::InvalidArgument(_)));
    assert_eq!(mock.call_count(), calls_before_oversized);

    // touch_unchanged_kb_document returns Ok(None) when the guarded snapshot differs.
    let stale_check = KbExistingDocCheck {
        id: doc_uuid,
        title: "Stale Title".to_string(),
        content_sha256: replaced.document.content_sha256.clone(),
        embedding_model: replaced.document.embedding_model.clone(),
    };
    let skipped = db
        .store
        .touch_unchanged_kb_document(&stale_check, KbDocumentKind::Note, &[])
        .await
        .expect("stale touch returns Ok");
    assert_eq!(skipped, None);

    // Deleting a document cascades to kb_chunks.
    db.store
        .delete_kb_document(doc_uuid)
        .await
        .expect("delete doc");
    let remaining_chunks: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM kb_chunks WHERE doc_id = $1")
            .bind(doc_uuid)
            .fetch_one(db.store.pool())
            .await
            .expect("count deleted chunks");
    assert_eq!(remaining_chunks, 0);

    mock.stop();
    db.teardown().await;
}

#[tokio::test]
async fn hybrid_search_handles_filtered_hnsw_fts_trgm_rrf_dedup_and_scope() {
    let db = TestDb::migrated().await;

    for slug in ["noise", "parent", "target", "child"] {
        let parent = match slug {
            "target" => Some("parent"),
            "child" => Some("target"),
            _ => None,
        };
        db.store
            .upsert_kb_project(&project_req(slug, slug, parent))
            .await
            .expect("upsert project");
    }

    // Insert 60 chunks in `noise` closer to axis 0 than the 2 chunks in `target`.
    for i in 0..60 {
        let weight = (i as f32) * 0.001;
        let body_md = format!("Unrelated background memo {i}.");
        db.store
            .upsert_kb_document_with_chunks(KbDocUpsertInput {
                project_slug: "noise".to_string(),
                kind: KbDocumentKind::Note,
                title: format!("Noise {i}"),
                source_ref: format!("noise/{i}"),
                body_md: &body_md,
                tags: vec!["noise".to_string()],
                content_sha256: format!("noise-sha-{i}"),
                embedding_model: KB_EMBEDDING_MODEL.to_string(),
                chunks: vec![KbChunkWrite {
                    chunk_index: 0,
                    heading: "Noise".to_string(),
                    content: body_md.clone(),
                    embedding: Some(blended_vec(0, 1, weight)),
                }],
            })
            .await
            .expect("insert noise doc");
    }

    // Two target docs: one matches both FTS and vector closely; one matches vector only (distant from noise).
    let target_both = db
        .store
        .upsert_kb_document_with_chunks(KbDocUpsertInput {
            project_slug: "target".to_string(),
            kind: KbDocumentKind::Doc,
            title: "Target Both".to_string(),
            source_ref: "target/both".to_string(),
            body_md: "pgvector hnsw iterative scan guide",
            tags: vec!["db".to_string()],
            content_sha256: "target-both-sha".to_string(),
            embedding_model: KB_EMBEDDING_MODEL.to_string(),
            chunks: vec![
                KbChunkWrite {
                    chunk_index: 0,
                    heading: "Intro".to_string(),
                    content: "overview notes without query keywords".to_string(),
                    embedding: Some(blended_vec(0, 2, 0.45)),
                },
                KbChunkWrite {
                    chunk_index: 1,
                    heading: "Details".to_string(),
                    content: "pgvector hnsw iterative scan details and benchmarks".to_string(),
                    embedding: Some(blended_vec(0, 2, 0.35)),
                },
            ],
        })
        .await
        .expect("insert target_both");

    let target_vec_only = db
        .store
        .upsert_kb_document_with_chunks(KbDocUpsertInput {
            project_slug: "target".to_string(),
            kind: KbDocumentKind::Doc,
            title: "Target Vector".to_string(),
            source_ref: "target/vec".to_string(),
            body_md: "vector recall note",
            tags: vec!["db".to_string()],
            content_sha256: "target-vec-sha".to_string(),
            embedding_model: KB_EMBEDDING_MODEL.to_string(),
            chunks: vec![KbChunkWrite {
                chunk_index: 0,
                heading: "Vector".to_string(),
                content: "completely different wording here".to_string(),
                embedding: Some(blended_vec(0, 3, 0.55)),
            }],
        })
        .await
        .expect("insert target_vec_only");

    // 1. Filtered HNSW iterative scan returns both target docs despite 60 closer noise chunks.
    let hits = db
        .store
        .search_kb(&KbSearchParams {
            query: "pgvector hnsw iterative".to_string(),
            project_slug: Some("target".to_string()),
            include_parents: false,
            include_children: false,
            kind: None,
            tags: vec![],
            limit: 10,
            query_embedding: Some(basis_vec(0)),
        })
        .await
        .expect("filtered hybrid search");
    assert_eq!(hits.len(), 2, "expected deduplicated target hits: {hits:?}");
    assert_eq!(
        hits[0].doc_id, target_both.id,
        "FTS + vector RRF hit should outrank vector-only hit"
    );
    assert_eq!(hits[0].heading, "Details");
    assert_eq!(hits[1].doc_id, target_vec_only.id);

    // Confirm HNSW index is valid and planner uses it when seqscan is disabled.
    let mut tx = db.store.pool().begin().await.expect("begin explain hnsw");
    sqlx::query("SET LOCAL enable_seqscan = off")
        .execute(&mut *tx)
        .await
        .expect("disable seqscan");
    sqlx::query("SET LOCAL hnsw.iterative_scan = relaxed_order")
        .execute(&mut *tx)
        .await
        .expect("set iterative_scan");
    let hnsw_plan_rows = sqlx::query(
        "EXPLAIN SELECT id FROM kb_chunks WHERE embedding IS NOT NULL
         ORDER BY embedding <=> $1::vector ASC LIMIT 40",
    )
    .bind(Vector::from(basis_vec(0)))
    .fetch_all(&mut *tx)
    .await
    .expect("explain hnsw");
    let hnsw_plan: String = hnsw_plan_rows
        .iter()
        .map(|r| r.get::<String, _>(0))
        .collect::<Vec<_>>()
        .join("\n");
    tx.rollback().await.expect("rollback explain hnsw");
    assert!(
        hnsw_plan.contains("kb_chunks_embedding_hnsw_idx"),
        "expected HNSW index in plan:\n{hnsw_plan}"
    );

    // 2. pg_trgm word similarity finds a typo inside a ~1500-char chunk when FTS returns < 10 hits.
    let filler = "baseline operational guidance for distributed systems. ";
    let mut long_chunk = filler.repeat(12);
    long_chunk.push_str("Configure kubernetes ingress retries carefully. ");
    long_chunk.push_str(&filler.repeat(15));
    assert!(long_chunk.len() > 1400);

    let typo_doc = db
        .store
        .upsert_kb_document_with_chunks(KbDocUpsertInput {
            project_slug: "parent".to_string(),
            kind: KbDocumentKind::Doc,
            title: "Cluster Ingress".to_string(),
            source_ref: "parent/k8s".to_string(),
            body_md: &long_chunk,
            tags: vec!["infra".to_string()],
            content_sha256: "k8s-sha".to_string(),
            embedding_model: String::new(),
            chunks: vec![KbChunkWrite {
                chunk_index: 0,
                heading: "Ingress".to_string(),
                content: long_chunk.clone(),
                embedding: None,
            }],
        })
        .await
        .expect("insert typo doc");

    let child_doc = db
        .store
        .upsert_kb_document_with_chunks(KbDocUpsertInput {
            project_slug: "child".to_string(),
            kind: KbDocumentKind::Note,
            title: "Child Note".to_string(),
            source_ref: "child/note".to_string(),
            body_md: "exact phrase zzyzxtoken",
            tags: vec!["child".to_string()],
            content_sha256: "child-sha".to_string(),
            embedding_model: String::new(),
            chunks: vec![KbChunkWrite {
                chunk_index: 0,
                heading: "Child".to_string(),
                content: "exact phrase zzyzxtoken".to_string(),
                embedding: None,
            }],
        })
        .await
        .expect("insert child doc");

    let no_key_embedder = GeminiEmbedder::new("http://127.0.0.1:9", None).expect("no-key embedder");
    let trgm_res = search_documents(
        &db.store,
        &no_key_embedder,
        &KbSearchRequest {
            query: "kubernetis".to_string(),
            project_slug: Some("target".to_string()),
            include_parents: true,
            include_children: false,
            ..Default::default()
        },
    )
    .await
    .expect("trgm search");
    assert!(!trgm_res.used_embeddings);
    assert!(trgm_res.warning.is_some());
    assert_eq!(trgm_res.hits.len(), 1);
    assert_eq!(trgm_res.hits[0].doc_id, typo_doc.id);

    // Confirm pg_trgm GIN index is valid and usable for `content %> $1`.
    let mut tx = db.store.pool().begin().await.expect("begin explain trgm");
    sqlx::query("SET LOCAL enable_seqscan = off")
        .execute(&mut *tx)
        .await
        .expect("disable seqscan");
    sqlx::query("SET LOCAL pg_trgm.word_similarity_threshold = 0.3")
        .execute(&mut *tx)
        .await
        .expect("set word similarity");
    let trgm_plan_rows =
        sqlx::query("EXPLAIN SELECT id FROM kb_chunks WHERE content %> $1::text LIMIT 20")
            .bind("kubernetis")
            .fetch_all(&mut *tx)
            .await
            .expect("explain trgm");
    let trgm_plan: String = trgm_plan_rows
        .iter()
        .map(|r| r.get::<String, _>(0))
        .collect::<Vec<_>>()
        .join("\n");
    tx.rollback().await.expect("rollback explain trgm");
    assert!(
        trgm_plan.contains("kb_chunks_content_trgm_idx"),
        "expected trigram GIN index in plan:\n{trgm_plan}"
    );

    // 3. include_children finds child doc; excluding children omits it.
    let child_hits = db
        .store
        .search_kb(&KbSearchParams {
            query: "zzyzxtoken".to_string(),
            project_slug: Some("target".to_string()),
            include_parents: false,
            include_children: true,
            kind: None,
            tags: vec![],
            limit: 10,
            query_embedding: None,
        })
        .await
        .expect("child scope search");
    assert_eq!(child_hits.len(), 1);
    assert_eq!(child_hits[0].doc_id, child_doc.id);

    let scoped_out = db
        .store
        .search_kb(&KbSearchParams {
            query: "zzyzxtoken".to_string(),
            project_slug: Some("target".to_string()),
            include_parents: false,
            include_children: false,
            kind: None,
            tags: vec![],
            limit: 10,
            query_embedding: None,
        })
        .await
        .expect("scoped out search");
    assert!(scoped_out.is_empty());

    db.teardown().await;
}

#[tokio::test]
async fn benchmarks_and_store_stats_work_end_to_end() {
    let db = TestDb::migrated().await;

    db.store
        .upsert_kb_project(&project_req("krakozhia", "Krakozhia", None))
        .await
        .expect("project");

    let base = db
        .store
        .record_kb_benchmark(&RecordKbBenchmarkRequest {
            project_slug: "krakozhia".to_string(),
            suite: "search".to_string(),
            name: "hybrid_p95".to_string(),
            metrics_json: json!({"latency_ms": 100.0, "nested": {"qps": 50.0}}),
            commit_sha: "aaa111".to_string(),
            branch: "main".to_string(),
            env_label: "ci".to_string(),
            params_json: json!({"limit": 10}),
            notes_md: "baseline".to_string(),
        })
        .await
        .expect("record baseline");

    let curr = db
        .store
        .record_kb_benchmark(&RecordKbBenchmarkRequest {
            project_slug: "krakozhia".to_string(),
            suite: "search".to_string(),
            name: "hybrid_p95".to_string(),
            metrics_json: json!({"latency_ms": 80.0, "nested": {"qps": 75.0}}),
            commit_sha: "bbb222".to_string(),
            branch: "feat".to_string(),
            env_label: "ci".to_string(),
            params_json: json!({"limit": 10}),
            notes_md: "after tuning".to_string(),
        })
        .await
        .expect("record current");

    let both_err = db
        .store
        .query_kb_benchmarks(&QueryKbBenchmarksRequest {
            project_slug: "krakozhia".to_string(),
            baseline_id: Some(base.id.clone()),
            baseline_commit_sha: Some("aaa111".to_string()),
            ..Default::default()
        })
        .await
        .expect_err("reject both baselines");
    assert!(matches!(both_err, StoreError::InvalidArgument(_)));

    let by_id = db
        .store
        .query_kb_benchmarks(&QueryKbBenchmarksRequest {
            project_slug: "krakozhia".to_string(),
            suite: Some("search".to_string()),
            name: Some("hybrid_p95".to_string()),
            commit_sha: Some("bbb222".to_string()),
            env_label: Some("ci".to_string()),
            baseline_id: Some(base.id.clone()),
            limit: Some(10),
            ..Default::default()
        })
        .await
        .expect("query by baseline_id");
    assert_eq!(by_id.benchmarks.len(), 1);
    assert_eq!(by_id.benchmarks[0].id, curr.id);
    assert_eq!(
        by_id.baseline.as_ref().map(|b| b.id.as_str()),
        Some(base.id.as_str())
    );
    assert_eq!(by_id.comparisons.len(), 1);
    let deltas = &by_id.comparisons[0].deltas;
    assert_eq!(deltas.len(), 2);
    assert_eq!(deltas[0].metric, "latency_ms");
    assert_eq!(deltas[0].delta, -20.0);
    assert_eq!(deltas[0].delta_pct, Some(-20.0));
    assert_eq!(deltas[1].metric, "nested.qps");
    assert_eq!(deltas[1].delta, 25.0);
    assert_eq!(deltas[1].delta_pct, Some(50.0));

    let by_sha = db
        .store
        .query_kb_benchmarks(&QueryKbBenchmarksRequest {
            project_slug: "krakozhia".to_string(),
            suite: Some("search".to_string()),
            name: Some("hybrid_p95".to_string()),
            baseline_commit_sha: Some("aaa111".to_string()),
            ..Default::default()
        })
        .await
        .expect("query by baseline_commit_sha");
    assert_eq!(by_sha.benchmarks.len(), 2);
    assert_eq!(
        by_sha.baseline.as_ref().map(|b| b.id.as_str()),
        Some(base.id.as_str())
    );

    // Verify baseline_commit_sha honors env_label filter when multiple envs share a commit.
    let ci_linux = db
        .store
        .record_kb_benchmark(&RecordKbBenchmarkRequest {
            project_slug: "krakozhia".to_string(),
            suite: "search".to_string(),
            name: "hybrid_p95".to_string(),
            metrics_json: json!({"latency_ms": 110.0}),
            commit_sha: "ccc333".to_string(),
            branch: "main".to_string(),
            env_label: "ci-linux".to_string(),
            params_json: json!({}),
            notes_md: String::new(),
        })
        .await
        .expect("record ci-linux baseline");
    let _mac_m4 = db
        .store
        .record_kb_benchmark(&RecordKbBenchmarkRequest {
            project_slug: "krakozhia".to_string(),
            suite: "search".to_string(),
            name: "hybrid_p95".to_string(),
            metrics_json: json!({"latency_ms": 40.0}),
            commit_sha: "ccc333".to_string(),
            branch: "main".to_string(),
            env_label: "mac-m4".to_string(),
            params_json: json!({}),
            notes_md: String::new(),
        })
        .await
        .expect("record newer mac-m4 baseline");

    let by_sha_env = db
        .store
        .query_kb_benchmarks(&QueryKbBenchmarksRequest {
            project_slug: "krakozhia".to_string(),
            suite: Some("search".to_string()),
            name: Some("hybrid_p95".to_string()),
            env_label: Some("ci-linux".to_string()),
            baseline_commit_sha: Some("ccc333".to_string()),
            ..Default::default()
        })
        .await
        .expect("query baseline by sha and env_label");
    assert_eq!(
        by_sha_env.baseline.as_ref().map(|b| b.id.as_str()),
        Some(ci_linux.id.as_str())
    );

    // Verify missing baseline returns NotFound.
    let missing = db
        .store
        .query_kb_benchmarks(&QueryKbBenchmarksRequest {
            project_slug: "krakozhia".to_string(),
            baseline_commit_sha: Some("deadbeef".to_string()),
            ..Default::default()
        })
        .await
        .expect_err("missing baseline sha");
    assert!(matches!(missing, StoreError::NotFound(_)));

    // Verify Store::stats() counts reviews, kb_documents, and kb_benchmarks accurately.
    db.store
        .create_review(&CreateReviewRequest {
            project: "krakozhia".to_string(),
            title: "Test Review".to_string(),
            branch: "main".to_string(),
            base_ref: "main".to_string(),
            base_sha: "abc".to_string(),
            head_sha: "def".to_string(),
            files: vec![ReviewFileInput {
                path: "README.md".to_string(),
                change_type: FileChangeType::Modified,
                language: "markdown".to_string(),
                before_content: "a\n".to_string(),
                after_content: "b\n".to_string(),
                ..Default::default()
            }],
            ..Default::default()
        })
        .await
        .expect("create review");

    db.store
        .upsert_kb_document_with_chunks(KbDocUpsertInput {
            project_slug: "krakozhia".to_string(),
            kind: KbDocumentKind::Note,
            title: "Stats Doc".to_string(),
            source_ref: String::new(),
            body_md: "counted",
            tags: vec![],
            content_sha256: "stats-sha".to_string(),
            embedding_model: String::new(),
            chunks: vec![],
        })
        .await
        .expect("create doc");

    let stats = db.store.stats().await.expect("stats");
    assert_eq!(stats.reviews, 1);
    assert_eq!(stats.kb_documents, 1);
    assert_eq!(stats.kb_benchmarks, 4);

    db.teardown().await;
}
