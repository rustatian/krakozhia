//! Integration tests for KB MCP tools, `/healthz`, `/metrics`, and PostgreSQL hybrid search.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use axum::routing::post;
use krakozhia_kb::embedder::GeminiEmbedder;
use krakozhia_kb::http::{AppState, build_router_with_shutdown};
use krakozhia_kb::metrics::MetricsRegistry;
use krakozhia_kb::store::test_support::TestDb;
use krakozhia_kb::store::{KbChunkWrite, KbDocUpsertInput, KbSearchParams};
use krakozhia_protocol::kb::{
    KB_EMBEDDING_DIMENSIONS, KB_EMBEDDING_MODEL, KbDocumentKind, KbSearchResponse,
    QueryKbBenchmarksRequest, RecordKbBenchmarkRequest, UpsertKbProjectRequest,
};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

struct TestResponse {
    status: StatusCode,
    body: Vec<u8>,
}

impl TestResponse {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap()
    }
}

struct TestServer {
    addr: std::net::SocketAddr,
    client: reqwest::Client,
    shutdown: CancellationToken,
    handle: Option<JoinHandle<()>>,
}

impl TestServer {
    async fn start(state: AppState) -> Self {
        let shutdown = CancellationToken::new();
        let router = build_router_with_shutdown(state, shutdown.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv_shutdown = shutdown.clone();
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router)
                .with_graceful_shutdown(srv_shutdown.cancelled_owned())
                .await;
        });
        Self {
            addr,
            client: reqwest::Client::new(),
            shutdown,
            handle: Some(handle),
        }
    }

    async fn send(&self, req: Request<Body>) -> TestResponse {
        let url = format!("http://{}{}", self.addr, req.uri());
        let mut builder = self.client.request(req.method().clone(), url);
        for (k, v) in req.headers() {
            builder = builder.header(k, v);
        }
        let body_bytes = to_bytes(req.into_body(), usize::MAX).await.unwrap();
        if !body_bytes.is_empty() {
            builder = builder.body(body_bytes);
        }
        let resp = builder.send().await.unwrap();
        let status = resp.status();
        let body = resp.bytes().await.unwrap().to_vec();
        TestResponse { status, body }
    }

    async fn stop(mut self) {
        self.shutdown.cancel();
        if let Some(handle) = self.handle.take() {
            let _ = handle.await;
        }
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.shutdown.cancel();
        if let Some(handle) = self.handle.take() {
            handle.abort();
        }
    }
}

fn unit_embedding(hot_index: usize) -> Vec<f32> {
    let mut vec = vec![0.0f32; KB_EMBEDDING_DIMENSIONS];
    vec[hot_index] = 1.0;
    vec
}

fn near_embedding(primary_index: usize, secondary_index: usize) -> Vec<f32> {
    let mut vec = vec![0.0f32; KB_EMBEDDING_DIMENSIONS];
    vec[primary_index] = 0.8;
    vec[secondary_index] = 0.6;
    vec
}

