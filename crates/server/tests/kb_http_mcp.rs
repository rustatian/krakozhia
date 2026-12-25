//! Integration tests for KB HTTP routes, MCP tools, and PostgreSQL hybrid search.

use std::sync::Arc;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use krakozhia_protocol::kb::{
    KB_EMBEDDING_DIMENSIONS, KbDocumentDetail, KbDocumentKind, KbProject, KbSearchResponse,
    QueryKbBenchmarksRequest, RecordKbBenchmarkRequest, SaveKbDocRequest, UpsertKbProjectRequest,
};
use krakozhia_server::http::{AppState, build_router_with_shutdown};
use krakozhia_server::kb::embedder::GeminiEmbedder;
use krakozhia_server::kb::store::test_support::TestDb;
use krakozhia_server::kb::store::{KbChunkWrite, KbDocUpsertInput, KbSearchParams};
use krakozhia_server::metrics::MetricsRegistry;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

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

    async fn send(&self, req: Request<Body>) -> (StatusCode, Vec<u8>) {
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
        let bytes = resp.bytes().await.unwrap().to_vec();
        (status, bytes)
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

#[tokio::test]
async fn kb_http_and_mcp_round_trip_with_lexical_fallback() {
    let db = TestDb::new().await;
    let state = AppState {
        store: db.store.clone(),
        metrics: Arc::new(MetricsRegistry::new()),
        embedder: Arc::new(
            GeminiEmbedder::new("https://generativelanguage.googleapis.com", None).unwrap(),
        ),
        version: "test".to_string(),
    };
    let server = TestServer::start(state).await;

    let (status, proj_body) = server
        .send(
            Request::builder()
                .method("POST")
                .uri("/api/v1/kb/projects")
                .header("content-type", "application/json")
                .body(Body::from(
                    serde_json::to_vec(&UpsertKbProjectRequest {
                        slug: "krakozhia".to_string(),
                        name: "Krakozhia".to_string(),
                        parent_slug: None,
                        description: "Review server".to_string(),
                        repo_full_name: "rustatian/krakozhia".to_string(),
                        metadata_json: json!({}),
                    })
                    .unwrap(),
                ))
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let proj: KbProject = serde_json::from_slice(&proj_body).unwrap();
    assert_eq!(proj.slug, "krakozhia");
    assert_eq!(proj.repo_full_name, "rustatian/krakozhia");

    let (status, doc_body) = server
        .send(
            Request::builder()
                .method("POST")
                .uri("/api/v1/kb/docs")
                .header("content-type", "application/json")
                .body(Body::from(
                    serde_json::to_vec(&SaveKbDocRequest {
                        project_slug: "krakozhia".to_string(),
                        kind: KbDocumentKind::Doc,
                        title: "RustFS layout".to_string(),
                        source_ref: "design/rustfs".to_string(),
                        body_md: "# RustFS\nRustFS stores snapshots and skill bundles.\n"
                            .to_string(),
                        tags: vec!["storage".to_string()],
                    })
                    .unwrap(),
                ))
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let saved: Value = serde_json::from_slice(&doc_body).unwrap();
    let doc: KbDocumentDetail = serde_json::from_value(saved["document"].clone()).unwrap();
    assert_eq!(doc.source_ref, "design/rustfs");
    assert_eq!(doc.title, "RustFS layout");

    let (status, body) = server
        .send(
            Request::builder()
                .method("GET")
                .uri("/api/v1/kb/search?q=snapshots&project=krakozhia")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let search: KbSearchResponse = serde_json::from_slice(&body).unwrap();
    assert!(!search.used_embeddings);
    assert_eq!(search.hits.len(), 1);
    assert_eq!(search.hits[0].doc_id, doc.id);

    let (status, mcp_body) = server
        .send(
            Request::builder()
                .method("POST")
                .uri("/mcp")
                .header("content-type", "application/json")
                .header("accept", "application/json, text/event-stream")
                .body(Body::from(
                    serde_json::to_vec(&json!({
                        "jsonrpc": "2.0",
                        "id": 1,
                        "method": "tools/call",
                        "params": {
                            "name": "kb_search",
                            "arguments": { "query": "bundles", "project_slug": "krakozhia" }
                        }
                    }))
                    .unwrap(),
                ))
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let mcp_json: Value = serde_json::from_slice(&mcp_body).unwrap();
    assert_eq!(mcp_json["result"]["isError"], Value::Bool(false));
    let text = mcp_json["result"]["content"][0]["text"].as_str().unwrap();
    let mcp_search: KbSearchResponse = serde_json::from_str(text).unwrap();
    assert_eq!(mcp_search.hits.len(), 1);
    assert_eq!(mcp_search.hits[0].doc_id, doc.id);
    let structured: KbSearchResponse =
        serde_json::from_value(mcp_json["result"]["structuredContent"].clone()).unwrap();
    assert_eq!(structured.hits.len(), 1);
    assert_eq!(structured.hits[0].doc_id, doc.id);

    // Non-trivial validation glue: benchmarks/compare rejects missing baseline; kb_get_doc rejects missing selector.
    let (cmp_status, _) = server
        .send(
            Request::builder()
                .method("GET")
                .uri("/api/v1/kb/benchmarks/compare?project=krakozhia")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(cmp_status, StatusCode::BAD_REQUEST);

    let (get_err_status, get_err_body) = server
        .send(
            Request::builder()
                .method("POST")
                .uri("/mcp")
                .header("content-type", "application/json")
                .header("accept", "application/json, text/event-stream")
                .body(Body::from(
                    serde_json::to_vec(&json!({
                        "jsonrpc": "2.0",
                        "id": 2,
                        "method": "tools/call",
                        "params": {
                            "name": "kb_get_doc",
                            "arguments": {}
                        }
                    }))
                    .unwrap(),
                ))
                .unwrap(),
        )
        .await;
    assert_eq!(get_err_status, StatusCode::OK);
    let get_err_json: Value = serde_json::from_slice(&get_err_body).unwrap();
    assert!(
        get_err_json["error"].is_object() || get_err_json["result"]["isError"] == Value::Bool(true)
    );

    server.stop().await;
    db.drop_schema().await;
}

#[tokio::test]
async fn kb_store_hybrid_search_hierarchy_unchanged_doc_benchmarks_and_secrets() {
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
    let cycle_err = db
        .store
        .upsert_kb_project(&UpsertKbProjectRequest {
            slug: "root".to_string(),
            name: "Root".to_string(),
            parent_slug: Some("child".to_string()),
            description: String::new(),
            repo_full_name: String::new(),
            metadata_json: json!({}),
        })
        .await;
    assert!(cycle_err.is_err());

    // Secret scanning rejects leaked credentials.
    let fake_token = format!("{}{}", "ghp_", "A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q7r8");
    let secret_err = db
        .store
        .upsert_kb_document_with_chunks(KbDocUpsertInput {
            project_slug: "child".to_string(),
            kind: KbDocumentKind::Doc,
            title: "Secret".to_string(),
            source_ref: "sec".to_string(),
            body_md: &fake_token,
            tags: Vec::new(),
            content_sha256: "sha".to_string(),
            embedding_model: String::new(),
            chunks: Vec::new(),
        })
        .await;
    assert!(secret_err.is_err());

    let doc = db
        .store
        .upsert_kb_document_with_chunks(KbDocUpsertInput {
            project_slug: "child".to_string(),
            kind: KbDocumentKind::Doc,
            title: "Vector Routing".to_string(),
            source_ref: "arch/vector".to_string(),
            body_md: "Hybrid RRF fuses pgvector HNSW with tsvector FTS and trigram fallback.",
            tags: vec!["search".to_string()],
            content_sha256: "deadbeef".to_string(),
            embedding_model: "gemini-embedding-2".to_string(),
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

    // Unchanged document metadata update preserves chunks and embeddings without re-embedding.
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

    // Distinct docs isolate vector-only, FTS-only, trigram fallback, and per-doc deduplication.
    let vec_only_doc = db
        .store
        .upsert_kb_document_with_chunks(KbDocUpsertInput {
            project_slug: "child".to_string(),
            kind: KbDocumentKind::Note,
            title: "Semantic Cluster".to_string(),
            source_ref: "arch/semantic".to_string(),
            body_md: "Completely unrelated lexical tokens alpha beta gamma.",
            tags: vec!["rrf".to_string()],
            content_sha256: "vecsha".to_string(),
            embedding_model: "gemini-embedding-2".to_string(),
            chunks: vec![
                KbChunkWrite {
                    chunk_index: 0,
                    heading: "Chunk Zero".to_string(),
                    content: "Completely unrelated lexical tokens alpha beta gamma.".to_string(),
                    embedding: Some(unit_embedding(7)),
                },
                KbChunkWrite {
                    chunk_index: 1,
                    heading: "Chunk One".to_string(),
                    content: "Another semantic chunk for deduplication verification.".to_string(),
                    embedding: Some(unit_embedding(7)),
                },
            ],
        })
        .await
        .unwrap();

    let trgm_doc = db
        .store
        .upsert_kb_document_with_chunks(KbDocUpsertInput {
            project_slug: "child".to_string(),
            kind: KbDocumentKind::Note,
            title: "Trigram Target".to_string(),
            source_ref: "arch/trgm".to_string(),
            body_md: "Kubernetes statefulset rollout configuration.",
            tags: vec!["rrf".to_string()],
            content_sha256: "trgmsha".to_string(),
            embedding_model: String::new(),
            chunks: vec![KbChunkWrite {
                chunk_index: 0,
                heading: "Rollout".to_string(),
                content: "Kubernetes statefulset rollout configuration.".to_string(),
                embedding: None,
            }],
        })
        .await
        .unwrap();

    // 1. Vector-only query matches vec_only_doc (no lexical overlap) and deduplicates its 2 chunks.
    let vec_hits = db
        .store
        .search_kb(&KbSearchParams {
            query: "zzzznomatchword".to_string(),
            query_embedding: Some(unit_embedding(7)),
            project_slug: Some("root".to_string()),
            include_parents: false,
            include_children: true,
            kind: Some(KbDocumentKind::Note),
            tags: vec!["rrf".to_string()],
            limit: 5,
        })
        .await
        .unwrap();
    assert_eq!(vec_hits.len(), 2);
    assert_eq!(vec_hits[0].doc_id, vec_only_doc.id);
    assert_eq!(
        vec_hits
            .iter()
            .filter(|h| h.doc_id == vec_only_doc.id)
            .count(),
        1
    );
    assert!(vec_hits.iter().all(|h| h.doc_id != trgm_doc.id));

    // 2. Typo query with no embedding triggers pg_trgm fallback when FTS returns 0 rows.
    let trgm_hits = db
        .store
        .search_kb(&KbSearchParams {
            query: "kubernetis statefulset".to_string(),
            query_embedding: None,
            project_slug: Some("root".to_string()),
            include_parents: false,
            include_children: true,
            kind: Some(KbDocumentKind::Note),
            tags: vec!["rrf".to_string()],
            limit: 5,
        })
        .await
        .unwrap();
    assert_eq!(trgm_hits.len(), 1);
    assert_eq!(trgm_hits[0].doc_id, trgm_doc.id);

    // 3. Stemmed FTS-only query with no embedding matches `doc` via tsvector stemming.
    let fts_hits = db
        .store
        .search_kb(&KbSearchParams {
            query: "trigrams".to_string(),
            query_embedding: None,
            project_slug: Some("root".to_string()),
            include_parents: false,
            include_children: true,
            kind: Some(KbDocumentKind::Note),
            tags: vec!["rrf".to_string()],
            limit: 5,
        })
        .await
        .unwrap();
    assert_eq!(fts_hits.len(), 1);
    assert_eq!(fts_hits[0].doc_id, doc.id);

    // 4. Hybrid query where `doc` matches both vector(3) and FTS ranks `doc` first.
    let hits = db
        .store
        .search_kb(&KbSearchParams {
            query: "pgvector trigram".to_string(),
            query_embedding: Some(unit_embedding(3)),
            project_slug: Some("root".to_string()),
            include_parents: false,
            include_children: true,
            kind: Some(KbDocumentKind::Note),
            tags: vec!["rrf".to_string()],
            limit: 5,
        })
        .await
        .unwrap();
    assert!(!hits.is_empty());
    assert_eq!(hits[0].doc_id, doc.id);
    assert!(hits[0].score > 0.0);

    // Benchmarks compute baseline deltas cleanly.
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
            baseline_id: Some(base.id.to_string()),
            baseline_commit_sha: None,
            limit: Some(10),
        })
        .await
        .unwrap();
    assert_eq!(cmp.benchmarks.len(), 2);
    assert_eq!(cmp.comparisons.len(), 2);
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
async fn test_db_drop_cleans_schema_without_deadlock_on_current_thread_runtime() {
    let verifier = TestDb::new().await;
    let dropped_schema = {
        let ephemeral = TestDb::new().await;
        let name = ephemeral.schema_name().to_string();
        // Force an active connection on the current-thread runtime before dropping without drop_schema().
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
async fn kb_http_mcp_embeddings_reembed_skip_health_metrics_and_all_mcp_tools() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use axum::Router;
    use axum::routing::post;

    let embed_calls = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&embed_calls);
    let mock_gemini = Router::new().route(
        "/v1beta/models/gemini-embedding-2-exp-03-07:embedContent",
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
    // Catch any versioned Gemini embedding model path used by KB_EMBEDDING_MODEL.
    let counter2 = Arc::clone(&embed_calls);
    let mock_gemini = mock_gemini.route(
        "/v1beta/models/{model_op}",
        post(move || {
            let counter = Arc::clone(&counter2);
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

    // 1. tools/list exposes all 8 KB MCP tools.
    let (status, list_body) = server.send(call_mcp(1, "tools/list", json!({}))).await;
    assert_eq!(status, StatusCode::OK);
    let list_json: Value = serde_json::from_slice(&list_body).unwrap();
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
            "kb_list_docs",
            "kb_list_projects",
            "kb_query_benchmarks",
            "kb_record_benchmark",
            "kb_save_doc",
            "kb_search",
            "kb_upsert_project",
        ]
    );

    // 2. kb_upsert_project and kb_list_projects.
    let (status, body) = server
        .send(call_mcp(
            2,
            "tools/call",
            json!({
                "name": "kb_upsert_project",
                "arguments": { "slug": "embed-proj", "name": "Embed Project" }
            }),
        ))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap()["result"]["isError"],
        Value::Bool(false)
    );

    let (status, body) = server
        .send(call_mcp(
            3,
            "tools/call",
            json!({ "name": "kb_list_projects", "arguments": {} }),
        ))
        .await;
    assert_eq!(status, StatusCode::OK);
    let projs: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(projs["result"]["isError"], Value::Bool(false));
    assert_eq!(
        projs["result"]["structuredContent"]["projects"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // 3. kb_save_doc embeds once, then skips re-embedding when content and title are unchanged.
    let save_args = json!({
        "project_slug": "embed-proj",
        "kind": "doc",
        "title": "Vector Guide",
        "source_ref": "docs/vector",
        "body_md": "# Vector\nSemantic search backed by pgvector HNSW.\n",
        "tags": ["vector"]
    });
    let (status, body) = server
        .send(call_mcp(
            4,
            "tools/call",
            json!({ "name": "kb_save_doc", "arguments": save_args }),
        ))
        .await;
    assert_eq!(status, StatusCode::OK);
    let saved1: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(saved1["result"]["isError"], Value::Bool(false));
    let doc_id = saved1["result"]["structuredContent"]["document"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(embed_calls.load(Ordering::SeqCst), 1);

    let (status, body) = server
        .send(call_mcp(
            5,
            "tools/call",
            json!({ "name": "kb_save_doc", "arguments": save_args }),
        ))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap()["result"]["isError"],
        Value::Bool(false)
    );
    assert_eq!(
        embed_calls.load(Ordering::SeqCst),
        1,
        "unchanged document with matching embedding_model must skip re-embedding"
    );

    // 4. kb_get_doc and kb_list_docs.
    let (status, body) = server
        .send(call_mcp(
            6,
            "tools/call",
            json!({ "name": "kb_get_doc", "arguments": { "id": doc_id } }),
        ))
        .await;
    assert_eq!(status, StatusCode::OK);
    let got: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(got["result"]["isError"], Value::Bool(false));
    assert_eq!(
        got["result"]["structuredContent"]["title"].as_str(),
        Some("Vector Guide")
    );

    let (status, body) = server
        .send(call_mcp(
            7,
            "tools/call",
            json!({ "name": "kb_list_docs", "arguments": { "project_slug": "embed-proj" } }),
        ))
        .await;
    assert_eq!(status, StatusCode::OK);
    let docs_list: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(docs_list["result"]["isError"], Value::Bool(false));
    assert_eq!(
        docs_list["result"]["structuredContent"]["documents"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // 5. kb_search uses embeddings (used_embeddings == true) with zero lexical overlap.
    let (status, body) = server
        .send(call_mcp(
            8,
            "tools/call",
            json!({
                "name": "kb_search",
                "arguments": { "query": "zzzzsemanticonly", "project_slug": "embed-proj" }
            }),
        ))
        .await;
    assert_eq!(status, StatusCode::OK);
    let search_json: Value = serde_json::from_slice(&body).unwrap();
    let search: KbSearchResponse =
        serde_json::from_value(search_json["result"]["structuredContent"].clone()).unwrap();
    assert!(search.used_embeddings);
    assert_eq!(search.hits.len(), 1);
    assert_eq!(search.hits[0].doc_id, doc_id);
    assert_eq!(embed_calls.load(Ordering::SeqCst), 2);

    // 6. kb_record_benchmark and kb_query_benchmarks.
    let (status, body) = server
        .send(call_mcp(
            9,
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
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap()["result"]["isError"],
        Value::Bool(false)
    );

    let (status, body) = server
        .send(call_mcp(
            10,
            "tools/call",
            json!({
                "name": "kb_query_benchmarks",
                "arguments": { "project_slug": "embed-proj", "suite": "search" }
            }),
        ))
        .await;
    assert_eq!(status, StatusCode::OK);
    let bq: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(bq["result"]["isError"], Value::Bool(false));
    assert_eq!(
        bq["result"]["structuredContent"]["benchmarks"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // 7. GET /healthz and GET /metrics.
    let (health_status, health_body) = server
        .send(
            Request::builder()
                .method("GET")
                .uri("/healthz")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(health_status, StatusCode::OK);
    let health_json: Value = serde_json::from_slice(&health_body).unwrap();
    assert_eq!(health_json["status"].as_str(), Some("ok"));

    let (metrics_status, metrics_body) = server
        .send(
            Request::builder()
                .method("GET")
                .uri("/metrics")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(metrics_status, StatusCode::OK);
    let metrics_text = String::from_utf8(metrics_body).unwrap();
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
