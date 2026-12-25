//! Server-sent event payloads for review and workspace live streams.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::audit::ReviewAuditDetailResponse;
use crate::review::{ReviewStatus, ReviewSummary, StoreStats};
use crate::{is_zero_i32, is_zero_i64};

/// Live review agent presence state.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentStatus {
    /// Agent stream is connected and waiting for events.
    Listening,
    /// Agent is actively replying or in grace window.
    Replying,
    /// No agent stream is connected.
    #[default]
    Offline,
}

impl_str_enum!(AgentStatus, "agent status", {
    Listening => "listening",
    Replying => "replying",
    Offline => "offline",
});

/// Client role query parameter on review event streams.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamRole {
    /// Active implementing agent stream that controls presence.
    Agent,
    /// Passive human or TUI viewer stream.
    #[default]
    Viewer,
    /// Legacy alias for passive observer stream.
    Watcher,
}

/// Initial state emitted when a client connects to a review event stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewInitialState {
    /// Review identifier.
    pub review_id: String,
    /// Current review lifecycle status.
    pub review_status: ReviewStatus,
    /// Current review revision number.
    pub current_revision: i32,
    /// Current presence status of the implementing agent.
    pub agent_status: AgentStatus,
    /// Active passive watcher count.
    pub watchers: i32,
}

/// Live review lifecycle, audit, or presence event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewEvent {
    /// Event topic name (for example `review.status` or `presence`).
    pub event: String,
    /// Review identifier.
    pub review_id: String,
    /// Related revision number when applicable.
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub revision: i32,
    /// Review status string when applicable.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub status: String,
    /// Related audit identifier when applicable.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub audit_id: String,
    /// Related audit status string when applicable.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub audit_status: String,
    /// Related finding identifier when applicable.
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub finding_id: i64,
    /// Updated agent presence state when applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_status: Option<AgentStatus>,
    /// Active passive watcher count when applicable.
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub watchers: i32,
    /// Updated audit detail payload for TUI refresh without an extra fetch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audit_detail: Option<Box<ReviewAuditDetailResponse>>,
    /// Updated review summary payload for inbox refresh without an extra fetch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_summary: Option<Box<ReviewSummary>>,
}

/// Server runtime health snapshot delivered inside workspace streams.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceHealth {
    /// Server build version string.
    pub version: String,
    /// Canonical public server URL.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub public_url: String,
    /// Temporal Web UI base URL, if configured.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub temporal_ui_url: String,
    /// True when Temporal audit workflows are configured.
    #[serde(default)]
    pub temporal_enabled: bool,
    /// Database health status string.
    pub database_status: String,
    /// Count of reviews with an online implementing agent.
    #[serde(default)]
    pub active_review_agents: i32,
    /// Timestamp when this health snapshot was sampled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sampled_at: Option<DateTime<Utc>>,
}

/// Per-project open review summary in the workspace stream.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceProjectSummary {
    /// Project slug.
    pub project: String,
    /// Count of non-archived reviews in the project.
    pub open_reviews: i64,
    /// Latest update timestamp across reviews in the project.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_updated_at: Option<DateTime<Utc>>,
}

/// Domain category of a workspace activity item.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceActivityKind {
    /// Review lifecycle update.
    #[default]
    Review,
    /// Audit lifecycle update.
    Audit,
}

/// Recent milestone entry in the workspace activity timeline.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceActivityItem {
    /// Monotonic event sequence number for live items, or `0` for seeded items.
    pub seq: u64,
    /// Item domain category.
    pub kind: WorkspaceActivityKind,
    /// Lifecycle action or status string.
    pub action: String,
    /// Project slug.
    pub project: String,
    /// Target review identifier.
    pub target_id: String,
    /// Review title.
    pub title: String,
    /// Concise detail line.
    pub detail: String,
    /// Timestamp when the milestone occurred.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub occurred_at: Option<DateTime<Utc>>,
}

/// Full initial workspace snapshot sent on workspace SSE connect.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceSnapshot {
    /// Latest event sequence number included in this snapshot.
    pub seq: u64,
    /// Runtime health snapshot.
    pub health: WorkspaceHealth,
    /// Aggregate store counts.
    pub stats: StoreStats,
    /// Recent open review summaries.
    #[serde(default)]
    pub reviews: Vec<ReviewSummary>,
    /// Per-project open review summaries.
    #[serde(default)]
    pub projects: Vec<WorkspaceProjectSummary>,
    /// Recent activity items ordered newest first.
    #[serde(default)]
    pub recent_activity: Vec<WorkspaceActivityItem>,
}

/// Incremental payload variant inside a `WorkspaceDelta`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum WorkspaceDeltaChange {
    /// Created or updated review summary (clients evict archived reviews).
    ReviewUpserted(Box<ReviewSummary>),
    /// Deleted review identifier.
    ReviewRemovedId(String),
    /// Refreshed project summary list.
    ProjectsUpdated(Vec<WorkspaceProjectSummary>),
    /// Refreshed aggregate store counts.
    StatsUpdated(StoreStats),
    /// Refreshed server health snapshot.
    HealthUpdated(WorkspaceHealth),
    /// Newly appended activity item.
    ActivityAppended(WorkspaceActivityItem),
}

/// Incremental workspace update emitted after `WorkspaceSnapshot`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceDelta {
    /// Monotonically non-decreasing event sequence number.
    pub seq: u64,
    /// Specific change payload.
    #[serde(flatten)]
    pub change: WorkspaceDeltaChange,
}
