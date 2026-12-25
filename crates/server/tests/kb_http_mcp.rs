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
    handle: JoinHandle<()>,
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
            handle,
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

    async fn stop(self) {
        self.shutdown.cancel();
        let _ = self.handle.await;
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

    // Hybrid search from parent scope finds child doc via vector + FTS + trgm RRF.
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
    assert_eq!(hits.len(), 1);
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
