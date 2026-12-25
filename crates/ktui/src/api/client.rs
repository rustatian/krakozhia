use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::time::Duration;

use eventsource_stream::{Event as SseEvent, Eventsource as _};
use futures_util::StreamExt as _;
use krakozhia_api::error::ErrorEnvelope;
use krakozhia_api::events::{ReviewEvent, ReviewInitialState, WorkspaceDelta, WorkspaceSnapshot};
use krakozhia_api::secrets::redact_error;
use krakozhia_api::types::{
    MAX_HTTP_BODY_BYTES, Review, ReviewAuditDetailResponse, ReviewDetail, ReviewStatus,
    ReviewSummary, SubmitFixPlanRequest, UpdateReviewStatusRequest,
};
use krakozhia_api::url::encode_path_segment;
use reqwest::{Client, Response, StatusCode};
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::sync::mpsc::{self, Receiver, Sender};

use super::error::ApiError;
use super::types::{
    GetReviewParams, ListReviewsFilter, ReviewStreamItem, SubmitFixPlanParams, WorkspaceRequest,
    WorkspaceStreamItem,
};
use super::url::normalize_server_url;

const RPC_TIMEOUT: Duration = Duration::from_secs(10);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const TCP_KEEPALIVE: Duration = Duration::from_secs(30);
const STREAM_CHANNEL_CAPACITY: usize = 64;
const MAX_ERROR_CHARS: usize = 512;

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

/// Owns a streaming SSE task and aborts it on drop.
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

#[derive(Serialize)]
struct CancelAuditBody<'a> {
    reason: &'a str,
}

/// Async HTTP/JSON and SSE client with gzip compression and automatic stream reconnect.
#[derive(Clone)]
pub struct ApiClient {
    base_url: String,
    http: Client,
    stream_http: Client,
}

impl ApiClient {
    /// Creates an HTTP/SSE client targeting a validated `http://` or `https://` endpoint.
    pub fn connect(server_url: &str) -> Result<Self, ApiError> {
        let base_url = normalize_server_url(server_url)?;
        let http = Client::builder().gzip(true).timeout(RPC_TIMEOUT).build()?;
        let stream_http = Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .tcp_keepalive(TCP_KEEPALIVE)
            .build()?;
        Ok(Self {
            base_url,
            http,
            stream_http,
        })
    }

