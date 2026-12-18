use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Duration;

use gpui::{
    App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, Render, ScrollStrategy,
    SharedString, Styled as _, Subscription, SystemNotification, Task, Window, div, px,
};
use gpui_component::diff::{DiffLinePosition, DiffLineRange, DiffMode, DiffSide, DiffState};
use gpui_component::input::{InputEvent, InputState, TextareaState};
use gpui_component::notification::NotificationType;
use gpui_component::resizable::ResizableState;
use gpui_component::tree::TreeState;
use gpui_component::{ActiveTheme as _, Sizable as _, v_flex};

use crate::api::{
    CompareReviewFileParams, CreateReviewCommentParams, GetReviewParams, GrpcClient, ReviewDetail,
    ReviewEventSubscription, ReviewFileMeta, ReviewStreamEvent, ReviewStreamItem,
    StartReviewAuditParams, StreamEvent, SubmitFixPlanParams, is_actionable_finding,
};
use crate::pb;
use crate::state::{
    AppRoute, CachedFileContent, ReviewFileCache, ReviewFileCacheKey, zed_file_url,
};
use crate::theme::GruvboxPalette;
use crate::ui::actions::{FocusFileFilter, REVIEW_DETAIL_CONTEXT};
use crate::ui::diff_builder::{build_diff_file_from_compare, build_diff_file_from_review};
use crate::ui::mermaid::MermaidMarkdownPlugin;
use crate::ui::push_toast;

use super::badges::{review_notification_tag, should_default_focused_mode};
use super::changes::build_file_tree_items;

