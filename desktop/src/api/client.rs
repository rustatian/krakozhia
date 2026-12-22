use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use async_channel::Receiver;
use gpui::Global;
use tonic::codec::CompressionEncoding;
use tonic::metadata::{Ascii, MetadataValue};
use tonic::transport::{Channel, ClientTlsConfig, Endpoint};

use crate::pb::git_hub_service_client::GitHubServiceClient;
use crate::pb::knowledge_service_client::KnowledgeServiceClient;
use crate::pb::ops_service_client::OpsServiceClient;
use crate::pb::review_service_client::ReviewServiceClient;
use crate::pb::tutorial_service_client::TutorialServiceClient;
use crate::pb::workspace_service_client::WorkspaceServiceClient;
use crate::pb::{
    GetMetaRequest, GetMetaResponse, JobStatus, Learning, LearningStatus, RecordKind, SearchForm,
    SearchRequest, SearchResponse, StoreStats, UpdateLearningStatusRequest, WatchJobsRequest,
    WatchJobsResponse, WatchWorkspaceRequest, WatchWorkspaceResponse, WorkspaceDelta,
    WorkspaceSnapshot, watch_workspace_response,
};

use super::error::ApiError;
use super::url::normalize_grpc_url;

const MAX_GRPC_MESSAGE_BYTES: usize = 64 * 1024 * 1024;
const RPC_TIMEOUT: Duration = Duration::from_secs(10);
pub(crate) const EMBED_RPC_TIMEOUT: Duration = Duration::from_secs(30);
pub(crate) const AI_MERGE_RPC_TIMEOUT: Duration = Duration::from_secs(95);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(30);
const KEEPALIVE_TIMEOUT: Duration = Duration::from_secs(10);
pub(crate) const DEFAULT_INITIAL_BACKOFF: Duration = Duration::from_millis(500);
const MAX_RECONNECT_BACKOFF: Duration = Duration::from_secs(10);
pub(crate) const STREAM_HEALTHY_RESET_AFTER: Duration = Duration::from_secs(5);

/// Active endpoint URL and Bearer token for the desktop gRPC client.
#[derive(Clone, PartialEq, Eq)]
pub struct ConnectionConfig {
    pub grpc_url: String,
    pub token: String,
}

impl std::fmt::Debug for ConnectionConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConnectionConfig")
            .field("grpc_url", &self.grpc_url)
            .field("token", &"[REDACTED]")
            .finish()
    }
}

/// Summary counts returned by `OpsService.GetMeta` and `WorkspaceService.WatchWorkspace`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StoreSummary {
    pub documents: i64,
    pub chunks: i64,
    pub notes: i64,
    pub benchmarks: i64,
    pub github_repos: i64,
    pub github_items: i64,
    pub open_github_prs: i64,
    pub learnings: i64,
    pub candidate_learnings: i64,
    pub resources: i64,
    pub reviews: i64,
    pub jobs_by_status: HashMap<String, i64>,
}

impl From<StoreStats> for StoreSummary {
    fn from(s: StoreStats) -> Self {
        Self {
            documents: s.documents,
            chunks: s.chunks,
            notes: s.notes,
            benchmarks: s.benchmarks,
            github_repos: s.github_repos,
            github_items: s.github_items,
            open_github_prs: s.open_github_prs,
            learnings: s.learnings,
            candidate_learnings: s.candidate_learnings,
            resources: s.resources,
            reviews: s.reviews,
            jobs_by_status: s.jobs_by_status,
        }
    }
}

/// Server metadata returned by `OpsService.GetMeta`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServerMeta {
    pub version: String,
    pub public_url: String,
    pub temporal_ui_url: String,
    pub inference_enabled: bool,
    pub github_sync_enabled: bool,
    pub temporal_enabled: bool,
    pub database_status: String,
    pub inference_status: String,
    pub stats: Option<StoreSummary>,
}

impl From<GetMetaResponse> for ServerMeta {
    fn from(resp: GetMetaResponse) -> Self {
        let stats = resp.stats.map(StoreSummary::from);
        Self {
            version: resp.version,
            public_url: resp.public_url,
            temporal_ui_url: resp.temporal_ui_url,
            inference_enabled: resp.inference_enabled,
            github_sync_enabled: resp.github_sync_enabled,
            temporal_enabled: resp.temporal_enabled,
            database_status: resp.database_status,
            inference_status: resp.inference_status,
            stats,
        }
    }
}

