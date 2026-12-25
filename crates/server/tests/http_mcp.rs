//! Integration tests for HTTP routes, LiveProgressMap, RustFS skills, and review MCP tools.

use std::sync::{Arc, Mutex};

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use futures::future::BoxFuture;
use krakozhia_artifacts::{ArtifactKey, ArtifactStore};
use krakozhia_protocol::audit::{
    AuditPromptRecord, ReviewAuditDetailResponse, ReviewAuditPromptPhase, ReviewAuditRunStatus,
    ReviewAuditStatus, ReviewerScope, RunProgressUpdate, StartAuditRequest,
};
use krakozhia_protocol::review::{
    CreateReviewRequest, ReviewFileInput, ReviewStatus, ReviewSummary,
};
use krakozhia_protocol::skill::{
    ReviewSkillDetail, ReviewSkillFileDigest, ReviewSkillFilePayload, ReviewSkillSummary,
    UpsertReviewSkillRequest, compute_skill_content_hash,
};
use krakozhia_protocol::temporal::PromptArchive;
use krakozhia_review_graph::initial_graph;
use krakozhia_server::events::{EventHub, WorkspaceHealthMeta};
use krakozhia_server::http::{AppState, build_router};
use krakozhia_server::kb::embedder::GeminiEmbedder;
use krakozhia_server::metrics::MetricsRegistry;
use krakozhia_server::workflows::audit::ReviewAuditWorkflowInput;
use krakozhia_server::workflows::client::{StartedWorkflow, WorkflowError, WorkflowLauncher};
use krakozhia_server::workflows::retry::RetryAuditNodeWorkflowInput;
use krakozhia_store::test_support::TestDb;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tower_util_dummy::call_app;

mod tower_util_dummy {
    use axum::Router;
    use axum::body::Body;
    use axum::http::Request;
    use axum::response::Response;
    use tokio::net::TcpListener;

    pub async fn call_app(router: &Router, req: Request<Body>) -> Response {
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
        let body_bytes = axum::body::to_bytes(req.into_body(), usize::MAX)
            .await
            .unwrap();
        if !body_bytes.is_empty() {
            builder = builder.body(body_bytes);
        }
        let resp = builder.send().await.unwrap();
        let status = resp.status();
        let bytes = resp.bytes().await.unwrap();
        server.abort();
        Response::builder()
            .status(status)
            .body(Body::from(bytes))
            .unwrap()
    }
}

#[derive(Default)]
struct StubLauncher {
    started: Mutex<Vec<String>>,
}

impl WorkflowLauncher for StubLauncher {
    fn start_review_audit<'a>(
        &'a self,
        input: ReviewAuditWorkflowInput,
    ) -> BoxFuture<'a, Result<StartedWorkflow, WorkflowError>> {
        self.started.lock().unwrap().push(input.audit_id.clone());
        Box::pin(async move {
            Ok(StartedWorkflow {
                workflow_id: format!("review-audit-{}", input.audit_id),
                run_id: Some("run-1".to_string()),
            })
        })
    }

    fn start_retry_node<'a>(
        &'a self,
        input: RetryAuditNodeWorkflowInput,
    ) -> BoxFuture<'a, Result<StartedWorkflow, WorkflowError>> {
        self.started
            .lock()
            .unwrap()
            .push(format!("retry:{}", input.audit_id));
        Box::pin(async move {
            Ok(StartedWorkflow {
                workflow_id: format!("review-audit-{}-retry", input.audit_id),
                run_id: Some("run-2".to_string()),
            })
        })
    }

    fn cancel_audit_workflows<'a>(
        &'a self,
        _audit_id: &'a str,
    ) -> BoxFuture<'a, Result<(), WorkflowError>> {
        Box::pin(async { Ok(()) })
    }
}

fn build_state(db: &TestDb) -> (AppState, ArtifactStore) {
    let artifacts = ArtifactStore::in_memory();
    let state = AppState {
        store: db.store.clone(),
        artifacts: artifacts.clone(),
        hub: Arc::new(EventHub::new(WorkspaceHealthMeta {
            version: "test".to_string(),
            public_url: "http://127.0.0.1:8080".to_string(),
            temporal_ui_url: String::new(),
            temporal_enabled: true,
        })),
        metrics: Arc::new(MetricsRegistry::new()),
        embedder: Arc::new(
            GeminiEmbedder::new("https://generativelanguage.googleapis.com", None).unwrap(),
        ),
        launcher: Some(Arc::new(StubLauncher::default())),
        version: "test".to_string(),
        public_url: "http://127.0.0.1:8080".to_string(),
        temporal_ui_url: String::new(),
        temporal_namespace: "default".to_string(),
    };
    (state, artifacts)
}

