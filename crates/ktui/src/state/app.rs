use std::time::Duration;

use crate::rex::{RexBlockedKind, RexStatusReport, RexStatusState};
use krakozhia_protocol::audit::{
    ReviewAuditDetailResponse, ReviewAuditRunStatus, ReviewAuditStatus,
};
use krakozhia_protocol::review::{ReviewDetail, ReviewStatus, ReviewSummary};

use super::detail::DetailState;
use super::guards::{
    approve_disabled_reason, can_approve_summary, is_blocking_audit_status, is_review_closed,
};
use super::inbox::{InboxState, RunningPollUpdate};

pub const ACTIVE_TICK_INTERVAL: Duration = Duration::from_millis(85);
pub const IDLE_TICK_INTERVAL: Duration = Duration::from_millis(1000);
pub const SPINNER_FRAMES: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];
const REX_APP_NAME: &str = "ktui";

/// Top-level route displayed by the TUI.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Route {
    #[default]
    Inbox,
    Detail {
        review_id: String,
    },
}

/// Active keyboard focus pane.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum FocusPane {
    #[default]
    Main,
    Modal,
}

/// Visual severity level for transient toast messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastLevel {
    Info,
    Success,
    Warning,
    Error,
}

/// Transient toast notification rendered in the TUI footer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToastState {
    pub level: ToastLevel,
    pub message: String,
}

/// Snapshotted payload displayed and validated by `ConfirmSendConfirmed`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfirmSendConfirmedModal {
    pub review_id: String,
    pub audit_id: String,
    pub finding_ids: Vec<i64>,
    pub pending_count: usize,
}

/// Active overlay dialog state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModalState {
    Help,
    ConfirmDelete { review_id: String, title: String },
    Search { query: String },
    DesignDoc { scroll: usize },
    ConfirmSendConfirmed(Box<ConfirmSendConfirmedModal>),
}

/// Adaptive animation clock driving active node spinners.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AnimClock {
    frame: usize,
}

impl AnimClock {
    /// Creates a clock starting at frame zero.
    pub const fn new() -> Self {
        Self { frame: 0 }
    }

    /// Returns the current frame index within the spinner cycle.
    pub const fn frame(&self) -> usize {
        self.frame
    }

    /// Advances the clock by one frame.
    pub fn tick(&mut self) {
        self.frame = (self.frame + 1) % SPINNER_FRAMES.len();
    }

    /// Returns `85ms` during active audits and `1000ms` otherwise.
    pub const fn tick_interval(has_active_audit: bool) -> Duration {
        if has_active_audit {
            ACTIVE_TICK_INTERVAL
        } else {
            IDLE_TICK_INTERVAL
        }
    }

    /// Returns the current Braille spinner character.
    pub const fn spinner_char(&self) -> char {
        SPINNER_FRAMES[self.frame % SPINNER_FRAMES.len()]
    }
}

/// Pure synchronous root state machine for `ktui`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AppState {
    pub route: Route,
    pub focus: FocusPane,
    pub inbox: InboxState,
    pub detail: Option<DetailState>,
    pub modal: Option<ModalState>,
    pub toast: Option<ToastState>,
    pub toast_seq: u64,
    pub anim: AnimClock,
    pub connected: bool,
    pub last_error: Option<String>,
}

fn rex_report(
    state: RexStatusState,
    title: Option<String>,
    msg: Option<String>,
) -> RexStatusReport {
    RexStatusReport {
        state,
        app: Some(REX_APP_NAME.to_string()),
        title,
        msg,
    }
}

fn audit_detail_progress(audit: &ReviewAuditDetailResponse) -> Option<u8> {
    let mut total = 0usize;
    let mut finished = 0usize;
    for run in &audit.runs {
        if run.status == ReviewAuditRunStatus::Skipped {
            continue;
        }
        total += 1;
        if matches!(
            run.status,
            ReviewAuditRunStatus::Completed
                | ReviewAuditRunStatus::Failed
                | ReviewAuditRunStatus::Cancelled
        ) {
            finished += 1;
        }
    }
    if total == 0 {
        return None;
    }
    Some(((finished.saturating_mul(100)) / total).min(100) as u8)
}

fn summary_progress(done: i32, failed: i32, total: i32) -> Option<u8> {
    if total <= 0 {
        return None;
    }
    let finished = done.max(0).saturating_add(failed.max(0));
    Some(((finished.saturating_mul(100)) / total).clamp(0, 100) as u8)
}

