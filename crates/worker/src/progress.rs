//! Activity runtime abstraction and best-effort throttled progress reporting.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use krakozhia_protocol::audit::{ReviewStep, RunProgressUpdate};
use krakozhia_protocol::url::encode_path_segment;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use temporalio_sdk::activities::ActivityContext;
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(15);
const STATUS_PUSH_MIN_GAP: Duration = Duration::from_secs(5);
const STATUS_PUSH_TIMEOUT: Duration = Duration::from_secs(3);

/// Heartbeat payload stored in Temporal for session resume across retries.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewerHeartbeat {
    /// Active CLI session identifier, if known.
    pub session_id: String,
    /// Human-readable stage description.
    pub stage: String,
}

/// Abstract activity runtime decoupling execution logic from Temporal worker internals.
pub trait ActivityRuntime: Clone + Send + Sync + 'static {
    /// 1-based attempt number.
    fn attempt(&self) -> u32;
    /// Configured maximum attempts (falls back to `default_max` when unset).
    fn max_attempts(&self, default_max: u32) -> u32;
    /// Optional absolute activity deadline.
    fn deadline(&self) -> Option<SystemTime>;
    /// Returns true if the activity or host has been cancelled.
    fn is_cancelled(&self) -> bool;
    /// Waits until the activity is cancelled.
    fn cancelled(&self) -> impl std::future::Future<Output = ()> + Send;
    /// Records a Temporal heartbeat.
    fn record_heartbeat(
        &self,
        hb: ReviewerHeartbeat,
    ) -> impl std::future::Future<Output = ()> + Send;
    /// Returns the last recorded heartbeat session ID, if any.
    fn last_heartbeat_session_id(&self) -> String;
}

/// Production `ActivityRuntime` backed by Temporal's `ActivityContext`.
#[derive(Clone)]
pub struct TemporalActivityRuntime(pub ActivityContext);

impl ActivityRuntime for TemporalActivityRuntime {
    fn attempt(&self) -> u32 {
        self.0.info().attempt.max(1)
    }

    fn max_attempts(&self, default_max: u32) -> u32 {
        self.0
            .info()
            .retry_policy
            .as_ref()
            .map(|p| p.maximum_attempts())
            .filter(|n| *n > 0)
            .unwrap_or(default_max)
    }

    fn deadline(&self) -> Option<SystemTime> {
        self.0.info().deadline
    }

    fn is_cancelled(&self) -> bool {
        self.0.is_cancelled()
    }

    async fn cancelled(&self) {
        self.0.cancelled().await;
    }

    async fn record_heartbeat(&self, hb: ReviewerHeartbeat) {
        let _ = self.0.record_heartbeat(hb).await;
    }

    fn last_heartbeat_session_id(&self) -> String {
        self.0
            .heartbeat_details()
            .deserialize::<ReviewerHeartbeat>()
            .ok()
            .flatten()
            .map(|hb| hb.session_id)
            .unwrap_or_default()
    }
}

/// Shared HTTP client for best-effort worker progress heartbeats.
#[derive(Clone)]
pub struct ProgressClient {
    http: Client,
    base_url: String,
}

impl ProgressClient {
    /// Builds a progress client targeting `server_url`.
    pub fn new(server_url: &str) -> Result<Self, reqwest::Error> {
        let http = Client::builder().timeout(STATUS_PUSH_TIMEOUT).build()?;
        Ok(Self {
            http,
            base_url: server_url.trim().trim_end_matches('/').to_string(),
        })
    }

    async fn post_progress(
        &self,
        review_id: &str,
        audit_id: &str,
        step: ReviewStep,
        update: &RunProgressUpdate,
    ) {
        if self.base_url.is_empty() {
            return;
        }
        let url = format!(
            "{}/api/v1/reviews/{}/audits/{}/steps/{}/progress",
            self.base_url,
            encode_path_segment(review_id),
            encode_path_segment(audit_id),
            encode_path_segment(step.node_key()),
        );
        if let Err(err) = self.http.post(url).json(update).send().await {
            tracing::debug!(
                review_id,
                audit_id,
                step = step.node_key(),
                error = %err,
                "best-effort progress POST failed"
            );
        }
    }
}

struct ReporterState {
    session_id: String,
    stage: String,
    prompt_key: String,
    last_push_at: Option<Instant>,
    last_sent_sid: String,
    push_task: Option<JoinHandle<()>>,
    bg_task: Option<JoinHandle<()>>,
}

/// Sends throttled best-effort progress POSTs alongside Temporal heartbeats.
pub struct ProgressReporter<R: ActivityRuntime> {
    runtime: R,
    client: Option<ProgressClient>,
    review_id: String,
    audit_id: String,
    step: ReviewStep,
    attempt: i32,
    state: Arc<Mutex<ReporterState>>,
    notify: Arc<Notify>,
    stop: CancellationToken,
}

