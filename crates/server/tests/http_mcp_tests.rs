//! Integration tests for HTTP/JSON routes, SSE event streams, Prometheus metrics, and stateless MCP.

use std::collections::BTreeSet;
use std::future::Future;
use std::io::Write as _;
use std::panic::AssertUnwindSafe;
use std::str::FromStr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use flate2::Compression;
use flate2::write::GzEncoder;
use futures::future::BoxFuture;
use futures_util::FutureExt as _;
use krakozhia_api::events::{
    AgentStatus, ReviewEvent, ReviewInitialState, WorkspaceActivityKind, WorkspaceDelta,
    WorkspaceDeltaChange, WorkspaceSnapshot,
};
use krakozhia_api::types::{
    AddRevisionRequest, CompleteAuditRunRequest, CreateReviewRequest, CreateReviewResponse,
    FailAuditRunRequest, FileChangeType, FinalizeAuditRequest, RawFindingInput,
    ReviewAuditDetailResponse, ReviewAuditStatus, ReviewFileInput, ReviewFindingCategory,
    ReviewFindingHumanDecision, ReviewFindingLikelihood, ReviewFindingSeverity, ReviewFindingSide,
    ReviewFindingTriageStatus, ReviewSkillFilePayload, StartAuditRequest, SubmitFixPlanRequest,
    UpsertReviewSkillRequest,
};
use krakozhia_server::events::{EventHub, WorkspaceHealthMeta};
use krakozhia_server::http::{AppState, build_router_with_shutdown};
use krakozhia_server::kb::embedder::{DEFAULT_GEMINI_BASE_URL, GeminiEmbedder};
use krakozhia_server::metrics::MetricsRegistry;
use krakozhia_server::reviewwf::client::{StartedWorkflow, WorkflowError, WorkflowLauncher};
use krakozhia_server::reviewwf::workflows::{
    RetryAuditNodeWorkflowInput, ReviewAuditWorkflowInput,
};
use krakozhia_server::store::Store;
use reqwest::Client;
use serde_json::{Value, json};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{AssertSqlSafe, PgPool};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

struct TestServer {
    base_url: String,
    addr: std::net::SocketAddr,
    client: Client,
    hub: Arc<EventHub>,
    shutdown: CancellationToken,
    launcher: Arc<FakeLauncher>,
    server_task: Option<tokio::task::JoinHandle<()>>,
}

impl Drop for TestServer {
    fn drop(&mut self) {
        if let Some(task) = self.server_task.take() {
            task.abort();
        }
    }
}

#[derive(Default)]
struct FakeLauncherState {
    started_audits: Vec<ReviewAuditWorkflowInput>,
    started_retries: Vec<RetryAuditNodeWorkflowInput>,
    cancelled_audits: Vec<String>,
    retry_already_running: bool,
}

#[derive(Default)]
struct FakeLauncher {
    state: Mutex<FakeLauncherState>,
}

impl FakeLauncher {
    fn with_retry_already_running() -> Self {
        Self {
            state: Mutex::new(FakeLauncherState {
                retry_already_running: true,
                ..Default::default()
            }),
        }
    }

    fn started_audits(&self) -> Vec<ReviewAuditWorkflowInput> {
        self.state
            .lock()
            .expect("lock launcher")
            .started_audits
            .clone()
    }

    fn cancelled_audits(&self) -> Vec<String> {
        self.state
            .lock()
            .expect("lock launcher")
            .cancelled_audits
            .clone()
    }
}

impl WorkflowLauncher for FakeLauncher {
    fn start_review_audit<'a>(
        &'a self,
        input: ReviewAuditWorkflowInput,
    ) -> BoxFuture<'a, Result<StartedWorkflow, WorkflowError>> {
        Box::pin(async move {
            let wf_id = format!("review-audit-{}", input.audit_id);
            self.state
                .lock()
                .expect("lock launcher")
                .started_audits
                .push(input);
            Ok(StartedWorkflow {
                workflow_id: wf_id,
                run_id: Some("run_fake_1".to_string()),
            })
        })
    }

    fn start_retry_node<'a>(
        &'a self,
        input: RetryAuditNodeWorkflowInput,
    ) -> BoxFuture<'a, Result<StartedWorkflow, WorkflowError>> {
        Box::pin(async move {
            let mut guard = self.state.lock().expect("lock launcher");
            if guard.retry_already_running {
                return Err(WorkflowError::AlreadyRunning);
            }
            let wf_id = format!("review-audit-{}-retry", input.audit_id);
            guard.started_retries.push(input);
            Ok(StartedWorkflow {
                workflow_id: wf_id,
                run_id: Some("run_retry_1".to_string()),
            })
        })
    }

    fn cancel_audit_workflows<'a>(
        &'a self,
        audit_id: &'a str,
    ) -> BoxFuture<'a, Result<(), WorkflowError>> {
        Box::pin(async move {
            self.state
                .lock()
                .expect("lock launcher")
                .cancelled_audits
                .push(audit_id.to_string());
            Ok(())
        })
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
            .expect("KRAKOZHIA_TEST_DSN must be set for HTTP/MCP integration tests");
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

async fn with_test_server<F, Fut>(launcher: Arc<FakeLauncher>, test_fn: F)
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
            temporal_ui_url: "https://temporal.example.test".to_string(),
            temporal_enabled: true,
        },
        shutdown.child_token(),
    ));
    let metrics = Arc::new(MetricsRegistry::new());
    let embedder = Arc::new(
        GeminiEmbedder::new(DEFAULT_GEMINI_BASE_URL, None).expect("build offline embedder"),
    );
    let state = AppState {
        store,
        hub: Arc::clone(&hub),
        metrics,
        embedder,
        launcher: Some(launcher.clone()),
        version: "0.1.0-test".to_string(),
        public_url: base_url.clone(),
        temporal_ui_url: "https://temporal.example.test".to_string(),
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
        addr,
        client,
        hub,
        shutdown,
        launcher,
        server_task: Some(server_task),
    };

    let outcome = AssertUnwindSafe(test_fn(srv)).catch_unwind().await;
    db.cleanup().await;
    if let Err(payload) = outcome {
        std::panic::resume_unwind(payload);
    }
}

