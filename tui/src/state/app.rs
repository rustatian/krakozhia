use std::time::Duration;

use crate::api::{
    ReviewAuditDetail, ReviewAuditRunPrompt, ReviewDetail, ReviewStreamEvent, ReviewStreamItem,
};
use crate::pb;
use crate::rex::{RexBlockedKind, RexStatusReport, RexStatusState};

use super::detail::{DetailState, RevisionNotice};
use super::guards::{approve_disabled_reason, can_approve_summary, is_blocking_audit_status};
use super::inbox::InboxState;

pub const ACTIVE_TICK_INTERVAL: Duration = Duration::from_millis(85);
pub const IDLE_TICK_INTERVAL: Duration = Duration::from_millis(1000);
pub const SPINNER_FRAMES: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];
pub const EDGE_PULSE_STEPS: usize = 8;
// LCM of SPINNER_FRAMES.len() (10) and EDGE_PULSE_STEPS (8) so both wrap together.
const FRAME_CYCLE: usize = 40;
const REX_APP_NAME: &str = "krakozhia-tui";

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

/// Active sub-window inside the `Audit Prompts` modal.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PromptsPane {
    #[default]
    List,
    Body,
}

impl PromptsPane {
    /// Switches focus between the reviewer list and prompt body pane.
    pub const fn toggle(self) -> Self {
        match self {
            Self::List => Self::Body,
            Self::Body => Self::List,
        }
    }
}

/// Active overlay dialog state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModalState {
    Help,
    ConfirmDelete {
        review_id: String,
        title: String,
    },
    ConfirmApprove {
        review_id: String,
        title: String,
    },
    StartAudit {
        mode: pb::AuditMode,
        base_revision: i32,
    },
    Prompts {
        loading: bool,
        error: Option<String>,
        pane: PromptsPane,
        selected_index: usize,
        scroll: usize,
        prompts: Vec<ReviewAuditRunPrompt>,
    },
    Search {
        query: String,
    },
    DesignDoc {
        scroll: usize,
    },
    SubmitFixPlan {
        queued_count: usize,
        use_queued: bool,
    },
    RevisionPicker {
        selected_index: usize,
    },
}

/// Side effect requested by `AppState::apply_review_stream_item`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamEffect {
    None,
    RefreshDetail,
    Deleted,
}

/// Adaptive animation clock driving spinners and edge pulse indicators.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AnimClock {
    frame: usize,
}

impl AnimClock {
    /// Creates a clock starting at frame zero.
    pub const fn new() -> Self {
        Self { frame: 0 }
    }

    /// Returns the current frame index within the animation cycle.
    pub const fn frame(&self) -> usize {
        self.frame
    }

