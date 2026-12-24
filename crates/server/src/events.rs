//! In-memory broadcast hub for review and workspace SSE streams with RAII agent presence.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::Utc;
use krakozhia_api::events::{
    AgentStatus, ReviewEvent, WorkspaceDelta, WorkspaceDeltaChange, WorkspaceHealth,
};
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

const REVIEW_CHANNEL_CAPACITY: usize = 64;
const WORKSPACE_CHANNEL_CAPACITY: usize = 256;
const AGENT_ACTIVITY_GRACE: Duration = Duration::from_secs(15);

/// Static server metadata embedded in workspace health events.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkspaceHealthMeta {
    /// Server build version string.
    pub version: String,
    /// Canonical public server URL.
    pub public_url: String,
    /// Temporal Web UI base URL, if configured.
    pub temporal_ui_url: String,
    /// True when Temporal workflows are configured.
    pub temporal_enabled: bool,
}

struct ReviewRoom {
    tx: broadcast::Sender<ReviewEvent>,
    agent_watchers: usize,
    replying_until: Option<Instant>,
    grace_gen: u64,
}

impl ReviewRoom {
    fn new() -> Self {
        let (tx, _) = broadcast::channel(REVIEW_CHANNEL_CAPACITY);
        Self {
            tx,
            agent_watchers: 0,
            replying_until: None,
            grace_gen: 0,
        }
    }

    fn presence_status(&self, now: Instant) -> AgentStatus {
        if self.agent_watchers > 0 {
            return AgentStatus::Listening;
        }
        if self.replying_until.is_some_and(|until| now < until) {
            return AgentStatus::Replying;
        }
        AgentStatus::Offline
    }

    fn is_idle(&self, now: Instant) -> bool {
        self.tx.receiver_count() == 0
            && self.agent_watchers == 0
            && self.replying_until.is_none_or(|until| now >= until)
    }
}

/// Subscription handle for a workspace SSE stream anchored to a snapshot sequence number.
pub struct WorkspaceSubscription {
    /// Latest sequence number emitted before this subscription attached.
    pub snapshot_seq: u64,
    /// Broadcast receiver for subsequent workspace deltas.
    pub rx: broadcast::Receiver<WorkspaceDelta>,
}

/// Subscription handle for a review SSE stream.
/// Dropping the handle automatically releases any agent presence registration.
pub struct ReviewSubscription {
    /// Broadcast receiver for review lifecycle, audit, and presence events.
    pub rx: broadcast::Receiver<ReviewEvent>,
    /// Agent presence status at the moment the stream subscribed.
    pub initial_agent_status: AgentStatus,
    /// Active implementing agent stream count at the moment the stream subscribed.
    pub initial_watchers: i32,
    /// RAII guard kept alive for the lifetime of an agent SSE stream.
    pub guard: Option<AgentPresenceGuard>,
}

/// RAII guard that decrements agent watcher count and emits offline presence on drop.
pub struct AgentPresenceGuard {
    hub: Arc<EventHub>,
    review_id: String,
}

impl Drop for AgentPresenceGuard {
    fn drop(&mut self) {
        self.hub.detach_agent(&self.review_id);
    }
}

/// Shared in-memory broadcast hub for review rooms and the workspace delta stream.
pub struct EventHub {
    rooms: Mutex<HashMap<String, ReviewRoom>>,
    workspace_tx: broadcast::Sender<WorkspaceDelta>,
    workspace_seq: Mutex<u64>,
    health_meta: WorkspaceHealthMeta,
    activity_ttl: Duration,
    shutdown: CancellationToken,
}

impl EventHub {
    /// Creates a new event hub using `health_meta` for workspace health snapshots.
    pub fn new(health_meta: WorkspaceHealthMeta) -> Self {
        Self::with_shutdown(health_meta, CancellationToken::new())
    }

    /// Creates a new event hub wired to `shutdown` so active SSE streams close on server shutdown.
    pub fn with_shutdown(health_meta: WorkspaceHealthMeta, shutdown: CancellationToken) -> Self {
        let (workspace_tx, _) = broadcast::channel(WORKSPACE_CHANNEL_CAPACITY);
        Self {
            rooms: Mutex::new(HashMap::new()),
            workspace_tx,
            workspace_seq: Mutex::new(0),
            health_meta,
            activity_ttl: AGENT_ACTIVITY_GRACE,
            shutdown,
        }
    }

    /// Returns a child token cancelled when the hub shuts down.
    pub fn shutdown_token(&self) -> CancellationToken {
        self.shutdown.child_token()
    }

    /// Returns the static health metadata used in workspace snapshots and health deltas.
    pub fn health_meta(&self) -> &WorkspaceHealthMeta {
        &self.health_meta
    }

