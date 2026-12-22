use std::net::SocketAddr;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use tokio::sync::{Notify, watch};
use tokio_stream::wrappers::TcpListenerStream;
use tonic::codec::CompressionEncoding;
use tonic::codegen::BoxStream;
use tonic::{Request, Response, Status};

use crate::pb::ops_service_server::{OpsService, OpsServiceServer};
use crate::pb::workspace_service_server::{WorkspaceService, WorkspaceServiceServer};
use crate::pb::{
    GetMetaRequest, GetMetaResponse, StoreStats, WatchWorkspaceRequest, WatchWorkspaceResponse,
    WorkspaceActivityItem, WorkspaceActivityKind, WorkspaceDelta, WorkspaceHealth,
    WorkspaceProjectSummary, WorkspaceSnapshot, watch_workspace_response,
};

pub(crate) const TEST_BEARER_TOKEN: &str = "krakozhia-test-bearer-token";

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

pub(crate) struct MockServerConfig {
    pub version: String,
    pub get_meta: MockGetMetaMode,
    pub workspace_snapshot: Option<WorkspaceSnapshot>,
}

impl Default for MockServerConfig {
    fn default() -> Self {
        Self {
            version: "0.9.0-test".to_string(),
            get_meta: MockGetMetaMode::Normal(Some(default_store_stats())),
            workspace_snapshot: None,
        }
    }
}

pub(crate) fn default_store_stats() -> StoreStats {
    StoreStats { reviews: 3 }
}

struct MockState {
    config: MockServerConfig,
    workspace_subscribers:
        Mutex<Vec<tokio::sync::mpsc::UnboundedSender<Result<WatchWorkspaceResponse, Status>>>>,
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
        temporal_enabled: true,
        database_status: "ok".to_string(),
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
                *stats,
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
                    *stats,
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
                    *stats,
                )))
            }
        }
    }
}

fn default_workspace_snapshot(config: &MockServerConfig) -> WorkspaceSnapshot {
    if let Some(custom) = &config.workspace_snapshot {
        return custom.clone();
    }
    let stats = match &config.get_meta {
        MockGetMetaMode::Normal(s)
        | MockGetMetaMode::FailFirstNThenOk { stats: s, .. }
        | MockGetMetaMode::HoldUntilNotified { stats: s, .. } => *s,
    };
    WorkspaceSnapshot {
        seq: 1,
        health: Some(WorkspaceHealth {
            version: config.version.clone(),
            public_url: "https://kb.lab.rustatian.me".to_string(),
            temporal_ui_url: "https://temporal.lab.rustatian.me".to_string(),
            temporal_enabled: true,
            database_status: "ok".to_string(),
            active_review_agents: 1,
            sampled_at: None,
        }),
        stats,
        reviews: Vec::new(),
        projects: vec![WorkspaceProjectSummary {
            project: "krakozhia".to_string(),
            open_reviews: 1,
            last_updated_at: None,
        }],
        recent_activity: vec![WorkspaceActivityItem {
            seq: 1,
            kind: WorkspaceActivityKind::Review as i32,
            action: "review.created".to_string(),
            project: "krakozhia".to_string(),
            target_id: "rev_1".to_string(),
            title: "Add GPUI review workbench".to_string(),
            detail: "open".to_string(),
            occurred_at: None,
        }],
    }
}

struct MockWorkspaceService {
    state: Arc<MockState>,
}

#[tonic::async_trait]
impl WorkspaceService for MockWorkspaceService {
    async fn watch_workspace(
        &self,
        request: Request<WatchWorkspaceRequest>,
    ) -> Result<Response<BoxStream<WatchWorkspaceResponse>>, Status> {
        require_bearer(&request)?;
        let snapshot = default_workspace_snapshot(&self.state.config);
        let (push_tx, mut push_rx) = tokio::sync::mpsc::unbounded_channel();
        let _ = push_tx.send(Ok(WatchWorkspaceResponse {
            payload: Some(watch_workspace_response::Payload::Snapshot(snapshot)),
        }));
        self.state
            .workspace_subscribers
            .lock()
            .expect("lock mock workspace subscribers")
            .push(push_tx);

        let (stream_tx, stream_rx) = tokio::sync::mpsc::channel(32);
        let mut shutdown = self.state.shutdown.clone();
        tokio::spawn(async move {
            let is_stopped = |rx: &watch::Receiver<bool>| *rx.borrow();
            while !is_stopped(&shutdown) {
                tokio::select! {
                    msg = push_rx.recv() => {
                        let Some(frame) = msg else { break; };
                        if stream_tx.send(frame).await.is_err() {
                            break;
                        }
                    }
                    changed = shutdown.changed() => {
                        if changed.is_err() || is_stopped(&shutdown) {
                            break;
                        }
                    }
                }
            }
        });

        Ok(Response::new(Box::pin(
            tokio_stream::wrappers::ReceiverStream::new(stream_rx),
        )))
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
            workspace_subscribers: Mutex::new(Vec::new()),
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

                let ws_svc = WorkspaceServiceServer::new(MockWorkspaceService {
                    state: state_for_server,
                })
                .accept_compressed(CompressionEncoding::Gzip)
                .send_compressed(CompressionEncoding::Gzip);

                let mut server_shutdown = shutdown_rx;
                tonic::transport::Server::builder()
                    .add_service(ops_svc)
                    .add_service(ws_svc)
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

    pub(crate) fn push_workspace_delta(&self, delta: WorkspaceDelta) {
        let mut subscribers = self
            .state
            .workspace_subscribers
            .lock()
            .expect("lock mock workspace subscribers");
        subscribers.retain(|tx| {
            tx.send(Ok(WatchWorkspaceResponse {
                payload: Some(watch_workspace_response::Payload::Delta(delta.clone())),
            }))
            .is_ok()
        });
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

pub(crate) fn draw_frames(cx: &mut gpui::VisualTestContext, count: usize) {
    for _ in 0..count {
        cx.run_until_parked();
        cx.update(|window, cx| {
            _ = window.draw(cx);
        });
    }
}

pub(crate) fn pump_until(
    cx: &gpui::VisualTestContext,
    description: &str,
    mut cond: impl FnMut() -> bool,
) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(4);
    loop {
        cx.run_until_parked();
        if cond() {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for: {description}"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}
