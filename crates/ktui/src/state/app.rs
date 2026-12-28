use std::time::Duration;

use crate::rex::{RexStatusReport, RexStatusState};
use krakozhia_protocol::audit::{
    ReviewAuditDetailResponse, ReviewAuditRunStatus, ReviewAuditStatus,
};
use krakozhia_protocol::review::{ReviewDetail, ReviewStatus, ReviewSummary};
use krakozhia_protocol::temporal::ReviewWorkflowState;

use super::detail::DetailState;
use super::guards::{can_approve_detail, can_approve_summary, is_blocking_audit_status};
use super::inbox::{InboxState, RunningPollUpdate};

const ACTIVE_TICK_INTERVAL: Duration = Duration::from_millis(85);
const IDLE_TICK_INTERVAL: Duration = Duration::from_millis(1000);
pub const SPINNER_FRAMES: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];
// Matches Rex's built-in `block-glyph-inspector` tab icon via OSC 7501 `app=`.
const REX_APP_NAME: &str = "inspector";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Route {
    #[default]
    Inbox,
    Detail {
        review_id: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastLevel {
    Info,
    Success,
    Warning,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToastState {
    pub level: ToastLevel,
    pub message: String,
}

/// Snapshot payload that `ConfirmSendQueue` displays and validates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfirmSendQueueModal {
    pub review_id: String,
    pub audit_id: String,
    pub finding_ids: Vec<i64>,
    pub unverified_count: usize,
}

/// Snapshot payload that `ConfirmDismissFinding` displays and validates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfirmDismissFindingModal {
    pub review_id: String,
    pub audit_id: String,
    pub finding_id: i64,
    pub finding_title: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModalState {
    Help { scroll: usize },
    Search { query: String },
    ConfirmSendQueue(Box<ConfirmSendQueueModal>),
    ConfirmDismissFinding(Box<ConfirmDismissFindingModal>),
}

/// Adaptive animation clock driving active node spinners.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AnimClock {
    frame: usize,
}

impl AnimClock {
    pub fn tick(&mut self) {
        self.frame = (self.frame + 1) % SPINNER_FRAMES.len();
    }

    pub const fn tick_interval(has_active_audit: bool) -> Duration {
        if has_active_audit {
            ACTIVE_TICK_INTERVAL
        } else {
            IDLE_TICK_INTERVAL
        }
    }

    pub const fn spinner_char(&self) -> char {
        SPINNER_FRAMES[self.frame % SPINNER_FRAMES.len()]
    }
}

/// Root TUI state machine.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AppState {
    pub route: Route,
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

fn detail_has_blocking_audit(detail: &ReviewDetail) -> bool {
    !detail.review.status.is_closed()
        && detail
            .latest_audit
            .as_ref()
            .is_some_and(|audit| is_blocking_audit_status(audit.audit.status))
}

fn summary_has_blocking_audit(summary: &ReviewSummary) -> bool {
    !summary.review.status.is_closed()
        && summary
            .audit_summary
            .as_ref()
            .is_some_and(|audit| is_blocking_audit_status(audit.status))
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

fn derive_detail_rex_status(detail: &ReviewDetail) -> RexStatusReport {
    let title = (!detail.review.title.is_empty()).then(|| detail.review.title.clone());
    match detail.review.status {
        ReviewStatus::Approved => return rex_report(RexStatusState::Done, title, None),
        ReviewStatus::Open => {}
    }

    if let Some(audit) = detail.latest_audit.as_ref() {
        if is_blocking_audit_status(audit.audit.status) {
            return rex_report(
                RexStatusState::Working {
                    progress: audit_detail_progress(audit),
                },
                title,
                Some("Audit running".to_string()),
            );
        }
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
                RexStatusState::Blocked,
                title,
                Some("Audit awaiting human review".to_string()),
            );
        }
        if audit.audit.status == ReviewAuditStatus::FixesApproved {
            return rex_report(RexStatusState::Idle, title, None);
        }
    }

    if can_approve_detail(detail) {
        return rex_report(
            RexStatusState::Blocked,
            title,
            Some("Ready for approval".to_string()),
        );
    }
    rex_report(RexStatusState::Idle, title, None)
}

