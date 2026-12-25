//! In-memory SSE broadcast hub, bounded live progress overlay, and audit event publishing.

mod hub;
mod progress;
mod publisher;

pub use self::hub::{
    AgentPresenceGuard, EventHub, ReviewSubscription, WorkspaceHealthMeta, WorkspaceSubscription,
};
pub use self::progress::{LiveProgressMap, LiveRunProgress, ProgressRecordResult};
pub use self::publisher::{AuditEventPublisher, audit_event, format_workflow_url};
