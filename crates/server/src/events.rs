//! In-memory broadcast hub for review and workspace SSE streams with RAII agent presence.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::Utc;
use krakozhia_api::events::{
    AgentStatus, ReviewEvent, WorkspaceActivityItem, WorkspaceActivityKind, WorkspaceDelta,
    WorkspaceDeltaChange, WorkspaceHealth,
};
use krakozhia_api::types::{ReviewAuditDetailResponse, ReviewAuditStatus};
use krakozhia_api::url::encode_path_segment;
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

use crate::store::{Store, format_review_url};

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

struct AuditActivitySpec<'a> {
    action: &'a str,
    detail: &'a str,
}

/// Borrowed publisher for review SSE events, Temporal workflow links, and workspace deltas.
pub(crate) struct AuditPublisherRef<'a> {
    store: &'a Store,
    hub: &'a EventHub,
    public_url: &'a str,
    temporal_ui_url: &'a str,
    temporal_namespace: &'a str,
}

impl<'a> AuditPublisherRef<'a> {
    pub(crate) fn new(
        store: &'a Store,
        hub: &'a EventHub,
        public_url: &'a str,
        temporal_ui_url: &'a str,
        temporal_namespace: &'a str,
    ) -> Self {
        Self {
            store,
            hub,
            public_url,
            temporal_ui_url,
            temporal_namespace,
        }
    }

    pub(crate) fn workflow_url(&self, workflow_id: &str, run_id: &str) -> String {
        format_workflow_url(
            self.temporal_ui_url,
            self.temporal_namespace,
            workflow_id,
            run_id,
        )
    }

    pub(crate) fn attach_workflow_url(
        &self,
        mut detail: ReviewAuditDetailResponse,
    ) -> ReviewAuditDetailResponse {
        detail.workflow_url =
            self.workflow_url(&detail.audit.workflow_id, &detail.audit.workflow_run_id);
        detail
    }

    pub(crate) async fn publish_audit_event(
        &self,
        mut ev: ReviewEvent,
        detail: Option<ReviewAuditDetailResponse>,
        skip_workspace: bool,
        activity_text: &str,
    ) {
        if let Some(d) = detail {
            let attached = if d.workflow_url.is_empty() {
                self.attach_workflow_url(d)
            } else {
                d
            };
            ev.audit_detail = Some(Box::new(attached));
        } else if !ev.review_id.is_empty()
            && !ev.audit_id.is_empty()
            && self.hub.has_review_subscribers(&ev.review_id)
            && let Ok(fetched) = self
                .store
                .get_audit_detail(&ev.review_id, &ev.audit_id)
                .await
        {
            ev.audit_detail = Some(Box::new(self.attach_workflow_url(fetched)));
        }

        if skip_workspace {
            self.hub.publish_review_event(ev);
            return;
        }
        let review_id = ev.review_id.clone();
        let action = (!activity_text.is_empty()).then(|| {
            if ev.audit_status.is_empty() {
                ev.event.clone()
            } else {
                ev.audit_status.clone()
            }
        });
        self.hub.publish_review_event(ev);

        let audit_activity = action.as_deref().map(|act| AuditActivitySpec {
            action: act,
            detail: activity_text,
        });
        self.publish_workspace_review_refresh_inner(&review_id, false, None, audit_activity)
            .await;
    }

    pub(crate) async fn publish_audit_detail_updated(
        &self,
        detail: ReviewAuditDetailResponse,
        activity_text: &str,
    ) {
        let detail = self.attach_workflow_url(detail);
        let ev = audit_event(
            "audit.updated",
            &detail.audit.review_id,
            detail.audit.revision,
            &detail.audit.id,
            audit_status_label(detail.audit.status),
            0,
        );
        self.publish_audit_event(ev, Some(detail), false, activity_text)
            .await;
    }

