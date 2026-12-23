use std::time::Duration;

use tokio::sync::mpsc::{self, Receiver, Sender};
use tonic::codec::CompressionEncoding;
use tonic::transport::{Channel, Endpoint};

use crate::pb;
use crate::pb::ops_service_client::OpsServiceClient;
use crate::pb::review_service_client::ReviewServiceClient;
use crate::pb::watch_review_events_response::Payload as WatchPayload;
use crate::pb::watch_workspace_response::Payload as WorkspacePayload;
use crate::pb::workspace_service_client::WorkspaceServiceClient;

use super::error::ApiError;
use super::types::{
    CompareFileResult, CompareReviewFileParams, CreateReviewCommentParams, GetReviewParams,
    ListReviewsFilter, PromptsCatalog, ReviewAuditDetail, ReviewAuditRunPrompt, ReviewComment,
    ReviewDetail, ReviewFile, ReviewInfo, ReviewStreamItem, ReviewSummary, ServerMeta,
    StartReviewAuditParams, SubmitFixPlanParams, WorkspaceStreamItem,
};
use super::url::normalize_grpc_url;

const MAX_GRPC_MESSAGE_BYTES: usize = 64 * 1024 * 1024;
const RPC_TIMEOUT: Duration = Duration::from_secs(10);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(30);
const KEEPALIVE_TIMEOUT: Duration = Duration::from_secs(10);
const STREAM_CHANNEL_CAPACITY: usize = 64;

pub const DEFAULT_INITIAL_BACKOFF: Duration = Duration::from_millis(500);
pub const MAX_RECONNECT_BACKOFF: Duration = Duration::from_secs(10);
pub const STREAM_HEALTHY_RESET_AFTER: Duration = Duration::from_secs(5);

/// Reconnecting stream event emitted to the TUI runtime loop.
#[derive(Debug)]
pub enum StreamEvent<T> {
    Connected,
    Item(T),
    Reconnecting { attempt: u32, error: String },
    Failed(ApiError),
}

/// Owns a streaming RPC task and aborts it on drop.
pub struct StreamSubscription<T> {
    pub receiver: Receiver<StreamEvent<T>>,
    handle: tokio::task::JoinHandle<()>,
}

impl<T> Drop for StreamSubscription<T> {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

enum StreamFrame<T> {
    Skip,
    Item(T),
    TerminalItem(T),
}

struct StreamBackoff {
    initial: Duration,
    healthy_reset_after: Duration,
}

impl StreamBackoff {
    const fn default_config() -> Self {
        Self {
            initial: DEFAULT_INITIAL_BACKOFF,
            healthy_reset_after: STREAM_HEALTHY_RESET_AFTER,
        }
    }
}

/// Computes the next exponential reconnect backoff capped at `max`.
pub fn next_backoff(current: Duration, max: Duration) -> Duration {
    current.saturating_mul(2).min(max)
}

fn rpc_request<R>(msg: R) -> tonic::Request<R> {
    let mut req = tonic::Request::new(msg);
    req.set_timeout(RPC_TIMEOUT);
    req
}

macro_rules! configure_grpc_client {
    ($fn_name:ident -> $client_ty:ident) => {
        fn $fn_name(channel: &Channel) -> $client_ty<Channel> {
            $client_ty::new(channel.clone())
                .accept_compressed(CompressionEncoding::Gzip)
                .send_compressed(CompressionEncoding::Gzip)
                .max_decoding_message_size(MAX_GRPC_MESSAGE_BYTES)
                .max_encoding_message_size(MAX_GRPC_MESSAGE_BYTES)
        }
    };
}

configure_grpc_client!(ops_client -> OpsServiceClient);
configure_grpc_client!(workspace_client -> WorkspaceServiceClient);
configure_grpc_client!(review_client -> ReviewServiceClient);

/// Plaintext gRPC client with gzip compression and automatic stream reconnect.
#[derive(Clone)]
pub struct ApiClient {
    channel: Channel,
}

impl ApiClient {
    /// Connects lazily to a plaintext gRPC endpoint with HTTP/2 keepalive enabled.
    pub fn connect(grpc_url: &str) -> Result<Self, ApiError> {
        let uri = normalize_grpc_url(grpc_url)?;
        let channel = Endpoint::from_shared(uri)?
            .http2_keep_alive_interval(KEEPALIVE_INTERVAL)
            .keep_alive_timeout(KEEPALIVE_TIMEOUT)
            .keep_alive_while_idle(true)
            .connect_timeout(CONNECT_TIMEOUT)
            .connect_lazy();
        Ok(Self { channel })
    }

