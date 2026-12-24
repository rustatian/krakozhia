//! Integration tests for knowledge base HTTP routes, Prometheus gauges, and MCP tools.

use std::collections::BTreeSet;
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use futures_util::FutureExt as _;
use krakozhia_api::kb::{
    KB_EMBEDDING_DIMENSIONS, KbBenchmark, KbDocumentDetail, KbDocumentSummary, KbProject,
    KbSearchResponse, QueryKbBenchmarksResponse, SaveKbDocResponse,
};
use krakozhia_server::events::{EventHub, WorkspaceHealthMeta};
use krakozhia_server::http::{AppState, build_router_with_shutdown};
use krakozhia_server::kb::embedder::{DEFAULT_GEMINI_BASE_URL, GeminiEmbedder};
use krakozhia_server::metrics::MetricsRegistry;
use krakozhia_server::store::Store;
use reqwest::Client;
use serde_json::{Value, json};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{AssertSqlSafe, PgPool};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

struct TestServer {
    base_url: String,
    client: Client,
    server_task: Option<tokio::task::JoinHandle<()>>,
}

impl Drop for TestServer {
    fn drop(&mut self) {
        if let Some(task) = self.server_task.take() {
            task.abort();
        }
    }
}

struct MockGeminiServer {
    base_url: String,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl Drop for MockGeminiServer {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

struct TestDb {
    schema: String,
    admin_pool: PgPool,
    store: Store,
}

impl TestDb {
    async fn migrated() -> Self {
        let dsn = std::env::var("KRAKOZHIA_TEST_DSN")
            .expect("KRAKOZHIA_TEST_DSN must be set for KB HTTP/MCP integration tests");
        let schema = format!("test_{}", Uuid::new_v4().simple());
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
            .max_connections(8)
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

    async fn cleanup(self) {
        self.store.pool().close().await;
        let drop_sql = format!("DROP SCHEMA IF EXISTS \"{}\" CASCADE", self.schema);
        let _ = sqlx::query(AssertSqlSafe(drop_sql))
            .execute(&self.admin_pool)
            .await;
        self.admin_pool.close().await;
    }
}

fn test_gemini_key() -> String {
    concat!("AIzaSy", "KbHttp", "TestKey0123456789").to_string()
}

fn test_github_secret() -> String {
    concat!("ghp_", "0123456789abcdefghij1234").to_string()
}

fn offline_embedder() -> Arc<GeminiEmbedder> {
    Arc::new(GeminiEmbedder::new(DEFAULT_GEMINI_BASE_URL, None).expect("build offline embedder"))
}

async fn spawn_mock_gemini_server() -> MockGeminiServer {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock Gemini server");
    let addr = listener.local_addr().expect("mock Gemini addr");
    let task = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(handle_mock_gemini_conn(stream));
        }
    });
    MockGeminiServer {
        base_url: format!("http://{addr}"),
        task: Some(task),
    }
}

async fn handle_mock_gemini_conn(mut stream: TcpStream) {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let header_end = loop {
        let Ok(n) = stream.read(&mut tmp).await else {
            return;
        };
        if n == 0 {
            return;
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
    };
    let header_text = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let content_length = header_text
        .split("\r\n")
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, value)| value.trim().parse::<usize>().ok())
        .unwrap_or(0);
    while buf.len() < header_end + content_length {
        let Ok(n) = stream.read(&mut tmp).await else {
            return;
        };
        if n == 0 {
            return;
        }
        buf.extend_from_slice(&tmp[..n]);
    }
    let body: Value = serde_json::from_slice(&buf[header_end..header_end + content_length])
        .unwrap_or(Value::Null);
    let text = body["content"]["parts"][0]["text"]
        .as_str()
        .unwrap_or_default()
        .to_ascii_lowercase();

    let mut values = vec![0.0_f32; KB_EMBEDDING_DIMENSIONS];
    if text.contains("alpha") || text.contains("semantic-target") {
        values[0] = 1.0;
    } else if text.contains("beta") {
        values[1] = 1.0;
    } else {
        values[2] = 1.0;
    }

    let resp_body = json!({ "embedding": { "values": values } }).to_string();
    let raw = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
        resp_body.len()
    );
    let _ = stream.write_all(raw.as_bytes()).await;
    let _ = stream.shutdown().await;
}

