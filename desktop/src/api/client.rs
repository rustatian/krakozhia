use std::sync::{Arc, RwLock};
use std::time::Duration;

use async_channel::Receiver;
use gpui::Global;
use tonic::codec::CompressionEncoding;
use tonic::metadata::{Ascii, MetadataValue};
use tonic::transport::{Channel, ClientTlsConfig, Endpoint};

use crate::pb::knowledge_service_client::KnowledgeServiceClient;
use crate::pb::ops_service_client::OpsServiceClient;
use crate::pb::{
    GetMetaRequest, GetMetaResponse, JobStatus, RecordKind, SearchForm, SearchRequest,
    SearchResponse, WatchJobsRequest, WatchJobsResponse,
};

use super::error::ApiError;
use super::url::normalize_grpc_url;

const MAX_GRPC_MESSAGE_BYTES: usize = 64 * 1024 * 1024;
const RPC_TIMEOUT: Duration = Duration::from_secs(10);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(30);
const KEEPALIVE_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_INITIAL_BACKOFF: Duration = Duration::from_millis(500);
const MAX_RECONNECT_BACKOFF: Duration = Duration::from_secs(10);

/// Active endpoint URL and Bearer token for the desktop gRPC client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectionConfig {
    pub grpc_url: String,
    pub token: String,
}

/// Summary counts returned by `OpsService.GetMeta`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StoreSummary {
    pub documents: i64,
    pub notes: i64,
    pub learnings: i64,
    pub candidate_learnings: i64,
    pub resources: i64,
    pub reviews: i64,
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
    pub branch_sync_enabled: bool,
    pub database_status: String,
    pub inference_status: String,
    pub stats: StoreSummary,
}

impl From<GetMetaResponse> for ServerMeta {
    fn from(resp: GetMetaResponse) -> Self {
        let stats = resp
            .stats
            .map(|s| StoreSummary {
                documents: s.documents,
                notes: s.notes,
                learnings: s.learnings,
                candidate_learnings: s.candidate_learnings,
                resources: s.resources,
                reviews: s.reviews,
            })
            .unwrap_or_default();
        Self {
            version: resp.version,
            public_url: resp.public_url,
            temporal_ui_url: resp.temporal_ui_url,
            inference_enabled: resp.inference_enabled,
            github_sync_enabled: resp.github_sync_enabled,
            temporal_enabled: resp.temporal_enabled,
            branch_sync_enabled: resp.branch_sync_enabled,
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
    Connected(ServerMeta),
    Reconnecting {
        attempt: u32,
        last_error: String,
    },
}

/// Record kind filter tabs in the Command Search palette.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum SearchKind {
    #[default]
    All,
    Doc,
    Note,
    GitHub,
    Learning,
    Resource,
}

impl SearchKind {
    /// Canonical tab ordering in the search overlay.
    pub const ALL_TABS: [Self; 6] = [
        Self::All,
        Self::Doc,
        Self::Note,
        Self::GitHub,
        Self::Learning,
        Self::Resource,
    ];

    /// Display label for tab buttons and kind badges.
    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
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
            Self::All => RecordKind::Unspecified,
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

/// Background job entry returned by `OpsService.WatchJobs`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JobItem {
    pub id: i64,
    pub job_type: String,
    pub target_kind: String,
    pub target_id: String,
    pub project: String,
    pub status: JobStatus,
    pub attempts: i32,
    pub last_error: String,
}

/// Job stream snapshot projected from `OpsService.WatchJobsResponse`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JobWatchSnapshot {
    pub jobs: Vec<JobItem>,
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
        let jobs = resp
            .jobs
            .into_iter()
            .map(|job| {
                let status = JobStatus::try_from(job.status).unwrap_or(JobStatus::Unspecified);
                JobItem {
                    id: job.id,
                    job_type: job.job_type,
                    target_kind: job.target_kind,
                    target_id: job.target_id,
                    project: job.project,
                    status,
                    attempts: job.attempts,
                    last_error: job.last_error,
                }
            })
            .collect();
        Self {
            jobs,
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
}

/// Owns a `WatchJobs` stream task and aborts it on drop.
pub struct JobWatchSubscription {
    pub receiver: Receiver<StreamEvent<JobWatchSnapshot>>,
    handle: tokio::task::JoinHandle<()>,
}

impl Drop for JobWatchSubscription {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

#[derive(Clone)]
struct BearerInterceptor {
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
struct ActiveConnection {
    channel: Channel,
    auth: BearerInterceptor,
}

/// Shared gRPC client global managing the background Tokio runtime and active channel.
pub struct GrpcClient {
    runtime: tokio::runtime::Runtime,
    active: Arc<RwLock<Option<ActiveConnection>>>,
}

impl Global for GrpcClient {}

impl GrpcClient {
    /// Initializes the dedicated multi-threaded Tokio runtime for desktop gRPC I/O.
    pub fn new() -> anyhow::Result<Self> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("krakozhia-grpc")
            .enable_all()
            .build()?;
        Ok(Self {
            runtime,
            active: Arc::new(RwLock::new(None)),
        })
    }