    pub async fn get_meta(&self) -> Result<ServerMeta, ApiError> {
        let mut client = ops_client(&self.channel);
        let resp = client
            .get_meta(rpc_request(pb::GetMetaRequest {}))
            .await?
            .into_inner();
        Ok(ServerMeta::from(resp))
    }

    pub async fn get_prompts(&self) -> Result<PromptsCatalog, ApiError> {
        let mut client = ops_client(&self.channel);
        let resp = client
            .get_prompts(rpc_request(pb::GetPromptsRequest {}))
            .await?
            .into_inner();
        Ok(PromptsCatalog::from(resp))
    }

    pub fn watch_workspace(
        &self,
        req: pb::WatchWorkspaceRequest,
    ) -> StreamSubscription<WorkspaceStreamItem> {
        self.spawn_watch_stream(
            StreamBackoff::default_config(),
            "workspace stream closed",
            move |channel| async move {
                let mut client = workspace_client(&channel);
                Ok(client
                    .watch_workspace(tonic::Request::new(req))
                    .await?
                    .into_inner())
            },
            |resp: pb::WatchWorkspaceResponse| match resp.payload {
                Some(WorkspacePayload::Snapshot(snap)) => {
                    StreamFrame::Item(WorkspaceStreamItem::Snapshot(Box::new(snap)))
                }
                Some(WorkspacePayload::Delta(delta)) => {
                    StreamFrame::Item(WorkspaceStreamItem::Delta(Box::new(delta)))
                }
                None => StreamFrame::Skip,
            },
        )
    }

    pub fn watch_review_events(&self, review_id: String) -> StreamSubscription<ReviewStreamItem> {
        self.watch_review_events_with_backoff(review_id, StreamBackoff::default_config())
    }

    fn watch_review_events_with_backoff(
        &self,
        review_id: String,
        backoff: StreamBackoff,
    ) -> StreamSubscription<ReviewStreamItem> {
        self.spawn_watch_stream(
            backoff,
            "review event stream closed",
            move |channel| {
                let review_id = review_id.clone();
                async move {
                    let mut client = review_client(&channel);
                    let req = tonic::Request::new(pb::WatchReviewEventsRequest {
                        review_id,
                        role: pb::StreamRole::Viewer as i32,
                        after_comment: 0,
                        ignore_approved: false,
                        ignore_approved_revision: 0,
                    });
                    Ok(client.watch_review_events(req).await?.into_inner())
                }
            },
            |msg: pb::WatchReviewEventsResponse| match msg.payload {
                Some(WatchPayload::InitialState(init)) => {
                    StreamFrame::Item(ReviewStreamItem::InitialState(init.into()))
                }
                Some(WatchPayload::Event(ev)) => {
                    let is_deleted = ev.event == "review.deleted";
                    let item = ReviewStreamItem::Event(Box::new(ev.into()));
                    if is_deleted {
                        StreamFrame::TerminalItem(item)
                    } else {
                        StreamFrame::Item(item)
                    }
                }
                None => StreamFrame::Skip,
            },
        )
    }