async fn with_test_server<F, Fut>(embedder: Arc<GeminiEmbedder>, test_fn: F)
where
    F: FnOnce(TestServer) -> Fut,
    Fut: Future<Output = ()>,
{
    let db = TestDb::migrated().await;
    let store = db.store.clone();
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind ephemeral port");
    let addr = listener.local_addr().expect("local addr");
    let base_url = format!("http://{addr}");

    let shutdown = CancellationToken::new();
    let hub = Arc::new(EventHub::with_shutdown(
        WorkspaceHealthMeta {
            version: "0.1.0-test".to_string(),
            public_url: base_url.clone(),
            temporal_ui_url: String::new(),
            temporal_enabled: false,
        },
        shutdown.child_token(),
    ));
    let metrics = Arc::new(MetricsRegistry::new());
    let state = AppState {
        store,
        hub,
        metrics,
        embedder,
        launcher: None,
        version: "0.1.0-test".to_string(),
        public_url: base_url.clone(),
        temporal_ui_url: String::new(),
        temporal_namespace: "default".to_string(),
    };
    let router = build_router_with_shutdown(state, shutdown.child_token());
    let server_shutdown = shutdown.clone();
    let server_task = tokio::spawn(async move {
        let _ = axum::serve(listener, router)
            .with_graceful_shutdown(server_shutdown.cancelled_owned())
            .await;
    });

    let client = Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .expect("build reqwest client");
    let srv = TestServer {
        base_url,
        client,
        server_task: Some(server_task),
    };

    let outcome = AssertUnwindSafe(test_fn(srv)).catch_unwind().await;
    db.cleanup().await;
    if let Err(payload) = outcome {
        std::panic::resume_unwind(payload);
    }
}

async fn mcp_post(client: &Client, base_url: &str, payload: Value) -> Value {
    let resp = client
        .post(format!("{base_url}/mcp"))
        .header("Accept", "application/json, text/event-stream")
        .header("Content-Type", "application/json")
        .header("MCP-Protocol-Version", "2025-03-26")
        .json(&payload)
        .send()
        .await
        .expect("POST /mcp");
    let status = resp.status();
    let body = resp.text().await.expect("read /mcp response body");
    assert!(
        status.is_success(),
        "POST /mcp failed with {status}: {body}"
    );
    serde_json::from_str(&body).unwrap_or_else(|err| panic!("invalid MCP JSON {err}: {body}"))
}

async fn mcp_tool_call(client: &Client, base_url: &str, id: u64, name: &str, args: Value) -> Value {
    mcp_post(
        client,
        base_url,
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": {
                "name": name,
                "arguments": args
            }
        }),
    )
    .await
}