fn derive_inbox_rex_status(reviews: &[ReviewSummary]) -> RexStatusReport {
    if let Some((active, audit)) = reviews.iter().find_map(|summary| {
        summary_has_blocking_audit(summary)
            .then(|| summary.audit_summary.as_ref().map(|audit| (summary, audit)))
            .flatten()
    }) {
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
    if let Some(failed) = reviews.iter().find(|summary| {
        !summary.review.status.is_closed()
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
    if let Some(blocked) = reviews.iter().find(|summary| {
        !summary.review.status.is_closed()
            && !summary
                .audit_summary
                .as_ref()
                .is_some_and(|audit| audit.status == ReviewAuditStatus::FixesApproved)
            && (summary
                .audit_summary
                .as_ref()
                .is_some_and(|audit| audit.status == ReviewAuditStatus::AwaitingHuman)
                || can_approve_summary(summary))
    }) {
        return rex_report(
            RexStatusState::Blocked,
            Some(blocked.review.title.clone()),
            Some("Review needs action".to_string()),
        );
    }
    if !reviews.is_empty()
        && reviews
            .iter()
            .all(|summary| summary.review.status == ReviewStatus::Approved)
    {
        return rex_report(RexStatusState::Done, None, None);
    }
    rex_report(RexStatusState::Idle, None, None)
}

impl AppState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn apply_running_inbox_reviews(
        &mut self,
        reviews: Vec<ReviewSummary>,
    ) -> RunningPollUpdate {
        self.connected = true;
        self.last_error = None;
        self.inbox.apply_running_reviews(reviews)
    }

    pub fn apply_completed_inbox_reviews(&mut self, reviews: Vec<ReviewSummary>) {
        self.connected = true;
        self.last_error = None;
        self.inbox.apply_completed_reviews(reviews);
    }

    /// Stores a toast and increments `toast_seq` so runtime expiry resets.
    pub fn set_toast(&mut self, level: ToastLevel, message: impl Into<String>) {
        self.toast_seq = self.toast_seq.wrapping_add(1);
        self.toast = Some(ToastState {
            level,
            message: message.into(),
        });
    }

    pub fn apply_workflow_state(&mut self, wf_state: ReviewWorkflowState) {
        let target_id = wf_state.detail.review.id.clone();
        let slot = match &mut self.detail {
            Some(existing) if existing.review_id == target_id => existing,
            _ => self.detail.insert(DetailState::new(target_id)),
        };
        slot.apply_detail(wf_state.detail);
        slot.warnings = wf_state.warnings;
    }

    pub fn has_active_audit_for_current_review(&self) -> bool {
        if !matches!(self.route, Route::Detail { .. }) {
            return false;
        }
        let Some(detail_state) = self.detail.as_ref() else {
            return false;
        };
        if let Some(detail) = detail_state.detail.as_ref() {
            return detail_has_blocking_audit(detail);
        }
        self.inbox
            .reviews
            .iter()
            .find(|summary| summary.review.id == detail_state.review_id)
            .is_some_and(summary_has_blocking_audit)
    }

    pub fn has_active_audit(&self) -> bool {
        let loaded_detail = self.detail.as_ref().and_then(|d| d.detail.as_ref());
        if loaded_detail.is_some_and(detail_has_blocking_audit) {
            return true;
        }
        let detail_review_id = loaded_detail.map(|d| d.review.id.as_str());
        self.inbox.reviews.iter().any(|summary| {
            detail_review_id != Some(summary.review.id.as_str())
                && summary_has_blocking_audit(summary)
        })
    }

    /// Derives the `OSC 7501` Rex status report for the current state.
    pub fn derive_rex_status(&self) -> RexStatusReport {
        if let Some(detail) = self.detail.as_ref().and_then(|d| d.detail.as_ref()) {
            derive_detail_rex_status(detail)
        } else {
            derive_inbox_rex_status(&self.inbox.reviews)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rex::RexStatusState;
    use krakozhia_protocol::audit::{ReviewAudit, ReviewAuditRun, ReviewAuditSummary};
    use krakozhia_protocol::review::Review;

    fn make_run(status: ReviewAuditRunStatus) -> ReviewAuditRun {
        ReviewAuditRun {
            status,
            ..Default::default()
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
                title: id.to_string(),
                status,
                current_revision: 1,
                ..Default::default()
            },
            audit_summary,
            ..Default::default()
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
                title: "Refactor state".to_string(),
                status: review_status,
                current_revision: 2,
                ..Default::default()
            },
            latest_audit: audit_status.map(|status| ReviewAuditDetailResponse {
                audit: ReviewAudit {
                    id: "aud_1".to_string(),
                    review_id: "rev_1".to_string(),
                    revision: 2,
                    status,
                    ..Default::default()
                },
                runs,
                findings: Vec::new(),
            }),
            ..Default::default()
        }
    }

    #[test]
    fn anim_clock_interval_and_spinner_wrap() {
        assert_eq!(AnimClock::tick_interval(true), Duration::from_millis(85));
        assert_eq!(AnimClock::tick_interval(false), Duration::from_millis(1000));

        let mut clock = AnimClock::default();
        assert_eq!(clock.spinner_char(), '⠋');

        for expected in SPINNER_FRAMES.iter().skip(1) {
            clock.tick();
            assert_eq!(clock.spinner_char(), *expected);
        }
        clock.tick();
        assert_eq!(clock.spinner_char(), '⠋');
        assert_eq!(clock.frame, 0);
    }

    #[test]
    fn derive_rex_status_transitions_cover_working_blocked_error_done_idle() {
        let mut app = AppState::new();
        assert_eq!(app.derive_rex_status().state, RexStatusState::Idle);
        assert_eq!(app.derive_rex_status().app.as_deref(), Some("inspector"));

        let wf_state = |status, audit_status, runs| ReviewWorkflowState {
            detail: detail_with_audit(status, audit_status, runs),
            ..Default::default()
        };

        app.route = Route::Detail {
            review_id: "rev_1".to_string(),
        };
        app.apply_workflow_state(ReviewWorkflowState {
            detail: detail_with_audit(
                ReviewStatus::Open,
                Some(ReviewAuditStatus::Reviewing),
                vec![
                    make_run(ReviewAuditRunStatus::Completed),
                    make_run(ReviewAuditRunStatus::Running),
                ],
            ),
            warnings: vec!["KB sync skipped: payload exceeds 1.50 MiB gate".to_string()],
            ..Default::default()
        });
        assert_eq!(
            app.detail.as_ref().map(|d| d.warnings.len()),
            Some(1),
            "workflow warnings must propagate into DetailState"
        );
        assert_eq!(
            app.derive_rex_status().state,
            RexStatusState::Working { progress: Some(50) }
        );

        app.apply_workflow_state(wf_state(
            ReviewStatus::Open,
            Some(ReviewAuditStatus::AwaitingHuman),
            vec![make_run(ReviewAuditRunStatus::Failed)],
        ));
        assert_eq!(app.detail.as_ref().map(|d| d.warnings.len()), Some(0));
        assert_eq!(app.derive_rex_status().state, RexStatusState::Error);

        app.apply_workflow_state(wf_state(
            ReviewStatus::Open,
            Some(ReviewAuditStatus::AwaitingHuman),
            vec![make_run(ReviewAuditRunStatus::Completed)],
        ));
        assert_eq!(app.derive_rex_status().state, RexStatusState::Blocked);

        app.apply_workflow_state(wf_state(
            ReviewStatus::Open,
            Some(ReviewAuditStatus::Completed),
            vec![make_run(ReviewAuditRunStatus::Completed)],
        ));
        assert_eq!(app.derive_rex_status().state, RexStatusState::Blocked);

        app.apply_workflow_state(wf_state(
            ReviewStatus::Open,
            Some(ReviewAuditStatus::FixesApproved),
            vec![make_run(ReviewAuditRunStatus::Completed)],
        ));
        assert_eq!(app.derive_rex_status().state, RexStatusState::Idle);

        app.apply_workflow_state(wf_state(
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

        let mut inbox_completed = AppState::new();
        inbox_completed.inbox.reviews.push(make_summary(
            "rev_10",
            ReviewStatus::Open,
            Some(ReviewAuditSummary {
                revision: 1,
                status: ReviewAuditStatus::Completed,
                ..Default::default()
            }),
        ));
        assert_eq!(
            inbox_completed.derive_rex_status().state,
            RexStatusState::Blocked
        );

        let mut inbox_fixes = AppState::new();
        inbox_fixes.inbox.reviews.push(make_summary(
            "rev_11",
            ReviewStatus::Open,
            Some(ReviewAuditSummary {
                revision: 1,
                status: ReviewAuditStatus::FixesApproved,
                ..Default::default()
            }),
        ));
        assert_eq!(inbox_fixes.derive_rex_status().state, RexStatusState::Idle);

        let mut inbox_approved = AppState::new();
        inbox_approved.inbox.reviews.push(make_summary(
            "rev_12",
            ReviewStatus::Approved,
            Some(ReviewAuditSummary {
                revision: 1,
                status: ReviewAuditStatus::Completed,
                ..Default::default()
            }),
        ));
        assert_eq!(
            inbox_approved.derive_rex_status().state,
            RexStatusState::Done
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
        app.apply_workflow_state(ReviewWorkflowState {
            detail: detail_with_audit(
                ReviewStatus::Open,
                Some(ReviewAuditStatus::Completed),
                Vec::new(),
            ),
            ..Default::default()
        });
        assert!(!app.has_active_audit());
    }

    #[test]
    fn closed_review_with_stale_blocking_audit_never_locks_active_or_working_state() {
        let mut inbox_app = AppState::new();
        inbox_app.inbox.reviews.push(make_summary(
            "rev_appr",
            ReviewStatus::Approved,
            Some(ReviewAuditSummary {
                status: ReviewAuditStatus::Reviewing,
                total_reviewers: 3,
                done_reviewers: 3,
                ..Default::default()
            }),
        ));
        assert!(!inbox_app.has_active_audit());
        assert_eq!(inbox_app.derive_rex_status().state, RexStatusState::Done);

        inbox_app.route = Route::Detail {
            review_id: "rev_appr".to_string(),
        };
        inbox_app.detail = Some(DetailState::new("rev_appr"));
        assert!(!inbox_app.has_active_audit_for_current_review());

        inbox_app.apply_workflow_state(ReviewWorkflowState {
            detail: detail_with_audit(
                ReviewStatus::Approved,
                Some(ReviewAuditStatus::Reviewing),
                vec![make_run(ReviewAuditRunStatus::Completed)],
            ),
            ..Default::default()
        });
        assert!(!inbox_app.has_active_audit());
        assert!(!inbox_app.has_active_audit_for_current_review());
        assert_eq!(inbox_app.derive_rex_status().state, RexStatusState::Done);
    }
}
