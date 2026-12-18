use std::collections::{HashMap, HashSet};
use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, Render, ScrollHandle,
    ScrollStrategy, SharedString, Styled as _, Subscription, SystemNotification, Task, WeakEntity,
    Window, div, px,
};
use gpui_component::WindowExt as _;
use gpui_component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_component::dialog::AlertDialog;
use gpui_component::diff::{DiffLinePosition, DiffLineRange, DiffMode, DiffSide, DiffState};
use gpui_component::input::{InputEvent, InputState, TextareaState};
use gpui_component::notification::NotificationType;
use gpui_component::resizable::ResizableState;
use gpui_component::tree::TreeState;
use gpui_component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};

use crate::api::{
    CompareReviewFileParams, CreateReviewCommentParams, GetReviewParams, GrpcClient,
    ReviewAuditDetail, ReviewDetail, ReviewEventSubscription, ReviewFileMeta, ReviewStreamEvent,
    ReviewStreamItem, RpcCall, StartReviewAuditParams, StreamEvent, SubmitFixPlanParams,
    is_actionable_finding, is_terminal_audit_status,
};
use crate::pb;
use crate::state::{AppRoute, CachedFileEntry, ReviewFileCache, ReviewFileCacheKey};
use crate::theme::GruvboxPalette;
use crate::ui::actions::{FocusFileFilter, REVIEW_DETAIL_CONTEXT};
use crate::ui::diff_builder::{build_diff_file_from_compare, build_diff_file_from_review};
use crate::ui::mermaid::MermaidMarkdownPlugin;
use crate::ui::push_toast;

use super::badges::{review_notification_tag, should_default_focused_mode};
use super::changes::build_file_tree_items;

const WATCH_REFRESH_DEBOUNCE: Duration = Duration::from_millis(150);
const MAX_CONCURRENT_FILE_FETCHES: usize = 8;
pub(super) const MAX_STREAM_MODE_FILES: usize = 256;

/// Tabs available inside `ReviewDetailView`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ReviewTab {
    #[default]
    Changes,
    Findings,
    Overview,
    Discussion,
}

impl ReviewTab {
    pub(super) fn index(self) -> usize {
        match self {
            Self::Changes => 0,
            Self::Findings => 1,
            Self::Overview => 2,
            Self::Discussion => 3,
        }
    }

    pub(super) fn from_index(idx: usize) -> Self {
        match idx {
            1 => Self::Findings,
            2 => Self::Overview,
            3 => Self::Discussion,
            _ => Self::Changes,
        }
    }
}

/// Events emitted from `ReviewDetailView` up to `AppShell`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReviewDetailEvent {
    Navigate(AppRoute),
    ReviewDeleted { id: String },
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

#[derive(Debug, Clone, Copy)]
struct LoadTarget {
    revision: i32,
    compare_revision: i32,
    reset_view_state: bool,
}

