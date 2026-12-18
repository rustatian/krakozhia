use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use tokio::sync::{Notify, watch};
use tokio_stream::wrappers::TcpListenerStream;
use tonic::codec::CompressionEncoding;
use tonic::codegen::BoxStream;
use tonic::{Request, Response, Status};

use crate::pb::knowledge_service_server::{KnowledgeService, KnowledgeServiceServer};
use crate::pb::ops_service_server::{OpsService, OpsServiceServer};
use crate::pb::{
    GetMetaRequest, GetMetaResponse, RecordKind, SearchHit, SearchRequest, SearchResponse,
    StoreStats, WatchJobsRequest, WatchJobsResponse,
};

pub(crate) const TEST_BEARER_TOKEN: &str = "krakozhia-test-bearer-token";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RecordedSearch {
    pub query: String,
    pub kind: i32,
    pub limit: i32,
}

pub(crate) enum MockGetMetaMode {
    Normal(Option<StoreStats>),
    FailFirstNThenOk {
        remaining_failures: AtomicU32,
        stats: Option<StoreStats>,
    },
    HoldUntilNotified {
        entered: Arc<Notify>,
        release: Arc<Notify>,
        stats: Option<StoreStats>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MockWatchJobsMode {
    ItemThenDropThenRecover,
    ImmediateCloseTwiceThenItem,
    HealthyResetSequence { hold: std::time::Duration },
}

#[derive(Default)]
pub(crate) struct MockSearchMode {
    pub server_tag: String,
    pub hold_until_drop: Option<Arc<AtomicBool>>,
    pub entered_tx: Option<async_channel::Sender<()>>,
}

pub(crate) struct MockServerConfig {
    pub version: String,
    pub get_meta: MockGetMetaMode,
    pub watch_jobs: MockWatchJobsMode,
    pub search: MockSearchMode,
}

impl Default for MockServerConfig {
    fn default() -> Self {
        Self {
            version: "0.9.0-test".to_string(),
            get_meta: MockGetMetaMode::Normal(Some(default_store_stats())),
            watch_jobs: MockWatchJobsMode::ItemThenDropThenRecover,
            search: MockSearchMode::default(),
        }
    }
}

pub(crate) fn default_store_stats() -> StoreStats {
    StoreStats {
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
    }
}

struct MockState {
    config: MockServerConfig,
    searches: Mutex<Vec<RecordedSearch>>,
    watch_attempt: AtomicU32,
    shutdown: watch::Receiver<bool>,
}

fn require_bearer<T>(req: &Request<T>) -> Result<(), Status> {
    let expected = format!("Bearer {TEST_BEARER_TOKEN}");
    match req
        .metadata()
        .get("authorization")
        .and_then(|v| v.to_str().ok())
    {
        Some(actual) if actual == expected => Ok(()),
        _ => Err(Status::unauthenticated("missing or invalid bearer token")),
    }
}

fn meta_response(version: &str, stats: Option<StoreStats>) -> GetMetaResponse {
    GetMetaResponse {
        version: version.to_string(),
        public_url: "https://kb.lab.rustatian.me".to_string(),
        temporal_ui_url: "https://temporal.lab.rustatian.me".to_string(),
        inference_enabled: true,
        github_sync_enabled: true,
        temporal_enabled: true,
        branch_sync_enabled: true,
        database_status: "ok".to_string(),
        inference_status: "ok".to_string(),
        stats,
    }
}

struct MockOpsService {
    state: Arc<MockState>,
}

#[tonic::async_trait]
impl OpsService for MockOpsService {
    async fn get_meta(
        &self,
        request: Request<GetMetaRequest>,
    ) -> Result<Response<GetMetaResponse>, Status> {
        require_bearer(&request)?;
        match &self.state.config.get_meta {
            MockGetMetaMode::Normal(stats) => Ok(Response::new(meta_response(
                &self.state.config.version,
                stats.clone(),
            ))),
            MockGetMetaMode::FailFirstNThenOk {
                remaining_failures,
                stats,
            } => {
                let prev = remaining_failures
                    .try_update(Ordering::SeqCst, Ordering::SeqCst, |v| v.checked_sub(1))
                    .unwrap_or(0);
                if prev > 0 {
                    return Err(Status::unavailable("transient metadata failure"));
                }
                Ok(Response::new(meta_response(
                    &self.state.config.version,
                    stats.clone(),
                )))
            }
            MockGetMetaMode::HoldUntilNotified {
                entered,
                release,
                stats,
            } => {
                entered.notify_waiters();
                release.notified().await;
                Ok(Response::new(meta_response(
                    &self.state.config.version,
                    stats.clone(),
                )))
            }
        }
    }

    async fn watch_jobs(
        &self,
        request: Request<WatchJobsRequest>,
    ) -> Result<Response<BoxStream<WatchJobsResponse>>, Status> {
        require_bearer(&request)?;
        let attempt = self.state.watch_attempt.fetch_add(1, Ordering::SeqCst);
        let mode = self.state.config.watch_jobs;
        let mut shutdown = self.state.shutdown.clone();
        let (tx, rx) = tokio::sync::mpsc::channel(4);

        tokio::spawn(async move {
            match mode {
                MockWatchJobsMode::ItemThenDropThenRecover => {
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
                        tokio::select! {
                            _ = tx.closed() => {}
                            _ = shutdown.wait_for(|&stopped| stopped) => {}
                        }
                    }
                }
                MockWatchJobsMode::ImmediateCloseTwiceThenItem => {
                    if attempt == 0 {
                        // Drop sender right away (EOF without delivering any frame).
                    } else if attempt == 1 {
                        let _ = tx
                            .send(Err(Status::unavailable("early error without frame")))
                            .await;
                    } else {
                        let mut counts = HashMap::new();
                        counts.insert("done".to_string(), 7);
                        let _ = tx
                            .send(Ok(WatchJobsResponse {
                                jobs: Vec::new(),
                                counts_by_status: counts,
                                sampled_at: None,
                            }))
                            .await;
                        tokio::select! {
                            _ = tx.closed() => {}
                            _ = shutdown.wait_for(|&stopped| stopped) => {}
                        }
                    }
                }
                MockWatchJobsMode::HealthyResetSequence { hold } => {
                    if attempt == 0 {
                        // Drop immediately before delivering any item -> attempt 1.
                    } else if attempt == 1 {
                        let mut counts = HashMap::new();
                        counts.insert("done".to_string(), 1);
                        let _ = tx
                            .send(Ok(WatchJobsResponse {
                                jobs: Vec::new(),
                                counts_by_status: counts,
                                sampled_at: None,
                            }))
                            .await;
                        // Immediate drop after item (uptime < healthy_reset_after) -> attempt 2.
                    } else if attempt == 2 {
                        let mut counts = HashMap::new();
                        counts.insert("done".to_string(), 2);
                        let _ = tx
                            .send(Ok(WatchJobsResponse {
                                jobs: Vec::new(),
                                counts_by_status: counts,
                                sampled_at: None,
                            }))
                            .await;
                        tokio::time::sleep(hold).await;
                        // Drop after >= healthy_reset_after -> resets backoff to attempt 1.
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
                        tokio::select! {
                            _ = tx.closed() => {}
                            _ = shutdown.wait_for(|&stopped| stopped) => {}
                        }
                    }
                }
            }
        });

        Ok(Response::new(Box::pin(
            tokio_stream::wrappers::ReceiverStream::new(rx),
        )))
    }
}

struct MockKnowledgeService {
    state: Arc<MockState>,
}

struct DropFlag(Arc<AtomicBool>);

impl Drop for DropFlag {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

fn build_hit(
    kind: &str,
    id: &str,
    doc_id: &str,
    project: &str,
    title: &str,
    url: &str,
) -> SearchHit {
    SearchHit {
        kind: kind.to_string(),
        id: id.to_string(),
        document_id: doc_id.to_string(),
        project: project.to_string(),
        r#type: "spec".to_string(),
        state: String::new(),
        title: title.to_string(),
        heading_path: "Overview".to_string(),
        description: "Mock search hit".to_string(),
        snippet: format!("Snippet for {title}"),
        url: url.to_string(),
        superseded_by: String::new(),
        related: Vec::new(),
        updated_at: None,
        distance: Some(0.12),
        text_score: Some(0.95),
        rerank_score: Some(0.98),
        score: 0.98,
    }
}

#[tonic::async_trait]
impl KnowledgeService for MockKnowledgeService {
    async fn search(
        &self,
        request: Request<SearchRequest>,
    ) -> Result<Response<SearchResponse>, Status> {
        require_bearer(&request)?;
        if let Some(flag) = &self.state.config.search.hold_until_drop {
            let _guard = DropFlag(Arc::clone(flag));
            if let Some(entered_tx) = &self.state.config.search.entered_tx {
                let _ = entered_tx.try_send(());
            }
            std::future::pending::<()>().await;
        }

        let req = request.into_inner();
        self.state
            .searches
            .lock()
            .expect("lock mock searches")
            .push(RecordedSearch {
                query: req.query.clone(),
                kind: req.kind,
                limit: req.limit,
            });

        let tag = &self.state.config.search.server_tag;
        let hits = if req.query.contains("github") {
            vec![build_hit(
                "github",
                "gh-115",
                "",
                "rustatian/krakozhia",
                &format!("{tag}PR 115"),
                "https://github.com/rustatian/krakozhia/pull/115",
            )]
        } else if req.kind == RecordKind::Doc as i32 {
            vec![
                build_hit(
                    "doc",
                    &format!("{tag}krakozhia/doc-only-1#0"),
                    &format!("{tag}krakozhia/doc-only-1"),
                    "krakozhia",
                    &format!("{tag}Doc Filter Hit 1"),
                    "",
                ),
                build_hit(
                    "doc",
                    &format!("{tag}krakozhia/doc-only-2#0"),
                    &format!("{tag}krakozhia/doc-only-2"),
                    "krakozhia",
                    &format!("{tag}Doc Filter Hit 2"),
                    "",
                ),
            ]
        } else {
            vec![
                build_hit(
                    "doc",
                    &format!("{tag}krakozhia/gpui-grpc-rewrite-plan#0"),
                    &format!("{tag}krakozhia/gpui-grpc-rewrite-plan"),
                    "krakozhia",
                    &format!("{tag}GPUI Desktop Client Plan ({})", req.query),
                    "",
                ),
                build_hit(
                    "note",
                    &format!("{tag}overview-note"),
                    "",
                    "krakozhia",
                    &format!("{tag}Overview Note"),
                    "",
                ),
            ]
        };

        Ok(Response::new(SearchResponse {
            hits,
            embed_ms: 8.5,
            query_ms: 4.2,
            rerank_ms: 11.1,
            degraded: false,
        }))
    }
}

pub(crate) struct MockGrpcServer {
    pub grpc_url: String,
    state: Arc<MockState>,
    shutdown_tx: watch::Sender<bool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl MockGrpcServer {
    pub(crate) fn start_with(config: MockServerConfig) -> Self {
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let state = Arc::new(MockState {
            config,
            searches: Mutex::new(Vec::new()),
            watch_attempt: AtomicU32::new(0),
            shutdown: shutdown_rx.clone(),
        });
        let state_for_server = Arc::clone(&state);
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
                    state: Arc::clone(&state_for_server),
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

    pub(crate) fn recorded_searches(&self) -> Vec<RecordedSearch> {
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