impl AppState {
    /// Creates a fresh idle `AppState` on `Route::Inbox`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Replaces running inbox reviews from a `RunningOnly` Temporal Visibility poll.
    pub fn apply_running_inbox_reviews(
        &mut self,
        reviews: Vec<ReviewSummary>,
    ) -> RunningPollUpdate {
        self.connected = true;
        self.last_error = None;
        self.inbox.apply_running_reviews(reviews)
    }

    /// Replaces completed inbox reviews from a `CompletedOnly` Temporal Visibility fetch.
    pub fn apply_completed_inbox_reviews(&mut self, reviews: Vec<ReviewSummary>) {
        self.connected = true;
        self.last_error = None;
        self.inbox.apply_completed_reviews(reviews);
    }

    /// Stores a transient toast and advances `toast_seq` so runtime expiry re-arms.
    pub fn set_toast(&mut self, level: ToastLevel, message: impl Into<String>) {
        self.toast_seq = self.toast_seq.wrapping_add(1);
        self.toast = Some(ToastState {
            level,
            message: message.into(),
        });
    }

    /// Removes `deleted_id` from inbox state and clears active detail state when it matches.
    pub fn clear_deleted_review(&mut self, deleted_id: &str) -> bool {
        if !deleted_id.is_empty() {
            self.inbox.remove_review(deleted_id);
        }
        let matches_active = self
            .detail
            .as_ref()
            .is_some_and(|d| d.review_id == deleted_id)
            || matches!(&self.route, Route::Detail { review_id } if review_id == deleted_id);
        if !matches_active {
            return false;
        }
        self.detail = None;
        self.route = Route::Inbox;
        self.focus = FocusPane::Main;
        if matches!(
            self.modal,
            Some(
                ModalState::ConfirmDelete { .. }
                    | ModalState::DesignDoc { .. }
                    | ModalState::ConfirmSendConfirmed(_)
            )
        ) {
            self.modal = None;
        }
        true
    }

    /// Stores a loaded `ReviewDetail` into the active detail state.
    pub fn apply_review_detail(&mut self, detail: ReviewDetail) {
        let target_id = detail.review.id.clone();
        let slot = match &mut self.detail {
            Some(existing) if existing.review_id == target_id => existing,
            _ => self.detail.insert(DetailState::new(target_id)),
        };
        slot.apply_detail(detail);
    }

    /// Returns true when the currently viewed review has a blocking audit.
    pub fn has_active_audit_for_current_review(&self) -> bool {
        if !matches!(self.route, Route::Detail { .. }) {
            return false;
        }
        let Some(detail_state) = self.detail.as_ref() else {
            return false;
        };
        if let Some(detail) = detail_state.detail.as_ref() {
            return !is_review_closed(detail.review.status)
                && detail
                    .latest_audit
                    .as_ref()
                    .is_some_and(|audit| is_blocking_audit_status(audit.audit.status));
        }
        self.inbox
            .reviews
            .iter()
            .find(|summary| summary.review.id == detail_state.review_id)
            .filter(|summary| !is_review_closed(summary.review.status))
            .and_then(|summary| summary.audit_summary.as_ref())
            .is_some_and(|audit| is_blocking_audit_status(audit.status))
    }

    /// Returns true when either the viewed review or an inbox review has a blocking audit.
    pub fn has_active_audit(&self) -> bool {
        let loaded_detail = self.detail.as_ref().and_then(|d| d.detail.as_ref());
        let detail_review_id = loaded_detail.map(|d| d.review.id.as_str());
        if loaded_detail
            .filter(|d| !is_review_closed(d.review.status))
            .and_then(|d| d.latest_audit.as_ref())
            .is_some_and(|audit| is_blocking_audit_status(audit.audit.status))
        {
            return true;
        }
        self.inbox.reviews.iter().any(|summary| {
            if detail_review_id == Some(summary.review.id.as_str())
                || is_review_closed(summary.review.status)
            {
                return false;
            }
            summary
                .audit_summary
                .as_ref()
                .is_some_and(|audit| is_blocking_audit_status(audit.status))
        })
    }

