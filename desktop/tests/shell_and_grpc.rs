use std::cell::RefCell;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext};
use gpui_component::ActiveTheme as _;
use gpui_component::Root;
use gpui_component::ThemeMode;
use krakozhia_desktop::api::{
    ConnectionConfig, ConnectionState, GrpcClient, SearchKind, SearchQuery, StreamEvent,
};
use krakozhia_desktop::pb::knowledge_service_server::{KnowledgeService, KnowledgeServiceServer};
use krakozhia_desktop::pb::ops_service_server::{OpsService, OpsServiceServer};
use krakozhia_desktop::pb::*;
use krakozhia_desktop::state::{AppRoute, DesktopSettings};
use krakozhia_desktop::theme::{ThemePreference, apply_theme, register_bundled_fonts};
use krakozhia_desktop::ui::{
    AppShell, CloseOverlay, ConfirmSelection, CycleTheme, MoveSelectionDown, OpenCommandSearch,
    ToggleRail, bind_keys,
};
use tokio::sync::watch;
use tokio_stream::Stream;
use tokio_stream::wrappers::TcpListenerStream;
use tonic::codec::CompressionEncoding;
use tonic::{Request, Response, Status};

const VALID_TOKEN: &str = "krakozhia-test-bearer-token";

#[derive(Debug, Clone, PartialEq, Eq)]
struct RecordedSearch {
    query: String,
    kind: i32,
    limit: i32,
}

#[derive(Clone)]
struct MockState {
    searches: Arc<Mutex<Vec<RecordedSearch>>>,
    watch_attempt: Arc<AtomicU32>,
    shutdown: watch::Receiver<bool>,
}

impl MockState {
    fn new(shutdown: watch::Receiver<bool>) -> Self {
        Self {
            searches: Arc::new(Mutex::new(Vec::new())),
            watch_attempt: Arc::new(AtomicU32::new(0)),
            shutdown,
        }
    }
}

fn require_bearer<T>(req: &Request<T>) -> Result<(), Status> {
    let expected = format!("Bearer {VALID_TOKEN}");
    match req
        .metadata()
        .get("authorization")
        .and_then(|v| v.to_str().ok())
    {
        Some(actual) if actual == expected => Ok(()),
        _ => Err(Status::unauthenticated("missing or invalid bearer token")),
    }
}

struct MockOpsService {
    state: MockState,
}

#[tonic::async_trait]
impl OpsService for MockOpsService {
    type WatchJobsStream = Pin<Box<dyn Stream<Item = Result<WatchJobsResponse, Status>> + Send>>;

    async fn get_meta(
        &self,
        request: Request<GetMetaRequest>,
    ) -> Result<Response<GetMetaResponse>, Status> {
        require_bearer(&request)?;
        Ok(Response::new(GetMetaResponse {
            version: "0.9.0-test".to_string(),
            public_url: "https://kb.lab.rustatian.me".to_string(),
            temporal_ui_url: "https://temporal.lab.rustatian.me".to_string(),
            inference_enabled: true,
            github_sync_enabled: true,
            temporal_enabled: true,
            branch_sync_enabled: true,
            database_status: "ok".to_string(),
            inference_status: "ok".to_string(),
            stats: Some(StoreStats {
                documents: 14,
                chunks: 92,
                notes: 7,
                benchmarks: 4,
                github_repos: 2,
                github_items: 11,
                learnings: 25,
                candidate_learnings: 3,
                resources: 9,
                reviews: 3,
                jobs_by_status: HashMap::new(),
            }),
        }))
    }

    async fn get_prompts(
        &self,
        _request: Request<GetPromptsRequest>,
    ) -> Result<Response<GetPromptsResponse>, Status> {
        Err(Status::unimplemented("not used in Phase 3 mock"))
    }

    async fn list_jobs(
        &self,
        _request: Request<ListJobsRequest>,
    ) -> Result<Response<ListJobsResponse>, Status> {
        Err(Status::unimplemented("not used in Phase 3 mock"))
    }