/// Current desktop gRPC connection lifecycle state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ConnectionState {
    #[default]
    Disconnected,
    Connecting,
    Connected(Box<ServerMeta>),
    Reconnecting {
        attempt: u32,
        last_error: String,
    },
    Failed(String),
}

/// Record kind filter tabs in the Command Search palette.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum SearchKind {
    #[default]
    Default,
    Doc,
    Note,
    GitHub,
    Learning,
    Resource,
}

impl SearchKind {
    /// Canonical tab ordering in the search overlay.
    pub const ALL_TABS: [Self; 6] = [
        Self::Default,
        Self::Doc,
        Self::Note,
        Self::GitHub,
        Self::Learning,
        Self::Resource,
    ];

    /// Display label for tab buttons and kind badges.
    pub fn label(self) -> &'static str {
        match self {
            Self::Default => "Default",
            Self::Doc => "Docs",
            Self::Note => "Notes",
            Self::GitHub => "GitHub",
            Self::Learning => "Learnings",
            Self::Resource => "Resources",
        }
    }

    /// Maps the UI filter tab to the protobuf `RecordKind` enum.
    pub fn to_proto(self) -> RecordKind {
        match self {
            Self::Default => RecordKind::Unspecified,
            Self::Doc => RecordKind::Doc,
            Self::Note => RecordKind::Note,
            Self::GitHub => RecordKind::Github,
            Self::Learning => RecordKind::Learning,
            Self::Resource => RecordKind::Resource,
        }
    }
}

/// Search parameters dispatched to `KnowledgeService.Search`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchQuery {
    pub query: String,
    pub kind: SearchKind,
    pub limit: i32,
}

/// Typed search hit displayed by the Command Search palette.
#[derive(Debug, Clone, PartialEq)]
pub struct SearchResultItem {
    pub kind: String,
    pub id: String,
    pub document_id: String,
    pub project: String,
    pub item_type: String,
    pub state: String,
    pub title: String,
    pub heading_path: String,
    pub description: String,
    pub snippet: String,
    pub url: String,
    pub score: f64,
}

/// Search response projected for UI consumption.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SearchResult {
    pub hits: Vec<SearchResultItem>,
    pub embed_ms: f64,
    pub query_ms: f64,
    pub rerank_ms: f64,
    pub degraded: bool,
}

impl From<SearchResponse> for SearchResult {
    fn from(resp: SearchResponse) -> Self {
        let hits = resp
            .hits
            .into_iter()
            .map(|hit| SearchResultItem {
                kind: hit.kind,
                id: hit.id,
                document_id: hit.document_id,
                project: hit.project,
                item_type: hit.r#type,
                state: hit.state,
                title: hit.title,
                heading_path: hit.heading_path,
                description: hit.description,
                snippet: hit.snippet,
                url: hit.url,
                score: hit.score,
            })
            .collect();
        Self {
            hits,
            embed_ms: resp.embed_ms,
            query_ms: resp.query_ms,
            rerank_ms: resp.rerank_ms,
            degraded: resp.degraded,
        }
    }
}

/// Job stream snapshot projected from `OpsService.WatchJobsResponse`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JobWatchSnapshot {
    pub pending: i64,
    pub running: i64,
    pub done: i64,
    pub failed: i64,
}

impl From<WatchJobsResponse> for JobWatchSnapshot {
    fn from(resp: WatchJobsResponse) -> Self {
        let pending = *resp.counts_by_status.get("pending").unwrap_or(&0);
        let running = *resp.counts_by_status.get("running").unwrap_or(&0);
        let done = *resp.counts_by_status.get("done").unwrap_or(&0);
        let failed = *resp.counts_by_status.get("failed").unwrap_or(&0);
        Self {
            pending,
            running,
            done,
            failed,
        }
    }
}

/// Reconnecting stream event delivered from the Tokio runtime to GPUI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamEvent<T> {
    Connected,
    Item(T),
    Reconnecting { attempt: u32, error: String },
    Failed(ApiError),
}

/// Owns an in-flight unary gRPC task on the Tokio runtime and aborts it on drop.
pub struct RpcCall<T> {
    receiver: Receiver<Result<T, ApiError>>,
    handle: tokio::task::JoinHandle<()>,
}

impl<T> RpcCall<T> {
    /// Awaits the unary RPC response, aborting the underlying Tokio task if dropped first.
    pub async fn recv(self) -> Result<T, ApiError> {
        self.receiver
            .recv()
            .await
            .unwrap_or_else(|_| Err(ApiError::Transport("rpc task cancelled".to_string())))
    }
}