    /// Builds a workspace health snapshot using the current active agent count.
    pub fn workspace_health(&self, database_status: impl Into<String>) -> WorkspaceHealth {
        WorkspaceHealth {
            version: self.health_meta.version.clone(),
            public_url: self.health_meta.public_url.clone(),
            temporal_ui_url: self.health_meta.temporal_ui_url.clone(),
            temporal_enabled: self.health_meta.temporal_enabled,
            database_status: database_status.into(),
            active_review_agents: self.active_agent_count(),
            sampled_at: Some(Utc::now()),
        }
    }

    /// Subscribes to workspace deltas and captures the current sequence number before snapshot reads.
    pub fn subscribe_workspace(&self) -> WorkspaceSubscription {
        let seq = self.lock_workspace_seq();
        let rx = self.workspace_tx.subscribe();
        let snapshot_seq = *seq;
        drop(seq);
        WorkspaceSubscription { snapshot_seq, rx }
    }

    /// Publishes an incremental workspace delta with a monotonically increasing sequence number.
    pub fn publish_workspace_delta(&self, change: WorkspaceDeltaChange) -> u64 {
        let mut seq = self.lock_workspace_seq();
        *seq += 1;
        let current = *seq;
        let _ = self.workspace_tx.send(WorkspaceDelta {
            seq: current,
            change,
        });
        current
    }

    /// Subscribes to a review event room.
    /// When `is_agent` is true, attaches an RAII `AgentPresenceGuard` to the returned subscription.
    pub fn subscribe_review(
        self: &Arc<Self>,
        review_id: &str,
        is_agent: bool,
    ) -> ReviewSubscription {
        let now = Instant::now();
        let (rx, initial_agent_status, initial_watchers, health_changed) = {
            let mut rooms = self.lock_rooms();
            let room = rooms
                .entry(review_id.to_string())
                .or_insert_with(ReviewRoom::new);
            let prev_status = room.presence_status(now);
            let rx = room.tx.subscribe();
            if is_agent {
                room.agent_watchers += 1;
                // Clear any prior replying grace window so an abrupt disconnect emits offline immediately.
                room.replying_until = None;
                room.grace_gen = room.grace_gen.wrapping_add(1);
            }
            let next_status = room.presence_status(now);
            let watchers = i32::try_from(room.agent_watchers).unwrap_or(i32::MAX);
            if next_status != prev_status {
                let _ = room
                    .tx
                    .send(presence_event(review_id, next_status, watchers));
            }
            let changed =
                (prev_status != AgentStatus::Offline) != (next_status != AgentStatus::Offline);
            (rx, next_status, watchers, changed)
        };

        if health_changed {
            self.publish_health_delta();
        }

        let guard = is_agent.then(|| AgentPresenceGuard {
            hub: Arc::clone(self),
            review_id: review_id.to_string(),
        });
        ReviewSubscription {
            rx,
            initial_agent_status,
            initial_watchers,
            guard,
        }
    }

    /// Returns true if an implementing agent stream or replying grace window is active for `review_id`.
    pub fn is_agent_online(&self, review_id: &str) -> bool {
        let now = Instant::now();
        let rooms = self.lock_rooms();
        rooms
            .get(review_id)
            .is_some_and(|room| room.presence_status(now) != AgentStatus::Offline)
    }

    /// Returns true if at least one SSE client is currently subscribed to `review_id`.
    pub fn has_review_subscribers(&self, review_id: &str) -> bool {
        let rooms = self.lock_rooms();
        rooms
            .get(review_id)
            .is_some_and(|room| room.tx.receiver_count() > 0)
    }

    /// Returns the number of reviews with an online or replying implementing agent.
    pub fn active_agent_count(&self) -> i32 {
        let now = Instant::now();
        let rooms = self.lock_rooms();
        let count = rooms
            .values()
            .filter(|room| room.presence_status(now) != AgentStatus::Offline)
            .count();
        i32::try_from(count).unwrap_or(i32::MAX)
    }