    pub async fn list_reviews(
        &self,
        filter: ListReviewsFilter,
    ) -> Result<Vec<ReviewSummary>, ApiError> {
        let mut client = review_client(&self.channel);
        let resp = client
            .list_reviews(rpc_request(pb::ListReviewsRequest {
                project: filter.project,
                status: filter.status as i32,
                all_statuses: filter.all_statuses,
                limit: filter.limit,
            }))
            .await?
            .into_inner();
        Ok(resp.reviews.into_iter().map(Into::into).collect())
    }

    pub async fn get_review(&self, params: GetReviewParams) -> Result<ReviewDetail, ApiError> {
        let mut client = review_client(&self.channel);
        let resp = client
            .get_review(rpc_request(pb::GetReviewRequest {
                review_id: params.review_id,
                revision: params.revision,
                files_mode: params.files_mode as i32,
                compare_revision: params.compare_revision,
            }))
            .await?
            .into_inner();
        Ok(ReviewDetail::from(resp))
    }

    pub async fn get_review_file(
        &self,
        review_id: &str,
        file_id: i64,
    ) -> Result<ReviewFile, ApiError> {
        let mut client = review_client(&self.channel);
        let resp = client
            .get_review_file(rpc_request(pb::GetReviewFileRequest {
                review_id: review_id.to_string(),
                file_id,
            }))
            .await?
            .into_inner();
        Ok(resp.file.map(Into::into).unwrap_or_default())
    }

    pub async fn compare_review_file(
        &self,
        params: CompareReviewFileParams,
    ) -> Result<CompareFileResult, ApiError> {
        let mut client = review_client(&self.channel);
        let resp = client
            .compare_review_file(rpc_request(pb::CompareReviewFileRequest {
                review_id: params.review_id,
                base_revision: params.base_revision,
                head_revision: params.head_revision,
                path: params.path,
            }))
            .await?
            .into_inner();
        Ok(CompareFileResult::from(resp))
    }

    pub async fn set_review_file_viewed(
        &self,
        review_id: &str,
        file_id: i64,
        viewed: bool,
    ) -> Result<bool, ApiError> {
        let mut client = review_client(&self.channel);
        let resp = client
            .set_review_file_viewed(rpc_request(pb::SetReviewFileViewedRequest {
                review_id: review_id.to_string(),
                file_id,
                viewed,
            }))
            .await?
            .into_inner();
        Ok(resp.viewed)
    }

    pub async fn update_review_status(
        &self,
        review_id: &str,
        status: pb::ReviewStatus,
        expected_revision: i32,
    ) -> Result<ReviewInfo, ApiError> {
        let mut client = review_client(&self.channel);
        let resp = client
            .update_review_status(rpc_request(pb::UpdateReviewStatusRequest {
                review_id: review_id.to_string(),
                status: status as i32,
                expected_revision,
            }))
            .await?
            .into_inner();
        Ok(resp.review.map(Into::into).unwrap_or_default())
    }

    pub async fn delete_review(&self, review_id: &str) -> Result<String, ApiError> {
        let mut client = review_client(&self.channel);
        let resp = client
            .delete_review(rpc_request(pb::DeleteReviewRequest {
                review_id: review_id.to_string(),
            }))
            .await?
            .into_inner();
        Ok(resp.deleted)
    }

    pub async fn create_review_comment(
        &self,
        params: CreateReviewCommentParams,
    ) -> Result<ReviewComment, ApiError> {
        let mut client = review_client(&self.channel);
        let resp = client
            .create_review_comment(rpc_request(pb::CreateReviewCommentRequest {
                review_id: params.review_id,
                revision: params.revision,
                parent_id: params.parent_id,
                file_path: params.file_path,
                side: params.side as i32,
                start_line: params.start_line,
                end_line: params.end_line,
                code_snippet: params.code_snippet,
                body: params.body,
                references: params.references.into_iter().map(Into::into).collect(),
            }))
            .await?
            .into_inner();
        Ok(resp.comment.map(Into::into).unwrap_or_default())
    }

