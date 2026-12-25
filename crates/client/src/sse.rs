//! Reconnecting SSE subscriptions for workspace, viewer, and agent watch loops.

use std::time::Duration;

use eventsource_stream::{Event as SseEvent, Eventsource as _};
use futures_util::StreamExt as _;
use krakozhia_protocol::events::{
    ReviewEvent, ReviewInitialState, WorkspaceDelta, WorkspaceSnapshot,
};
use krakozhia_protocol::review::ReviewStatus;
use krakozhia_protocol::secrets::redact_error;
use krakozhia_protocol::url::encode_path_segment;
use reqwest::Client;
use tokio::sync::mpsc::{self, Receiver, Sender};
use tokio::time::sleep;

use crate::error::ClientError;
use crate::http::{KrakozhiaClient, MAX_ERROR_CHARS, append_query_params, read_http_error};

const STREAM_CHANNEL_CAPACITY: usize = 64;
const WATCH_BACKOFFS: [Duration; 5] = [
    Duration::from_millis(250),
    Duration::from_millis(500),
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(5),
];

/// Default initial reconnect backoff for TUI SSE streams.
pub const DEFAULT_INITIAL_BACKOFF: Duration = Duration::from_millis(500);
/// Maximum reconnect backoff for TUI SSE streams.
pub const MAX_RECONNECT_BACKOFF: Duration = Duration::from_secs(10);
/// Minimum healthy stream duration before resetting reconnect backoff.
pub const STREAM_HEALTHY_RESET_AFTER: Duration = Duration::from_secs(5);

/// Parameters for `GET /api/v1/workspace/events`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkspaceRequest {
    /// Maximum reviews included in the snapshot.
    pub reviews_limit: i64,
    /// Maximum activity entries included in the snapshot.
    pub activity_limit: i64,
}

/// Decoded payload emitted by `GET /api/v1/workspace/events`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkspaceStreamItem {
    /// Full workspace snapshot.
    Snapshot(Box<WorkspaceSnapshot>),
    /// Incremental workspace delta.
    Delta(Box<WorkspaceDelta>),
}

/// Decoded payload emitted by `GET /api/v1/reviews/{id}/events`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReviewStreamItem {
    /// Initial review state sent upon connect.
    InitialState(ReviewInitialState),
    /// Incremental review or audit event.
    Event(Box<ReviewEvent>),
}

/// Reconnecting stream event emitted to subscribers.
#[derive(Debug)]
pub enum StreamEvent<T> {
    /// Stream delivered its first event.
    Connected,
    /// Decoded SSE item.
    Item(T),
    /// Stream disconnected with a retryable error.
    Reconnecting {
        /// 1-based reconnect attempt number.
        attempt: u32,
        /// Redacted error summary.
        error: String,
    },
    /// Stream stopped due to a non-retryable error.
    Failed(ClientError),
}

/// Owns a streaming SSE task and aborts it on drop.
pub struct StreamSubscription<T> {
    /// Channel receiving decoded stream events.
    pub receiver: Receiver<StreamEvent<T>>,
    handle: tokio::task::JoinHandle<()>,
}

impl<T> Drop for StreamSubscription<T> {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

/// Computes the next exponential reconnect backoff capped at `max`.
pub fn next_backoff(current: Duration, max: Duration) -> Duration {
    current.saturating_mul(2).min(max)
}

enum StreamFrame<T> {
    Skip,
    Item(T),
    TerminalItem(T),
}

enum WatchAttempt {
    Matched(ReviewEvent),
    Retry { progressed: bool },
}

struct WatchState {
    ignore_approved: bool,
    ignore_approved_rev: i32,
}

struct RetryState {
    initial: Duration,
    healthy_reset_after: Duration,
    backoff: Duration,
    attempt: u32,
}

impl RetryState {
    fn new(initial: Duration, healthy_reset_after: Duration) -> Self {
        let clamped = initial.clamp(Duration::from_millis(10), MAX_RECONNECT_BACKOFF);
        Self {
            initial: clamped,
            healthy_reset_after,
            backoff: clamped,
            attempt: 0,
        }
    }

    fn reset_if_healthy(&mut self, connected_at: Option<tokio::time::Instant>) {
        if connected_at.is_some_and(|started| started.elapsed() >= self.healthy_reset_after) {
            self.attempt = 0;
            self.backoff = self.initial;
        }
    }

    fn advance(&mut self) {
        self.backoff = next_backoff(self.backoff, MAX_RECONNECT_BACKOFF);
    }
}

impl KrakozhiaClient {
    /// Subscribes to `GET /api/v1/workspace/events`.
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
        self.spawn_sse_stream(url, "workspace stream closed", map_workspace_sse_event)
    }