    /// Derives the `OSC 7501` Rex status report for the current application state.
    pub fn derive_rex_status(&self) -> RexStatusReport {
        if let Some(detail) = self.detail.as_ref().and_then(|d| d.detail.as_ref()) {
            let title = (!detail.review.title.is_empty()).then(|| detail.review.title.clone());
            if detail.review.status == ReviewStatus::Approved {
                return rex_report(RexStatusState::Done, title, None);
            }
            if detail.review.status == ReviewStatus::Archived {
                return rex_report(RexStatusState::Idle, title, None);
            }
            if let Some(audit) = detail.latest_audit.as_ref()
                && is_blocking_audit_status(audit.audit.status)
            {
                let progress = audit_detail_progress(audit);
                return rex_report(
                    RexStatusState::Working { progress },
                    title,
                    Some("Audit running".to_string()),
                );
            }
            if let Some(audit) = detail.latest_audit.as_ref() {
                let failed_runs = audit
                    .runs
                    .iter()
                    .filter(|run| run.status == ReviewAuditRunStatus::Failed)
                    .count();
                if audit.audit.status == ReviewAuditStatus::Failed || failed_runs > 0 {
                    let msg = if failed_runs > 0 {
                        format!("{failed_runs} audit run(s) failed")
                    } else {
                        "Audit failed".to_string()
                    };
                    return rex_report(RexStatusState::Error, title, Some(msg));
                }
                if audit.audit.status == ReviewAuditStatus::AwaitingHuman {
                    return rex_report(
                        RexStatusState::Blocked {
                            kind: RexBlockedKind::Permission,
                        },
                        title,
                        Some("Audit awaiting human review".to_string()),
                    );
                }
            }
            if approve_disabled_reason(detail).is_none() {
                return rex_report(
                    RexStatusState::Blocked {
                        kind: RexBlockedKind::Permission,
                    },
                    title,
                    Some("Ready for approval".to_string()),
                );
            }
            if detail
                .latest_audit
                .as_ref()
                .is_some_and(|audit| audit.audit.status == ReviewAuditStatus::Completed)
            {
                return rex_report(RexStatusState::Done, title, None);
            }
            return rex_report(RexStatusState::Idle, title, None);
        }

        if let Some(active) = self.inbox.reviews.iter().find(|summary| {
            !is_review_closed(summary.review.status)
                && summary
                    .audit_summary
                    .as_ref()
                    .is_some_and(|audit| is_blocking_audit_status(audit.status))
        }) && let Some(audit) = active.audit_summary.as_ref()
        {
            return rex_report(
                RexStatusState::Working {
                    progress: summary_progress(
                        audit.done_reviewers,
                        audit.failed_reviewers,
                        audit.total_reviewers,
                    ),
                },
                Some(active.review.title.clone()),
                Some("Audit running".to_string()),
            );
        }
        if let Some(failed) = self.inbox.reviews.iter().find(|summary| {
            !is_review_closed(summary.review.status)
                && summary.audit_summary.as_ref().is_some_and(|audit| {
                    audit.status == ReviewAuditStatus::Failed || audit.failed_reviewers > 0
                })
        }) {
            return rex_report(
                RexStatusState::Error,
                Some(failed.review.title.clone()),
                Some("Audit run failed".to_string()),
            );
        }
        if let Some(blocked) = self.inbox.reviews.iter().find(|summary| {
            !is_review_closed(summary.review.status)
                && (summary
                    .audit_summary
                    .as_ref()
                    .is_some_and(|audit| audit.status == ReviewAuditStatus::AwaitingHuman)
                    || can_approve_summary(summary))
        }) {
            return rex_report(
                RexStatusState::Blocked {
                    kind: RexBlockedKind::Permission,
                },
                Some(blocked.review.title.clone()),
                Some("Review needs action".to_string()),
            );
        }
        if !self.inbox.reviews.is_empty()
            && self.inbox.reviews.iter().all(|summary| {
                summary.review.status == ReviewStatus::Approved
                    || (summary.review.status != ReviewStatus::Archived
                        && summary
                            .audit_summary
                            .as_ref()
                            .is_some_and(|audit| audit.status == ReviewAuditStatus::Completed))
            })
        {
            return rex_report(RexStatusState::Done, None, None);
        }
        rex_report(RexStatusState::Idle, None, None)
    }
}

#[cfg(test)]
mod tests {
    use chrono::{DateTime, Utc};

    use super::*;
    use crate::rex::{RexBlockedKind, RexStatusState};
    use krakozhia_protocol::audit::{
        ReviewAudit, ReviewAuditMode, ReviewAuditNodeKind, ReviewAuditRun, ReviewAuditSummary,
    };
    use krakozhia_protocol::review::{
        Review, ReviewRevision, ReviewRevisionInfo, RevisionStatus, SnapshotOrigin,
    };