#[tokio::test]
async fn kb_http_projects_crud_patch_semantics_and_delete_conflict() {
    with_test_server(offline_embedder(), |srv| async move {
        let parent_resp = srv
            .client
            .post(format!("{}/api/v1/kb/projects", srv.base_url))
            .json(&json!({
                "slug": "platform",
                "name": "Platform",
                "description": "Root project"
            }))
            .send()
            .await
            .expect("create parent");
        assert_eq!(parent_resp.status(), 200);
        let parent: KbProject = parent_resp.json().await.expect("parse parent");
        assert_eq!(parent.slug, "platform");

        let child_resp = srv
            .client
            .post(format!("{}/api/v1/kb/projects", srv.base_url))
            .json(&json!({
                "slug": "worker",
                "name": "Worker",
                "parent_slug": "platform",
                "repo_full_name": "rustatian/worker"
            }))
            .send()
            .await
            .expect("create child");
        assert_eq!(child_resp.status(), 200);
        let child: KbProject = child_resp.json().await.expect("parse child");
        assert_eq!(child.parent_slug.as_deref(), Some("platform"));

        let listed: Vec<KbProject> = srv
            .client
            .get(format!(
                "{}/api/v1/kb/projects?parent_slug=platform",
                srv.base_url
            ))
            .send()
            .await
            .expect("list child projects")
            .json()
            .await
            .expect("parse child list");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].slug, "worker");

        let fetched: KbProject = srv
            .client
            .get(format!("{}/api/v1/kb/projects/worker", srv.base_url))
            .send()
            .await
            .expect("get worker")
            .json()
            .await
            .expect("parse worker");
        assert_eq!(fetched.name, "Worker");

        let missing = srv
            .client
            .get(format!("{}/api/v1/kb/projects/missing", srv.base_url))
            .send()
            .await
            .expect("get missing");
        assert_eq!(missing.status(), 404);

        let keep_parent: KbProject = srv
            .client
            .patch(format!("{}/api/v1/kb/projects/worker", srv.base_url))
            .json(&json!({ "description": "Updated" }))
            .send()
            .await
            .expect("patch without parent_slug")
            .json()
            .await
            .expect("parse patched worker");
        assert_eq!(keep_parent.parent_slug.as_deref(), Some("platform"));
        assert_eq!(keep_parent.description, "Updated");

        let clear_parent: KbProject = srv
            .client
            .patch(format!("{}/api/v1/kb/projects/worker", srv.base_url))
            .json(&json!({ "parent_slug": null }))
            .send()
            .await
            .expect("patch null parent_slug")
            .json()
            .await
            .expect("parse cleared worker");
        assert_eq!(clear_parent.parent_slug, None);

        let set_parent: KbProject = srv
            .client
            .patch(format!("{}/api/v1/kb/projects/worker", srv.base_url))
            .json(&json!({ "parent_slug": "platform" }))
            .send()
            .await
            .expect("patch set parent_slug")
            .json()
            .await
            .expect("parse restored worker");
        assert_eq!(set_parent.parent_slug.as_deref(), Some("platform"));

        let conflict = srv
            .client
            .delete(format!("{}/api/v1/kb/projects/platform", srv.base_url))
            .send()
            .await
            .expect("delete parent with child");
        assert_eq!(conflict.status(), 409);

        let del_child = srv
            .client
            .delete(format!("{}/api/v1/kb/projects/worker", srv.base_url))
            .send()
            .await
            .expect("delete child");
        assert_eq!(del_child.status(), 204);

        let del_parent = srv
            .client
            .delete(format!("{}/api/v1/kb/projects/platform", srv.base_url))
            .send()
            .await
            .expect("delete parent");
        assert_eq!(del_parent.status(), 204);
    })
    .await;
}