fn sample_create_review_request(title: &str) -> CreateReviewRequest {
    CreateReviewRequest {
        project: "krakozhia".to_string(),
        repo_full_name: "rustatian/krakozhia".to_string(),
        title: title.to_string(),
        branch: "feat/http".to_string(),
        base_ref: "main".to_string(),
        base_sha: "base111".to_string(),
        head_sha: "head222".to_string(),
        files: vec![ReviewFileInput {
            path: "src/lib.rs".to_string(),
            change_type: FileChangeType::Modified,
            language: "rust".to_string(),
            added_lines: 2,
            deleted_lines: 1,
            before_content: "pub fn greet() -> i32 {\n    1\n}\n".to_string(),
            after_content: "pub fn greet() -> i32 {\n    2\n}\n// extra\n".to_string(),
            unified_diff:
                "@@ -1,3 +1,4 @@\n pub fn greet() -> i32 {\n-    1\n+    2\n }\n+// extra\n"
                    .to_string(),
            ..Default::default()
        }],
        ..Default::default()
    }
}

#[derive(Debug)]
struct SseFrame {
    event: String,
    data: String,
}

async fn read_sse_frame(
    reader: &mut BufReader<tokio::net::tcp::OwnedReadHalf>,
) -> Option<SseFrame> {
    let mut event = String::new();
    let mut data_lines = Vec::new();
    loop {
        let mut line = String::new();
        let n = tokio::time::timeout(Duration::from_secs(5), reader.read_line(&mut line))
            .await
            .expect("timed out reading SSE line")
            .expect("read SSE line");
        if n == 0 {
            return None;
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            if !event.is_empty() || !data_lines.is_empty() {
                return Some(SseFrame {
                    event,
                    data: data_lines.join("\n"),
                });
            }
            continue;
        }
        if trimmed.starts_with(':') {
            continue;
        }
        if let Some(val) = trimmed.strip_prefix("event:") {
            event = val.trim().to_string();
        } else if let Some(val) = trimmed.strip_prefix("data:") {
            data_lines.push(val.trim_start().to_string());
        }
    }
}

async fn open_raw_sse(
    addr: std::net::SocketAddr,
    path_and_query: &str,
    accept_encoding: Option<&str>,
) -> (
    String,
    BufReader<tokio::net::tcp::OwnedReadHalf>,
    tokio::net::tcp::OwnedWriteHalf,
) {
    let stream = TcpStream::connect(addr).await.expect("connect raw TCP");
    let (read_half, mut write_half) = stream.into_split();
    let mut req = format!(
        "GET {path_and_query} HTTP/1.1\r\nHost: {addr}\r\nAccept: text/event-stream\r\nConnection: keep-alive\r\n"
    );
    if let Some(enc) = accept_encoding {
        req.push_str(&format!("Accept-Encoding: {enc}\r\n"));
    }
    req.push_str("\r\n");
    write_half
        .write_all(req.as_bytes())
        .await
        .expect("write raw SSE request");

    let mut reader = BufReader::new(read_half);
    let mut headers = String::new();
    loop {
        let mut line = String::new();
        let n = tokio::time::timeout(Duration::from_secs(5), reader.read_line(&mut line))
            .await
            .expect("timed out reading SSE headers")
            .expect("read header line");
        assert!(n > 0, "unexpected EOF reading SSE headers");
        headers.push_str(&line);
        if line == "\r\n" || line == "\n" {
            break;
        }
    }
    (headers, reader, write_half)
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

#[tokio::test]
async fn healthz_and_metrics_and_review_hint_exact_text_and_nosniff() {
    with_test_server(Arc::new(FakeLauncher::default()), |srv| async move {
        let health = srv
            .client
            .get(format!("{}/healthz", srv.base_url))
            .send()
            .await
            .expect("GET /healthz");
        assert_eq!(health.status(), 200);
        let health_json: Value = health.json().await.expect("healthz json");
        assert_eq!(health_json, json!({"status": "ok", "database": "ok"}));

        let valid = srv
            .client
            .get(format!("{}/reviews/rev_0123456789abcdef", srv.base_url))
            .send()
            .await
            .expect("GET /reviews valid");
        assert_eq!(valid.status(), 200);
        assert_eq!(
            valid
                .headers()
                .get("x-content-type-options")
                .and_then(|v| v.to_str().ok()),
            Some("nosniff")
        );
        assert_eq!(
            valid
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok()),
            Some("text/plain; charset=utf-8")
        );
        assert_eq!(
            valid.text().await.expect("valid body"),
            "Open this review in Rex: ktui rev_0123456789abcdef\n"
        );

        let invalid = srv
            .client
            .get(format!("{}/reviews/-bad-id", srv.base_url))
            .send()
            .await
            .expect("GET /reviews invalid");
        assert_eq!(invalid.status(), 400);
        assert_eq!(
            invalid
                .headers()
                .get("x-content-type-options")
                .and_then(|v| v.to_str().ok()),
            Some("nosniff")
        );
        assert_eq!(
            invalid.text().await.expect("invalid body"),
            "invalid review id\n"
        );

        let metrics = srv
            .client
            .get(format!("{}/metrics", srv.base_url))
            .send()
            .await
            .expect("GET /metrics");
        assert_eq!(metrics.status(), 200);
        assert_eq!(
            metrics
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok()),
            Some("text/plain; version=0.0.4; charset=utf-8")
        );
        let text = metrics.text().await.expect("metrics text");
        assert!(
            text.contains("krakozhia_http_requests_total{route=\"/healthz\",status=\"200\"} 1"),
            "missing /healthz metric in:\n{text}"
        );
        assert!(
            text.contains("krakozhia_records_total{kind=\"reviews\"} 0"),
            "missing reviews gauge in:\n{text}"
        );
    })
    .await;
}

