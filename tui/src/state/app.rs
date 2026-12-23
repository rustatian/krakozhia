use std::time::Duration;

use crate::api::{ReviewAuditDetail, ReviewDetail, ReviewStreamEvent, ReviewStreamItem};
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
    Sidebar,
    Composer,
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
    pub remaining_ticks: u16,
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
        selected_index: usize,
    },
    Search {
        query: String,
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
    pub anim: AnimClock,
    pub connected: bool,
    pub last_error: Option<String>,
}

fn parse_comment_status(raw: &str) -> Option<pb::CommentStatus> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "open" => Some(pb::CommentStatus::Open),
        "addressed" => Some(pb::CommentStatus::Addressed),
        "resolved" => Some(pb::CommentStatus::Resolved),
        _ => None,
    }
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

    /// Stores a loaded `ReviewDetail` and auto-selects `DetailTab::Graph` on active audits.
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
                    detail_state.agent_status = init.agent_status;
                    detail_state.watchers = init.watchers;
                    detail_state.replying_comment_id = init.replying_comment_id;
                    if let Some(detail) = &mut detail_state.detail {
                        if init.review_status != pb::ReviewStatus::Unspecified {
                            detail.review.status = init.review_status;
                        }
                        if init.current_revision > 0 {
                            detail.review.current_revision = init.current_revision;
                        }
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
            if !deleted_id.is_empty() {
                self.inbox.remove_review(&deleted_id);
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
                )
            ) {
                self.modal = None;
            }
            self.toast = Some(ToastState {
                level: ToastLevel::Info,
                message: "Review was deleted.".to_string(),
                remaining_ticks: 4,
            });
            return StreamEffect::Deleted;
        }

        let Some(detail_state) = &mut self.detail else {
            return StreamEffect::None;
        };
        if ev.watchers > 0 {
            detail_state.watchers = ev.watchers;
        }
        if ev.agent_status != pb::AgentPresenceStatus::Unspecified {
            detail_state.agent_status = ev.agent_status;
        }
        detail_state.replying_comment_id = ev.replying_comment_id;

        match ev.event.as_str() {
            "file.viewed" => {
                if let Some(viewed) = ev.viewed
                    && detail_state.apply_file_viewed(ev.file_id, viewed)
                {
                    StreamEffect::None
                } else {
                    StreamEffect::RefreshDetail
                }
            }
            "comment.created" | "comment.replied" | "comment.status" => {
                let parent_status = (ev.event == "comment.replied")
                    .then(|| parse_comment_status(&ev.status))
                    .flatten();
                let comment_ok = ev.comment.is_some_and(|comment| {
                    detail_state.apply_comment_delta(comment, parent_status)
                });
                let summary_ok = ev
                    .review_summary
                    .is_none_or(|summary| detail_state.apply_review_summary_delta(summary));
                if comment_ok && summary_ok {
                    StreamEffect::None
                } else {
                    StreamEffect::RefreshDetail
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
                if ev.revision > current_rev {
                    let has_drafts = detail_state.has_unsaved_drafts();
                    if detail_state
                        .pending_revision_notice
                        .as_ref()
                        .is_none_or(|notice| ev.revision > notice.revision)
                    {
                        let message = if has_drafts {
                            format!(
                                "Revision r{} is ready. Open or compare when finished drafting.",
                                ev.revision
                            )
                        } else {
                            format!("New revision r{} is ready.", ev.revision)
                        };
                        detail_state.pending_revision_notice = Some(RevisionNotice {
                            revision: ev.revision,
                            message,
                        });
                    }
                    if has_drafts {
                        StreamEffect::None
                    } else {
                        StreamEffect::RefreshDetail
                    }
                } else {
                    StreamEffect::RefreshDetail
                }
            }
            _ => StreamEffect::None,
        }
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

    /// Returns true when the active review detail holds non-whitespace draft text.
    pub fn has_unsaved_drafts(&self) -> bool {
        self.detail
            .as_ref()
            .is_some_and(DetailState::has_unsaved_drafts)
    }

    /// Derives the `OSC 7501` Rex status report for the current application state.
    pub fn derive_rex_status(&self) -> RexStatusReport {
        if let Some(detail) = self.detail.as_ref().and_then(|d| d.detail.as_ref()) {
            let title = (!detail.review.title.is_empty()).then(|| detail.review.title.clone());
            if let Some(audit) = detail.latest_audit.as_ref() {
                if is_blocking_audit_status(audit.audit.status) {
                    let progress = audit_detail_progress(audit);
                    return rex_report(
                        RexStatusState::Working { progress },
                        title,
                        Some("Audit running".to_string()),
                    );
                }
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
            if !matches!(
                detail.review.status,
                pb::ReviewStatus::Approved | pb::ReviewStatus::Archived
            ) && approve_disabled_reason(detail).is_none()
            {
                return rex_report(
                    RexStatusState::Blocked {
                        kind: RexBlockedKind::Permission,
                    },
                    title,
                    Some("Ready for approval".to_string()),
                );
            }
            if detail.review.status == pb::ReviewStatus::Approved
                || detail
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
            summary.audit_summary.as_ref().is_some_and(|audit| {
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
            summary
                .audit_summary
                .as_ref()
                .is_some_and(|audit| audit.status == pb::AuditStatus::AwaitingHuman)
                || can_approve_summary(summary)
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
                    || summary
                        .audit_summary
                        .as_ref()
                        .is_some_and(|audit| audit.status == pb::AuditStatus::Completed)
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
        ReviewAudit, ReviewAuditDetail, ReviewAuditRun, ReviewAuditSummary, ReviewComment,
        ReviewCommentThread, ReviewInfo, ReviewRevision, ReviewRevisionInfo, ReviewStreamEvent,
        ReviewSummary,
    };
    use crate::rex::{RexBlockedKind, RexStatusState};
    use crate::state::detail::{ComposerState, ComposerTarget, DetailTab};

    fn detail_with_audit(
        review_status: pb::ReviewStatus,
        open_comment: bool,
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
            comments: if open_comment {
                vec![ReviewCommentThread {
                    root: ReviewComment {
                        status: pb::CommentStatus::Open,
                        ..Default::default()
                    },
                    replies: Vec::new(),
                }]
            } else {
                Vec::new()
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
            false,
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
        app.apply_review_detail(detail_with_audit(
            pb::ReviewStatus::Open,
            false,
            None,
            Vec::new(),
        ));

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
    fn has_unsaved_drafts_reflects_detail_composer() {
        let mut app = AppState::new();
        assert!(!app.has_unsaved_drafts());

        app.apply_review_detail(detail_with_audit(
            pb::ReviewStatus::Open,
            false,
            None,
            Vec::new(),
        ));
        if let Some(detail) = app.detail.as_mut() {
            detail.composer = Some(ComposerState {
                target: ComposerTarget::GeneralComment,
                body: "Draft comment".to_string(),
            });
        }
        assert!(app.has_unsaved_drafts());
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
            false,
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
            true,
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
            true,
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
        app.apply_review_detail(detail_with_audit(
            pb::ReviewStatus::Open,
            false,
            None,
            Vec::new(),
        ));
        assert_eq!(
            app.derive_rex_status().state,
            RexStatusState::Blocked {
                kind: RexBlockedKind::Permission,
            }
        );

        // Approved review reports Done.
        app.apply_review_detail(detail_with_audit(
            pb::ReviewStatus::Approved,
            false,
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
            false,
            Some(pb::AuditStatus::Completed),
            Vec::new(),
        ));
        assert!(!app.has_active_audit());
    }
}