#[tokio::test]
async fn kb_store_hybrid_search_batch_chunks_hierarchy_and_benchmarks() {
    let db = TestDb::new().await;

    db.store
        .upsert_kb_project(&UpsertKbProjectRequest {
            slug: "root".to_string(),
            name: "Root".to_string(),
            parent_slug: None,
            description: String::new(),
            repo_full_name: String::new(),
            metadata_json: json!({}),
        })
        .await
        .unwrap();
    db.store
        .upsert_kb_project(&UpsertKbProjectRequest {
            slug: "child".to_string(),
            name: "Child".to_string(),
            parent_slug: Some("root".to_string()),
            description: String::new(),
            repo_full_name: String::new(),
            metadata_json: json!({}),
        })
        .await
        .unwrap();

    // Hierarchy cycle must be rejected.
    assert!(
        db.store
            .upsert_kb_project(&UpsertKbProjectRequest {
                slug: "root".to_string(),
                name: "Root".to_string(),
                parent_slug: Some("child".to_string()),
                description: String::new(),
                repo_full_name: String::new(),
                metadata_json: json!({}),
            })
            .await
            .is_err()
    );

    let search_tags = vec!["search".to_string()];
    let rrf_tags = vec!["rrf".to_string()];

    let doc = db
        .store
        .upsert_kb_document_with_chunks(KbDocUpsertInput {
            project_slug: "child",
            kind: KbDocumentKind::Doc,
            title: "Vector Routing",
            source_ref: "arch/vector",
            body_md: "Hybrid RRF fuses pgvector HNSW with tsvector FTS and trigram fallback.",
            tags: &search_tags,
            content_sha256: "deadbeef",
            embedding_model: "gemini-embedding-2",
            chunks: vec![KbChunkWrite {
                chunk_index: 0,
                heading: "Routing".to_string(),
                content: "Hybrid RRF fuses pgvector HNSW with tsvector FTS and trigram fallback."
                    .to_string(),
                embedding: Some(unit_embedding(3)),
            }],
        })
        .await
        .unwrap();

    // Unchanged metadata update keeps chunks and embeddings without re-embedding.
    let existing = db
        .store
        .find_kb_document_for_reembed_check("child", "arch/vector")
        .await
        .unwrap()
        .expect("saved doc must exist");
    let unchanged = db
        .store
        .touch_unchanged_kb_document(
            &existing,
            KbDocumentKind::Note,
            &["search".to_string(), "rrf".to_string()],
        )
        .await
        .unwrap()
        .expect("unchanged doc update must match");
    assert_eq!(unchanged.chunk_count, 1);
    assert_eq!(unchanged.embedded_chunks, 1);
    assert_eq!(unchanged.document.kind, KbDocumentKind::Note);

    // Multi-chunk UNNEST insert with two embedded chunks and one NULL-embedding chunk.
    let vec_only_doc = db
        .store
        .upsert_kb_document_with_chunks(KbDocUpsertInput {
            project_slug: "child",
            kind: KbDocumentKind::Note,
            title: "Semantic Cluster",
            source_ref: "arch/semantic",
            body_md: "Completely unrelated lexical tokens alpha beta gamma.",
            tags: &rrf_tags,
            content_sha256: "vecsha",
            embedding_model: "gemini-embedding-2",
            chunks: vec![
                KbChunkWrite {
                    chunk_index: 0,
                    heading: "Chunk Zero".to_string(),
                    content: "Completely unrelated lexical tokens alpha beta gamma.".to_string(),
                    embedding: Some(unit_embedding(7)),
                },
                KbChunkWrite {
                    chunk_index: 1,
                    heading: "Chunk One Embedded".to_string(),
                    content: "Secondary semantic chunk for deduplication verification.".to_string(),
                    embedding: Some(near_embedding(7, 8)),
                },
                KbChunkWrite {
                    chunk_index: 2,
                    heading: "Chunk Two Null".to_string(),
                    content: "Unembedded lexical sentinel quuxdedup persisted via UNNEST."
                        .to_string(),
                    embedding: None,
                },
            ],
        })
        .await
        .unwrap();

    // Confirm all 3 chunks (2 embedded, 1 NULL) are stored in kb_chunks.
    let (total_chunks, embedded_chunks): (i64, i64) =
        sqlx::query_as("SELECT COUNT(*), COUNT(embedding) FROM kb_chunks WHERE doc_id = $1::uuid")
            .bind(&vec_only_doc.id)
            .fetch_one(db.store.pool())
            .await
            .unwrap();
    assert_eq!((total_chunks, embedded_chunks), (3, 2));

    let trgm_doc = db
        .store
        .upsert_kb_document_with_chunks(KbDocUpsertInput {
            project_slug: "child",
            kind: KbDocumentKind::Note,
            title: "Trigram Target",
            source_ref: "arch/trgm",
            body_md: "Kubernetes statefulset rollout configuration.",
            tags: &rrf_tags,
            content_sha256: "trgmsha",
            embedding_model: "",
            chunks: vec![KbChunkWrite {
                chunk_index: 0,
                heading: "Rollout".to_string(),
                content: "Kubernetes statefulset rollout configuration.".to_string(),
                embedding: None,
            }],
        })
        .await
        .unwrap();

    // 1. Vector-only query matches both embedded chunks of vec_only_doc and deduplicates to Chunk Zero.
    let vec_hits = db
        .store
        .search_kb(KbSearchParams {
            query: "zzzznomatchword",
            query_embedding: Some(unit_embedding(7)),
            project_slug: Some("root"),
            include_parents: false,
            include_children: true,
            kind: Some(KbDocumentKind::Note),
            tags: &rrf_tags,
            limit: 5,
        })
        .await
        .unwrap();
    assert_eq!(vec_hits.len(), 2);
    assert_eq!(vec_hits[0].doc_id, vec_only_doc.id);
    assert_eq!(vec_hits[0].heading, "Chunk Zero");
    assert!(vec_hits.iter().all(|h| h.doc_id != trgm_doc.id));

    // Confirm NULL-embedding Chunk Two is searchable via FTS.
    let null_chunk_hits = db
        .store
        .search_kb(KbSearchParams {
            query: "quuxdedup",
            query_embedding: None,
            project_slug: Some("root"),
            include_parents: false,
            include_children: true,
            kind: Some(KbDocumentKind::Note),
            tags: &rrf_tags,
            limit: 5,
        })
        .await
        .unwrap();
    assert_eq!(null_chunk_hits.len(), 1);
    assert_eq!(null_chunk_hits[0].doc_id, vec_only_doc.id);
    assert_eq!(null_chunk_hits[0].heading, "Chunk Two Null");

    // 2. Typo query triggers pg_trgm fallback.
    let trgm_hits = db
        .store
        .search_kb(KbSearchParams {
            query: "kubernetis statefulset",
            query_embedding: None,
            project_slug: Some("root"),
            include_parents: false,
            include_children: true,
            kind: Some(KbDocumentKind::Note),
            tags: &rrf_tags,
            limit: 5,
        })
        .await
        .unwrap();
    assert_eq!(trgm_hits.len(), 1);
    assert_eq!(trgm_hits[0].doc_id, trgm_doc.id);

    // 3. Stemmed FTS query matches `doc`.
    let fts_hits = db
        .store
        .search_kb(KbSearchParams {
            query: "trigrams",
            query_embedding: None,
            project_slug: Some("root"),
            include_parents: false,
            include_children: true,
            kind: Some(KbDocumentKind::Note),
            tags: &rrf_tags,
            limit: 5,
        })
        .await
        .unwrap();
    assert_eq!(fts_hits.len(), 1);
    assert_eq!(fts_hits[0].doc_id, doc.id);

    // 4. Benchmarks compute baseline deltas cleanly.
    let base = db
        .store
        .record_kb_benchmark(&RecordKbBenchmarkRequest {
            project_slug: "root".to_string(),
            suite: "extract".to_string(),
            name: "snapshot".to_string(),
            commit_sha: "aaa111".to_string(),
            branch: "main".to_string(),
            env_label: "wodka".to_string(),
            metrics_json: json!({ "ms": 100.0 }),
            params_json: json!({}),
            notes_md: String::new(),
        })
        .await
        .unwrap();
    let _curr = db
        .store
        .record_kb_benchmark(&RecordKbBenchmarkRequest {
            project_slug: "root".to_string(),
            suite: "extract".to_string(),
            name: "snapshot".to_string(),
            commit_sha: "bbb222".to_string(),
            branch: "feat".to_string(),
            env_label: "wodka".to_string(),
            metrics_json: json!({ "ms": 50.0 }),
            params_json: json!({}),
            notes_md: String::new(),
        })
        .await
        .unwrap();
    let cmp = db
        .store
        .query_kb_benchmarks(&QueryKbBenchmarksRequest {
            project_slug: "root".to_string(),
            suite: Some("extract".to_string()),
            name: Some("snapshot".to_string()),
            commit_sha: None,
            env_label: None,
            baseline_id: Some(base.id.clone()),
            baseline_commit_sha: None,
            limit: Some(10),
        })
        .await
        .unwrap();
    assert_eq!(cmp.benchmarks.len(), 2);
    let newer = cmp
        .comparisons
        .iter()
        .find(|c| c.benchmark_id != base.id)
        .unwrap();
    let ms_delta = newer.deltas.iter().find(|d| d.metric == "ms").unwrap();
    assert!((ms_delta.delta - (-50.0)).abs() < 1e-6);

    db.drop_schema().await;
}