const WATCH_REFRESH_DEBOUNCE: Duration = Duration::from_millis(150);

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
    repo_map: BTreeMap<String, String>,
    connected: bool,
    pub(crate) file_cache: ReviewFileCache,
    pub(super) file_load_tasks: HashMap<ReviewFileCacheKey, Task<()>>,
    pub(super) file_errors: HashMap<ReviewFileCacheKey, String>,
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
    pub(crate) show_diagram_code: bool,
    pub(super) overview_branch_summary_expanded: bool,
    pub(super) dismissed_expanded: bool,
    watch_subscription: Option<ReviewEventSubscription>,
    watch_pump_task: Option<Task<()>>,
    debounced_refresh_task: Option<Task<()>>,
    load_task: Option<Task<()>>,
    pub(super) action_task: Option<Task<()>>,
    pub(crate) agent_status: pb::AgentPresenceStatus,
    pub(crate) watchers: i32,
    pub(crate) replying_comment_id: i64,
    pub(super) pending_revision_notice: Option<RevisionNotice>,
    last_notified_audit_state: Option<AuditNotificationKey>,
    pub(crate) general_composer: Entity<TextareaState>,
    pub(super) inline_composer: Option<InlineComposerState>,
    pub(crate) reply_composers: HashMap<i64, Entity<TextareaState>>,
    reply_subscriptions: HashMap<i64, Subscription>,
    pub(super) open_reply_ids: HashSet<i64>,
    pub(crate) ask_composers: HashMap<i64, Entity<TextareaState>>,
    ask_subscriptions: HashMap<i64, Subscription>,
    pub(super) open_ask_ids: HashSet<i64>,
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
        repo_map: BTreeMap<String, String>,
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
            repo_map,
            connected,
            file_cache: ReviewFileCache::default(),
            file_load_tasks: HashMap::new(),
            file_errors: HashMap::new(),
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
            show_diagram_code: false,
            overview_branch_summary_expanded: false,
            dismissed_expanded: false,
            watch_subscription: None,
            watch_pump_task: None,
            debounced_refresh_task: None,
            load_task: None,
            action_task: None,
            agent_status: pb::AgentPresenceStatus::Unspecified,
            watchers: 0,
            replying_comment_id: 0,
            pending_revision_notice: None,
            last_notified_audit_state: None,
            general_composer,
            inline_composer: None,
            reply_composers: HashMap::new(),
            reply_subscriptions: HashMap::new(),
            open_reply_ids: HashSet::new(),
            ask_composers: HashMap::new(),
            ask_subscriptions: HashMap::new(),
            open_ask_ids: HashSet::new(),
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

    /// Returns the message text in the non-destructive revision banner.
    pub fn pending_revision_notice_message(&self) -> Option<&str> {
        self.pending_revision_notice
            .as_ref()
            .map(|n| n.message.as_str())
    }

    /// Returns the live agent presence status.
    pub fn agent_status(&self) -> pb::AgentPresenceStatus {
        self.agent_status
    }

    /// Returns the live watcher count.
    pub fn watchers(&self) -> i32 {
        self.watchers
    }

    /// Returns the comment ID currently being replied to by the agent, if any.
    pub fn replying_comment_id(&self) -> i64 {
        self.replying_comment_id
    }

    /// Returns the diff state entity.
    pub fn diff_state(&self) -> &Entity<DiffState> {
        &self.diff_state
    }

    /// Returns the changed-file tree state entity.
    pub fn tree_state(&self) -> &Entity<TreeState> {
        &self.tree_state
    }

    /// Returns the changed-file filter input entity.
    pub fn file_filter_input(&self) -> &Entity<InputState> {
        &self.file_filter_input
    }

    /// Returns the Discussion tab general comment textarea entity.
    pub fn general_composer(&self) -> &Entity<TextareaState> {
        &self.general_composer
    }

    /// Returns the reply textarea entity for root comment `root_id`, if created.
    pub fn reply_composer(&self, root_id: i64) -> Option<&Entity<TextareaState>> {
        self.reply_composers.get(&root_id)
    }

    /// Returns the reviewer-question textarea entity for `finding_id`, if created.
    pub fn ask_composer(&self, finding_id: i64) -> Option<&Entity<TextareaState>> {
        self.ask_composers.get(&finding_id)
    }

    /// Returns the active inline diff comment textarea entity, if open.
    pub fn inline_composer_input(&self) -> Option<&Entity<TextareaState>> {
        self.inline_composer.as_ref().map(|c| &c.input)
    }

    /// Updates local repository checkout mappings used by Open in Zed buttons.
    pub fn set_repo_map(&mut self, repo_map: BTreeMap<String, String>, cx: &mut Context<Self>) {
        self.repo_map = repo_map;
        cx.notify();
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
        self.file_cache.clear_review(&self.review_id);
        self.detail = None;
        self.error = None;
        self.loading = false;
        self.busy = false;
        self.focused_mode_initialized = false;
        self.pending_revision_notice = None;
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

    /// Updates connection availability without wiping already loaded data when already connected.
    pub fn set_connected(&mut self, connected: bool, window: &mut Window, cx: &mut Context<Self>) {
        let was_connected = self.connected;
        self.connected = connected;
        if connected && !was_connected {
            self.start_watch_events(window, cx);
            self.reload(window, cx);
        } else if !connected && was_connected {
            self.watch_subscription = None;
            self.watch_pump_task = None;
            self.debounced_refresh_task = None;
            cx.notify();
        }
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
        if self.open_reply_ids.iter().any(|id| {
            self.reply_composers
                .get(id)
                .is_some_and(|e| !e.read(cx).value().trim().is_empty())
        }) {
            return true;
        }
        self.open_ask_ids.iter().any(|id| {
            self.ask_composers
                .get(id)
                .is_some_and(|e| !e.read(cx).value().trim().is_empty())
        })
    }

    /// Reloads review metadata without clearing unsent draft composers.
    pub fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.load_generation = self.load_generation.wrapping_add(1);
        let generation = self.load_generation;
        if !self.connected {
            self.loading = false;
            self.load_task = None;
            cx.notify();
            return;
        }
        let params = GetReviewParams::metadata(
            self.review_id.clone(),
            self.viewed_revision,
            self.compare_revision,
        );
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
                this.loading = false;
                this.load_task = None;
                match outcome {
                    Ok(detail) => {
                        this.apply_loaded_detail(detail, window, cx);
                    }
                    Err(err) => {
                        this.error = Some(err.to_string());
                        cx.notify();
                    }
                }
            });
        }));
    }

    fn apply_loaded_detail(
        &mut self,
        detail: ReviewDetail,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.viewed_revision = detail.revision.revision;
        if !self.focused_mode_initialized {
            self.focused_mode_initialized = true;
            self.focused_mode = should_default_focused_mode(detail.files_meta.len());
        }
        if let Some(selected) = &self.selected_file_path
            && !detail.files_meta.iter().any(|f| &f.path == selected)
        {
            self.selected_file_path = None;
        }
        if self.selected_file_path.is_none() {
            self.selected_file_path = detail.files_meta.first().map(|f| f.path.clone());
        }
        self.detail = Some(detail);
        self.error = None;
        self.sync_tree_and_diff(window, cx);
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
            detail
                .latest_audit
                .as_ref()
                .filter(|a| a.audit.revision == detail.revision.revision)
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

        detail
            .files_meta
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

        let tree_items = build_file_tree_items(&filtered);
        let selected_tree_id = self
            .selected_file_path
            .as_ref()
            .map(|p| SharedString::from(format!("file:{p}")));
        self.tree_state.update(cx, |tree, cx| {
            tree.set_items(tree_items, cx);
            if let Some(ref id) = selected_tree_id {
                let ix = tree.index_of(id);
                tree.set_selected_index(ix, cx);
                if ix.is_some() {
                    tree.reveal_item(id, ScrollStrategy::Center, cx);
                }
            }
        });

        let active_metas: Vec<ReviewFileMeta> = if self.focused_mode {
            self.selected_file_path
                .as_deref()
                .and_then(|sel| filtered.iter().find(|f| f.path == sel))
                .map(|m| vec![(*m).clone()])
                .unwrap_or_default()
        } else {
            filtered.iter().map(|m| (*m).clone()).collect()
        };

        let mut diff_files = Vec::new();
        let mut to_fetch = Vec::new();
        for meta in &active_metas {
            if !meta.omitted_reason.is_empty() {
                continue;
            }
            let key = self.cache_key_for_meta(&detail, meta);
            if let Some(cached) = self.file_cache.get(&key) {
                let built = match cached {
                    CachedFileContent::Revision(file) => build_diff_file_from_review(file),
                    CachedFileContent::Compare(cmp) => build_diff_file_from_compare(cmp),
                };
                if let Some(df) = built {
                    diff_files.push(df);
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
        let pending_pos = self.pending_scroll_line.clone();
        self.diff_state.update(cx, |state, cx| {
            state.set_files(diff_files, cx);
            state.set_context_lines(context_lines, cx);
            if let Some(pos) = pending_pos.as_ref()
                && state.has_line(pos)
            {
                state.scroll_to_line(pos.clone(), cx);
            }
        });
        if let Some(pos) = &self.pending_scroll_line
            && self.diff_state.read(cx).has_line(pos)
        {
            self.pending_scroll_line = None;
        }

        for meta in to_fetch {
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

        let call_task = if compare_revision > 0 {
            let call = cx
                .global::<GrpcClient>()
                .compare_review_file(CompareReviewFileParams {
                    review_id,
                    base_revision: compare_revision,
                    head_revision,
                    path,
                });
            let key_done = key.clone();
            cx.spawn_in(window, async move |view, cx| {
                let outcome = call.recv().await.map(CachedFileContent::Compare);
                let _ = view.update_in(cx, |this, window, cx| {
                    this.finish_file_fetch(key_done, outcome, window, cx);
                });
            })
        } else {
            let call = cx
                .global::<GrpcClient>()
                .get_review_file(review_id, file_id);
            let key_done = key.clone();
            cx.spawn_in(window, async move |view, cx| {
                let outcome = call.recv().await.map(CachedFileContent::Revision);
                let _ = view.update_in(cx, |this, window, cx| {
                    this.finish_file_fetch(key_done, outcome, window, cx);
                });
            })
        };

        self.file_load_tasks.insert(key, call_task);
    }

    fn finish_file_fetch(
        &mut self,
        key: ReviewFileCacheKey,
        outcome: Result<CachedFileContent, crate::api::ApiError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.file_load_tasks.remove(&key);
        match outcome {
            Ok(content) => {
                self.file_errors.remove(&key);
                self.file_cache.insert(key, content);
                self.sync_tree_and_diff(window, cx);
            }
            Err(err) => {
                self.file_errors.insert(key, err.to_string());
                cx.notify();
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
        file_path: &str,
        line: i32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.active_tab = ReviewTab::Changes;
        if let Some(detail) = &self.detail
            && !self
                .filtered_files(detail, cx)
                .iter()
                .any(|f| f.path == file_path)
        {
            self.findings_only = false;
            self.file_filter_input.update(cx, |input, cx| {
                input.set_value("", window, cx);
            });
        }
        self.selected_file_path = Some(file_path.to_string());
        let pos = DiffLinePosition::new(
            SharedString::from(file_path.to_string()),
            DiffSide::Modified,
            line.max(1) as usize,
        );
        self.pending_scroll_line = Some(pos);
        self.sync_tree_and_diff(window, cx);
    }

    pub fn zed_url_for_file(
        &self,
        detail: &ReviewDetail,
        file_path: &str,
        line: Option<i32>,
    ) -> Option<String> {
        zed_file_url(
            &self.repo_map,
            &detail.review.repo_full_name,
            &detail.review.project,
            file_path,
            line,
        )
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
        self.viewed_revision = revision;
        self.compare_revision = 0;
        self.focused_mode_initialized = false;
        self.reload(window, cx);
    }

    pub fn select_compare_revision(
        &mut self,
        compare_revision: i32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.compare_revision = compare_revision;
        self.reload(window, cx);
    }

    pub fn toggle_diagram_code(&mut self, show_code: bool, cx: &mut Context<Self>) {
        if self.show_diagram_code == show_code {
            return;
        }
        self.show_diagram_code = show_code;
        cx.notify();
    }

    pub fn toggle_file_viewed(
        &mut self,
        file_id: i64,
        viewed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let call = cx.global::<GrpcClient>().set_review_file_viewed(
            self.review_id.clone(),
            file_id,
            viewed,
        );
        self.busy = true;
        cx.notify();
        self.action_task = Some(cx.spawn_in(window, async move |view, cx| {
            let outcome = call.recv().await;
            let _ = view.update_in(cx, |this, window, cx| {
                this.busy = false;
                this.action_task = None;
                match outcome {
                    Ok(val) => {
                        this.apply_file_viewed(file_id, val, cx);
                    }
                    Err(err) => {
                        push_toast(
                            window,
                            NotificationType::Error,
                            format!("Failed to update viewed state: {err}"),
                            cx,
                        );
                        cx.notify();
                    }
                }
            });
        }));
    }

    fn apply_file_viewed(&mut self, file_id: i64, viewed: bool, cx: &mut Context<Self>) {
        if let Some(detail) = &mut self.detail
            && let Some(meta) = detail.files_meta.iter_mut().find(|f| f.id == file_id)
        {
            meta.viewed = viewed;
        }
        cx.notify();
    }

    pub fn open_inline_composer(
        &mut self,
        range: &DiffLineRange,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let file_path = range.path().to_string();
        let diff_side = range.side();
        let side = diff_side_to_comment(diff_side);
        let start_line = range.start().min(range.end()).max(1) as i32;
        let end_line = range.start().max(range.end()).max(1) as i32;

        let cache_key = self.detail.as_ref().and_then(|detail| {
            detail
                .files_meta
                .iter()
                .find(|f| f.path == file_path)
                .map(|meta| self.cache_key_for_meta(detail, meta))
        });
        let code_snippet = cache_key
            .as_ref()
            .and_then(|key| match self.file_cache.get(key) {
                Some(CachedFileContent::Revision(f)) => {
                    let text = if diff_side == DiffSide::Original {
                        &f.before_content
                    } else {
                        &f.after_content
                    };
                    Some(extract_code_snippet(text, start_line, end_line))
                }
                _ => None,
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
        self.busy = true;
        cx.notify();
        self.action_task = Some(cx.spawn_in(window, async move |view, cx| {
            let outcome = call.recv().await;
            let _ = view.update_in(cx, |this, window, cx| {
                this.busy = false;
                this.action_task = None;
                match outcome {
                    Ok(_) => {
                        this.inline_composer = None;
                        this.reload(window, cx);
                    }
                    Err(err) => {
                        push_toast(
                            window,
                            NotificationType::Error,
                            format!("Comment failed: {err}"),
                            cx,
                        );
                        cx.notify();
                    }
                }
            });
        }));
    }

    pub fn submit_general_comment(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let body = self.general_composer.read(cx).value().trim().to_string();
        if body.is_empty() || self.busy {
            return;
        }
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
        self.busy = true;
        cx.notify();
        self.action_task = Some(cx.spawn_in(window, async move |view, cx| {
            let outcome = call.recv().await;
            let _ = view.update_in(cx, |this, window, cx| {
                this.busy = false;
                this.action_task = None;
                match outcome {
                    Ok(_) => {
                        this.general_composer
                            .update(cx, |input, cx| input.set_value("", window, cx));
                        this.reload(window, cx);
                    }
                    Err(err) => {
                        push_toast(
                            window,
                            NotificationType::Error,
                            format!("Comment failed: {err}"),
                            cx,
                        );
                        cx.notify();
                    }
                }
            });
        }));
    }

    pub fn toggle_reply_composer(
        &mut self,
        root_id: i64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.open_reply_ids.contains(&root_id) {
            self.open_reply_ids.remove(&root_id);
            cx.notify();
            return;
        }
        if let std::collections::hash_map::Entry::Vacant(entry) =
            self.reply_composers.entry(root_id)
        {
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
            entry.insert(input);
            self.reply_subscriptions.insert(root_id, sub);
        }
        self.open_reply_ids.insert(root_id);
        if let Some(input) = self.reply_composers.get(&root_id) {
            input.update(cx, |s, cx| s.focus(window, cx));
        }
        cx.notify();
    }

    pub fn submit_reply_comment(
        &mut self,
        root_id: i64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(input) = self.reply_composers.get(&root_id) else {
            return;
        };
        let body = input.read(cx).value().trim().to_string();
        if body.is_empty() || self.busy {
            return;
        }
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
        self.busy = true;
        cx.notify();
        self.action_task = Some(cx.spawn_in(window, async move |view, cx| {
            let outcome = call.recv().await;
            let _ = view.update_in(cx, |this, window, cx| {
                this.busy = false;
                this.action_task = None;
                match outcome {
                    Ok(_) => {
                        this.open_reply_ids.remove(&root_id);
                        if let Some(input) = this.reply_composers.get(&root_id) {
                            input.update(cx, |s, cx| s.set_value("", window, cx));
                        }
                        this.reload(window, cx);
                    }
                    Err(err) => {
                        push_toast(
                            window,
                            NotificationType::Error,
                            format!("Reply failed: {err}"),
                            cx,
                        );
                        cx.notify();
                    }
                }
            });
        }));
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
        self.busy = true;
        cx.notify();
        self.action_task = Some(cx.spawn_in(window, async move |view, cx| {
            let outcome = call.recv().await;
            let _ = view.update_in(cx, |this, window, cx| {
                this.busy = false;
                this.action_task = None;
                match outcome {
                    Ok(_) => {
                        this.reload(window, cx);
                    }
                    Err(err) => {
                        push_toast(
                            window,
                            NotificationType::Error,
                            format!("Comment status update failed: {err}"),
                            cx,
                        );
                        cx.notify();
                    }
                }
            });
        }));
    }

    pub fn toggle_ask_composer(
        &mut self,
        finding_id: i64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.open_ask_ids.contains(&finding_id) {
            self.open_ask_ids.remove(&finding_id);
            cx.notify();
            return;
        }
        if !self.ask_composers.contains_key(&finding_id) {
            let audit_id = self
                .detail
                .as_ref()
                .and_then(|d| d.latest_audit.as_ref())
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
                            .and_then(|d| d.latest_audit.as_ref())
                            .map_or_else(|| audit_id.clone(), |a| a.audit.id.clone());
                        this.submit_ask_finding(current_audit_id, finding_id, window, cx);
                    }
                },
            );
            self.ask_composers.insert(finding_id, input);
            self.ask_subscriptions.insert(finding_id, sub);
        }
        self.open_ask_ids.insert(finding_id);
        if let Some(input) = self.ask_composers.get(&finding_id) {
            input.update(cx, |s, cx| s.focus(window, cx));
        }
        cx.notify();
    }

    pub fn submit_ask_finding(
        &mut self,
        audit_id: String,
        finding_id: i64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(input) = self.ask_composers.get(&finding_id) else {
            return;
        };
        let body = input.read(cx).value().trim().to_string();
        if body.is_empty() || self.busy {
            return;
        }
        let call = cx.global::<GrpcClient>().ask_review_finding(
            self.review_id.clone(),
            audit_id,
            finding_id,
            body,
        );
        self.busy = true;
        cx.notify();
        self.action_task = Some(cx.spawn_in(window, async move |view, cx| {
            let outcome = call.recv().await;
            let _ = view.update_in(cx, |this, window, cx| {
                this.busy = false;
                this.action_task = None;
                match outcome {
                    Ok(audit_detail) => {
                        this.open_ask_ids.remove(&finding_id);
                        if let Some(input) = this.ask_composers.get(&finding_id) {
                            input.update(cx, |s, cx| s.set_value("", window, cx));
                        }
                        if let Some(detail) = &mut this.detail {
                            detail.latest_audit = Some(audit_detail);
                        }
                        cx.notify();
                    }
                    Err(err) => {
                        push_toast(
                            window,
                            NotificationType::Error,
                            format!("Question failed: {err}"),
                            cx,
                        );
                        cx.notify();
                    }
                }
            });
        }));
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
        self.busy = true;
        cx.notify();
        self.action_task = Some(cx.spawn_in(window, async move |view, cx| {
            let outcome = call.recv().await;
            let _ = view.update_in(cx, |this, window, cx| {
                this.busy = false;
                this.action_task = None;
                match outcome {
                    Ok(audit_detail) => {
                        if let Some(detail) = &mut this.detail {
                            detail.latest_audit = Some(audit_detail);
                        }
                        cx.notify();
                    }
                    Err(err) => {
                        push_toast(
                            window,
                            NotificationType::Error,
                            format!("Fix decision failed: {err}"),
                            cx,
                        );
                        cx.notify();
                    }
                }
            });
        }));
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
        self.busy = true;
        cx.notify();
        self.action_task = Some(cx.spawn_in(window, async move |view, cx| {
            let outcome = call.recv().await;
            let _ = view.update_in(cx, |this, window, cx| {
                this.busy = false;
                this.action_task = None;
                match outcome {
                    Ok(audit_detail) => {
                        if let Some(detail) = &mut this.detail {
                            detail.latest_audit = Some(audit_detail);
                        }
                        cx.notify();
                    }
                    Err(err) => {
                        push_toast(
                            window,
                            NotificationType::Error,
                            format!("Stage confirmed findings failed: {err}"),
                            cx,
                        );
                        cx.notify();
                    }
                }
            });
        }));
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
        self.busy = true;
        cx.notify();
        self.action_task = Some(cx.spawn_in(window, async move |view, cx| {
            let outcome = call.recv().await;
            let _ = view.update_in(cx, |this, window, cx| {
                this.busy = false;
                this.action_task = None;
                match outcome {
                    Ok(audit_detail) => {
                        if let Some(detail) = &mut this.detail {
                            detail.latest_audit = Some(audit_detail);
                        }
                        this.reload(window, cx);
                    }
                    Err(err) => {
                        push_toast(
                            window,
                            NotificationType::Error,
                            format!("Fix plan submission failed: {err}"),
                            cx,
                        );
                        cx.notify();
                    }
                }
            });
        }));
    }

    pub fn start_audit(
        &mut self,
        mode: pb::AuditMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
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
        self.busy = true;
        cx.notify();
        self.action_task = Some(cx.spawn_in(window, async move |view, cx| {
            let outcome = call.recv().await;
            let _ = view.update_in(cx, |this, window, cx| {
                this.busy = false;
                this.action_task = None;
                match outcome {
                    Ok(audit_detail) => {
                        if let Some(detail) = &mut this.detail {
                            detail.latest_audit = Some(audit_detail);
                        }
                        this.reload(window, cx);
                    }
                    Err(err) => {
                        push_toast(
                            window,
                            NotificationType::Error,
                            format!("Failed to start audit: {err}"),
                            cx,
                        );
                        cx.notify();
                    }
                }
            });
        }));
    }

    pub fn cancel_audit(&mut self, audit_id: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let call = cx.global::<GrpcClient>().cancel_review_audit(
            self.review_id.clone(),
            audit_id,
            "Cancelled from desktop client".to_string(),
        );
        self.busy = true;
        cx.notify();
        self.action_task = Some(cx.spawn_in(window, async move |view, cx| {
            let outcome = call.recv().await;
            let _ = view.update_in(cx, |this, window, cx| {
                this.busy = false;
                this.action_task = None;
                match outcome {
                    Ok(audit_detail) => {
                        if let Some(detail) = &mut this.detail {
                            detail.latest_audit = Some(audit_detail);
                        }
                        this.reload(window, cx);
                    }
                    Err(err) => {
                        push_toast(
                            window,
                            NotificationType::Error,
                            format!("Failed to cancel audit: {err}"),
                            cx,
                        );
                        cx.notify();
                    }
                }
            });
        }));
    }

    pub fn retry_audit_run(
        &mut self,
        audit_id: String,
        reviewer: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        let call = cx.global::<GrpcClient>().retry_review_audit_run(
            self.review_id.clone(),
            audit_id,
            reviewer,
        );
        self.busy = true;
        cx.notify();
        self.action_task = Some(cx.spawn_in(window, async move |view, cx| {
            let outcome = call.recv().await;
            let _ = view.update_in(cx, |this, window, cx| {
                this.busy = false;
                this.action_task = None;
                match outcome {
                    Ok(audit_detail) => {
                        if let Some(detail) = &mut this.detail {
                            detail.latest_audit = Some(audit_detail);
                        }
                        this.reload(window, cx);
                    }
                    Err(err) => {
                        push_toast(
                            window,
                            NotificationType::Error,
                            format!("Retry failed: {err}"),
                            cx,
                        );
                        cx.notify();
                    }
                }
            });
        }));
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
        self.busy = true;
        cx.notify();
        self.action_task = Some(cx.spawn_in(window, async move |view, cx| {
            let outcome = call.recv().await;
            let _ = view.update_in(cx, |this, window, cx| {
                this.busy = false;
                this.action_task = None;
                match outcome {
                    Ok(_) => {
                        this.reload(window, cx);
                    }
                    Err(err) => {
                        push_toast(
                            window,
                            NotificationType::Error,
                            format!("Failed to update review status: {err}"),
                            cx,
                        );
                        cx.notify();
                    }
                }
            });
        }));
    }

    pub fn sync_branch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let call = cx
            .global::<GrpcClient>()
            .sync_review_branch(self.review_id.clone());
        self.busy = true;
        cx.notify();
        self.action_task = Some(cx.spawn_in(window, async move |view, cx| {
            let outcome = call.recv().await;
            let _ = view.update_in(cx, |this, window, cx| {
                this.busy = false;
                this.action_task = None;
                match outcome {
                    Ok(res) => {
                        let msg = if !res.message.trim().is_empty() {
                            res.message
                        } else if res.up_to_date {
                            "Branch already up to date.".to_string()
                        } else {
                            format!("Synced revision r{}.", res.revision)
                        };
                        push_toast(window, NotificationType::Success, msg, cx);
                        this.reload(window, cx);
                    }
                    Err(err) => {
                        push_toast(
                            window,
                            NotificationType::Error,
                            format!("Branch sync failed: {err}"),
                            cx,
                        );
                        cx.notify();
                    }
                }
            });
        }));
    }

    pub fn delete_review_confirmed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let review_id = self.review_id.clone();
        let call = cx.global::<GrpcClient>().delete_review(review_id.clone());
        self.busy = true;
        cx.notify();
        self.action_task = Some(cx.spawn_in(window, async move |view, cx| {
            let outcome = call.recv().await;
            let _ = view.update_in(cx, |this, window, cx| {
                this.busy = false;
                this.action_task = None;
                match outcome {
                    Ok(_) => {
                        this.watch_subscription = None;
                        this.watch_pump_task = None;
                        cx.emit(ReviewDetailEvent::ReviewDeleted { id: review_id });
                    }
                    Err(err) => {
                        push_toast(
                            window,
                            NotificationType::Error,
                            format!("Delete failed: {err}"),
                            cx,
                        );
                        cx.notify();
                    }
                }
            });
        }));
    }

    fn start_watch_events(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.watch_pump_task = None;
        self.watch_subscription = None;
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
            StreamEvent::Connected | StreamEvent::Reconnecting { .. } => {}
            StreamEvent::Item(ReviewStreamItem::InitialState(init)) => {
                let was_online = self.is_agent_online();
                self.agent_status = init.agent_status;
                self.watchers = init.watchers;
                self.replying_comment_id = init.replying_comment_id;
                if self.is_agent_online() != was_online {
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
            }
        }
    }

    fn is_agent_online(&self) -> bool {
        self.detail.as_ref().is_some_and(|d| d.agent_online)
            || matches!(
                self.agent_status,
                pb::AgentPresenceStatus::Listening | pb::AgentPresenceStatus::Replying
            )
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
                let next_online = matches!(
                    ev.agent_status,
                    pb::AgentPresenceStatus::Listening | pb::AgentPresenceStatus::Replying
                );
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
                if let Some(viewed) = ev.viewed {
                    self.apply_file_viewed(ev.file_id, viewed, cx);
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
                if ev.event == "audit.updated" {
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
                if ev.revision >= current_rev && self.has_unsent_drafts(cx) {
                    self.pending_revision_notice = Some(RevisionNotice {
                        revision: ev.revision,
                        message: format!(
                            "Revision r{} is ready. Open or compare when finished drafting.",
                            ev.revision
                        ),
                    });
                    cx.notify();
                } else if ev.revision > current_rev {
                    self.pending_revision_notice = Some(RevisionNotice {
                        revision: ev.revision,
                        message: format!("New revision r{} is ready.", ev.revision),
                    });
                    self.schedule_debounced_refresh(window, cx);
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