    /// Subscribes to `GET /api/v1/reviews/{id}/events?role=viewer`.
    pub fn watch_review_events(&self, review_id: &str) -> StreamSubscription<ReviewStreamItem> {
        let url = append_query_params(
            &format!(
                "{}/api/v1/reviews/{}/events",
                self.base_url,
                encode_path_segment(review_id)
            ),
            &[("role", "viewer".to_string())],
        );
        self.spawn_sse_stream(url, "review event stream closed", map_review_sse_event)
    }

    /// Connects to `GET /api/v1/reviews/{id}/events?role=agent` and waits for a wakeup event.
    pub async fn watch_review(
        &self,
        review_id: &str,
        ignore_approved: bool,
    ) -> Result<ReviewEvent, ClientError> {
        let mut state = WatchState {
            ignore_approved,
            ignore_approved_rev: 0,
        };
        let mut attempt = 0usize;

        loop {
            match self.watch_review_once(review_id, &mut state).await {
                Ok(WatchAttempt::Matched(ev)) => return Ok(ev),
                Ok(WatchAttempt::Retry { progressed }) => {
                    if progressed {
                        attempt = 0;
                    }
                    sleep(WATCH_BACKOFFS[attempt.min(WATCH_BACKOFFS.len() - 1)]).await;
                    attempt = attempt.saturating_add(1);
                }
                Err(err) if err.is_permanent_watch_error() => return Err(err),
                Err(_) => {
                    sleep(WATCH_BACKOFFS[attempt.min(WATCH_BACKOFFS.len() - 1)]).await;
                    attempt = attempt.saturating_add(1);
                }
            }
        }
    }

    async fn watch_review_once(
        &self,
        review_id: &str,
        state: &mut WatchState,
    ) -> Result<WatchAttempt, ClientError> {
        let mut query = vec![("role", "agent".to_string())];
        if state.ignore_approved {
            query.push(("ignore_approved", "true".to_string()));
        }
        if state.ignore_approved_rev > 0 {
            query.push((
                "ignore_approved_revision",
                state.ignore_approved_rev.to_string(),
            ));
        }
        let url = append_query_params(
            &format!(
                "{}/api/v1/reviews/{}/events",
                self.base_url,
                encode_path_segment(review_id)
            ),
            &query,
        );

        let resp = self.stream_http.get(url).send().await?;
        if !resp.status().is_success() {
            return Err(read_http_error(resp).await);
        }

        let mut events = resp.bytes_stream().eventsource();
        let mut progressed = false;

        while let Some(frame) = events.next().await {
            let event = match frame {
                Ok(ev) => ev,
                Err(err) => {
                    if progressed {
                        return Ok(WatchAttempt::Retry { progressed: true });
                    }
                    return Err(ClientError::Stream(redact_error(
                        &err.to_string(),
                        MAX_ERROR_CHARS,
                    )));
                }
            };
            let data = event.data.trim();
            if data.is_empty() {
                continue;
            }
            if event.event == "initial_state" {
                if let Ok(init) = serde_json::from_str::<ReviewInitialState>(data) {
                    if init.review_status != ReviewStatus::Approved {
                        state.ignore_approved = false;
                        state.ignore_approved_rev = 0;
                    } else if state.ignore_approved
                        && state.ignore_approved_rev == 0
                        && init.current_revision > 0
                    {
                        state.ignore_approved_rev = init.current_revision;
                    }
                }
                continue;
            }

            let Ok(mut ev) = serde_json::from_str::<ReviewEvent>(data) else {
                continue;
            };
            if ev.event.is_empty() {
                ev.event = event.event;
            }
            progressed = true;

            match ev.event.as_str() {
                "revision.created" | "revision.ready" => {
                    state.ignore_approved = false;
                    state.ignore_approved_rev = 0;
                }
                "review.status"
                    if ev.status != "approved"
                        || (state.ignore_approved_rev > 0
                            && ev.revision > state.ignore_approved_rev) =>
                {
                    state.ignore_approved = false;
                    state.ignore_approved_rev = 0;
                }
                _ => {}
            }

            if is_agent_wakeup_event(&ev, state.ignore_approved) {
                return Ok(WatchAttempt::Matched(ev));
            }
        }

        Ok(WatchAttempt::Retry { progressed })
    }

    fn spawn_sse_stream<T, MapFn>(
        &self,
        url: String,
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
            run_sse_stream_loop(client, url, closed_error, map_event, tx).await;
        });
        StreamSubscription { receiver, handle }
    }
}