#[tokio::test]
async fn skills_delete_missing_returns_404_with_not_found_message() {
    with_test_server(Arc::new(FakeLauncher::default()), |srv| async move {
        let resp = srv
            .client
            .delete(format!("{}/api/v1/skills/nonexistent-skill", srv.base_url))
            .send()
            .await
            .expect("DELETE missing skill");
        assert_eq!(resp.status(), 404);
        let body: Value = resp.json().await.expect("404 JSON body");
        assert_eq!(body["error"]["code"], json!("not_found"));
        let msg = body["error"]["message"].as_str().unwrap_or("");
        assert!(
            msg.to_ascii_lowercase().contains("not found"),
            "expected 'not found' in error message, got {msg:?}"
        );
    })
    .await;
}

#[tokio::test]
async fn large_gzipped_review_push_over_2mib_succeeds() {
    with_test_server(Arc::new(FakeLauncher::default()), |srv| async move {
        let line = "pub fn filler_line() -> usize { 42 }\n";
        let per_file = line.repeat(6_000); // ~222 KiB per file (under 256 KiB cap)
        let mut files = Vec::new();
        for idx in 0..12 {
            files.push(ReviewFileInput {
                path: format!("src/generated_{idx}.rs"),
                change_type: FileChangeType::Added,
                language: "rust".to_string(),
                added_lines: 6_000,
                after_content: per_file.clone(),
                ..Default::default()
            });
        }
        let req = CreateReviewRequest {
            project: "krakozhia".to_string(),
            title: "Large gzipped review".to_string(),
            files,
            ..Default::default()
        };
        let raw_json = serde_json::to_vec(&req).expect("serialize large review");
        assert!(
            raw_json.len() > 2 * 1024 * 1024,
            "expected payload > 2 MiB, got {} bytes",
            raw_json.len()
        );

        let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
        encoder.write_all(&raw_json).expect("gzip write");
        let compressed = encoder.finish().expect("gzip finish");

        let resp = srv
            .client
            .post(format!("{}/api/v1/reviews", srv.base_url))
            .header("Content-Type", "application/json")
            .header("Content-Encoding", "gzip")
            .body(compressed)
            .send()
            .await
            .expect("POST large gzipped review");
        let status = resp.status();
        let body = resp.text().await.expect("response body");
        assert_eq!(status, 201, "expected 201 Created, got {status}: {body}");
        let created: CreateReviewResponse = serde_json::from_str(&body).expect("parse create resp");
        assert!(created.review_id.starts_with("rev_"));
        assert_eq!(created.revision, 1);
    })
    .await;
}

#[tokio::test]
async fn sse_review_events_not_gzipped_and_agent_drop_emits_offline_presence() {
    with_test_server(Arc::new(FakeLauncher::default()), |srv| async move {
        let created: CreateReviewResponse = srv
            .client
            .post(format!("{}/api/v1/reviews", srv.base_url))
            .json(&sample_create_review_request("Presence test"))
            .send()
            .await
            .expect("create review")
            .json()
            .await
            .expect("parse create review");

        let (viewer_headers, mut viewer_reader, _viewer_write) = open_raw_sse(
            srv.addr,
            &format!("/api/v1/reviews/{}/events?role=viewer", created.review_id),
            Some("gzip"),
        )
        .await;
        let lower_headers = viewer_headers.to_ascii_lowercase();
        assert!(
            lower_headers.starts_with("http/1.1 200 ok"),
            "unexpected status headers:\n{viewer_headers}"
        );
        assert!(
            lower_headers.contains("content-type: text/event-stream"),
            "missing text/event-stream content-type:\n{viewer_headers}"
        );
        assert!(
            !lower_headers.contains("content-encoding: gzip"),
            "SSE response must not be gzipped:\n{viewer_headers}"
        );

        let initial_frame = read_sse_frame(&mut viewer_reader)
            .await
            .expect("viewer initial frame");
        let initial: ReviewInitialState =
            serde_json::from_str(&initial_frame.data).expect("parse ReviewInitialState");
        assert_eq!(initial.agent_status, AgentStatus::Offline);

        let (agent_headers, agent_reader, agent_write) = open_raw_sse(
            srv.addr,
            &format!("/api/v1/reviews/{}/events?role=agent", created.review_id),
            None,
        )
        .await;
        assert!(
            agent_headers
                .to_ascii_lowercase()
                .starts_with("http/1.1 200 ok"),
            "agent SSE failed:\n{agent_headers}"
        );

        let listening_frame = read_sse_frame(&mut viewer_reader)
            .await
            .expect("viewer listening presence frame");
        let listening_ev: ReviewEvent =
            serde_json::from_str(&listening_frame.data).expect("parse listening ReviewEvent");
        assert_eq!(listening_ev.event, "presence");
        assert_eq!(listening_ev.agent_status, Some(AgentStatus::Listening));
        assert_eq!(listening_ev.watchers, 1);

        // Drop the agent TCP stream abruptly without closing gracefully via protocol message.
        drop(agent_reader);
        drop(agent_write);

        let offline_frame = read_sse_frame(&mut viewer_reader)
            .await
            .expect("viewer offline presence frame");
        let offline_ev: ReviewEvent =
            serde_json::from_str(&offline_frame.data).expect("parse offline ReviewEvent");
        assert_eq!(offline_ev.event, "presence");
        assert_eq!(offline_ev.agent_status, Some(AgentStatus::Offline));
        assert_eq!(offline_ev.watchers, 0);
    })
    .await;
}