#[derive(Debug, Clone)]
struct PendingJump {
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
    pub(crate) viewed_revision: i32,
    pub(crate) compare_revision: i32,
    pub(crate) active_tab: ReviewTab,
    pub(crate) detail: Option<ReviewDetail>,
    pub(crate) loading: bool,
    pub(crate) busy: bool,
    pub(crate) error: Option<String>,
    pub(crate) load_generation: u64,
    connected: bool,
    pub(crate) file_cache: ReviewFileCache,
    pub(super) file_load_tasks: HashMap<ReviewFileCacheKey, Task<()>>,
    pub(super) file_errors: HashMap<ReviewFileCacheKey, String>,
    pub(super) stream_truncated_count: usize,
    pub(super) mermaid_plugin: MermaidMarkdownPlugin,
    pub(crate) diff_state: Entity<DiffState>,
    pub(crate) tree_state: Entity<TreeState>,
    pub(super) resizable_state: Entity<ResizableState>,
    pub(crate) file_filter_input: Entity<InputState>,
    pub(crate) files_pane_open: bool,
    pub(crate) focused_mode: bool,
    focused_mode_initialized: bool,
    pub(crate) findings_only: bool,
    pub(crate) diff_mode: DiffMode,
    pub(crate) show_full_context: bool,
    pub(crate) selected_file_path: Option<String>,
    pending_scroll_line: Option<DiffLinePosition>,
    pending_jump: Option<PendingJump>,
    pending_load_target: Option<LoadTarget>,
    pub(crate) show_diagram_code: bool,
    pub(super) overview_branch_summary_expanded: bool,
    pub(super) overview_scroll_handle: ScrollHandle,
    pub(super) expanded_code_refs: HashSet<String>,
    pub(super) dismissed_expanded: bool,
    last_tree_paths: Vec<String>,
    last_revealed_file_path: Option<String>,
    stream_had_initial_state: bool,
    pub(super) watch_stream_state: WatchStreamState,
    watch_subscription: Option<ReviewEventSubscription>,
    watch_pump_task: Option<Task<()>>,
    debounced_refresh_task: Option<Task<()>>,
    load_task: Option<Task<()>>,
    pub(super) action_task: Option<Task<()>>,
    pub(crate) agent_status: pb::AgentPresenceStatus,
    pub(crate) watchers: i32,
    pub(crate) replying_comment_id: i64,
    pub(super) pending_revision_notice: Option<RevisionNotice>,
    pub(super) learn_pr_draft: String,
    last_notified_audit_state: Option<AuditNotificationKey>,
    pub(crate) general_composer: Entity<TextareaState>,
    pub(super) inline_composer: Option<InlineComposerState>,
    pub(super) reply_composers: HashMap<i64, ThreadComposerEntry>,
    pub(super) ask_composers: HashMap<i64, ThreadComposerEntry>,
    pub(crate) focus_handle: FocusHandle,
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
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let diff_state = cx.new(|cx| DiffState::new(Vec::new(), cx));
        let tree_state = cx.new(|cx| TreeState::new(cx));
        let resizable_state = cx.new(|_| ResizableState::default());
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
            resizable_state,
            file_filter_input,
            files_pane_open: true,
            focused_mode: false,
            focused_mode_initialized: false,
            findings_only: false,
            diff_mode: DiffMode::Unified,
            show_full_context: false,
            selected_file_path: None,
            pending_scroll_line: None,
            pending_jump: None,
            pending_load_target: None,
            show_diagram_code: false,
            overview_branch_summary_expanded: false,
            overview_scroll_handle: ScrollHandle::new(),
            expanded_code_refs: HashSet::new(),
            dismissed_expanded: false,
            last_tree_paths: Vec::new(),
            last_revealed_file_path: None,
            stream_had_initial_state: false,
            watch_stream_state: WatchStreamState::Connecting,
            watch_subscription: None,
            watch_pump_task: None,
            debounced_refresh_task: None,
            load_task: None,
            action_task: None,
            agent_status: pb::AgentPresenceStatus::Unspecified,
            watchers: 0,
            replying_comment_id: 0,
            pending_revision_notice: None,
            learn_pr_draft: String::new(),
            last_notified_audit_state: None,
            general_composer,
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

    /// Returns the loaded review detail snapshot, if any.
    pub fn detail(&self) -> Option<&ReviewDetail> {
        self.detail.as_ref()
    }

    /// Returns true while a metadata reload is in flight.
    pub fn loading(&self) -> bool {
        self.loading
    }

    /// Returns true while a mutation RPC is in flight.
    pub fn busy(&self) -> bool {
        self.busy
    }

    /// Returns the most recent load error message, if any.
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Returns the active workbench tab.
    pub fn active_tab(&self) -> ReviewTab {
        self.active_tab
    }

    /// Returns true when single-file Focused mode is active.
    pub fn focused_mode(&self) -> bool {
        self.focused_mode
    }