    /// Marks short-lived replying presence when an agent performs an MCP mutation without an open stream.
    pub fn note_agent_activity(self: &Arc<Self>, review_id: &str) {
        if review_id.trim().is_empty() {
            return;
        }
        let now = Instant::now();
        let spawn_gen;
        let health_changed;
        {
            let mut rooms = self.lock_rooms();
            let Some(room) = rooms.get_mut(review_id) else {
                return;
            };
            if room.agent_watchers > 0 {
                return;
            }
            let prev_status = room.presence_status(now);
            room.replying_until = Some(now + self.activity_ttl);
            room.grace_gen = room.grace_gen.wrapping_add(1);
            spawn_gen = Some(room.grace_gen);
            let next_status = room.presence_status(now);
            if next_status != prev_status {
                let _ = room.tx.send(presence_event(review_id, next_status, 0));
            }
            health_changed =
                (prev_status != AgentStatus::Offline) != (next_status != AgentStatus::Offline);
        }

        if health_changed {
            self.publish_health_delta();
        }
        if let Some(generation) = spawn_gen {
            let hub = Arc::clone(self);
            let id = review_id.to_string();
            let ttl = self.activity_ttl;
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(async move {
                    tokio::time::sleep(ttl).await;
                    hub.on_grace_expired(&id, generation);
                });
            }
        }
    }

    /// Broadcasts one review lifecycle, audit, or presence event to subscribers of `ev.review_id`.
    pub fn publish_review_event(&self, ev: ReviewEvent) {
        if ev.review_id.is_empty() {
            return;
        }
        let is_deleted = ev.event == "review.deleted";
        let now = Instant::now();
        let was_online = {
            let mut rooms = self.lock_rooms();
            let Some(room) = rooms.get_mut(&ev.review_id) else {
                return;
            };
            let online = room.presence_status(now) != AgentStatus::Offline;
            let _ = room.tx.send(ev.clone());
            if is_deleted {
                rooms.remove(&ev.review_id);
            }
            online
        };

        if is_deleted && was_online {
            self.publish_health_delta();
        }
    }

    fn detach_agent(&self, review_id: &str) {
        let now = Instant::now();
        let health_changed = {
            let mut rooms = self.lock_rooms();
            let Some(room) = rooms.get_mut(review_id) else {
                return;
            };
            let prev_status = room.presence_status(now);
            room.agent_watchers = room.agent_watchers.saturating_sub(1);
            let next_status = room.presence_status(now);
            let watchers = i32::try_from(room.agent_watchers).unwrap_or(i32::MAX);
            if next_status != prev_status {
                let _ = room
                    .tx
                    .send(presence_event(review_id, next_status, watchers));
            }
            if room.is_idle(now) {
                rooms.remove(review_id);
            }
            (prev_status != AgentStatus::Offline) != (next_status != AgentStatus::Offline)
        };

        if health_changed {
            self.publish_health_delta();
        }
    }

    fn on_grace_expired(&self, review_id: &str, generation: u64) {
        let now = Instant::now();
        let health_changed = {
            let mut rooms = self.lock_rooms();
            let Some(room) = rooms.get_mut(review_id) else {
                return;
            };
            if room.grace_gen != generation {
                return;
            }
            let prev_status = room.presence_status(now);
            room.replying_until = None;
            let next_status = room.presence_status(now);
            let watchers = i32::try_from(room.agent_watchers).unwrap_or(i32::MAX);
            if next_status != prev_status {
                let _ = room
                    .tx
                    .send(presence_event(review_id, next_status, watchers));
            }
            if room.is_idle(now) {
                rooms.remove(review_id);
            }
            (prev_status != AgentStatus::Offline) != (next_status != AgentStatus::Offline)
        };

        if health_changed {
            self.publish_health_delta();
        }
    }

    fn publish_health_delta(&self) {
        let health = self.workspace_health("ok");
        self.publish_workspace_delta(WorkspaceDeltaChange::HealthUpdated(health));
    }

    fn lock_rooms(&self) -> std::sync::MutexGuard<'_, HashMap<String, ReviewRoom>> {
        self.rooms
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn lock_workspace_seq(&self) -> std::sync::MutexGuard<'_, u64> {
        self.workspace_seq
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

fn presence_event(review_id: &str, agent_status: AgentStatus, watchers: i32) -> ReviewEvent {
    ReviewEvent {
        event: "presence".to_string(),
        review_id: review_id.to_string(),
        revision: 0,
        status: String::new(),
        audit_id: String::new(),
        audit_status: String::new(),
        finding_id: 0,
        agent_status: Some(agent_status),
        watchers,
        audit_detail: None,
        review_summary: None,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use krakozhia_api::events::WorkspaceDeltaChange;

    use super::{EventHub, WorkspaceHealthMeta};

    #[tokio::test]
    async fn publish_workspace_delta_delivers_strictly_monotonic_seq_under_concurrency() {
        let hub = Arc::new(EventHub::new(WorkspaceHealthMeta::default()));
        let mut sub = hub.subscribe_workspace();
        assert_eq!(sub.snapshot_seq, 0);

        let task_count = 8usize;
        let per_task = 20usize;
        let expected_total = (task_count * per_task) as u64;
        let mut handles = Vec::with_capacity(task_count);
        for task_idx in 0..task_count {
            let hub = Arc::clone(&hub);
            handles.push(tokio::spawn(async move {
                for item_idx in 0..per_task {
                    hub.publish_workspace_delta(WorkspaceDeltaChange::ReviewRemovedId(format!(
                        "rev_{task_idx}_{item_idx}"
                    )));
                }
            }));
        }
        for handle in handles {
            handle.await.expect("publisher task succeeded");
        }

        let mut received = Vec::with_capacity(expected_total as usize);
        for _ in 0..expected_total {
            let delta = sub.rx.recv().await.expect("receive workspace delta");
            received.push(delta.seq);
        }
        let expected: Vec<u64> = (1..=expected_total).collect();
        assert_eq!(received, expected);
    }
}