#[tokio::test]
async fn kb_http_docs_lifecycle_filters_aliases_and_error_statuses() {
    with_test_server(offline_embedder(), |srv| async move {
        for body in [
            json!({ "slug": "root", "name": "Root" }),
            json!({ "slug": "leaf", "name": "Leaf", "parent_slug": "root" }),
        ] {
            let resp = srv
                .client
                .post(format!("{}/api/v1/kb/projects", srv.base_url))
                .json(&body)
                .send()
                .await
                .expect("create project");
            assert_eq!(resp.status(), 200);
        }

        let secret_resp = srv
            .client
            .post(format!("{}/api/v1/kb/docs", srv.base_url))
            .json(&json!({
                "project_slug": "root",
                "title": "Leak",
                "body_md": format!("token {}", test_github_secret())
            }))
            .send()
            .await
            .expect("save doc with secret");
        assert_eq!(secret_resp.status(), 400);
        let secret_err: Value = secret_resp.json().await.expect("parse secret error");
        assert_eq!(secret_err["error"]["code"], json!("invalid_argument"));

        let root_doc: SaveKbDocResponse = srv
            .client
            .post(format!("{}/api/v1/kb/docs", srv.base_url))
            .json(&json!({
                "project_slug": "root",
                "kind": "doc",
                "title": "Architecture",
                "source_ref": "arch-1",
                "body_md": "# Overview\nRoot architecture guide.",
                "tags": ["arch"]
            }))
            .send()
            .await
            .expect("save root doc")
            .json()
            .await
            .expect("parse root doc");

        let leaf_note: SaveKbDocResponse = srv
            .client
            .post(format!("{}/api/v1/kb/docs", srv.base_url))
            .json(&json!({
                "project_slug": "leaf",
                "kind": "note",
                "title": "Perf Note",
                "source_ref": "note-1",
                "body_md": "# Note\nAvoid unnecessary allocations.",
                "tags": ["Rust", "perf"]
            }))
            .send()
            .await
            .expect("save leaf note")
            .json()
            .await
            .expect("parse leaf note");

        let with_parents: Vec<KbDocumentSummary> = srv
            .client
            .get(format!(
                "{}/api/v1/kb/docs?project=leaf&include_parents=true",
                srv.base_url
            ))
            .send()
            .await
            .expect("list docs with parents")
            .json()
            .await
            .expect("parse docs");
        let ids: BTreeSet<String> = with_parents.into_iter().map(|d| d.id).collect();
        assert_eq!(
            ids,
            BTreeSet::from([root_doc.document.id.clone(), leaf_note.document.id.clone()])
        );

        let filtered: Vec<KbDocumentSummary> = srv
            .client
            .get(format!(
                "{}/api/v1/kb/docs?project_slug=leaf&kind=note&tags=perf,rust&source_ref=note-1&limit=5",
                srv.base_url
            ))
            .send()
            .await
            .expect("list filtered docs")
            .json()
            .await
            .expect("parse filtered docs");
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].id, leaf_note.document.id);

        let bad_kind = srv
            .client
            .get(format!("{}/api/v1/kb/docs?kind=invalid", srv.base_url))
            .send()
            .await
            .expect("invalid kind");
        assert_eq!(bad_kind.status(), 400);
        let bad_kind_err: Value = bad_kind.json().await.expect("parse bad kind error");
        assert_eq!(bad_kind_err["error"]["code"], json!("invalid_argument"));

        let bad_get_id = srv
            .client
            .get(format!("{}/api/v1/kb/docs/not-a-uuid", srv.base_url))
            .send()
            .await
            .expect("get invalid uuid");
        assert_eq!(bad_get_id.status(), 400);

        let fetched: KbDocumentDetail = srv
            .client
            .get(format!(
                "{}/api/v1/kb/docs/{}",
                srv.base_url, leaf_note.document.id
            ))
            .send()
            .await
            .expect("get doc")
            .json()
            .await
            .expect("parse doc detail");
        assert_eq!(fetched.body_md, "# Note\nAvoid unnecessary allocations.");

        let bad_del_id = srv
            .client
            .delete(format!("{}/api/v1/kb/docs/not-a-uuid", srv.base_url))
            .send()
            .await
            .expect("delete invalid uuid");
        assert_eq!(bad_del_id.status(), 400);

        let deleted = srv
            .client
            .delete(format!(
                "{}/api/v1/kb/docs/{}",
                srv.base_url, leaf_note.document.id
            ))
            .send()
            .await
            .expect("delete doc");
        assert_eq!(deleted.status(), 204);

        let after_del = srv
            .client
            .get(format!(
                "{}/api/v1/kb/docs/{}",
                srv.base_url, leaf_note.document.id
            ))
            .send()
            .await
            .expect("get deleted doc");
        assert_eq!(after_del.status(), 404);
    })
    .await;
}

#[tokio::test]
async fn kb_http_search_uses_embeddings_and_aliases_when_configured() {
    let mock = spawn_mock_gemini_server().await;
    let embedder = Arc::new(
        GeminiEmbedder::new(&mock.base_url, Some(test_gemini_key())).expect("build mock embedder"),
    );
    with_test_server(embedder, |srv| async move {
        let proj_resp = srv
            .client
            .post(format!("{}/api/v1/kb/projects", srv.base_url))
            .json(&json!({ "slug": "app", "name": "App" }))
            .send()
            .await
            .expect("create project");
        assert_eq!(proj_resp.status(), 200);

        let alpha_saved: SaveKbDocResponse = srv
            .client
            .post(format!("{}/api/v1/kb/docs", srv.base_url))
            .json(&json!({
                "project_slug": "app",
                "kind": "doc",
                "title": "Alpha Doc",
                "body_md": "Vector index guide for alpha storage.",
                "tags": ["db"]
            }))
            .send()
            .await
            .expect("save alpha doc")
            .json()
            .await
            .expect("parse alpha doc");
        assert_eq!(alpha_saved.embedded_chunks, 1);
        assert!(alpha_saved.warning.is_none());

        let beta_saved: SaveKbDocResponse = srv
            .client
            .post(format!("{}/api/v1/kb/docs", srv.base_url))
            .json(&json!({
                "project_slug": "app",
                "kind": "doc",
                "title": "Beta Doc",
                "body_md": "Cache layout guide for beta service.",
                "tags": ["db"]
            }))
            .send()
            .await
            .expect("save beta doc")
            .json()
            .await
            .expect("parse beta doc");
        assert_eq!(beta_saved.embedded_chunks, 1);

        let search_q: KbSearchResponse = srv
            .client
            .get(format!(
                "{}/api/v1/kb/search?q=semantic-target&project=app",
                srv.base_url
            ))
            .send()
            .await
            .expect("search with q alias")
            .json()
            .await
            .expect("parse search q");
        assert!(search_q.used_embeddings);
        assert!(search_q.warning.is_none());
        assert_eq!(
            search_q.hits.first().map(|h| h.doc_id.as_str()),
            Some(alpha_saved.document.id.as_str())
        );

        let search_query_alias: KbSearchResponse = srv
            .client
            .get(format!(
                "{}/api/v1/kb/search?query=beta&project_slug=app&kind=doc&tags=db&limit=5",
                srv.base_url
            ))
            .send()
            .await
            .expect("search with query alias")
            .json()
            .await
            .expect("parse search query");
        assert!(search_query_alias.used_embeddings);
        assert_eq!(
            search_query_alias.hits.first().map(|h| h.doc_id.as_str()),
            Some(beta_saved.document.id.as_str())
        );

        let empty_q = srv
            .client
            .get(format!("{}/api/v1/kb/search?q=%20%20", srv.base_url))
            .send()
            .await
            .expect("empty q");
        assert_eq!(empty_q.status(), 400);

        let bad_kind = srv
            .client
            .get(format!(
                "{}/api/v1/kb/search?q=alpha&kind=bogus",
                srv.base_url
            ))
            .send()
            .await
            .expect("bad kind search");
        assert_eq!(bad_kind.status(), 400);
    })
    .await;
}