    async fn watch_jobs(
        &self,
        request: Request<WatchJobsRequest>,
    ) -> Result<Response<Self::WatchJobsStream>, Status> {
        require_bearer(&request)?;
        let attempt = self.state.watch_attempt.fetch_add(1, Ordering::SeqCst);
        let mut shutdown = self.state.shutdown.clone();
        let (tx, rx) = tokio::sync::mpsc::channel(4);

        tokio::spawn(async move {
            if attempt == 0 {
                let mut counts = HashMap::new();
                counts.insert("pending".to_string(), 2);
                counts.insert("running".to_string(), 1);
                let _ = tx
                    .send(Ok(WatchJobsResponse {
                        jobs: Vec::new(),
                        counts_by_status: counts,
                        sampled_at: None,
                    }))
                    .await;
                let _ = tx
                    .send(Err(Status::unavailable("simulated stream drop")))
                    .await;
            } else {
                let mut counts = HashMap::new();
                counts.insert("done".to_string(), 3);
                let _ = tx
                    .send(Ok(WatchJobsResponse {
                        jobs: Vec::new(),
                        counts_by_status: counts,
                        sampled_at: None,
                    }))
                    .await;
                // Keep sender alive until client drops stream or server shuts down.
                tokio::select! {
                    _ = tx.closed() => {}
                    _ = shutdown.wait_for(|&stopped| stopped) => {}
                }
            }
        });

        Ok(Response::new(Box::pin(
            tokio_stream::wrappers::ReceiverStream::new(rx),
        )))
    }
}

struct MockKnowledgeService {
    state: MockState,
}

#[tonic::async_trait]
impl KnowledgeService for MockKnowledgeService {
    async fn search(
        &self,
        request: Request<SearchRequest>,
    ) -> Result<Response<SearchResponse>, Status> {
        require_bearer(&request)?;
        let req = request.into_inner();
        {
            let mut guard = self.state.searches.lock().expect("lock mock searches");
            guard.push(RecordedSearch {
                query: req.query.clone(),
                kind: req.kind,
                limit: req.limit,
            });
        }

        let hits = vec![
            SearchHit {
                kind: "doc".to_string(),
                id: "krakozhia/gpui-grpc-rewrite-plan#0".to_string(),
                document_id: "krakozhia/gpui-grpc-rewrite-plan".to_string(),
                project: "krakozhia".to_string(),
                r#type: "plan".to_string(),
                state: String::new(),
                title: "GPUI Desktop Client Plan".to_string(),
                heading_path: "1. Context".to_string(),
                description: "Migration plan".to_string(),
                snippet: format!("Matched {}", req.query),
                url: String::new(),
                superseded_by: String::new(),
                related: Vec::new(),
                updated_at: None,
                distance: Some(0.12),
                text_score: Some(0.95),
                rerank_score: Some(0.98),
                score: 0.98,
            },
            SearchHit {
                kind: "doc".to_string(),
                id: "krakozhia/architecture#0".to_string(),
                document_id: "krakozhia/architecture".to_string(),
                project: "krakozhia".to_string(),
                r#type: "spec".to_string(),
                state: String::new(),
                title: "Krakozhia Architecture".to_string(),
                heading_path: "gRPC Surface".to_string(),
                description: "Server architecture".to_string(),
                snippet: "Native gRPC over port 9090".to_string(),
                url: String::new(),
                superseded_by: String::new(),
                related: Vec::new(),
                updated_at: None,
                distance: Some(0.18),
                text_score: Some(0.89),
                rerank_score: Some(0.91),
                score: 0.91,
            },
        ];

        Ok(Response::new(SearchResponse {
            hits,
            embed_ms: 8.5,
            query_ms: 4.2,
            rerank_ms: 11.1,
            degraded: false,
        }))
    }

    async fn find_related(
        &self,
        _request: Request<FindRelatedRequest>,
    ) -> Result<Response<FindRelatedResponse>, Status> {
        Err(Status::unimplemented("not used in Phase 3 mock"))
    }

    async fn list_links(
        &self,
        _request: Request<ListLinksRequest>,
    ) -> Result<Response<ListLinksResponse>, Status> {
        Err(Status::unimplemented("not used in Phase 3 mock"))
    }

