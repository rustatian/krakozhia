use std::collections::{HashMap, HashSet, VecDeque};
use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, KeyDownEvent, ListOffset, ParentElement as _, Pixels,
    Point, Render, ScrollHandle, ScrollStrategy, SharedString, Styled as _, Subscription,
    SystemNotification, Task, WeakEntity, Window, div, px,
};
use gpui_component::WindowExt as _;
use gpui_component::button::ButtonVariant;
use gpui_component::dialog::AlertDialog;
use gpui_component::input::{InputEvent, InputState, TextareaState};
use gpui_component::notification::NotificationType;
use gpui_component::tree::TreeState;
use gpui_component::{ActiveTheme as _, h_flex, v_flex};
use gpui_kit_assets::IconName;

use crate::api::{
    CompareReviewFileParams, CreateReviewCommentParams, GetReviewParams, GrpcClient,
    ReviewAuditDetail, ReviewComment, ReviewCommentThread, ReviewDetail, ReviewEventSubscription,
    ReviewFileMeta, ReviewStreamEvent, ReviewStreamItem, ReviewSummary, RpcCall,
    StartReviewAuditParams, StreamEvent, SubmitFixPlanParams, is_actionable_finding,
    is_terminal_audit_status,
};
use crate::pb;
use crate::state::{AppRoute, CachedFileEntry, ReviewFileCache, ReviewFileCacheKey};
use crate::theme::ThemePalette;
use crate::ui::actions::{FocusFileFilter, REVIEW_DETAIL_CONTEXT};
use crate::ui::code_diff::{
    DiffLinePosition, DiffLineRange, DiffMode, DiffSide, DiffState, DiffTopAnchor,
    build_diff_from_compare, build_diff_from_review,
};
use crate::ui::kit::{
    ActionButtonSpec, ActionSize, ActionVariant, HistoryStepDirection, Metrics, PaneResizeDrag,
    action_button, commit_history_step, empty_state, error_panel, push_bounded_checkpoint,
    surface_card,
};
use crate::ui::mermaid::MermaidMarkdownPlugin;
use crate::ui::push_toast;

use super::badges::{review_notification_tag, should_default_focused_mode};
use super::changes::build_file_tree_items;

const WATCH_REFRESH_DEBOUNCE: Duration = Duration::from_millis(150);
const STREAM_SYNC_DEBOUNCE: Duration = Duration::from_millis(80);
const MAX_CONCURRENT_FILE_FETCHES: usize = 8;
pub(super) const MAX_STREAM_MODE_FILES: usize = 256;

/// Tabs available inside `ReviewDetailView`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ReviewTab {
    #[default]
    Changes,
    Findings,
    Graph,
    Overview,
    Discussion,
}

impl ReviewTab {
    pub(super) const COUNT: usize = 5;

    pub(super) fn index(self) -> usize {
        match self {
            Self::Changes => 0,
            Self::Findings => 1,
            Self::Graph => 2,
            Self::Overview => 3,
            Self::Discussion => 4,
        }
    }

    pub(super) fn from_index(idx: usize) -> Self {
        match idx {
            1 => Self::Findings,
            2 => Self::Graph,
            3 => Self::Overview,
            4 => Self::Discussion,
            _ => Self::Changes,
        }
    }
}

/// Events emitted from `ReviewDetailView` up to `AppShell`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReviewDetailEvent {
    Navigate(AppRoute),
    NavHistoryChanged,
    ReviewDeleted { id: String },
}

#[derive(Debug, Clone, PartialEq)]
enum DiffCheckpointTarget {
    PendingLine(DiffLinePosition),
    PendingFile(String),
    TopAnchor(DiffTopAnchor),
    ScrollOffset(ListOffset),
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct ReviewJumpCheckpoint {
    pub(super) viewed_revision: i32,
    compare_revision: i32,
    pub(super) active_tab: ReviewTab,
    selected_file_path: Option<String>,
    focused_mode: bool,
    findings_only: bool,
    file_filter: String,
    overview_scroll_offset: Point<Pixels>,
    overview_rail_scroll_offset: Point<Pixels>,
    findings_scroll_offset: Point<Pixels>,
    graph_scroll_offset: Point<Pixels>,
    graph_canvas_scroll_offset: Point<Pixels>,
    discussion_scroll_offset: Point<Pixels>,
    findings_node_filter: Option<String>,
    diff_target: Option<DiffCheckpointTarget>,
}

pub(super) struct InlineComposerState {
    pub(super) file_path: String,
    pub(super) side: pb::CommentSide,
    pub(super) start_line: i32,
    pub(super) end_line: i32,
    pub(super) code_snippet: String,
    pub(super) input: Entity<TextareaState>,
    _sub: Subscription,
}

#[derive(Clone)]
struct InlineSelection {
    file_path: String,
    diff_side: DiffSide,
    start_line: i32,
    end_line: i32,
}

pub(super) struct ThreadComposerEntry {
    pub(super) input: Entity<TextareaState>,
    pub(super) open: bool,
    _sub: Subscription,
}

#[derive(Debug, Clone)]
pub(super) struct HistoryRollback {
    pub(super) prev_back: VecDeque<ReviewJumpCheckpoint>,
    pub(super) prev_forward: VecDeque<ReviewJumpCheckpoint>,
}

#[derive(Debug, Clone)]
pub(super) enum LoadKind {
    Refresh,
    SwitchView { pending_jump: Option<PendingJump> },
    RestoreCheckpoint(Box<ReviewJumpCheckpoint>),
}

#[derive(Debug, Clone)]
pub(super) struct LoadTarget {
    pub(super) revision: i32,
    pub(super) compare_revision: i32,
    pub(super) kind: LoadKind,
    pub(super) history_rollback: Option<HistoryRollback>,
}

impl LoadTarget {
    pub(super) fn is_switching(&self) -> bool {
        !matches!(self.kind, LoadKind::Refresh)
    }
}

#[derive(Debug, Clone)]
pub(super) struct FailedLoadTarget {
    pub(super) target: LoadTarget,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct ActiveOtherAudit {
    pub(super) revision: i32,
    pub(super) status: pb::AuditStatus,
}

#[derive(Debug, Clone, Copy)]
struct ActiveViewTarget {
    revision: i32,
    compare_revision: i32,
}

#[derive(Debug, Clone, Copy)]
struct StreamSelectTarget {
    index: usize,
    is_omitted: bool,
    is_errored: bool,
}

pub(super) const FILES_PANE_DEFAULT_W: f32 = 270.0;
pub(super) const FILES_PANE_MIN_W: f32 = 220.0;
pub(super) const FILES_PANE_MAX_W: f32 = 480.0;
pub(super) const OVERVIEW_RAIL_DEFAULT_W: f32 = 280.0;
pub(super) const OVERVIEW_RAIL_MIN_W: f32 = 220.0;
pub(super) const OVERVIEW_RAIL_MAX_W: f32 = 480.0;
pub(super) const REVIEW_MIN_CENTER_W: f32 = 360.0;

#[derive(Debug, Clone)]
pub(super) struct PendingJump {
    file_path: String,
    side: DiffSide,
    line: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum WatchStreamState {
    Connecting,
    Connected,
    Reconnecting(String),
    Failed(String),
}

pub(super) struct RevisionNotice {
    pub(super) revision: i32,
    pub(super) message: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AuditNotificationKey {
    audit_id: String,
    status: pb::AuditStatus,
}

fn diff_side_to_comment(side: DiffSide) -> pb::CommentSide {
    match side {
        DiffSide::Original => pb::CommentSide::Before,
        DiffSide::Modified => pb::CommentSide::After,
    }
}

fn parse_audit_status_name(raw: &str) -> pb::AuditStatus {
    match raw.trim().to_ascii_lowercase().as_str() {
        "queued" => pb::AuditStatus::Queued,
        "reviewing" => pb::AuditStatus::Reviewing,
        "awaiting_triage" => pb::AuditStatus::AwaitingTriage,
        "rebuttal_running" => pb::AuditStatus::RebuttalRunning,
        "awaiting_human" => pb::AuditStatus::AwaitingHuman,
        "fixes_approved" => pb::AuditStatus::FixesApproved,
        "completed" => pb::AuditStatus::Completed,
        "failed" => pb::AuditStatus::Failed,
        "cancelled" => pb::AuditStatus::Cancelled,
        _ => pb::AuditStatus::Unspecified,
    }
}

fn extract_code_snippet(content: &str, start_line: i32, end_line: i32) -> String {
    if content.is_empty() || start_line <= 0 {
        return String::new();
    }
    let start_ix = (start_line.saturating_sub(1)) as usize;
    let end_ix = (end_line.max(start_line).saturating_sub(1)) as usize;
    content
        .lines()
        .enumerate()
        .filter(|(idx, _)| *idx >= start_ix && *idx <= end_ix)
        .map(|(_, line)| line)
        .collect::<Vec<_>>()
        .join("\n")
}

/// Interactive GPUI workbench for inspecting a code review, diff, findings, and audit lifecycle.
pub struct ReviewDetailView {
    pub(crate) review_id: String,
    pub(super) viewed_revision: i32,
    pub(super) compare_revision: i32,
    pub(crate) active_tab: ReviewTab,
    pub(crate) detail: Option<ReviewDetail>,
    pub(crate) loading: bool,
    pub(super) busy: bool,
    pub(super) error: Option<String>,
    load_generation: u64,
    pub(super) connected: bool,
    pub(super) file_cache: ReviewFileCache,
    pub(super) file_load_tasks: HashMap<ReviewFileCacheKey, Task<()>>,
    pub(super) file_errors: HashMap<ReviewFileCacheKey, String>,
    pub(super) stream_truncated_count: usize,
    pub(super) mermaid_plugin: MermaidMarkdownPlugin,
    pub(crate) diff_state: Entity<DiffState>,
    pub(super) tree_state: Entity<TreeState>,
    pub(super) files_pane_width: f32,
    pub(super) resizing_files_pane: Option<PaneResizeDrag>,
    pub(super) file_filter_input: Entity<InputState>,
    pub(super) files_pane_open: bool,
    pub(super) focused_mode: bool,
    focused_mode_initialized: bool,
    pub(super) findings_only: bool,
    pub(super) diff_mode: DiffMode,
    pub(super) show_full_context: bool,
    pub(crate) selected_file_path: Option<String>,
    pub(crate) pending_scroll_line: Option<DiffLinePosition>,
    pub(super) pending_scroll_file: Option<String>,
    pub(super) pending_diff_scroll_top: Option<ListOffset>,
    pub(super) pending_diff_restore_anchor: Option<DiffTopAnchor>,
    pending_diff_restore_scroll_gen: Option<u64>,
    pending_jump: Option<PendingJump>,
    pub(super) pending_load_target: Option<LoadTarget>,
    pub(super) failed_load_target: Option<FailedLoadTarget>,
    sidebar_collapsed: bool,
    pub(super) nav_back: VecDeque<ReviewJumpCheckpoint>,
    pub(super) nav_forward: VecDeque<ReviewJumpCheckpoint>,
    pub(super) show_diagram_code: bool,
    pub(super) overview_branch_summary_expanded: bool,
    pub(super) overview_scroll_handle: ScrollHandle,
    pub(super) overview_rail_scroll_handle: ScrollHandle,
    pub(super) overview_rail_width: f32,
    pub(super) resizing_overview_rail: Option<PaneResizeDrag>,
    pub(super) findings_scroll_handle: ScrollHandle,
    pub(super) graph_scroll_handle: ScrollHandle,
    pub(super) graph_canvas_scroll_handle: ScrollHandle,
    pub(super) discussion_scroll_handle: ScrollHandle,
    pub(super) findings_node_filter: Option<String>,
    graph_elapsed_tick_task: Option<Task<()>>,
    pub(super) expanded_code_refs: HashSet<String>,
    pub(super) dismissed_expanded: bool,
    last_tree_paths: Vec<String>,
    pub(super) last_diff_keys: Vec<ReviewFileCacheKey>,
    active_meta_index: HashMap<String, usize>,
    last_revealed_file_path: Option<String>,
    pub(super) stream_had_initial_state: bool,
    pub(super) stream_interrupted: bool,
    pub(super) watch_stream_state: WatchStreamState,
    watch_subscription: Option<ReviewEventSubscription>,
    watch_pump_task: Option<Task<()>>,
    pub(super) debounced_refresh_task: Option<Task<()>>,
    stream_sync_task: Option<Task<()>>,
    load_task: Option<Task<()>>,
    pub(super) action_task: Option<Task<()>>,
    pub(super) pending_viewed_updates: HashMap<i64, bool>,
    pub(super) agent_status: pb::AgentPresenceStatus,
    pub(super) watchers: i32,
    pub(super) replying_comment_id: i64,
    pub(super) pending_revision_notice: Option<RevisionNotice>,
    pub(super) learn_pr_draft: String,
    last_notified_audit_state: Option<AuditNotificationKey>,
    pub(super) general_composer: Entity<TextareaState>,
    pub(super) general_drafts_by_revision: HashMap<i32, String>,
    pub(super) inline_composer: Option<InlineComposerState>,
    pub(super) reply_composers: HashMap<i64, ThreadComposerEntry>,
    pub(super) ask_composers: HashMap<i64, ThreadComposerEntry>,
    pub(super) focus_handle: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<ReviewDetailEvent> for ReviewDetailView {}

impl Focusable for ReviewDetailView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl ReviewDetailView {
    /// Initializes the workbench for `review_id`, subscribing to live `WatchReviewEvents`.
    pub fn new(
        review_id: String,
        connected: bool,
        sidebar_collapsed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let diff_state = cx.new(|cx| DiffState::new(Vec::new(), cx));
        let tree_state = cx.new(|cx| TreeState::new(cx));
        let file_filter_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Filter files (/)")
                .clean_on_escape()
        });
        let general_composer = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder("Write a general comment... (Cmd/Ctrl+Enter to submit)")
                .auto_grow(3, 8)
        });

        let filter_sub = cx.subscribe_in(
            &file_filter_input,
            window,
            |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::Change) {
                    this.cancel_in_flight_view_switch(cx);
                    this.sync_tree_and_diff(window, cx);
                }
            },
        );
        let general_sub = cx.subscribe_in(
            &general_composer,
            window,
            |this, _, event: &InputEvent, window, cx| {
                if matches!(
                    event,
                    InputEvent::PressEnter {
                        secondary: true,
                        ..
                    }
                ) {
                    this.submit_general_comment(window, cx);
                }
            },
        );
        let tree_obs = cx.observe_in(&tree_state, window, |this, tree, window, cx| {
            let picked = tree
                .read(cx)
                .selected_item()
                .and_then(|item| item.id.as_ref().strip_prefix("file:").map(str::to_string));
            if let Some(path) = picked
                && this.selected_file_path.as_deref() != Some(path.as_str())
            {
                this.select_file_by_path(&path, window, cx);
            }
        });

