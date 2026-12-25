//! Audit and workspace SSE event publisher with live progress overlay.

use std::sync::Arc;

use chrono::Utc;
use krakozhia_protocol::audit::{ReviewAuditDetailResponse, ReviewAuditStatus};
use krakozhia_protocol::events::{
    ReviewEvent, WorkspaceActivityItem, WorkspaceActivityKind, WorkspaceDeltaChange,
};
use krakozhia_protocol::url::encode_path_segment;
use krakozhia_store::{Store, format_review_url};

use super::hub::EventHub;

enum RefreshActivity<'a> {
    None,
    Explicit(WorkspaceActivityItem),
    Audit { action: &'a str, detail: &'a str },
}

/// Shared trait for publishing review SSE events, workflow URLs, and workspace deltas.
pub trait AuditPublisher: Sync {
    /// Returns the PostgreSQL store.
    fn store(&self) -> &Store;
    /// Returns the SSE event hub.
    fn hub(&self) -> &EventHub;
    /// Returns the normalized canonical server URL.
    fn public_url(&self) -> &str;
    /// Returns the optional Temporal Web UI base URL.
    fn temporal_ui_url(&self) -> &str;
    /// Returns the Temporal namespace.
    fn temporal_namespace(&self) -> &str;

    /// Attaches `workflow_url` and overlays transient in-memory node progress.
    fn decorate_audit_detail(
        &self,
        mut detail: ReviewAuditDetailResponse,
    ) -> ReviewAuditDetailResponse {
        self.hub().overlay_audit_detail(&mut detail);
        detail.workflow_url = format_workflow_url(
            self.temporal_ui_url(),
            self.temporal_namespace(),
            &detail.audit.workflow_id,
            &detail.audit.workflow_run_id,
        );
        detail
    }

    /// Publishes an audit event, loading detail only when review subscribers exist.
    fn publish_audit_event(
        &self,
        mut ev: ReviewEvent,
        detail: Option<ReviewAuditDetailResponse>,
        skip_workspace: bool,
        activity_text: &str,
    ) -> impl std::future::Future<Output = ()> + Send {
        async move {
            if let Some(d) = detail {
                ev.audit_detail = Some(Box::new(self.decorate_audit_detail(d)));
            } else if !ev.review_id.is_empty()
                && !ev.audit_id.is_empty()
                && self.hub().has_review_subscribers(&ev.review_id)
                && let Ok(fetched) = self
                    .store()
                    .get_audit_detail(&ev.review_id, &ev.audit_id)
                    .await
                    .inspect_err(|err| {
                        tracing::warn!(
                            review_id = %ev.review_id,
                            audit_id = %ev.audit_id,
                            error = %err,
                            "failed to load audit detail for SSE event"
                        );
                    })
            {
                let decorated = self.decorate_audit_detail(fetched);
                ev.revision = decorated.audit.revision;
                ev.audit_status = audit_status_label(decorated.audit.status).to_string();
                ev.audit_detail = Some(Box::new(decorated));
            }

            if skip_workspace || !self.hub().has_workspace_subscribers() {
                self.hub().publish_review_event(ev);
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
            self.hub().publish_review_event(ev);
            let activity = match action.as_deref() {
                Some(act) => RefreshActivity::Audit {
                    action: act,
                    detail: activity_text,
                },
                None => RefreshActivity::None,
            };
            publish_workspace_review_refresh_inner(self, &review_id, false, activity).await;
        }
    }

    /// Publishes an `audit.updated` event for an already-loaded audit detail snapshot.
    fn publish_audit_detail_updated(
        &self,
        detail: ReviewAuditDetailResponse,
        activity_text: &str,
    ) -> impl std::future::Future<Output = ()> + Send {
        async move {
            let decorated = self.decorate_audit_detail(detail);
            let ev = audit_event(
                "audit.updated",
                &decorated.audit.review_id,
                decorated.audit.revision,
                &decorated.audit.id,
                audit_status_label(decorated.audit.status),
                0,
            );
            self.publish_audit_event(ev, Some(decorated), false, activity_text)
                .await;
        }
    }

    /// Clears live progress on terminal transitions and emits final audit SSE notifications.
    fn publish_finalized_audit(
        &self,
        detail: ReviewAuditDetailResponse,
    ) -> impl std::future::Future<Output = ReviewAuditDetailResponse> + Send {
        async move {
            let detail = self.decorate_audit_detail(detail);
            if detail.audit.status.is_terminal() {
                self.hub().clear_audit_progress(&detail.audit.id);
            }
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
            let has_review_subs = self.hub().has_review_subscribers(&detail.audit.review_id);

            let mut updated_ev = audit_event(
                "audit.updated",
                &detail.audit.review_id,
                detail.audit.revision,
                &detail.audit.id,
                status_label,
                0,
            );
            if has_review_subs {
                updated_ev.audit_detail = Some(Box::new(detail.clone()));
            }
            self.hub().publish_review_event(updated_ev);

            if detail.audit.status == ReviewAuditStatus::AwaitingTriage {
                let mut triage_ev = audit_event(
                    "agent_review.ready_for_triage",
                    &detail.audit.review_id,
                    detail.audit.revision,
                    &detail.audit.id,
                    status_label,
                    0,
                );
                if has_review_subs {
                    triage_ev.audit_detail = Some(Box::new(detail.clone()));
                }
                self.hub().publish_review_event(triage_ev);
            }

            let activity = if activity_text.is_empty() {
                RefreshActivity::None
            } else {
                RefreshActivity::Audit {
                    action: status_label,
                    detail: &activity_text,
                }
            };
            publish_workspace_review_refresh_inner(self, &detail.audit.review_id, false, activity)
                .await;
            detail
        }
    }

    /// Emits incremental workspace refresh deltas for `review_id`.
    fn publish_workspace_review_refresh(
        &self,
        review_id: &str,
        affects_stats: bool,
        activity: Option<WorkspaceActivityItem>,
    ) -> impl std::future::Future<Output = ()> + Send {
        async move {
            publish_workspace_review_refresh_inner(
                self,
                review_id,
                affects_stats,
                activity.map_or(RefreshActivity::None, RefreshActivity::Explicit),
            )
            .await;
        }
    }
}

/// Shared publisher handle injected into Temporal server activities.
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
}