    async fn list_projects(
        &self,
        _request: Request<ListProjectsRequest>,
    ) -> Result<Response<ListProjectsResponse>, Status> {
        Err(Status::unimplemented("not used in Phase 3 mock"))
    }

    async fn get_project_detail(
        &self,
        _request: Request<GetProjectDetailRequest>,
    ) -> Result<Response<GetProjectDetailResponse>, Status> {
        Err(Status::unimplemented("not used in Phase 3 mock"))
    }

    async fn save_document(
        &self,
        _request: Request<SaveDocumentRequest>,
    ) -> Result<Response<SaveDocumentResponse>, Status> {
        Err(Status::unimplemented("not used in Phase 3 mock"))
    }

    async fn list_documents(
        &self,
        _request: Request<ListDocumentsRequest>,
    ) -> Result<Response<ListDocumentsResponse>, Status> {
        Err(Status::unimplemented("not used in Phase 3 mock"))
    }

    async fn get_document(
        &self,
        _request: Request<GetDocumentRequest>,
    ) -> Result<Response<GetDocumentResponse>, Status> {
        Err(Status::unimplemented("not used in Phase 3 mock"))
    }

    async fn delete_document(
        &self,
        _request: Request<DeleteDocumentRequest>,
    ) -> Result<Response<DeleteDocumentResponse>, Status> {
        Err(Status::unimplemented("not used in Phase 3 mock"))
    }

    async fn list_notes(
        &self,
        _request: Request<ListNotesRequest>,
    ) -> Result<Response<ListNotesResponse>, Status> {
        Err(Status::unimplemented("not used in Phase 3 mock"))
    }

    async fn list_note_hashes(
        &self,
        _request: Request<ListNoteHashesRequest>,
    ) -> Result<Response<ListNoteHashesResponse>, Status> {
        Err(Status::unimplemented("not used in Phase 3 mock"))
    }

    async fn get_note(
        &self,
        _request: Request<GetNoteRequest>,
    ) -> Result<Response<GetNoteResponse>, Status> {
        Err(Status::unimplemented("not used in Phase 3 mock"))
    }

    async fn save_note(
        &self,
        _request: Request<SaveNoteRequest>,
    ) -> Result<Response<SaveNoteResponse>, Status> {
        Err(Status::unimplemented("not used in Phase 3 mock"))
    }

    async fn sync_notes(
        &self,
        _request: Request<SyncNotesRequest>,
    ) -> Result<Response<SyncNotesResponse>, Status> {
        Err(Status::unimplemented("not used in Phase 3 mock"))
    }

    async fn list_chat_hashes(
        &self,
        _request: Request<ListChatHashesRequest>,
    ) -> Result<Response<ListChatHashesResponse>, Status> {
        Err(Status::unimplemented("not used in Phase 3 mock"))
    }

    async fn ingest_chats(
        &self,
        _request: Request<IngestChatsRequest>,
    ) -> Result<Response<IngestChatsResponse>, Status> {
        Err(Status::unimplemented("not used in Phase 3 mock"))
    }

    async fn sync_git_hub(
        &self,
        _request: Request<SyncGitHubRequest>,
    ) -> Result<Response<SyncGitHubResponse>, Status> {
        Err(Status::unimplemented("not used in Phase 3 mock"))
    }

    async fn record_benchmark(
        &self,
        _request: Request<RecordBenchmarkRequest>,
    ) -> Result<Response<RecordBenchmarkResponse>, Status> {
        Err(Status::unimplemented("not used in Phase 3 mock"))
    }

    async fn query_benchmarks(
        &self,
        _request: Request<QueryBenchmarksRequest>,
    ) -> Result<Response<QueryBenchmarksResponse>, Status> {
        Err(Status::unimplemented("not used in Phase 3 mock"))
    }

    async fn compare_benchmarks(
        &self,
        _request: Request<CompareBenchmarksRequest>,
    ) -> Result<Response<CompareBenchmarksResponse>, Status> {
        Err(Status::unimplemented("not used in Phase 3 mock"))
    }

    async fn get_global_instructions(
        &self,
        _request: Request<GetGlobalInstructionsRequest>,
    ) -> Result<Response<GetGlobalInstructionsResponse>, Status> {
        Err(Status::unimplemented("not used in Phase 3 mock"))
    }