        let mut view = Self {
            review_id,
            viewed_revision: 0,
            compare_revision: 0,
            active_tab: ReviewTab::Changes,
            detail: None,
            loading: false,
            busy: false,
            error: None,
            load_generation: 0,
            connected,
            file_cache: ReviewFileCache::default(),
            file_load_tasks: HashMap::new(),
            file_errors: HashMap::new(),
            stream_truncated_count: 0,
            mermaid_plugin: MermaidMarkdownPlugin::new(),
            diff_state,
            tree_state,
            files_pane_width: FILES_PANE_DEFAULT_W,
            resizing_files_pane: None,
            file_filter_input,
            files_pane_open: true,
            focused_mode: false,
            focused_mode_initialized: false,
            findings_only: false,
            diff_mode: DiffMode::Unified,
            show_full_context: false,
            selected_file_path: None,
            pending_scroll_line: None,
            pending_scroll_file: None,
            pending_diff_scroll_top: None,
            pending_diff_restore_anchor: None,
            pending_diff_restore_scroll_gen: None,
            pending_jump: None,
            pending_load_target: None,
            failed_load_target: None,
            sidebar_collapsed,
            nav_back: VecDeque::new(),
            nav_forward: VecDeque::new(),
            show_diagram_code: false,
            overview_branch_summary_expanded: false,
            overview_scroll_handle: ScrollHandle::new(),
            overview_rail_scroll_handle: ScrollHandle::new(),
            overview_rail_width: OVERVIEW_RAIL_DEFAULT_W,
            resizing_overview_rail: None,
            findings_scroll_handle: ScrollHandle::new(),
            graph_scroll_handle: ScrollHandle::new(),
            graph_canvas_scroll_handle: ScrollHandle::new(),
            discussion_scroll_handle: ScrollHandle::new(),
            findings_node_filter: None,
            graph_elapsed_tick_task: None,
            expanded_code_refs: HashSet::new(),
            dismissed_expanded: false,
            last_tree_paths: Vec::new(),
            last_diff_keys: Vec::new(),
            active_meta_index: HashMap::new(),
            last_revealed_file_path: None,
            stream_had_initial_state: false,
            stream_interrupted: false,
            watch_stream_state: WatchStreamState::Connecting,
            watch_subscription: None,
            watch_pump_task: None,
            debounced_refresh_task: None,
            stream_sync_task: None,
            load_task: None,
            action_task: None,
            pending_viewed_updates: HashMap::new(),
            agent_status: pb::AgentPresenceStatus::Unspecified,
            watchers: 0,
            replying_comment_id: 0,
            pending_revision_notice: None,
            learn_pr_draft: String::new(),
            last_notified_audit_state: None,
            general_composer,
            general_drafts_by_revision: HashMap::new(),
            inline_composer: None,
            reply_composers: HashMap::new(),
            ask_composers: HashMap::new(),
            focus_handle: cx.focus_handle(),
            _subscriptions: vec![filter_sub, general_sub, tree_obs],
        };