    fn ts(secs: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(secs, 0).expect("timestamp")
    }

    fn make_run(status: ReviewAuditRunStatus) -> ReviewAuditRun {
        ReviewAuditRun {
            id: 0,
            audit_id: "aud_1".to_string(),
            reviewer: String::new(),
            node_key: String::new(),
            node_kind: ReviewAuditNodeKind::Reviewer,
            label: String::new(),
            model: String::new(),
            reasoning_effort: String::new(),
            focus_md: String::new(),
            assigned_skills: Vec::new(),
            raw_finding_count: 0,
            skip_reason: String::new(),
            status,
            stage_message: String::new(),
            session_id: String::new(),
            summary_md: String::new(),
            error_message: String::new(),
            started_at: None,
            finished_at: None,
            updated_at: ts(1_000),
        }
    }

    fn make_summary(
        id: &str,
        status: ReviewStatus,
        audit_summary: Option<ReviewAuditSummary>,
    ) -> ReviewSummary {
        ReviewSummary {
            review: Review {
                id: id.to_string(),
                project: "krakozhia".to_string(),
                repo_full_name: String::new(),
                title: id.to_string(),
                branch: String::new(),
                base_ref: String::new(),
                base_sha: String::new(),
                design_doc_md: String::new(),
                status,
                current_revision: 1,
                created_at: ts(1_000),
                updated_at: ts(1_000),
            },
            file_count: 0,
            added_lines: 0,
            deleted_lines: 0,
            latest_revision_status: RevisionStatus::Ready,
            audit_summary,
        }
    }

    fn detail_with_audit(
        review_status: ReviewStatus,
        audit_status: Option<ReviewAuditStatus>,
        runs: Vec<ReviewAuditRun>,
    ) -> ReviewDetail {
        ReviewDetail {
            review: Review {
                id: "rev_1".to_string(),
                project: "krakozhia".to_string(),
                repo_full_name: String::new(),
                title: "Refactor state".to_string(),
                branch: String::new(),
                base_ref: String::new(),
                base_sha: String::new(),
                design_doc_md: String::new(),
                status: review_status,
                current_revision: 2,
                created_at: ts(1_000),
                updated_at: ts(1_000),
            },
            revisions: vec![ReviewRevisionInfo {
                revision: 2,
                head_sha: String::new(),
                step_summary_md: String::new(),
                status: RevisionStatus::Ready,
                source_agent: String::new(),
                created_at: ts(1_000),
            }],
            revision: ReviewRevision {
                review_id: "rev_1".to_string(),
                revision: 2,
                base_sha: String::new(),
                head_sha: String::new(),
                summary_md: String::new(),
                step_summary_md: String::new(),
                snapshot_origin: SnapshotOrigin::Commit,
                status: RevisionStatus::Ready,
                source_agent: String::new(),
                created_at: ts(1_000),
            },
            latest_audit: audit_status.map(|status| ReviewAuditDetailResponse {
                audit: ReviewAudit {
                    id: "aud_1".to_string(),
                    review_id: "rev_1".to_string(),
                    revision: 2,
                    mode: ReviewAuditMode::Full,
                    base_revision: 0,
                    workflow_id: String::new(),
                    status,
                    triage_summary_md: String::new(),
                    error_message: String::new(),
                    graph_edges: Vec::new(),
                    created_at: ts(1_000),
                    updated_at: ts(1_000),
                },
                runs,
                findings: Vec::new(),
            }),
        }
    }

    #[test]
    fn anim_clock_interval_and_spinner_wrap() {
        assert_eq!(AnimClock::tick_interval(true), Duration::from_millis(85));
        assert_eq!(AnimClock::tick_interval(false), Duration::from_millis(1000));

        let mut clock = AnimClock::new();
        assert_eq!(clock.spinner_char(), '⠋');

        for expected in SPINNER_FRAMES.iter().skip(1) {
            clock.tick();
            assert_eq!(clock.spinner_char(), *expected);
        }
        clock.tick();
        assert_eq!(clock.spinner_char(), '⠋');
        assert_eq!(clock.frame(), 0);
    }