    pub async fn update_review_comment_status(
        &self,
        review_id: &str,
        comment_id: i64,
        status: pb::CommentStatus,
    ) -> Result<ReviewComment, ApiError> {
        let mut client = review_client(&self.channel);
        let resp = client
            .update_review_comment_status(rpc_request(pb::UpdateReviewCommentStatusRequest {
                review_id: review_id.to_string(),
                comment_id,
                status: status as i32,
            }))
            .await?
            .into_inner();
        Ok(resp.comment.map(Into::into).unwrap_or_default())
    }

    pub async fn start_review_audit(
        &self,
        params: StartReviewAuditParams,
    ) -> Result<ReviewAuditDetail, ApiError> {
        let mut client = review_client(&self.channel);
        let resp = client
            .start_review_audit(rpc_request(pb::StartReviewAuditRequest {
                review_id: params.review_id,
                revision: params.revision,
                mode: params.mode as i32,
                base_revision: params.base_revision,
                reviewers: params.reviewers,
            }))
            .await?
            .into_inner();
        Ok(resp.audit.map(Into::into).unwrap_or_default())
    }

    pub async fn cancel_review_audit(
        &self,
        review_id: &str,
        audit_id: &str,
        reason: &str,
    ) -> Result<ReviewAuditDetail, ApiError> {
        let mut client = review_client(&self.channel);
        let resp = client
            .cancel_review_audit(rpc_request(pb::CancelReviewAuditRequest {
                review_id: review_id.to_string(),
                audit_id: audit_id.to_string(),
                reason: reason.to_string(),
            }))
            .await?
            .into_inner();
        Ok(resp.audit.map(Into::into).unwrap_or_default())
    }

    pub async fn retry_review_audit_run(
        &self,
        review_id: &str,
        audit_id: &str,
        node_key: &str,
        reviewer: &str,
    ) -> Result<ReviewAuditDetail, ApiError> {
        let mut client = review_client(&self.channel);
        let resp = client
            .retry_review_audit_run(rpc_request(pb::RetryReviewAuditRunRequest {
                review_id: review_id.to_string(),
                audit_id: audit_id.to_string(),
                reviewer: reviewer.to_string(),
                node_key: node_key.to_string(),
            }))
            .await?
            .into_inner();
        Ok(resp.audit.map(Into::into).unwrap_or_default())
    }

    pub async fn get_review_audit_prompts(
        &self,
        review_id: &str,
        audit_id: &str,
    ) -> Result<Vec<ReviewAuditRunPrompt>, ApiError> {
        let mut client = review_client(&self.channel);
        let resp = client
            .get_review_audit_prompts(rpc_request(pb::GetReviewAuditPromptsRequest {
                review_id: review_id.to_string(),
                audit_id: audit_id.to_string(),
            }))
            .await?
            .into_inner();
        Ok(resp.prompts.into_iter().map(Into::into).collect())
    }

    pub async fn ask_review_finding(
        &self,
        review_id: &str,
        audit_id: &str,
        finding_id: i64,
        body_md: &str,
    ) -> Result<ReviewAuditDetail, ApiError> {
        let mut client = review_client(&self.channel);
        let resp = client
            .ask_review_finding(rpc_request(pb::AskReviewFindingRequest {
                review_id: review_id.to_string(),
                audit_id: audit_id.to_string(),
                finding_id,
                body_md: body_md.to_string(),
            }))
            .await?
            .into_inner();
        Ok(resp.audit.map(Into::into).unwrap_or_default())
    }

    pub async fn set_review_finding_decision(
        &self,
        review_id: &str,
        audit_id: &str,
        finding_id: i64,
        decision: pb::FindingFixDecision,
    ) -> Result<ReviewAuditDetail, ApiError> {
        let mut client = review_client(&self.channel);
        let resp = client
            .set_review_finding_decision(rpc_request(pb::SetReviewFindingDecisionRequest {
                review_id: review_id.to_string(),
                audit_id: audit_id.to_string(),
                finding_id,
                decision: decision as i32,
            }))
            .await?
            .into_inner();
        Ok(resp.audit.map(Into::into).unwrap_or_default())
    }

