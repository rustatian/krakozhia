//! Bounded in-memory live progress overlay with tombstones and cached audit detail snapshots.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Mutex, PoisonError};

use chrono::{DateTime, Utc};
use krakozhia_protocol::audit::{
    ReviewAuditDetailResponse, ReviewAuditRunStatus, ReviewAuditStatus, ReviewStep,
    RunProgressUpdate,
};

const MAX_TRACKED_AUDITS: usize = 256;
const MAX_TOMBSTONES: usize = 1024;
const MAX_PROMPT_KEYS_PER_AUDIT: usize = 64;

/// In-memory live progress snapshot for one running audit step.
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
    /// True when the worker already uploaded a prompt archive for this step.
    pub has_prompt: bool,
}

#[derive(Default)]
struct AuditProgressEntry {
    review_id: String,
    steps: HashMap<ReviewStep, LiveRunProgress>,
    cached_detail: Option<ReviewAuditDetailResponse>,
    persisted_prompt_keys: HashSet<String>,
}

#[derive(Default)]
struct ProgressState {
    by_audit: HashMap<String, AuditProgressEntry>,
    audit_order: VecDeque<String>,
    tombstones: HashSet<String>,
    tombstone_order: VecDeque<String>,
}

impl ProgressState {
    fn touch_audit(&mut self, audit_id: &str, review_id: &str) -> Option<&mut AuditProgressEntry> {
        if self.tombstones.contains(audit_id) {
            return None;
        }
        if !self.by_audit.contains_key(audit_id) {
            while self.by_audit.len() >= MAX_TRACKED_AUDITS {
                if let Some(evicted) = self.audit_order.pop_front() {
                    self.by_audit.remove(&evicted);
                } else {
                    break;
                }
            }
            self.audit_order.push_back(audit_id.to_string());
            self.by_audit.insert(
                audit_id.to_string(),
                AuditProgressEntry {
                    review_id: review_id.to_string(),
                    ..Default::default()
                },
            );
        }
        let entry = self.by_audit.get_mut(audit_id)?;
        if !review_id.is_empty() {
            entry.review_id = review_id.to_string();
        }
        Some(entry)
    }

    fn clear_with_tombstone(&mut self, audit_id: &str) {
        self.by_audit.remove(audit_id);
        self.audit_order.retain(|id| id != audit_id);
        if self.tombstones.insert(audit_id.to_string()) {
            while self.tombstone_order.len() >= MAX_TOMBSTONES {
                if let Some(old) = self.tombstone_order.pop_front() {
                    self.tombstones.remove(&old);
                } else {
                    break;
                }
            }
            self.tombstone_order.push_back(audit_id.to_string());
        }
    }
}

/// Thread-safe bounded map overlaying transient worker progress onto cached audit snapshots.
#[derive(Default)]
pub struct LiveProgressMap {
    inner: Mutex<ProgressState>,
}

impl LiveProgressMap {
    /// Creates an empty bounded progress map.
    pub fn new() -> Self {
        Self::default()
    }

    /// Re-opens an audit for progress tracking (for example when retrying a failed step).
    pub fn reopen_audit(&self, audit_id: &str, detail: ReviewAuditDetailResponse) {
        let audit = audit_id.trim();
        if audit.is_empty() {
            return;
        }
        let review_id = detail.audit.review_id.clone();
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        guard.tombstones.remove(audit);
        guard.tombstone_order.retain(|id| id != audit);
        if let Some(entry) = guard.touch_audit(audit, &review_id) {
            entry.cached_detail = Some(detail);
        }
    }

    /// Caches a non-terminal audit detail snapshot for zero-DB-read heartbeat SSE broadcasts.
    pub fn cache_audit_detail(&self, detail: &ReviewAuditDetailResponse) {
        if detail.audit.status.is_terminal() {
            self.clear_audit(&detail.audit.id);
            return;
        }
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(entry) = guard.touch_audit(&detail.audit.id, &detail.audit.review_id) {
            entry.cached_detail = Some(detail.clone());
        }
    }

