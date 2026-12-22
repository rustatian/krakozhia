use std::sync::{Arc, RwLock};
use std::time::Duration;

use async_channel::Receiver;
use gpui::Global;
use tonic::codec::CompressionEncoding;
use tonic::metadata::{Ascii, MetadataValue};
use tonic::transport::{Channel, ClientTlsConfig, Endpoint};

use crate::pb::ops_service_client::OpsServiceClient;
use crate::pb::review_service_client::ReviewServiceClient;
use crate::pb::workspace_service_client::WorkspaceServiceClient;
use crate::pb::{
    GetMetaRequest, GetMetaResponse, StoreStats, WatchWorkspaceRequest, WatchWorkspaceResponse,
    WorkspaceDelta, WorkspaceSnapshot, watch_workspace_response,
};

use super::error::ApiError;
use super::url::normalize_grpc_url;

const MAX_GRPC_MESSAGE_BYTES: usize = 64 * 1024 * 1024;
const RPC_TIMEOUT: Duration = Duration::from_secs(10);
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
    pub reviews: i64,
}

impl From<StoreStats> for StoreSummary {
    fn from(s: StoreStats) -> Self {
        Self { reviews: s.reviews }
    }
}

/// Server metadata returned by `OpsService.GetMeta`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServerMeta {
    pub version: String,
    pub public_url: String,
    pub temporal_ui_url: String,
    pub temporal_enabled: bool,
    pub database_status: String,
    pub stats: Option<StoreSummary>,
}

impl From<GetMetaResponse> for ServerMeta {
    fn from(resp: GetMetaResponse) -> Self {
        let stats = resp.stats.map(StoreSummary::from);
        Self {
            version: resp.version,
            public_url: resp.public_url,
            temporal_ui_url: resp.temporal_ui_url,
            temporal_enabled: resp.temporal_enabled,
            database_status: resp.database_status,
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
configure_grpc_client!(pub(crate) fn workspace_client -> WorkspaceServiceClient);
configure_grpc_client!(pub(crate) fn ops_client -> OpsServiceClient);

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
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    use gpui::TestAppContext;
    use tonic::service::Interceptor as _;

    use super::*;
    use crate::pb::StoreStats;
    use crate::test_support::TEST_BEARER_TOKEN;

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
}
