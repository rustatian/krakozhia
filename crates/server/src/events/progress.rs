//! In-memory live progress overlay replacing 5-second PostgreSQL heartbeat writes.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

use chrono::{DateTime, Utc};
use krakozhia_protocol::audit::{
    ReviewAuditDetailResponse, ReviewAuditRunStatus, ReviewAuditStatus, RunProgressUpdate,
};

/// In-memory live progress snapshot for one running audit node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveRunProgress {
    /// Latest human-readable stage text.
    pub stage_message: String,
    /// Latest active CLI session identifier.
    pub session_id: String,
    /// Timestamp when the first heartbeat arrived.
    pub started_at: DateTime<Utc>,
    /// Timestamp of the latest heartbeat.
    pub updated_at: DateTime<Utc>,
    /// True when the worker already uploaded a prompt archive for this node.
    pub has_prompt: bool,
}

#[derive(Default)]
struct ProgressState {
    by_audit: HashMap<String, HashMap<String, LiveRunProgress>>,
    audit_reviews: HashMap<String, String>,
}

/// Thread-safe map overlaying transient worker progress onto persisted audit snapshots.
#[derive(Default)]
pub struct LiveProgressMap {
    inner: Mutex<ProgressState>,
}

impl LiveProgressMap {
    /// Creates an empty progress map.
    pub fn new() -> Self {
        Self::default()
    }

    /// Caches `audit_id -> review_id` to skip repeated DB lookups on heartbeats.
    pub fn cache_audit_review_id(&self, audit_id: &str, review_id: &str) {
        let audit = audit_id.trim();
        let review = review_id.trim();
        if audit.is_empty() || review.is_empty() {
            return;
        }
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        guard
            .audit_reviews
            .insert(audit.to_string(), review.to_string());
    }

    /// Returns the cached `review_id` for `audit_id`, if present.
    pub fn cached_audit_review_id(&self, audit_id: &str) -> Option<String> {
        let guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        guard.audit_reviews.get(audit_id.trim()).cloned()
    }

    /// Records a best-effort worker heartbeat for `(audit_id, node_key)`.
    pub fn record_progress(&self, audit_id: &str, node_key: &str, update: &RunProgressUpdate) {
        let audit = audit_id.trim();
        let node = node_key.trim();
        if audit.is_empty() || node.is_empty() {
            return;
        }
        let now = Utc::now();
        let stage = update.stage_message.trim();
        let session = update.session_id.trim();
        let has_prompt = !update.prompt_key.trim().is_empty();

        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let nodes = guard.by_audit.entry(audit.to_string()).or_default();
        if let Some(entry) = nodes.get_mut(node) {
            if !stage.is_empty() {
                entry.stage_message = stage.to_string();
            }
            if !session.is_empty() {
                entry.session_id = session.to_string();
            }
            entry.has_prompt |= has_prompt;
            entry.updated_at = now;
        } else {
            nodes.insert(
                node.to_string(),
                LiveRunProgress {
                    stage_message: stage.to_string(),
                    session_id: session.to_string(),
                    started_at: now,
                    updated_at: now,
                    has_prompt,
                },
            );
        }
    }

    /// Removes transient progress for one node after a terminal DB transition.
    pub fn clear_node(&self, audit_id: &str, node_key: &str) {
        let audit = audit_id.trim();
        let node = node_key.trim();
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(nodes) = guard.by_audit.get_mut(audit) {
            nodes.remove(node);
            if nodes.is_empty() {
                guard.by_audit.remove(audit);
            }
        }
    }

    /// Removes all transient progress and cached mapping for a terminal or deleted audit.
    pub fn clear_audit(&self, audit_id: &str) {
        let audit = audit_id.trim();
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        guard.by_audit.remove(audit);
        guard.audit_reviews.remove(audit);
    }

    /// Overlays live progress onto queued or running nodes in `detail`.
    pub fn overlay_detail(&self, detail: &mut ReviewAuditDetailResponse) {
        if detail.audit.status.is_terminal() {
            self.clear_audit(&detail.audit.id);
            return;
        }
        let snapshot = {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            guard
                .audit_reviews
                .insert(detail.audit.id.clone(), detail.audit.review_id.clone());
            guard.by_audit.get(&detail.audit.id).cloned()
        };
        let Some(nodes) = snapshot else {
            return;
        };

        let mut any_running = false;
        for run in &mut detail.runs {
            if !matches!(
                run.status,
                ReviewAuditRunStatus::Queued | ReviewAuditRunStatus::Running
            ) {
                continue;
            }
            let Some(prog) = nodes.get(&run.node_key) else {
                continue;
            };
            run.status = ReviewAuditRunStatus::Running;
            run.started_at.get_or_insert(prog.started_at);
            if !prog.stage_message.is_empty() {
                run.stage_message = prog.stage_message.clone();
            }
            if !prog.session_id.is_empty() {
                run.session_id = prog.session_id.clone();
            }
            run.has_prompt |= prog.has_prompt;
            if prog.updated_at > run.updated_at {
                run.updated_at = prog.updated_at;
            }
            any_running = true;
        }
        if any_running && detail.audit.status == ReviewAuditStatus::Queued {
            detail.audit.status = ReviewAuditStatus::Reviewing;
        }
    }
}