    pub(crate) async fn publish_finalized_audit(
        &self,
        detail: ReviewAuditDetailResponse,
    ) -> ReviewAuditDetailResponse {
        let detail = self.attach_workflow_url(detail);
        if detail.audit.status == ReviewAuditStatus::Cancelled {
            return detail;
        }
        let status_label = audit_status_label(detail.audit.status);
        let activity_text = match detail.audit.status {
            ReviewAuditStatus::AwaitingTriage
            | ReviewAuditStatus::Completed
            | ReviewAuditStatus::Failed => {
                format!("audit rev {} - {status_label}", detail.audit.revision)
            }
            _ => String::new(),
        };
        self.publish_audit_event(
            audit_event(
                "audit.updated",
                &detail.audit.review_id,
                detail.audit.revision,
                &detail.audit.id,
                status_label,
                0,
            ),
            Some(detail.clone()),
            false,
            &activity_text,
        )
        .await;
        if detail.audit.status == ReviewAuditStatus::AwaitingTriage {
            self.publish_audit_event(
                audit_event(
                    "agent_review.ready_for_triage",
                    &detail.audit.review_id,
                    detail.audit.revision,
                    &detail.audit.id,
                    status_label,
                    0,
                ),
                Some(detail.clone()),
                true,
                "",
            )
            .await;
        }
        detail
    }

    pub(crate) async fn publish_workspace_review_refresh(
        &self,
        review_id: &str,
        affects_stats: bool,
        activity: Option<WorkspaceActivityItem>,
    ) {
        self.publish_workspace_review_refresh_inner(review_id, affects_stats, activity, None)
            .await;
    }

    async fn publish_workspace_review_refresh_inner(
        &self,
        review_id: &str,
        affects_stats: bool,
        explicit_activity: Option<WorkspaceActivityItem>,
        audit_activity: Option<AuditActivitySpec<'_>>,
    ) {
        let mut derived_activity = None;
        match self.store.review_summary(review_id).await {
            Ok(mut summary) => {
                if let Some(spec) = audit_activity {
                    derived_activity = Some(WorkspaceActivityItem {
                        seq: 0,
                        kind: WorkspaceActivityKind::Audit,
                        action: spec.action.to_string(),
                        project: summary.review.project.clone(),
                        target_id: review_id.to_string(),
                        title: summary.review.title.clone(),
                        detail: spec.detail.to_string(),
                        occurred_at: Some(Utc::now()),
                    });
                }
                summary.url = format_review_url(self.public_url, &summary.review.id);
                self.hub
                    .publish_workspace_delta(WorkspaceDeltaChange::ReviewUpserted(Box::new(
                        summary,
                    )));
            }
            Err(_) => {
                if let Some(spec) = audit_activity {
                    derived_activity = Some(WorkspaceActivityItem {
                        seq: 0,
                        kind: WorkspaceActivityKind::Audit,
                        action: spec.action.to_string(),
                        project: String::new(),
                        target_id: review_id.to_string(),
                        title: review_id.to_string(),
                        detail: spec.detail.to_string(),
                        occurred_at: Some(Utc::now()),
                    });
                }
            }
        }
        if let Ok(snapshot) = self.store.workspace_snapshot(1, 1).await {
            self.hub
                .publish_workspace_delta(WorkspaceDeltaChange::ProjectsUpdated(snapshot.projects));
            if affects_stats {
                self.hub
                    .publish_workspace_delta(WorkspaceDeltaChange::StatsUpdated(snapshot.stats));
            }
        }
        if let Some(item) = explicit_activity.or(derived_activity) {
            self.hub
                .publish_workspace_delta(WorkspaceDeltaChange::ActivityAppended(item));
        }
    }
}

/// Shared publisher for review SSE events, Temporal workflow links, and workspace deltas.
#[derive(Clone)]
pub struct AuditEventPublisher {
    store: Store,
    hub: Arc<EventHub>,
    public_url: String,
    temporal_ui_url: String,
    temporal_namespace: String,
}

impl AuditEventPublisher {
    /// Creates a new audit event publisher backed by `store` and `hub`.
    pub fn new(
        store: Store,
        hub: Arc<EventHub>,
        public_url: String,
        temporal_ui_url: String,
        temporal_namespace: String,
    ) -> Self {
        Self {
            store,
            hub,
            public_url,
            temporal_ui_url,
            temporal_namespace,
        }
    }