        if connected {
            view.start_watch_events(window, cx);
            view.reload(window, cx);
        }
        view
    }

    /// Clears failed per-file diff errors and retries loading visible files.
    pub fn retry_failed_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.file_errors.clear();
        self.sync_tree_and_diff(window, cx);
    }

    /// Disconnects active review streams and resets cached view state without requiring a `Window`.
    pub(crate) fn disconnect_for_connection(&mut self, cx: &mut Context<Self>) {
        self.load_generation = self.load_generation.wrapping_add(1);
        self.connected = false;
        self.watch_subscription = None;
        self.watch_pump_task = None;
        self.debounced_refresh_task = None;
        self.stream_sync_task = None;
        self.graph_elapsed_tick_task = None;
        self.load_task = None;
        self.action_task = None;
        self.file_load_tasks.clear();
        self.file_errors.clear();
        self.stream_truncated_count = 0;
        self.file_cache.clear_review(&self.review_id);
        self.file_cache.restore_default_capacity();
        self.detail = None;
        self.error = None;
        self.loading = false;
        self.busy = false;
        self.focused_mode_initialized = false;
        self.pending_revision_notice = None;
        self.agent_status = pb::AgentPresenceStatus::Unspecified;
        self.watchers = 0;
        self.replying_comment_id = 0;
        self.last_tree_paths.clear();
        self.last_diff_keys.clear();
        self.active_meta_index.clear();
        self.last_revealed_file_path = None;
        self.expanded_code_refs.clear();
        self.stream_had_initial_state = false;
        self.stream_interrupted = false;
        self.watch_stream_state = WatchStreamState::Connecting;
        self.clear_active_pane_drags(cx);
        self.overview_scroll_handle.set_offset(Point::default());
        self.overview_rail_scroll_handle
            .set_offset(Point::default());
        self.findings_scroll_handle.set_offset(Point::default());
        self.graph_scroll_handle.set_offset(Point::default());
        self.graph_canvas_scroll_handle.set_offset(Point::default());
        self.discussion_scroll_handle.set_offset(Point::default());
        self.findings_node_filter = None;
        self.clear_pending_diff_scroll_targets();
        self.pending_jump = None;
        self.pending_load_target = None;
        self.failed_load_target = None;
        self.nav_back.clear();
        self.nav_forward.clear();
        self.pending_viewed_updates.clear();
        self.general_drafts_by_revision.clear();
        self.diff_state.update(cx, |state, cx| {
            state.set_files(Vec::new(), cx);
        });
        self.tree_state.update(cx, |state, cx| {
            state.set_items(Vec::new(), cx);
        });
        cx.notify();
    }

    /// Resets connection-bound streams and reloads when connection settings change.
    pub fn reset_for_connection(
        &mut self,
        connected: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.disconnect_for_connection(cx);
        self.connected = connected;
        if connected {
            self.start_watch_events(window, cx);
            self.reload(window, cx);
        }
    }

    /// Returns true if the loaded review is currently archived.
    pub(super) fn is_archived(&self) -> bool {
        self.detail
            .as_ref()
            .is_some_and(|d| d.review.status == pb::ReviewStatus::Archived)
    }

    pub(super) fn toggle_code_ref(&mut self, key: String, cx: &mut Context<Self>) {
        if !self.expanded_code_refs.remove(&key) {
            self.expanded_code_refs.insert(key);
        }
        cx.notify();
    }

    /// Returns the loaded audit matching the currently viewed revision, if any.
    pub(super) fn revision_audit<'a>(
        &self,
        detail: &'a ReviewDetail,
    ) -> Option<&'a ReviewAuditDetail> {
        detail
            .latest_audit
            .as_ref()
            .filter(|a| a.audit.revision == detail.revision.revision)
    }

    /// Updates whether the shell navigation rail is collapsed for viewport pane clamping.
    pub fn set_sidebar_collapsed(&mut self, collapsed: bool, cx: &mut Context<Self>) {
        if self.sidebar_collapsed == collapsed {
            return;
        }
        self.sidebar_collapsed = collapsed;
        cx.notify();
    }

    fn content_pane_budget(&self, window: &Window) -> f32 {
        let sidebar_w = if self.sidebar_collapsed {
            Metrics::SIDEBAR_COLLAPSED_W
        } else {
            Metrics::SIDEBAR_W
        };
        (f32::from(window.viewport_size().width) - sidebar_w - Metrics::PANEL_INSET - 2.0).max(0.0)
    }

    pub(super) fn effective_files_pane_max_w(&self, window: &Window) -> f32 {
        let max_by_viewport = self.content_pane_budget(window) - REVIEW_MIN_CENTER_W;
        max_by_viewport.clamp(FILES_PANE_MIN_W, FILES_PANE_MAX_W)
    }

    pub(super) fn effective_files_pane_width(&self, window: &Window) -> f32 {
        let max_w = self.effective_files_pane_max_w(window);
        self.files_pane_width.clamp(FILES_PANE_MIN_W, max_w)
    }

    pub(super) fn effective_overview_rail_max_w(&self, window: &Window) -> f32 {
        let chrome = Metrics::PAGE_EDGE * 2.0 + 16.0;
        let max_by_viewport = self.content_pane_budget(window) - chrome - REVIEW_MIN_CENTER_W;
        max_by_viewport.clamp(OVERVIEW_RAIL_MIN_W, OVERVIEW_RAIL_MAX_W)
    }

    pub(super) fn effective_overview_rail_width(&self, window: &Window) -> f32 {
        let max_w = self.effective_overview_rail_max_w(window);
        self.overview_rail_width.clamp(OVERVIEW_RAIL_MIN_W, max_w)
    }

    /// Returns true while a revision or compare view switch is in flight.
    pub(super) fn is_switching_view(&self) -> bool {
        self.pending_load_target
            .as_ref()
            .is_some_and(LoadTarget::is_switching)
    }

    /// Returns the active audit on another revision when starting an audit here would cancel it.
    pub(super) fn active_other_revision_audit(&self) -> Option<ActiveOtherAudit> {
        let detail = self.detail.as_ref()?;
        let audit = detail.latest_audit.as_ref()?;
        if audit.audit.revision != detail.revision.revision
            && !is_terminal_audit_status(audit.audit.status)
        {
            Some(ActiveOtherAudit {
                revision: audit.audit.revision,
                status: audit.audit.status,
            })
        } else {
            None
        }
    }

    fn has_unsent_inline_draft(&self, cx: &App) -> bool {
        self.inline_composer
            .as_ref()
            .is_some_and(|c| !c.input.read(cx).value().trim().is_empty())
    }

    fn is_finding_askable_in_audit(audit: &ReviewAuditDetail, finding_id: i64) -> bool {
        !is_terminal_audit_status(audit.audit.status)
            && audit.findings.iter().any(|f| {
                f.id == finding_id && f.duplicate_of_id.is_none() && f.fixed_in_revision == 0
            })
    }

    fn prune_inaccessible_ask_composers(&mut self) {
        let latest_audit = self.detail.as_ref().and_then(|d| d.latest_audit.as_ref());
        self.ask_composers.retain(|fid, _| {
            latest_audit.is_some_and(|a| Self::is_finding_askable_in_audit(a, *fid))
        });
    }

    /// Returns true if any active composer currently holds unsaved non-whitespace text.
    pub fn has_unsent_drafts(&self, cx: &App) -> bool {
        if !self.general_composer.read(cx).value().trim().is_empty()
            || self
                .general_drafts_by_revision
                .values()
                .any(|s| !s.trim().is_empty())
        {
            return true;
        }
        if self.has_unsent_inline_draft(cx) {
            return true;
        }
        if self
            .reply_composers
            .values()
            .any(|entry| entry.open && !entry.input.read(cx).value().trim().is_empty())
        {
            return true;
        }
        if self.is_archived() {
            return false;
        }
        let Some(latest_audit) = self.detail.as_ref().and_then(|d| d.latest_audit.as_ref()) else {
            return false;
        };
        self.ask_composers.iter().any(|(fid, entry)| {
            entry.open
                && !entry.input.read(cx).value().trim().is_empty()
                && Self::is_finding_askable_in_audit(latest_audit, *fid)
        })
    }

    /// Reloads review metadata without clearing unsent draft composers.
    pub fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let target = self.pending_load_target.take().unwrap_or(LoadTarget {
            revision: self.viewed_revision,
            compare_revision: self.compare_revision,
            kind: LoadKind::Refresh,
            history_rollback: None,
        });
        self.load_review(target, window, cx);
    }

    /// Retries the failed revision, comparison, or metadata load.
    pub fn retry_load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(is_switching) = self
            .failed_load_target
            .as_ref()
            .map(|f| f.target.is_switching())
        else {
            self.reload(window, cx);
            return;
        };
        if self.detail.is_some() && is_switching && self.has_unsent_inline_draft(cx) {
            let weak: WeakEntity<Self> = cx.entity().downgrade();
            window.open_alert_dialog(cx, move |alert: AlertDialog, _, _| {
                let weak = weak.clone();
                alert
                    .confirm()
                    .title("Discard unsent inline comment?")
                    .description(
                        "Retrying this view switch discards your unsent inline comment draft.",
                    )
                    .ok_text("Discard and retry")
                    .ok_variant(ButtonVariant::Danger)
                    .cancel_text("Stay")
                    .on_ok(move |_, window, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            if let Some(failed) = this.failed_load_target.take() {
                                this.load_review(failed.target, window, cx);
                            }
                        });
                        true
                    })
            });
        } else if let Some(failed) = self.failed_load_target.take() {
            self.load_review(failed.target, window, cx);
        }
    }

    fn capture_history_rollback(&self) -> HistoryRollback {
        HistoryRollback {
            prev_back: self.nav_back.clone(),
            prev_forward: self.nav_forward.clone(),
        }
    }

    fn apply_history_rollback(&mut self, rollback: HistoryRollback, cx: &mut Context<Self>) {
        self.nav_back = rollback.prev_back;
        self.nav_forward = rollback.prev_forward;
        cx.emit(ReviewDetailEvent::NavHistoryChanged);
    }

    fn rollback_load_target(&mut self, target: LoadTarget, cx: &mut Context<Self>) {
        if let Some(rollback) = target.history_rollback {
            self.apply_history_rollback(rollback, cx);
        }
    }

    fn take_and_rollback_failed_load(&mut self, cx: &mut Context<Self>) {
        if let Some(failed) = self.failed_load_target.take() {
            self.rollback_load_target(failed.target, cx);
        }
    }

    pub(super) fn dismiss_load_error(&mut self, cx: &mut Context<Self>) {
        self.error = None;
        self.take_and_rollback_failed_load(cx);
        cx.notify();
    }

    fn cancel_in_flight_view_switch(&mut self, cx: &mut Context<Self>) {
        if self
            .pending_load_target
            .as_ref()
            .is_some_and(LoadTarget::is_switching)
        {
            let cancelled = self.pending_load_target.take();
            self.load_generation = self.load_generation.wrapping_add(1);
            self.load_task = None;
            self.loading = false;
            if let Some(target) = cancelled {
                self.rollback_load_target(target, cx);
            }
            cx.notify();
        }
        if self
            .failed_load_target
            .as_ref()
            .is_some_and(|f| f.target.history_rollback.is_some())
        {
            self.error = None;
            self.take_and_rollback_failed_load(cx);
            cx.notify();
        }
    }

    fn load_review(&mut self, target: LoadTarget, window: &mut Window, cx: &mut Context<Self>) {
        self.debounced_refresh_task = None;
        self.take_and_rollback_failed_load(cx);
        self.pending_viewed_updates.clear();
        self.load_generation = self.load_generation.wrapping_add(1);
        let generation = self.load_generation;
        if !self.connected {
            self.rollback_load_target(target, cx);
            self.pending_load_target = None;
            self.pending_jump = None;
            self.loading = false;
            self.load_task = None;
            cx.notify();
            return;
        }
        let params = GetReviewParams::metadata(
            self.review_id.clone(),
            target.revision,
            target.compare_revision,
        );
        self.pending_load_target = Some(target);
        let call = cx.global::<GrpcClient>().get_review(params);
        self.loading = true;
        self.error = None;
        cx.notify();

        self.load_task = Some(cx.spawn_in(window, async move |view, cx| {
            let outcome = call.recv().await;
            let _ = view.update_in(cx, |this, window, cx| {
                if this.load_generation != generation {
                    return;
                }
                let Some(target) = this.pending_load_target.take() else {
                    return;
                };
                this.loading = false;
                this.load_task = None;
                match outcome {
                    Ok(detail) => {
                        this.failed_load_target = None;
                        this.apply_loaded_detail(detail, target, window, cx);
                    }
                    Err(err) => {
                        this.pending_viewed_updates.clear();
                        this.failed_load_target = Some(FailedLoadTarget { target });
                        this.error = Some(err.to_string());
                        cx.notify();
                    }
                }
            });
        }));
    }

    pub(super) fn active_files_meta<'a>(&self, detail: &'a ReviewDetail) -> &'a [ReviewFileMeta] {
        if self.compare_revision > 0 {
            &detail.compare_files_meta
        } else {
            &detail.files_meta
        }
    }

    pub(super) fn active_file_meta_by_path<'a>(
        &self,
        detail: &'a ReviewDetail,
        path: &str,
    ) -> Option<&'a ReviewFileMeta> {
        let ix = *self.active_meta_index.get(path)?;
        self.active_files_meta(detail).get(ix)
    }

    /// Returns the loaded review title, if available.
    pub(crate) fn review_title(&self) -> Option<&str> {
        self.detail
            .as_ref()
            .map(|d| d.review.title.as_str())
            .filter(|title| !title.trim().is_empty())
    }

    pub(super) fn clear_pending_diff_restore_targets(&mut self) {
        self.pending_diff_scroll_top = None;
        self.pending_diff_restore_anchor = None;
        self.pending_diff_restore_scroll_gen = None;
    }

    pub(super) fn clear_pending_diff_scroll_targets(&mut self) {
        self.pending_scroll_line = None;
        self.pending_scroll_file = None;
        self.clear_pending_diff_restore_targets();
    }

    fn has_user_scrolled_since_pending_restore(&self, cx: &App) -> bool {
        self.pending_diff_restore_scroll_gen
            .is_some_and(|scroll_gen| {
                self.diff_state.read(cx).user_scroll_generation() != scroll_gen
            })
    }

    fn clear_active_pane_drags(&mut self, cx: &mut Context<Self>) {
        self.resizing_files_pane = None;
        self.resizing_overview_rail = None;
        self.diff_state.update(cx, |s, cx| s.end_split_resize(cx));
    }

    fn apply_nav_checkpoint_fields(
        &mut self,
        cp: ReviewJumpCheckpoint,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.clear_active_pane_drags(cx);
        self.active_tab = cp.active_tab;
        self.selected_file_path = cp.selected_file_path;
        self.focused_mode = cp.focused_mode;
        self.focused_mode_initialized = true;
        self.findings_only = cp.findings_only;
        if self.file_filter_input.read(cx).value().as_ref() != cp.file_filter {
            self.file_filter_input.update(cx, |input, cx| {
                input.set_value(cp.file_filter, window, cx);
            });
        }
        self.overview_scroll_handle
            .set_offset(cp.overview_scroll_offset);
        self.overview_rail_scroll_handle
            .set_offset(cp.overview_rail_scroll_offset);
        self.findings_scroll_handle
            .set_offset(cp.findings_scroll_offset);
        self.graph_scroll_handle.set_offset(cp.graph_scroll_offset);
        self.graph_canvas_scroll_handle
            .set_offset(cp.graph_canvas_scroll_offset);
        self.discussion_scroll_handle
            .set_offset(cp.discussion_scroll_offset);
        self.findings_node_filter = cp.findings_node_filter;
        self.prune_stale_findings_node_filter();
        self.sync_graph_elapsed_ticker(cx);
        self.clear_pending_diff_scroll_targets();
        if cp.active_tab == ReviewTab::Changes
            && let Some(target) = cp.diff_target
        {
            match target {
                DiffCheckpointTarget::PendingLine(pos) => self.pending_scroll_line = Some(pos),
                DiffCheckpointTarget::PendingFile(path) => self.pending_scroll_file = Some(path),
                DiffCheckpointTarget::TopAnchor(anchor) => {
                    self.pending_diff_restore_anchor = Some(anchor);
                    self.pending_diff_restore_scroll_gen =
                        Some(self.diff_state.read(cx).user_scroll_generation());
                }
                DiffCheckpointTarget::ScrollOffset(offset) => {
                    self.pending_diff_scroll_top = Some(offset);
                    self.pending_diff_restore_scroll_gen =
                        Some(self.diff_state.read(cx).user_scroll_generation());
                }
            }
        }
    }

    fn apply_loaded_detail(
        &mut self,
        mut detail: ReviewDetail,
        target: LoadTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target_compare = target.compare_revision;
        let reset_view_state = target.is_switching();
        let preserve_focused_mode = matches!(target.kind, LoadKind::RestoreCheckpoint(_));
        let prev_revision = self
            .detail
            .as_ref()
            .map_or(self.viewed_revision, |d| d.revision.revision);
        let next_revision = detail.revision.revision;
        if prev_revision > 0 && prev_revision != next_revision {
            let current_draft = self.general_composer.read(cx).value().to_string();
            if current_draft.trim().is_empty() {
                self.general_drafts_by_revision.remove(&prev_revision);
            } else {
                self.general_drafts_by_revision
                    .insert(prev_revision, current_draft);
            }
            let restored = self
                .general_drafts_by_revision
                .remove(&next_revision)
                .unwrap_or_default();
            self.general_composer
                .update(cx, |input, cx| input.set_value(restored, window, cx));
        }

        for (file_id, viewed) in std::mem::take(&mut self.pending_viewed_updates) {
            if let Some(meta) = detail.files_meta.iter_mut().find(|f| f.id == file_id) {
                meta.viewed = viewed;
            }
        }

        let switching = reset_view_state
            || (self.viewed_revision > 0 && self.viewed_revision != next_revision)
            || self.compare_revision != target_compare;
        self.viewed_revision = next_revision;
        self.compare_revision = target_compare;
        if switching {
            self.stream_sync_task = None;
            self.file_load_tasks.clear();
            self.file_errors.clear();
            self.clear_active_pane_drags(cx);
            self.overview_scroll_handle.set_offset(Point::default());
            self.overview_rail_scroll_handle
                .set_offset(Point::default());
            self.findings_scroll_handle.set_offset(Point::default());
            self.graph_scroll_handle.set_offset(Point::default());
            self.graph_canvas_scroll_handle.set_offset(Point::default());
            self.discussion_scroll_handle.set_offset(Point::default());
            self.findings_node_filter = None;
            self.clear_pending_diff_scroll_targets();
            self.inline_composer = None;
            self.last_diff_keys.clear();
            self.diff_state.update(cx, |state, cx| {
                state.set_files(Vec::new(), cx);
            });
            if reset_view_state && !preserve_focused_mode {
                self.focused_mode_initialized = false;
            }
            self.last_revealed_file_path = None;
            self.expanded_code_refs.clear();
        }
        let target_jump = match target.kind {
            LoadKind::Refresh => None,
            LoadKind::SwitchView { pending_jump } => pending_jump,
            LoadKind::RestoreCheckpoint(cp) => {
                self.apply_nav_checkpoint_fields(*cp, window, cx);
                None
            }
        };
        if self
            .pending_revision_notice
            .as_ref()
            .is_some_and(|n| detail.revision.revision >= n.revision)
        {
            self.pending_revision_notice = None;
        }
        let active_files = self.active_files_meta(&detail);
        if !self.focused_mode_initialized {
            self.focused_mode_initialized = true;
            self.focused_mode = should_default_focused_mode(active_files.len());
        }
        self.active_meta_index = active_files
            .iter()
            .enumerate()
            .map(|(ix, m)| (m.path.clone(), ix))
            .collect();
        self.detail = Some(detail);
        self.prune_stale_findings_node_filter();
        self.sync_graph_elapsed_ticker(cx);
        self.prune_inaccessible_ask_composers();
        self.error = None;
        if let Some(jump) = target_jump.or_else(|| self.pending_jump.take()) {
            if !self.apply_local_jump(&jump.file_path, jump.side, jump.line, false, window, cx) {
                self.sync_tree_and_diff(window, cx);
            }
        } else {
            self.sync_tree_and_diff(window, cx);
        }
        cx.notify();
    }

    pub(super) fn filtered_files<'a>(
        &self,
        detail: &'a ReviewDetail,
        cx: &App,
    ) -> Vec<&'a ReviewFileMeta> {
        let query = self
            .file_filter_input
            .read(cx)
            .value()
            .trim()
            .to_ascii_lowercase();
        let compare_mode = self.compare_revision > 0;
        let finding_paths: HashSet<&str> = if !compare_mode && self.findings_only {
            self.revision_audit(detail)
                .map(|a| {
                    a.findings
                        .iter()
                        .filter(|f| is_actionable_finding(f) && !f.file_path.is_empty())
                        .map(|f| f.file_path.as_str())
                        .collect()
                })
                .unwrap_or_default()
        } else {
            HashSet::new()
        };

        self.active_files_meta(detail)
            .iter()
            .filter(|f| {
                if !compare_mode && self.findings_only && !finding_paths.contains(f.path.as_str()) {
                    return false;
                }
                if !query.is_empty() && !f.path.to_ascii_lowercase().contains(&query) {
                    return false;
                }
                true
            })
            .collect()
    }

    fn is_target_path_resolved(
        &self,
        head_revision: i32,
        active_metas: &[ReviewFileMeta],
        path: &str,
    ) -> bool {
        let Some(meta) = active_metas.iter().find(|m| m.path == path) else {
            return true;
        };
        if !meta.omitted_reason.is_empty() {
            return true;
        }
        let key = self.cache_key_for_parts(head_revision, meta.id, &meta.path);
        self.file_cache.peek(&key).is_some() || self.file_errors.contains_key(&key)
    }

    pub(super) fn sync_tree_and_diff(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.stream_sync_task = None;
        struct SyncSnapshot {
            head_revision: i32,
            total_active_non_omitted: usize,
            filtered_metas: Vec<ReviewFileMeta>,
        }

        let SyncSnapshot {
            head_revision,
            total_active_non_omitted,
            filtered_metas,
        } = {
            let Some(detail) = self.detail.as_ref() else {
                return;
            };
            SyncSnapshot {
                head_revision: detail.revision.revision,
                total_active_non_omitted: self
                    .active_files_meta(detail)
                    .iter()
                    .filter(|m| m.omitted_reason.is_empty())
                    .count(),
                filtered_metas: self
                    .filtered_files(detail, cx)
                    .into_iter()
                    .cloned()
                    .collect(),
            }
        };
        if let Some(selected) = &self.selected_file_path {
            if !filtered_metas.iter().any(|f| &f.path == selected) {
                self.selected_file_path = filtered_metas.first().map(|f| f.path.clone());
            }
        } else {
            self.selected_file_path = filtered_metas.first().map(|f| f.path.clone());
        }

        let next_paths: Vec<String> = filtered_metas.iter().map(|f| f.path.clone()).collect();
        let tree_changed = next_paths != self.last_tree_paths;
        let tree_items = tree_changed.then(|| {
            let filtered_refs: Vec<&ReviewFileMeta> = filtered_metas.iter().collect();
            build_file_tree_items(&filtered_refs)
        });
        if tree_changed {
            self.last_tree_paths = next_paths;
        }
        let selection_changed = self.last_revealed_file_path != self.selected_file_path;
        if tree_changed || selection_changed {
            self.last_revealed_file_path = self.selected_file_path.clone();
        }
        let selected_tree_id = self
            .selected_file_path
            .as_ref()
            .map(|p| SharedString::from(format!("file:{p}")));
        if tree_changed || (selection_changed && selected_tree_id.is_some()) {
            self.tree_state.update(cx, |tree, cx| {
                if let Some(items) = tree_items {
                    tree.set_items(items, cx);
                }
                if let Some(ref id) = selected_tree_id {
                    tree.reveal_item(id, ScrollStrategy::Center, cx);
                    if let Some(ix) = tree.index_of(id) {
                        tree.set_selected_index(Some(ix), cx);
                    }
                }
            });
        }

        let active_metas: Vec<ReviewFileMeta> = if self.focused_mode {
            self.file_cache.restore_default_capacity();
            self.stream_truncated_count = 0;
            self.selected_file_path
                .as_deref()
                .and_then(|sel| filtered_metas.iter().find(|f| f.path == sel))
                .cloned()
                .map(|m| vec![m])
                .unwrap_or_default()
        } else {
            self.stream_truncated_count =
                filtered_metas.len().saturating_sub(MAX_STREAM_MODE_FILES);
            let metas: Vec<ReviewFileMeta> = filtered_metas
                .iter()
                .take(MAX_STREAM_MODE_FILES)
                .cloned()
                .collect();
            self.file_cache
                .ensure_min_capacity(total_active_non_omitted.min(MAX_STREAM_MODE_FILES));
            metas
        };

        let mut diff_files = Vec::new();
        let mut next_diff_keys = Vec::with_capacity(active_metas.len());
        let mut to_fetch = Vec::new();
        for meta in &active_metas {
            if !meta.omitted_reason.is_empty() {
                continue;
            }
            let key = self.cache_key_for_parts(head_revision, meta.id, &meta.path);
            let cached = if self.focused_mode {
                self.file_cache.get(&key)
            } else {
                self.file_cache.peek(&key)
            };
            if let Some(entry) = cached {
                if let Some(df) = &entry.diff {
                    diff_files.push(df.clone());
                    next_diff_keys.push(key);
                }
            } else if !self.file_load_tasks.contains_key(&key)
                && !self.file_errors.contains_key(&key)
            {
                to_fetch.push(meta.clone());
            }
        }

        let has_pending_visible_fetches = !to_fetch.is_empty()
            || active_metas.iter().any(|meta| {
                meta.omitted_reason.is_empty()
                    && self.file_load_tasks.contains_key(&self.cache_key_for_parts(
                        head_revision,
                        meta.id,
                        &meta.path,
                    ))
            });
        let files_changed = next_diff_keys != self.last_diff_keys;
        let line_target_resolved = self.pending_scroll_line.as_ref().is_some_and(|pos| {
            self.is_target_path_resolved(head_revision, &active_metas, pos.path().as_ref())
        });
        let file_target_resolved = self
            .pending_scroll_file
            .as_deref()
            .is_some_and(|p| self.is_target_path_resolved(head_revision, &active_metas, p));
        let context_lines = if self.show_full_context {
            None
        } else {
            Some(3)
        };
        let pending_line = self.pending_scroll_line.clone();
        let pending_file = self.pending_scroll_file.clone();
        let mut pending_diff_scroll_top = self.pending_diff_scroll_top;
        let mut pending_diff_restore_anchor = self.pending_diff_restore_anchor.clone();
        let restore_scroll_gen = self.pending_diff_restore_scroll_gen;
        let mut clear_pending_line = false;
        let mut clear_pending_file = false;
        let mut clear_pending_diff_scroll_top = false;

        self.diff_state.update(cx, |state, cx| {
            // #909 / #919 / #945 / #958: Cancel pending restore only on real user scroll/toggle,
            // never on GPUI upward viewport clamping while trailing Stream files are still loading.
            if (pending_diff_restore_anchor.is_some() || pending_diff_scroll_top.is_some())
                && restore_scroll_gen
                    .is_some_and(|scroll_gen| state.user_scroll_generation() != scroll_gen)
            {
                pending_diff_restore_anchor = None;
                pending_diff_scroll_top = None;
                clear_pending_diff_scroll_top = true;
            }
            let mut prev_anchor = None;
            if files_changed {
                let prev_selection = state.selected_lines();
                if pending_line.is_none() && pending_file.is_none() {
                    prev_anchor = state.top_visible_anchor();
                }
                state.set_files(diff_files, cx);
                if state.context_lines() != context_lines {
                    state.set_context_lines(context_lines, cx);
                }
                if let Some(sel) = prev_selection {
                    let start_pos =
                        DiffLinePosition::new(sel.path().clone(), sel.side(), sel.start());
                    let end_pos =
                        DiffLinePosition::new(sel.path().clone(), sel.end_side(), sel.end());
                    if state.has_line(&start_pos) && state.has_line(&end_pos) {
                        state.set_selected_lines(Some(sel), cx);
                    }
                }
            } else if state.context_lines() != context_lines {
                state.set_context_lines(context_lines, cx);
            }

            let mut did_explicit_scroll = false;
            if let Some(pos) = pending_line.as_ref() {
                if state.has_line(pos) {
                    state.scroll_to_line(pos.clone(), cx);
                    did_explicit_scroll = true;
                    clear_pending_line = true;
                } else if line_target_resolved {
                    if state.files().iter().any(|f| f.path() == pos.path()) {
                        state.scroll_to_file(pos.path().as_ref(), cx);
                        did_explicit_scroll = true;
                    }
                    clear_pending_line = true;
                }
            }
            if let Some(target_path) = pending_file.as_deref() {
                if state
                    .files()
                    .iter()
                    .any(|f| f.path().as_ref() == target_path)
                {
                    state.scroll_to_file(target_path, cx);
                    did_explicit_scroll = true;
                    clear_pending_file = true;
                } else if file_target_resolved {
                    clear_pending_file = true;
                }
            }
            if !did_explicit_scroll && pending_line.is_none() && pending_file.is_none() {
                if let Some(anchor) = pending_diff_restore_anchor.as_ref() {
                    if state.restore_top_anchor(anchor, true, cx) {
                        did_explicit_scroll = true;
                        if !has_pending_visible_fetches {
                            clear_pending_diff_scroll_top = true;
                        }
                    } else if !has_pending_visible_fetches {
                        clear_pending_diff_scroll_top = true;
                    }
                } else if let Some(scroll_top) = pending_diff_scroll_top
                    && !has_pending_visible_fetches
                {
                    if !state.files().is_empty() {
                        state.restore_scroll_top(scroll_top, cx);
                        did_explicit_scroll = true;
                    }
                    clear_pending_diff_scroll_top = true;
                }
            }
            if files_changed
                && !did_explicit_scroll
                && let Some(anchor) = prev_anchor
            {
                state.restore_top_anchor(&anchor, false, cx);
            }
        });

        if files_changed {
            self.last_diff_keys = next_diff_keys;
        }
        if clear_pending_line {
            self.pending_scroll_line = None;
        }
        if clear_pending_file {
            self.pending_scroll_file = None;
        }
        if clear_pending_diff_scroll_top {
            self.pending_diff_scroll_top = None;
            self.pending_diff_restore_anchor = None;
            self.pending_diff_restore_scroll_gen = None;
        } else if (self.pending_diff_restore_anchor.is_some()
            || self.pending_diff_scroll_top.is_some())
            && self.pending_diff_restore_scroll_gen.is_none()
        {
            self.pending_diff_restore_scroll_gen =
                Some(self.diff_state.read(cx).user_scroll_generation());
        } else if self.pending_diff_restore_anchor.is_none()
            && self.pending_diff_scroll_top.is_none()
        {
            self.pending_diff_restore_scroll_gen = None;
        }

        self.prioritize_and_spawn_fetches(head_revision, to_fetch, window, cx);
        cx.notify();
    }

    fn spawn_file_fetch(
        &mut self,
        head_revision: i32,
        meta: ReviewFileMeta,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.connected {
            return;
        }
        let key = self.cache_key_for_parts(head_revision, meta.id, &meta.path);
        if self.file_load_tasks.contains_key(&key) {
            return;
        }
        let compare_revision = self.compare_revision;
        let review_id = self.review_id.clone();
        let file_id = meta.id;
        let path = meta.path;

        if compare_revision > 0 {
            let call = cx
                .global::<GrpcClient>()
                .compare_review_file(CompareReviewFileParams {
                    review_id,
                    base_revision: compare_revision,
                    head_revision,
                    path,
                });
            self.spawn_entry_fetch(
                key,
                call,
                |cmp| CachedFileEntry {
                    diff: build_diff_from_compare(&cmp),
                    omitted_reason: cmp.omitted_reason,
                    before_content: cmp.before_content,
                    after_content: cmp.after_content,
                },
                window,
                cx,
            );
        } else {
            let call = cx
                .global::<GrpcClient>()
                .get_review_file(review_id, file_id);
            self.spawn_entry_fetch(
                key,
                call,
                |file| CachedFileEntry {
                    diff: build_diff_from_review(&file),
                    omitted_reason: file.omitted_reason,
                    before_content: file.before_content,
                    after_content: file.after_content,
                },
                window,
                cx,
            );
        }
    }

    fn spawn_entry_fetch<T: Send + 'static>(
        &mut self,
        key: ReviewFileCacheKey,
        call: RpcCall<T>,
        build_entry: fn(T) -> CachedFileEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key_done = key.clone();
        let executor = cx.background_executor().clone();
        let call_task = cx.spawn_in(window, async move |view, cx| {
            let outcome = match call.recv().await {
                Ok(payload) => {
                    let entry = executor.spawn(async move { build_entry(payload) }).await;
                    Ok(entry)
                }
                Err(err) => Err(err),
            };
            let _ = view.update_in(cx, |this, window, cx| {
                this.finish_file_fetch(key_done, outcome, window, cx);
            });
        });
        self.file_load_tasks.insert(key, call_task);
    }

    fn prioritize_and_spawn_fetches(
        &mut self,
        head_revision: i32,
        mut to_fetch: Vec<ReviewFileMeta>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let available_slots =
            MAX_CONCURRENT_FILE_FETCHES.saturating_sub(self.file_load_tasks.len());
        if available_slots == 0 || !self.connected || to_fetch.is_empty() {
            return;
        }
        let priority_path: Option<String> = self
            .pending_scroll_line
            .as_ref()
            .map(|p| p.path().to_string())
            .or_else(|| self.pending_scroll_file.clone())
            .or_else(|| self.selected_file_path.clone());
        if let Some(target_path) = priority_path.as_deref()
            && let Some(pos) = to_fetch.iter().position(|m| m.path == target_path)
            && pos > 0
        {
            let target_meta = to_fetch.remove(pos);
            to_fetch.insert(0, target_meta);
        }
        for meta in to_fetch.into_iter().take(available_slots) {
            self.spawn_file_fetch(head_revision, meta, window, cx);
        }
    }

    fn fill_fetch_slots(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.file_load_tasks.len() >= MAX_CONCURRENT_FILE_FETCHES || !self.connected {
            return;
        }
        let Some(detail) = self.detail.as_ref() else {
            return;
        };
        let head_revision = detail.revision.revision;
        let filtered = self.filtered_files(detail, cx);
        let active_metas: Vec<ReviewFileMeta> = if self.focused_mode {
            self.selected_file_path
                .as_deref()
                .and_then(|sel| filtered.iter().find(|f| f.path == sel))
                .map(|m| vec![(*m).clone()])
                .unwrap_or_default()
        } else {
            filtered
                .iter()
                .take(MAX_STREAM_MODE_FILES)
                .map(|m| (*m).clone())
                .collect()
        };
        let mut to_fetch = Vec::new();
        for meta in active_metas {
            if !meta.omitted_reason.is_empty() {
                continue;
            }
            let key = self.cache_key_for_parts(head_revision, meta.id, &meta.path);
            if self.file_cache.peek(&key).is_none()
                && !self.file_load_tasks.contains_key(&key)
                && !self.file_errors.contains_key(&key)
            {
                to_fetch.push(meta);
            }
        }
        self.prioritize_and_spawn_fetches(head_revision, to_fetch, window, cx);
    }

    fn schedule_stream_sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.stream_sync_task.is_some() {
            return;
        }
        self.stream_sync_task = Some(cx.spawn_in(window, async move |view, cx| {
            cx.background_executor().timer(STREAM_SYNC_DEBOUNCE).await;
            let _ = view.update_in(cx, |this, window, cx| {
                this.stream_sync_task = None;
                this.sync_tree_and_diff(window, cx);
            });
        }));
    }

    fn finish_file_fetch(
        &mut self,
        key: ReviewFileCacheKey,
        outcome: Result<CachedFileEntry, crate::api::ApiError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.file_load_tasks.remove(&key).is_none() {
            return;
        }
        let finished_path: Option<String> = match &key {
            ReviewFileCacheKey::CompareFile { path, .. } => Some(path.clone()),
            ReviewFileCacheKey::RevisionFile { file_id, .. } => self
                .detail
                .as_ref()
                .and_then(|d| self.active_files_meta(d).iter().find(|f| f.id == *file_id))
                .map(|f| f.path.clone()),
        };
        let targeted_pending_line = finished_path.as_deref().is_some_and(|p| {
            self.pending_scroll_line
                .as_ref()
                .is_some_and(|pos| pos.path().as_ref() == p)
        });
        let targeted_pending_file = finished_path
            .as_deref()
            .is_some_and(|p| self.pending_scroll_file.as_deref() == Some(p));
        let is_selected_path = finished_path
            .as_deref()
            .is_some_and(|p| self.selected_file_path.as_deref() == Some(p));
        let flush_immediately = self.focused_mode
            || targeted_pending_line
            || targeted_pending_file
            || is_selected_path
            || self.file_load_tasks.is_empty()
            || self.diff_state.read(cx).files().is_empty();

        let clear_targets_before_sync = match outcome {
            Ok(entry) if entry.diff.is_none() && entry.omitted_reason.is_empty() => {
                self.file_errors
                    .insert(key, "Unable to parse diff for this file.".to_string());
                true
            }
            Ok(entry) => {
                self.file_errors.remove(&key);
                self.file_cache.insert(key, entry);
                false
            }
            Err(err) => {
                self.file_errors.insert(key, err.to_string());
                true
            }
        };

        if clear_targets_before_sync {
            if targeted_pending_line {
                self.pending_scroll_line = None;
            }
            if targeted_pending_file {
                self.pending_scroll_file = None;
            }
        }

        if flush_immediately {
            self.sync_tree_and_diff(window, cx);
        } else {
            self.fill_fetch_slots(window, cx);
            self.schedule_stream_sync(window, cx);
        }

        if !clear_targets_before_sync {
            if targeted_pending_line {
                self.pending_scroll_line = None;
            }
            if targeted_pending_file {
                self.pending_scroll_file = None;
            }
        }
    }

    pub(super) fn retry_file_load(
        &mut self,
        meta: &ReviewFileMeta,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(detail) = self.detail.as_ref() else {
            return;
        };
        let key = self.cache_key_for_parts(detail.revision.revision, meta.id, &meta.path);
        self.file_errors.remove(&key);
        self.sync_tree_and_diff(window, cx);
    }

    pub fn select_file_by_path(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel_in_flight_view_switch(cx);
        self.clear_pending_diff_scroll_targets();
        self.selected_file_path = Some(path.to_string());
        if self.focused_mode {
            self.pending_scroll_file = None;
            self.sync_tree_and_diff(window, cx);
            return;
        }

        let stream_target = self.detail.as_ref().and_then(|detail| {
            let head_revision = detail.revision.revision;
            let filtered = self.filtered_files(detail, cx);
            filtered
                .iter()
                .enumerate()
                .find(|(_, meta)| meta.path == path)
                .map(|(idx, meta)| {
                    let is_omitted = self.effective_omitted_reason(detail, meta).is_some();
                    let key = self.cache_key_for_parts(head_revision, meta.id, &meta.path);
                    let is_errored = self.file_errors.contains_key(&key);
                    StreamSelectTarget {
                        index: idx,
                        is_omitted,
                        is_errored,
                    }
                })
        });
        if stream_target
            .as_ref()
            .is_some_and(|t| t.index >= MAX_STREAM_MODE_FILES)
        {
            self.focused_mode = true;
            self.pending_scroll_file = None;
            self.sync_tree_and_diff(window, cx);
            return;
        }

        self.last_revealed_file_path = Some(path.to_string());
        let tree_id = SharedString::from(format!("file:{path}"));
        self.tree_state.update(cx, |tree, cx| {
            if tree.index_of(&tree_id).is_none() {
                tree.reveal_item(&tree_id, ScrollStrategy::Center, cx);
            }
            if let Some(ix) = tree.index_of(&tree_id)
                && tree.selected_index() != Some(ix)
            {
                tree.set_selected_index(Some(ix), cx);
            }
        });

        let in_diff = self
            .diff_state
            .read(cx)
            .files()
            .iter()
            .any(|f| f.path().as_ref() == path);
        if in_diff {
            self.pending_scroll_file = None;
            self.diff_state.update(cx, |diff, cx| {
                diff.scroll_to_file(path, cx);
            });
            cx.notify();
        } else if stream_target
            .as_ref()
            .is_some_and(|t| !t.is_omitted && !t.is_errored)
        {
            self.pending_scroll_file = Some(path.to_string());
            self.sync_tree_and_diff(window, cx);
        } else {
            self.pending_scroll_file = None;
            cx.notify();
        }
    }

    fn capture_nav_checkpoint(&self, cx: &App) -> ReviewJumpCheckpoint {
        let viewed_revision = self
            .detail
            .as_ref()
            .map_or(self.viewed_revision, |d| d.revision.revision);
        let user_scrolled_since_restore = self.has_user_scrolled_since_pending_restore(cx);
        let diff_target = if self.active_tab == ReviewTab::Changes {
            if let Some(pos) = &self.pending_scroll_line {
                Some(DiffCheckpointTarget::PendingLine(pos.clone()))
            } else if let Some(path) = &self.pending_scroll_file {
                Some(DiffCheckpointTarget::PendingFile(path.clone()))
            } else if !user_scrolled_since_restore
                && let Some(anchor) = &self.pending_diff_restore_anchor
            {
                Some(DiffCheckpointTarget::TopAnchor(anchor.clone()))
            } else if !user_scrolled_since_restore
                && let Some(offset) = self.pending_diff_scroll_top
            {
                Some(DiffCheckpointTarget::ScrollOffset(offset))
            } else {
                let diff = self.diff_state.read(cx);
                diff.top_visible_anchor()
                    .map(DiffCheckpointTarget::TopAnchor)
                    .or_else(|| Some(DiffCheckpointTarget::ScrollOffset(diff.scroll_top())))
            }
        } else {
            None
        };
        ReviewJumpCheckpoint {
            viewed_revision,
            compare_revision: self.compare_revision,
            active_tab: self.active_tab,
            selected_file_path: self.selected_file_path.clone(),
            focused_mode: self.focused_mode,
            findings_only: self.findings_only,
            file_filter: self.file_filter_input.read(cx).value().to_string(),
            overview_scroll_offset: self.overview_scroll_handle.offset(),
            overview_rail_scroll_offset: self.overview_rail_scroll_handle.offset(),
            findings_scroll_offset: self.findings_scroll_handle.offset(),
            graph_scroll_offset: self.graph_scroll_handle.offset(),
            graph_canvas_scroll_offset: self.graph_canvas_scroll_handle.offset(),
            discussion_scroll_offset: self.discussion_scroll_handle.offset(),
            findings_node_filter: self.findings_node_filter.clone(),
            diff_target,
        }
    }

    fn push_checkpoint_value(&mut self, cp: ReviewJumpCheckpoint, cx: &mut Context<Self>) {
        push_bounded_checkpoint(&mut self.nav_back, cp);
        self.nav_forward.clear();
        cx.emit(ReviewDetailEvent::NavHistoryChanged);
    }

    fn push_nav_checkpoint(&mut self, cx: &mut Context<Self>) {
        let cp = self.capture_nav_checkpoint(cx);
        self.push_checkpoint_value(cp, cx);
    }

    fn apply_restored_nav_checkpoint(
        &mut self,
        cp: ReviewJumpCheckpoint,
        history_rollback: Option<HistoryRollback>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let active_rev = self
            .detail
            .as_ref()
            .map_or(self.viewed_revision, |d| d.revision.revision);
        let will_switch_revision = cp.viewed_revision > 0
            && (cp.viewed_revision != active_rev || cp.compare_revision != self.compare_revision);

        if will_switch_revision {
            self.pending_jump = None;
            self.load_review(
                LoadTarget {
                    revision: cp.viewed_revision,
                    compare_revision: cp.compare_revision,
                    kind: LoadKind::RestoreCheckpoint(Box::new(cp)),
                    history_rollback,
                },
                window,
                cx,
            );
        } else {
            let target_rev = cp.viewed_revision;
            let target_compare = cp.compare_revision;
            self.apply_nav_checkpoint_fields(cp, window, cx);
            let should_cancel_load = self.pending_load_target.as_ref().is_some_and(|t| {
                t.is_switching() || t.revision != target_rev || t.compare_revision != target_compare
            });
            if should_cancel_load {
                self.load_generation = self.load_generation.wrapping_add(1);
                self.load_task = None;
                self.pending_load_target = None;
                self.pending_jump = None;
                self.loading = false;
            }
            if self.detail.is_some() {
                self.sync_tree_and_diff(window, cx);
            }
        }
        cx.emit(ReviewDetailEvent::NavHistoryChanged);
        cx.notify();
    }

    fn step_history(
        &mut self,
        dir: HistoryStepDirection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if dir == HistoryStepDirection::Back
            && (self.pending_load_target.as_ref().is_some_and(|t| {
                matches!(t.kind, LoadKind::SwitchView { .. }) && t.history_rollback.is_some()
            }) || self.failed_load_target.as_ref().is_some_and(|f| {
                matches!(f.target.kind, LoadKind::SwitchView { .. })
                    && f.target.history_rollback.is_some()
            }))
        {
            self.cancel_in_flight_view_switch(cx);
            return true;
        }
        let Some(peeked) = (match dir {
            HistoryStepDirection::Back => self.nav_back.back(),
            HistoryStepDirection::Forward => self.nav_forward.back(),
        }) else {
            return false;
        };
        let active_rev = self
            .detail
            .as_ref()
            .map_or(self.viewed_revision, |d| d.revision.revision);
        let will_switch_revision = peeked.viewed_revision > 0
            && (peeked.viewed_revision != active_rev
                || peeked.compare_revision != self.compare_revision);
        if will_switch_revision && self.has_unsent_inline_draft(cx) {
            let weak: WeakEntity<Self> = cx.entity().downgrade();
            window.open_alert_dialog(cx, move |alert: AlertDialog, _, _| {
                let weak = weak.clone();
                alert
                    .confirm()
                    .title("Discard unsent inline comment?")
                    .description(
                        "Navigating to another revision discards your unsent inline comment draft.",
                    )
                    .ok_text("Discard and navigate")
                    .ok_variant(ButtonVariant::Danger)
                    .cancel_text("Stay")
                    .on_ok(move |_, window, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            if this.commit_history_step(dir, window, cx) {
                                this.focus_handle.focus(window, cx);
                            }
                        });
                        true
                    })
            });
            return true;
        }
        self.commit_history_step(dir, window, cx)
    }

    fn commit_history_step(
        &mut self,
        dir: HistoryStepDirection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        // #931: Check destination stack before taking pending or failed restore targets.
        let has_target = match dir {
            HistoryStepDirection::Back => !self.nav_back.is_empty(),
            HistoryStepDirection::Forward => !self.nav_forward.is_empty(),
        };
        if !has_target {
            return false;
        }

        let mut chained = if matches!(
            self.pending_load_target.as_ref().map(|t| &t.kind),
            Some(LoadKind::RestoreCheckpoint(_))
        ) {
            self.pending_load_target.take()
        } else if matches!(
            self.failed_load_target.as_ref().map(|f| &f.target.kind),
            Some(LoadKind::RestoreCheckpoint(_))
        ) {
            self.error = None;
            self.failed_load_target.take().map(|failed| failed.target)
        } else {
            None
        };

        let active_rev = self
            .detail
            .as_ref()
            .map_or(self.viewed_revision, |d| d.revision.revision);
        let peeked_will_switch = match dir {
            HistoryStepDirection::Back => self.nav_back.back(),
            HistoryStepDirection::Forward => self.nav_forward.back(),
        }
        .is_some_and(|cp| {
            cp.viewed_revision > 0
                && (cp.viewed_revision != active_rev
                    || cp.compare_revision != self.compare_revision)
        });

        let rollback = if peeked_will_switch {
            chained
                .as_mut()
                .and_then(|t| t.history_rollback.take())
                .or_else(|| Some(self.capture_history_rollback()))
        } else {
            None
        };
        let had_chained = chained.is_some();
        let current = if let Some(LoadTarget {
            kind: LoadKind::RestoreCheckpoint(restore),
            ..
        }) = chained
        {
            *restore
        } else {
            self.capture_nav_checkpoint(cx)
        };
        let Some(target) =
            commit_history_step(dir, &mut self.nav_back, &mut self.nav_forward, current)
        else {
            return false;
        };
        if had_chained {
            self.load_generation = self.load_generation.wrapping_add(1);
            self.load_task = None;
            self.loading = false;
        }
        self.apply_restored_nav_checkpoint(target, rollback, window, cx);
        true
    }

    pub fn can_go_back(&self) -> bool {
        !self.nav_back.is_empty()
    }

    pub fn can_go_forward(&self) -> bool {
        !self.nav_forward.is_empty()
    }

    pub fn go_back(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.step_history(HistoryStepDirection::Back, window, cx)
    }

    pub fn go_forward(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.step_history(HistoryStepDirection::Forward, window, cx)
    }

    pub(super) fn back_return_label(&self) -> Option<&'static str> {
        if self.active_tab != ReviewTab::Changes {
            return None;
        }
        match self.nav_back.back()?.active_tab {
            ReviewTab::Overview => Some("Overview"),
            ReviewTab::Findings => Some("Findings"),
            ReviewTab::Graph => Some("Graph"),
            ReviewTab::Discussion => Some("Discussion"),
            ReviewTab::Changes => None,
        }
    }

    pub fn jump_to_file_header(
        &mut self,
        file_path: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.cancel_in_flight_view_switch(cx);
        let checkpoint = self.capture_nav_checkpoint(cx);
        let Some(target_omitted) = self.prepare_file_jump(file_path, window, cx) else {
            return false;
        };
        self.push_checkpoint_value(checkpoint, cx);
        self.clear_pending_diff_scroll_targets();
        self.pending_scroll_file =
            (!self.focused_mode && !target_omitted).then(|| file_path.to_string());
        self.sync_tree_and_diff(window, cx);
        true
    }

    pub fn jump_to_file_line(
        &mut self,
        target_revision: Option<i32>,
        file_path: &str,
        side: DiffSide,
        line: i32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(rev) = target_revision
            && rev > 0
            && (self.compare_revision > 0
                || self
                    .detail
                    .as_ref()
                    .is_some_and(|d| d.revision.revision != rev))
        {
            self.confirm_or_switch_view(
                rev,
                0,
                Some(PendingJump {
                    file_path: file_path.to_string(),
                    side,
                    line,
                }),
                window,
                cx,
            );
            return;
        }
        self.apply_local_jump(file_path, side, line, true, window, cx);
    }

    pub(super) fn prepare_file_jump(
        &mut self,
        file_path: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<bool> {
        struct PreparedJump {
            omitted: bool,
            needs_clear_filter: bool,
            target_idx: usize,
        }

        let prep = {
            let detail = self.detail.as_ref()?;
            let active_metas = self.active_files_meta(detail);
            let Some(active_idx) = active_metas.iter().position(|f| f.path == file_path) else {
                push_toast(
                    window,
                    NotificationType::Info,
                    format!("File {file_path} is not in the active diff."),
                    cx,
                );
                return None;
            };
            let target_meta = &active_metas[active_idx];
            let omitted = self.effective_omitted_reason(detail, target_meta).is_some();
            let filtered = self.filtered_files(detail, cx);
            let filtered_idx = filtered.iter().position(|f| f.path == file_path);
            PreparedJump {
                omitted,
                needs_clear_filter: filtered_idx.is_none(),
                target_idx: filtered_idx.unwrap_or(active_idx),
            }
        };

        self.clear_active_pane_drags(cx);
        self.active_tab = ReviewTab::Changes;
        if prep.needs_clear_filter {
            self.findings_only = false;
            self.file_filter_input.update(cx, |input, cx| {
                input.set_value("", window, cx);
            });
        }
        if !self.focused_mode && (prep.target_idx >= MAX_STREAM_MODE_FILES || prep.omitted) {
            self.focused_mode = true;
        }
        self.selected_file_path = Some(file_path.to_string());
        self.last_revealed_file_path = None;
        Some(prep.omitted)
    }

    fn apply_local_jump(
        &mut self,
        file_path: &str,
        side: DiffSide,
        line: i32,
        record_history: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.cancel_in_flight_view_switch(cx);
        let checkpoint = record_history.then(|| self.capture_nav_checkpoint(cx));
        let Some(target_omitted) = self.prepare_file_jump(file_path, window, cx) else {
            return false;
        };
        if let Some(cp) = checkpoint {
            self.push_checkpoint_value(cp, cx);
        }
        self.clear_pending_diff_scroll_targets();
        if target_omitted {
            self.pending_scroll_line = None;
        } else {
            let pos = DiffLinePosition::new(
                SharedString::from(file_path.to_string()),
                side,
                line.max(1) as usize,
            );
            self.pending_scroll_line = Some(pos);
        }
        self.sync_tree_and_diff(window, cx);
        true
    }

    /// Jumps to a file and 1-based line immediately if loaded, or queues the jump for when detail loads.
    pub fn queue_external_file_jump(
        &mut self,
        file_path: String,
        line: i32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target_line = line.max(1);
        if self.detail.is_some() {
            self.apply_local_jump(
                &file_path,
                DiffSide::Modified,
                target_line,
                false,
                window,
                cx,
            );
        } else {
            self.pending_jump = Some(PendingJump {
                file_path,
                side: DiffSide::Modified,
                line: target_line,
            });
        }
    }

    pub fn set_tab(&mut self, tab: ReviewTab, _window: &mut Window, cx: &mut Context<Self>) {
        if self.active_tab == tab {
            return;
        }
        self.clear_active_pane_drags(cx);
        self.cancel_in_flight_view_switch(cx);
        self.push_nav_checkpoint(cx);
        self.clear_pending_diff_restore_targets();
        self.active_tab = tab;
        self.sync_graph_elapsed_ticker(cx);
        cx.notify();
    }

    pub(super) fn open_findings_for_node(
        &mut self,
        node_key: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_tab(ReviewTab::Findings, window, cx);
        self.findings_node_filter = Some(node_key);
        self.findings_scroll_handle.set_offset(Point::default());
        cx.notify();
    }

    pub(super) fn open_finding_in_findings_tab(
        &mut self,
        finding_id: i64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_tab(ReviewTab::Findings, window, cx);
        if let Some(filter_key) = self.findings_node_filter.as_deref()
            && let Some(detail) = self.detail.as_ref()
            && let Some(audit) = self.revision_audit(detail)
            && audit
                .findings
                .iter()
                .find(|f| f.id == finding_id)
                .is_some_and(|f| !f.matches_node_filter(filter_key))
        {
            self.findings_node_filter = None;
            self.findings_scroll_handle.set_offset(Point::default());
            cx.notify();
        }
    }

    pub(super) fn set_findings_node_filter(
        &mut self,
        node_key: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if self.findings_node_filter == node_key {
            return;
        }
        self.findings_node_filter = node_key;
        self.findings_scroll_handle.set_offset(Point::default());
        cx.notify();
    }

    fn prune_stale_findings_node_filter(&mut self) {
        let Some(filter_key) = self.findings_node_filter.as_deref() else {
            return;
        };
        let Some(detail) = self.detail.as_ref() else {
            return;
        };
        let exists = self
            .revision_audit(detail)
            .is_some_and(|audit| audit_contains_node_filter(audit, filter_key));
        if !exists {
            self.findings_node_filter = None;
        }
    }

    fn graph_has_running_node(&self) -> bool {
        self.active_tab == ReviewTab::Graph
            && self
                .detail
                .as_ref()
                .and_then(|detail| self.revision_audit(detail))
                .is_some_and(|audit| {
                    audit
                        .runs
                        .iter()
                        .any(|run| run.status == pb::AuditRunStatus::Running)
                })
    }

    fn sync_graph_elapsed_ticker(&mut self, cx: &mut Context<Self>) {
        if !self.graph_has_running_node() {
            self.graph_elapsed_tick_task = None;
            return;
        }
        if self.graph_elapsed_tick_task.is_some() {
            return;
        }
        self.graph_elapsed_tick_task = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let keep_running = this
                    .update(cx, |view, cx| {
                        let active = view.graph_has_running_node();
                        if active {
                            cx.notify();
                        } else {
                            view.graph_elapsed_tick_task = None;
                        }
                        active
                    })
                    .unwrap_or(false);
                if !keep_running {
                    break;
                }
            }
        }));
    }

    pub fn set_focused_mode(&mut self, focused: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.focused_mode == focused {
            return;
        }
        self.cancel_in_flight_view_switch(cx);
        self.focused_mode = focused;
        self.clear_pending_diff_restore_targets();
        self.stream_sync_task = None;
        if focused {
            let selected_key = self.detail.as_ref().and_then(|detail| {
                let sel = self.selected_file_path.as_deref()?;
                let meta = self.active_file_meta_by_path(detail, sel)?;
                Some(self.cache_key_for_meta(detail, meta))
            });
            self.file_load_tasks
                .retain(|k, _| selected_key.as_ref() == Some(k));
        }
        self.sync_tree_and_diff(window, cx);
    }

    pub fn set_findings_only(&mut self, only: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.findings_only == only {
            return;
        }
        self.cancel_in_flight_view_switch(cx);
        self.findings_only = only;
        self.clear_pending_diff_restore_targets();
        self.sync_tree_and_diff(window, cx);
    }

    pub fn set_diff_mode(&mut self, mode: DiffMode, cx: &mut Context<Self>) {
        if self.diff_mode == mode {
            return;
        }
        self.diff_mode = mode;
        self.diff_state.update(cx, |state, cx| {
            state.set_mode(mode, cx);
        });
        cx.notify();
    }

    pub fn toggle_full_context(&mut self, cx: &mut Context<Self>) {
        self.show_full_context = !self.show_full_context;
        // #1004: Clear pending restore when switching to Hunks; preserve when switching to Full.
        if !self.show_full_context {
            self.clear_pending_diff_restore_targets();
        }
        let context_lines = if self.show_full_context {
            None
        } else {
            Some(3)
        };
        self.diff_state.update(cx, |state, cx| {
            state.set_context_lines(context_lines, cx);
        });
        cx.notify();
    }

    pub fn select_revision(&mut self, revision: i32, window: &mut Window, cx: &mut Context<Self>) {
        self.confirm_or_switch_view(revision, 0, None, window, cx);
    }

    pub fn select_compare_revision(
        &mut self,
        compare_revision: i32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.confirm_or_switch_view(self.viewed_revision, compare_revision, None, window, cx);
    }

    /// Switches directly to comparing `head_revision` against `base_revision`.
    pub fn compare_revisions(
        &mut self,
        head_revision: i32,
        base_revision: i32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.confirm_or_switch_view(head_revision, base_revision, None, window, cx);
    }

    fn confirm_or_switch_view(
        &mut self,
        target_revision: i32,
        target_compare: i32,
        pending_jump: Option<PendingJump>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let displayed = self.detail.as_ref().map(|d| ActiveViewTarget {
            revision: d.revision.revision,
            compare_revision: self.compare_revision,
        });
        let in_flight = self
            .pending_load_target
            .as_ref()
            .filter(|t| t.is_switching())
            .map(|t| ActiveViewTarget {
                revision: if t.revision > 0 {
                    t.revision
                } else {
                    self.viewed_revision
                },
                compare_revision: t.compare_revision,
            });
        let active = in_flight.or(displayed).unwrap_or(ActiveViewTarget {
            revision: self.viewed_revision,
            compare_revision: self.compare_revision,
        });
        let resolved_target_rev = if target_revision == 0 {
            active.revision
        } else {
            target_revision
        };
        if pending_jump.is_none() && resolved_target_rev > 0 {
            if let Some(flight) = in_flight
                && resolved_target_rev == flight.revision
                && target_compare == flight.compare_revision
            {
                return;
            }
            if let Some(shown) = displayed
                && resolved_target_rev == shown.revision
                && target_compare == shown.compare_revision
            {
                self.cancel_in_flight_view_switch(cx);
                return;
            }
        }

        if !self.has_unsent_inline_draft(cx) {
            self.cancel_in_flight_view_switch(cx);
            let rollback = self.capture_history_rollback();
            self.push_nav_checkpoint(cx);
            self.load_review(
                LoadTarget {
                    revision: target_revision,
                    compare_revision: target_compare,
                    kind: LoadKind::SwitchView { pending_jump },
                    history_rollback: Some(rollback),
                },
                window,
                cx,
            );
            return;
        }
        let weak: WeakEntity<Self> = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert: AlertDialog, _, _| {
            let weak = weak.clone();
            let jump = pending_jump.clone();
            alert
                .confirm()
                .title("Discard unsent inline comment?")
                .description(
                    "Switching revisions or compare views discards your unsent inline comment draft.",
                )
                .ok_text("Discard and switch")
                .ok_variant(ButtonVariant::Danger)
                .cancel_text("Stay")
                .on_ok(move |_, window, cx| {
                    let jump = jump.clone();
                    let _ = weak.update(cx, |this, cx| {
                        this.cancel_in_flight_view_switch(cx);
                        let rollback = this.capture_history_rollback();
                        this.push_nav_checkpoint(cx);
                        this.load_review(
                            LoadTarget {
                                revision: target_revision,
                                compare_revision: target_compare,
                                kind: LoadKind::SwitchView { pending_jump: jump },
                                history_rollback: Some(rollback),
                            },
                            window,
                            cx,
                        );
                    });
                    true
                })
        });
    }

    pub fn toggle_diagram_code(&mut self, show_code: bool, cx: &mut Context<Self>) {
        if self.show_diagram_code == show_code {
            return;
        }
        self.show_diagram_code = show_code;
        cx.notify();
    }

    pub(super) fn run_action<T: Send + 'static>(
        &mut self,
        call: RpcCall<T>,
        error_prefix: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
        on_ok: impl FnOnce(&mut Self, T, &mut Window, &mut Context<Self>) + 'static,
    ) {
        self.busy = true;
        cx.notify();
        self.action_task = Some(cx.spawn_in(window, async move |view, cx| {
            let outcome = call.recv().await;
            let _ = view.update_in(cx, |this, window, cx| {
                this.busy = false;
                this.action_task = None;
                match outcome {
                    Ok(value) => on_ok(this, value, window, cx),
                    Err(err) => {
                        push_toast(
                            window,
                            NotificationType::Error,
                            format!("{error_prefix}: {err}"),
                            cx,
                        );
                        cx.notify();
                    }
                }
            });
        }));
    }

    fn parse_comment_status_name(raw: &str) -> Option<pb::CommentStatus> {
        match raw.trim() {
            "open" => Some(pb::CommentStatus::Open),
            "addressed" => Some(pb::CommentStatus::Addressed),
            "resolved" => Some(pb::CommentStatus::Resolved),
            _ => None,
        }
    }

    pub(super) fn apply_audit_detail(
        &mut self,
        audit_detail: ReviewAuditDetail,
        cx: &mut Context<Self>,
    ) -> bool {
        let mut applied = false;
        if let Some(detail) = &mut self.detail
            && (audit_detail.audit.revision == detail.revision.revision
                || detail
                    .latest_audit
                    .as_ref()
                    .is_some_and(|cur| cur.audit.id == audit_detail.audit.id))
            && detail.latest_audit.as_ref().is_none_or(|cur| {
                audit_detail.audit.revision >= cur.audit.revision
                    || cur.audit.id == audit_detail.audit.id
            })
        {
            detail.latest_audit = Some(audit_detail);
            applied = true;
            self.prune_stale_findings_node_filter();
        }
        self.sync_graph_elapsed_ticker(cx);
        self.prune_inaccessible_ask_composers();
        applied
    }

    pub(super) fn apply_comment_delta(
        &mut self,
        comment: ReviewComment,
        parent_status: Option<pb::CommentStatus>,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(detail) = &mut self.detail else {
            return false;
        };
        if comment.revision > 0 && comment.revision != detail.revision.revision {
            return false;
        }
        let parent_resolved = match comment.parent_id {
            Some(parent_id) if parent_id > 0 => {
                let Some(thread) = detail.comments.iter_mut().find(|t| t.root.id == parent_id)
                else {
                    return false;
                };
                if let Some(existing) = thread.replies.iter_mut().find(|r| r.id == comment.id) {
                    *existing = comment;
                } else {
                    thread.replies.push(comment);
                }
                if let Some(status) = parent_status {
                    thread.root.status = status;
                    true
                } else {
                    false
                }
            }
            _ => {
                if let Some(thread) = detail.comments.iter_mut().find(|t| t.root.id == comment.id) {
                    thread.root = comment;
                } else {
                    detail.comments.push(ReviewCommentThread {
                        root: comment,
                        replies: Vec::new(),
                    });
                }
                true
            }
        };
        cx.notify();
        parent_resolved
    }

    pub(super) fn apply_review_summary_delta(
        &mut self,
        summary: ReviewSummary,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(detail) = &mut self.detail else {
            return false;
        };
        if summary.review.id != detail.review.id
            || (summary.review.current_revision > 0
                && summary.review.current_revision != detail.review.current_revision)
        {
            return false;
        }
        detail.review = summary.review;
        cx.notify();
        true
    }

    pub fn toggle_file_viewed(
        &mut self,
        file_id: i64,
        viewed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        let call = cx.global::<GrpcClient>().set_review_file_viewed(
            self.review_id.clone(),
            file_id,
            viewed,
        );
        self.run_action(
            call,
            "Failed to update viewed state",
            window,
            cx,
            move |this, val, _, cx| {
                this.apply_file_viewed(file_id, val, cx);
            },
        );
    }

    fn apply_file_viewed(&mut self, file_id: i64, viewed: bool, cx: &mut Context<Self>) -> bool {
        if self.loading {
            self.pending_viewed_updates.insert(file_id, viewed);
        }
        let mut matched = false;
        if let Some(detail) = &mut self.detail
            && let Some(meta) = detail.files_meta.iter_mut().find(|f| f.id == file_id)
        {
            meta.viewed = viewed;
            matched = true;
        }
        cx.notify();
        matched
    }

    pub fn open_inline_composer(
        &mut self,
        range: &DiffLineRange,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_switching_view() {
            return;
        }
        if range.side() != range.end_side() {
            push_toast(
                window,
                NotificationType::Warning,
                "Select lines on a single side (removed or added/context) to add an inline comment.",
                cx,
            );
            return;
        }
        let selection = InlineSelection {
            file_path: range.path().to_string(),
            diff_side: range.side(),
            start_line: range.start().min(range.end()).max(1) as i32,
            end_line: range.start().max(range.end()).max(1) as i32,
        };
        if self
            .inline_composer
            .as_ref()
            .is_some_and(|c| !c.input.read(cx).value().trim().is_empty())
        {
            let weak: WeakEntity<Self> = cx.entity().downgrade();
            window.open_alert_dialog(cx, move |alert: AlertDialog, _, _| {
                let weak = weak.clone();
                let selection = selection.clone();
                alert
                    .confirm()
                    .title("Discard unsent inline comment?")
                    .description(
                        "Opening a new inline composer will replace your unsent inline draft.",
                    )
                    .ok_text("Discard draft")
                    .ok_variant(ButtonVariant::Danger)
                    .cancel_text("Keep editing")
                    .on_ok(move |_, window, cx| {
                        let selection = selection.clone();
                        let _ = weak.update(cx, |this, cx| {
                            this.open_inline_composer_confirmed(&selection, window, cx);
                        });
                        true
                    })
            });
            return;
        }
        self.open_inline_composer_confirmed(&selection, window, cx);
    }

    fn open_inline_composer_confirmed(
        &mut self,
        selection: &InlineSelection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let file_path = selection.file_path.clone();
        let diff_side = selection.diff_side;
        let side = diff_side_to_comment(diff_side);
        let start_line = selection.start_line;
        let end_line = selection.end_line;

        let cache_key = self.detail.as_ref().and_then(|detail| {
            detail
                .files_meta
                .iter()
                .find(|f| f.path == file_path)
                .map(|meta| self.cache_key_for_meta(detail, meta))
        });
        let code_snippet = cache_key
            .as_ref()
            .and_then(|key| self.file_cache.peek(key))
            .map(|entry| {
                let text = if diff_side == DiffSide::Original {
                    &entry.before_content
                } else {
                    &entry.after_content
                };
                extract_code_snippet(text, start_line, end_line)
            })
            .unwrap_or_default();

        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder("Add inline comment... (Cmd/Ctrl+Enter to submit)")
                .auto_grow(2, 8)
        });
        input.update(cx, |s, cx| s.focus(window, cx));
        let sub = cx.subscribe_in(&input, window, |this, _, event: &InputEvent, window, cx| {
            if matches!(
                event,
                InputEvent::PressEnter {
                    secondary: true,
                    ..
                }
            ) {
                this.submit_inline_comment(window, cx);
            }
        });
        self.inline_composer = Some(InlineComposerState {
            file_path,
            side,
            start_line,
            end_line,
            code_snippet,
            input,
            _sub: sub,
        });
        cx.notify();
    }

    pub fn cancel_inline_composer(&mut self, cx: &mut Context<Self>) {
        self.inline_composer = None;
        cx.notify();
    }

    pub fn submit_inline_comment(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_switching_view() {
            return;
        }
        let Some(composer) = self.inline_composer.as_ref() else {
            return;
        };
        let body = composer.input.read(cx).value().trim().to_string();
        if body.is_empty() || self.busy {
            return;
        }
        let submitted = body.clone();
        let revision = self
            .detail
            .as_ref()
            .map_or(self.viewed_revision, |d| d.revision.revision);
        let params = CreateReviewCommentParams {
            review_id: self.review_id.clone(),
            revision,
            parent_id: None,
            file_path: composer.file_path.clone(),
            side: composer.side,
            start_line: composer.start_line,
            end_line: composer.end_line,
            code_snippet: composer.code_snippet.clone(),
            body,
            references: Vec::new(),
        };
        let call = cx.global::<GrpcClient>().create_review_comment(params);
        self.run_action(
            call,
            "Comment failed",
            window,
            cx,
            move |this, _, window, cx| {
                if this
                    .inline_composer
                    .as_ref()
                    .is_some_and(|c| c.input.read(cx).value().trim() == submitted)
                {
                    this.inline_composer = None;
                }
                this.reload(window, cx);
            },
        );
    }

    pub fn submit_general_comment(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let body = self.general_composer.read(cx).value().trim().to_string();
        if body.is_empty() || self.busy || self.is_switching_view() {
            return;
        }
        let submitted = body.clone();
        let revision = self
            .detail
            .as_ref()
            .map_or(self.viewed_revision, |d| d.revision.revision);
        let params = CreateReviewCommentParams {
            review_id: self.review_id.clone(),
            revision,
            parent_id: None,
            file_path: String::new(),
            side: pb::CommentSide::General,
            start_line: 0,
            end_line: 0,
            code_snippet: String::new(),
            body,
            references: Vec::new(),
        };
        let call = cx.global::<GrpcClient>().create_review_comment(params);
        self.run_action(
            call,
            "Comment failed",
            window,
            cx,
            move |this, _, window, cx| {
                let current_rev = this
                    .detail
                    .as_ref()
                    .map_or(this.viewed_revision, |d| d.revision.revision);
                if current_rev == revision {
                    if this.general_composer.read(cx).value().trim() == submitted {
                        this.general_composer
                            .update(cx, |input, cx| input.set_value("", window, cx));
                    }
                } else if this
                    .general_drafts_by_revision
                    .get(&revision)
                    .is_some_and(|draft| draft.trim() == submitted)
                {
                    this.general_drafts_by_revision.remove(&revision);
                }
                this.reload(window, cx);
            },
        );
    }

    pub fn toggle_reply_composer(
        &mut self,
        root_id: i64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(entry) = self.reply_composers.get_mut(&root_id) {
            entry.open = !entry.open;
            if entry.open {
                entry.input.update(cx, |s, cx| s.focus(window, cx));
            }
            cx.notify();
            return;
        }
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder("Write a reply... (Cmd/Ctrl+Enter to submit)")
                .auto_grow(2, 6)
        });
        let sub = cx.subscribe_in(
            &input,
            window,
            move |this, _, event: &InputEvent, window, cx| {
                if matches!(
                    event,
                    InputEvent::PressEnter {
                        secondary: true,
                        ..
                    }
                ) {
                    this.submit_reply_comment(root_id, window, cx);
                }
            },
        );
        input.update(cx, |s, cx| s.focus(window, cx));
        self.reply_composers.insert(
            root_id,
            ThreadComposerEntry {
                input,
                open: true,
                _sub: sub,
            },
        );
        cx.notify();
    }

    pub fn submit_reply_comment(
        &mut self,
        root_id: i64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = self.reply_composers.get(&root_id) else {
            return;
        };
        let body = entry.input.read(cx).value().trim().to_string();
        if body.is_empty() || self.busy {
            return;
        }
        let submitted = body.clone();
        let revision = self
            .detail
            .as_ref()
            .map_or(self.viewed_revision, |d| d.revision.revision);
        let params = CreateReviewCommentParams {
            review_id: self.review_id.clone(),
            revision,
            parent_id: Some(root_id),
            file_path: String::new(),
            side: pb::CommentSide::General,
            start_line: 0,
            end_line: 0,
            code_snippet: String::new(),
            body,
            references: Vec::new(),
        };
        let call = cx.global::<GrpcClient>().create_review_comment(params);
        self.run_action(
            call,
            "Reply failed",
            window,
            cx,
            move |this, _, window, cx| {
                if let Some(entry) = this.reply_composers.get_mut(&root_id)
                    && entry.input.read(cx).value().trim() == submitted
                {
                    entry.open = false;
                    entry.input.update(cx, |s, cx| s.set_value("", window, cx));
                }
                this.reload(window, cx);
            },
        );
    }

    pub fn toggle_comment_status(
        &mut self,
        comment_id: i64,
        next_status: pb::CommentStatus,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        let call = cx.global::<GrpcClient>().update_review_comment_status(
            self.review_id.clone(),
            comment_id,
            next_status,
        );
        self.run_action(
            call,
            "Comment status update failed",
            window,
            cx,
            |this, _, window, cx| {
                this.reload(window, cx);
            },
        );
    }

    pub fn toggle_ask_composer(
        &mut self,
        finding_id: i64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(entry) = self.ask_composers.get_mut(&finding_id) {
            entry.open = !entry.open;
            if entry.open {
                entry.input.update(cx, |s, cx| s.focus(window, cx));
            }
            cx.notify();
            return;
        }
        let audit_id = self
            .detail
            .as_ref()
            .and_then(|d| self.revision_audit(d))
            .map(|a| a.audit.id.clone())
            .unwrap_or_default();
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder("Ask the reviewer a follow-up question... (Cmd/Ctrl+Enter)")
                .auto_grow(2, 6)
        });
        let sub = cx.subscribe_in(
            &input,
            window,
            move |this, _, event: &InputEvent, window, cx| {
                if matches!(
                    event,
                    InputEvent::PressEnter {
                        secondary: true,
                        ..
                    }
                ) {
                    let current_audit_id = this
                        .detail
                        .as_ref()
                        .and_then(|d| this.revision_audit(d))
                        .map_or_else(|| audit_id.clone(), |a| a.audit.id.clone());
                    this.submit_ask_finding(current_audit_id, finding_id, window, cx);
                }
            },
        );
        input.update(cx, |s, cx| s.focus(window, cx));
        self.ask_composers.insert(
            finding_id,
            ThreadComposerEntry {
                input,
                open: true,
                _sub: sub,
            },
        );
        cx.notify();
    }

    pub(super) fn close_ask_composer(
        &mut self,
        finding_id: i64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(entry) = self.ask_composers.get_mut(&finding_id) {
            entry.open = false;
            entry.input.update(cx, |s, cx| s.set_value("", window, cx));
            cx.notify();
        }
    }

    pub fn submit_ask_finding(
        &mut self,
        audit_id: String,
        finding_id: i64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = self.ask_composers.get(&finding_id) else {
            return;
        };
        let body = entry.input.read(cx).value().trim().to_string();
        if body.is_empty() || self.busy {
            return;
        }
        let can_ask = !self.is_archived()
            && self
                .detail
                .as_ref()
                .and_then(|d| self.revision_audit(d))
                .is_some_and(|a| {
                    a.audit.id == audit_id
                        && !is_terminal_audit_status(a.audit.status)
                        && a.findings.iter().any(|f| {
                            f.id == finding_id
                                && f.duplicate_of_id.is_none()
                                && f.fixed_in_revision == 0
                        })
                });
        if !can_ask {
            return;
        }
        let submitted = body.clone();
        let call = cx.global::<GrpcClient>().ask_review_finding(
            self.review_id.clone(),
            audit_id,
            finding_id,
            body,
        );
        self.run_action(
            call,
            "Question failed",
            window,
            cx,
            move |this, audit_detail, window, cx| {
                if let Some(entry) = this.ask_composers.get_mut(&finding_id)
                    && entry.input.read(cx).value().trim() == submitted
                {
                    entry.open = false;
                    entry.input.update(cx, |s, cx| s.set_value("", window, cx));
                }
                this.apply_audit_detail(audit_detail, cx);
                cx.notify();
            },
        );
    }

    pub fn set_finding_decision(
        &mut self,
        audit_id: String,
        finding_id: i64,
        decision: pb::FindingFixDecision,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        let call = cx.global::<GrpcClient>().set_review_finding_decision(
            self.review_id.clone(),
            audit_id,
            finding_id,
            decision,
        );
        self.run_action(
            call,
            "Fix decision failed",
            window,
            cx,
            |this, audit_detail, _, cx| {
                this.apply_audit_detail(audit_detail, cx);
                cx.notify();
            },
        );
    }

    pub fn stage_confirmed(
        &mut self,
        audit_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        let call = cx
            .global::<GrpcClient>()
            .stage_confirmed_findings(self.review_id.clone(), audit_id);
        self.run_action(
            call,
            "Stage confirmed findings failed",
            window,
            cx,
            |this, audit_detail, _, cx| {
                this.apply_audit_detail(audit_detail, cx);
                cx.notify();
            },
        );
    }

    pub fn submit_fix_plan(
        &mut self,
        audit_id: String,
        use_queued: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        let call = cx
            .global::<GrpcClient>()
            .submit_review_fix_plan(SubmitFixPlanParams {
                review_id: self.review_id.clone(),
                audit_id,
                approved_finding_ids: Vec::new(),
                use_queued,
            });
        self.run_action(
            call,
            "Fix plan submission failed",
            window,
            cx,
            |this, audit_detail, window, cx| {
                this.apply_audit_detail(audit_detail, cx);
                this.reload(window, cx);
            },
        );
    }

    pub fn start_audit(
        &mut self,
        mode: pb::AuditMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy || self.is_archived() || self.is_switching_view() {
            return;
        }
        if let Some(other) = self.active_other_revision_audit() {
            let revision = self
                .detail
                .as_ref()
                .map_or(self.viewed_revision, |d| d.revision.revision);
            let status_label = super::badges::audit_status_label(other.status);
            let weak: WeakEntity<Self> = cx.entity().downgrade();
            window.open_alert_dialog(cx, move |alert: AlertDialog, _, _| {
                let weak = weak.clone();
                alert
                    .confirm()
                    .title("Cancel active audit and start a new one?")
                    .description(format!(
                        "Revision r{} has an active audit ({status_label}). Starting a new audit on r{revision} cancels that active audit and any approved fix workflow.",
                        other.revision,
                    ))
                    .ok_text("Cancel active and start")
                    .ok_variant(ButtonVariant::Danger)
                    .cancel_text("Keep active audit")
                    .on_ok(move |_, window, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            this.start_audit_confirmed(mode, window, cx);
                        });
                        true
                    })
            });
            return;
        }
        self.start_audit_confirmed(mode, window, cx);
    }

    fn start_audit_confirmed(
        &mut self,
        mode: pb::AuditMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy || self.is_archived() || self.is_switching_view() {
            return;
        }
        let revision = self
            .detail
            .as_ref()
            .map_or(self.viewed_revision, |d| d.revision.revision);
        let base_revision = if mode == pb::AuditMode::Delta {
            revision.saturating_sub(1).max(1)
        } else {
            0
        };
        let call = cx
            .global::<GrpcClient>()
            .start_review_audit(StartReviewAuditParams {
                review_id: self.review_id.clone(),
                revision,
                mode,
                base_revision,
                reviewers: Vec::new(),
            });
        self.run_action(
            call,
            "Failed to start audit",
            window,
            cx,
            |this, audit_detail, window, cx| {
                this.apply_audit_detail(audit_detail, cx);
                this.reload(window, cx);
            },
        );
    }

    pub fn cancel_audit(&mut self, audit_id: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.is_archived() {
            return;
        }
        let call = cx.global::<GrpcClient>().cancel_review_audit(
            self.review_id.clone(),
            audit_id,
            "Cancelled from desktop client".to_string(),
        );
        self.run_action(
            call,
            "Failed to cancel audit",
            window,
            cx,
            |this, audit_detail, window, cx| {
                this.apply_audit_detail(audit_detail, cx);
                this.reload(window, cx);
            },
        );
    }

    pub fn retry_audit_run(
        &mut self,
        audit_id: String,
        node_key: String,
        reviewer: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy || self.is_archived() {
            return;
        }
        let call = cx.global::<GrpcClient>().retry_review_audit_run(
            self.review_id.clone(),
            audit_id,
            node_key,
            reviewer,
        );
        self.run_action(
            call,
            "Retry failed",
            window,
            cx,
            |this, audit_detail, window, cx| {
                this.apply_audit_detail(audit_detail, cx);
                this.reload(window, cx);
            },
        );
    }

    pub fn update_status(
        &mut self,
        status: pb::ReviewStatus,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        let expected_rev = self
            .detail
            .as_ref()
            .map_or(0, |d| d.review.current_revision);
        let call = cx.global::<GrpcClient>().update_review_status(
            self.review_id.clone(),
            status,
            expected_rev,
        );
        self.run_action(
            call,
            "Failed to update review status",
            window,
            cx,
            |this, _, window, cx| {
                this.reload(window, cx);
            },
        );
    }

    pub fn sync_branch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.is_archived() {
            return;
        }
        let call = cx
            .global::<GrpcClient>()
            .sync_review_branch(self.review_id.clone());
        self.run_action(
            call,
            "Branch sync failed",
            window,
            cx,
            |this, res, window, cx| {
                let msg = if !res.message.trim().is_empty() {
                    res.message
                } else if res.up_to_date {
                    "Branch already up to date.".to_string()
                } else {
                    format!("Synced revision r{}.", res.revision)
                };
                push_toast(window, NotificationType::Success, msg, cx);
                this.reload(window, cx);
            },
        );
    }

    pub fn delete_review_confirmed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let review_id = self.review_id.clone();
        let call = cx.global::<GrpcClient>().delete_review(review_id.clone());
        self.run_action(call, "Delete failed", window, cx, move |this, _, _, cx| {
            this.watch_subscription = None;
            this.watch_pump_task = None;
            cx.emit(ReviewDetailEvent::ReviewDeleted { id: review_id });
        });
    }

    fn start_watch_events(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.watch_pump_task = None;
        self.watch_subscription = None;
        self.stream_had_initial_state = false;
        self.watch_stream_state = WatchStreamState::Connecting;
        if !self.connected {
            return;
        }
        let sub = cx
            .global::<GrpcClient>()
            .watch_review_events(self.review_id.clone());
        let rx = sub.receiver.clone();
        self.watch_subscription = Some(sub);
        self.watch_pump_task = Some(cx.spawn_in(window, async move |view, cx| {
            while let Ok(ev) = rx.recv().await {
                let res = view.update_in(cx, |this, window, cx| {
                    this.handle_watch_stream_event(ev, window, cx);
                });
                if res.is_err() {
                    break;
                }
            }
        }));
    }

    pub fn reconnect_watch_stream(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.connected {
            return;
        }
        self.stream_interrupted = true;
        self.start_watch_events(window, cx);
        cx.notify();
    }

    pub(super) fn handle_watch_stream_event(
        &mut self,
        stream_event: StreamEvent<ReviewStreamItem>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match stream_event {
            StreamEvent::Connected => {
                self.watch_stream_state = WatchStreamState::Connected;
                cx.notify();
            }
            StreamEvent::Reconnecting { error, .. } => {
                self.stream_interrupted = true;
                self.watch_stream_state = WatchStreamState::Reconnecting(error);
                cx.notify();
            }
            StreamEvent::Item(ReviewStreamItem::InitialState(init)) => {
                let is_reconnect = self.stream_had_initial_state || self.stream_interrupted;
                self.stream_had_initial_state = true;
                self.stream_interrupted = false;
                self.watch_stream_state = WatchStreamState::Connected;
                let was_online = self.is_agent_online();
                if init.agent_status != pb::AgentPresenceStatus::Unspecified {
                    self.agent_status = init.agent_status;
                }
                self.watchers = init.watchers;
                self.replying_comment_id = init.replying_comment_id;
                let next_online = self.is_agent_online();
                let mut needs_refresh = is_reconnect
                    || (self.detail.is_none() && self.error.is_some() && !self.loading);
                if let Some(detail) = &mut self.detail {
                    if init.agent_status != pb::AgentPresenceStatus::Unspecified {
                        detail.agent_online = next_online;
                    }
                    if next_online != was_online
                        || (init.review_status != pb::ReviewStatus::Unspecified
                            && detail.review.status != init.review_status)
                        || (init.current_revision > 0
                            && detail.review.current_revision != init.current_revision)
                    {
                        needs_refresh = true;
                    }
                }
                if needs_refresh {
                    self.schedule_debounced_refresh(window, cx);
                } else {
                    cx.notify();
                }
            }
            StreamEvent::Item(ReviewStreamItem::Event(ev)) => {
                self.handle_review_stream_event(&ev, window, cx);
            }
            StreamEvent::Failed(err) => {
                tracing::warn!("watch review events stopped: {err}");
                self.stream_interrupted = true;
                self.agent_status = pb::AgentPresenceStatus::Unspecified;
                self.replying_comment_id = 0;
                self.watchers = 0;
                self.watch_stream_state = WatchStreamState::Failed(err.to_string());
                cx.notify();
            }
        }
    }

    pub(super) fn is_agent_online(&self) -> bool {
        if self.agent_status != pb::AgentPresenceStatus::Unspecified {
            matches!(
                self.agent_status,
                pb::AgentPresenceStatus::Listening | pb::AgentPresenceStatus::Replying
            )
        } else {
            self.detail.as_ref().is_some_and(|d| d.agent_online)
        }
    }

    fn handle_review_stream_event(
        &mut self,
        ev: &ReviewStreamEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match ev.event.as_str() {
            "presence" => {
                let was_online = self.is_agent_online();
                self.agent_status = ev.agent_status;
                self.watchers = ev.watchers;
                self.replying_comment_id = ev.replying_comment_id;
                let next_online = self.is_agent_online();
                if let Some(detail) = &mut self.detail {
                    detail.agent_online = next_online;
                }
                if next_online != was_online {
                    self.schedule_debounced_refresh(window, cx);
                } else {
                    cx.notify();
                }
            }
            "file.viewed" => {
                if let Some(viewed) = ev.viewed
                    && !self.apply_file_viewed(ev.file_id, viewed, cx)
                    && !self.loading
                {
                    self.schedule_debounced_refresh(window, cx);
                }
            }
            "comment.created" | "comment.replied" | "comment.status" => {
                if ev.event == "comment.replied"
                    && let Some(comment) = &ev.comment
                    && comment.author == pb::CommentAuthor::Agent
                {
                    let title = self
                        .detail
                        .as_ref()
                        .map_or_else(|| "Agent replied".to_string(), |d| d.review.title.clone());
                    cx.show_system_notification(SystemNotification {
                        tag: review_notification_tag(&self.review_id, "comment").into(),
                        title: SharedString::from(format!("Agent replied on {title}")),
                        body: SharedString::from(
                            comment.body.chars().take(140).collect::<String>(),
                        ),
                        actions: Vec::new(),
                    });
                }
                let parent_status = (ev.event == "comment.replied")
                    .then(|| Self::parse_comment_status_name(&ev.status))
                    .flatten();
                if let Some(comment) = ev.comment.clone()
                    && self.apply_comment_delta(comment, parent_status, cx)
                {
                    if ev
                        .review_summary
                        .clone()
                        .is_some_and(|summary| !self.apply_review_summary_delta(summary, cx))
                    {
                        self.schedule_debounced_refresh(window, cx);
                    }
                } else {
                    self.schedule_debounced_refresh(window, cx);
                }
            }
            "audit.updated" | "findings.fix_approved" | "agent_review.ready_for_triage" => {
                if ev.event == "audit.updated" && ev.revision > 0 {
                    let parsed = parse_audit_status_name(&ev.audit_status);
                    if matches!(
                        parsed,
                        pb::AuditStatus::AwaitingHuman
                            | pb::AuditStatus::Failed
                            | pb::AuditStatus::Completed
                    ) {
                        let key = AuditNotificationKey {
                            audit_id: ev.audit_id.clone(),
                            status: parsed,
                        };
                        if self.last_notified_audit_state.as_ref() != Some(&key) {
                            self.last_notified_audit_state = Some(key);
                            let review_title = self
                                .detail
                                .as_ref()
                                .map_or_else(|| self.review_id.clone(), |d| d.review.title.clone());
                            cx.show_system_notification(SystemNotification {
                                tag: review_notification_tag(&self.review_id, "audit").into(),
                                title: SharedString::from(format!("Audit {}", ev.audit_status)),
                                body: SharedString::from(format!(
                                    "{review_title} (r{}) reached status {}.",
                                    ev.revision, ev.audit_status
                                )),
                                actions: Vec::new(),
                            });
                        }
                    }
                }
                if let Some(audit_detail) = ev.audit_detail.clone()
                    && !audit_detail.audit.id.is_empty()
                    && self.apply_audit_detail(audit_detail, cx)
                {
                    if ev
                        .review_summary
                        .clone()
                        .is_some_and(|summary| !self.apply_review_summary_delta(summary, cx))
                    {
                        self.schedule_debounced_refresh(window, cx);
                    }
                    if self.findings_only && self.compare_revision == 0 {
                        self.sync_tree_and_diff(window, cx);
                    } else {
                        cx.notify();
                    }
                } else {
                    self.schedule_debounced_refresh(window, cx);
                }
            }
            "review.status" => {
                if !ev
                    .review_summary
                    .clone()
                    .is_some_and(|summary| self.apply_review_summary_delta(summary, cx))
                {
                    self.schedule_debounced_refresh(window, cx);
                }
            }
            "revision.created" => {
                self.schedule_debounced_refresh(window, cx);
            }
            "revision.ready" => {
                let current_rev = self
                    .detail
                    .as_ref()
                    .map_or(self.viewed_revision, |d| d.revision.revision);
                let title = self
                    .detail
                    .as_ref()
                    .map_or_else(|| self.review_id.clone(), |d| d.review.title.clone());
                cx.show_system_notification(SystemNotification {
                    tag: review_notification_tag(&self.review_id, "revision").into(),
                    title: SharedString::from(format!("Revision r{} ready", ev.revision)),
                    body: SharedString::from(format!("{title} pushed r{}.", ev.revision)),
                    actions: Vec::new(),
                });
                if ev.revision > current_rev {
                    if self
                        .pending_revision_notice
                        .as_ref()
                        .is_none_or(|n| ev.revision > n.revision)
                    {
                        let message = if self.has_unsent_drafts(cx) {
                            format!(
                                "Revision r{} is ready. Open or compare when finished drafting.",
                                ev.revision
                            )
                        } else {
                            format!("New revision r{} is ready.", ev.revision)
                        };
                        self.pending_revision_notice = Some(RevisionNotice {
                            revision: ev.revision,
                            message,
                        });
                    }
                    if !self.has_unsent_drafts(cx) {
                        self.schedule_debounced_refresh(window, cx);
                    } else {
                        cx.notify();
                    }
                } else {
                    self.schedule_debounced_refresh(window, cx);
                }
            }
            "review.deleted" => {
                self.watch_subscription = None;
                self.watch_pump_task = None;
                cx.emit(ReviewDetailEvent::ReviewDeleted {
                    id: self.review_id.clone(),
                });
            }
            _ => {}
        }
    }

    fn schedule_debounced_refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.debounced_refresh_task = Some(cx.spawn_in(window, async move |view, cx| {
            cx.background_executor().timer(WATCH_REFRESH_DEBOUNCE).await;
            let _ = view.update_in(cx, |this, window, cx| {
                this.debounced_refresh_task = None;
                this.reload(window, cx);
            });
        }));
    }

    pub fn focus_file_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel_in_flight_view_switch(cx);
        self.set_tab(ReviewTab::Changes, window, cx);
        if !self.files_pane_open {
            self.files_pane_open = true;
        }
        self.file_filter_input.update(cx, |input, cx| {
            input.focus(window, cx);
        });
        cx.notify();
    }

    fn handle_tab_arrows(
        &mut self,
        ev: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if ev.keystroke.modifiers != gpui::Modifiers::default() {
            return;
        }
        let next = match ev.keystroke.key.as_str() {
            "left" => ReviewTab::from_index(
                (self.active_tab.index() + ReviewTab::COUNT - 1) % ReviewTab::COUNT,
            ),
            "right" => ReviewTab::from_index((self.active_tab.index() + 1) % ReviewTab::COUNT),
            _ => return,
        };
        self.set_tab(next, window, cx);
    }
}