    /// Returns the active diff layout mode.
    pub fn diff_mode(&self) -> DiffMode {
        self.diff_mode
    }

    /// Returns true when full file context lines are visible.
    pub fn show_full_context(&self) -> bool {
        self.show_full_context
    }

    /// Returns true when the tree filters to files with actionable findings.
    pub fn findings_only(&self) -> bool {
        self.findings_only
    }

    /// Returns the base revision number in compare mode, or `0` in base-diff mode.
    pub fn compare_revision(&self) -> i32 {
        self.compare_revision
    }

    /// Returns the currently viewed revision number.
    pub fn viewed_revision(&self) -> i32 {
        self.viewed_revision
    }

    /// Returns the currently selected file path in the tree.
    pub fn selected_file_path(&self) -> Option<&str> {
        self.selected_file_path.as_deref()
    }

    /// Returns the revision number advertised in the non-destructive revision banner.
    pub fn pending_revision_notice_revision(&self) -> Option<i32> {
        self.pending_revision_notice.as_ref().map(|n| n.revision)
    }

    /// Returns the live agent presence status.
    pub fn agent_status(&self) -> pb::AgentPresenceStatus {
        self.agent_status
    }

    /// Returns the live watcher count.
    pub fn watchers(&self) -> i32 {
        self.watchers
    }

    /// Returns the number of per-file diff loads currently in an error state.
    pub fn file_error_count(&self) -> usize {
        self.file_errors.len()
    }