    pub(crate) fn as_ref(&self) -> AuditPublisherRef<'_> {
        AuditPublisherRef::new(
            &self.store,
            &self.hub,
            &self.public_url,
            &self.temporal_ui_url,
            &self.temporal_namespace,
        )
    }

    /// Formats a Temporal Web UI link for one workflow execution when `temporal_ui_url` is set.
    pub fn workflow_url(&self, workflow_id: &str, run_id: &str) -> String {
        self.as_ref().workflow_url(workflow_id, run_id)
    }

    /// Attaches `workflow_url` to an audit detail response.
    pub fn attach_workflow_url(
        &self,
        detail: ReviewAuditDetailResponse,
    ) -> ReviewAuditDetailResponse {
        self.as_ref().attach_workflow_url(detail)
    }

    /// Publishes an audit event to the review room and optional workspace delta stream.
    pub async fn publish_audit_event(
        &self,
        ev: ReviewEvent,
        detail: Option<ReviewAuditDetailResponse>,
        skip_workspace: bool,
        activity_text: &str,
    ) {
        self.as_ref()
            .publish_audit_event(ev, detail, skip_workspace, activity_text)
            .await;
    }

    /// Attaches `workflow_url` and publishes an `audit.updated` event with workspace refresh.
    pub async fn publish_audit_detail_updated(
        &self,
        detail: ReviewAuditDetailResponse,
        activity_text: &str,
    ) {
        self.as_ref()
            .publish_audit_detail_updated(detail, activity_text)
            .await;
    }

    /// Publishes `audit.updated` and agent triage wakeup for a finalized audit.
    pub async fn publish_finalized_audit(
        &self,
        detail: ReviewAuditDetailResponse,
    ) -> ReviewAuditDetailResponse {
        self.as_ref().publish_finalized_audit(detail).await
    }

    /// Refreshes a review summary, project counts, optional stats, and optional activity on workspace streams.
    pub async fn publish_workspace_review_refresh(
        &self,
        review_id: &str,
        affects_stats: bool,
        activity: Option<WorkspaceActivityItem>,
    ) {
        self.as_ref()
            .publish_workspace_review_refresh(review_id, affects_stats, activity)
            .await;
    }
}

pub(crate) fn format_workflow_url(
    temporal_ui_url: &str,
    temporal_namespace: &str,
    workflow_id: &str,
    run_id: &str,
) -> String {
    let base = temporal_ui_url.trim().trim_end_matches('/');
    let wf = workflow_id.trim();
    if base.is_empty() || wf.is_empty() {
        return String::new();
    }
    let ns = if temporal_namespace.trim().is_empty() {
        "default"
    } else {
        temporal_namespace.trim()
    };
    let ns_enc = encode_path_segment(ns);
    let wf_enc = encode_path_segment(wf);
    let rid = run_id.trim();
    if rid.is_empty() {
        format!("{base}/namespaces/{ns_enc}/workflows/{wf_enc}")
    } else {
        format!(
            "{base}/namespaces/{ns_enc}/workflows/{wf_enc}/{}/history",
            encode_path_segment(rid)
        )
    }
}

pub(crate) fn audit_status_label(status: ReviewAuditStatus) -> &'static str {
    match status {
        ReviewAuditStatus::Queued => "queued",
        ReviewAuditStatus::Reviewing => "reviewing",
        ReviewAuditStatus::AwaitingTriage => "awaiting_triage",
        ReviewAuditStatus::AwaitingHuman => "awaiting_human",
        ReviewAuditStatus::FixesApproved => "fixes_approved",
        ReviewAuditStatus::Completed => "completed",
        ReviewAuditStatus::Failed => "failed",
        ReviewAuditStatus::Cancelled => "cancelled",
    }
}

pub(crate) fn audit_event(
    event: &str,
    review_id: &str,
    revision: i32,
    audit_id: &str,
    audit_status: &str,
    finding_id: i64,
) -> ReviewEvent {
    ReviewEvent {
        event: event.to_string(),
        review_id: review_id.to_string(),
        revision,
        status: String::new(),
        audit_id: audit_id.to_string(),
        audit_status: audit_status.to_string(),
        finding_id,
        agent_status: None,
        watchers: 0,
        audit_detail: None,
        review_summary: None,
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