impl<T> Drop for RpcCall<T> {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

/// Owns a streaming RPC task on the Tokio runtime and aborts it on drop.
pub struct StreamSubscription<T> {
    pub receiver: Receiver<StreamEvent<T>>,
    handle: tokio::task::JoinHandle<()>,
}

impl<T> Drop for StreamSubscription<T> {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

/// Owns a `WatchJobs` stream task and aborts it on drop.
pub type JobWatchSubscription = StreamSubscription<JobWatchSnapshot>;

/// Decoded payload emitted by `WorkspaceService.WatchWorkspace`.
#[derive(Debug, Clone, PartialEq)]
pub enum WorkspaceStreamItem {
    Snapshot(Box<WorkspaceSnapshot>),
    Delta(Box<WorkspaceDelta>),
}

/// Owns a `WatchWorkspace` stream task and aborts it on drop.
pub type WorkspaceWatchSubscription = StreamSubscription<WorkspaceStreamItem>;

/// Per-message directive produced by stream decoders for `spawn_watch_stream`.
pub(crate) enum StreamFrame<T> {
    Skip,
    Item(T),
    TerminalItem(T),
}

#[derive(Clone)]
pub(crate) struct BearerInterceptor {
    header: MetadataValue<Ascii>,
}

impl tonic::service::Interceptor for BearerInterceptor {
    fn call(&mut self, mut req: tonic::Request<()>) -> Result<tonic::Request<()>, tonic::Status> {
        req.metadata_mut()
            .insert("authorization", self.header.clone());
        Ok(req)
    }
}

#[derive(Clone)]
pub(crate) struct ActiveConnection {
    channel: Channel,
    auth: BearerInterceptor,
}

/// Shared gRPC client global managing the background Tokio runtime and active channel.
pub struct GrpcClient {
    runtime: tokio::runtime::Runtime,
    active: Arc<RwLock<Option<ActiveConnection>>>,
    connect_timeout: Duration,
}

impl Global for GrpcClient {}

impl GrpcClient {
    /// Initializes the dedicated multi-threaded Tokio runtime for desktop gRPC I/O.
    pub fn new() -> anyhow::Result<Self> {
        Self::with_connect_timeout(CONNECT_TIMEOUT)
    }

    fn with_connect_timeout(connect_timeout: Duration) -> anyhow::Result<Self> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("krakozhia-grpc")
            .enable_all()
            .build()?;
        Ok(Self {
            runtime,
            active: Arc::new(RwLock::new(None)),
            connect_timeout,
        })
    }

    /// Configures and stores the active gRPC channel and Bearer interceptor.
    pub fn configure(&self, cfg: &ConnectionConfig) -> Result<(), ApiError> {
        let conn = build_connection(cfg, self.runtime.handle(), self.connect_timeout)?;
        let mut guard = self
            .active
            .write()
            .unwrap_or_else(|poison| poison.into_inner());
        *guard = Some(conn);
        Ok(())
    }

    /// Clears the active gRPC connection and Bearer credentials from memory.
    pub fn disconnect(&self) {
        let mut guard = self
            .active
            .write()
            .unwrap_or_else(|poison| poison.into_inner());
        *guard = None;
    }

    /// Validates candidate connection settings by calling `OpsService.GetMeta` on an isolated channel.
    pub fn validate_connection(&self, cfg: ConnectionConfig) -> RpcCall<ServerMeta> {
        let (tx, receiver) = async_channel::bounded(1);
        let handle_rt = self.runtime.handle().clone();
        let connect_timeout = self.connect_timeout;
        let handle = self.runtime.spawn(async move {
            let outcome = match build_connection(&cfg, &handle_rt, connect_timeout) {
                Ok(conn) => fetch_meta(conn).await,
                Err(err) => Err(err),
            };
            let _ = tx.send(outcome).await;
        });
        RpcCall { receiver, handle }
    }

    /// Fetches live metadata from the configured server.
    pub fn get_meta(&self) -> RpcCall<ServerMeta> {
        self.spawn_unary(fetch_meta)
    }

    /// Runs hybrid vector + text search over `KnowledgeService.Search`.
    pub fn search(&self, query: SearchQuery) -> RpcCall<SearchResult> {
        self.spawn_unary(move |conn| run_search(conn, query))
    }