    async fn save_global_instructions(
        &self,
        _request: Request<SaveGlobalInstructionsRequest>,
    ) -> Result<Response<SaveGlobalInstructionsResponse>, Status> {
        Err(Status::unimplemented("not used in Phase 3 mock"))
    }

    async fn list_learnings(
        &self,
        _request: Request<ListLearningsRequest>,
    ) -> Result<Response<ListLearningsResponse>, Status> {
        Err(Status::unimplemented("not used in Phase 3 mock"))
    }

    async fn save_learning(
        &self,
        _request: Request<SaveLearningRequest>,
    ) -> Result<Response<SaveLearningResponse>, Status> {
        Err(Status::unimplemented("not used in Phase 3 mock"))
    }

    async fn update_learning_status(
        &self,
        _request: Request<UpdateLearningStatusRequest>,
    ) -> Result<Response<UpdateLearningStatusResponse>, Status> {
        Err(Status::unimplemented("not used in Phase 3 mock"))
    }

    async fn update_learning_project(
        &self,
        _request: Request<UpdateLearningProjectRequest>,
    ) -> Result<Response<UpdateLearningProjectResponse>, Status> {
        Err(Status::unimplemented("not used in Phase 3 mock"))
    }

    async fn update_learning_languages(
        &self,
        _request: Request<UpdateLearningLanguagesRequest>,
    ) -> Result<Response<UpdateLearningLanguagesResponse>, Status> {
        Err(Status::unimplemented("not used in Phase 3 mock"))
    }

    async fn update_learning_scope(
        &self,
        _request: Request<UpdateLearningScopeRequest>,
    ) -> Result<Response<UpdateLearningScopeResponse>, Status> {
        Err(Status::unimplemented("not used in Phase 3 mock"))
    }

    async fn merge_learnings(
        &self,
        _request: Request<MergeLearningsRequest>,
    ) -> Result<Response<MergeLearningsResponse>, Status> {
        Err(Status::unimplemented("not used in Phase 3 mock"))
    }

    async fn draft_learning_merge(
        &self,
        _request: Request<DraftLearningMergeRequest>,
    ) -> Result<Response<DraftLearningMergeResponse>, Status> {
        Err(Status::unimplemented("not used in Phase 3 mock"))
    }

    async fn apply_learning_merge(
        &self,
        _request: Request<ApplyLearningMergeRequest>,
    ) -> Result<Response<ApplyLearningMergeResponse>, Status> {
        Err(Status::unimplemented("not used in Phase 3 mock"))
    }

    async fn delete_learning(
        &self,
        _request: Request<DeleteLearningRequest>,
    ) -> Result<Response<DeleteLearningResponse>, Status> {
        Err(Status::unimplemented("not used in Phase 3 mock"))
    }

    async fn list_resources(
        &self,
        _request: Request<ListResourcesRequest>,
    ) -> Result<Response<ListResourcesResponse>, Status> {
        Err(Status::unimplemented("not used in Phase 3 mock"))
    }

    async fn get_resource(
        &self,
        _request: Request<GetResourceRequest>,
    ) -> Result<Response<GetResourceResponse>, Status> {
        Err(Status::unimplemented("not used in Phase 3 mock"))
    }

    async fn save_resource(
        &self,
        _request: Request<SaveResourceRequest>,
    ) -> Result<Response<SaveResourceResponse>, Status> {
        Err(Status::unimplemented("not used in Phase 3 mock"))
    }

    async fn delete_resource(
        &self,
        _request: Request<DeleteResourceRequest>,
    ) -> Result<Response<DeleteResourceResponse>, Status> {
        Err(Status::unimplemented("not used in Phase 3 mock"))
    }

    async fn list_project_aliases(
        &self,
        _request: Request<ListProjectAliasesRequest>,
    ) -> Result<Response<ListProjectAliasesResponse>, Status> {
        Err(Status::unimplemented("not used in Phase 3 mock"))
    }