#[tokio::test]
async fn retry_node_returns_409_conflict_when_retry_workflow_already_running() {
    let launcher = Arc::new(FakeLauncher::with_retry_already_running());
    with_test_server(launcher, |srv| async move {
        let created: CreateReviewResponse = srv
            .client
            .post(format!("{}/api/v1/reviews", srv.base_url))
            .json(&sample_create_review_request("Retry conflict"))
            .send()
            .await
            .expect("create review")
            .json()
            .await
            .expect("parse create review");

        // Promote revision 1 to ready without starting auto-audit.
        let _ = mcp_post(
            &srv.client,
            &srv.base_url,
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": {
                    "name": "save_review_notes",
                    "arguments": {
                        "review_id": created.review_id,
                        "summary_md": "Ready for manual audit",
                        "skip_audit": true
                    }
                }
            }),
        )
        .await;

        let audit_resp = srv
            .client
            .post(format!(
                "{}/api/v1/reviews/{}/audits",
                srv.base_url, created.review_id
            ))
            .json(&StartAuditRequest {
                reviewers: vec!["codex".to_string()],
                ..Default::default()
            })
            .send()
            .await
            .expect("start audit");
        assert_eq!(audit_resp.status(), 201);
        let audit: ReviewAuditDetailResponse = audit_resp.json().await.expect("parse audit detail");
        assert_eq!(
            audit.audit.workflow_id,
            format!("review-audit-{}", audit.audit.id)
        );

        let fail_resp = srv
            .client
            .post(format!(
                "{}/api/v1/audits/{}/runs/codex:full/fail",
                srv.base_url, audit.audit.id
            ))
            .json(&FailAuditRunRequest {
                error_message: "transient failure".to_string(),
                ..Default::default()
            })
            .send()
            .await
            .expect("fail codex run");
        assert_eq!(fail_resp.status(), 200);

        let finalize_resp = srv
            .client
            .post(format!(
                "{}/api/v1/audits/{}/finalize",
                srv.base_url, audit.audit.id
            ))
            .json(&FinalizeAuditRequest::default())
            .send()
            .await
            .expect("finalize failed audit");
        assert_eq!(finalize_resp.status(), 200);
        let finalized: ReviewAuditDetailResponse =
            finalize_resp.json().await.expect("parse finalized audit");
        assert_eq!(finalized.audit.status, ReviewAuditStatus::Failed);

        let retry_resp = srv
            .client
            .post(format!(
                "{}/api/v1/audits/{}/runs/codex:full/retry",
                srv.base_url, audit.audit.id
            ))
            .json(&json!({}))
            .send()
            .await
            .expect("retry codex run");
        assert_eq!(retry_resp.status(), 409);
        let err_json: Value = retry_resp.json().await.expect("409 error body");
        assert_eq!(err_json["error"]["code"], json!("conflict"));

        let after: ReviewAuditDetailResponse = srv
            .client
            .get(format!("{}/api/v1/audits/{}", srv.base_url, audit.audit.id))
            .send()
            .await
            .expect("get audit after failed retry")
            .json()
            .await
            .expect("parse audit detail");
        let codex_run = after
            .runs
            .iter()
            .find(|r| r.node_key == "codex:full")
            .expect("codex:full run present");
        assert_eq!(
            codex_run.status.clone(),
            krakozhia_api::types::ReviewAuditRunStatus::Failed
        );
    })
    .await;
}