    /// Advances the clock by one frame.
    pub fn tick(&mut self) {
        self.frame = (self.frame + 1) % FRAME_CYCLE;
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

    /// Returns the current edge pulse step in `0..EDGE_PULSE_STEPS`.
    pub const fn edge_pulse_phase(&self) -> usize {
        self.frame % EDGE_PULSE_STEPS
    }
}

/// Pure synchronous root state machine for the Krakozhia TUI.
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

fn is_detail_agent_online(detail_state: &DetailState) -> bool {
    if detail_state.agent_status != pb::AgentPresenceStatus::Unspecified {
        matches!(
            detail_state.agent_status,
            pb::AgentPresenceStatus::Listening | pb::AgentPresenceStatus::Replying
        )
    } else {
        detail_state.detail.as_ref().is_some_and(|d| d.agent_online)
    }
}

fn is_review_closed(status: pb::ReviewStatus) -> bool {
    matches!(
        status,
        pb::ReviewStatus::Approved | pb::ReviewStatus::Archived
    )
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

fn audit_detail_progress(audit: &ReviewAuditDetail) -> Option<u8> {
    let total = audit.runs.len();
    if total == 0 {
        return None;
    }
    let finished = audit
        .runs
        .iter()
        .filter(|run| {
            matches!(
                run.status,
                pb::AuditRunStatus::Completed
                    | pb::AuditRunStatus::Skipped
                    | pb::AuditRunStatus::Failed
            )
        })
        .count();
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

    /// Replaces workspace collections from a `WorkspaceSnapshot`.
    pub fn apply_workspace_snapshot(&mut self, snap: pb::WorkspaceSnapshot) {
        self.connected = true;
        self.inbox.apply_snapshot(snap);
    }

    /// Applies one incremental `WorkspaceDelta`.
    pub fn apply_workspace_delta(&mut self, delta: pb::WorkspaceDelta) {
        self.inbox.apply_delta(delta);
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
                    | ModalState::ConfirmApprove { .. }
                    | ModalState::StartAudit { .. }
                    | ModalState::Prompts { .. }
                    | ModalState::DesignDoc { .. }
                    | ModalState::SubmitFixPlan { .. }
                    | ModalState::RevisionPicker { .. }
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

    /// Applies a `WatchReviewEvents` stream item, returning to `Inbox` on `review.deleted`.
    pub fn apply_review_stream_item(&mut self, item: ReviewStreamItem) -> StreamEffect {
        match item {
            ReviewStreamItem::InitialState(init) => {
                if let Some(detail_state) = &mut self.detail
                    && (init.review_id.is_empty() || detail_state.review_id == init.review_id)
                {
                    if init.agent_status != pb::AgentPresenceStatus::Unspecified {
                        detail_state.agent_status = init.agent_status;
                    }
                    detail_state.watchers = init.watchers;
                    let next_online = is_detail_agent_online(detail_state);
                    let mut should_refresh = false;
                    if let Some(detail) = &mut detail_state.detail {
                        if init.agent_status != pb::AgentPresenceStatus::Unspecified {
                            detail.agent_online = next_online;
                        }
                        if init.review_status != pb::ReviewStatus::Unspecified {
                            detail.review.status = init.review_status;
                        }
                        if init.current_revision > 0 {
                            let is_newer = detail.revision.revision < init.current_revision;
                            detail.review.current_revision = init.current_revision;
                            if is_newer {
                                if !detail_state.follow_latest
                                    && detail_state.pending_revision_notice.as_ref().is_none_or(
                                        |notice| init.current_revision > notice.revision,
                                    )
                                {
                                    detail_state.pending_revision_notice = Some(RevisionNotice {
                                        revision: init.current_revision,
                                        message: format!(
                                            "New revision r{} is ready.",
                                            init.current_revision
                                        ),
                                    });
                                }
                                should_refresh = true;
                            }
                        }
                    }
                    if should_refresh {
                        return StreamEffect::RefreshDetail;
                    }
                }
                StreamEffect::None
            }
            ReviewStreamItem::Event(ev) => self.apply_review_event(*ev),
        }
    }

    fn apply_review_event(&mut self, ev: ReviewStreamEvent) -> StreamEffect {
        let active_review_id =
            self.detail
                .as_ref()
                .map(|d| d.review_id.as_str())
                .or(match &self.route {
                    Route::Detail { review_id } => Some(review_id.as_str()),
                    Route::Inbox => None,
                });
        if !ev.review_id.is_empty()
            && active_review_id.is_some_and(|id| id != ev.review_id.as_str())
        {
            return StreamEffect::None;
        }

        if ev.event == "review.deleted" {
            let deleted_id = if !ev.review_id.is_empty() {
                ev.review_id
            } else {
                active_review_id.unwrap_or_default().to_string()
            };
            self.clear_deleted_review(&deleted_id);
            self.set_toast(ToastLevel::Info, "Review was deleted.");
            return StreamEffect::Deleted;
        }

        let Some(detail_state) = &mut self.detail else {
            return StreamEffect::None;
        };

        match ev.event.as_str() {
            "presence" => {
                let was_online = is_detail_agent_online(detail_state);
                detail_state.agent_status = ev.agent_status;
                detail_state.watchers = ev.watchers;
                let next_online = is_detail_agent_online(detail_state);
                if let Some(detail) = &mut detail_state.detail {
                    detail.agent_online = next_online;
                }
                if next_online != was_online {
                    StreamEffect::RefreshDetail
                } else {
                    StreamEffect::None
                }
            }
            "audit.updated" | "findings.fix_approved" | "agent_review.ready_for_triage" => {
                let audit_ok = ev
                    .audit_detail
                    .filter(|audit| !audit.audit.id.is_empty())
                    .is_some_and(|audit| detail_state.apply_audit_detail(audit));
                let summary_ok = ev
                    .review_summary
                    .is_none_or(|summary| detail_state.apply_review_summary_delta(summary));
                if audit_ok && summary_ok {
                    StreamEffect::None
                } else {
                    StreamEffect::RefreshDetail
                }
            }
            "review.status" => {
                if ev
                    .review_summary
                    .is_some_and(|summary| detail_state.apply_review_summary_delta(summary))
                {
                    StreamEffect::None
                } else {
                    StreamEffect::RefreshDetail
                }
            }
            "revision.created" => StreamEffect::RefreshDetail,
            "revision.ready" => {
                let current_rev = detail_state
                    .detail
                    .as_ref()
                    .map_or(detail_state.viewed_revision, |d| d.revision.revision);
                if detail_state.follow_latest {
                    detail_state.pending_revision_notice = None;
                } else if ev.revision > current_rev
                    && detail_state
                        .pending_revision_notice
                        .as_ref()
                        .is_none_or(|notice| ev.revision > notice.revision)
                {
                    detail_state.pending_revision_notice = Some(RevisionNotice {
                        revision: ev.revision,
                        message: format!("New revision r{} is ready.", ev.revision),
                    });
                }
                StreamEffect::RefreshDetail
            }
            _ => StreamEffect::None,
        }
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
            return detail
                .latest_audit
                .as_ref()
                .is_some_and(|audit| is_blocking_audit_status(audit.audit.status));
        }
        self.inbox
            .reviews
            .iter()
            .find(|summary| summary.review.id == detail_state.review_id)
            .and_then(|summary| summary.audit_summary.as_ref())
            .is_some_and(|audit| is_blocking_audit_status(audit.status))
    }

    /// Returns true when either the viewed review or an inbox review has a blocking audit.
    pub fn has_active_audit(&self) -> bool {
        let loaded_detail = self.detail.as_ref().and_then(|d| d.detail.as_ref());
        let detail_review_id = loaded_detail.map(|d| d.review.id.as_str());
        if loaded_detail
            .and_then(|d| d.latest_audit.as_ref())
            .is_some_and(|audit| is_blocking_audit_status(audit.audit.status))
        {
            return true;
        }
        self.inbox.reviews.iter().any(|summary| {
            if detail_review_id == Some(summary.review.id.as_str()) {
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
            if detail.review.status == pb::ReviewStatus::Approved {
                return rex_report(RexStatusState::Done, title, None);
            }
            if detail.review.status == pb::ReviewStatus::Archived {
                return rex_report(RexStatusState::Idle, title, None);
            }
            if let Some(audit) = detail.latest_audit.as_ref() {
                let failed_runs = audit
                    .runs
                    .iter()
                    .filter(|run| run.status == pb::AuditRunStatus::Failed)
                    .count();
                if audit.audit.status == pb::AuditStatus::Failed || failed_runs > 0 {
                    let msg = if failed_runs > 0 {
                        format!("{failed_runs} audit run(s) failed")
                    } else {
                        "Audit failed".to_string()
                    };
                    return rex_report(RexStatusState::Error, title, Some(msg));
                }
                if audit.audit.status == pb::AuditStatus::AwaitingHuman {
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
                .is_some_and(|audit| audit.audit.status == pb::AuditStatus::Completed)
            {
                return rex_report(RexStatusState::Done, title, None);
            }
            return rex_report(RexStatusState::Idle, title, None);
        }

        if let Some(active) = self.inbox.reviews.iter().find(|summary| {
            summary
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
                    audit.status == pb::AuditStatus::Failed || audit.failed_reviewers > 0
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
                    .is_some_and(|audit| audit.status == pb::AuditStatus::AwaitingHuman)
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
                summary.review.status == pb::ReviewStatus::Approved
                    || (summary.review.status != pb::ReviewStatus::Archived
                        && summary
                            .audit_summary
                            .as_ref()
                            .is_some_and(|audit| audit.status == pb::AuditStatus::Completed))
            })
        {
            return rex_report(RexStatusState::Done, None, None);
        }
        rex_report(RexStatusState::Idle, None, None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::{
        ReviewAudit, ReviewAuditDetail, ReviewAuditRun, ReviewAuditSummary, ReviewInfo,
        ReviewRevision, ReviewRevisionInfo, ReviewStreamEvent, ReviewSummary,
    };
    use crate::rex::{RexBlockedKind, RexStatusState};
    use crate::state::detail::DetailTab;

    fn detail_with_audit(
        review_status: pb::ReviewStatus,
        audit_status: Option<pb::AuditStatus>,
        runs: Vec<ReviewAuditRun>,
    ) -> ReviewDetail {
        ReviewDetail {
            review: ReviewInfo {
                id: "rev_1".to_string(),
                title: "Refactor state".to_string(),
                status: review_status,
                current_revision: 2,
                ..Default::default()
            },
            revisions: vec![ReviewRevisionInfo {
                revision: 2,
                status: pb::RevisionStatus::Ready,
                ..Default::default()
            }],
            revision: ReviewRevision {
                revision: 2,
                status: pb::RevisionStatus::Ready,
                ..Default::default()
            },
            latest_audit: audit_status.map(|status| ReviewAuditDetail {
                audit: ReviewAudit {
                    id: "aud_1".to_string(),
                    revision: 2,
                    status,
                    ..Default::default()
                },
                runs,
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    #[test]
    fn anim_clock_interval_spinner_and_edge_pulse_wrap() {
        assert_eq!(AnimClock::tick_interval(true), Duration::from_millis(85));
        assert_eq!(AnimClock::tick_interval(false), Duration::from_millis(1000));

        let mut clock = AnimClock::new();
        assert_eq!(clock.spinner_char(), '⠋');
        assert_eq!(clock.edge_pulse_phase(), 0);

        for expected in SPINNER_FRAMES.iter().skip(1) {
            clock.tick();
            assert_eq!(clock.spinner_char(), *expected);
        }
        clock.tick();
        assert_eq!(clock.spinner_char(), '⠋');
        assert_eq!(clock.edge_pulse_phase(), 10 % EDGE_PULSE_STEPS);

        for _ in 0..30 {
            clock.tick();
        }
        assert_eq!(clock.spinner_char(), '⠋');
        assert_eq!(clock.edge_pulse_phase(), 0);
    }

    #[test]
    fn apply_review_detail_auto_selects_graph_tab_on_active_audit() {
        let mut app = AppState::new();
        app.route = Route::Detail {
            review_id: "rev_1".to_string(),
        };
        app.apply_review_detail(detail_with_audit(
            pb::ReviewStatus::Open,
            Some(pb::AuditStatus::Reviewing),
            Vec::new(),
        ));
        assert!(app.has_active_audit());
        assert_eq!(
            app.detail.as_ref().map(|d| d.active_tab),
            Some(DetailTab::Graph)
        );
    }

    #[test]
    fn apply_review_stream_item_returns_to_inbox_on_review_deleted() {
        let mut app = AppState::new();
        app.route = Route::Detail {
            review_id: "rev_1".to_string(),
        };
        app.modal = Some(ModalState::ConfirmDelete {
            review_id: "rev_1".to_string(),
            title: "Refactor state".to_string(),
        });
        app.inbox.reviews.push(ReviewSummary {
            review: ReviewInfo {
                id: "rev_1".to_string(),
                status: pb::ReviewStatus::Open,
                ..Default::default()
            },
            ..Default::default()
        });
        app.apply_review_detail(detail_with_audit(pb::ReviewStatus::Open, None, Vec::new()));

        let effect =
            app.apply_review_stream_item(ReviewStreamItem::Event(Box::new(ReviewStreamEvent {
                event: "review.deleted".to_string(),
                review_id: "rev_1".to_string(),
                ..Default::default()
            })));
        assert_eq!(effect, StreamEffect::Deleted);
        assert_eq!(app.route, Route::Inbox);
        assert!(app.detail.is_none());
        assert!(app.modal.is_none());
        assert!(app.inbox.reviews.is_empty());
    }

    #[test]
    fn revision_events_refresh_when_following_latest_and_pin_with_notice_when_not() {
        let mut app = AppState::new();
        app.route = Route::Detail {
            review_id: "rev_1".to_string(),
        };
        app.apply_review_detail(detail_with_audit(pb::ReviewStatus::Open, None, Vec::new()));
        if let Some(detail_state) = app.detail.as_mut() {
            detail_state.pending_revision_notice = Some(RevisionNotice {
                revision: 2,
                message: "stale".to_string(),
            });
        }

        let created =
            app.apply_review_stream_item(ReviewStreamItem::Event(Box::new(ReviewStreamEvent {
                event: "revision.created".to_string(),
                review_id: "rev_1".to_string(),
                revision: 3,
                ..Default::default()
            })));
        assert_eq!(created, StreamEffect::RefreshDetail);

        let ready =
            app.apply_review_stream_item(ReviewStreamItem::Event(Box::new(ReviewStreamEvent {
                event: "revision.ready".to_string(),
                review_id: "rev_1".to_string(),
                revision: 3,
                ..Default::default()
            })));
        assert_eq!(ready, StreamEffect::RefreshDetail);
        assert!(
            app.detail
                .as_ref()
                .is_some_and(|d| d.pending_revision_notice.is_none())
        );

        // When pinned to an older revision, revision.ready keeps view pinned and stores notice.
        if let Some(detail_state) = app.detail.as_mut() {
            detail_state.follow_latest = false;
        }
        let pinned_ready =
            app.apply_review_stream_item(ReviewStreamItem::Event(Box::new(ReviewStreamEvent {
                event: "revision.ready".to_string(),
                review_id: "rev_1".to_string(),
                revision: 4,
                ..Default::default()
            })));
        assert_eq!(pinned_ready, StreamEffect::RefreshDetail);
        assert_eq!(app.detail.as_ref().map(|d| d.viewed_revision), Some(2));
        assert_eq!(
            app.detail
                .as_ref()
                .and_then(|d| d.pending_revision_notice.as_ref())
                .map(|n| n.revision),
            Some(4)
        );
        // Older revision notice must not overwrite the newer one.
        let older_ready =
            app.apply_review_stream_item(ReviewStreamItem::Event(Box::new(ReviewStreamEvent {
                event: "revision.ready".to_string(),
                review_id: "rev_1".to_string(),
                revision: 3,
                ..Default::default()
            })));
        assert_eq!(older_ready, StreamEffect::RefreshDetail);
        assert_eq!(
            app.detail
                .as_ref()
                .and_then(|d| d.pending_revision_notice.as_ref())
                .map(|n| n.revision),
            Some(4)
        );
    }

    #[test]
    fn derive_rex_status_transitions_cover_working_blocked_error_done_idle() {
        let mut app = AppState::new();
        assert_eq!(app.derive_rex_status().state, RexStatusState::Idle);

        // Active audit reports Working with percentage progress.
        app.route = Route::Detail {
            review_id: "rev_1".to_string(),
        };
        app.apply_review_detail(detail_with_audit(
            pb::ReviewStatus::Open,
            Some(pb::AuditStatus::Reviewing),
            vec![
                ReviewAuditRun {
                    status: pb::AuditRunStatus::Completed,
                    ..Default::default()
                },
                ReviewAuditRun {
                    status: pb::AuditRunStatus::Running,
                    ..Default::default()
                },
            ],
        ));
        assert_eq!(
            app.derive_rex_status().state,
            RexStatusState::Working { progress: Some(50) }
        );

        // Failed run once audit is no longer blocking reports Error.
        app.apply_review_detail(detail_with_audit(
            pb::ReviewStatus::Open,
            Some(pb::AuditStatus::AwaitingHuman),
            vec![ReviewAuditRun {
                status: pb::AuditRunStatus::Failed,
                ..Default::default()
            }],
        ));
        assert_eq!(app.derive_rex_status().state, RexStatusState::Error);

        // Awaiting human with healthy runs reports Blocked(Permission).
        app.apply_review_detail(detail_with_audit(
            pb::ReviewStatus::Open,
            Some(pb::AuditStatus::AwaitingHuman),
            vec![ReviewAuditRun {
                status: pb::AuditRunStatus::Completed,
                ..Default::default()
            }],
        ));
        assert_eq!(
            app.derive_rex_status().state,
            RexStatusState::Blocked {
                kind: RexBlockedKind::Permission,
            }
        );

        // Ready for approval with no audit reports Blocked(Permission).
        app.apply_review_detail(detail_with_audit(pb::ReviewStatus::Open, None, Vec::new()));
        assert_eq!(
            app.derive_rex_status().state,
            RexStatusState::Blocked {
                kind: RexBlockedKind::Permission,
            }
        );

        // Approved review reports Done.
        app.apply_review_detail(detail_with_audit(
            pb::ReviewStatus::Approved,
            Some(pb::AuditStatus::Completed),
            Vec::new(),
        ));
        assert_eq!(app.derive_rex_status().state, RexStatusState::Done);

        // Inbox with active audit reports Working with progress.
        let mut inbox_app = AppState::new();
        inbox_app.inbox.reviews.push(ReviewSummary {
            review: ReviewInfo {
                id: "rev_9".to_string(),
                status: pb::ReviewStatus::Open,
                ..Default::default()
            },
            audit_summary: Some(ReviewAuditSummary {
                status: pb::AuditStatus::Reviewing,
                total_reviewers: 4,
                done_reviewers: 1,
                failed_reviewers: 1,
                ..Default::default()
            }),
            ..Default::default()
        });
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
        app.inbox.reviews.push(ReviewSummary {
            review: ReviewInfo {
                id: "rev_1".to_string(),
                status: pb::ReviewStatus::Open,
                ..Default::default()
            },
            audit_summary: Some(ReviewAuditSummary {
                status: pb::AuditStatus::Reviewing,
                ..Default::default()
            }),
            ..Default::default()
        });
        app.apply_review_detail(detail_with_audit(
            pb::ReviewStatus::Open,
            Some(pb::AuditStatus::Completed),
            Vec::new(),
        ));
        assert!(!app.has_active_audit());
    }

    #[test]
    fn non_presence_events_preserve_presence_fields_and_presence_updates_all_three() {
        let mut app = AppState::new();
        app.route = Route::Detail {
            review_id: "rev_1".to_string(),
        };
        let mut detail = detail_with_audit(pb::ReviewStatus::Open, None, Vec::new());
        detail.agent_online = true;
        app.apply_review_detail(detail);
        if let Some(detail_state) = app.detail.as_mut() {
            detail_state.agent_status = pb::AgentPresenceStatus::Replying;
            detail_state.watchers = 3;
        }

        for event_name in ["audit.updated", "review.status", "revision.created"] {
            let _ = app.apply_review_stream_item(ReviewStreamItem::Event(Box::new(
                ReviewStreamEvent {
                    event: event_name.to_string(),
                    review_id: "rev_1".to_string(),
                    ..Default::default()
                },
            )));
            let detail_state = app.detail.as_ref().expect("detail state present");
            assert_eq!(
                detail_state.agent_status,
                pb::AgentPresenceStatus::Replying,
                "event {event_name} changed agent_status"
            );
            assert_eq!(
                detail_state.watchers, 3,
                "event {event_name} changed watchers"
            );
            assert!(
                detail_state.detail.as_ref().is_some_and(|d| d.agent_online),
                "event {event_name} changed agent_online"
            );
        }

        let offline_effect =
            app.apply_review_stream_item(ReviewStreamItem::Event(Box::new(ReviewStreamEvent {
                event: "presence".to_string(),
                review_id: "rev_1".to_string(),
                agent_status: pb::AgentPresenceStatus::Offline,
                watchers: 0,
                ..Default::default()
            })));
        assert_eq!(offline_effect, StreamEffect::RefreshDetail);
        let detail_state = app.detail.as_ref().expect("detail state present");
        assert_eq!(detail_state.agent_status, pb::AgentPresenceStatus::Offline);
        assert_eq!(detail_state.watchers, 0);
        assert!(
            detail_state
                .detail
                .as_ref()
                .is_some_and(|d| !d.agent_online)
        );

        let online_effect =
            app.apply_review_stream_item(ReviewStreamItem::Event(Box::new(ReviewStreamEvent {
                event: "presence".to_string(),
                review_id: "rev_1".to_string(),
                agent_status: pb::AgentPresenceStatus::Listening,
                watchers: 2,
                ..Default::default()
            })));
        assert_eq!(online_effect, StreamEffect::RefreshDetail);
        let detail_state = app.detail.as_ref().expect("detail state present");
        assert_eq!(
            detail_state.agent_status,
            pb::AgentPresenceStatus::Listening
        );
        assert_eq!(detail_state.watchers, 2);
        assert!(detail_state.detail.as_ref().is_some_and(|d| d.agent_online));
    }

    #[test]
    fn derive_rex_status_ignores_error_and_awaiting_for_approved_or_archived_reviews() {
        struct DetailCase {
            name: &'static str,
            review_status: pb::ReviewStatus,
            audit_status: pb::AuditStatus,
            run_status: pb::AuditRunStatus,
            expected: RexStatusState,
        }
        let detail_cases = [
            DetailCase {
                name: "approved with failed audit reports done",
                review_status: pb::ReviewStatus::Approved,
                audit_status: pb::AuditStatus::Failed,
                run_status: pb::AuditRunStatus::Failed,
                expected: RexStatusState::Done,
            },
            DetailCase {
                name: "approved with awaiting human reports done",
                review_status: pb::ReviewStatus::Approved,
                audit_status: pb::AuditStatus::AwaitingHuman,
                run_status: pb::AuditRunStatus::Completed,
                expected: RexStatusState::Done,
            },
            DetailCase {
                name: "archived with completed audit reports idle",
                review_status: pb::ReviewStatus::Archived,
                audit_status: pb::AuditStatus::Completed,
                run_status: pb::AuditRunStatus::Completed,
                expected: RexStatusState::Idle,
            },
            DetailCase {
                name: "archived with failed audit reports idle",
                review_status: pb::ReviewStatus::Archived,
                audit_status: pb::AuditStatus::Failed,
                run_status: pb::AuditRunStatus::Failed,
                expected: RexStatusState::Idle,
            },
            DetailCase {
                name: "archived with awaiting human reports idle",
                review_status: pb::ReviewStatus::Archived,
                audit_status: pb::AuditStatus::AwaitingHuman,
                run_status: pb::AuditRunStatus::Completed,
                expected: RexStatusState::Idle,
            },
            DetailCase {
                name: "approved with active reviewing audit still reports working",
                review_status: pb::ReviewStatus::Approved,
                audit_status: pb::AuditStatus::Reviewing,
                run_status: pb::AuditRunStatus::Completed,
                expected: RexStatusState::Working { progress: Some(50) },
            },
        ];
        for case in detail_cases {
            let mut app = AppState::new();
            app.route = Route::Detail {
                review_id: "rev_1".to_string(),
            };
            let runs = if case.audit_status == pb::AuditStatus::Reviewing {
                vec![
                    ReviewAuditRun {
                        status: pb::AuditRunStatus::Completed,
                        ..Default::default()
                    },
                    ReviewAuditRun {
                        status: pb::AuditRunStatus::Running,
                        ..Default::default()
                    },
                ]
            } else {
                vec![ReviewAuditRun {
                    status: case.run_status,
                    ..Default::default()
                }]
            };
            app.apply_review_detail(detail_with_audit(
                case.review_status,
                Some(case.audit_status),
                runs,
            ));
            assert_eq!(
                app.derive_rex_status().state,
                case.expected,
                "{}",
                case.name
            );
        }

        struct InboxCase {
            name: &'static str,
            review_status: pb::ReviewStatus,
            audit_status: pb::AuditStatus,
            failed_reviewers: i32,
            expected: RexStatusState,
        }
        let inbox_cases = [
            InboxCase {
                name: "inbox approved with historical failed reviewers reports done",
                review_status: pb::ReviewStatus::Approved,
                audit_status: pb::AuditStatus::Completed,
                failed_reviewers: 1,
                expected: RexStatusState::Done,
            },
            InboxCase {
                name: "inbox approved with awaiting human reports done",
                review_status: pb::ReviewStatus::Approved,
                audit_status: pb::AuditStatus::AwaitingHuman,
                failed_reviewers: 0,
                expected: RexStatusState::Done,
            },
            InboxCase {
                name: "inbox archived with completed audit reports idle",
                review_status: pb::ReviewStatus::Archived,
                audit_status: pb::AuditStatus::Completed,
                failed_reviewers: 0,
                expected: RexStatusState::Idle,
            },
            InboxCase {
                name: "inbox archived with failed audit reports idle",
                review_status: pb::ReviewStatus::Archived,
                audit_status: pb::AuditStatus::Failed,
                failed_reviewers: 1,
                expected: RexStatusState::Idle,
            },
            InboxCase {
                name: "inbox archived with awaiting human reports idle",
                review_status: pb::ReviewStatus::Archived,
                audit_status: pb::AuditStatus::AwaitingHuman,
                failed_reviewers: 0,
                expected: RexStatusState::Idle,
            },
        ];
        for case in inbox_cases {
            let mut app = AppState::new();
            app.inbox.reviews.push(ReviewSummary {
                review: ReviewInfo {
                    id: "rev_9".to_string(),
                    status: case.review_status,
                    ..Default::default()
                },
                audit_summary: Some(ReviewAuditSummary {
                    status: case.audit_status,
                    total_reviewers: 2,
                    done_reviewers: 1,
                    failed_reviewers: case.failed_reviewers,
                    ..Default::default()
                }),
                ..Default::default()
            });
            assert_eq!(
                app.derive_rex_status().state,
                case.expected,
                "{}",
                case.name
            );
        }
    }

    #[test]
    fn initial_state_guards_unspecified_presence_and_syncs_agent_online() {
        use crate::api::ReviewInitialState;

        let mut app = AppState::new();
        app.route = Route::Detail {
            review_id: "rev_1".to_string(),
        };
        let mut detail = detail_with_audit(pb::ReviewStatus::Open, None, Vec::new());
        detail.agent_online = true;
        app.apply_review_detail(detail);
        if let Some(d) = app.detail.as_mut() {
            d.agent_status = pb::AgentPresenceStatus::Listening;
        }

        let _ = app.apply_review_stream_item(ReviewStreamItem::InitialState(ReviewInitialState {
            review_id: "rev_1".to_string(),
            agent_status: pb::AgentPresenceStatus::Unspecified,
            watchers: 2,
            ..Default::default()
        }));
        let d = app.detail.as_ref().expect("detail");
        assert_eq!(d.agent_status, pb::AgentPresenceStatus::Listening);
        assert!(d.detail.as_ref().is_some_and(|det| det.agent_online));

        let _ = app.apply_review_stream_item(ReviewStreamItem::InitialState(ReviewInitialState {
            review_id: "rev_1".to_string(),
            agent_status: pb::AgentPresenceStatus::Offline,
            watchers: 0,
            ..Default::default()
        }));
        let d = app.detail.as_ref().expect("detail");
        assert_eq!(d.agent_status, pb::AgentPresenceStatus::Offline);
        assert!(d.detail.as_ref().is_some_and(|det| !det.agent_online));
    }

    #[test]
    fn initial_state_refreshes_stale_revision_when_following_or_pinned() {
        use crate::api::ReviewInitialState;

        let mut following = AppState::new();
        following.route = Route::Detail {
            review_id: "rev_1".to_string(),
        };
        following.apply_review_detail(detail_with_audit(pb::ReviewStatus::Open, None, Vec::new()));
        let effect = following.apply_review_stream_item(ReviewStreamItem::InitialState(
            ReviewInitialState {
                review_id: "rev_1".to_string(),
                current_revision: 3,
                ..Default::default()
            },
        ));
        assert_eq!(effect, StreamEffect::RefreshDetail);
        assert_eq!(
            following
                .detail
                .as_ref()
                .and_then(|d| d.detail.as_ref())
                .map(|d| d.review.current_revision),
            Some(3)
        );
        assert!(
            following
                .detail
                .as_ref()
                .is_some_and(|d| d.pending_revision_notice.is_none())
        );

        let mut pinned = AppState::new();
        pinned.route = Route::Detail {
            review_id: "rev_1".to_string(),
        };
        pinned.apply_review_detail(detail_with_audit(pb::ReviewStatus::Open, None, Vec::new()));
        if let Some(detail_state) = pinned.detail.as_mut() {
            detail_state.follow_latest = false;
        }
        let pinned_effect =
            pinned.apply_review_stream_item(ReviewStreamItem::InitialState(ReviewInitialState {
                review_id: "rev_1".to_string(),
                current_revision: 4,
                ..Default::default()
            }));
        assert_eq!(pinned_effect, StreamEffect::RefreshDetail);
        assert_eq!(
            pinned
                .detail
                .as_ref()
                .and_then(|d| d.detail.as_ref())
                .map(|d| d.review.current_revision),
            Some(4)
        );
        assert_eq!(
            pinned
                .detail
                .as_ref()
                .and_then(|d| d.pending_revision_notice.as_ref())
                .map(|n| n.revision),
            Some(4)
        );
    }

    #[test]
    fn has_active_audit_for_current_review_ignores_unrelated_inbox_audits() {
        let mut app = AppState::new();
        app.inbox.reviews.push(ReviewSummary {
            review: ReviewInfo {
                id: "rev_other".to_string(),
                status: pb::ReviewStatus::Open,
                ..Default::default()
            },
            audit_summary: Some(ReviewAuditSummary {
                status: pb::AuditStatus::Reviewing,
                ..Default::default()
            }),
            ..Default::default()
        });
        assert!(!app.has_active_audit_for_current_review());
        assert!(app.has_active_audit());

        app.route = Route::Detail {
            review_id: "rev_1".to_string(),
        };
        app.apply_review_detail(detail_with_audit(pb::ReviewStatus::Open, None, Vec::new()));
        assert!(!app.has_active_audit_for_current_review());
        assert!(app.has_active_audit());

        app.apply_review_detail(detail_with_audit(
            pb::ReviewStatus::Open,
            Some(pb::AuditStatus::Queued),
            Vec::new(),
        ));
        assert!(app.has_active_audit_for_current_review());
    }
}