    #[test]
    fn derive_rex_status_transitions_cover_working_blocked_error_done_idle() {
        let mut app = AppState::new();
        assert_eq!(app.derive_rex_status().state, RexStatusState::Idle);
        assert_eq!(app.derive_rex_status().app.as_deref(), Some("ktui"));

        app.route = Route::Detail {
            review_id: "rev_1".to_string(),
        };
        app.apply_review_detail(detail_with_audit(
            ReviewStatus::Open,
            Some(ReviewAuditStatus::Reviewing),
            vec![
                make_run(ReviewAuditRunStatus::Completed),
                make_run(ReviewAuditRunStatus::Running),
            ],
        ));
        assert_eq!(
            app.derive_rex_status().state,
            RexStatusState::Working { progress: Some(50) }
        );

        app.apply_review_detail(detail_with_audit(
            ReviewStatus::Open,
            Some(ReviewAuditStatus::AwaitingHuman),
            vec![make_run(ReviewAuditRunStatus::Failed)],
        ));
        assert_eq!(app.derive_rex_status().state, RexStatusState::Error);

        app.apply_review_detail(detail_with_audit(
            ReviewStatus::Open,
            Some(ReviewAuditStatus::AwaitingHuman),
            vec![make_run(ReviewAuditRunStatus::Completed)],
        ));
        assert_eq!(
            app.derive_rex_status().state,
            RexStatusState::Blocked {
                kind: RexBlockedKind::Permission,
            }
        );

        app.apply_review_detail(detail_with_audit(
            ReviewStatus::Approved,
            Some(ReviewAuditStatus::Completed),
            Vec::new(),
        ));
        assert_eq!(app.derive_rex_status().state, RexStatusState::Done);

        let mut inbox_app = AppState::new();
        inbox_app.inbox.reviews.push(make_summary(
            "rev_9",
            ReviewStatus::Open,
            Some(ReviewAuditSummary {
                status: ReviewAuditStatus::Reviewing,
                total_reviewers: 4,
                done_reviewers: 1,
                failed_reviewers: 1,
                ..Default::default()
            }),
        ));
        assert_eq!(
            inbox_app.derive_rex_status().state,
            RexStatusState::Working { progress: Some(50) }
        );
    }

    #[test]
    fn has_active_audit_prefers_loaded_detail_over_stale_inbox_row() {
        let mut app = AppState::new();
        app.route = Route::Detail {
            review_id: "rev_1".to_string(),
        };
        app.inbox.reviews.push(make_summary(
            "rev_1",
            ReviewStatus::Open,
            Some(ReviewAuditSummary {
                status: ReviewAuditStatus::Reviewing,
                ..Default::default()
            }),
        ));
        app.apply_review_detail(detail_with_audit(
            ReviewStatus::Open,
            Some(ReviewAuditStatus::Completed),
            Vec::new(),
        ));
        assert!(!app.has_active_audit());
    }

    #[test]
    fn closed_review_with_stale_blocking_audit_never_locks_active_or_working_state() {
        let mut inbox_app = AppState::new();
        inbox_app.inbox.reviews.push(make_summary(
            "rev_arch",
            ReviewStatus::Archived,
            Some(ReviewAuditSummary {
                status: ReviewAuditStatus::AwaitingTriage,
                total_reviewers: 3,
                done_reviewers: 3,
                ..Default::default()
            }),
        ));
        assert!(!inbox_app.has_active_audit());
        assert_eq!(inbox_app.derive_rex_status().state, RexStatusState::Idle);

        inbox_app.route = Route::Detail {
            review_id: "rev_arch".to_string(),
        };
        inbox_app.detail = Some(DetailState::new("rev_arch"));
        assert!(!inbox_app.has_active_audit_for_current_review());

        inbox_app.apply_review_detail(detail_with_audit(
            ReviewStatus::Archived,
            Some(ReviewAuditStatus::AwaitingTriage),
            vec![make_run(ReviewAuditRunStatus::Completed)],
        ));
        assert!(!inbox_app.has_active_audit());
        assert!(!inbox_app.has_active_audit_for_current_review());
        assert_eq!(inbox_app.derive_rex_status().state, RexStatusState::Idle);

        inbox_app.apply_review_detail(detail_with_audit(
            ReviewStatus::Approved,
            Some(ReviewAuditStatus::AwaitingTriage),
            vec![make_run(ReviewAuditRunStatus::Completed)],
        ));
        assert!(!inbox_app.has_active_audit());
        assert_eq!(inbox_app.derive_rex_status().state, RexStatusState::Done);
    }
}