    /// Transitions a learning status via `KnowledgeService.UpdateLearningStatus`.
    pub fn update_learning_status(&self, id: String, status: LearningStatus) -> RpcCall<Learning> {
        self.spawn_unary(move |conn| run_update_learning_status(conn, id, status))
    }

    /// Subscribes to `WorkspaceService.WatchWorkspace` with exponential reconnect backoff (`500ms` to `10s`).
    pub fn watch_workspace(&self, req: WatchWorkspaceRequest) -> WorkspaceWatchSubscription {
        self.spawn_watch_stream(
            64,
            DEFAULT_INITIAL_BACKOFF,
            STREAM_HEALTHY_RESET_AFTER,
            "workspace stream closed",
            move |conn| async move {
                let mut client = workspace_client(&conn);
                Ok(client
                    .watch_workspace(tonic::Request::new(req))
                    .await?
                    .into_inner())
            },
            |resp: WatchWorkspaceResponse| match resp.payload {
                Some(watch_workspace_response::Payload::Snapshot(snap)) => {
                    StreamFrame::Item(WorkspaceStreamItem::Snapshot(Box::new(snap)))
                }
                Some(watch_workspace_response::Payload::Delta(delta)) => {
                    StreamFrame::Item(WorkspaceStreamItem::Delta(Box::new(delta)))
                }
                None => StreamFrame::Skip,
            },
        )
    }

    pub(crate) fn spawn_unary<F, Fut, T>(&self, f: F) -> RpcCall<T>
    where
        F: FnOnce(ActiveConnection) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<T, ApiError>> + Send + 'static,
        T: Send + 'static,
    {
        let (tx, receiver) = async_channel::bounded(1);
        let conn = self.snapshot_connection();
        let handle = self.runtime.spawn(async move {
            let outcome = match conn {
                Some(conn) => f(conn).await,
                None => Err(ApiError::NotConfigured),
            };
            let _ = tx.send(outcome).await;
        });
        RpcCall { receiver, handle }
    }

    /// Subscribes to `OpsService.WatchJobs` with exponential reconnect backoff (`500ms` to `10s`).
    pub fn watch_jobs(&self, poll_interval_seconds: i32) -> JobWatchSubscription {
        self.watch_jobs_with_backoff(
            poll_interval_seconds,
            DEFAULT_INITIAL_BACKOFF,
            STREAM_HEALTHY_RESET_AFTER,
        )
    }

    fn watch_jobs_with_backoff(
        &self,
        poll_interval_seconds: i32,
        initial_backoff: Duration,
        healthy_reset_after: Duration,
    ) -> JobWatchSubscription {
        self.spawn_watch_stream(
            32,
            initial_backoff,
            healthy_reset_after,
            "job stream closed",
            move |conn| async move {
                let mut client = ops_client(&conn);
                let req = tonic::Request::new(WatchJobsRequest {
                    project: String::new(),
                    status: JobStatus::Unspecified as i32,
                    limit: 1,
                    poll_interval_seconds: poll_interval_seconds.max(1),
                });
                Ok(client.watch_jobs(req).await?.into_inner())
            },
            |item| StreamFrame::Item(JobWatchSnapshot::from(item)),
        )
    }

    pub(crate) fn spawn_watch_stream<T, M, OpenFut, OpenFn, MapFn>(
        &self,
        channel_capacity: usize,
        initial_backoff: Duration,
        healthy_reset_after: Duration,
        closed_error: &'static str,
        open_stream: OpenFn,
        map_message: MapFn,
    ) -> StreamSubscription<T>
    where
        T: Send + 'static,
        M: Send + 'static,
        OpenFut: std::future::Future<Output = Result<tonic::Streaming<M>, tonic::Status>>
            + Send
            + 'static,
        OpenFn: Fn(ActiveConnection) -> OpenFut + Send + Sync + 'static,
        MapFn: Fn(M) -> StreamFrame<T> + Send + 'static,
    {
        let (tx, receiver) = async_channel::bounded(channel_capacity.max(1));
        let active = Arc::clone(&self.active);
        let handle = self.runtime.spawn(async move {
            run_watch_stream_loop(
                active,
                initial_backoff,
                healthy_reset_after,
                closed_error,
                open_stream,
                map_message,
                tx,
            )
            .await;
        });
        StreamSubscription { receiver, handle }
    }