#[tokio::test]
async fn kb_http_search_falls_back_to_lexical_when_key_unset() {
    with_test_server(offline_embedder(), |srv| async move {
        let proj_resp = srv
            .client
            .post(format!("{}/api/v1/kb/projects", srv.base_url))
            .json(&json!({ "slug": "ops", "name": "Ops" }))
            .send()
            .await
            .expect("create project");
        assert_eq!(proj_resp.status(), 200);

        let saved: SaveKbDocResponse = srv
            .client
            .post(format!("{}/api/v1/kb/docs", srv.base_url))
            .json(&json!({
                "project_slug": "ops",
                "title": "Telemetry Runbook",
                "body_md": "Configure telemetry export intervals."
            }))
            .send()
            .await
            .expect("save doc")
            .json()
            .await
            .expect("parse saved doc");
        assert_eq!(saved.embedded_chunks, 0);
        assert!(saved.warning.is_some());

        let search: KbSearchResponse = srv
            .client
            .get(format!("{}/api/v1/kb/search?q=telemetry", srv.base_url))
            .send()
            .await
            .expect("search fallback")
            .json()
            .await
            .expect("parse fallback search");
        assert!(!search.used_embeddings);
        assert!(search.warning.is_some());
        assert_eq!(search.hits.len(), 1);
        assert_eq!(search.hits[0].doc_id, saved.document.id);
    })
    .await;
}