#[tokio::test]
async fn kb_mcp_all_tools_reembed_skip_healthz_metrics_and_no_rest_routes() {
    let embed_calls = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&embed_calls);
    let embed_route = format!("/v1beta/models/{KB_EMBEDDING_MODEL}:embedContent");
    let mock_gemini = Router::new().route(
        &embed_route,
        post(move || {
            let counter = Arc::clone(&counter);
            async move {
                counter.fetch_add(1, Ordering::SeqCst);
                axum::Json(json!({
                    "embedding": { "values": unit_embedding(5) }
                }))
            }
        }),
    );
    let mock_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock_addr = mock_listener.local_addr().unwrap();
    let mock_shutdown = CancellationToken::new();
    let mock_token = mock_shutdown.clone();
    let mock_handle = tokio::spawn(async move {
        let _ = axum::serve(mock_listener, mock_gemini)
            .with_graceful_shutdown(mock_token.cancelled_owned())
            .await;
    });

    let db = TestDb::new().await;
    let state = AppState {
        store: db.store.clone(),
        metrics: Arc::new(MetricsRegistry::new()),
        embedder: Arc::new(
            GeminiEmbedder::new(
                &format!("http://{mock_addr}"),
                Some("test-api-key".to_string()),
            )
            .unwrap(),
        ),
        version: "test".to_string(),
    };
    let server = TestServer::start(state).await;

    let call_mcp = |id: u64, method: &str, params: Value| {
        let payload = serde_json::to_vec(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params
        }))
        .unwrap();
        Request::builder()
            .method("POST")
            .uri("/mcp")
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .body(Body::from(payload))
            .unwrap()
    };

    // Legacy REST routes must return 404.
    let rest_resp = server
        .send(
            Request::builder()
                .method("GET")
                .uri("/api/v1/kb/projects")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(rest_resp.status, StatusCode::NOT_FOUND);

    // 1. tools/list exposes all 11 KB MCP tools.
    let list_resp = server.send(call_mcp(1, "tools/list", json!({}))).await;
    assert_eq!(list_resp.status, StatusCode::OK);
    let list_json = list_resp.json();
    let mut tool_names: Vec<&str> = list_json["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    tool_names.sort_unstable();
    assert_eq!(
        tool_names,
        vec![
            "kb_get_doc",
            "kb_get_review",
            "kb_list_docs",
            "kb_list_projects",
            "kb_query_benchmarks",
            "kb_record_benchmark",
            "kb_review_stats",
            "kb_save_doc",
            "kb_search",
            "kb_search_reviews",
            "kb_upsert_project",
        ]
    );

    // 2. kb_upsert_project and kb_list_projects.
    let resp = server
        .send(call_mcp(
            2,
            "tools/call",
            json!({
                "name": "kb_upsert_project",
                "arguments": { "slug": "embed-proj", "name": "Embed Project" }
            }),
        ))
        .await;
    assert_eq!(resp.status, StatusCode::OK);
    assert_eq!(resp.json()["result"]["isError"], Value::Bool(false));

    let resp = server
        .send(call_mcp(
            3,
            "tools/call",
            json!({ "name": "kb_list_projects", "arguments": {} }),
        ))
        .await;
    assert_eq!(resp.status, StatusCode::OK);
    assert_eq!(
        resp.json()["result"]["structuredContent"]["projects"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // 3. kb_save_doc embeds once, then skips re-embedding when unchanged.
    let save_args = json!({
        "project_slug": "embed-proj",
        "kind": "doc",
        "title": "Vector Guide",
        "source_ref": "docs/vector",
        "body_md": "# Vector\nSemantic search backed by pgvector HNSW.\n",
        "tags": ["vector"]
    });
    let resp = server
        .send(call_mcp(
            4,
            "tools/call",
            json!({ "name": "kb_save_doc", "arguments": save_args }),
        ))
        .await;
    assert_eq!(resp.status, StatusCode::OK);
    let doc_id = resp.json()["result"]["structuredContent"]["document"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(embed_calls.load(Ordering::SeqCst), 1);

    let resp = server
        .send(call_mcp(
            5,
            "tools/call",
            json!({ "name": "kb_save_doc", "arguments": save_args }),
        ))
        .await;
    assert_eq!(resp.status, StatusCode::OK);
    assert_eq!(embed_calls.load(Ordering::SeqCst), 1);

    // 4. kb_get_doc rejects missing selector and returns saved doc by ID.
    let err_resp = server
        .send(call_mcp(
            6,
            "tools/call",
            json!({ "name": "kb_get_doc", "arguments": {} }),
        ))
        .await;
    assert_eq!(err_resp.status, StatusCode::OK);
    let err_json = err_resp.json();
    assert!(
        err_json["error"].is_null(),
        "expected tool error, got JSON-RPC error: {err_json}"
    );
    assert_eq!(err_json["result"]["isError"], Value::Bool(true));
    let err_text = err_json["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_default();
    assert!(
        err_text.contains("provide id or project_slug with source_ref"),
        "unexpected kb_get_doc error text: {err_text}"
    );

    let resp = server
        .send(call_mcp(
            7,
            "tools/call",
            json!({ "name": "kb_get_doc", "arguments": { "id": doc_id } }),
        ))
        .await;
    assert_eq!(resp.status, StatusCode::OK);
    assert_eq!(
        resp.json()["result"]["structuredContent"]["title"].as_str(),
        Some("Vector Guide")
    );

    let resp = server
        .send(call_mcp(
            8,
            "tools/call",
            json!({ "name": "kb_list_docs", "arguments": { "project_slug": "embed-proj" } }),
        ))
        .await;
    assert_eq!(resp.status, StatusCode::OK);
    assert_eq!(
        resp.json()["result"]["structuredContent"]["documents"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // 5. kb_search uses embeddings.
    let resp = server
        .send(call_mcp(
            9,
            "tools/call",
            json!({
                "name": "kb_search",
                "arguments": { "query": "zzzzsemanticonly", "project_slug": "embed-proj" }
            }),
        ))
        .await;
    assert_eq!(resp.status, StatusCode::OK);
    let search: KbSearchResponse =
        serde_json::from_value(resp.json()["result"]["structuredContent"].clone()).unwrap();
    assert!(search.used_embeddings);
    assert_eq!(search.hits.len(), 1);
    assert_eq!(search.hits[0].doc_id, doc_id);
    assert_eq!(embed_calls.load(Ordering::SeqCst), 2);

    // 6. kb_record_benchmark and kb_query_benchmarks.
    let resp = server
        .send(call_mcp(
            10,
            "tools/call",
            json!({
                "name": "kb_record_benchmark",
                "arguments": {
                    "project_slug": "embed-proj",
                    "suite": "search",
                    "name": "latency",
                    "commit_sha": "abc111",
                    "branch": "main",
                    "env_label": "wodka",
                    "metrics_json": { "p95_ms": 12.5 }
                }
            }),
        ))
        .await;
    assert_eq!(resp.status, StatusCode::OK);
    assert_eq!(resp.json()["result"]["isError"], Value::Bool(false));

    let resp = server
        .send(call_mcp(
            11,
            "tools/call",
            json!({
                "name": "kb_query_benchmarks",
                "arguments": { "project_slug": "embed-proj", "suite": "search" }
            }),
        ))
        .await;
    assert_eq!(resp.status, StatusCode::OK);
    assert_eq!(
        resp.json()["result"]["structuredContent"]["benchmarks"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // 7. GET /healthz and GET /metrics.
    let health_resp = server
        .send(
            Request::builder()
                .method("GET")
                .uri("/healthz")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(health_resp.status, StatusCode::OK);
    assert_eq!(health_resp.json()["status"].as_str(), Some("ok"));

    let metrics_resp = server
        .send(
            Request::builder()
                .method("GET")
                .uri("/metrics")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(metrics_resp.status, StatusCode::OK);
    let metrics_text = String::from_utf8(metrics_resp.body).unwrap();
    assert!(metrics_text.contains("krakozhia_records_total{kind=\"kb_documents\"} 1"));
    assert!(metrics_text.contains("krakozhia_records_total{kind=\"kb_benchmarks\"} 1"));
    assert!(
        metrics_text.contains("krakozhia_http_requests_total{route=\"/healthz\",status=\"200\"} 1")
    );

    server.stop().await;
    mock_shutdown.cancel();
    let _ = mock_handle.await;
    db.drop_schema().await;
}

#[tokio::test]
async fn test_db_drop_cleans_schema_without_deadlock_on_current_thread_runtime() {
    let verifier = TestDb::new().await;
    let dropped_schema = {
        let ephemeral = TestDb::new().await;
        let name = ephemeral.schema_name().to_string();
        let _ = ephemeral.store.list_kb_projects(None).await.unwrap();
        name
    };
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM information_schema.schemata WHERE schema_name = $1)",
    )
    .bind(&dropped_schema)
    .fetch_one(verifier.store.pool())
    .await
    .unwrap();
    assert!(
        !exists,
        "TestDb::drop must remove temporary schema {dropped_schema} without hanging"
    );
    verifier.drop_schema().await;
}

#[tokio::test]
async fn upsert_kb_project_enforces_unique_repo_full_name() {
    let db = TestDb::new().await;

    db.store
        .upsert_kb_project(&UpsertKbProjectRequest {
            slug: "benchmarks".to_string(),
            name: "Benchmarks".to_string(),
            parent_slug: None,
            description: String::new(),
            repo_full_name: "rapira-rs/benchmarks".to_string(),
            metadata_json: json!({}),
        })
        .await
        .unwrap();

    // Case-insensitive duplicate on a different slug must fail.
    let err = db
        .store
        .upsert_kb_project(&UpsertKbProjectRequest {
            slug: "rapira-benchmarks".to_string(),
            name: "Rapira Benchmarks".to_string(),
            parent_slug: None,
            description: String::new(),
            repo_full_name: "Rapira-RS/Benchmarks".to_string(),
            metadata_json: json!({}),
        })
        .await
        .expect_err("duplicate repo_full_name must be rejected");
    assert!(err.to_string().contains("benchmarks"), "{err}");

    // Updating the owning slug with the same repo_full_name succeeds.
    db.store
        .upsert_kb_project(&UpsertKbProjectRequest {
            slug: "benchmarks".to_string(),
            name: "Rapira Benchmarks".to_string(),
            parent_slug: None,
            description: "Updated".to_string(),
            repo_full_name: "rapira-rs/benchmarks".to_string(),
            metadata_json: json!({}),
        })
        .await
        .unwrap();

    // Multiple projects with empty repo_full_name succeed.
    for slug in ["general", "flyhr-ai"] {
        db.store
            .upsert_kb_project(&UpsertKbProjectRequest {
                slug: slug.to_string(),
                name: slug.to_string(),
                parent_slug: None,
                description: String::new(),
                repo_full_name: String::new(),
                metadata_json: json!({}),
            })
            .await
            .unwrap();
    }

    db.drop_schema().await;
}