    async fn set_project_alias(
        &self,
        _request: Request<SetProjectAliasRequest>,
    ) -> Result<Response<SetProjectAliasResponse>, Status> {
        Err(Status::unimplemented("not used in Phase 3 mock"))
    }

    async fn delete_project_alias(
        &self,
        _request: Request<DeleteProjectAliasRequest>,
    ) -> Result<Response<DeleteProjectAliasResponse>, Status> {
        Err(Status::unimplemented("not used in Phase 3 mock"))
    }

    async fn merge_project(
        &self,
        _request: Request<MergeProjectRequest>,
    ) -> Result<Response<MergeProjectResponse>, Status> {
        Err(Status::unimplemented("not used in Phase 3 mock"))
    }

    async fn reembed(
        &self,
        _request: Request<ReembedRequest>,
    ) -> Result<Response<ReembedResponse>, Status> {
        Err(Status::unimplemented("not used in Phase 3 mock"))
    }
}

struct MockGrpcServer {
    grpc_url: String,
    state: MockState,
    shutdown_tx: watch::Sender<bool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl MockGrpcServer {
    fn start() -> Self {
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let state = MockState::new(shutdown_rx.clone());
        let state_for_server = state.clone();
        let (addr_tx, addr_rx) = std::sync::mpsc::channel::<SocketAddr>();

        let thread = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(1)
                .enable_all()
                .build()
                .expect("build mock server runtime");
            rt.block_on(async move {
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                    .await
                    .expect("bind loopback port");
                let addr = listener.local_addr().expect("mock server local_addr");
                addr_tx.send(addr).expect("send mock server addr");

                let ops_svc = OpsServiceServer::new(MockOpsService {
                    state: state_for_server.clone(),
                })
                .accept_compressed(CompressionEncoding::Gzip)
                .send_compressed(CompressionEncoding::Gzip);

                let kb_svc = KnowledgeServiceServer::new(MockKnowledgeService {
                    state: state_for_server,
                })
                .accept_compressed(CompressionEncoding::Gzip)
                .send_compressed(CompressionEncoding::Gzip);

                let mut server_shutdown = shutdown_rx;
                tonic::transport::Server::builder()
                    .add_service(ops_svc)
                    .add_service(kb_svc)
                    .serve_with_incoming_shutdown(TcpListenerStream::new(listener), async move {
                        let _ = server_shutdown.wait_for(|&stopped| stopped).await;
                    })
                    .await
                    .expect("serve mock grpc");
            });
        });

        let addr = addr_rx.recv().expect("receive mock server address");
        Self {
            grpc_url: format!("http://{addr}"),
            state,
            shutdown_tx,
            thread: Some(thread),
        }
    }

    fn recorded_searches(&self) -> Vec<RecordedSearch> {
        self.state
            .searches
            .lock()
            .expect("lock mock searches")
            .clone()
    }
}