    pub async fn stage_confirmed_findings(
        &self,
        review_id: &str,
        audit_id: &str,
    ) -> Result<ReviewAuditDetail, ApiError> {
        let mut client = review_client(&self.channel);
        let resp = client
            .stage_confirmed_findings(rpc_request(pb::StageConfirmedFindingsRequest {
                review_id: review_id.to_string(),
                audit_id: audit_id.to_string(),
            }))
            .await?
            .into_inner();
        Ok(resp.audit.map(Into::into).unwrap_or_default())
    }

    pub async fn submit_review_fix_plan(
        &self,
        params: SubmitFixPlanParams,
    ) -> Result<ReviewAuditDetail, ApiError> {
        let mut client = review_client(&self.channel);
        let resp = client
            .submit_review_fix_plan(rpc_request(pb::SubmitReviewFixPlanRequest {
                review_id: params.review_id,
                audit_id: params.audit_id,
                approved_finding_ids: params.approved_finding_ids,
                use_queued: params.use_queued,
            }))
            .await?
            .into_inner();
        Ok(resp.audit.map(Into::into).unwrap_or_default())
    }

    fn spawn_watch_stream<T, M, OpenFut, OpenFn, MapFn>(
        &self,
        backoff: StreamBackoff,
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
        OpenFn: Fn(Channel) -> OpenFut + Send + Sync + 'static,
        MapFn: Fn(M) -> StreamFrame<T> + Send + 'static,
    {
        let (tx, receiver) = mpsc::channel(STREAM_CHANNEL_CAPACITY);
        let channel = self.channel.clone();
        let handle = tokio::spawn(async move {
            run_watch_stream_loop(channel, backoff, closed_error, open_stream, map_message, tx)
                .await;
        });
        StreamSubscription { receiver, handle }
    }
}

struct RetryState {
    initial: Duration,
    healthy_reset_after: Duration,
    backoff: Duration,
    attempt: u32,
}

impl RetryState {
    fn new(cfg: StreamBackoff) -> Self {
        let initial = cfg
            .initial
            .clamp(Duration::from_millis(10), MAX_RECONNECT_BACKOFF);
        Self {
            initial,
            healthy_reset_after: cfg.healthy_reset_after,
            backoff: initial,
            attempt: 0,
        }
    }

    fn reset_if_healthy(&mut self, connected_at: Option<tokio::time::Instant>) {
        if connected_at.is_some_and(|started| started.elapsed() >= self.healthy_reset_after) {
            self.attempt = 0;
            self.backoff = self.initial;
        }
    }

    fn advance_backoff(&mut self) {
        self.backoff = next_backoff(self.backoff, MAX_RECONNECT_BACKOFF);
    }
}

async fn run_watch_stream_loop<T, M, OpenFut, OpenFn, MapFn>(
    channel: Channel,
    backoff_cfg: StreamBackoff,
    closed_error: &'static str,
    open_stream: OpenFn,
    map_message: MapFn,
    tx: Sender<StreamEvent<T>>,
) where
    T: Send + 'static,
    M: Send + 'static,
    OpenFut:
        std::future::Future<Output = Result<tonic::Streaming<M>, tonic::Status>> + Send + 'static,
    OpenFn: Fn(Channel) -> OpenFut + Send + Sync + 'static,
    MapFn: Fn(M) -> StreamFrame<T> + Send + 'static,
{
    let mut retry = RetryState::new(backoff_cfg);

    loop {
        if tx.is_closed() {
            return;
        }

        match open_stream(channel.clone()).await {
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
                            retry.reset_if_healthy(connected_at);
                            retry.attempt = retry.attempt.saturating_add(1);
                            if tx
                                .send(StreamEvent::Reconnecting {
                                    attempt: retry.attempt,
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
                            retry.reset_if_healthy(connected_at);
                            if !emit_stream_error(&tx, &mut retry.attempt, status).await {
                                return;
                            }
                            break;
                        }
                    }
                }
            }
            Err(status) => {
                if !emit_stream_error(&tx, &mut retry.attempt, status).await {
                    return;
                }
            }
        }