impl Render for ReviewDetailView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = ThemePalette::for_mode(cx.theme().mode);
        let view = cx.entity();

        let body = if !self.connected && self.detail.is_none() {
            div()
                .w_full()
                .min_w_0()
                .p(px(Metrics::PAGE_EDGE))
                .child(surface_card(palette).child(empty_state(
                    IconName::WifiOff,
                    "Not connected",
                    "Connect to a server in Settings to inspect this review.",
                    None,
                    palette,
                )))
                .into_any_element()
        } else if let Some(err) = &self.error
            && self.detail.is_none()
        {
            div()
                .w_full()
                .min_w_0()
                .p(px(Metrics::PAGE_EDGE))
                .child(error_panel(
                    "detail-error",
                    err.clone(),
                    palette,
                    Some(Box::new(move |window, cx| {
                        view.update(cx, |this, cx| this.retry_load(window, cx));
                    })),
                ))
                .into_any_element()
        } else if let Some(detail) = &self.detail {
            let header = self.render_header_area(detail, palette, cx);
            let err_banner = self.error.clone().map(|err| {
                let view_retry = view.clone();
                let view_dismiss = view;
                h_flex()
                    .flex_shrink_0()
                    .w_full()
                    .min_w_0()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .px(px(16.))
                    .py(px(8.))
                    .bg(palette.danger_bg)
                    .border_b_1()
                    .border_color(palette.danger_border)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(Metrics::TYPE_DESC))
                            .text_color(palette.danger)
                            .child(err),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .items_center()
                            .gap(px(6.))
                            .child(action_button(
                                ActionButtonSpec {
                                    id: "detail-postload-retry".into(),
                                    label: Some("Retry".into()),
                                    icon: Some(IconName::RotateCcw),
                                    variant: ActionVariant::Secondary,
                                    size: ActionSize::Row,
                                    disabled: false,
                                    tooltip: None,
                                    palette,
                                },
                                move |window, cx| {
                                    view_retry.update(cx, |this, cx| this.retry_load(window, cx));
                                },
                            ))
                            .child(action_button(
                                ActionButtonSpec {
                                    id: "detail-postload-dismiss".into(),
                                    label: Some("Dismiss".into()),
                                    icon: Some(IconName::X),
                                    variant: ActionVariant::Ghost,
                                    size: ActionSize::Row,
                                    disabled: false,
                                    tooltip: None,
                                    palette,
                                },
                                move |_, cx| {
                                    view_dismiss.update(cx, |this, cx| {
                                        this.dismiss_load_error(cx);
                                    });
                                },
                            )),
                    )
            });
            let tab_body = match self.active_tab {
                ReviewTab::Changes => self.render_changes_tab(detail, palette, window, cx),
                ReviewTab::Findings => self.render_findings_tab(detail, palette, window, cx),
                ReviewTab::Graph => self.render_graph_tab(detail, palette, window, cx),
                ReviewTab::Overview => self.render_overview_tab(detail, palette, window, cx),
                ReviewTab::Discussion => self.render_discussion_tab(detail, palette, window, cx),
            };
            v_flex()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .size_full()
                .overflow_hidden()
                .child(header)
                .when_some(err_banner, |el, banner| el.child(banner))
                .child(tab_body)
                .into_any_element()
        } else {
            div()
                .w_full()
                .min_w_0()
                .p(px(Metrics::PAGE_EDGE))
                .child(surface_card(palette).child(empty_state(
                    IconName::GitPullRequest,
                    "Loading review",
                    format!("Loading review {}...", self.review_id),
                    None,
                    palette,
                )))
                .into_any_element()
        };

        div()
            .id("review-detail-workbench")
            .key_context(REVIEW_DETAIL_CONTEXT)
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &FocusFileFilter, window, cx| {
                this.focus_file_filter(window, cx);
            }))
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                if this.focus_handle.is_focused(window) {
                    this.handle_tab_arrows(ev, window, cx);
                }
            }))
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .child(body)
    }
}