#[tokio::test]
async fn deleted_worker_routes_return_404_or_405_and_progress_overlays_without_db_writes() {
    let Some(db) = TestDb::new().await else {
        return;
    };
    let (state, artifacts) = build_state(&db);
    let router = build_router(state.clone());

    for (method, path) in [
        ("GET", "/api/v1/audits/aud_x/context"),
        ("POST", "/api/v1/audits/aud_x/prompts"),
        ("PATCH", "/api/v1/audits/aud_x/runs/codex:full"),
        ("POST", "/api/v1/audits/aud_x/runs/codex:full/complete"),
        ("POST", "/api/v1/audits/aud_x/runs/codex:full/fail"),
        ("POST", "/api/v1/audits/aud_x/finalize"),
    ] {
        let req = Request::builder()
            .method(method)
            .uri(path)
            .body(Body::empty())
            .unwrap();
        let resp = call_app(&router, req).await;
        assert!(
            matches!(
                resp.status(),
                StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED
            ),
            "{method} {path} returned {}",
            resp.status()
        );
    }

    let review = db
        .store
        .create_review(&CreateReviewRequest {
            project: "krakozhia".to_string(),
            title: "Progress test".to_string(),
            files: vec![ReviewFileInput {
                path: "src/lib.rs".to_string(),
                after_content: "fn x() {}\n".to_string(),
                added_lines: 1,
                ..Default::default()
            }],
            ..Default::default()
        })
        .await
        .unwrap();
    db.store
        .save_review_notes(
            &krakozhia_protocol::review::SaveReviewNotesRequest {
                review_id: review.review.id.clone(),
                revision: 1,
                summary_md: "ready".to_string(),
                skip_audit: true,
                ..Default::default()
            },
            "http://127.0.0.1:8080",
        )
        .await
        .unwrap();
    let init = initial_graph(ReviewerScope::Both);
    let audit_id = db
        .store
        .create_audit(
            &review.review.id,
            &StartAuditRequest::default(),
            ReviewerScope::Both,
            &init.runs,
            &init.edges,
            false,
        )
        .await
        .unwrap()
        .detail
        .unwrap()
        .audit
        .id;

    let prompt_key = ArtifactKey::prompt_archive(&audit_id, "codex:full", 1, "tok1").unwrap();
    artifacts
        .put_json_zst(
            &prompt_key,
            &PromptArchive {
                prompt_md: "hello prompt".to_string(),
                injected_context: Vec::new(),
            },
        )
        .await
        .unwrap();
    db.store
        .record_audit_prompt_key(
            &audit_id,
            "codex:full",
            ReviewAuditPromptPhase::Pass1,
            prompt_key.as_str(),
        )
        .await
        .unwrap();

    let prog_req = Request::builder()
        .method("POST")
        .uri(format!(
            "/api/v1/audits/{audit_id}/runs/codex:full/progress"
        ))
        .header("content-type", "application/json")
        .body(Body::from(
            serde_json::to_vec(&RunProgressUpdate {
                stage_message: "Scanning src/lib.rs".to_string(),
                session_id: "sess-live".to_string(),
                prompt_key: prompt_key.to_string(),
            })
            .unwrap(),
        ))
        .unwrap();
    assert_eq!(
        call_app(&router, prog_req).await.status(),
        StatusCode::NO_CONTENT
    );

    // Raw DB row stays queued, while GET overlays running + stage_message + session_id.
    let raw_db = db
        .store
        .get_audit_detail(&review.review.id, &audit_id)
        .await
        .unwrap();
    assert_eq!(raw_db.audit.status, ReviewAuditStatus::Queued);
    assert!(
        raw_db
            .runs
            .iter()
            .find(|r| r.node_key == "codex:full")
            .unwrap()
            .status
            == ReviewAuditRunStatus::Queued
    );

    let get_resp = call_app(
        &router,
        Request::builder()
            .method("GET")
            .uri(format!("/api/v1/audits/{audit_id}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(get_resp.status(), StatusCode::OK);
    let body = to_bytes(get_resp.into_body(), usize::MAX).await.unwrap();
    let decorated: ReviewAuditDetailResponse = serde_json::from_slice(&body).unwrap();
    assert_eq!(decorated.audit.status, ReviewAuditStatus::Reviewing);
    let codex_run = decorated
        .runs
        .iter()
        .find(|r| r.node_key == "codex:full")
        .unwrap();
    assert_eq!(codex_run.status, ReviewAuditRunStatus::Running);
    assert_eq!(codex_run.stage_message, "Scanning src/lib.rs");
    assert_eq!(codex_run.session_id, "sess-live");
    assert!(codex_run.started_at.is_some());

    let prompts_resp = call_app(
        &router,
        Request::builder()
            .method("GET")
            .uri(format!("/api/v1/audits/{audit_id}/prompts"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(prompts_resp.status(), StatusCode::OK);
    let p_body = to_bytes(prompts_resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let prompts: Vec<AuditPromptRecord> = serde_json::from_slice(&p_body).unwrap();
    assert_eq!(prompts.len(), 1);
    assert_eq!(prompts[0].prompt_md, "hello prompt");

    db.drop_schema().await;
}

#[tokio::test]
async fn skills_preserve_overlay_hash_and_reviews_support_include_archived_and_mcp_tools() {
    let Some(db) = TestDb::new().await else {
        return;
    };
    let (state, _artifacts) = build_state(&db);
    let router = build_router(state);

    let skill_md = b"---\nname: rust-rules\ndescription: Rust rules\n---\n# Rust\n";
    let sha = hex::encode(Sha256::digest(skill_md));
    let put_req = UpsertReviewSkillRequest {
        languages: Some(vec!["rust".to_string()]),
        overlay_md: Some("Project overlay".to_string()),
        enabled: Some(true),
        files: vec![ReviewSkillFilePayload {
            rel_path: "SKILL.md".to_string(),
            content: skill_md.to_vec(),
            executable: false,
            sha256: sha.clone(),
        }],
        ..Default::default()
    };
    let put_resp = call_app(
        &router,
        Request::builder()
            .method("PUT")
            .uri("/api/v1/skills/rust-rules")
            .header("content-type", "application/json")
            .body(Body::from(serde_json::to_vec(&put_req).unwrap()))
            .unwrap(),
    )
    .await;
    assert_eq!(put_resp.status(), StatusCode::OK);
    let first: ReviewSkillSummary =
        serde_json::from_slice(&to_bytes(put_resp.into_body(), usize::MAX).await.unwrap()).unwrap();
    let expected_hash = compute_skill_content_hash(
        "Project overlay",
        &[ReviewSkillFileDigest {
            rel_path: "SKILL.md".to_string(),
            executable: false,
            sha256: sha,
        }],
    );
    assert_eq!(first.content_hash, expected_hash);

    // Omitting overlay_md must keep the existing overlay AND matching hash.
    let update_without_overlay = UpsertReviewSkillRequest {
        overlay_md: None,
        ..put_req
    };
    let put_resp_2 = call_app(
        &router,
        Request::builder()
            .method("PUT")
            .uri("/api/v1/skills/rust-rules")
            .header("content-type", "application/json")
            .body(Body::from(
                serde_json::to_vec(&update_without_overlay).unwrap(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(put_resp_2.status(), StatusCode::OK);
    let second: ReviewSkillSummary =
        serde_json::from_slice(&to_bytes(put_resp_2.into_body(), usize::MAX).await.unwrap())
            .unwrap();
    assert_eq!(second.overlay_md, "Project overlay");
    assert_eq!(second.content_hash, expected_hash);

    let get_skill = call_app(
        &router,
        Request::builder()
            .method("GET")
            .uri("/api/v1/skills/rust-rules")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    let detail: ReviewSkillDetail =
        serde_json::from_slice(&to_bytes(get_skill.into_body(), usize::MAX).await.unwrap())
            .unwrap();
    assert_eq!(detail.files[0].content, skill_md);

    let del_resp = call_app(
        &router,
        Request::builder()
            .method("DELETE")
            .uri("/api/v1/skills/rust-rules")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(del_resp.status(), StatusCode::NO_CONTENT);

    // Check include_archived=true and status=all on GET /api/v1/reviews.
    let sample_file = vec![ReviewFileInput {
        path: "src/lib.rs".to_string(),
        after_content: "fn x() {}\n".to_string(),
        added_lines: 1,
        ..Default::default()
    }];
    let open = db
        .store
        .create_review(&CreateReviewRequest {
            project: "krakozhia".to_string(),
            title: "Open".to_string(),
            files: sample_file.clone(),
            ..Default::default()
        })
        .await
        .unwrap();
    let arch = db
        .store
        .create_review(&CreateReviewRequest {
            project: "krakozhia".to_string(),
            title: "Archived".to_string(),
            files: sample_file,
            ..Default::default()
        })
        .await
        .unwrap();
    db.store
        .update_review_status(&arch.review.id, ReviewStatus::Archived, None)
        .await
        .unwrap();

    for qs in ["?include_archived=true", "?status=all"] {
        let resp = call_app(
            &router,
            Request::builder()
                .method("GET")
                .uri(format!("/api/v1/reviews{qs}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let list: Vec<ReviewSummary> =
            serde_json::from_slice(&to_bytes(resp.into_body(), usize::MAX).await.unwrap()).unwrap();
        assert_eq!(list.len(), 2, "query {qs}");
    }

    // Verify MCP tools/call works for get_review.
    let mcp_req = Request::builder()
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
                    "name": "get_review",
                    "arguments": { "review_id": open.review.id, "revision": 0 }
                }
            }))
            .unwrap(),
        ))
        .unwrap();
    let mcp_resp = call_app(&router, mcp_req).await;
    assert_eq!(mcp_resp.status(), StatusCode::OK);
    let mcp_json: Value =
        serde_json::from_slice(&to_bytes(mcp_resp.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(mcp_json["result"]["isError"], Value::Bool(false));

    db.drop_schema().await;
}
