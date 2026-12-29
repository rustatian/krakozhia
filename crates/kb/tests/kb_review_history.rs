//! PostgreSQL 19 integration tests for review history sync, hybrid search, and stats MCP tools.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::Router;
use axum::http::StatusCode;
use axum::routing::post;
use chrono::{Duration, Utc};
use krakozhia_kb::embedder::GeminiEmbedder;
use krakozhia_kb::http::{AppState, build_router_with_shutdown};
use krakozhia_kb::metrics::MetricsRegistry;
use krakozhia_kb::store::test_support::TestDb;
use krakozhia_protocol::audit::{
    ReviewAudit, ReviewAuditDetailResponse, ReviewAuditMode, ReviewAuditNodeKind, ReviewAuditRun,
    ReviewAuditRunStatus, ReviewAuditStatus,
};
use krakozhia_protocol::finding::{
    FindingVerificationStatus, ReviewFinding, ReviewFindingCategory, ReviewFindingHumanDecision,
    ReviewFindingLikelihood, ReviewFindingSeverity, ReviewFindingSide,
};
use krakozhia_protocol::kb::{
    KB_EMBEDDING_DIMENSIONS, KB_EMBEDDING_MODEL, KB_REVIEW_SYNC_PATH, KbReviewDetailResponse,
    KbReviewSearchResponse, KbReviewStatsResponse, KbReviewSyncPayload, KbReviewSyncResponse,
};
use krakozhia_protocol::review::{Review, ReviewRevision, ReviewStatus};
use krakozhia_protocol::temporal::AuditManifestGate;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

struct RunningServer {
    base_url: String,
    client: reqwest::Client,
    shutdown: CancellationToken,
    handle: Option<JoinHandle<()>>,
}

impl RunningServer {
    async fn start(state: AppState) -> Self {
        let shutdown = CancellationToken::new();
        let router = build_router_with_shutdown(state, shutdown.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let token = shutdown.clone();
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router)
                .with_graceful_shutdown(token.cancelled_owned())
                .await;
        });
        Self {
            base_url: format!("http://{addr}"),
            client: reqwest::Client::new(),
            shutdown,
            handle: Some(handle),
        }
    }

    async fn call_tool(&self, id: u64, name: &str, arguments: Value) -> Value {
        let resp = self
            .client
            .post(format!("{}/mcp", self.base_url))
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .json(&json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "tools/call",
                "params": {
                    "name": name,
                    "arguments": arguments
                }
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body: Value = resp.json().await.unwrap();
        assert_eq!(body["result"]["isError"], Value::Bool(false), "{body}");
        body["result"]["structuredContent"].clone()
    }

    async fn stop(mut self) {
        self.shutdown.cancel();
        if let Some(handle) = self.handle.take() {
            let _ = handle.await;
        }
    }
}