impl Drop for MockGrpcServer {
    fn drop(&mut self) {
        let _ = self.shutdown_tx.send(true);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

fn draw_frames(cx: &mut VisualTestContext, count: usize) {
    for _ in 0..count {
        cx.run_until_parked();
        cx.update(|window, cx| {
            _ = window.draw(cx);
        });
    }
}

fn pump_until(cx: &VisualTestContext, description: &str, mut cond: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        cx.run_until_parked();
        if cond() {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for: {description}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn open_test_shell(
    cx: &mut TestAppContext,
    settings: DesktopSettings,
    settings_path: std::path::PathBuf,
    url_rx: Option<async_channel::Receiver<String>>,
) -> (Entity<AppShell>, &mut VisualTestContext) {
    let theme_pref = settings.theme;
    cx.update(|cx| {
        register_bundled_fonts(cx).expect("register OpenMono fonts");
        gpui_component::init(cx);
        bind_keys(cx);
        apply_theme(theme_pref, None, cx).expect("apply Gruvbox theme");
        cx.set_global(GrpcClient::new().expect("create GrpcClient global"));
    });

    let captured: Rc<RefCell<Option<Entity<AppShell>>>> = Rc::new(RefCell::new(None));
    let captured_ref = Rc::clone(&captured);
    let (_root, visual_cx) = cx.add_window_view(move |window, cx| {
        let shell = cx.new(|cx| AppShell::new(settings, settings_path, url_rx, window, cx));
        *captured_ref.borrow_mut() = Some(shell.clone());
        Root::new(shell, window, cx)
    });
    let shell = captured
        .borrow_mut()
        .take()
        .expect("captured AppShell handle");
    draw_frames(visual_cx, 2);
    (shell, visual_cx)
}

#[gpui::test]
async fn grpc_client_auth_rejection_and_search_success(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let server = MockGrpcServer::start();
    let client = GrpcClient::new().expect("create GrpcClient");

    let bad_cfg = ConnectionConfig {
        grpc_url: server.grpc_url.clone(),
        token: "wrong-token".to_string(),
    };
    let bad_debug = format!("{bad_cfg:?}");
    assert!(bad_debug.contains("[REDACTED]"));
    assert!(!bad_debug.contains("wrong-token"));

    let bad_rx = client.validate_connection(bad_cfg.clone());
    let bad_err = cx
        .spawn(async move |_| bad_rx.recv().await.expect("receive auth rejection"))
        .await
        .expect_err("wrong bearer token must fail");
    assert!(bad_err.is_unauthenticated());

    client
        .configure(&bad_cfg)
        .expect("configure wrong bearer client");
    let bad_sub = client.watch_jobs_with_backoff(1, Duration::from_millis(20));
    let bad_watch_rx = bad_sub.receiver.clone();
    let first_watch_event = cx
        .spawn(async move |_| {
            let first = bad_watch_rx
                .recv()
                .await
                .expect("receive terminal auth WatchJobs failure");
            assert!(bad_watch_rx.recv().await.is_err());
            first
        })
        .await;
    assert!(matches!(first_watch_event, StreamEvent::Failed(_)));
    drop(bad_sub);

    client
        .configure(&ConnectionConfig {
            grpc_url: server.grpc_url.clone(),
            token: VALID_TOKEN.to_string(),
        })
        .expect("configure valid client");

    let meta_rx = client.get_meta();
    let meta = cx
        .spawn(async move |_| meta_rx.recv().await.expect("receive GetMeta"))
        .await
        .expect("GetMeta succeeds with valid Bearer token");
    assert_eq!(meta.version, "0.9.0-test");
    assert_eq!(meta.stats.documents, 14);
    assert_eq!(meta.stats.reviews, 3);

    let search_rx = client.search(SearchQuery {
        query: "gpui".to_string(),
        kind: SearchKind::Doc,
        limit: 10,
    });
    let search_res = cx
        .spawn(async move |_| search_rx.recv().await.expect("receive Search"))
        .await
        .expect("Search succeeds over gzip");
    assert_eq!(search_res.hits.len(), 2);
    assert_eq!(
        search_res.hits[0].document_id,
        "krakozhia/gpui-grpc-rewrite-plan"
    );
}

#[gpui::test]
async fn grpc_client_watch_jobs_reconnects_after_drop(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let server = MockGrpcServer::start();
    let client = GrpcClient::new().expect("create GrpcClient");
    client
        .configure(&ConnectionConfig {
            grpc_url: server.grpc_url.clone(),
            token: VALID_TOKEN.to_string(),
        })
        .expect("configure GrpcClient");

    let sub = client.watch_jobs_with_backoff(1, Duration::from_millis(20));
    let rx = sub.receiver.clone();

    let events = cx
        .spawn(async move |_| {
            let mut out = Vec::new();
            for _ in 0..5 {
                out.push(rx.recv().await.expect("receive WatchJobs event"));
            }
            out
        })
        .await;

    assert_eq!(events[0], StreamEvent::Connected);
    match &events[1] {
        StreamEvent::Item(snap) => {
            assert_eq!(snap.pending, 2);
            assert_eq!(snap.running, 1);
        }
        other => panic!("expected first job snapshot, got {other:?}"),
    }
    match &events[2] {
        StreamEvent::Reconnecting { attempt, .. } => assert_eq!(*attempt, 1),
        other => panic!("expected Reconnecting event, got {other:?}"),
    }
    assert_eq!(events[3], StreamEvent::Connected);
    match &events[4] {
        StreamEvent::Item(snap) => assert_eq!(snap.done, 3),
        other => panic!("expected recovered job snapshot, got {other:?}"),
    }

    drop(sub);
}

#[gpui::test]
fn shell_boot_theme_rail_and_deep_links(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().expect("create tempdir");
    let settings_path = dir.path().join("settings.json");
    let (url_tx, url_rx) = async_channel::unbounded();

    let (shell, visual_cx) = open_test_shell(
        cx,
        DesktopSettings::default(),
        settings_path.clone(),
        Some(url_rx),
    );

    // Unconfigured startup lands on Settings when Keychain has no token.
    visual_cx.read_entity(&shell, |this, cx| {
        assert_eq!(this.route(), &AppRoute::Settings);
        assert_eq!(cx.theme().mode, ThemeMode::Dark);
        assert!(!this.settings().rail_collapsed);
    });

    // CycleTheme switches Dark -> Light and persists to settings.json.
    visual_cx.dispatch_action(CycleTheme);
    draw_frames(visual_cx, 2);
    visual_cx.read_entity(&shell, |this, cx| {
        assert_eq!(this.settings().theme, ThemePreference::Light);
        assert_eq!(cx.theme().mode, ThemeMode::Light);
    });
    let persisted = DesktopSettings::load_from(&settings_path).expect("reload settings.json");
    assert_eq!(persisted.theme, ThemePreference::Light);

    // ToggleRail collapses the sidebar and persists state.
    visual_cx.dispatch_action(ToggleRail);
    draw_frames(visual_cx, 2);
    visual_cx.read_entity(&shell, |this, _| {
        assert!(this.settings().rail_collapsed);
    });
    let persisted = DesktopSettings::load_from(&settings_path).expect("reload settings.json");
    assert!(persisted.rail_collapsed);

    // Incoming krakozhia:// deep links update active AppRoute cleanly.
    url_tx
        .send_blocking("krakozhia://reviews/rev_42".to_string())
        .expect("send review deep link");
    pump_until(visual_cx, "review deep link route", || {
        visual_cx.read_entity(&shell, |this, _| {
            this.route()
                == &AppRoute::ReviewDetail {
                    id: "rev_42".to_string(),
                }
        })
    });

    url_tx
        .send_blocking("krakozhia://tutorials/tut_7".to_string())
        .expect("send tutorial deep link");
    pump_until(visual_cx, "tutorial deep link route", || {
        visual_cx.read_entity(&shell, |this, _| {
            this.route()
                == &AppRoute::TutorialDetail {
                    id: "tut_7".to_string(),
                }
        })
    });
}

#[gpui::test]
fn command_search_debounce_tabs_navigation_and_escape(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let server = MockGrpcServer::start();
    let dir = tempfile::tempdir().expect("create tempdir");
    let settings_path = dir.path().join("settings.json");

    let (shell, visual_cx) = open_test_shell(cx, DesktopSettings::default(), settings_path, None);

    let cfg = ConnectionConfig {
        grpc_url: server.grpc_url.clone(),
        token: VALID_TOKEN.to_string(),
    };
    visual_cx.update_entity(&shell, |this, cx| {
        this.connect_with_config(&cfg, cx);
    });
    pump_until(visual_cx, "shell connected", || {
        visual_cx.read_entity(&shell, |this, _| {
            matches!(this.connection_state(), ConnectionState::Connected(_))
        })
    });

    // Open Cmd+K Command Search.
    visual_cx.dispatch_action(OpenCommandSearch);
    draw_frames(visual_cx, 2);
    let search = visual_cx.read_entity(&shell, |this, _| {
        assert!(this.is_search_open());
        this.command_search().clone()
    });

    // Rapid edits coalesce within 180ms debounce into a single RPC.
    visual_cx.update(|window, cx| {
        search.update(cx, |s, cx| s.set_query("gpu", window, cx));
        search.update(cx, |s, cx| s.set_query("gpui", window, cx));
    });
    visual_cx.run_until_parked();
    assert_eq!(server.recorded_searches().len(), 0);

    visual_cx
        .executor()
        .advance_clock(Duration::from_millis(180));
    pump_until(visual_cx, "debounced search RPC", || {
        server.recorded_searches().len() == 1
    });
    assert_eq!(
        server.recorded_searches()[0],
        RecordedSearch {
            query: "gpui".to_string(),
            kind: RecordKind::Unspecified as i32,
            limit: 25,
        }
    );

    // Switching kind tab executes an immediate search with RecordKind::Doc.
    visual_cx.update_entity(&search, |s, cx| {
        s.set_kind(SearchKind::Doc, cx);
    });
    pump_until(visual_cx, "filtered search RPC", || {
        server.recorded_searches().len() == 2
            && visual_cx.read_entity(&search, |s, _| s.result().hits.len() == 2)
    });
    assert_eq!(
        server.recorded_searches()[1],
        RecordedSearch {
            query: "gpui".to_string(),
            kind: RecordKind::Doc as i32,
            limit: 25,
        }
    );

    // Keyboard navigation + Enter opens the 2nd hit and closes the modal.
    visual_cx.dispatch_action(MoveSelectionDown);
    draw_frames(visual_cx, 1);
    visual_cx.read_entity(&search, |s, _| {
        assert_eq!(s.selected_index(), 1);
    });

    visual_cx.dispatch_action(ConfirmSelection);
    draw_frames(visual_cx, 2);
    visual_cx.read_entity(&shell, |this, _| {
        assert!(!this.is_search_open());
        assert_eq!(
            this.route(),
            &AppRoute::Document {
                id: "krakozhia/architecture".to_string(),
            }
        );
    });

    // Opening again and pressing Escape closes the modal cleanly.
    visual_cx.dispatch_action(OpenCommandSearch);
    draw_frames(visual_cx, 1);
    visual_cx.read_entity(&shell, |this, _| assert!(this.is_search_open()));
    visual_cx.dispatch_action(CloseOverlay);
    draw_frames(visual_cx, 1);
    visual_cx.read_entity(&shell, |this, _| assert!(!this.is_search_open()));
}

#[gpui::test]
fn settings_view_cli_import_and_test_save_against_mock(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let server = MockGrpcServer::start();
    let dir = tempfile::tempdir().expect("create tempdir");
    let settings_path = dir.path().join("settings.json");
    let cli_config_path = dir.path().join("cli-config.json");
    std::fs::write(
        &cli_config_path,
        format!(
            r#"{{"url":"https://kb.lab.rustatian.me","grpc_url":"{}","token":"{VALID_TOKEN}"}}"#,
            server.grpc_url
        ),
    )
    .expect("write temp CLI config");

    let (shell, visual_cx) =
        open_test_shell(cx, DesktopSettings::default(), settings_path.clone(), None);
    let settings_view = visual_cx.read_entity(&shell, |this, _| this.settings_view().clone());

    visual_cx.update(|window, cx| {
        settings_view.update(cx, |sv, cx| {
            sv.import_from_cli_paths(&[cli_config_path], window, cx);
        });
    });
    draw_frames(visual_cx, 1);

    visual_cx.read_entity(&settings_view, |sv, cx| {
        assert_eq!(sv.grpc_url_value(cx), server.grpc_url);
        assert_eq!(sv.token_len(cx), VALID_TOKEN.len());
    });

    visual_cx.update(|window, cx| {
        settings_view.update(cx, |sv, cx| {
            sv.test_and_save(window, cx);
        });
    });

    pump_until(visual_cx, "Test & Save updates ConnectionState", || {
        visual_cx.read_entity(&shell, |this, _| {
            matches!(this.connection_state(), ConnectionState::Connected(_))
        })
    });

    visual_cx.read_entity(&shell, |this, _| {
        assert_eq!(this.settings().grpc_url, server.grpc_url);
        match this.connection_state() {
            ConnectionState::Connected(meta) => assert_eq!(meta.version, "0.9.0-test"),
            other => panic!("expected Connected, got {other:?}"),
        }
    });

    let saved_json = std::fs::read_to_string(&settings_path).expect("read settings.json");
    assert!(saved_json.contains(&server.grpc_url));
    assert!(!saved_json.contains(VALID_TOKEN));
}