    fn snapshot_connection(&self) -> Option<ActiveConnection> {
        self.active
            .read()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone()
    }
}

pub(crate) fn rpc_request_with_timeout<R>(msg: R, timeout: Duration) -> tonic::Request<R> {
    let mut req = tonic::Request::new(msg);
    req.set_timeout(timeout);
    req
}

pub(crate) fn rpc_request<R>(msg: R) -> tonic::Request<R> {
    rpc_request_with_timeout(msg, RPC_TIMEOUT)
}

macro_rules! configure_grpc_client {
    ($vis:vis fn $fn_name:ident -> $client_ty:ident) => {
        $vis fn $fn_name(
            conn: &ActiveConnection,
        ) -> $client_ty<
            tonic::service::interceptor::InterceptedService<Channel, BearerInterceptor>,
        > {
            $client_ty::with_interceptor(conn.channel.clone(), conn.auth.clone())
                .accept_compressed(CompressionEncoding::Gzip)
                .send_compressed(CompressionEncoding::Gzip)
                .max_decoding_message_size(MAX_GRPC_MESSAGE_BYTES)
                .max_encoding_message_size(MAX_GRPC_MESSAGE_BYTES)
        }
    };
}

configure_grpc_client!(pub(crate) fn review_client -> ReviewServiceClient);
configure_grpc_client!(pub(crate) fn tutorial_client -> TutorialServiceClient);
configure_grpc_client!(pub(crate) fn workspace_client -> WorkspaceServiceClient);
configure_grpc_client!(pub(crate) fn ops_client -> OpsServiceClient);
configure_grpc_client!(pub(crate) fn knowledge_client -> KnowledgeServiceClient);
configure_grpc_client!(pub(crate) fn github_client -> GitHubServiceClient);

fn build_connection(
    cfg: &ConnectionConfig,
    runtime: &tokio::runtime::Handle,
    connect_timeout: Duration,
) -> Result<ActiveConnection, ApiError> {
    let trimmed_token = cfg.token.trim();
    if trimmed_token.is_empty() {
        return Err(ApiError::InvalidToken("api token is required".to_string()));
    }
    let bearer = format!("Bearer {trimmed_token}");
    let mut header: MetadataValue<Ascii> = bearer
        .parse()
        .map_err(|err| ApiError::InvalidToken(format!("non-ascii token header: {err}")))?;
    header.set_sensitive(true);
    let auth = BearerInterceptor { header };

    let target = normalize_grpc_url(&cfg.grpc_url)?;
    let mut endpoint = Endpoint::from_shared(target.uri)?
        .http2_keep_alive_interval(KEEPALIVE_INTERVAL)
        .keep_alive_timeout(KEEPALIVE_TIMEOUT)
        .keep_alive_while_idle(true)
        .connect_timeout(connect_timeout);
    if target.use_tls {
        endpoint = endpoint.tls_config(
            ClientTlsConfig::new()
                .with_native_roots()
                .timeout(connect_timeout),
        )?;
    }
    let _enter = runtime.enter();
    let channel = endpoint.connect_lazy();
    Ok(ActiveConnection { channel, auth })
}

async fn fetch_meta(conn: ActiveConnection) -> Result<ServerMeta, ApiError> {
    let mut client = ops_client(&conn);
    let resp = client
        .get_meta(rpc_request(GetMetaRequest {}))
        .await?
        .into_inner();
    Ok(ServerMeta::from(resp))
}

async fn run_search(conn: ActiveConnection, query: SearchQuery) -> Result<SearchResult, ApiError> {
    let mut client = knowledge_client(&conn);
    let resp = client
        .search(rpc_request(SearchRequest {
            form: SearchForm::Hybrid as i32,
            query: query.query,
            kind: query.kind.to_proto() as i32,
            project: String::new(),
            exclude_note_project: String::new(),
            r#type: String::new(),
            tag: String::new(),
            state: String::new(),
            limit: query.limit.max(1),
            dedupe_docs: false,
            rerank: true,
        }))
        .await?
        .into_inner();
    Ok(SearchResult::from(resp))
}

async fn run_update_learning_status(
    conn: ActiveConnection,
    id: String,
    status: LearningStatus,
) -> Result<Learning, ApiError> {
    let mut client = knowledge_client(&conn);
    let resp = client
        .update_learning_status(rpc_request(UpdateLearningStatusRequest {
            id,
            status: status as i32,
        }))
        .await?
        .into_inner();
    resp.learning
        .ok_or_else(|| ApiError::Transport("missing updated learning in response".to_string()))
}

async fn run_watch_stream_loop<T, M, OpenFut, OpenFn, MapFn>(
    active: Arc<RwLock<Option<ActiveConnection>>>,
    initial_backoff: Duration,
    healthy_reset_after: Duration,
    closed_error: &'static str,
    open_stream: OpenFn,
    map_message: MapFn,
    tx: async_channel::Sender<StreamEvent<T>>,
) where
    T: Send + 'static,
    M: Send + 'static,
    OpenFut:
        std::future::Future<Output = Result<tonic::Streaming<M>, tonic::Status>> + Send + 'static,
    OpenFn: Fn(ActiveConnection) -> OpenFut + Send + Sync + 'static,
    MapFn: Fn(M) -> StreamFrame<T> + Send + 'static,
{
    let initial_backoff = initial_backoff.clamp(Duration::from_millis(10), MAX_RECONNECT_BACKOFF);
    let mut backoff = initial_backoff;
    let mut attempt: u32 = 0;

    loop {
        if tx.is_closed() {
            return;
        }
        let conn = {
            active
                .read()
                .unwrap_or_else(|poison| poison.into_inner())
                .clone()
        };
        let Some(conn) = conn else {
            return;
        };

        match open_stream(conn).await {
            Ok(mut stream) => {
                let mut delivered_any = false;
                let mut connected_at: Option<tokio::time::Instant> = None;
                loop {
                    match stream.message().await {
                        Ok(Some(msg)) => match map_message(msg) {
                            StreamFrame::Skip => continue,
                            StreamFrame::Item(item) => {
                                if !delivered_any {
                                    delivered_any = true;
                                    connected_at = Some(tokio::time::Instant::now());
                                    if tx.send(StreamEvent::Connected).await.is_err() {
                                        return;
                                    }
                                }
                                if tx.send(StreamEvent::Item(item)).await.is_err() {
                                    return;
                                }
                            }
                            StreamFrame::TerminalItem(item) => {
                                if !delivered_any && tx.send(StreamEvent::Connected).await.is_err()
                                {
                                    return;
                                }
                                let _ = tx.send(StreamEvent::Item(item)).await;
                                return;
                            }
                        },
                        Ok(None) => {
                            reset_backoff_if_healthy(
                                connected_at,
                                healthy_reset_after,
                                initial_backoff,
                                &mut attempt,
                                &mut backoff,
                            );
                            attempt = attempt.saturating_add(1);
                            if tx
                                .send(StreamEvent::Reconnecting {
                                    attempt,
                                    error: closed_error.to_string(),
                                })
                                .await
                                .is_err()
                            {
                                return;
                            }
                            break;
                        }
                        Err(status) => {
                            reset_backoff_if_healthy(
                                connected_at,
                                healthy_reset_after,
                                initial_backoff,
                                &mut attempt,
                                &mut backoff,
                            );
                            if !emit_stream_error(&tx, &mut attempt, status).await {
                                return;
                            }
                            break;
                        }
                    }
                }
            }
            Err(status) => {
                if !emit_stream_error(&tx, &mut attempt, status).await {
                    return;
                }
            }
        }

        tokio::time::sleep(backoff).await;
        backoff = backoff.saturating_mul(2).min(MAX_RECONNECT_BACKOFF);
    }
}

fn reset_backoff_if_healthy(
    connected_at: Option<tokio::time::Instant>,
    healthy_reset_after: Duration,
    initial_backoff: Duration,
    attempt: &mut u32,
    backoff: &mut Duration,
) {
    if connected_at.is_some_and(|started| started.elapsed() >= healthy_reset_after) {
        *attempt = 0;
        *backoff = initial_backoff;
    }
}

async fn emit_stream_error<T>(
    tx: &async_channel::Sender<StreamEvent<T>>,
    attempt: &mut u32,
    status: tonic::Status,
) -> bool {
    let err = ApiError::from(status);
    if !err.is_retryable() {
        let _ = tx.send(StreamEvent::Failed(err)).await;
        return false;
    }
    let message = err.to_string();
    *attempt = attempt.saturating_add(1);
    tx.send(StreamEvent::Reconnecting {
        attempt: *attempt,
        error: message,
    })
    .await
    .is_ok()
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    use gpui::TestAppContext;
    use tonic::service::Interceptor as _;

    use super::*;
    use crate::pb::StoreStats;
    use crate::test_support::{
        MockGrpcServer, MockSearchMode, MockServerConfig, MockWatchJobsMode, TEST_BEARER_TOKEN,
    };

    #[test]
    fn bearer_interceptor_marks_authorization_sensitive() {
        let mut header: MetadataValue<Ascii> = "Bearer super-secret-bearer".parse().unwrap();
        header.set_sensitive(true);
        let mut interceptor = BearerInterceptor { header };

        let req = interceptor
            .call(tonic::Request::new(()))
            .expect("attach authorization header");
        let auth = req
            .metadata()
            .get("authorization")
            .expect("authorization header present");
        assert!(auth.is_sensitive());
        let debug_str = format!("{req:?}");
        assert!(!debug_str.contains("super-secret-bearer"));
    }

    #[test]
    fn server_meta_distinguishes_absent_stats_from_zero_counts() {
        let absent = ServerMeta::from(GetMetaResponse {
            version: "1.0.0".to_string(),
            stats: None,
            ..Default::default()
        });
        assert_eq!(absent.stats, None);

        let zero = ServerMeta::from(GetMetaResponse {
            version: "1.0.0".to_string(),
            stats: Some(StoreStats::default()),
            ..Default::default()
        });
        assert_eq!(zero.stats, Some(StoreSummary::default()));
    }

    #[test]
    fn search_kind_default_scope_and_job_snapshot_counts() {
        assert_eq!(SearchKind::Default.label(), "Default");
        assert_eq!(SearchKind::Default.to_proto(), RecordKind::Unspecified);
        assert_eq!(SearchKind::Learning.to_proto(), RecordKind::Learning);

        let mut counts = HashMap::new();
        counts.insert("pending".to_string(), 2);
        counts.insert("running".to_string(), 1);
        counts.insert("done".to_string(), 5);
        counts.insert("failed".to_string(), 3);
        let snap = JobWatchSnapshot::from(WatchJobsResponse {
            jobs: Vec::new(),
            counts_by_status: counts,
            sampled_at: None,
        });
        assert_eq!(
            snap,
            JobWatchSnapshot {
                pending: 2,
                running: 1,
                done: 5,
                failed: 3,
            }
        );
    }

    #[gpui::test]
    async fn validate_connection_times_out_stalled_tls_handshake(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let (addr_tx, addr_rx) = std::sync::mpsc::channel();
        let (shutdown_tx, mut shutdown_rx) = tokio::sync::watch::channel(false);
        let accepted = Arc::new(AtomicBool::new(false));
        let accepted_bg = Arc::clone(&accepted);

        let accept_thread = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("build tls stall runtime");
            rt.block_on(async move {
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                    .await
                    .expect("bind listener");
                addr_tx
                    .send(listener.local_addr().expect("listener addr"))
                    .expect("send addr");
                let accepted_socket = tokio::select! {
                    res = listener.accept() => res.ok(),
                    _ = shutdown_rx.wait_for(|&stopped| stopped) => None,
                };
                if let Some((_socket, _)) = accepted_socket {
                    accepted_bg.store(true, Ordering::SeqCst);
                    let _ = shutdown_rx.wait_for(|&stopped| stopped).await;
                }
            });
        });