    /// Records a best-effort worker heartbeat for `(review_id, audit_id, step)`.
    ///
    /// Returns the overlaid cached `ReviewAuditDetailResponse` when available, or `None` when
    /// the audit has already been tombstoned.
    pub fn record_progress(
        &self,
        review_id: &str,
        audit_id: &str,
        step: ReviewStep,
        update: &RunProgressUpdate,
    ) -> (bool, Option<ReviewAuditDetailResponse>) {
        let audit = audit_id.trim();
        let review = review_id.trim();
        if audit.is_empty() {
            return (false, None);
        }
        let now = Utc::now();
        let stage = update.stage_message.trim();
        let session = update.session_id.trim();
        let has_prompt = !update.prompt_key.trim().is_empty();

        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(entry) = guard.touch_audit(audit, review) else {
            return (false, None);
        };
        if let Some(prog) = entry.steps.get_mut(&step) {
            if !stage.is_empty() {
                prog.stage_message = stage.to_string();
            }
            if !session.is_empty() {
                prog.session_id = session.to_string();
            }
            prog.has_prompt |= has_prompt;
            prog.updated_at = now;
        } else {
            entry.steps.insert(
                step,
                LiveRunProgress {
                    stage_message: stage.to_string(),
                    session_id: session.to_string(),
                    started_at: now,
                    updated_at: now,
                    has_prompt,
                },
            );
        }
        let cached = entry.cached_detail.clone().map(|mut detail| {
            apply_overlay_to_detail(&mut detail, &entry.steps);
            detail
        });
        (true, cached)
    }

    /// Records a prompt key as needing DB registration, returning `true` only on first sight.
    pub fn claim_prompt_key(&self, audit_id: &str, prompt_key: &str) -> bool {
        let audit = audit_id.trim();
        let key = prompt_key.trim();
        if audit.is_empty() || key.is_empty() {
            return false;
        }
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(entry) = guard.by_audit.get_mut(audit) else {
            return false;
        };
        if entry.persisted_prompt_keys.len() >= MAX_PROMPT_KEYS_PER_AUDIT {
            return false;
        }
        entry.persisted_prompt_keys.insert(key.to_string())
    }

    /// Removes a prompt key claim so a failed DB registration can retry on the next heartbeat.
    pub fn release_prompt_key(&self, audit_id: &str, prompt_key: &str) {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(entry) = guard.by_audit.get_mut(audit_id.trim()) {
            entry.persisted_prompt_keys.remove(prompt_key.trim());
        }
    }

    /// Clears all transient progress and records a tombstone for a terminal or deleted audit.
    pub fn clear_audit(&self, audit_id: &str) {
        let audit = audit_id.trim();
        if audit.is_empty() {
            return;
        }
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        guard.clear_with_tombstone(audit);
    }

    /// Overlays live progress onto queued or running steps in `detail`.
    pub fn overlay_detail(&self, detail: &mut ReviewAuditDetailResponse) {
        if detail.audit.status.is_terminal() {
            self.clear_audit(&detail.audit.id);
            return;
        }
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(entry) = guard.touch_audit(&detail.audit.id, &detail.audit.review_id) else {
            return;
        };
        entry.cached_detail = Some(detail.clone());
        apply_overlay_to_detail(detail, &entry.steps);
    }
}

fn apply_overlay_to_detail(
    detail: &mut ReviewAuditDetailResponse,
    steps: &HashMap<ReviewStep, LiveRunProgress>,
) {
    let mut any_running = false;
    for run in &mut detail.runs {
        if !matches!(
            run.status,
            ReviewAuditRunStatus::Queued | ReviewAuditRunStatus::Running
        ) {
            continue;
        }
        let Ok(step) = ReviewStep::from_node_key(&run.node_key) else {
            continue;
        };
        let Some(prog) = steps.get(&step) else {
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
