//! Thin Temporal activity runtime and background heartbeat reporter.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use temporalio_sdk::activities::ActivityContext;
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(15);

/// Heartbeat payload recorded in Temporal during reviewer execution.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewerHeartbeat {
    /// Human-readable stage description.
    pub stage: String,
}

/// Abstract activity runtime decoupling execution logic from Temporal worker internals.
pub trait ActivityRuntime: Clone + Send + Sync + 'static {
    /// 1-based attempt number.
    fn attempt(&self) -> u32;
    /// Configured maximum attempts (falls back to `default_max` when unset).
    fn max_attempts(&self, default_max: u32) -> u32;
    /// Returns true if the activity or host has been cancelled.
    fn is_cancelled(&self) -> bool;
    /// Waits until the activity is cancelled.
    fn cancelled(&self) -> impl std::future::Future<Output = ()> + Send;
    /// Records a Temporal heartbeat.
    fn record_heartbeat(
        &self,
        hb: ReviewerHeartbeat,
    ) -> impl std::future::Future<Output = ()> + Send;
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

    fn is_cancelled(&self) -> bool {
        self.0.is_cancelled()
    }

    async fn cancelled(&self) {
        self.0.cancelled().await;
    }

    async fn record_heartbeat(&self, hb: ReviewerHeartbeat) {
        let _ = self.0.record_heartbeat(hb).await;
    }
}

struct HeartbeatState {
    stage: String,
    bg_task: Option<JoinHandle<()>>,
}

/// Records periodic Temporal heartbeats with zero HTTP callbacks.
pub struct HeartbeatReporter<R: ActivityRuntime> {
    runtime: R,
    state: Arc<Mutex<HeartbeatState>>,
    notify: Arc<Notify>,
    stop: CancellationToken,
}

impl<R: ActivityRuntime> HeartbeatReporter<R> {
    /// Starts background Temporal heartbeating and sends an initial heartbeat.
    pub async fn start(runtime: R, stage: &str) -> Self {
        runtime
            .record_heartbeat(ReviewerHeartbeat {
                stage: stage.to_string(),
            })
            .await;

        let state = Arc::new(Mutex::new(HeartbeatState {
            stage: stage.to_string(),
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
                        stage: guard.stage.clone(),
                    }
                };
                bg_rt.record_heartbeat(snap).await;
            }
        });
        state.lock().unwrap_or_else(PoisonError::into_inner).bg_task = Some(bg_task);

        Self {
            runtime,
            state,
            notify,
            stop,
        }
    }

    /// Updates tracked stage message and nudges the background heartbeat loop on change.
    pub fn note_progress(&self, stage: &str) {
        if self.stop.is_cancelled() || stage.is_empty() {
            return;
        }
        let changed = {
            let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            let changed = stage != guard.stage;
            if changed {
                guard.stage = stage.to_string();
            }
            changed
        };
        if changed {
            self.notify.notify_one();
        }
    }

    /// Records one immediate heartbeat with `stage`.
    pub async fn push_now(&self, stage: &str) {
        let hb = {
            let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if !stage.is_empty() {
                guard.stage = stage.to_string();
            }
            ReviewerHeartbeat {
                stage: guard.stage.clone(),
            }
        };
        self.runtime.record_heartbeat(hb).await;
    }

    /// Stops the background heartbeat loop cleanly.
    pub async fn close(self) {
        self.stop.cancel();
        let bg_task = self
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .bg_task
            .take();
        if let Some(task) = bg_task {
            task.abort();
            let _ = task.await;
        }
    }
}

impl<R: ActivityRuntime> Drop for HeartbeatReporter<R> {
    fn drop(&mut self) {
        self.stop.cancel();
        let bg_task = self
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .bg_task
            .take();
        if let Some(task) = bg_task {
            task.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    #[derive(Clone)]
    struct BlockingHeartbeatRuntime {
        calls: Arc<AtomicUsize>,
        second_entered: Arc<Notify>,
        second_aborted: Arc<Notify>,
    }

    struct NotifyOnDrop(Arc<Notify>);

    impl Drop for NotifyOnDrop {
        fn drop(&mut self) {
            self.0.notify_one();
        }
    }

    impl ActivityRuntime for BlockingHeartbeatRuntime {
        fn attempt(&self) -> u32 {
            1
        }
        fn max_attempts(&self, default: u32) -> u32 {
            default
        }
        async fn record_heartbeat(&self, _hb: ReviewerHeartbeat) {
            let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
            if call == 2 {
                let _abort_guard = NotifyOnDrop(Arc::clone(&self.second_aborted));
                self.second_entered.notify_one();
                std::future::pending::<()>().await;
            }
        }
        fn is_cancelled(&self) -> bool {
            false
        }
        async fn cancelled(&self) {
            std::future::pending::<()>().await;
        }
    }

    #[tokio::test]
    async fn dropping_heartbeat_reporter_cancels_and_aborts_in_flight_background_task() {
        let calls = Arc::new(AtomicUsize::new(0));
        let second_entered = Arc::new(Notify::new());
        let second_aborted = Arc::new(Notify::new());
        let reporter = HeartbeatReporter::start(
            BlockingHeartbeatRuntime {
                calls: Arc::clone(&calls),
                second_entered: Arc::clone(&second_entered),
                second_aborted: Arc::clone(&second_aborted),
            },
            "init",
        )
        .await;
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        let stop = reporter.stop.clone();
        let state = Arc::clone(&reporter.state);
        reporter.note_progress("running");
        tokio::time::timeout(Duration::from_secs(2), second_entered.notified())
            .await
            .expect("background task must enter second heartbeat");
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        drop(reporter);
        assert!(stop.is_cancelled());
        assert!(
            state
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .bg_task
                .is_none()
        );
        tokio::time::timeout(Duration::from_secs(2), second_aborted.notified())
            .await
            .expect("Drop must abort in-flight background heartbeat task");
    }
}