impl Drop for RunningServer {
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

fn sample_payload(now: chrono::DateTime<Utc>) -> KbReviewSyncPayload {
    let review_id = "rev-sync-test-1".to_string();
    let audit_id = "rev-sync-test-1-a1".to_string();
    KbReviewSyncPayload {
        review: Review {
            id: review_id.clone(),
            project: "redlamp.me".to_string(),
            repo_full_name: "rustatian/redlamp.me".to_string(),
            title: "Harden sandbox JSON parser".to_string(),
            branch: "feat/sandbox-json".to_string(),
            base_ref: "origin/main".to_string(),
            base_sha: "aaa111".to_string(),
            status: ReviewStatus::Open,
            current_revision: 1,
            created_at: now,
            updated_at: now,
        },
        file_count: 3,
        added_lines: 120,
        deleted_lines: 15,
        revisions: vec![ReviewRevision {
            review_id: review_id.clone(),
            revision: 1,
            base_sha: "aaa111".to_string(),
            head_sha: "bbb222".to_string(),
            summary_md: "Initial sandbox hardening".to_string(),
            step_summary_md: String::new(),
            snapshot_key: "reviews/rev-sync-test-1/rev-1-aabbccddeeff.tar.zst".to_string(),
            file_count: 3,
            added_lines: 120,
            deleted_lines: 15,
            gate: Some(AuditManifestGate {
                non_doc_files: 3,
                changed_lines: 135,
                has_perf: true,
                total_touched_paths: 3,
                touched_paths: vec!["runner/server.py".to_string()],
                languages: vec!["python".to_string()],
                ..Default::default()
            }),
            created_at: now,
        }],
        audits: vec![ReviewAuditDetailResponse {
            audit: ReviewAudit {
                id: audit_id.clone(),
                review_id: review_id.clone(),
                revision: 1,
                mode: ReviewAuditMode::Full,
                base_revision: 0,
                status: ReviewAuditStatus::AwaitingHuman,
                summary_md: "Verified 2 real findings, dismissed 1 false positive.".to_string(),
                error_message: String::new(),
                created_at: now,
                updated_at: now,
            },
            runs: vec![ReviewAuditRun {
                id: 1,
                audit_id: audit_id.clone(),
                node_key: "correctness-security".to_string(),
                node_kind: ReviewAuditNodeKind::Specialist,
                label: "Correctness & Security".to_string(),
                model: "gemini-4-neon-high".to_string(),
                status: ReviewAuditRunStatus::Completed,
                raw_finding_count: 3,
                updated_at: now,
                ..Default::default()
            }],
            findings: vec![
                ReviewFinding {
                    id: 1,
                    audit_id: audit_id.clone(),
                    review_id: review_id.clone(),
                    revision: 1,
                    node_key: "correctness-security".to_string(),
                    found_by_nodes: vec![
                        "correctness-security".to_string(),
                        "performance-systems".to_string(),
                    ],
                    anchor_verified: Some(true),
                    duplicate_of_id: None,
                    severity: ReviewFindingSeverity::High,
                    original_severity: Some(ReviewFindingSeverity::Critical),
                    likelihood: ReviewFindingLikelihood::High,
                    category: ReviewFindingCategory::Security,
                    file_path: "runner/server.py".to_string(),
                    side: ReviewFindingSide::After,
                    start_line: 42,
                    end_line: 48,
                    code_snippet: "json.loads(raw_body)".to_string(),
                    title: "Reject lone UTF-16 surrogates in runner payload".to_string(),
                    body_md: "Strict JSON decoding must reject unpaired surrogates.".to_string(),
                    trigger_md: "Send raw JSON containing \\uD800.".to_string(),
                    suggested_fix_md: "Check UTF-8 round-trip before judging.".to_string(),
                    verification_status: FindingVerificationStatus::Verified,
                    verifier_note: "Confirmed at runner/server.py:42; callers pass raw client bytes."
                        .to_string(),
                    human_decision: ReviewFindingHumanDecision::Approved,
                    fixed_in_revision: 2,
                    created_at: now,
                    updated_at: now,
                    ..Default::default()
                },
                ReviewFinding {
                    id: 2,
                    audit_id: audit_id.clone(),
                    review_id: review_id.clone(),
                    revision: 1,
                    node_key: "tests-verification".to_string(),
                    found_by_nodes: vec!["tests-verification".to_string()],
                    anchor_verified: Some(true),
                    duplicate_of_id: None,
                    severity: ReviewFindingSeverity::Medium,
                    likelihood: ReviewFindingLikelihood::Medium,
                    category: ReviewFindingCategory::DeadTest,
                    file_path: "runner/test_server.py".to_string(),
                    side: ReviewFindingSide::After,
                    start_line: 90,
                    end_line: 105,
                    title: "Mocked body limit test never crosses 2 MiB threshold".to_string(),
                    body_md: "Fixture uses 1 KiB payload instead of exceeding MAX_BODY_BYTES."
                        .to_string(),
                    verification_status: FindingVerificationStatus::VerifierDismissed,
                    verifier_note:
                        "Dismissed: line 94 overrides MAX_BODY_BYTES to 512 bytes for the unit test."
                            .to_string(),
                    human_decision: ReviewFindingHumanDecision::Pending,
                    fixed_in_revision: 0,
                    created_at: now,
                    updated_at: now,
                    ..Default::default()
                },
                ReviewFinding {
                    id: 3,
                    audit_id,
                    review_id,
                    revision: 1,
                    node_key: "standards-simplification".to_string(),
                    found_by_nodes: vec!["standards-simplification".to_string()],
                    anchor_verified: Some(true),
                    duplicate_of_id: Some(1),
                    severity: ReviewFindingSeverity::Low,
                    likelihood: ReviewFindingLikelihood::Low,
                    category: ReviewFindingCategory::Simplification,
                    file_path: "runner/server.py".to_string(),
                    side: ReviewFindingSide::After,
                    start_line: 42,
                    end_line: 48,
                    title: "Duplicate of finding 1".to_string(),
                    body_md: "Same JSON decode path.".to_string(),
                    verification_status: FindingVerificationStatus::Verified,
                    created_at: now,
                    updated_at: now,
                    ..Default::default()
                },
            ],
        }],
    }
}

#[tokio::test]
async fn review_history_http_sync_reembed_skip_search_and_stats_mcp() {
    let embed_calls = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&embed_calls);
    let embed_route = format!("/v1beta/models/{KB_EMBEDDING_MODEL}:embedContent");
    let mock_gemini = Router::new().route(
        &embed_route,
        post(move |axum::Json(body): axum::Json<Value>| {
            let counter = Arc::clone(&counter);
            async move {
                counter.fetch_add(1, Ordering::SeqCst);
                let text = body["content"]["parts"][0]["text"]
                    .as_str()
                    .unwrap_or_default();
                let vec = if text.contains("surrogates") || text.contains("JSON") {
                    unit_embedding(10)
                } else {
                    unit_embedding(20)
                };
                axum::Json(json!({ "embedding": { "values": vec } }))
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
    let server = RunningServer::start(state).await;

    // Invalid review ID must return HTTP 400.
    let mut bad_payload = sample_payload(Utc::now());
    bad_payload.review.id = "../bad".to_string();
    let bad_resp = server
        .client
        .post(format!("{}{}", server.base_url, KB_REVIEW_SYNC_PATH))
        .json(&bad_payload)
        .send()
        .await
        .unwrap();
    assert_eq!(bad_resp.status(), StatusCode::BAD_REQUEST);

    // First sync creates project automatically and embeds 2 primary findings (skipping duplicate #3).
    let now = Utc::now();
    let mut payload = sample_payload(now);
    let sync_resp = server
        .client
        .post(format!("{}{}", server.base_url, KB_REVIEW_SYNC_PATH))
        .json(&payload)
        .send()
        .await
        .unwrap();
    assert_eq!(sync_resp.status(), StatusCode::OK);
    let sync_out: KbReviewSyncResponse = sync_resp.json().await.unwrap();
    assert_eq!(sync_out.review_id, "rev-sync-test-1");
    assert_eq!(sync_out.project_slug, "redlamp.me");
    assert_eq!(sync_out.revisions_synced, 1);
    assert_eq!(sync_out.audits_synced, 1);
    assert_eq!(sync_out.findings_synced, 3);
    assert_eq!(sync_out.embedded_findings, 2);
    assert_eq!(embed_calls.load(Ordering::SeqCst), 2);

    // Idempotent re-sync with identical finding text performs 0 new embedding calls.
    let resync_resp = server
        .client
        .post(format!("{}{}", server.base_url, KB_REVIEW_SYNC_PATH))
        .json(&payload)
        .send()
        .await
        .unwrap();
    assert_eq!(resync_resp.status(), StatusCode::OK);
    let resync_out: KbReviewSyncResponse = resync_resp.json().await.unwrap();
    assert_eq!(resync_out.embedded_findings, 0);
    assert_eq!(embed_calls.load(Ordering::SeqCst), 2);

    // Add a second finding dismissed by the human reviewer and approve the review on revision 2.
    payload.review.status = ReviewStatus::Approved;
    payload.review.current_revision = 2;
    payload.revisions.push(ReviewRevision {
        review_id: payload.review.id.clone(),
        revision: 2,
        base_sha: "aaa111".to_string(),
        head_sha: "ccc333".to_string(),
        summary_md: String::new(),
        step_summary_md: "Fixed finding #1".to_string(),
        snapshot_key: "reviews/rev-sync-test-1/rev-2-112233445566.tar.zst".to_string(),
        file_count: 1,
        added_lines: 8,
        deleted_lines: 3,
        gate: None,
        created_at: now + Duration::minutes(5),
    });
    let audit_id = payload.audits[0].audit.id.clone();
    payload.audits[0].findings.push(ReviewFinding {
        id: 4,
        audit_id,
        review_id: payload.review.id.clone(),
        revision: 1,
        node_key: "correctness-security".to_string(),
        found_by_nodes: vec!["correctness-security".to_string()],
        anchor_verified: Some(true),
        severity: ReviewFindingSeverity::High,
        likelihood: ReviewFindingLikelihood::Medium,
        category: ReviewFindingCategory::Concurrency,
        file_path: "runner/pool.py".to_string(),
        side: ReviewFindingSide::After,
        start_line: 12,
        end_line: 20,
        title: "Worker lock race on shutdown".to_string(),
        body_md: "Lock could deadlock during SIGTERM.".to_string(),
        verification_status: FindingVerificationStatus::HumanDismissed,
        verifier_note: "Possible re-entrant lock.".to_string(),
        human_decision: ReviewFindingHumanDecision::Rejected,
        fixed_in_revision: 0,
        created_at: now,
        updated_at: now + Duration::minutes(2),
        ..Default::default()
    });
    let update_resp = server
        .client
        .post(format!("{}{}", server.base_url, KB_REVIEW_SYNC_PATH))
        .json(&payload)
        .send()
        .await
        .unwrap();
    assert_eq!(update_resp.status(), StatusCode::OK);
    let update_out: KbReviewSyncResponse = update_resp.json().await.unwrap();
    assert_eq!(update_out.embedded_findings, 1);
    assert_eq!(embed_calls.load(Ordering::SeqCst), 3);

    // 1. kb_get_review returns full structured history.
    let detail_json = server
        .call_tool(
            1,
            "kb_get_review",
            json!({ "review_id": "rev-sync-test-1" }),
        )
        .await;
    let detail: KbReviewDetailResponse = serde_json::from_value(detail_json).unwrap();
    assert_eq!(detail.review.status, ReviewStatus::Approved);
    assert_eq!(detail.revisions.len(), 2);
    assert_eq!(
        detail.revisions[0].snapshot_key,
        "reviews/rev-sync-test-1/rev-1-aabbccddeeff.tar.zst"
    );
    assert_eq!(detail.revisions[0].file_count, 3);
    assert_eq!(detail.revisions[0].added_lines, 120);
    assert_eq!(detail.revisions[0].deleted_lines, 15);
    assert_eq!(
        detail.revisions[0].gate,
        Some(AuditManifestGate {
            non_doc_files: 3,
            changed_lines: 135,
            has_perf: true,
            total_touched_paths: 3,
            touched_paths: vec!["runner/server.py".to_string()],
            languages: vec!["python".to_string()],
            ..Default::default()
        })
    );
    assert_eq!(
        detail.revisions[1].snapshot_key,
        "reviews/rev-sync-test-1/rev-2-112233445566.tar.zst"
    );
    assert_eq!(detail.revisions[1].file_count, 1);
    assert_eq!(detail.revisions[1].added_lines, 8);
    assert_eq!(detail.revisions[1].deleted_lines, 3);
    assert!(detail.revisions[1].gate.is_none());
    // Mutate revision 1 on conflict (whitespace key, new counts, Some -> None gate)
    // and transition revision 2's gate from None -> Some in a follow-up sync.
    payload.revisions[0].snapshot_key =
        "  reviews/rev-sync-test-1/rev-1-updated000001.tar.zst  ".to_string();
    payload.revisions[0].file_count = 4;
    payload.revisions[0].added_lines = 130;
    payload.revisions[0].deleted_lines = 20;
    payload.revisions[0].gate = None;
    let rev2_gate = AuditManifestGate {
        non_doc_files: 1,
        changed_lines: 11,
        has_delta: true,
        total_touched_paths: 1,
        touched_paths: vec!["runner/server.py".to_string()],
        languages: vec!["python".to_string()],
        ..Default::default()
    };
    payload.revisions[1].gate = Some(rev2_gate.clone());
    let conflict_resp = server
        .client
        .post(format!("{}{}", server.base_url, KB_REVIEW_SYNC_PATH))
        .json(&payload)
        .send()
        .await
        .unwrap();
    assert_eq!(conflict_resp.status(), StatusCode::OK);

    let updated_detail_json = server
        .call_tool(
            9,
            "kb_get_review",
            json!({ "review_id": "rev-sync-test-1" }),
        )
        .await;
    let updated_detail: KbReviewDetailResponse =
        serde_json::from_value(updated_detail_json).unwrap();
    assert_eq!(
        updated_detail.revisions[0].snapshot_key,
        "reviews/rev-sync-test-1/rev-1-updated000001.tar.zst"
    );
    assert_eq!(updated_detail.revisions[0].file_count, 4);
    assert_eq!(updated_detail.revisions[0].added_lines, 130);
    assert_eq!(updated_detail.revisions[0].deleted_lines, 20);
    assert!(updated_detail.revisions[0].gate.is_none());
    assert_eq!(updated_detail.revisions[1].gate, Some(rev2_gate));

    assert_eq!(detail.audits.len(), 1);
    assert_eq!(detail.audits[0].findings.len(), 4);
    assert_eq!(
        detail.audits[0].findings[0].original_severity,
        Some(ReviewFindingSeverity::Critical)
    );
    assert_eq!(
        detail.audits[0].findings[3].verification_status,
        FindingVerificationStatus::HumanDismissed
    );

    // 2. kb_search_reviews supports hybrid query + node_key matching found_by_nodes.
    let hybrid_json = server
        .call_tool(
            2,
            "kb_search_reviews",
            json!({
                "query": "UTF-16 surrogates JSON",
                "project_slug": "redlamp.me",
                "node_key": "performance-systems"
            }),
        )
        .await;
    let hybrid: KbReviewSearchResponse = serde_json::from_value(hybrid_json).unwrap();
    assert!(hybrid.used_embeddings);
    assert_eq!(hybrid.hits.len(), 1);
    assert_eq!(hybrid.hits[0].finding_id, 1);

    // 3. kb_search_reviews supports empty-query pure SQL filtering (excludes duplicate #3).
    let filter_json = server
        .call_tool(
            3,
            "kb_search_reviews",
            json!({
                "verification_status": "human_dismissed"
            }),
        )
        .await;
    let filtered: KbReviewSearchResponse = serde_json::from_value(filter_json).unwrap();
    assert!(!filtered.used_embeddings);
    assert_eq!(filtered.hits.len(), 1);
    assert_eq!(filtered.hits[0].finding_id, 4);

    // 4. kb_review_stats computes exact rates across primary findings (#1, #2, #4; excludes dup #3).
    let stats_json = server
        .call_tool(
            4,
            "kb_review_stats",
            json!({
                "project_slug": "redlamp.me",
                "days": 30
            }),
        )
        .await;
    let stats: KbReviewStatsResponse = serde_json::from_value(stats_json).unwrap();
    assert_eq!(stats.total_reviews, 1);
    assert_eq!(stats.approved_reviews, 1);
    assert!((stats.mean_revisions_to_approval - 2.0).abs() < 1e-9);
    assert_eq!(stats.overall.total_primary_findings, 3);
    assert_eq!(stats.overall.verified_count, 1);
    assert_eq!(stats.overall.verifier_dismissed_count, 1);
    assert_eq!(stats.overall.human_dismissed_count, 1);
    assert_eq!(stats.overall.fixed_count, 1);
    // verified_denom = 1 verified + 1 human_dismissed = 2 => resolution_rate = 1/2.
    assert!((stats.overall.resolution_rate - 0.5).abs() < 1e-9);
    assert!((stats.overall.verifier_dismissal_rate - (1.0 / 3.0)).abs() < 1e-9);
    assert_eq!(stats.by_project.len(), 1);
    assert_eq!(stats.by_node.len(), 2);

    // 5. /metrics exposes kb_reviews and kb_review_findings gauges.
    let metrics_text = server
        .client
        .get(format!("{}/metrics", server.base_url))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(metrics_text.contains("krakozhia_records_total{kind=\"kb_reviews\"} 1"));
    assert!(metrics_text.contains("krakozhia_records_total{kind=\"kb_review_findings\"} 4"));

    server.stop().await;
    mock_shutdown.cancel();
    let _ = mock_handle.await;
    db.drop_schema().await;
}

#[tokio::test]
async fn review_sync_resolves_canonical_project_and_avoids_collisions() {
    use sha2::{Digest, Sha256};

    let long_repo = "very-long-organization-name/service-component-boundary-extra-repo";
    let long_hash = hex::encode(Sha256::digest(long_repo.as_bytes()));
    let long_hash8 = &long_hash[..8];
    let long_hashed_1 =
        format!("very-long-organization-name-service-component-boundary-{long_hash8}");
    let long_hashed_2 =
        format!("very-long-organization-name-service-component-boundar-{long_hash8}-2");
    assert_eq!(long_hashed_2.len(), 64);

    let db = TestDb::new().await;
    for (slug, repo) in [
        ("benchmarks", "rapira-rs/benchmarks"),
        ("flyhr-ai", ""),
        ("c", "x/c"),
        ("raw-c", "x/raw-c"),
        ("a-b-c", "a/b-c"),
        ("service-component-boundary-extra-repo", "x/r1"),
        (
            "very-long-organization-name-service-component-boundary-extra-rep",
            "x/r2",
        ),
        (long_hashed_1.as_str(), "x/r3"),
    ] {
        db.store
            .upsert_kb_project(&krakozhia_protocol::kb::UpsertKbProjectRequest {
                slug: slug.to_string(),
                name: slug.to_string(),
                parent_slug: None,
                description: String::new(),
                repo_full_name: repo.to_string(),
                metadata_json: json!({}),
            })
            .await
            .unwrap();
    }

    let state = AppState {
        store: db.store.clone(),
        metrics: Arc::new(MetricsRegistry::new()),
        embedder: Arc::new(GeminiEmbedder::new("http://127.0.0.1:9", None).unwrap()),
        version: "test".to_string(),
    };
    let server = RunningServer::start(state).await;

    let abc_hash = hex::encode(Sha256::digest(b"a-b/c"));
    let abc_hashed_slug = format!("a-b-c-{}", &abc_hash[..8]);

    let cases = [
        (
            "rev-canon-1",
            "rapira-benchmarks",
            "Rapira-RS/Benchmarks",
            "benchmarks",
        ),
        (
            "rev-canon-2",
            "wrong-folder",
            "rapira-rs/contract",
            "contract",
        ),
        (
            "rev-canon-3",
            "benchmarks",
            "roadrunner-server/benchmarks",
            "roadrunner-server-benchmarks",
        ),
        ("rev-canon-4", "general", "org/general", "org-general"),
        ("rev-canon-5", "local-sandbox", "", "local-sandbox"),
        (
            "rev-canon-6",
            "flyhr-ai",
            "rustatian/flyhr-ai",
            "rustatian-flyhr-ai",
        ),
        (
            "rev-canon-7",
            "other-bench",
            "other-org/benchmarks",
            "other-bench",
        ),
        ("rev-canon-8", "raw-c", "a-b/c", abc_hashed_slug.as_str()),
        ("rev-canon-9", "---", "", "general"),
        (
            "rev-canon-10",
            "service-component-boundary-extra-repo",
            long_repo,
            long_hashed_2.as_str(),
        ),
    ];

    for (review_id, raw_project, repo_full_name, expected_slug) in cases {
        let mut payload = sample_payload(Utc::now());
        payload.review.id = review_id.to_string();
        payload.review.project = raw_project.to_string();
        payload.review.repo_full_name = repo_full_name.to_string();
        payload.revisions[0].review_id = review_id.to_string();
        if review_id == "rev-canon-1" {
            let audit_id = format!("{review_id}-a1");
            payload.audits[0].audit.id = audit_id.clone();
            payload.audits[0].audit.review_id = review_id.to_string();
            payload.audits[0].runs.clear();
            payload.audits[0].findings.truncate(1);
            payload.audits[0].findings[0].audit_id = audit_id;
            payload.audits[0].findings[0].review_id = review_id.to_string();
        } else {
            payload.audits.clear();
        }

        let resp = server
            .client
            .post(format!("{}{}", server.base_url, KB_REVIEW_SYNC_PATH))
            .json(&payload)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "case {review_id}");
        let out: KbReviewSyncResponse = resp.json().await.unwrap();
        assert_eq!(out.project_slug, expected_slug, "case {review_id}");
    }

    let make_conc = |id: &str| {
        let mut payload = sample_payload(Utc::now());
        payload.review.id = id.to_string();
        payload.review.project = "widget".to_string();
        payload.review.repo_full_name = "concurrent-org/widget".to_string();
        payload.revisions[0].review_id = id.to_string();
        payload.audits.clear();
        payload
    };
    let conc_url = format!("{}{}", server.base_url, KB_REVIEW_SYNC_PATH);
    let (r1, r2) = tokio::join!(
        server
            .client
            .post(&conc_url)
            .json(&make_conc("rev-conc-1"))
            .send(),
        server
            .client
            .post(&conc_url)
            .json(&make_conc("rev-conc-2"))
            .send(),
    );
    let r1 = r1.unwrap();
    let r2 = r2.unwrap();
    assert_eq!(r1.status(), StatusCode::OK);
    assert_eq!(r2.status(), StatusCode::OK);
    let o1: KbReviewSyncResponse = r1.json().await.unwrap();
    let o2: KbReviewSyncResponse = r2.json().await.unwrap();
    assert_eq!(o1.project_slug, "widget");
    assert_eq!(o2.project_slug, "widget");

    let projects = db.store.list_kb_projects(None).await.unwrap();
    let flyhr = projects.iter().find(|p| p.slug == "flyhr-ai").unwrap();
    assert_eq!(flyhr.repo_full_name, "");
    let general = projects.iter().find(|p| p.slug == "general").unwrap();
    assert_eq!(general.repo_full_name, "");
    let widget_count = projects
        .iter()
        .filter(|p| {
            p.repo_full_name
                .eq_ignore_ascii_case("concurrent-org/widget")
        })
        .count();
    assert_eq!(widget_count, 1);

    let mut slugs: Vec<&str> = projects.iter().map(|p| p.slug.as_str()).collect();
    slugs.sort_unstable();
    let mut expected = vec![
        "a-b-c",
        abc_hashed_slug.as_str(),
        "benchmarks",
        "c",
        "contract",
        "flyhr-ai",
        "general",
        "local-sandbox",
        long_hashed_1.as_str(),
        long_hashed_2.as_str(),
        "org-general",
        "other-bench",
        "raw-c",
        "roadrunner-server-benchmarks",
        "rustatian-flyhr-ai",
        "service-component-boundary-extra-repo",
        "very-long-organization-name-service-component-boundary-extra-rep",
        "widget",
    ];
    expected.sort_unstable();
    assert_eq!(slugs, expected);

    let stats_json = server
        .call_tool(
            1,
            "kb_review_stats",
            json!({ "project_slug": "benchmarks" }),
        )
        .await;
    let stats: KbReviewStatsResponse = serde_json::from_value(stats_json).unwrap();
    assert_eq!(stats.total_reviews, 1);
    assert_eq!(stats.by_project[0].key, "benchmarks");

    let search_json = server
        .call_tool(
            2,
            "kb_search_reviews",
            json!({ "project_slug": "benchmarks" }),
        )
        .await;
    let search: KbReviewSearchResponse = serde_json::from_value(search_json).unwrap();
    assert_eq!(search.hits.len(), 1);
    assert_eq!(search.hits[0].review_id, "rev-canon-1");
    assert_eq!(search.hits[0].project_slug, "benchmarks");

    server.stop().await;
    db.drop_schema().await;
}