impl AuditPublisher for AuditEventPublisher {
    fn store(&self) -> &Store {
        &self.store
    }

    fn hub(&self) -> &EventHub {
        &self.hub
    }

    fn public_url(&self) -> &str {
        &self.public_url
    }

    fn temporal_ui_url(&self) -> &str {
        &self.temporal_ui_url
    }

    fn temporal_namespace(&self) -> &str {
        &self.temporal_namespace
    }
}

async fn publish_workspace_review_refresh_inner<P: AuditPublisher + ?Sized>(
    publisher: &P,
    review_id: &str,
    affects_stats: bool,
    activity: RefreshActivity<'_>,
) {
    if !publisher.hub().has_workspace_subscribers() {
        return;
    }
    let summary = publisher
        .store()
        .review_summary(review_id)
        .await
        .inspect_err(|err| {
            tracing::warn!(
                review_id,
                error = %err,
                "failed to load review summary for workspace refresh"
            );
        })
        .ok();
    let activity_item = match activity {
        RefreshActivity::None => None,
        RefreshActivity::Explicit(item) => Some(item),
        RefreshActivity::Audit { action, detail } => Some(WorkspaceActivityItem {
            seq: 0,
            kind: WorkspaceActivityKind::Audit,
            action: action.to_string(),
            project: summary
                .as_ref()
                .map_or_else(String::new, |s| s.review.project.clone()),
            target_id: review_id.to_string(),
            title: summary
                .as_ref()
                .map_or_else(|| review_id.to_string(), |s| s.review.title.clone()),
            detail: detail.to_string(),
            occurred_at: Some(Utc::now()),
        }),
    };
    if let Some(mut summary) = summary {
        summary.url = format_review_url(publisher.public_url(), &summary.review.id);
        publisher
            .hub()
            .publish_workspace_delta(WorkspaceDeltaChange::ReviewUpserted(Box::new(summary)));
    }
    if let Ok(snapshot) = publisher
        .store()
        .workspace_snapshot(1, 1)
        .await
        .inspect_err(|err| {
            tracing::warn!(
                review_id,
                error = %err,
                "failed to load workspace snapshot for refresh"
            );
        })
    {
        publisher
            .hub()
            .publish_workspace_delta(WorkspaceDeltaChange::ProjectsUpdated(snapshot.projects));
        if affects_stats {
            publisher
                .hub()
                .publish_workspace_delta(WorkspaceDeltaChange::StatsUpdated(snapshot.stats));
        }
    }
    if let Some(item) = activity_item {
        publisher
            .hub()
            .publish_workspace_delta(WorkspaceDeltaChange::ActivityAppended(item));
    }
}

/// Formats a Temporal Web UI workflow history URL when `temporal_ui_url` is set.
pub fn format_workflow_url(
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

/// Returns the canonical wire label for an audit status.
pub const fn audit_status_label(status: ReviewAuditStatus) -> &'static str {
    status.as_str()
}

/// Builds a `ReviewEvent` scoped to an audit lifecycle update.
pub fn audit_event(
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