impl<R: ActivityRuntime> ProgressReporter<R> {
    /// Starts background Temporal heartbeating and sends an initial progress update.
    pub async fn start(
        runtime: R,
        client: Option<ProgressClient>,
        review_id: String,
        audit_id: String,
        step: ReviewStep,
        session_id: String,
        stage: &str,
    ) -> Self {
        let attempt = runtime.attempt().min(i32::MAX as u32) as i32;
        runtime
            .record_heartbeat(ReviewerHeartbeat {
                session_id: session_id.clone(),
                stage: stage.to_string(),
            })
            .await;

        let state = Arc::new(Mutex::new(ReporterState {
            session_id: session_id.clone(),
            stage: stage.to_string(),
            prompt_key: String::new(),
            last_push_at: None,
            last_sent_sid: session_id,
            push_task: None,
            bg_task: None,
        }));
        let stop = CancellationToken::new();
        let notify = Arc::new(Notify::new());
        let bg_rt = runtime.clone();
        let bg_state = Arc::clone(&state);
        let bg_notify = Arc::clone(&notify);
        let bg_stop = stop.clone();

        let bg_task = tokio::spawn(async move {
            let mut interval = tokio::time::interval(HEARTBEAT_INTERVAL);
            interval.tick().await;
            loop {
                tokio::select! {
                    biased;
                    () = bg_stop.cancelled() => return,
                    _ = interval.tick() => {}
                    () = bg_notify.notified() => {}
                }
                if bg_stop.is_cancelled() {
                    return;
                }
                let snap = {
                    let guard = bg_state.lock().unwrap_or_else(PoisonError::into_inner);
                    ReviewerHeartbeat {
                        session_id: guard.session_id.clone(),
                        stage: guard.stage.clone(),
                    }
                };
                bg_rt.record_heartbeat(snap).await;
            }
        });
        state.lock().unwrap_or_else(PoisonError::into_inner).bg_task = Some(bg_task);

        let reporter = Self {
            runtime,
            client,
            review_id,
            audit_id,
            step,
            attempt,
            state,
            notify,
            stop,
        };
        reporter.push_now(stage).await;
        reporter
    }

    /// Records the uploaded prompt archive key for subsequent progress updates.
    pub fn set_prompt_key(&self, prompt_key: &str) {
        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        guard.prompt_key = prompt_key.to_string();
    }

    /// Notes progress emitted by a reviewer CLI stream, throttling HTTP POSTs to 5s.
    pub fn note_progress(&self, session_id: &str, stage: &str) {
        if self.stop.is_cancelled() {
            return;
        }
        let (update, session_changed, should_push) = {
            let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if self.stop.is_cancelled() {
                return;
            }
            let session_changed = !session_id.is_empty() && session_id != guard.session_id;
            if !session_id.is_empty() {
                guard.session_id = session_id.to_string();
            }
            if !stage.is_empty() {
                guard.stage = stage.to_string();
            }
            let elapsed_ok = guard
                .last_push_at
                .is_none_or(|prev| prev.elapsed() >= STATUS_PUSH_MIN_GAP);
            let sid_changed =
                !guard.session_id.is_empty() && guard.session_id != guard.last_sent_sid;
            let should_push = sid_changed || elapsed_ok;
            if should_push {
                guard.last_push_at = Some(Instant::now());
                guard.last_sent_sid = guard.session_id.clone();
            }
            (
                RunProgressUpdate {
                    stage_message: guard.stage.clone(),
                    session_id: guard.session_id.clone(),
                    prompt_key: guard.prompt_key.clone(),
                    attempt: self.attempt,
                },
                session_changed,
                should_push,
            )
        };
        if session_changed {
            self.notify.notify_one();
        }
        if should_push && let Some(client) = self.client.clone() {
            let review_id = self.review_id.clone();
            let audit_id = self.audit_id.clone();
            let step = self.step;
            let stop = self.stop.clone();
            let handle = tokio::spawn(async move {
                tokio::select! {
                    biased;
                    () = stop.cancelled() => {}
                    () = client.post_progress(&review_id, &audit_id, step, &update) => {}
                }
            });
            let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(prev) = guard.push_task.replace(handle) {
                prev.abort();
            }
        }
    }

    /// Clears the tracked session ID before a fresh-session fallback attempt.
    pub async fn reset_session(&self, stage: &str) {
        let hb = {
            let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            guard.session_id.clear();
            guard.last_sent_sid.clear();
            guard.last_push_at = Some(Instant::now());
            if !stage.is_empty() {
                guard.stage = stage.to_string();
            }
            if let Some(prev) = guard.push_task.take() {
                prev.abort();
            }
            ReviewerHeartbeat {
                session_id: String::new(),
                stage: guard.stage.clone(),
            }
        };
        self.runtime.record_heartbeat(hb).await;
        self.push_now(stage).await;
    }

    /// Sends one immediate best-effort progress POST.
    pub async fn push_now(&self, stage: &str) {
        let update = {
            let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if !stage.is_empty() {
                guard.stage = stage.to_string();
            }
            guard.last_push_at = Some(Instant::now());
            guard.last_sent_sid = guard.session_id.clone();
            RunProgressUpdate {
                stage_message: guard.stage.clone(),
                session_id: guard.session_id.clone(),
                prompt_key: guard.prompt_key.clone(),
                attempt: self.attempt,
            }
        };
        if let Some(client) = &self.client {
            client
                .post_progress(&self.review_id, &self.audit_id, self.step, &update)
                .await;
        }
    }

    /// Stops background heartbeat and in-flight HTTP tasks cleanly.
    pub async fn close(self) {
        self.stop.cancel();
        let (push_task, bg_task) = {
            let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            (guard.push_task.take(), guard.bg_task.take())
        };
        if let Some(task) = push_task {
            task.abort();
            let _ = task.await;
        }
        if let Some(task) = bg_task {
            let _ = task.await;
        }
    }
}