        let addr = addr_rx.recv().expect("receive listener addr");
        let client = GrpcClient::with_connect_timeout(Duration::from_millis(120))
            .expect("create GrpcClient");
        let started = Instant::now();
        let call = client.validate_connection(ConnectionConfig {
            grpc_url: format!("grpcs://127.0.0.1:{}", addr.port()),
            token: TEST_BEARER_TOKEN.to_string(),
        });
        let outcome = cx.spawn(async move |_| call.recv().await).await;
        let elapsed = started.elapsed();

        let _ = shutdown_tx.send(true);
        let _ = accept_thread.join();

        assert!(
            accepted.load(Ordering::SeqCst),
            "test server must accept TCP so the TLS handshake itself stalls"
        );
        assert!(
            outcome.is_err(),
            "stalled TLS handshake must fail instead of hanging"
        );
        assert!(
            elapsed < Duration::from_secs(2),
            "TLS handshake timeout exceeded bound: {elapsed:?}"
        );
    }

    #[gpui::test]
    async fn watch_jobs_early_close_keeps_incrementing_backoff_before_first_item(
        cx: &mut TestAppContext,
    ) {
        cx.executor().allow_parking();
        let server = MockGrpcServer::start_with(MockServerConfig {
            watch_jobs: MockWatchJobsMode::ImmediateCloseTwiceThenItem,
            ..Default::default()
        });
        let client = GrpcClient::new().expect("create GrpcClient");
        client
            .configure(&ConnectionConfig {
                grpc_url: server.grpc_url.clone(),
                token: TEST_BEARER_TOKEN.to_string(),
            })
            .expect("configure client");

        let sub = client.watch_jobs_with_backoff(
            1,
            Duration::from_millis(20),
            STREAM_HEALTHY_RESET_AFTER,
        );
        let rx = sub.receiver.clone();
        let events = cx
            .spawn(async move |_| {
                let mut out = Vec::new();
                for _ in 0..4 {
                    out.push(rx.recv().await.expect("receive WatchJobs event"));
                }
                out
            })
            .await;

        assert!(
            matches!(events[0], StreamEvent::Reconnecting { attempt: 1, .. }),
            "expected first close to emit attempt 1, got {:?}",
            events[0]
        );
        assert!(
            matches!(events[1], StreamEvent::Reconnecting { attempt: 2, .. }),
            "expected second early failure to increment attempt to 2, got {:?}",
            events[1]
        );
        assert_eq!(events[2], StreamEvent::Connected);
        match &events[3] {
            StreamEvent::Item(snap) => assert_eq!(snap.done, 7),
            other => panic!("expected first item after Connected, got {other:?}"),
        }

        drop(sub);
    }

    #[gpui::test]
    async fn dropping_search_rpc_call_cancels_in_flight_server_handler(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let dropped = Arc::new(AtomicBool::new(false));
        let (entered_tx, entered_rx) = async_channel::bounded(1);
        let server = MockGrpcServer::start_with(MockServerConfig {
            search: MockSearchMode {
                hold_until_drop: Some(Arc::clone(&dropped)),
                entered_tx: Some(entered_tx),
                ..Default::default()
            },
            ..Default::default()
        });

        let client = GrpcClient::new().expect("create GrpcClient");
        client
            .configure(&ConnectionConfig {
                grpc_url: server.grpc_url.clone(),
                token: TEST_BEARER_TOKEN.to_string(),
            })
            .expect("configure client");

        let call = client.search(SearchQuery {
            query: "cancel-me".to_string(),
            kind: SearchKind::Default,
            limit: 10,
        });
        cx.spawn(async move |_| {
            entered_rx.recv().await.expect("server entered search");
        })
        .await;
        assert!(!dropped.load(Ordering::SeqCst));
        drop(call);

        let deadline = Instant::now() + Duration::from_secs(2);
        while !dropped.load(Ordering::SeqCst) {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for cancelled search RPC to drop on server"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[gpui::test]
    async fn watch_jobs_post_item_drop_increments_and_healthy_uptime_resets_backoff(
        cx: &mut TestAppContext,
    ) {
        cx.executor().allow_parking();
        let server = MockGrpcServer::start_with(MockServerConfig {
            watch_jobs: MockWatchJobsMode::HealthyResetSequence {
                hold: Duration::from_millis(60),
            },
            ..Default::default()
        });
        let client = GrpcClient::new().expect("create GrpcClient");
        client
            .configure(&ConnectionConfig {
                grpc_url: server.grpc_url.clone(),
                token: TEST_BEARER_TOKEN.to_string(),
            })
            .expect("configure client");

        let sub =
            client.watch_jobs_with_backoff(1, Duration::from_millis(15), Duration::from_millis(30));
        let rx = sub.receiver.clone();
        let events = cx
            .spawn(async move |_| {
                let mut out = Vec::new();
                for _ in 0..9 {
                    out.push(rx.recv().await.expect("receive WatchJobs event"));
                }
                out
            })
            .await;

        assert!(matches!(
            events[0],
            StreamEvent::Reconnecting { attempt: 1, .. }
        ));
        assert_eq!(events[1], StreamEvent::Connected);
        assert!(matches!(events[2], StreamEvent::Item(ref s) if s.done == 1));
        assert!(matches!(
            events[3],
            StreamEvent::Reconnecting { attempt: 2, .. }
        ));
        assert_eq!(events[4], StreamEvent::Connected);
        assert!(matches!(events[5], StreamEvent::Item(ref s) if s.done == 2));
        assert!(matches!(
            events[6],
            StreamEvent::Reconnecting { attempt: 1, .. }
        ));
        assert_eq!(events[7], StreamEvent::Connected);
        assert!(matches!(events[8], StreamEvent::Item(ref s) if s.done == 3));

        drop(sub);
    }
}