    /// Clears failed per-file diff errors and retries loading visible files.
    pub fn retry_failed_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.file_errors.clear();
        self.sync_tree_and_diff(window, cx);
    }

    /// Returns the diff state entity.
    pub fn diff_state(&self) -> &Entity<DiffState> {
        &self.diff_state
    }

    /// Returns the Discussion tab general comment textarea entity.
    pub fn general_composer(&self) -> &Entity<TextareaState> {
        &self.general_composer
    }

    /// Returns the reply textarea entity for root comment `root_id`, if created.
    pub fn reply_composer(&self, root_id: i64) -> Option<&Entity<TextareaState>> {
        self.reply_composers.get(&root_id).map(|e| &e.input)
    }

    /// Returns the reviewer-question textarea entity for `finding_id`, if created.
    pub fn ask_composer(&self, finding_id: i64) -> Option<&Entity<TextareaState>> {
        self.ask_composers.get(&finding_id).map(|e| &e.input)
    }

    /// Returns the active inline diff comment textarea entity, if open.
    pub fn inline_composer_input(&self) -> Option<&Entity<TextareaState>> {
        self.inline_composer.as_ref().map(|c| &c.input)
    }

    /// Resets connection-bound streams and reloads when connection settings change.
    pub fn reset_for_connection(
        &mut self,
        connected: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.load_generation = self.load_generation.wrapping_add(1);
        self.connected = connected;
        self.watch_subscription = None;
        self.watch_pump_task = None;
        self.debounced_refresh_task = None;
        self.load_task = None;
        self.action_task = None;
        self.file_load_tasks.clear();
        self.file_errors.clear();
        self.stream_truncated_count = 0;
        self.file_cache.clear_review(&self.review_id);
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
        self.last_revealed_file_path = None;
        self.expanded_code_refs.clear();
        self.stream_had_initial_state = false;
        self.watch_stream_state = WatchStreamState::Connecting;
        self.pending_scroll_line = None;
        self.pending_jump = None;
        self.pending_load_target = None;
        self.diff_state.update(cx, |state, cx| {
            state.set_files(Vec::new(), cx);
        });
        self.tree_state.update(cx, |state, cx| {
            state.set_items(Vec::new(), cx);
        });
        if connected {
            self.start_watch_events(window, cx);
            self.reload(window, cx);
        } else {
            cx.notify();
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

    /// Returns true if any active composer currently holds unsaved non-whitespace text.
    pub fn has_unsent_drafts(&self, cx: &App) -> bool {
        if !self.general_composer.read(cx).value().trim().is_empty() {
            return true;
        }
        if self
            .inline_composer
            .as_ref()
            .is_some_and(|c| !c.input.read(cx).value().trim().is_empty())
        {
            return true;
        }
        if self
            .reply_composers
            .values()
            .any(|entry| entry.open && !entry.input.read(cx).value().trim().is_empty())
        {
            return true;
        }
        let can_ask_current_audit = !self.is_archived()
            && self
                .detail
                .as_ref()
                .and_then(|d| self.revision_audit(d))
                .is_some_and(|a| !is_terminal_audit_status(a.audit.status));
        can_ask_current_audit
            && self
                .ask_composers
                .values()
                .any(|entry| entry.open && !entry.input.read(cx).value().trim().is_empty())
    }

    /// Reloads review metadata without clearing unsent draft composers.
    pub fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let target = self.pending_load_target.unwrap_or(LoadTarget {
            revision: self.viewed_revision,
            compare_revision: self.compare_revision,
            reset_view_state: false,
        });
        self.load_review(
            target.revision,
            target.compare_revision,
            target.reset_view_state,
            window,
            cx,
        );
    }

    fn load_review(
        &mut self,
        target_revision: i32,
        target_compare: i32,
        reset_view_state: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.debounced_refresh_task = None;
        self.load_generation = self.load_generation.wrapping_add(1);
        let generation = self.load_generation;
        if !self.connected {
            self.pending_load_target = None;
            self.pending_jump = None;
            self.loading = false;
            self.load_task = None;
            cx.notify();
            return;
        }
        self.pending_load_target = Some(LoadTarget {
            revision: target_revision,
            compare_revision: target_compare,
            reset_view_state,
        });
        let params =
            GetReviewParams::metadata(self.review_id.clone(), target_revision, target_compare);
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
                this.pending_load_target = None;
                this.loading = false;
                this.load_task = None;
                match outcome {
                    Ok(detail) => {
                        this.apply_loaded_detail(
                            detail,
                            target_compare,
                            reset_view_state,
                            window,
                            cx,
                        );
                    }
                    Err(err) => {
                        this.pending_jump = None;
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

    fn apply_loaded_detail(
        &mut self,
        detail: ReviewDetail,
        target_compare: i32,
        reset_view_state: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let switching = reset_view_state
            || (self.viewed_revision > 0 && self.viewed_revision != detail.revision.revision)
            || self.compare_revision != target_compare;
        self.viewed_revision = detail.revision.revision;
        self.compare_revision = target_compare;
        if switching {
            self.file_load_tasks.clear();
            self.file_errors.clear();
            self.pending_scroll_line = None;
            self.inline_composer = None;
            if reset_view_state {
                self.focused_mode_initialized = false;
            }
            self.last_revealed_file_path = None;
            self.expanded_code_refs.clear();
        }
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
        self.detail = Some(detail);
        self.error = None;
        if let Some(jump) = self.pending_jump.take() {
            if !self.apply_local_jump(&jump.file_path, jump.side, jump.line, window, cx) {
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

    pub(super) fn sync_tree_and_diff(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(detail) = self.detail.clone() else {
            return;
        };
        let filtered = self.filtered_files(&detail, cx);
        if let Some(selected) = &self.selected_file_path {
            if !filtered.iter().any(|f| &f.path == selected) {
                self.selected_file_path = filtered.first().map(|f| f.path.clone());
            }
        } else {
            self.selected_file_path = filtered.first().map(|f| f.path.clone());
        }

        let next_paths: Vec<String> = filtered.iter().map(|f| f.path.clone()).collect();
        let tree_changed = next_paths != self.last_tree_paths;
        let tree_items = tree_changed.then(|| build_file_tree_items(&filtered));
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
        self.tree_state.update(cx, |tree, cx| {
            if let Some(items) = tree_items {
                tree.set_items(items, cx);
            }
            if let Some(ref id) = selected_tree_id
                && let Some(ix) = tree.index_of(id)
            {
                tree.set_selected_index(Some(ix), cx);
                if tree_changed || selection_changed {
                    tree.reveal_item(id, ScrollStrategy::Center, cx);
                }
            }
        });

        let active_metas: Vec<ReviewFileMeta> = if self.focused_mode {
            self.file_cache.restore_default_capacity();
            self.stream_truncated_count = 0;
            self.selected_file_path
                .as_deref()
                .and_then(|sel| filtered.iter().find(|f| f.path == sel))
                .map(|m| vec![(*m).clone()])
                .unwrap_or_default()
        } else {
            self.stream_truncated_count = filtered.len().saturating_sub(MAX_STREAM_MODE_FILES);
            let metas: Vec<ReviewFileMeta> = filtered
                .iter()
                .take(MAX_STREAM_MODE_FILES)
                .map(|m| (*m).clone())
                .collect();
            let non_omitted_count = metas.iter().filter(|m| m.omitted_reason.is_empty()).count();
            self.file_cache.ensure_min_capacity(non_omitted_count);
            metas
        };

        let mut diff_files = Vec::new();
        let mut to_fetch = Vec::new();
        for meta in &active_metas {
            if !meta.omitted_reason.is_empty() {
                continue;
            }
            let key = self.cache_key_for_meta(&detail, meta);
            if let Some(entry) = self.file_cache.get(&key) {
                if let Some(df) = &entry.diff {
                    diff_files.push(df.clone());
                }
            } else if !self.file_load_tasks.contains_key(&key)
                && !self.file_errors.contains_key(&key)
            {
                to_fetch.push(meta.clone());
            }
        }

        let context_lines = if self.show_full_context {
            None
        } else {
            Some(3)
        };
        let mut scrolled = false;
        self.diff_state.update(cx, |state, cx| {
            state.set_files(diff_files, cx);
            state.set_context_lines(context_lines, cx);
            if let Some(pos) = self.pending_scroll_line.as_ref()
                && state.has_line(pos)
            {
                state.scroll_to_line(pos.clone(), cx);
                scrolled = true;
            }
        });
        if scrolled {
            self.pending_scroll_line = None;
        }

        let available_slots =
            MAX_CONCURRENT_FILE_FETCHES.saturating_sub(self.file_load_tasks.len());
        for meta in to_fetch.into_iter().take(available_slots) {
            self.spawn_file_fetch(&detail, meta, window, cx);
        }
        cx.notify();
    }

    fn spawn_file_fetch(
        &mut self,
        detail: &ReviewDetail,
        meta: ReviewFileMeta,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.connected {
            return;
        }
        let key = self.cache_key_for_meta(detail, &meta);
        if self.file_load_tasks.contains_key(&key) {
            return;
        }
        let compare_revision = self.compare_revision;
        let head_revision = detail.revision.revision;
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
                    diff: build_diff_file_from_compare(&cmp),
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
                    diff: build_diff_file_from_review(&file),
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
        let targeted_pending = finished_path.as_deref().is_some_and(|p| {
            self.pending_scroll_line
                .as_ref()
                .is_some_and(|pos| pos.path().as_ref() == p)
        });
        match outcome {
            Ok(entry) => {
                self.file_errors.remove(&key);
                self.file_cache.insert(key, entry);
                self.sync_tree_and_diff(window, cx);
                if targeted_pending
                    && self
                        .pending_scroll_line
                        .as_ref()
                        .is_some_and(|pos| Some(pos.path().as_ref()) == finished_path.as_deref())
                {
                    self.pending_scroll_line = None;
                }
            }
            Err(err) => {
                if targeted_pending {
                    self.pending_scroll_line = None;
                }
                self.file_errors.insert(key, err.to_string());
                self.sync_tree_and_diff(window, cx);
            }
        }
    }

    pub(super) fn retry_file_load(
        &mut self,
        meta: &ReviewFileMeta,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(detail) = self.detail.clone() else {
            return;
        };
        let key = self.cache_key_for_meta(&detail, meta);
        self.file_errors.remove(&key);
        self.sync_tree_and_diff(window, cx);
    }

    pub fn select_file_by_path(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.pending_scroll_line = None;
        self.selected_file_path = Some(path.to_string());
        if self.focused_mode {
            self.sync_tree_and_diff(window, cx);
        } else {
            let tree_id = SharedString::from(format!("file:{path}"));
            self.tree_state.update(cx, |tree, cx| {
                let ix = tree.index_of(&tree_id);
                tree.set_selected_index(ix, cx);
            });
            let path_owned = path.to_string();
            self.diff_state.update(cx, |diff, cx| {
                diff.scroll_to_file(&path_owned, cx);
            });
            cx.notify();
        }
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
        self.apply_local_jump(file_path, side, line, window, cx);
    }

    fn apply_local_jump(
        &mut self,
        file_path: &str,
        side: DiffSide,
        line: i32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(detail) = &self.detail else {
            return false;
        };
        let Some(target_meta) = self
            .active_files_meta(detail)
            .iter()
            .find(|f| f.path == file_path)
        else {
            push_toast(
                window,
                NotificationType::Info,
                format!("File {file_path} is not in the active diff."),
                cx,
            );
            return false;
        };
        let target_omitted = self.effective_omitted_reason(detail, target_meta).is_some();
        let needs_clear_filter = !self
            .filtered_files(detail, cx)
            .iter()
            .any(|f| f.path == file_path);

        self.active_tab = ReviewTab::Changes;
        if needs_clear_filter {
            self.findings_only = false;
            self.file_filter_input.update(cx, |input, cx| {
                input.set_value("", window, cx);
            });
        }
        self.selected_file_path = Some(file_path.to_string());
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

    pub fn set_tab(&mut self, tab: ReviewTab, _window: &mut Window, cx: &mut Context<Self>) {
        if self.active_tab == tab {
            return;
        }
        self.active_tab = tab;
        cx.notify();
    }

    pub fn set_focused_mode(&mut self, focused: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.focused_mode == focused {
            return;
        }
        self.focused_mode = focused;
        self.sync_tree_and_diff(window, cx);
    }

    pub fn set_findings_only(&mut self, only: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.findings_only == only {
            return;
        }
        self.findings_only = only;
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
        if !self.has_unsent_drafts(cx) {
            self.pending_jump = pending_jump;
            self.load_review(target_revision, target_compare, true, window, cx);
            return;
        }
        let weak: WeakEntity<Self> = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert: AlertDialog, _, _| {
            let weak = weak.clone();
            let jump = pending_jump.clone();
            alert
                .confirm()
                .title("Discard unsent review drafts?")
                .description(
                    "Switching revisions clears any open inline comment and refreshes the view.",
                )
                .ok_text("Switch view")
                .ok_variant(ButtonVariant::Danger)
                .cancel_text("Stay")
                .on_ok(move |_, window, cx| {
                    let jump = jump.clone();
                    let _ = weak.update(cx, |this, cx| {
                        this.pending_jump = jump;
                        this.load_review(target_revision, target_compare, true, window, cx);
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

    fn apply_audit_detail(&mut self, audit_detail: ReviewAuditDetail) {
        if let Some(detail) = &mut self.detail
            && audit_detail.audit.revision == detail.revision.revision
        {
            detail.latest_audit = Some(audit_detail);
        }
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
                if this.general_composer.read(cx).value().trim() == submitted {
                    this.general_composer
                        .update(cx, |input, cx| input.set_value("", window, cx));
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
                this.apply_audit_detail(audit_detail);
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
                this.apply_audit_detail(audit_detail);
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
                this.apply_audit_detail(audit_detail);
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
                this.apply_audit_detail(audit_detail);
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
        if self.busy || self.is_archived() {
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
                this.apply_audit_detail(audit_detail);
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
                this.apply_audit_detail(audit_detail);
                this.reload(window, cx);
            },
        );
    }

    pub fn retry_audit_run(
        &mut self,
        audit_id: String,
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
            reviewer,
        );
        self.run_action(
            call,
            "Retry failed",
            window,
            cx,
            |this, audit_detail, window, cx| {
                this.apply_audit_detail(audit_detail);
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

    fn handle_watch_stream_event(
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
                self.watch_stream_state = WatchStreamState::Reconnecting(error);
                cx.notify();
            }
            StreamEvent::Item(ReviewStreamItem::InitialState(init)) => {
                let is_reconnect = self.stream_had_initial_state;
                self.stream_had_initial_state = true;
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
                self.schedule_debounced_refresh(window, cx);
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
                self.schedule_debounced_refresh(window, cx);
            }
            "review.status" | "revision.created" => {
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
        if self.active_tab != ReviewTab::Changes {
            self.active_tab = ReviewTab::Changes;
        }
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
            "left" => ReviewTab::from_index((self.active_tab.index() + 3) % 4),
            "right" => ReviewTab::from_index((self.active_tab.index() + 1) % 4),
            _ => return,
        };
        self.set_tab(next, window, cx);
    }
}

impl Render for ReviewDetailView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = GruvboxPalette::for_mode(cx.theme().mode);

        let body = if !self.connected && self.detail.is_none() {
            div()
                .p(px(24.))
                .text_sm()
                .text_color(palette.fg_muted)
                .child("Connect to a server in Settings to inspect this review.")
                .into_any_element()
        } else if let Some(err) = &self.error
            && self.detail.is_none()
        {
            v_flex()
                .p(px(24.))
                .gap(px(10.))
                .child(
                    div()
                        .text_sm()
                        .text_color(palette.danger)
                        .child(err.clone()),
                )
                .child(
                    gpui_component::h_flex().child(
                        gpui_component::button::Button::new("detail-retry")
                            .outline()
                            .small()
                            .label("Retry")
                            .on_click(cx.listener(|this, _, window, cx| this.reload(window, cx))),
                    ),
                )
                .into_any_element()
        } else if let Some(detail) = &self.detail {
            let header = self.render_header_area(detail, palette, cx);
            let err_banner = self.error.clone().map(|err| {
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px(px(16.))
                    .py(px(8.))
                    .bg(palette.danger_bg)
                    .border_b_1()
                    .border_color(palette.danger_border)
                    .child(div().text_xs().text_color(palette.danger).child(err))
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .child(
                                Button::new("detail-postload-retry")
                                    .outline()
                                    .xsmall()
                                    .label("Retry")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.reload(window, cx);
                                    })),
                            )
                            .child(
                                Button::new("detail-postload-dismiss")
                                    .ghost()
                                    .xsmall()
                                    .label("Dismiss")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.error = None;
                                        cx.notify();
                                    })),
                            ),
                    )
            });
            let tab_body = match self.active_tab {
                ReviewTab::Changes => self.render_changes_tab(detail, palette, cx),
                ReviewTab::Findings => self.render_findings_tab(detail, palette, cx),
                ReviewTab::Overview => self.render_overview_tab(detail, palette, cx),
                ReviewTab::Discussion => self.render_discussion_tab(detail, palette, cx),
            };
            v_flex()
                .flex_1()
                .min_h_0()
                .size_full()
                .child(header)
                .when_some(err_banner, |el, banner| el.child(banner))
                .child(tab_body)
                .into_any_element()
        } else {
            div()
                .p(px(24.))
                .text_sm()
                .text_color(palette.fg_muted)
                .child(format!("Loading review {}...", self.review_id))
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