    /// Configures and stores the active gRPC channel and Bearer interceptor.
    pub fn configure(&self, cfg: &ConnectionConfig) -> Result<(), ApiError> {
        let conn = build_connection(cfg, self.runtime.handle())?;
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
    pub fn validate_connection(
        &self,
        cfg: ConnectionConfig,
    ) -> Receiver<Result<ServerMeta, ApiError>> {
        let (tx, rx) = async_channel::bounded(1);
        let handle = self.runtime.handle().clone();
        self.runtime.spawn(async move {
            let outcome = match build_connection(&cfg, &handle) {
                Ok(conn) => fetch_meta(conn).await,
                Err(err) => Err(err),
            };
            let _ = tx.send(outcome).await;
        });
        rx
    }

    /// Fetches live metadata from the configured server.
    pub fn get_meta(&self) -> Receiver<Result<ServerMeta, ApiError>> {
        let (tx, rx) = async_channel::bounded(1);
        let conn = self.snapshot_connection();
        self.runtime.spawn(async move {
            let outcome = match conn {
                Some(conn) => fetch_meta(conn).await,
                None => Err(ApiError::NotConfigured),
            };
            let _ = tx.send(outcome).await;
        });
        rx
    }

    /// Runs hybrid vector + text search over `KnowledgeService.Search`.
    pub fn search(&self, query: SearchQuery) -> Receiver<Result<SearchResult, ApiError>> {
        let (tx, rx) = async_channel::bounded(1);
        let conn = self.snapshot_connection();
        self.runtime.spawn(async move {
            let outcome = match conn {
                Some(conn) => run_search(conn, query).await,
                None => Err(ApiError::NotConfigured),
            };
            let _ = tx.send(outcome).await;
        });
        rx
    }

    /// Subscribes to `OpsService.WatchJobs` with exponential reconnect backoff (`500ms` to `10s`).
    pub fn watch_jobs(&self, poll_interval_seconds: i32) -> JobWatchSubscription {
        self.watch_jobs_with_backoff(poll_interval_seconds, DEFAULT_INITIAL_BACKOFF)
    }

    /// Subscribes to `OpsService.WatchJobs` using a custom initial reconnect backoff duration.
    pub fn watch_jobs_with_backoff(
        &self,
        poll_interval_seconds: i32,
        initial_backoff: Duration,
    ) -> JobWatchSubscription {
        let (tx, receiver) = async_channel::unbounded();
        let active = Arc::clone(&self.active);
        let handle = self.runtime.spawn(async move {
            watch_jobs_loop(active, poll_interval_seconds, initial_backoff, tx).await;
        });
        JobWatchSubscription { receiver, handle }
    }

    fn snapshot_connection(&self) -> Option<ActiveConnection> {
        self.active
            .read()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone()
    }
}

fn build_connection(
    cfg: &ConnectionConfig,
    runtime: &tokio::runtime::Handle,
) -> Result<ActiveConnection, ApiError> {
    let trimmed_token = cfg.token.trim();
    if trimmed_token.is_empty() {
        return Err(ApiError::InvalidToken("api token is required".to_string()));
    }
    let bearer = format!("Bearer {trimmed_token}");
    let header: MetadataValue<Ascii> = bearer
        .parse()
        .map_err(|err| ApiError::InvalidToken(format!("non-ascii token header: {err}")))?;
    let auth = BearerInterceptor { header };

    let target = normalize_grpc_url(&cfg.grpc_url)?;
    let mut endpoint = Endpoint::from_shared(target.uri)?
        .http2_keep_alive_interval(KEEPALIVE_INTERVAL)
        .keep_alive_timeout(KEEPALIVE_TIMEOUT)
        .keep_alive_while_idle(true)
        .connect_timeout(CONNECT_TIMEOUT);
    if target.use_tls {
        endpoint = endpoint.tls_config(ClientTlsConfig::new().with_native_roots())?;
    }
    let _enter = runtime.enter();
    let channel = endpoint.connect_lazy();
    Ok(ActiveConnection { channel, auth })
}

fn ops_client(
    conn: &ActiveConnection,
) -> OpsServiceClient<tonic::service::interceptor::InterceptedService<Channel, BearerInterceptor>> {
    OpsServiceClient::with_interceptor(conn.channel.clone(), conn.auth.clone())
        .accept_compressed(CompressionEncoding::Gzip)
        .send_compressed(CompressionEncoding::Gzip)
        .max_decoding_message_size(MAX_GRPC_MESSAGE_BYTES)
        .max_encoding_message_size(MAX_GRPC_MESSAGE_BYTES)
}

fn knowledge_client(
    conn: &ActiveConnection,
) -> KnowledgeServiceClient<
    tonic::service::interceptor::InterceptedService<Channel, BearerInterceptor>,
> {
    KnowledgeServiceClient::with_interceptor(conn.channel.clone(), conn.auth.clone())
        .accept_compressed(CompressionEncoding::Gzip)
        .send_compressed(CompressionEncoding::Gzip)
        .max_decoding_message_size(MAX_GRPC_MESSAGE_BYTES)
        .max_encoding_message_size(MAX_GRPC_MESSAGE_BYTES)
}

async fn fetch_meta(conn: ActiveConnection) -> Result<ServerMeta, ApiError> {
    let mut client = ops_client(&conn);
    let mut req = tonic::Request::new(GetMetaRequest {});
    req.set_timeout(RPC_TIMEOUT);
    let resp = client.get_meta(req).await?.into_inner();
    Ok(ServerMeta::from(resp))
}

async fn run_search(conn: ActiveConnection, query: SearchQuery) -> Result<SearchResult, ApiError> {
    let mut client = knowledge_client(&conn);
    let mut req = tonic::Request::new(SearchRequest {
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
    });
    req.set_timeout(RPC_TIMEOUT);
    let resp = client.search(req).await?.into_inner();
    Ok(SearchResult::from(resp))
}

async fn watch_jobs_loop(
    active: Arc<RwLock<Option<ActiveConnection>>>,
    poll_interval_seconds: i32,
    initial_backoff: Duration,
    tx: async_channel::Sender<StreamEvent<JobWatchSnapshot>>,
) {
    let mut backoff = initial_backoff.max(Duration::from_millis(10));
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

        let mut client = ops_client(&conn);
        let req = tonic::Request::new(WatchJobsRequest {
            project: String::new(),
            status: JobStatus::Unspecified as i32,
            limit: 50,
            poll_interval_seconds: poll_interval_seconds.max(1),
        });

        match client.watch_jobs(req).await {
            Ok(response) => {
                attempt = 0;
                backoff = initial_backoff.max(Duration::from_millis(10));
                if tx.send(StreamEvent::Connected).await.is_err() {
                    return;
                }
                let mut stream = response.into_inner();
                loop {
                    match stream.message().await {
                        Ok(Some(item)) => {
                            let snapshot = JobWatchSnapshot::from(item);
                            if tx.send(StreamEvent::Item(snapshot)).await.is_err() {
                                return;
                            }
                        }
                        Ok(None) => {
                            attempt = attempt.saturating_add(1);
                            if tx
                                .send(StreamEvent::Reconnecting {
                                    attempt,
                                    error: "job stream closed".to_string(),
                                })
                                .await
                                .is_err()
                            {
                                return;
                            }
                            break;
                        }
                        Err(status) => {
                            let err = ApiError::from(status);
                            attempt = attempt.saturating_add(1);
                            let retryable = err.is_retryable();
                            let message = err.to_string();
                            if tx
                                .send(StreamEvent::Reconnecting {
                                    attempt,
                                    error: message,
                                })
                                .await
                                .is_err()
                                || !retryable
                            {
                                return;
                            }
                            break;
                        }
                    }
                }
            }
            Err(status) => {
                let err = ApiError::from(status);
                attempt = attempt.saturating_add(1);
                let retryable = err.is_retryable();
                let message = err.to_string();
                if tx
                    .send(StreamEvent::Reconnecting {
                        attempt,
                        error: message,
                    })
                    .await
                    .is_err()
                    || !retryable
                {
                    return;
                }
            }
        }

        tokio::time::sleep(backoff).await;
        backoff = backoff.saturating_mul(2).min(MAX_RECONNECT_BACKOFF);
    }
}