#[tokio::test]
async fn mcp_lists_exact_13_tools_and_executes_save_notes_get_review_triage_mark_fixed() {
    let launcher = Arc::new(FakeLauncher::default());
    with_test_server(launcher, |srv| async move {
        let init_resp = mcp_post(
            &srv.client,
            &srv.base_url,
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": "2025-03-26",
                    "capabilities": {},
                    "clientInfo": { "name": "test-client", "version": "1.0.0" }
                }
            }),
        )
        .await;
        assert!(init_resp["result"]["capabilities"]["tools"].is_object());
        assert_eq!(
            init_resp["result"]["serverInfo"]["name"],
            json!("krakozhia")
        );
        assert_eq!(
            init_resp["result"]["serverInfo"]["version"],
            json!("0.1.0-test")
        );

        let list_resp = mcp_post(
            &srv.client,
            &srv.base_url,
            json!({
                "jsonrpc": "2.0",
                "id": 2,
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

        let created: CreateReviewResponse = srv
            .client
            .post(format!("{}/api/v1/reviews", srv.base_url))
            .json(&sample_create_review_request("MCP flow"))
            .send()
            .await
            .expect("create review")
            .json()
            .await
            .expect("parse create review");

        let save_resp = mcp_post(
            &srv.client,
            &srv.base_url,
            json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": {
                    "name": "save_review_notes",
                    "arguments": {
                        "review_id": created.review_id,
                        "summary_md": "Full overview"
                    }
                }
            }),
        )
        .await;
        assert_eq!(save_resp["result"]["isError"], json!(false));

        // Wait briefly for detached auto-audit launch from save_review_notes.
        let mut started = Vec::new();
        for _ in 0..40 {
            started = srv.launcher.started_audits();
            if !started.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert_eq!(started.len(), 1, "expected auto-audit launch on rev 1");
        let audit_id = started[0].audit_id.clone();

        let get_resp = mcp_post(
            &srv.client,
            &srv.base_url,
            json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "tools/call",
                "params": {
                    "name": "get_review",
                    "arguments": { "review_id": created.review_id }
                }
            }),
        )
        .await;
        assert_eq!(get_resp["result"]["isError"], json!(false));
        assert_eq!(
            get_resp["result"]["structuredContent"]["review"]["id"],
            json!(created.review_id)
        );
        assert!(
            get_resp["result"]["structuredContent"]["files"][0]["hunks"]
                .as_array()
                .is_some_and(|h| !h.is_empty())
        );

        let complete_resp = srv
            .client
            .post(format!(
                "{}/api/v1/audits/{audit_id}/runs/codex:full/complete",
                srv.base_url
            ))
            .json(&CompleteAuditRunRequest {
                summary_md: "Found one issue".to_string(),
                findings: vec![RawFindingInput {
                    severity: ReviewFindingSeverity::High,
                    likelihood: ReviewFindingLikelihood::High,
                    category: ReviewFindingCategory::Bug,
                    file_path: "src/lib.rs".to_string(),
                    side: ReviewFindingSide::After,
                    start_line: 2,
                    end_line: 2,
                    title: "Wrong return value".to_string(),
                    body_md: "Should return 1".to_string(),
                    ..Default::default()
                }],
                ..Default::default()
            })
            .send()
            .await
            .expect("complete codex:full");
        assert_eq!(complete_resp.status(), 200);

        // Finalize audit so status moves to awaiting_triage (skip planner/agy via explicit fail).
        let _ = srv
            .client
            .post(format!(
                "{}/api/v1/audits/{audit_id}/finalize",
                srv.base_url
            ))
            .json(&FinalizeAuditRequest {
                failed_reviewers: vec![],
            })
            .send()
            .await
            .expect("finalize audit");

        let findings_resp = mcp_post(
            &srv.client,
            &srv.base_url,
            json!({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "tools/call",
                "params": {
                    "name": "get_review_findings",
                    "arguments": {
                        "review_id": created.review_id,
                        "audit_id": audit_id
                    }
                }
            }),
        )
        .await;
        assert_eq!(findings_resp["result"]["isError"], json!(false));
        let finding_id = findings_resp["result"]["structuredContent"]["findings"][0]["id"]
            .as_i64()
            .expect("finding id");

        let triage_resp = mcp_post(
            &srv.client,
            &srv.base_url,
            json!({
                "jsonrpc": "2.0",
                "id": 6,
                "method": "tools/call",
                "params": {
                    "name": "triage_review_findings",
                    "arguments": {
                        "review_id": created.review_id,
                        "audit_id": audit_id,
                        "summary_md": "Confirmed finding",
                        "decisions": [{
                            "finding_id": finding_id,
                            "triage_status": ReviewFindingTriageStatus::Confirmed,
                            "main_agent_note": "Verified at src/lib.rs:2"
                        }]
                    }
                }
            }),
        )
        .await;
        assert_eq!(triage_resp["result"]["isError"], json!(false));
        assert_eq!(
            triage_resp["result"]["structuredContent"]["audit"]["status"],
            json!("awaiting_human")
        );

        let fix_plan_resp: ReviewAuditDetailResponse = srv
            .client
            .post(format!(
                "{}/api/v1/reviews/{}/fix-plan",
                srv.base_url, created.review_id
            ))
            .json(&SubmitFixPlanRequest {
                audit_id: audit_id.clone(),
                approved_finding_ids: vec![finding_id],
                use_queued: false,
            })
            .send()
            .await
            .expect("submit fix plan")
            .json()
            .await
            .expect("parse fix plan");
        assert_eq!(fix_plan_resp.audit.status, ReviewAuditStatus::FixesApproved);
        assert_eq!(
            fix_plan_resp.findings[0].human_decision,
            ReviewFindingHumanDecision::Approved
        );

        let rev2: CreateReviewResponse = srv
            .client
            .post(format!(
                "{}/api/v1/reviews/{}/revisions",
                srv.base_url, created.review_id
            ))
            .json(&AddRevisionRequest {
                head_sha: "head333".to_string(),
                files: vec![ReviewFileInput {
                    path: "src/lib.rs".to_string(),
                    change_type: FileChangeType::Modified,
                    language: "rust".to_string(),
                    added_lines: 1,
                    deleted_lines: 1,
                    before_content: "pub fn greet() -> i32 {\n    1\n}\n".to_string(),
                    after_content: "pub fn greet() -> i32 {\n    1\n}\n".to_string(),
                    ..Default::default()
                }],
                ..Default::default()
            })
            .send()
            .await
            .expect("add rev 2")
            .json()
            .await
            .expect("parse rev 2");
        assert_eq!(rev2.revision, 2);

        let fixed_resp = mcp_post(
            &srv.client,
            &srv.base_url,
            json!({
                "jsonrpc": "2.0",
                "id": 7,
                "method": "tools/call",
                "params": {
                    "name": "mark_findings_fixed",
                    "arguments": {
                        "review_id": created.review_id,
                        "finding_ids": [finding_id],
                        "fixed_in_revision": 2
                    }
                }
            }),
        )
        .await;
        assert_eq!(fixed_resp["result"]["isError"], json!(false));
        assert_eq!(
            fixed_resp["result"]["structuredContent"]["audit"]["status"],
            json!("completed")
        );
        assert!(
            srv.launcher.cancelled_audits().contains(&audit_id),
            "expected completed audit workflow cancellation"
        );
    })
    .await;
}

#[tokio::test]
async fn workspace_events_sends_initial_snapshot_and_live_delta() {
    with_test_server(Arc::new(FakeLauncher::default()), |srv| async move {
        let (headers, mut reader, _write) = open_raw_sse(
            srv.addr,
            "/api/v1/workspace/events?reviews_limit=10&activity_limit=10",
            Some("gzip"),
        )
        .await;
        let lower = headers.to_ascii_lowercase();
        assert!(lower.starts_with("http/1.1 200 ok"), "headers:\n{headers}");
        assert!(
            !lower.contains("content-encoding: gzip"),
            "workspace SSE must not be gzipped:\n{headers}"
        );

        let snap_frame = read_sse_frame(&mut reader)
            .await
            .expect("workspace snapshot frame");
        assert_eq!(snap_frame.event, "snapshot");
        let snapshot: WorkspaceSnapshot =
            serde_json::from_str(&snap_frame.data).expect("parse WorkspaceSnapshot");
        assert_eq!(snapshot.health.database_status, "ok");
        assert!(snapshot.reviews.is_empty());

        let created: CreateReviewResponse = srv
            .client
            .post(format!("{}/api/v1/reviews", srv.base_url))
            .json(&sample_create_review_request("Workspace delta test"))
            .send()
            .await
            .expect("create review")
            .json()
            .await
            .expect("parse create review");

        let mut saw_upsert = false;
        for _ in 0..8 {
            let Some(frame) = read_sse_frame(&mut reader).await else {
                break;
            };
            if frame.event == "delta" {
                let delta: WorkspaceDelta =
                    serde_json::from_str(&frame.data).expect("parse WorkspaceDelta");
                if let WorkspaceDeltaChange::ReviewUpserted(summary) = delta.change
                    && summary.review.id == created.review_id
                {
                    saw_upsert = true;
                    break;
                }
            }
        }
        assert!(
            saw_upsert,
            "expected review_upserted delta for {}",
            created.review_id
        );
    })
    .await;
}