fn audit_contains_node_filter(audit: &ReviewAuditDetail, filter_key: &str) -> bool {
    audit
        .runs
        .iter()
        .any(|run| run.effective_node_key() == filter_key)
        || audit
            .findings
            .iter()
            .any(|finding| finding.matches_node_filter(filter_key))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::{ReviewAuditRun, ReviewFinding};

    #[test]
    fn audit_contains_node_filter_table() {
        struct Case {
            name: &'static str,
            runs: Vec<ReviewAuditRun>,
            findings: Vec<ReviewFinding>,
            filter_key: &'static str,
            expected: bool,
        }

        let cases = [
            Case {
                name: "matches run key with zero findings",
                runs: vec![ReviewAuditRun {
                    node_key: "agy:infra-ops".to_string(),
                    reviewer: "agy".to_string(),
                    ..Default::default()
                }],
                findings: Vec::new(),
                filter_key: "agy:infra-ops",
                expected: true,
            },
            Case {
                name: "matches finding found_by_nodes even when run list omits node",
                runs: Vec::new(),
                findings: vec![ReviewFinding {
                    node_key: "codex:full".to_string(),
                    found_by_nodes: vec!["agy:correctness-security".to_string()],
                    ..Default::default()
                }],
                filter_key: "agy:correctness-security",
                expected: true,
            },
            Case {
                name: "returns false when absent from both runs and findings",
                runs: vec![ReviewAuditRun {
                    node_key: "agy:general".to_string(),
                    reviewer: "agy".to_string(),
                    ..Default::default()
                }],
                findings: vec![ReviewFinding {
                    node_key: "codex:full".to_string(),
                    ..Default::default()
                }],
                filter_key: "agy:infra-ops",
                expected: false,
            },
        ];

        for case in cases {
            let audit = ReviewAuditDetail {
                runs: case.runs,
                findings: case.findings,
                ..Default::default()
            };
            assert_eq!(
                audit_contains_node_filter(&audit, case.filter_key),
                case.expected,
                "{}",
                case.name
            );
        }
    }
}