    pub fn watch_workspace(
        &self,
        req: WorkspaceRequest,
    ) -> StreamSubscription<WorkspaceStreamItem> {
        let url = append_query_params(
            &format!("{}/api/v1/workspace/events", self.base_url),
            &[
                ("reviews_limit", req.reviews_limit.to_string()),
                ("activity_limit", req.activity_limit.to_string()),
            ],
        );
        self.spawn_sse_stream(
            url,
            StreamBackoff::default_config(),
            "workspace stream closed",
            map_workspace_sse_event,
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
        let url = append_query_params(
            &format!(
                "{}/api/v1/reviews/{}/events",
                self.base_url,
                encode_path_segment(&review_id)
            ),
            &[("role", "viewer".to_string())],
        );
        self.spawn_sse_stream(
            url,
            backoff,
            "review event stream closed",
            map_review_sse_event,
        )
    }

    pub async fn list_reviews(
        &self,
        filter: ListReviewsFilter,
    ) -> Result<Vec<ReviewSummary>, ApiError> {
        if filter.status.is_none() {
            let (open, changes, draft, approved, archived) = tokio::try_join!(
                self.fetch_reviews(&filter.project, Some(ReviewStatus::Open), filter.limit),
                self.fetch_reviews(
                    &filter.project,
                    Some(ReviewStatus::ChangesRequested),
                    filter.limit,
                ),
                self.fetch_reviews(&filter.project, Some(ReviewStatus::Draft), filter.limit),
                self.fetch_reviews(&filter.project, Some(ReviewStatus::Approved), filter.limit),
                async {
                    if filter.all_statuses {
                        self.fetch_reviews(
                            &filter.project,
                            Some(ReviewStatus::Archived),
                            filter.limit,
                        )
                        .await
                    } else {
                        Ok(Vec::new())
                    }
                },
            )?;
            let cap = open.len() + changes.len() + draft.len() + approved.len() + archived.len();
            let mut by_id: HashMap<String, ReviewSummary> = HashMap::with_capacity(cap);
            for row in open
                .into_iter()
                .chain(changes)
                .chain(draft)
                .chain(approved)
                .chain(archived)
            {
                match by_id.entry(row.review.id.clone()) {
                    Entry::Vacant(slot) => {
                        slot.insert(row);
                    }
                    Entry::Occupied(mut slot) => {
                        let cur = slot.get();
                        if (row.review.updated_at, row.review.current_revision)
                            > (cur.review.updated_at, cur.review.current_revision)
                        {
                            slot.insert(row);
                        }
                    }
                }
            }
            let mut combined: Vec<ReviewSummary> = by_id.into_values().collect();
            combined.sort_by(crate::api::cmp_review_summary_desc);
            if filter.limit > 0 {
                combined.truncate(filter.limit as usize);
            }
            return Ok(combined);
        }
        self.fetch_reviews(&filter.project, filter.status, filter.limit)
            .await
    }

    async fn fetch_reviews(
        &self,
        project: &str,
        status: Option<ReviewStatus>,
        limit: i64,
    ) -> Result<Vec<ReviewSummary>, ApiError> {
        let mut query = Vec::new();
        let trimmed_project = project.trim();
        if !trimmed_project.is_empty() {
            query.push(("project", trimmed_project.to_string()));
        }
        if let Some(st) = status {
            query.push(("status", st.as_str().to_string()));
        }
        if limit > 0 {
            query.push(("limit", limit.to_string()));
        }
        let url = append_query_params(&format!("{}/api/v1/reviews", self.base_url), &query);
        let resp = self.http.get(url).send().await?;
        decode_bounded_json(resp).await
    }

    pub async fn get_review(&self, params: GetReviewParams) -> Result<ReviewDetail, ApiError> {
        let mut query = vec![(
            "include_files",
            if params.include_files {
                "true"
            } else {
                "false"
            }
            .to_string(),
        )];
        if params.revision > 0 {
            query.push(("revision", params.revision.to_string()));
        }
        let url = append_query_params(
            &format!(
                "{}/api/v1/reviews/{}",
                self.base_url,
                encode_path_segment(&params.review_id)
            ),
            &query,
        );
        let resp = self.http.get(url).send().await?;
        decode_bounded_json(resp).await
    }

    pub async fn update_review_status(
        &self,
        review_id: &str,
        status: ReviewStatus,
        expected_revision: i32,
    ) -> Result<Review, ApiError> {
        let url = format!(
            "{}/api/v1/reviews/{}/status",
            self.base_url,
            encode_path_segment(review_id)
        );
        let body = UpdateReviewStatusRequest {
            status,
            expected_revision: (expected_revision > 0).then_some(expected_revision),
        };
        let resp = self.http.patch(url).json(&body).send().await?;
        decode_bounded_json(resp).await
    }

    pub async fn delete_review(&self, review_id: &str) -> Result<String, ApiError> {
        let url = format!(
            "{}/api/v1/reviews/{}",
            self.base_url,
            encode_path_segment(review_id)
        );
        let resp = self.http.delete(url).send().await?;
        ensure_success(resp).await?;
        Ok(review_id.to_string())
    }

    pub async fn cancel_review_audit(
        &self,
        audit_id: &str,
        reason: &str,
    ) -> Result<ReviewAuditDetailResponse, ApiError> {
        let url = format!(
            "{}/api/v1/audits/{}/cancel",
            self.base_url,
            encode_path_segment(audit_id)
        );
        let resp = self
            .http
            .post(url)
            .json(&CancelAuditBody { reason })
            .send()
            .await?;
        decode_bounded_json(resp).await
    }

    pub async fn submit_review_fix_plan(
        &self,
        params: SubmitFixPlanParams,
    ) -> Result<ReviewAuditDetailResponse, ApiError> {
        let url = format!(
            "{}/api/v1/reviews/{}/fix-plan",
            self.base_url,
            encode_path_segment(&params.review_id)
        );
        let body = SubmitFixPlanRequest {
            audit_id: params.audit_id,
            approved_finding_ids: params.approved_finding_ids,
            use_queued: params.use_queued,
        };
        let resp = self.http.post(url).json(&body).send().await?;
        decode_bounded_json(resp).await
    }

    fn spawn_sse_stream<T, MapFn>(
        &self,
        url: String,
        backoff: StreamBackoff,
        closed_error: &'static str,
        map_event: MapFn,
    ) -> StreamSubscription<T>
    where
        T: Send + 'static,
        MapFn: Fn(SseEvent) -> StreamFrame<T> + Send + 'static,
    {
        let (tx, receiver) = mpsc::channel(STREAM_CHANNEL_CAPACITY);
        let client = self.stream_http.clone();
        let handle = tokio::spawn(async move {
            run_sse_stream_loop(client, url, backoff, closed_error, map_event, tx).await;
        });
        StreamSubscription { receiver, handle }
    }
}

fn map_workspace_sse_event(event: SseEvent) -> StreamFrame<WorkspaceStreamItem> {
    let data = event.data.trim();
    if data.is_empty() {
        return StreamFrame::Skip;
    }
    match event.event.as_str() {
        "snapshot" => serde_json::from_str::<WorkspaceSnapshot>(data)
            .map_or(StreamFrame::Skip, |snap| {
                StreamFrame::Item(WorkspaceStreamItem::Snapshot(Box::new(snap)))
            }),
        "delta" => serde_json::from_str::<WorkspaceDelta>(data)
            .map_or(StreamFrame::Skip, |delta| {
                StreamFrame::Item(WorkspaceStreamItem::Delta(Box::new(delta)))
            }),
        _ => StreamFrame::Skip,
    }
}

fn map_review_sse_event(event: SseEvent) -> StreamFrame<ReviewStreamItem> {
    let data = event.data.trim();
    if data.is_empty() {
        return StreamFrame::Skip;
    }
    if event.event == "initial_state" {
        return serde_json::from_str::<ReviewInitialState>(data)
            .map_or(StreamFrame::Skip, |init| {
                StreamFrame::Item(ReviewStreamItem::InitialState(init))
            });
    }
    let Ok(mut ev) = serde_json::from_str::<ReviewEvent>(data) else {
        return StreamFrame::Skip;
    };
    if ev.event.is_empty() {
        ev.event = event.event;
    }
    let is_deleted = ev.event == "review.deleted";
    let item = ReviewStreamItem::Event(Box::new(ev));
    if is_deleted {
        StreamFrame::TerminalItem(item)
    } else {
        StreamFrame::Item(item)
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

async fn run_sse_stream_loop<T, MapFn>(
    client: Client,
    url: String,
    backoff_cfg: StreamBackoff,
    closed_error: &'static str,
    map_event: MapFn,
    tx: Sender<StreamEvent<T>>,
) where
    T: Send + 'static,
    MapFn: Fn(SseEvent) -> StreamFrame<T> + Send + 'static,
{
    let mut retry = RetryState::new(backoff_cfg);

    loop {
        if tx.is_closed() {
            return;
        }

        let open_result = async {
            let resp = client.get(&url).send().await.map_err(ApiError::from)?;
            if !resp.status().is_success() {
                return Err(read_http_error(resp).await);
            }
            Ok(resp.bytes_stream().eventsource())
        }
        .await;

        match open_result {
            Ok(mut stream) => {
                let mut delivered_any = false;
                let mut connected_at: Option<tokio::time::Instant> = None;
                loop {
                    match stream.next().await {
                        Some(Ok(sse_event)) => match map_event(sse_event) {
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
                        Some(Err(err)) => {
                            retry.reset_if_healthy(connected_at);
                            let api_err =
                                ApiError::Stream(redact_error(&err.to_string(), MAX_ERROR_CHARS));
                            if !emit_stream_error(&tx, &mut retry.attempt, api_err).await {
                                return;
                            }
                            break;
                        }
                        None => {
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
                    }
                }
            }
            Err(err) => {
                if !emit_stream_error(&tx, &mut retry.attempt, err).await {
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
    err: ApiError,
) -> bool {
    if !err.is_retryable() {
        let _ = tx.send(StreamEvent::Failed(err)).await;
        return false;
    }
    let message = redact_error(&err.to_string(), MAX_ERROR_CHARS);
    *attempt = attempt.saturating_add(1);
    tx.send(StreamEvent::Reconnecting {
        attempt: *attempt,
        error: message,
    })
    .await
    .is_ok()
}

async fn read_bounded_bytes(mut resp: Response) -> Result<(StatusCode, Vec<u8>), ApiError> {
    let status = resp.status();
    let mut body = Vec::new();
    while let Some(chunk) = resp.chunk().await? {
        if body.len().saturating_add(chunk.len()) > MAX_HTTP_BODY_BYTES {
            return Err(ApiError::ResponseTooLarge);
        }
        body.extend_from_slice(&chunk);
    }
    Ok((status, body))
}

async fn read_http_error(resp: Response) -> ApiError {
    let status = resp.status();
    match read_bounded_bytes(resp).await {
        Ok((status, body)) => http_error_from_body(status, &body),
        Err(err) if !status.is_success() => ApiError::Http {
            status: status.as_u16(),
            code: None,
            message: redact_error(&err.to_string(), MAX_ERROR_CHARS),
        },
        Err(err) => err,
    }
}

fn http_error_from_body(status: StatusCode, body: &[u8]) -> ApiError {
    if let Ok(env) = serde_json::from_slice::<ErrorEnvelope>(body) {
        return ApiError::Http {
            status: status.as_u16(),
            code: Some(env.error.code),
            message: redact_error(&env.error.message, MAX_ERROR_CHARS),
        };
    }
    let fallback = String::from_utf8_lossy(body).trim().to_string();
    let message = if fallback.is_empty() {
        if status == StatusCode::NOT_FOUND {
            "not found".to_string()
        } else {
            status
                .canonical_reason()
                .unwrap_or("request failed")
                .to_string()
        }
    } else {
        redact_error(&fallback, MAX_ERROR_CHARS)
    };
    ApiError::Http {
        status: status.as_u16(),
        code: None,
        message,
    }
}

async fn ensure_success(resp: Response) -> Result<Vec<u8>, ApiError> {
    let (status, body) = read_bounded_bytes(resp).await?;
    if status.is_success() {
        return Ok(body);
    }
    Err(http_error_from_body(status, &body))
}

async fn decode_bounded_json<T: DeserializeOwned>(resp: Response) -> Result<T, ApiError> {
    let body = ensure_success(resp).await?;
    Ok(serde_json::from_slice(&body)?)
}

fn append_query_params(base: &str, params: &[(&str, String)]) -> String {
    if params.is_empty() {
        return base.to_string();
    }
    let mut url = String::from(base);
    for (idx, (key, value)) in params.iter().enumerate() {
        url.push(if idx == 0 { '?' } else { '&' });
        url.push_str(&encode_path_segment(key));
        url.push('=');
        url.push_str(&encode_path_segment(value));
    }
    url
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use chrono::{DateTime, Utc};
    use krakozhia_api::error::{ApiError as SharedApiError, ErrorCode};
    use krakozhia_api::events::AgentStatus;
    use krakozhia_api::types::{Review, RevisionStatus, StoreStats};
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::TcpListener;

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

    enum ScriptedResponse {
        Error {
            status_line: &'static str,
            body: String,
        },
        SseFrames {
            frames: Vec<String>,
            close: Option<tokio::sync::oneshot::Receiver<()>>,
        },
    }

    struct ScriptedHttpServer {
        url: String,
        connects: Arc<AtomicUsize>,
        paths: Arc<Mutex<Vec<String>>>,
        join: tokio::task::JoinHandle<()>,
    }

    impl ScriptedHttpServer {
        async fn start(responses: Vec<ScriptedResponse>) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind listener");
            let addr = listener.local_addr().expect("listener addr");
            let queue = Arc::new(Mutex::new(VecDeque::from(responses)));
            let connects = Arc::new(AtomicUsize::new(0));
            let paths = Arc::new(Mutex::new(Vec::new()));

            let q = Arc::clone(&queue);
            let c = Arc::clone(&connects);
            let p = Arc::clone(&paths);
            let join = tokio::spawn(async move {
                loop {
                    let Ok((mut stream, _)) = listener.accept().await else {
                        break;
                    };
                    let mut buf = [0u8; 4096];
                    let Ok(n) = stream.read(&mut buf).await else {
                        break;
                    };
                    if n == 0 {
                        continue;
                    }
                    let req = String::from_utf8_lossy(&buf[..n]);
                    if let Some(first_line) = req.lines().next()
                        && let Some(path) = first_line.split_whitespace().nth(1)
                    {
                        p.lock().expect("lock paths").push(path.to_string());
                    }
                    c.fetch_add(1, Ordering::SeqCst);

                    let next = q.lock().expect("lock responses").pop_front();
                    match next {
                        Some(ScriptedResponse::Error { status_line, body }) => {
                            let raw = format!(
                                "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            );
                            let _ = stream.write_all(raw.as_bytes()).await;
                            let _ = stream.shutdown().await;
                        }
                        Some(ScriptedResponse::SseFrames { frames, close }) => {
                            let headers = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n";
                            let _ = stream.write_all(headers.as_bytes()).await;
                            for frame in frames {
                                if stream.write_all(frame.as_bytes()).await.is_err() {
                                    break;
                                }
                                let _ = stream.flush().await;
                            }
                            if let Some(wait_close) = close {
                                let _ = wait_close.await;
                            }
                            let _ = stream.shutdown().await;
                        }
                        None => {
                            let headers = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
                            let _ = stream.write_all(headers.as_bytes()).await;
                            let _ = stream.flush().await;
                            std::future::pending::<()>().await;
                        }
                    }
                }
            });

            Self {
                url: format!("http://127.0.0.1:{}", addr.port()),
                connects,
                paths,
                join,
            }
        }
    }

    impl Drop for ScriptedHttpServer {
        fn drop(&mut self) {
            self.join.abort();
        }
    }

    fn sse_frame(event_name: &str, data_json: &str) -> String {
        format!("event: {event_name}\ndata: {data_json}\n\n")
    }

    fn initial_state_frame(rev: i32) -> String {
        let json = serde_json::to_string(&ReviewInitialState {
            review_id: "rev_1".to_string(),
            review_status: ReviewStatus::Open,
            current_revision: rev,
            agent_status: AgentStatus::Listening,
            watchers: 1,
        })
        .expect("serialize initial state");
        sse_frame("initial_state", &json)
    }

    fn review_event_frame(event: &str) -> String {
        let json = serde_json::to_string(&ReviewEvent {
            event: event.to_string(),
            review_id: "rev_1".to_string(),
            revision: 1,
            status: String::new(),
            audit_id: String::new(),
            audit_status: String::new(),
            finding_id: 0,
            agent_status: None,
            watchers: 0,
            audit_detail: None,
            review_summary: None,
        })
        .expect("serialize review event");
        sse_frame(event, &json)
    }

    #[tokio::test]
    async fn watch_review_events_increments_attempt_on_immediate_eof() {
        let server = ScriptedHttpServer::start(vec![
            ScriptedResponse::SseFrames {
                frames: Vec::new(),
                close: None,
            },
            ScriptedResponse::SseFrames {
                frames: vec![initial_state_frame(1)],
                close: None,
            },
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
        assert_eq!(
            server.paths.lock().expect("paths")[0],
            "/api/v1/reviews/rev_1/events?role=viewer"
        );
    }

    #[tokio::test]
    async fn watch_review_events_resets_backoff_only_after_healthy_window() {
        let (close_tx, close_rx) = tokio::sync::oneshot::channel();
        let server = ScriptedHttpServer::start(vec![
            ScriptedResponse::SseFrames {
                frames: Vec::new(),
                close: None,
            },
            ScriptedResponse::SseFrames {
                frames: vec![initial_state_frame(1), review_event_frame("audit.updated")],
                close: Some(close_rx),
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
            StreamEvent::Item(ReviewStreamItem::Event(ref ev)) if ev.event == "audit.updated"
        ));
        assert!(matches!(e4, StreamEvent::Reconnecting { attempt: 1, .. }));
    }

    #[tokio::test]
    async fn watch_review_events_stops_on_terminal_delete_and_skips_empty() {
        let server = ScriptedHttpServer::start(vec![
            ScriptedResponse::SseFrames {
                frames: vec![
                    sse_frame("keepalive", ""),
                    review_event_frame("review.deleted"),
                    review_event_frame("audit.updated"),
                ],
                close: None,
            },
            ScriptedResponse::SseFrames {
                frames: Vec::new(),
                close: None,
            },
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
        let env = ErrorEnvelope {
            error: SharedApiError::not_found("missing review"),
        };
        let server = ScriptedHttpServer::start(vec![
            ScriptedResponse::Error {
                status_line: "404 Not Found",
                body: serde_json::to_string(&env).expect("serialize error"),
            },
            ScriptedResponse::SseFrames {
                frames: Vec::new(),
                close: None,
            },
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
            StreamEvent::Failed(ApiError::Http {
                status: 404,
                code: Some(ErrorCode::NotFound),
                ..
            })
        ));
        assert_eq!(server.connects.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn watch_workspace_decodes_snapshot_and_delta() {
        let snap = WorkspaceSnapshot {
            seq: 7,
            stats: StoreStats {
                reviews: 2,
                ..Default::default()
            },
            ..Default::default()
        };
        let delta = WorkspaceDelta {
            seq: 8,
            change: krakozhia_api::events::WorkspaceDeltaChange::ReviewRemovedId(
                "rev_old".to_string(),
            ),
        };
        let server = ScriptedHttpServer::start(vec![ScriptedResponse::SseFrames {
            frames: vec![
                sse_frame("snapshot", &serde_json::to_string(&snap).expect("snap")),
                sse_frame("delta", &serde_json::to_string(&delta).expect("delta")),
            ],
            close: None,
        }])
        .await;
        let client = ApiClient::connect(&server.url).expect("connect client");
        let mut sub = client.watch_workspace(WorkspaceRequest {
            reviews_limit: 50,
            activity_limit: 50,
        });
        assert!(matches!(
            sub.receiver.recv().await,
            Some(StreamEvent::Connected)
        ));
        assert!(matches!(
            sub.receiver.recv().await,
            Some(StreamEvent::Item(WorkspaceStreamItem::Snapshot(s))) if s.seq == 7
        ));
        assert!(matches!(
            sub.receiver.recv().await,
            Some(StreamEvent::Item(WorkspaceStreamItem::Delta(d))) if d.seq == 8
        ));
    }

    fn make_test_summary(id: &str, status: ReviewStatus, updated: i64) -> ReviewSummary {
        ReviewSummary {
            url: String::new(),
            review: Review {
                id: id.to_string(),
                project: "krakozhia".to_string(),
                repo_full_name: String::new(),
                title: id.to_string(),
                branch: "main".to_string(),
                base_ref: "main".to_string(),
                base_sha: String::new(),
                design_doc_md: String::new(),
                status,
                current_revision: 1,
                created_at: DateTime::<Utc>::from_timestamp(100, 0).expect("ts"),
                updated_at: DateTime::<Utc>::from_timestamp(updated, 0).expect("ts"),
            },
            file_count: 0,
            added_lines: 0,
            deleted_lines: 0,
            latest_revision_status: RevisionStatus::Ready,
            audit_summary: None,
        }
    }

    async fn read_request_line_with_timeout(stream: &mut tokio::net::TcpStream) -> String {
        let mut bytes = Vec::new();
        let mut chunk = [0u8; 1024];
        loop {
            let n = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut chunk))
                .await
                .expect("header read timeout")
                .expect("header read");
            assert!(n > 0, "unexpected EOF before HTTP headers");
            bytes.extend_from_slice(&chunk[..n]);
            if bytes.windows(4).any(|w| w == b"\r\n\r\n") {
                break;
            }
        }
        String::from_utf8_lossy(&bytes)
            .lines()
            .next()
            .unwrap_or("")
            .to_string()
    }

    async fn serve_status_responses(
        responses: HashMap<&'static str, String>,
    ) -> (String, tokio::task::JoinHandle<Vec<String>>) {
        let expected_count = responses.len();
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind status listener");
        let addr = listener.local_addr().expect("status listener addr");
        let handle = tokio::spawn(async move {
            let mut seen_statuses = Vec::with_capacity(expected_count);
            for _ in 0..expected_count {
                let (mut stream, _) =
                    tokio::time::timeout(Duration::from_secs(5), listener.accept())
                        .await
                        .expect("accept status timeout")
                        .expect("accept status conn");
                let first_line = read_request_line_with_timeout(&mut stream).await;
                let path = first_line
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or_else(|| panic!("malformed request line: {first_line}"));
                let query = path.split_once('?').map_or("", |(_, q)| q);
                let status = query
                    .split('&')
                    .find_map(|pair| pair.strip_prefix("status="))
                    .unwrap_or_else(|| panic!("missing status query in path: {path}"));
                let body = responses
                    .get(status)
                    .unwrap_or_else(|| panic!("unexpected status query: {status}"));
                seen_statuses.push(status.to_string());
                let raw = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(raw.as_bytes()).await.expect("write resp");
                let _ = stream.shutdown().await;
            }
            seen_statuses
        });
        (format!("http://{addr}"), handle)
    }

    #[tokio::test]
    async fn list_reviews_all_statuses_merges_active_and_archived() {
        let all_responses = HashMap::from([
            (
                "open",
                serde_json::to_string(&vec![make_test_summary("r_open", ReviewStatus::Open, 200)])
                    .expect("open json"),
            ),
            (
                "changes_requested",
                serde_json::to_string(&vec![make_test_summary(
                    "r_changes",
                    ReviewStatus::ChangesRequested,
                    250,
                )])
                .expect("changes json"),
            ),
            (
                "draft",
                serde_json::to_string(&vec![make_test_summary(
                    "r_draft",
                    ReviewStatus::Draft,
                    150,
                )])
                .expect("draft json"),
            ),
            (
                "approved",
                serde_json::to_string(&vec![
                    make_test_summary("r_appr_1", ReviewStatus::Approved, 500),
                    make_test_summary("r_appr_2", ReviewStatus::Approved, 400),
                ])
                .expect("approved json"),
            ),
            (
                "archived",
                serde_json::to_string(&vec![make_test_summary(
                    "r_arch",
                    ReviewStatus::Archived,
                    300,
                )])
                .expect("archived json"),
            ),
        ]);
        let (url, server_task) = serve_status_responses(all_responses).await;
        let client = ApiClient::connect(&url).expect("connect client");
        let rows = client
            .list_reviews(ListReviewsFilter {
                project: "krakozhia".to_string(),
                status: None,
                all_statuses: true,
                limit: 4,
            })
            .await
            .expect("list all");
        let mut seen = tokio::time::timeout(Duration::from_secs(5), server_task)
            .await
            .expect("server join timeout")
            .expect("join status server");
        seen.sort();
        assert_eq!(
            seen,
            vec!["approved", "archived", "changes_requested", "draft", "open"]
        );
        assert_eq!(
            rows.iter()
                .map(|r| r.review.id.as_str())
                .collect::<Vec<_>>(),
            vec!["r_changes", "r_open", "r_draft", "r_appr_1"]
        );

        let active_responses = HashMap::from([
            ("open", "[]".to_string()),
            ("changes_requested", "[]".to_string()),
            ("draft", "[]".to_string()),
            ("approved", "[]".to_string()),
        ]);
        let (active_url, active_task) = serve_status_responses(active_responses).await;
        let active_client = ApiClient::connect(&active_url).expect("connect client");
        let active_rows = active_client
            .list_reviews(ListReviewsFilter {
                project: "krakozhia".to_string(),
                status: None,
                all_statuses: false,
                limit: 10,
            })
            .await
            .expect("list active");
        assert!(active_rows.is_empty());
        let mut active_seen = tokio::time::timeout(Duration::from_secs(5), active_task)
            .await
            .expect("active server timeout")
            .expect("join active server");
        active_seen.sort();
        assert_eq!(
            active_seen,
            vec!["approved", "changes_requested", "draft", "open"]
        );
    }

    #[tokio::test]
    async fn list_reviews_dedup_keeps_newest_status_snapshot() {
        let with_rev = |id: &str, status: ReviewStatus, updated: i64, rev: i32| {
            let mut row = make_test_summary(id, status, updated);
            row.review.current_revision = rev;
            row
        };
        let responses = HashMap::from([
            (
                "open",
                serde_json::to_string(&vec![
                    with_rev("r_forward", ReviewStatus::Open, 200, 1),
                    with_rev("r_reverse", ReviewStatus::Open, 500, 1),
                    with_rev("r_rev_tie_reverse", ReviewStatus::Open, 300, 2),
                    with_rev("r_rev_tie_forward", ReviewStatus::Open, 300, 1),
                ])
                .expect("open json"),
            ),
            ("changes_requested", "[]".to_string()),
            ("draft", "[]".to_string()),
            (
                "approved",
                serde_json::to_string(&vec![
                    with_rev("r_forward", ReviewStatus::Approved, 500, 1),
                    with_rev("r_reverse", ReviewStatus::Approved, 200, 1),
                    with_rev("r_rev_tie_reverse", ReviewStatus::Approved, 300, 1),
                    with_rev("r_rev_tie_forward", ReviewStatus::Approved, 300, 2),
                ])
                .expect("approved json"),
            ),
        ]);
        let (url, server_task) = serve_status_responses(responses).await;
        let client = ApiClient::connect(&url).expect("connect client");
        let rows = client
            .list_reviews(ListReviewsFilter {
                project: "krakozhia".to_string(),
                status: None,
                all_statuses: false,
                limit: 10,
            })
            .await
            .expect("list dedup");
        let _ = tokio::time::timeout(Duration::from_secs(5), server_task)
            .await
            .expect("server join timeout")
            .expect("join dedup server");
        assert_eq!(rows.len(), 4);
        let by_id: HashMap<&str, (ReviewStatus, i64, i32)> = rows
            .iter()
            .map(|r| {
                (
                    r.review.id.as_str(),
                    (
                        r.review.status,
                        r.review.updated_at.timestamp(),
                        r.review.current_revision,
                    ),
                )
            })
            .collect();
        assert_eq!(by_id.len(), 4);
        assert_eq!(
            by_id.get("r_forward"),
            Some(&(ReviewStatus::Approved, 500, 1))
        );
        assert_eq!(by_id.get("r_reverse"), Some(&(ReviewStatus::Open, 500, 1)));
        assert_eq!(
            by_id.get("r_rev_tie_reverse"),
            Some(&(ReviewStatus::Open, 300, 2))
        );
        assert_eq!(
            by_id.get("r_rev_tie_forward"),
            Some(&(ReviewStatus::Approved, 300, 2))
        );
    }

    #[tokio::test]
    async fn read_http_error_preserves_status_when_error_body_read_fails() {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock listener");
        let addr = listener.local_addr().expect("local addr");
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.expect("accept conn");
            let mut req_buf = [0u8; 1024];
            let _ = stream.read(&mut req_buf).await;
            let raw = b"HTTP/1.1 404 Not Found\r\nContent-Length: 100\r\nConnection: close\r\n\r\npartial";
            let _ = stream.write_all(raw).await;
            let _ = stream.shutdown().await;
        });

        let client = Client::new();
        let resp = client
            .get(format!("http://{addr}/api/v1/reviews/rev_1/events"))
            .send()
            .await
            .expect("receive 404 headers");
        let err = read_http_error(resp).await;
        assert!(matches!(err, ApiError::Http { status: 404, .. }));
        assert!(!err.is_retryable());
    }
}
