//! Integration tests for KB HTTP routes and MCP tools using lexical search fallback.

use std::sync::Arc;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use krakozhia_artifacts::ArtifactStore;
use krakozhia_protocol::kb::{
    KbDocumentKind, KbSearchResponse, SaveKbDocRequest, UpsertKbProjectRequest,
};
use krakozhia_server::events::{EventHub, WorkspaceHealthMeta};
use krakozhia_server::http::{AppState, build_router};
use krakozhia_server::kb::embedder::GeminiEmbedder;
use krakozhia_server::metrics::MetricsRegistry;
use krakozhia_store::test_support::TestDb;
use serde_json::{Value, json};
use tokio::net::TcpListener;

async fn send(router: &axum::Router, req: Request<Body>) -> (StatusCode, Vec<u8>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = router.clone();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let client = reqwest::Client::new();
    let url = format!("http://{addr}{}", req.uri());
    let mut builder = client.request(req.method().clone(), url);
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
    server.abort();
    (status, bytes)
}

#[tokio::test]
async fn kb_http_and_mcp_round_trip_with_lexical_fallback() {
    let db = TestDb::new().await;
    let hub = Arc::new(EventHub::new(WorkspaceHealthMeta::default()));
    let publisher = krakozhia_server::events::AuditEventPublisher::new(
        db.store.clone(),
        Arc::clone(&hub),
        "http://127.0.0.1:8080".to_string(),
        String::new(),
        "default".to_string(),
    );
    let state = AppState {
        store: db.store.clone(),
        artifacts: ArtifactStore::in_memory(),
        hub,
        publisher,
        metrics: Arc::new(MetricsRegistry::new()),
        embedder: Arc::new(
            GeminiEmbedder::new("https://generativelanguage.googleapis.com", None).unwrap(),
        ),
        launcher: None,
        version: "test".to_string(),
        public_url: "http://127.0.0.1:8080".to_string(),
    };
    let router = build_router(state);

    let (status, _) = send(
        &router,
        Request::builder()
            .method("POST")
            .uri("/api/v1/kb/projects")
            .header("content-type", "application/json")
            .body(Body::from(
                serde_json::to_vec(&UpsertKbProjectRequest {
                    slug: "krakozhia".to_string(),
                    name: "Krakozhia".to_string(),
                    parent_slug: None,
                    description: String::new(),
                    repo_full_name: String::new(),
                    metadata_json: json!({}),
                })
                .unwrap(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _) = send(
        &router,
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
                    body_md: "# RustFS\nRustFS stores snapshots and skill bundles.\n".to_string(),
                    tags: vec!["storage".to_string()],
                })
                .unwrap(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, body) = send(
        &router,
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

    let (status, mcp_body) = send(
        &router,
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

    db.drop_schema().await;
}