#[tokio::test]
async fn kb_http_benchmarks_record_list_compare_and_metrics_gauges() {
    with_test_server(offline_embedder(), |srv| async move {
        let proj_resp = srv
            .client
            .post(format!("{}/api/v1/kb/projects", srv.base_url))
            .json(&json!({ "slug": "bench", "name": "Bench" }))
            .send()
            .await
            .expect("create project");
        assert_eq!(proj_resp.status(), 200);

        let doc_resp = srv
            .client
            .post(format!("{}/api/v1/kb/docs", srv.base_url))
            .json(&json!({
                "project_slug": "bench",
                "title": "Bench Notes",
                "body_md": "Keep CPU governor fixed."
            }))
            .send()
            .await
            .expect("save doc");
        assert_eq!(doc_resp.status(), 200);

        let base_bench: KbBenchmark = srv
            .client
            .post(format!("{}/api/v1/kb/benchmarks", srv.base_url))
            .json(&json!({
                "project_slug": "bench",
                "suite": "core",
                "name": "parse",
                "commit_sha": "commit_a",
                "metrics_json": { "ns_per_iter": 100.0 }
            }))
            .send()
            .await
            .expect("record baseline benchmark")
            .json()
            .await
            .expect("parse baseline benchmark");

        let curr_bench: KbBenchmark = srv
            .client
            .post(format!("{}/api/v1/kb/benchmarks", srv.base_url))
            .json(&json!({
                "project_slug": "bench",
                "suite": "core",
                "name": "parse",
                "commit_sha": "commit_b",
                "metrics_json": { "ns_per_iter": 80.0 }
            }))
            .send()
            .await
            .expect("record current benchmark")
            .json()
            .await
            .expect("parse current benchmark");

        let missing_project = srv
            .client
            .get(format!("{}/api/v1/kb/benchmarks", srv.base_url))
            .send()
            .await
            .expect("list without project");
        assert_eq!(missing_project.status(), 400);

        let listed: QueryKbBenchmarksResponse = srv
            .client
            .get(format!(
                "{}/api/v1/kb/benchmarks?project=bench&suite=core",
                srv.base_url
            ))
            .send()
            .await
            .expect("list benchmarks")
            .json()
            .await
            .expect("parse benchmark list");
        assert_eq!(listed.benchmarks.len(), 2);

        let missing_baseline = srv
            .client
            .get(format!(
                "{}/api/v1/kb/benchmarks/compare?project_slug=bench",
                srv.base_url
            ))
            .send()
            .await
            .expect("compare without baseline");
        assert_eq!(missing_baseline.status(), 400);
        let missing_err: Value = missing_baseline.json().await.expect("parse compare error");
        assert_eq!(missing_err["error"]["code"], json!("invalid_argument"));

        let compared_sha: QueryKbBenchmarksResponse = srv
            .client
            .get(format!(
                "{}/api/v1/kb/benchmarks/compare?project_slug=bench&baseline_commit_sha=commit_a&suite=core&name=parse",
                srv.base_url
            ))
            .send()
            .await
            .expect("compare by sha")
            .json()
            .await
            .expect("parse compare by sha");
        assert_eq!(
            compared_sha.baseline.as_ref().map(|b| b.id.as_str()),
            Some(base_bench.id.as_str())
        );
        let curr_cmp = compared_sha
            .comparisons
            .iter()
            .find(|c| c.benchmark_id == curr_bench.id)
            .expect("comparison for current benchmark");
        assert_eq!(curr_cmp.deltas.len(), 1);
        assert_eq!(curr_cmp.deltas[0].metric, "ns_per_iter");
        assert_eq!(curr_cmp.deltas[0].delta, -20.0);

        let compared_id: QueryKbBenchmarksResponse = srv
            .client
            .get(format!(
                "{}/api/v1/kb/benchmarks/compare?project_slug=bench&baseline_id={}",
                srv.base_url, base_bench.id
            ))
            .send()
            .await
            .expect("compare by id")
            .json()
            .await
            .expect("parse compare by id");
        assert_eq!(compared_id.comparisons.len(), 2);

        let metrics_text = srv
            .client
            .get(format!("{}/metrics", srv.base_url))
            .send()
            .await
            .expect("GET /metrics")
            .text()
            .await
            .expect("metrics text");
        assert!(
            metrics_text.contains("krakozhia_records_total{kind=\"reviews\"} 0"),
            "missing reviews gauge in:\n{metrics_text}"
        );
        assert!(
            metrics_text.contains("krakozhia_records_total{kind=\"kb_documents\"} 1"),
            "missing kb_documents gauge in:\n{metrics_text}"
        );
        assert!(
            metrics_text.contains("krakozhia_records_total{kind=\"kb_benchmarks\"} 2"),
            "missing kb_benchmarks gauge in:\n{metrics_text}"
        );
    })
    .await;
}