async fn wait_for_sse_eof(reader: &mut BufReader<tokio::net::tcp::OwnedReadHalf>, label: &str) {
    tokio::time::timeout(Duration::from_secs(2), async {
        while read_sse_frame(reader).await.is_some() {}
    })
    .await
    .unwrap_or_else(|_| panic!("{label} SSE did not reach EOF promptly on shutdown"));
}

#[tokio::test]
async fn sse_streams_close_promptly_on_shutdown_and_drop_agent_presence() {
    with_test_server(Arc::new(FakeLauncher::default()), |mut srv| async move {
        let created: CreateReviewResponse = srv
            .client
            .post(format!("{}/api/v1/reviews", srv.base_url))
            .json(&sample_create_review_request("Shutdown SSE test"))
            .send()
            .await
            .expect("create review")
            .json()
            .await
            .expect("parse create review");

        let (_ws_headers, mut ws_reader, _ws_write) =
            open_raw_sse(srv.addr, "/api/v1/workspace/events", None).await;
        let ws_snap = read_sse_frame(&mut ws_reader)
            .await
            .expect("workspace snapshot frame");
        assert_eq!(ws_snap.event, "snapshot");

        let (_agent_headers, mut agent_reader, _agent_write) = open_raw_sse(
            srv.addr,
            &format!("/api/v1/reviews/{}/events?role=agent", created.review_id),
            None,
        )
        .await;
        let init_frame = read_sse_frame(&mut agent_reader)
            .await
            .expect("agent initial state frame");
        let initial: ReviewInitialState =
            serde_json::from_str(&init_frame.data).expect("parse ReviewInitialState");
        assert_eq!(initial.agent_status, AgentStatus::Listening);
        assert!(srv.hub.is_agent_online(&created.review_id));
        assert_eq!(srv.hub.active_agent_count(), 1);

        srv.shutdown.cancel();

        // Drain any pre-shutdown buffered deltas and confirm both streams reach EOF promptly.
        wait_for_sse_eof(&mut ws_reader, "workspace").await;
        wait_for_sse_eof(&mut agent_reader, "agent").await;

        assert!(!srv.hub.is_agent_online(&created.review_id));
        assert_eq!(srv.hub.active_agent_count(), 0);

        let task = srv.server_task.take().expect("server task present");
        tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .expect("graceful HTTP shutdown timed out")
            .expect("HTTP server task panicked");
    })
    .await;
}

