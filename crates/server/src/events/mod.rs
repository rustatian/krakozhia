//! In-memory SSE broadcast hub, live run progress overlay, and audit event publishing.

mod hub;
mod progress;
mod publisher;

pub use self::hub::{
    AgentPresenceGuard, EventHub, ReviewSubscription, WorkspaceHealthMeta, WorkspaceSubscription,
};
pub use self::progress::{LiveProgressMap, LiveRunProgress};
pub use self::publisher::{
    AuditEventPublisher, AuditPublisher, audit_event, audit_status_label, format_workflow_url,
};