#[tokio::test]
async fn kb_mcp_lists_13_tools_and_round_trips_all_8_kb_tools_with_embeddings() {
    let mock = spawn_mock_gemini_server().await;
    let embedder = Arc::new(
        GeminiEmbedder::new(&mock.base_url, Some(test_gemini_key())).expect("build mock embedder"),
    );
    with_test_server(embedder, |srv| async move {
        let list_resp = mcp_post(
            &srv.client,
            &srv.base_url,
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/list",
                "params": {}
            }),
        )
        .await;
        let tool_names: BTreeSet<String> = list_resp["result"]["tools"]
            .as_array()
            .expect("tools array")
            .iter()
            .map(|t| t["name"].as_str().expect("tool name").to_string())
            .collect();
        let expected: BTreeSet<String> = [
            "get_review",
            "get_review_findings",
            "kb_get_doc",
            "kb_list_docs",
            "kb_list_projects",
            "kb_query_benchmarks",
            "kb_record_benchmark",
            "kb_save_doc",
            "kb_search",
            "kb_upsert_project",
            "mark_findings_fixed",
            "save_review_notes",
            "triage_review_findings",
        ]
        .into_iter()
        .map(str::to_string)
        .collect();
        assert_eq!(tool_names, expected);

        let upsert = mcp_tool_call(
            &srv.client,
            &srv.base_url,
            2,
            "kb_upsert_project",
            json!({
                "slug": "mcp-proj",
                "name": "MCP Project",
                "description": "Round-trip project"
            }),
        )
        .await;
        assert_eq!(upsert["result"]["isError"], json!(false));
        assert!(upsert["result"]["structuredContent"].is_object());
        assert_eq!(
            upsert["result"]["structuredContent"]["slug"],
            json!("mcp-proj")
        );

        let list_projects =
            mcp_tool_call(&srv.client, &srv.base_url, 3, "kb_list_projects", json!({})).await;
        assert_eq!(list_projects["result"]["isError"], json!(false));
        assert!(list_projects["result"]["structuredContent"].is_object());
        assert_eq!(
            list_projects["result"]["structuredContent"]["projects"]
                .as_array()
                .map(Vec::len),
            Some(1)
        );

        let save_doc = mcp_tool_call(
            &srv.client,
            &srv.base_url,
            4,
            "kb_save_doc",
            json!({
                "project_slug": "mcp-proj",
                "kind": "doc",
                "title": "Alpha Design",
                "source_ref": "design-1",
                "body_md": "# Design\nAlpha pipeline uses bounded queues.",
                "tags": ["design"]
            }),
        )
        .await;
        assert_eq!(save_doc["result"]["isError"], json!(false));
        assert!(save_doc["result"]["structuredContent"].is_object());
        let saved: SaveKbDocResponse =
            serde_json::from_value(save_doc["result"]["structuredContent"].clone())
                .expect("parse SaveKbDocResponse");
        assert_eq!(saved.embedded_chunks, 1);

        let get_by_id = mcp_tool_call(
            &srv.client,
            &srv.base_url,
            5,
            "kb_get_doc",
            json!({ "id": saved.document.id }),
        )
        .await;
        assert_eq!(get_by_id["result"]["isError"], json!(false));
        assert!(get_by_id["result"]["structuredContent"].is_object());
        assert_eq!(
            get_by_id["result"]["structuredContent"]["source_ref"],
            json!("design-1")
        );

        let get_by_ref = mcp_tool_call(
            &srv.client,
            &srv.base_url,
            6,
            "kb_get_doc",
            json!({
                "project_slug": "mcp-proj",
                "source_ref": "design-1"
            }),
        )
        .await;
        assert_eq!(get_by_ref["result"]["isError"], json!(false));
        assert!(get_by_ref["result"]["structuredContent"].is_object());
        assert_eq!(
            get_by_ref["result"]["structuredContent"]["id"],
            json!(saved.document.id)
        );

        let get_ambiguous = mcp_tool_call(
            &srv.client,
            &srv.base_url,
            7,
            "kb_get_doc",
            json!({
                "id": saved.document.id,
                "source_ref": "design-1"
            }),
        )
        .await;
        assert_eq!(get_ambiguous["result"]["isError"], json!(true));

        let get_ambiguous_project = mcp_tool_call(
            &srv.client,
            &srv.base_url,
            71,
            "kb_get_doc",
            json!({
                "id": saved.document.id,
                "project_slug": "mcp-proj"
            }),
        )
        .await;
        assert_eq!(get_ambiguous_project["result"]["isError"], json!(true));

        let get_missing_args =
            mcp_tool_call(&srv.client, &srv.base_url, 8, "kb_get_doc", json!({})).await;
        assert_eq!(get_missing_args["result"]["isError"], json!(true));

        let list_docs = mcp_tool_call(
            &srv.client,
            &srv.base_url,
            9,
            "kb_list_docs",
            json!({ "project_slug": "mcp-proj", "tags": ["design"] }),
        )
        .await;
        assert_eq!(list_docs["result"]["isError"], json!(false));
        assert!(list_docs["result"]["structuredContent"].is_object());
        assert_eq!(
            list_docs["result"]["structuredContent"]["documents"]
                .as_array()
                .map(Vec::len),
            Some(1)
        );

        let search = mcp_tool_call(
            &srv.client,
            &srv.base_url,
            10,
            "kb_search",
            json!({
                "query": "semantic-target",
                "project_slug": "mcp-proj"
            }),
        )
        .await;
        assert_eq!(search["result"]["isError"], json!(false));
        assert!(search["result"]["structuredContent"].is_object());
        let search_parsed: KbSearchResponse =
            serde_json::from_value(search["result"]["structuredContent"].clone())
                .expect("parse KbSearchResponse");
        assert!(search_parsed.used_embeddings);
        assert_eq!(search_parsed.hits[0].doc_id, saved.document.id);

        let bench_base = mcp_tool_call(
            &srv.client,
            &srv.base_url,
            11,
            "kb_record_benchmark",
            json!({
                "project_slug": "mcp-proj",
                "suite": "io",
                "name": "write",
                "commit_sha": "aaa",
                "metrics_json": { "ms": 50.0 }
            }),
        )
        .await;
        assert_eq!(bench_base["result"]["isError"], json!(false));
        assert!(bench_base["result"]["structuredContent"].is_object());
        let base_id = bench_base["result"]["structuredContent"]["id"]
            .as_str()
            .expect("baseline id")
            .to_string();

        let bench_curr = mcp_tool_call(
            &srv.client,
            &srv.base_url,
            12,
            "kb_record_benchmark",
            json!({
                "project_slug": "mcp-proj",
                "suite": "io",
                "name": "write",
                "commit_sha": "bbb",
                "metrics_json": { "ms": 40.0 }
            }),
        )
        .await;
        assert_eq!(bench_curr["result"]["isError"], json!(false));
        assert!(bench_curr["result"]["structuredContent"].is_object());
        let curr_id = bench_curr["result"]["structuredContent"]["id"]
            .as_str()
            .expect("current id")
            .to_string();

        let queried = mcp_tool_call(
            &srv.client,
            &srv.base_url,
            13,
            "kb_query_benchmarks",
            json!({
                "project_slug": "mcp-proj",
                "baseline_id": base_id
            }),
        )
        .await;
        assert_eq!(queried["result"]["isError"], json!(false));
        assert!(queried["result"]["structuredContent"].is_object());
        let parsed_q: QueryKbBenchmarksResponse =
            serde_json::from_value(queried["result"]["structuredContent"].clone())
                .expect("parse QueryKbBenchmarksResponse");
        let curr_cmp = parsed_q
            .comparisons
            .iter()
            .find(|c| c.benchmark_id == curr_id)
            .expect("current comparison");
        assert_eq!(curr_cmp.deltas[0].delta, -10.0);
    })
    .await;
}