        tokio::select! {
            _ = tx.closed() => return,
            _ = tokio::time::sleep(retry.backoff) => {}
        }
        retry.advance_backoff();
    }
}

async fn emit_stream_error<T>(
    tx: &Sender<StreamEvent<T>>,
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
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use tokio::sync::watch;

    use super::*;

    #[test]
    fn next_backoff_doubles_until_max() {
        let mut backoff = DEFAULT_INITIAL_BACKOFF;
        let expected_ms = [1000, 2000, 4000, 8000, 10_000, 10_000];
        for expected in expected_ms {
            backoff = next_backoff(backoff, MAX_RECONNECT_BACKOFF);
            assert_eq!(backoff, Duration::from_millis(expected));
        }
    }

    enum ScriptedAttempt {
        OpenErr(tonic::Status),
        Frames(Vec<Result<pb::WatchReviewEventsResponse, tonic::Status>>),
        GatedFrames {
            frames: Vec<Result<pb::WatchReviewEventsResponse, tonic::Status>>,
            close: tokio::sync::oneshot::Receiver<()>,
        },
    }

    struct ScriptedReviewSvc {
        attempts: Arc<Mutex<VecDeque<ScriptedAttempt>>>,
        connects: Arc<AtomicUsize>,
        shutdown: watch::Receiver<bool>,
    }

    #[tonic::async_trait]
    impl pb::review_service_server::ReviewService for ScriptedReviewSvc {
        async fn watch_review_events(
            &self,
            request: tonic::Request<pb::WatchReviewEventsRequest>,
        ) -> Result<
            tonic::Response<tonic::codegen::BoxStream<pb::WatchReviewEventsResponse>>,
            tonic::Status,
        > {
            assert_eq!(
                request.into_inner().role,
                pb::StreamRole::Viewer as i32,
                "watch_review_events must subscribe as viewer"
            );
            self.connects.fetch_add(1, Ordering::SeqCst);
            let next = self.attempts.lock().expect("lock attempts").pop_front();
            match next {
                Some(ScriptedAttempt::OpenErr(status)) => Err(status),
                Some(ScriptedAttempt::Frames(frames)) => {
                    let (tx, rx) = tokio::sync::mpsc::channel(16);
                    tokio::spawn(async move {
                        for frame in frames {
                            if tx.send(frame).await.is_err() {
                                break;
                            }
                        }
                    });
                    Ok(tonic::Response::new(Box::pin(
                        tokio_stream::wrappers::ReceiverStream::new(rx),
                    )))
                }
                Some(ScriptedAttempt::GatedFrames { frames, close }) => {
                    let (tx, rx) = tokio::sync::mpsc::channel(16);
                    tokio::spawn(async move {
                        for frame in frames {
                            if tx.send(frame).await.is_err() {
                                return;
                            }
                        }
                        let _ = close.await;
                    });
                    Ok(tonic::Response::new(Box::pin(
                        tokio_stream::wrappers::ReceiverStream::new(rx),
                    )))
                }
                None => {
                    let (tx, rx) = tokio::sync::mpsc::channel(1);
                    let mut shutdown = self.shutdown.clone();
                    tokio::spawn(async move {
                        let _keep = tx;
                        let _ = shutdown.wait_for(|&stopped| stopped).await;
                    });
                    Ok(tonic::Response::new(Box::pin(
                        tokio_stream::wrappers::ReceiverStream::new(rx),
                    )))
                }
            }
        }
    }

    struct ScriptedServer {
        url: String,
        connects: Arc<AtomicUsize>,
        shutdown_tx: watch::Sender<bool>,
        join: Option<tokio::task::JoinHandle<()>>,
    }

    impl ScriptedServer {
        async fn start(attempts: Vec<ScriptedAttempt>) -> Self {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind listener");
            let addr = listener.local_addr().expect("listener addr");
            let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
            let connects = Arc::new(AtomicUsize::new(0));
            let svc = ScriptedReviewSvc {
                attempts: Arc::new(Mutex::new(VecDeque::from(attempts))),
                connects: Arc::clone(&connects),
                shutdown: shutdown_rx.clone(),
            };
            let incoming = tokio_stream::wrappers::TcpListenerStream::new(listener);
            let server = pb::review_service_server::ReviewServiceServer::new(svc)
                .accept_compressed(tonic::codec::CompressionEncoding::Gzip)
                .send_compressed(tonic::codec::CompressionEncoding::Gzip);
            let join = tokio::spawn(async move {
                let _ = tonic::transport::Server::builder()
                    .add_service(server)
                    .serve_with_incoming_shutdown(incoming, async move {
                        let _ = shutdown_rx.wait_for(|&stopped| stopped).await;
                    })
                    .await;
            });
            Self {
                url: format!("grpc://127.0.0.1:{}", addr.port()),
                connects,
                shutdown_tx,
                join: Some(join),
            }
        }
    }

    impl Drop for ScriptedServer {
        fn drop(&mut self) {
            let _ = self.shutdown_tx.send(true);
            if let Some(join) = self.join.take() {
                join.abort();
            }
        }
    }

    fn pb_initial_state(rev: i32) -> pb::WatchReviewEventsResponse {
        pb::WatchReviewEventsResponse {
            payload: Some(pb::watch_review_events_response::Payload::InitialState(
                pb::ReviewInitialState {
                    review_id: "rev_1".to_string(),
                    review_status: pb::ReviewStatus::Open as i32,
                    current_revision: rev,
                    agent_status: pb::AgentPresenceStatus::Listening as i32,
                    watchers: 1,
                    replying_comment_id: 0,
                },
            )),
        }
    }

    fn pb_review_event(event: &str) -> pb::WatchReviewEventsResponse {
        pb::WatchReviewEventsResponse {
            payload: Some(pb::watch_review_events_response::Payload::Event(
                pb::ReviewEvent {
                    event: event.to_string(),
                    review_id: "rev_1".to_string(),
                    revision: 1,
                    ..Default::default()
                },
            )),
        }
    }

    #[tokio::test]
    async fn watch_review_events_increments_attempt_on_immediate_eof() {
        let server = ScriptedServer::start(vec![
            ScriptedAttempt::Frames(Vec::new()),
            ScriptedAttempt::Frames(vec![Ok(pb_initial_state(1))]),
        ])
        .await;
        let client = ApiClient::connect(&server.url).expect("connect client");
        let mut sub = client.watch_review_events_with_backoff(
            "rev_1".to_string(),
            StreamBackoff {
                initial: Duration::from_millis(15),
                healthy_reset_after: STREAM_HEALTHY_RESET_AFTER,
            },
        );
        let e0 = sub.receiver.recv().await.expect("e0");
        let e1 = sub.receiver.recv().await.expect("e1");
        let e2 = sub.receiver.recv().await.expect("e2");
        let e3 = sub.receiver.recv().await.expect("e3");
        assert!(matches!(e0, StreamEvent::Reconnecting { attempt: 1, .. }));
        assert!(matches!(e1, StreamEvent::Connected));
        assert!(matches!(
            e2,
            StreamEvent::Item(ReviewStreamItem::InitialState(_))
        ));
        assert!(matches!(e3, StreamEvent::Reconnecting { attempt: 2, .. }));
    }

    #[tokio::test]
    async fn watch_review_events_resets_backoff_only_after_healthy_window() {
        let (close_tx, close_rx) = tokio::sync::oneshot::channel();
        let server = ScriptedServer::start(vec![
            ScriptedAttempt::Frames(Vec::new()),
            ScriptedAttempt::GatedFrames {
                frames: vec![
                    Ok(pb_initial_state(1)),
                    Ok(pb_review_event("comment.created")),
                ],
                close: close_rx,
            },
        ])
        .await;
        let client = ApiClient::connect(&server.url).expect("connect client");
        let mut sub = client.watch_review_events_with_backoff(
            "rev_1".to_string(),
            StreamBackoff {
                initial: Duration::from_millis(15),
                healthy_reset_after: Duration::from_millis(20),
            },
        );
        let e0 = sub.receiver.recv().await.expect("e0");
        let e1 = sub.receiver.recv().await.expect("e1");
        let e2 = sub.receiver.recv().await.expect("e2");
        let e3 = sub.receiver.recv().await.expect("e3");
        // Keep the stream open past healthy_reset_after after Connected is observed.
        tokio::time::sleep(Duration::from_millis(50)).await;
        let _ = close_tx.send(());
        let e4 = sub.receiver.recv().await.expect("e4");
        assert!(matches!(e0, StreamEvent::Reconnecting { attempt: 1, .. }));
        assert!(matches!(e1, StreamEvent::Connected));
        assert!(matches!(
            e2,
            StreamEvent::Item(ReviewStreamItem::InitialState(_))
        ));
        assert!(matches!(
            e3,
            StreamEvent::Item(ReviewStreamItem::Event(ref ev)) if ev.event == "comment.created"
        ));
        assert!(matches!(e4, StreamEvent::Reconnecting { attempt: 1, .. }));
    }

    #[tokio::test]
    async fn watch_review_events_stops_on_terminal_delete_and_skips_empty() {
        let server = ScriptedServer::start(vec![
            ScriptedAttempt::Frames(vec![
                Ok(pb::WatchReviewEventsResponse { payload: None }),
                Ok(pb_review_event("review.deleted")),
                Ok(pb_review_event("comment.created")),
            ]),
            ScriptedAttempt::Frames(Vec::new()),
        ])
        .await;
        let client = ApiClient::connect(&server.url).expect("connect client");
        let mut sub = client.watch_review_events_with_backoff(
            "rev_1".to_string(),
            StreamBackoff {
                initial: Duration::from_millis(15),
                healthy_reset_after: STREAM_HEALTHY_RESET_AFTER,
            },
        );
        let mut events = Vec::new();
        while let Some(ev) = sub.receiver.recv().await {
            events.push(ev);
        }
        assert_eq!(events.len(), 2);
        assert!(matches!(events[0], StreamEvent::Connected));
        assert!(matches!(
            &events[1],
            StreamEvent::Item(ReviewStreamItem::Event(ev)) if ev.event == "review.deleted"
        ));
        assert_eq!(server.connects.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn watch_review_events_stops_on_non_retryable_status() {
        let server = ScriptedServer::start(vec![
            ScriptedAttempt::OpenErr(tonic::Status::not_found("missing review")),
            ScriptedAttempt::Frames(Vec::new()),
        ])
        .await;
        let client = ApiClient::connect(&server.url).expect("connect client");
        let mut sub = client.watch_review_events_with_backoff(
            "rev_1".to_string(),
            StreamBackoff {
                initial: Duration::from_millis(15),
                healthy_reset_after: STREAM_HEALTHY_RESET_AFTER,
            },
        );
        let mut events = Vec::new();
        while let Some(ev) = sub.receiver.recv().await {
            events.push(ev);
        }
        assert_eq!(events.len(), 1);
        assert!(matches!(
            &events[0],
            StreamEvent::Failed(ApiError::Status {
                code: tonic::Code::NotFound,
                ..
            })
        ));
        assert_eq!(server.connects.load(Ordering::SeqCst), 1);
    }
}
