use std::time::Duration;

use crate::api::{
    AgentStatus, AuditPromptRecord, ReviewAuditDetailResponse, ReviewAuditMode,
    ReviewAuditRunStatus, ReviewAuditStatus, ReviewDetail, ReviewEvent, ReviewStatus,
    ReviewStreamItem, WorkspaceDelta, WorkspaceSnapshot,
};
use crate::rex::{RexBlockedKind, RexStatusReport, RexStatusState};

use super::detail::{DetailState, RevisionNotice};
use super::guards::{approve_disabled_reason, can_approve_summary, is_blocking_audit_status};
use super::inbox::InboxState;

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
        mode: ReviewAuditMode,
        base_revision: i32,
    },
    Prompts {
        loading: bool,
        error: Option<String>,
        pane: PromptsPane,
        selected_index: usize,
        scroll: usize,
        prompts: Vec<AuditPromptRecord>,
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

fn is_detail_agent_online(detail_state: &DetailState) -> bool {
    if let Some(status) = detail_state.agent_status {
        matches!(status, AgentStatus::Listening | AgentStatus::Replying)
    } else {
        detail_state.detail.as_ref().is_some_and(|d| d.agent_online)
    }
}

fn is_review_closed(status: ReviewStatus) -> bool {
    matches!(status, ReviewStatus::Approved | ReviewStatus::Archived)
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
                ReviewAuditRunStatus::Completed
                    | ReviewAuditRunStatus::Skipped
                    | ReviewAuditRunStatus::Failed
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
    pub fn apply_workspace_snapshot(&mut self, snap: WorkspaceSnapshot) {
        self.connected = true;
        self.inbox.apply_snapshot(snap);
    }

    /// Applies one incremental `WorkspaceDelta`.
    pub fn apply_workspace_delta(&mut self, delta: WorkspaceDelta) {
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

    /// Marks the active detail review stream as disconnected so the next `initial_state` refreshes detail.
    pub fn mark_review_stream_reconnecting(&mut self, review_id: &str) {
        if let Some(detail_state) = &mut self.detail
            && detail_state.review_id == review_id
        {
            detail_state.stream_disconnected = true;
        }
    }

    /// Applies a review SSE stream item, returning to `Inbox` on `review.deleted`.
    pub fn apply_review_stream_item(&mut self, item: ReviewStreamItem) -> StreamEffect {
        match item {
            ReviewStreamItem::InitialState(init) => {
                if let Some(detail_state) = &mut self.detail
                    && (init.review_id.is_empty() || detail_state.review_id == init.review_id)
                {
                    detail_state.agent_status = Some(init.agent_status);
                    detail_state.watchers = init.watchers;
                    let next_online = is_detail_agent_online(detail_state);
                    let mut should_refresh = std::mem::take(&mut detail_state.stream_disconnected);
                    if let Some(detail) = &mut detail_state.detail {
                        detail.agent_online = next_online;
                        detail.review.status = init.review_status;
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

    fn apply_review_event(&mut self, ev: ReviewEvent) -> StreamEffect {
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
                if ev.agent_status.is_some() {
                    detail_state.agent_status = ev.agent_status;
                }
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
                    .is_some_and(|audit| detail_state.apply_audit_detail(*audit));
                let summary_ok = ev
                    .review_summary
                    .is_none_or(|summary| detail_state.apply_review_summary_delta(*summary));
                if audit_ok && summary_ok {
                    StreamEffect::None
                } else {
                    StreamEffect::RefreshDetail
                }
            }
            "review.status" => {
                if ev
                    .review_summary
                    .is_some_and(|summary| detail_state.apply_review_summary_delta(*summary))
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
            if detail.review.status == ReviewStatus::Approved {
                return rex_report(RexStatusState::Done, title, None);
            }
            if detail.review.status == ReviewStatus::Archived {
                return rex_report(RexStatusState::Idle, title, None);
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
    use crate::api::{
        Review, ReviewAudit, ReviewAuditNodeKind, ReviewAuditRun, ReviewAuditSummary,
        ReviewInitialState, ReviewRevision, ReviewRevisionInfo, ReviewSummary, RevisionStatus,
        SnapshotOrigin,
    };
    use crate::rex::{RexBlockedKind, RexStatusState};
    use crate::state::detail::DetailTab;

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
            target_bundles: Vec::new(),
            assigned_skills: Vec::new(),
            raw_finding_count: 0,
            skip_reason: String::new(),
            status,
            stage_message: String::new(),
            session_id: String::new(),
            summary_md: String::new(),
            error_message: String::new(),
            has_prompt: false,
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
            url: String::new(),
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

    fn make_event(event: &str, review_id: &str) -> ReviewEvent {
        ReviewEvent {
            event: event.to_string(),
            review_id: review_id.to_string(),
            revision: 0,
            status: String::new(),
            audit_id: String::new(),
            audit_status: String::new(),
            finding_id: 0,
            agent_status: None,
            watchers: 0,
            audit_detail: None,
            review_summary: None,
        }
    }

    fn detail_with_audit(
        review_status: ReviewStatus,
        audit_status: Option<ReviewAuditStatus>,
        runs: Vec<ReviewAuditRun>,
    ) -> ReviewDetail {
        ReviewDetail {
            url: String::new(),
            audit_workflow_url: String::new(),
            temporal_ui_url: String::new(),
            agent_online: false,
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
                impact_md: String::new(),
                tests: Vec::new(),
                diagram: None,
                diagram_mermaid: String::new(),
                guidance_from_revision: 0,
                snapshot_origin: SnapshotOrigin::Commit,
                status: RevisionStatus::Ready,
                source_agent: String::new(),
                created_at: ts(1_000),
            },
            files: Vec::new(),
            files_meta: Vec::new(),
            latest_audit: audit_status.map(|status| ReviewAuditDetailResponse {
                audit: ReviewAudit {
                    id: "aud_1".to_string(),
                    review_id: "rev_1".to_string(),
                    revision: 2,
                    mode: ReviewAuditMode::Full,
                    base_revision: 0,
                    workflow_id: String::new(),
                    workflow_run_id: String::new(),
                    status,
                    triage_summary_md: String::new(),
                    error_message: String::new(),
                    graph_edges: Vec::new(),
                    created_at: ts(1_000),
                    updated_at: ts(1_000),
                },
                runs,
                findings: Vec::new(),
                workflow_url: String::new(),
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
    fn apply_review_detail_auto_selects_graph_tab_on_active_audit() {
        let mut app = AppState::new();
        app.route = Route::Detail {
            review_id: "rev_1".to_string(),
        };
        app.apply_review_detail(detail_with_audit(
            ReviewStatus::Open,
            Some(ReviewAuditStatus::Reviewing),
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
        app.inbox
            .reviews
            .push(make_summary("rev_1", ReviewStatus::Open, None));
        app.apply_review_detail(detail_with_audit(ReviewStatus::Open, None, Vec::new()));

        let effect = app.apply_review_stream_item(ReviewStreamItem::Event(Box::new(make_event(
            "review.deleted",
            "rev_1",
        ))));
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
        app.apply_review_detail(detail_with_audit(ReviewStatus::Open, None, Vec::new()));
        if let Some(detail_state) = app.detail.as_mut() {
            detail_state.pending_revision_notice = Some(RevisionNotice {
                revision: 2,
                message: "stale".to_string(),
            });
        }

        let mut created_ev = make_event("revision.created", "rev_1");
        created_ev.revision = 3;
        let created = app.apply_review_stream_item(ReviewStreamItem::Event(Box::new(created_ev)));
        assert_eq!(created, StreamEffect::RefreshDetail);

        let mut ready_ev = make_event("revision.ready", "rev_1");
        ready_ev.revision = 3;
        let ready = app.apply_review_stream_item(ReviewStreamItem::Event(Box::new(ready_ev)));
        assert_eq!(ready, StreamEffect::RefreshDetail);
        assert!(
            app.detail
                .as_ref()
                .is_some_and(|d| d.pending_revision_notice.is_none())
        );

        if let Some(detail_state) = app.detail.as_mut() {
            detail_state.follow_latest = false;
        }
        let mut pinned_ev = make_event("revision.ready", "rev_1");
        pinned_ev.revision = 4;
        let pinned_ready =
            app.apply_review_stream_item(ReviewStreamItem::Event(Box::new(pinned_ev)));
        assert_eq!(pinned_ready, StreamEffect::RefreshDetail);
        assert_eq!(app.detail.as_ref().map(|d| d.viewed_revision), Some(2));
        assert_eq!(
            app.detail
                .as_ref()
                .and_then(|d| d.pending_revision_notice.as_ref())
                .map(|n| n.revision),
            Some(4)
        );
        let mut older_ev = make_event("revision.ready", "rev_1");
        older_ev.revision = 3;
        let older_ready = app.apply_review_stream_item(ReviewStreamItem::Event(Box::new(older_ev)));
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

        app.apply_review_detail(detail_with_audit(ReviewStatus::Open, None, Vec::new()));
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
    fn non_presence_events_preserve_presence_fields_and_presence_updates_all_three() {
        let mut app = AppState::new();
        app.route = Route::Detail {
            review_id: "rev_1".to_string(),
        };
        let mut detail = detail_with_audit(ReviewStatus::Open, None, Vec::new());
        detail.agent_online = true;
        app.apply_review_detail(detail);
        if let Some(detail_state) = app.detail.as_mut() {
            detail_state.agent_status = Some(AgentStatus::Replying);
            detail_state.watchers = 3;
        }

        for event_name in ["audit.updated", "review.status", "revision.created"] {
            let _ = app.apply_review_stream_item(ReviewStreamItem::Event(Box::new(make_event(
                event_name, "rev_1",
            ))));
            let detail_state = app.detail.as_ref().expect("detail state present");
            assert_eq!(
                detail_state.agent_status,
                Some(AgentStatus::Replying),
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

        let mut offline_ev = make_event("presence", "rev_1");
        offline_ev.agent_status = Some(AgentStatus::Offline);
        offline_ev.watchers = 0;
        let offline_effect =
            app.apply_review_stream_item(ReviewStreamItem::Event(Box::new(offline_ev)));
        assert_eq!(offline_effect, StreamEffect::RefreshDetail);
        let detail_state = app.detail.as_ref().expect("detail state present");
        assert_eq!(detail_state.agent_status, Some(AgentStatus::Offline));
        assert_eq!(detail_state.watchers, 0);
        assert!(
            detail_state
                .detail
                .as_ref()
                .is_some_and(|d| !d.agent_online)
        );

        let mut online_ev = make_event("presence", "rev_1");
        online_ev.agent_status = Some(AgentStatus::Listening);
        online_ev.watchers = 2;
        let online_effect =
            app.apply_review_stream_item(ReviewStreamItem::Event(Box::new(online_ev)));
        assert_eq!(online_effect, StreamEffect::RefreshDetail);
        let detail_state = app.detail.as_ref().expect("detail state present");
        assert_eq!(detail_state.agent_status, Some(AgentStatus::Listening));
        assert_eq!(detail_state.watchers, 2);
        assert!(detail_state.detail.as_ref().is_some_and(|d| d.agent_online));
    }

    #[test]
    fn derive_rex_status_ignores_error_and_awaiting_for_approved_or_archived_reviews() {
        let detail_cases = [
            (
                "approved with failed audit reports done",
                ReviewStatus::Approved,
                ReviewAuditStatus::Failed,
                ReviewAuditRunStatus::Failed,
                RexStatusState::Done,
            ),
            (
                "approved with awaiting human reports done",
                ReviewStatus::Approved,
                ReviewAuditStatus::AwaitingHuman,
                ReviewAuditRunStatus::Completed,
                RexStatusState::Done,
            ),
            (
                "archived with completed audit reports idle",
                ReviewStatus::Archived,
                ReviewAuditStatus::Completed,
                ReviewAuditRunStatus::Completed,
                RexStatusState::Idle,
            ),
            (
                "archived with failed audit reports idle",
                ReviewStatus::Archived,
                ReviewAuditStatus::Failed,
                ReviewAuditRunStatus::Failed,
                RexStatusState::Idle,
            ),
            (
                "archived with awaiting human reports idle",
                ReviewStatus::Archived,
                ReviewAuditStatus::AwaitingHuman,
                ReviewAuditRunStatus::Completed,
                RexStatusState::Idle,
            ),
            (
                "approved with active reviewing audit still reports working",
                ReviewStatus::Approved,
                ReviewAuditStatus::Reviewing,
                ReviewAuditRunStatus::Completed,
                RexStatusState::Working { progress: Some(50) },
            ),
        ];
        for (name, review_status, audit_status, run_status, expected) in detail_cases {
            let mut app = AppState::new();
            app.route = Route::Detail {
                review_id: "rev_1".to_string(),
            };
            let runs = if audit_status == ReviewAuditStatus::Reviewing {
                vec![
                    make_run(ReviewAuditRunStatus::Completed),
                    make_run(ReviewAuditRunStatus::Running),
                ]
            } else {
                vec![make_run(run_status)]
            };
            app.apply_review_detail(detail_with_audit(review_status, Some(audit_status), runs));
            assert_eq!(app.derive_rex_status().state, expected, "{name}");
        }

        let inbox_cases = [
            (
                "inbox approved with historical failed reviewers reports done",
                ReviewStatus::Approved,
                ReviewAuditStatus::Completed,
                1,
                RexStatusState::Done,
            ),
            (
                "inbox approved with awaiting human reports done",
                ReviewStatus::Approved,
                ReviewAuditStatus::AwaitingHuman,
                0,
                RexStatusState::Done,
            ),
            (
                "inbox archived with completed audit reports idle",
                ReviewStatus::Archived,
                ReviewAuditStatus::Completed,
                0,
                RexStatusState::Idle,
            ),
            (
                "inbox archived with failed audit reports idle",
                ReviewStatus::Archived,
                ReviewAuditStatus::Failed,
                1,
                RexStatusState::Idle,
            ),
            (
                "inbox archived with awaiting human reports idle",
                ReviewStatus::Archived,
                ReviewAuditStatus::AwaitingHuman,
                0,
                RexStatusState::Idle,
            ),
        ];
        for (name, review_status, audit_status, failed_reviewers, expected) in inbox_cases {
            let mut app = AppState::new();
            app.inbox.reviews.push(make_summary(
                "rev_9",
                review_status,
                Some(ReviewAuditSummary {
                    status: audit_status,
                    total_reviewers: 2,
                    done_reviewers: 1,
                    failed_reviewers,
                    ..Default::default()
                }),
            ));
            assert_eq!(app.derive_rex_status().state, expected, "{name}");
        }
    }

    #[test]
    fn initial_state_syncs_agent_online_and_refreshes_stale_revision() {
        let mut app = AppState::new();
        app.route = Route::Detail {
            review_id: "rev_1".to_string(),
        };
        let mut detail = detail_with_audit(ReviewStatus::Open, None, Vec::new());
        detail.agent_online = true;
        app.apply_review_detail(detail);
        if let Some(d) = app.detail.as_mut() {
            d.agent_status = Some(AgentStatus::Listening);
        }

        let _ = app.apply_review_stream_item(ReviewStreamItem::InitialState(ReviewInitialState {
            review_id: "rev_1".to_string(),
            review_status: ReviewStatus::Open,
            current_revision: 2,
            agent_status: AgentStatus::Offline,
            watchers: 0,
        }));
        let d = app.detail.as_ref().expect("detail");
        assert_eq!(d.agent_status, Some(AgentStatus::Offline));
        assert!(d.detail.as_ref().is_some_and(|det| !det.agent_online));

        let effect =
            app.apply_review_stream_item(ReviewStreamItem::InitialState(ReviewInitialState {
                review_id: "rev_1".to_string(),
                review_status: ReviewStatus::Open,
                current_revision: 3,
                agent_status: AgentStatus::Listening,
                watchers: 1,
            }));
        assert_eq!(effect, StreamEffect::RefreshDetail);
        assert!(
            app.detail
                .as_ref()
                .is_some_and(|d| d.pending_revision_notice.is_none())
        );

        let mut pinned = AppState::new();
        pinned.route = Route::Detail {
            review_id: "rev_1".to_string(),
        };
        pinned.apply_review_detail(detail_with_audit(ReviewStatus::Open, None, Vec::new()));
        if let Some(detail_state) = pinned.detail.as_mut() {
            detail_state.follow_latest = false;
        }
        let pinned_effect =
            pinned.apply_review_stream_item(ReviewStreamItem::InitialState(ReviewInitialState {
                review_id: "rev_1".to_string(),
                review_status: ReviewStatus::Open,
                current_revision: 4,
                agent_status: AgentStatus::Offline,
                watchers: 0,
            }));
        assert_eq!(pinned_effect, StreamEffect::RefreshDetail);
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
        app.inbox.reviews.push(make_summary(
            "rev_other",
            ReviewStatus::Open,
            Some(ReviewAuditSummary {
                status: ReviewAuditStatus::Reviewing,
                ..Default::default()
            }),
        ));
        assert!(!app.has_active_audit_for_current_review());
        assert!(app.has_active_audit());

        app.route = Route::Detail {
            review_id: "rev_1".to_string(),
        };
        app.apply_review_detail(detail_with_audit(ReviewStatus::Open, None, Vec::new()));
        assert!(!app.has_active_audit_for_current_review());
        assert!(app.has_active_audit());

        app.apply_review_detail(detail_with_audit(
            ReviewStatus::Open,
            Some(ReviewAuditStatus::Queued),
            Vec::new(),
        ));
        assert!(app.has_active_audit_for_current_review());
    }

    #[test]
    fn initial_state_refreshes_detail_on_reconnect_even_on_same_revision() {
        struct Case {
            name: &'static str,
            load_detail: bool,
            disconnect_review_id: Option<&'static str>,
            first_init_review_id: &'static str,
            first_init_revision: i32,
            expected_first: StreamEffect,
            expected_second: StreamEffect,
        }

        let cases = [
            Case {
                name: "initial connect on same revision does not refresh",
                load_detail: true,
                disconnect_review_id: None,
                first_init_review_id: "rev_1",
                first_init_revision: 2,
                expected_first: StreamEffect::None,
                expected_second: StreamEffect::None,
            },
            Case {
                name: "reconnect on same revision refreshes once",
                load_detail: true,
                disconnect_review_id: Some("rev_1"),
                first_init_review_id: "rev_1",
                first_init_revision: 2,
                expected_first: StreamEffect::RefreshDetail,
                expected_second: StreamEffect::None,
            },
            Case {
                name: "reconnect with unloaded detail refreshes once",
                load_detail: false,
                disconnect_review_id: Some("rev_1"),
                first_init_review_id: "rev_1",
                first_init_revision: 2,
                expected_first: StreamEffect::RefreshDetail,
                expected_second: StreamEffect::None,
            },
            Case {
                name: "mismatched initial state does not clear reconnect flag",
                load_detail: true,
                disconnect_review_id: Some("rev_1"),
                first_init_review_id: "rev_other",
                first_init_revision: 2,
                expected_first: StreamEffect::None,
                expected_second: StreamEffect::RefreshDetail,
            },
            Case {
                name: "disconnect for another review does not mark active review disconnected",
                load_detail: true,
                disconnect_review_id: Some("rev_other"),
                first_init_review_id: "rev_1",
                first_init_revision: 2,
                expected_first: StreamEffect::None,
                expected_second: StreamEffect::None,
            },
            Case {
                name: "initial connect on newer revision still refreshes",
                load_detail: true,
                disconnect_review_id: None,
                first_init_review_id: "rev_1",
                first_init_revision: 3,
                expected_first: StreamEffect::RefreshDetail,
                expected_second: StreamEffect::RefreshDetail,
            },
        ];

        for case in cases {
            let mut app = AppState::new();
            app.route = Route::Detail {
                review_id: "rev_1".to_string(),
            };
            if case.load_detail {
                app.apply_review_detail(detail_with_audit(ReviewStatus::Open, None, Vec::new()));
            } else {
                app.detail = Some(DetailState::new("rev_1"));
            }
            if let Some(id) = case.disconnect_review_id {
                app.mark_review_stream_reconnecting(id);
            }
            let first_init = ReviewInitialState {
                review_id: case.first_init_review_id.to_string(),
                review_status: ReviewStatus::Open,
                current_revision: case.first_init_revision,
                agent_status: AgentStatus::Offline,
                watchers: 0,
            };
            let second_init = ReviewInitialState {
                review_id: "rev_1".to_string(),
                review_status: ReviewStatus::Open,
                current_revision: case.first_init_revision,
                agent_status: AgentStatus::Offline,
                watchers: 0,
            };

            let first = app.apply_review_stream_item(ReviewStreamItem::InitialState(first_init));
            assert_eq!(first, case.expected_first, "first: {}", case.name);

            let second = app.apply_review_stream_item(ReviewStreamItem::InitialState(second_init));
            assert_eq!(second, case.expected_second, "second: {}", case.name);
        }
    }
}