#[tokio::test]
async fn skills_list_forwards_language_agnostic_query_flags() {
    with_test_server(Arc::new(FakeLauncher::default()), |srv| async move {
        let rust_skill = UpsertReviewSkillRequest {
            languages: Some(vec!["rust".to_string()]),
            files: vec![ReviewSkillFilePayload {
                rel_path: "SKILL.md".to_string(),
                content: b"---\nname: rust-only\ndescription: Rust rules\n---\nBody\n".to_vec(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let agnostic_skill = UpsertReviewSkillRequest {
            languages: Some(Vec::new()),
            files: vec![ReviewSkillFilePayload {
                rel_path: "SKILL.md".to_string(),
                content: b"---\nname: global-security\ndescription: Security rules\n---\nBody\n"
                    .to_vec(),
                ..Default::default()
            }],
            ..Default::default()
        };

        for (name, body) in [
            ("rust-only", rust_skill),
            ("global-security", agnostic_skill),
        ] {
            let resp = srv
                .client
                .put(format!("{}/api/v1/skills/{name}", srv.base_url))
                .json(&body)
                .send()
                .await
                .expect("upsert skill");
            assert_eq!(resp.status(), 200);
        }

        let only_agnostic: Vec<Value> = srv
            .client
            .get(format!(
                "{}/api/v1/skills?language_agnostic_only=true",
                srv.base_url
            ))
            .send()
            .await
            .expect("list language_agnostic_only skills")
            .json()
            .await
            .expect("parse skills");
        let only_names: BTreeSet<String> = only_agnostic
            .iter()
            .map(|s| s["name"].as_str().expect("name").to_string())
            .collect();
        assert_eq!(only_names, BTreeSet::from(["global-security".to_string()]));

        let with_agnostic: Vec<Value> = srv
            .client
            .get(format!(
                "{}/api/v1/skills?languages=rust&include_agnostic=true",
                srv.base_url
            ))
            .send()
            .await
            .expect("list include_agnostic skills")
            .json()
            .await
            .expect("parse skills");
        let with_names: BTreeSet<String> = with_agnostic
            .iter()
            .map(|s| s["name"].as_str().expect("name").to_string())
            .collect();
        assert_eq!(
            with_names,
            BTreeSet::from(["global-security".to_string(), "rust-only".to_string()])
        );
    })
    .await;
}

#[tokio::test]
async fn start_audit_invalid_revision_does_not_cancel_active_audit() {
    with_test_server(Arc::new(FakeLauncher::default()), |srv| async move {
        let created: CreateReviewResponse = srv
            .client
            .post(format!("{}/api/v1/reviews", srv.base_url))
            .json(&sample_create_review_request("Invalid audit start"))
            .send()
            .await
            .expect("create review")
            .json()
            .await
            .expect("parse create review");

        let _ = mcp_post(
            &srv.client,
            &srv.base_url,
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": {
                    "name": "save_review_notes",
                    "arguments": {
                        "review_id": created.review_id,
                        "summary_md": "Ready rev 1",
                        "skip_audit": true
                    }
                }
            }),
        )
        .await;

        let active: ReviewAuditDetailResponse = srv
            .client
            .post(format!(
                "{}/api/v1/reviews/{}/audits",
                srv.base_url, created.review_id
            ))
            .json(&StartAuditRequest {
                revision: 1,
                reviewers: vec!["codex".to_string()],
                ..Default::default()
            })
            .send()
            .await
            .expect("start active audit")
            .json()
            .await
            .expect("parse active audit");
        assert_eq!(active.audit.status, ReviewAuditStatus::Queued);

        let missing_resp = srv
            .client
            .post(format!(
                "{}/api/v1/reviews/{}/audits",
                srv.base_url, created.review_id
            ))
            .json(&StartAuditRequest {
                revision: 99,
                reviewers: vec!["codex".to_string()],
                ..Default::default()
            })
            .send()
            .await
            .expect("start audit for missing revision");
        assert_eq!(missing_resp.status(), 404);

        let still_active: ReviewAuditDetailResponse = srv
            .client
            .get(format!(
                "{}/api/v1/audits/{}",
                srv.base_url, active.audit.id
            ))
            .send()
            .await
            .expect("get existing audit")
            .json()
            .await
            .expect("parse existing audit");
        assert_eq!(still_active.audit.status, ReviewAuditStatus::Queued);
        assert!(srv.launcher.cancelled_audits().is_empty());
    })
    .await;
}

async fn create_and_open_review_sse(
    srv: &TestServer,
    title: &str,
    role: &str,
) -> (String, reqwest::Response) {
    let created: CreateReviewResponse = srv
        .client
        .post(format!("{}/api/v1/reviews", srv.base_url))
        .json(&sample_create_review_request(title))
        .send()
        .await
        .expect("create review")
        .json()
        .await
        .expect("parse create review");

    // Use reqwest so HTTP/1.1 chunked transfer-encoding terminates cleanly without shutting down the server.
    let mut resp = srv
        .client
        .get(format!(
            "{}/api/v1/reviews/{}/events?role={role}",
            srv.base_url, created.review_id
        ))
        .header("Accept", "text/event-stream")
        .send()
        .await
        .expect("open review SSE stream");
    assert_eq!(resp.status(), 200);
    let first_chunk = tokio::time::timeout(Duration::from_secs(2), resp.chunk())
        .await
        .expect("timed out reading initial_state")
        .expect("read initial_state chunk")
        .expect("initial_state present");
    let first_text = String::from_utf8_lossy(&first_chunk);
    assert!(
        first_text.contains("event: initial_state"),
        "unexpected initial chunk: {first_text}"
    );
    (created.review_id, resp)
}

async fn burst_review_lag_and_wait_eof(
    hub: &EventHub,
    review_id: &str,
    mut resp: reqwest::Response,
    prefix: &str,
) {
    // Publish more events than the review broadcast channel capacity (64) without reading.
    for idx in 0..80 {
        hub.publish_review_event(ReviewEvent {
            event: "audit.updated".to_string(),
            review_id: review_id.to_string(),
            revision: 1,
            status: String::new(),
            audit_id: format!("{prefix}_{idx}"),
            audit_status: "reviewing".to_string(),
            finding_id: 0,
            agent_status: None,
            watchers: 0,
            audit_detail: None,
            review_summary: None,
        });
    }

    tokio::time::timeout(Duration::from_secs(2), async {
        while let Some(_chunk) = resp.chunk().await.expect("read SSE chunk") {}
    })
    .await
    .expect("lagged review SSE stream did not close promptly");
}

#[tokio::test]
async fn sse_review_stream_closes_when_subscriber_lags() {
    with_test_server(Arc::new(FakeLauncher::default()), |srv| async move {
        let (review_id, resp) = create_and_open_review_sse(&srv, "Lagged SSE test", "viewer").await;
        burst_review_lag_and_wait_eof(&srv.hub, &review_id, resp, "aud_lag").await;
    })
    .await;
}

#[tokio::test]
async fn sse_workspace_stream_closes_when_subscriber_lags() {
    with_test_server(Arc::new(FakeLauncher::default()), |srv| async move {
        let mut resp = srv
            .client
            .get(format!("{}/api/v1/workspace/events", srv.base_url))
            .header("Accept", "text/event-stream")
            .send()
            .await
            .expect("open workspace SSE stream");
        assert_eq!(resp.status(), 200);
        let first_chunk = tokio::time::timeout(Duration::from_secs(2), resp.chunk())
            .await
            .expect("timed out reading snapshot")
            .expect("read snapshot chunk")
            .expect("snapshot present");
        let first_text = String::from_utf8_lossy(&first_chunk);
        assert!(
            first_text.contains("event: snapshot"),
            "unexpected initial chunk: {first_text}"
        );

        // Publish more deltas than the workspace broadcast channel capacity (256) without reading.
        for idx in 0..300 {
            srv.hub
                .publish_workspace_delta(WorkspaceDeltaChange::ReviewRemovedId(format!(
                    "rev_lag_{idx}"
                )));
        }

        tokio::time::timeout(Duration::from_secs(2), async {
            while let Some(_chunk) = resp.chunk().await.expect("read workspace SSE chunk") {}
        })
        .await
        .expect("lagged workspace SSE stream did not close promptly");
    })
    .await;
}

#[tokio::test]
async fn sse_agent_review_stream_closes_on_lag_and_drops_presence() {
    with_test_server(Arc::new(FakeLauncher::default()), |srv| async move {
        let mut ws_sub = srv.hub.subscribe_workspace();
        let (review_id, resp) =
            create_and_open_review_sse(&srv, "Lagged agent SSE test", "agent").await;
        assert!(srv.hub.is_agent_online(&review_id));
        assert_eq!(srv.hub.active_agent_count(), 1);

        // Drain initial online HealthUpdated delta.
        while ws_sub.rx.try_recv().is_ok() {}

        burst_review_lag_and_wait_eof(&srv.hub, &review_id, resp, "aud_agent_lag").await;

        assert!(!srv.hub.is_agent_online(&review_id));
        assert_eq!(srv.hub.active_agent_count(), 0);
        let mut saw_offline_health = false;
        while let Ok(delta) = ws_sub.rx.try_recv() {
            if matches!(
                delta.change,
                WorkspaceDeltaChange::HealthUpdated(health) if health.active_review_agents == 0
            ) {
                saw_offline_health = true;
            }
        }
        assert!(saw_offline_health, "expected HealthUpdated with 0 agents");
    })
    .await;
}

#[tokio::test]
async fn http_finalize_audit_publishes_once_and_returns_workflow_url_on_retry() {
    with_test_server(Arc::new(FakeLauncher::default()), |srv| async move {
        let created: CreateReviewResponse = srv
            .client
            .post(format!("{}/api/v1/reviews", srv.base_url))
            .json(&sample_create_review_request("HTTP finalize retry test"))
            .send()
            .await
            .expect("create review")
            .json()
            .await
            .expect("parse create review");
        let _ = mcp_post(
            &srv.client,
            &srv.base_url,
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": {
                    "name": "save_review_notes",
                    "arguments": {
                        "review_id": created.review_id,
                        "summary_md": "Ready rev 1",
                        "skip_audit": true
                    }
                }
            }),
        )
        .await;

        let audit: ReviewAuditDetailResponse = srv
            .client
            .post(format!(
                "{}/api/v1/reviews/{}/audits",
                srv.base_url, created.review_id
            ))
            .json(&StartAuditRequest {
                revision: 1,
                reviewers: vec!["codex".to_string()],
                ..Default::default()
            })
            .send()
            .await
            .expect("start audit")
            .json()
            .await
            .expect("parse audit");

        let complete_resp = srv
            .client
            .post(format!(
                "{}/api/v1/audits/{}/runs/codex:full/complete",
                srv.base_url, audit.audit.id
            ))
            .json(&CompleteAuditRunRequest {
                session_id: "sess_http_fin".to_string(),
                summary_md: "found bug".to_string(),
                findings: vec![RawFindingInput {
                    severity: ReviewFindingSeverity::Medium,
                    likelihood: ReviewFindingLikelihood::Medium,
                    category: ReviewFindingCategory::Bug,
                    file_path: "src/lib.rs".to_string(),
                    side: ReviewFindingSide::After,
                    start_line: 2,
                    end_line: 2,
                    title: "HTTP finalize bug".to_string(),
                    body_md: "Defect".to_string(),
                    ..Default::default()
                }],
            })
            .send()
            .await
            .expect("complete codex:full");
        assert_eq!(complete_resp.status(), 200);

        let mut rev_sub = srv.hub.subscribe_review(&created.review_id, true);
        let mut ws_sub = srv.hub.subscribe_workspace();
        while rev_sub.rx.try_recv().is_ok() {}
        while ws_sub.rx.try_recv().is_ok() {}

        let first_resp = srv
            .client
            .post(format!(
                "{}/api/v1/audits/{}/finalize",
                srv.base_url, audit.audit.id
            ))
            .json(&FinalizeAuditRequest::default())
            .send()
            .await
            .expect("first finalize");
        assert_eq!(first_resp.status(), 200);
        let first: ReviewAuditDetailResponse = first_resp.json().await.expect("parse first");
        assert_eq!(first.audit.status, ReviewAuditStatus::AwaitingTriage);
        let expected_wf_url = format!(
            "https://temporal.example.test/namespaces/default/workflows/review-audit-{}/run_fake_1/history",
            audit.audit.id
        );
        assert_eq!(first.workflow_url, expected_wf_url);

        let mut rev_events = Vec::new();
        while let Ok(ev) = rev_sub.rx.try_recv() {
            if ev.event != "presence" {
                rev_events.push(ev.event);
            }
        }
        assert_eq!(
            rev_events,
            vec!["audit.updated", "agent_review.ready_for_triage"]
        );
        let mut activities = Vec::new();
        while let Ok(delta) = ws_sub.rx.try_recv() {
            if let WorkspaceDeltaChange::ActivityAppended(item) = delta.change {
                activities.push(item);
            }
        }
        assert_eq!(
            activities.len(),
            1,
            "expected 1 ActivityAppended on first finalize"
        );
        assert_eq!(activities[0].kind, WorkspaceActivityKind::Audit);
        assert_eq!(activities[0].target_id, created.review_id);
        assert_eq!(activities[0].project, "krakozhia");
        assert_eq!(activities[0].title, "HTTP finalize retry test");
        assert_eq!(activities[0].action, "awaiting_triage");
        assert_eq!(activities[0].detail, "audit rev 1 - awaiting_triage");

        let second_resp = srv
            .client
            .post(format!(
                "{}/api/v1/audits/{}/finalize",
                srv.base_url, audit.audit.id
            ))
            .json(&FinalizeAuditRequest::default())
            .send()
            .await
            .expect("retry finalize");
        assert_eq!(second_resp.status(), 200);
        let second: ReviewAuditDetailResponse = second_resp.json().await.expect("parse second");
        assert_eq!(second.audit.status, ReviewAuditStatus::AwaitingTriage);
        assert_eq!(second.workflow_url, expected_wf_url);
        assert_eq!(second.audit.updated_at, first.audit.updated_at);
        assert!(matches!(
            rev_sub.rx.try_recv(),
            Err(tokio::sync::broadcast::error::TryRecvError::Empty)
        ));
        assert!(matches!(
            ws_sub.rx.try_recv(),
            Err(tokio::sync::broadcast::error::TryRecvError::Empty)
        ));
    })
    .await;
}