#[tokio::test]
async fn kb_mcp_search_falls_back_when_gemini_key_unset() {
    with_test_server(offline_embedder(), |srv| async move {
        let upsert = mcp_tool_call(
            &srv.client,
            &srv.base_url,
            1,
            "kb_upsert_project",
            json!({ "slug": "offline", "name": "Offline" }),
        )
        .await;
        assert_eq!(upsert["result"]["isError"], json!(false));

        let save = mcp_tool_call(
            &srv.client,
            &srv.base_url,
            2,
            "kb_save_doc",
            json!({
                "project_slug": "offline",
                "title": "Fallback Doc",
                "body_md": "Lexical fallback finds diagnostics."
            }),
        )
        .await;
        assert_eq!(save["result"]["isError"], json!(false));

        let search = mcp_tool_call(
            &srv.client,
            &srv.base_url,
            3,
            "kb_search",
            json!({ "query": "diagnostics", "project_slug": "offline" }),
        )
        .await;
        assert_eq!(search["result"]["isError"], json!(false));
        assert!(search["result"]["structuredContent"].is_object());
        let parsed: KbSearchResponse =
            serde_json::from_value(search["result"]["structuredContent"].clone())
                .expect("parse fallback KbSearchResponse");
        assert!(!parsed.used_embeddings);
        assert!(parsed.warning.is_some_and(|w| !w.is_empty()));
        assert_eq!(parsed.hits.len(), 1);
    })
    .await;
}