fn is_agent_wakeup_event(ev: &ReviewEvent, ignore_approved: bool) -> bool {
    match ev.event.as_str() {
        "agent_review.ready_for_triage" | "findings.fix_approved" | "review.deleted" => true,
        "review.status" => match ev.status.as_str() {
            "approved" => !ignore_approved,
            "changes_requested" | "archived" => true,
            _ => false,
        },
        _ => false,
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

async fn run_sse_stream_loop<T, MapFn>(
    client: Client,
    url: String,
    closed_error: &'static str,
    map_event: MapFn,
    tx: Sender<StreamEvent<T>>,
) where
    T: Send + 'static,
    MapFn: Fn(SseEvent) -> StreamFrame<T> + Send + 'static,
{
    run_sse_stream_loop_with_retry(
        client,
        url,
        closed_error,
        DEFAULT_INITIAL_BACKOFF,
        STREAM_HEALTHY_RESET_AFTER,
        map_event,
        tx,
    )
    .await;
}

async fn run_sse_stream_loop_with_retry<T, MapFn>(
    client: Client,
    url: String,
    closed_error: &'static str,
    initial_backoff: Duration,
    healthy_reset_after: Duration,
    map_event: MapFn,
    tx: Sender<StreamEvent<T>>,
) where
    T: Send + 'static,
    MapFn: Fn(SseEvent) -> StreamFrame<T> + Send + 'static,
{
    let mut retry = RetryState::new(initial_backoff, healthy_reset_after);

    loop {
        if tx.is_closed() {
            return;
        }
        let open = async {
            let resp = client.get(&url).send().await.map_err(ClientError::from)?;
            if !resp.status().is_success() {
                return Err(read_http_error(resp).await);
            }
            Ok(resp.bytes_stream().eventsource())
        }
        .await;

        match open {
            Ok(mut stream) => {
                let mut delivered = false;
                let mut connected_at = None;
                let mut stream_errored = false;
                while let Some(frame) = stream.next().await {
                    match frame {
                        Ok(sse_event) => match map_event(sse_event) {
                            StreamFrame::Skip => continue,
                            StreamFrame::Item(item) => {
                                if !delivered {
                                    delivered = true;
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
                                if !delivered && tx.send(StreamEvent::Connected).await.is_err() {
                                    return;
                                }
                                let _ = tx.send(StreamEvent::Item(item)).await;
                                return;
                            }
                        },
                        Err(err) => {
                            stream_errored = true;
                            retry.reset_if_healthy(connected_at);
                            let api_err = ClientError::Stream(redact_error(
                                &err.to_string(),
                                MAX_ERROR_CHARS,
                            ));
                            if !emit_stream_error(&tx, &mut retry.attempt, api_err).await {
                                return;
                            }
                            break;
                        }
                    }
                }
                if !stream_errored {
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
                }
            }
            Err(err) => {
                if !emit_stream_error(&tx, &mut retry.attempt, err).await {
                    return;
                }
            }
        }

        tokio::select! {
            () = tx.closed() => return,
            () = sleep(retry.backoff) => {}
        }
        retry.advance();
    }
}

async fn emit_stream_error<T>(
    tx: &Sender<StreamEvent<T>>,
    attempt: &mut u32,
    err: ClientError,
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

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::TcpListener;

    use super::*;

    async fn spawn_sse_server(responses: Vec<&'static str>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        tokio::spawn(async move {
            for body in responses {
                let Ok((mut sock, _)) = listener.accept().await else {
                    return;
                };
                let mut req_buf = [0u8; 1024];
                let _ = sock.read(&mut req_buf).await;
                let _ = sock.write_all(body.as_bytes()).await;
                let _ = sock.shutdown().await;
            }
        });
        format!("http://{addr}/events")
    }

    #[tokio::test]
    async fn sse_loop_emits_single_reconnect_on_stream_error_and_handles_permanent_failure() {
        let url = spawn_sse_server(vec![
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\nZ\r\nbad\r\n",
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: 0\r\n\r\n",
            "HTTP/1.1 404 Not Found\r\nContent-Type: application/json\r\nContent-Length: 51\r\n\r\n{\"error\":{\"code\":\"not_found\",\"message\":\"missing\"}}",
        ])
        .await;

        let (tx, mut rx) = mpsc::channel(16);
        let task = tokio::spawn(run_sse_stream_loop_with_retry(
            Client::new(),
            url,
            "closed",
            Duration::from_millis(10),
            Duration::from_secs(5),
            |_ev| StreamFrame::<()>::Skip,
            tx,
        ));

        let ev1 = rx.recv().await.expect("first reconnect");
        assert!(matches!(ev1, StreamEvent::Reconnecting { attempt: 1, .. }));
        let ev2 = rx.recv().await.expect("second reconnect on clean close");
        assert!(
            matches!(ev2, StreamEvent::Reconnecting { attempt: 2, error } if error == "closed")
        );
        let ev3 = rx.recv().await.expect("permanent failure");
        assert!(matches!(ev3, StreamEvent::Failed(_)));
        task.await.expect("task finish");
    }
}
