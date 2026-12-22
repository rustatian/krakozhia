use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, ListOffset, ParentElement as _, Pixels, Point, Render,
    ScrollHandle, ScrollStrategy, SharedString, Styled as _, Subscription, SystemNotification,
    Task, WeakEntity, Window, div, px,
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
    CreateTutorialCommentInput, GrpcClient, StreamEvent, TutorialComment, TutorialCommentThread,
    TutorialDetailData, TutorialEventDelta, TutorialEventSubscription, TutorialFile,
    TutorialFileMeta, TutorialRecord, TutorialStreamItem,
};
use crate::pb;
use crate::state::BoundedLru;
use crate::theme::ThemePalette;
use crate::ui::actions::{
    NextTutorialStep, PrevTutorialStep, TUTORIAL_DETAIL_CONTEXT, ToggleBuildMode, TutorialModeDiff,
    TutorialModeFull, TutorialModeGuided,
};
use crate::ui::code_diff::{
    DiffLinePosition, DiffLineRange, DiffMode, DiffSide, DiffState, DiffTopAnchor,
    build_diff_from_tutorial, build_excerpt_file_for_tutorial, build_full_file_for_tutorial,
    extract_tutorial_code_snippet,
};
use crate::ui::kit::{
    HistoryStepDirection, Metrics, PaneResizeDrag, PaneResizeUpdate, ResizeHandleAnchor,
    commit_history_step, empty_state, error_panel, pane_resize_capture_layer,
    push_bounded_checkpoint, surface_card, update_pane_resize_drag, vertical_resize_handle,
};
use crate::ui::mermaid::MermaidMarkdownPlugin;
use crate::ui::push_toast;

use super::discussion::CommentStatusFilter;
use super::step::build_tutorial_file_tree_items;
use super::{
    TutorialCodeMode, TutorialDetailEvent, TutorialSelection, tutorial_comment_side_to_diff,
    tutorial_notification_tag,
};

const STEP_CACHE_CAPACITY: usize = 16;
const WATCH_REFRESH_DEBOUNCE: Duration = Duration::from_millis(150);
pub(super) const TUTORIAL_MIN_CENTER_CODE_W: f32 = 320.0;
pub(super) const TUTORIAL_CHECKS_DRAWER_W: f32 = 300.0;

pub(super) struct TutorialPaneLayout {
    pub(super) curriculum_rail: Option<f32>,
    pub(super) files_pane: Option<f32>,
    pub(super) show_checks_drawer: bool,
    pub(super) side_budget: f32,
}

pub(super) const CURRICULUM_RAIL_DEFAULT_W: f32 = 260.0;
pub(super) const CURRICULUM_RAIL_MIN_W: f32 = 200.0;
pub(super) const CURRICULUM_RAIL_MAX_W: f32 = 440.0;
pub(super) const TUTORIAL_FILES_PANE_DEFAULT_W: f32 = 240.0;
pub(super) const TUTORIAL_FILES_PANE_MIN_W: f32 = 180.0;
pub(super) const TUTORIAL_FILES_PANE_MAX_W: f32 = 420.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TutorialResizeTarget {
    CurriculumRail,
    FilesPane,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct ConstrainedRailCap {
    pub(super) rail_width: f32,
    pub(super) side_budget: f32,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct TutorialPaneResize {
    pub(super) target: TutorialResizeTarget,
    pub(super) drag: PaneResizeDrag,
    pub(super) locked_rail: Option<ConstrainedRailCap>,
}

pub(super) fn min_required_pane_budget(rail: bool, files: bool, drawer: bool) -> f32 {
    TUTORIAL_MIN_CENTER_CODE_W
        + if rail { CURRICULUM_RAIL_MIN_W } else { 0.0 }
        + if files {
            TUTORIAL_FILES_PANE_MIN_W
        } else {
            0.0
        }
        + if drawer {
            TUTORIAL_CHECKS_DRAWER_W
        } else {
            0.0
        }
}

#[derive(Debug, Clone, PartialEq)]
pub(super) enum TutorialDiffCheckpointTarget {
    PendingLine(DiffLinePosition),
    TopAnchor(DiffTopAnchor),
    ScrollOffset(ListOffset),
}

#[derive(Debug, Clone, PartialEq)]
struct TutorialJumpCheckpoint {
    selection: TutorialSelection,
    code_mode: TutorialCodeMode,
    selected_file_path: Option<String>,
    file_filter: String,
    checks_drawer_open: bool,
    overview_scroll_offset: Point<Pixels>,
    guided_scroll_offset: Point<Pixels>,
    diff_target: TutorialDiffCheckpointTarget,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct ExplorerKey {
    pub step_index: i32,
    pub visual_index: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) struct StepFileCacheKey {
    pub tutorial_id: String,
    pub step_index: i32,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) struct GuidedDiffKey {
    pub step_index: i32,
    pub section_key: String,
    pub start_line: i32,
    pub end_line: i32,
}

pub(super) struct CachedGuidedDiff {
    pub diff_state: Entity<DiffState>,
    pub line_count: usize,
    _subscription: Subscription,
}

pub(super) struct TutorialInlineComposerState {
    pub step_index: i32,
    pub file_path: String,
    pub side: pb::CommentSide,
    pub start_line: i32,
    pub end_line: i32,
    pub code_snippet: String,
    pub target_key: String,
    pub input: Entity<TextareaState>,
    _sub: Subscription,
}

pub(super) struct TutorialThreadComposerEntry {
    pub input: Entity<TextareaState>,
    pub open_slot: Option<String>,
    _sub: Subscription,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum WatchStreamState {
    Connecting,
    Connected,
    Reconnecting(String),
}

#[derive(Clone)]
struct InlineSelection {
    step_index: i32,
    file_path: String,
    side: pb::CommentSide,
    start_line: i32,
    end_line: i32,
    code_snippet: String,
    target_key: String,
}

fn default_export_directory() -> PathBuf {
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        let downloads = home.join("Downloads");
        if downloads.is_dir() {
            return downloads;
        }
        if home.is_dir() {
            return home;
        }
    }
    PathBuf::from("/tmp")
}

fn slugify_filename_part(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() {
        "tutorial".to_string()
    } else {
        trimmed
    }
}

fn patch_tutorial_summary(target: &mut TutorialRecord, src: &TutorialRecord) {
    if !src.title.is_empty() {
        target.title = src.title.clone();
    }
    if !src.subtitle.is_empty() {
        target.subtitle = src.subtitle.clone();
    }
    if !src.language.is_empty() {
        target.language = src.language.clone();
    }
    if src.status != pb::TutorialStatus::Unspecified {
        target.status = src.status;
    }
    if !src.status_message.is_empty() || target.status == pb::TutorialStatus::Ready {
        target.status_message = src.status_message.clone();
    }
    if !src.error_message.is_empty()
        || matches!(
            target.status,
            pb::TutorialStatus::Ready
                | pb::TutorialStatus::Requested
                | pb::TutorialStatus::Generating
                | pb::TutorialStatus::Cancelled
        )
    {
        target.error_message = src.error_message.clone();
    }
    if !src.worker_id.is_empty() {
        target.worker_id = src.worker_id.clone();
    }
    if src.updated_at.is_some() {
        target.updated_at = src.updated_at;
        target.updated_at_nanos = src.updated_at_nanos;
    }
}

/// Interactive Learn the PR workbench supporting Overview, Guided/Diff/Full modes, Build Mode, and live gRPC deltas.
pub struct TutorialDetailView {
    pub(super) tutorial_id: String,
    pub(super) detail: Option<TutorialDetailData>,
    pub(super) selection: TutorialSelection,
    pub(super) code_mode: TutorialCodeMode,
    pub(super) build_mode: bool,
    pub(super) revealed_steps: HashSet<i32>,
    pub(super) loading: bool,
    pub(super) busy: bool,
    pub(super) downloading_archive: bool,
    pub(super) error: Option<String>,
    connected: bool,
    load_generation: u64,
    step_files_generation: u64,
    load_task: Option<Task<()>>,
    action_task: Option<Task<()>>,
    archive_task: Option<Task<()>>,
    pub(super) debounced_refresh_task: Option<Task<()>>,
    pub(super) step_files_cache: BoundedLru<StepFileCacheKey, Vec<TutorialFile>>,
    step_files_tasks: HashMap<StepFileCacheKey, Task<()>>,
    step_files_errors: HashMap<StepFileCacheKey, String>,
    pub(super) selected_file_path: Option<String>,
    pub(super) diff_mode: DiffMode,
    pub(super) show_full_context: bool,
    pub(super) curriculum_rail_open: bool,
    pub(super) curriculum_rail_width: f32,
    pub(super) constrained_rail_cap: Option<ConstrainedRailCap>,
    pub(super) files_pane_open: bool,
    pub(super) files_pane_width: f32,
    pub(super) resizing_pane: Option<TutorialPaneResize>,
    pub(super) last_resized_pane: Option<TutorialResizeTarget>,
    pub(super) checks_drawer_open: bool,
    sidebar_collapsed: bool,
    pub(super) diff_state: Entity<DiffState>,
    pub(super) tree_state: Entity<TreeState>,
    pub(super) file_filter_input: Entity<InputState>,
    pub(super) last_tree_paths: Option<Vec<String>>,
    pub(super) last_diff_signature: Option<String>,
    pub(super) pending_diff_target: Option<TutorialDiffCheckpointTarget>,
    nav_back: VecDeque<TutorialJumpCheckpoint>,
    nav_forward: VecDeque<TutorialJumpCheckpoint>,
    pub(super) guided_diffs: HashMap<GuidedDiffKey, CachedGuidedDiff>,
    pub(super) expanded_hints: HashSet<String>,
    pub(super) expanded_code_refs: HashSet<String>,
    pub(super) explorer_selection: HashMap<ExplorerKey, usize>,
    pub(super) show_diagram_code: HashSet<String>,
    pub(super) qa_status_filter: CommentStatusFilter,
    pub(super) mermaid_plugin: MermaidMarkdownPlugin,
    pub(super) overview_scroll_handle: ScrollHandle,
    pub(super) guided_scroll_handle: ScrollHandle,
    pub(super) worker_status: pb::WorkerPresenceStatus,
    pub(super) workers: i32,
    pub(super) replying_comment_id: i64,
    pub(super) watch_stream_state: WatchStreamState,
    stream_had_initial_state: bool,
    stream_interrupted: bool,
    watch_subscription: Option<TutorialEventSubscription>,
    watch_pump_task: Option<Task<()>>,
    last_notified_status: Option<pb::TutorialStatus>,
    pub(super) overview_composer: Entity<TextareaState>,
    pub(super) step_composer: Entity<TextareaState>,
    pub(super) step_drafts: HashMap<i32, String>,
    pub(super) inline_composer: Option<TutorialInlineComposerState>,
    pub(super) reply_composers: HashMap<i64, TutorialThreadComposerEntry>,
    pub(super) focus_handle: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<TutorialDetailEvent> for TutorialDetailView {}

impl Focusable for TutorialDetailView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl TutorialDetailView {
    /// Initializes the tutorial workbench and starts loading detail and live events when connected.
    pub fn new(
        tutorial_id: String,
        connected: bool,
        sidebar_collapsed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let diff_state = cx.new(|cx| DiffState::new(Vec::new(), cx));
        let diff_obs = cx.observe(&diff_state, |_, _, cx| cx.notify());
        let tree_state = cx.new(|cx| TreeState::new(cx));
        let file_filter_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Filter step files...")
                .clean_on_escape()
        });
        let overview_composer = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder("Ask a general question about scope or architecture...")
                .auto_grow(3, 8)
        });
        let step_composer = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder("Ask a question about this step...")
                .auto_grow(3, 8)
        });

        let filter_sub = cx.subscribe_in(
            &file_filter_input,
            window,
            |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::Change) {
                    this.sync_step_views(window, cx);
                }
            },
        );
        let overview_sub = cx.subscribe_in(
            &overview_composer,
            window,
            |this, _, event: &InputEvent, window, cx| {
                if matches!(
                    event,
                    InputEvent::PressEnter {
                        secondary: true,
                        ..
                    }
                ) {
                    this.submit_general_question(0, true, window, cx);
                }
            },
        );
        let step_sub = cx.subscribe_in(
            &step_composer,
            window,
            |this, _, event: &InputEvent, window, cx| {
                if matches!(
                    event,
                    InputEvent::PressEnter {
                        secondary: true,
                        ..
                    }
                ) {
                    let step_index = match this.selection {
                        TutorialSelection::Step(idx) => idx,
                        TutorialSelection::Overview => 0,
                    };
                    this.submit_general_question(step_index, false, window, cx);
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
            tutorial_id,
            detail: None,
            selection: TutorialSelection::Overview,
            code_mode: TutorialCodeMode::Guided,
            build_mode: false,
            revealed_steps: HashSet::new(),
            loading: false,
            busy: false,
            downloading_archive: false,
            error: None,
            connected,
            load_generation: 0,
            step_files_generation: 0,
            load_task: None,
            action_task: None,
            archive_task: None,
            debounced_refresh_task: None,
            step_files_cache: BoundedLru::new(STEP_CACHE_CAPACITY),
            step_files_tasks: HashMap::new(),
            step_files_errors: HashMap::new(),
            selected_file_path: None,
            diff_mode: DiffMode::Unified,
            show_full_context: false,
            curriculum_rail_open: true,
            curriculum_rail_width: CURRICULUM_RAIL_DEFAULT_W,
            constrained_rail_cap: None,
            files_pane_open: true,
            files_pane_width: TUTORIAL_FILES_PANE_DEFAULT_W,
            resizing_pane: None,
            last_resized_pane: None,
            checks_drawer_open: false,
            sidebar_collapsed,
            diff_state,
            tree_state,
            file_filter_input,
            last_tree_paths: None,
            last_diff_signature: None,
            pending_diff_target: None,
            nav_back: VecDeque::new(),
            nav_forward: VecDeque::new(),
            guided_diffs: HashMap::new(),
            expanded_hints: HashSet::new(),
            expanded_code_refs: HashSet::new(),
            explorer_selection: HashMap::new(),
            show_diagram_code: HashSet::new(),
            qa_status_filter: CommentStatusFilter::All,
            mermaid_plugin: MermaidMarkdownPlugin::new(),
            overview_scroll_handle: ScrollHandle::new(),
            guided_scroll_handle: ScrollHandle::new(),
            worker_status: pb::WorkerPresenceStatus::Offline,
            workers: 0,
            replying_comment_id: 0,
            watch_stream_state: WatchStreamState::Connecting,
            stream_had_initial_state: false,
            stream_interrupted: false,
            watch_subscription: None,
            watch_pump_task: None,
            last_notified_status: None,
            overview_composer,
            step_composer,
            step_drafts: HashMap::new(),
            inline_composer: None,
            reply_composers: HashMap::new(),
            focus_handle: cx.focus_handle(),
            _subscriptions: vec![filter_sub, overview_sub, step_sub, tree_obs, diff_obs],
        };

        if connected {
            view.reload(window, cx);
            view.start_watch_events(window, cx);
        }
        view
    }

    pub fn tutorial_id(&self) -> &str {
        &self.tutorial_id
    }

    /// Returns the loaded tutorial title for window breadcrumbs when available.
    pub fn tutorial_title(&self) -> Option<&str> {
        self.detail.as_ref().map(|d| d.tutorial.title.as_str())
    }

    pub fn selection(&self) -> TutorialSelection {
        self.selection
    }

    pub fn code_mode(&self) -> TutorialCodeMode {
        self.code_mode
    }

    pub fn build_mode(&self) -> bool {
        self.build_mode
    }

    pub(super) fn is_step_revealed(&self, step_index: i32) -> bool {
        !self.build_mode || self.revealed_steps.contains(&step_index)
    }

    pub(super) fn cached_step_files(&self, step_index: i32) -> Option<&Vec<TutorialFile>> {
        self.step_files_cache.peek(&StepFileCacheKey {
            tutorial_id: self.tutorial_id.clone(),
            step_index,
        })
    }

    pub(super) fn is_step_files_loading(&self, step_index: i32) -> bool {
        self.step_files_tasks.contains_key(&StepFileCacheKey {
            tutorial_id: self.tutorial_id.clone(),
            step_index,
        })
    }

    pub(super) fn step_files_error(&self, step_index: i32) -> Option<&str> {
        self.step_files_errors
            .get(&StepFileCacheKey {
                tutorial_id: self.tutorial_id.clone(),
                step_index,
            })
            .map(String::as_str)
    }

    pub(super) fn step_file_metas<'a>(
        &self,
        detail: &'a TutorialDetailData,
        step_index: i32,
    ) -> Vec<&'a TutorialFileMeta> {
        detail
            .files_meta
            .iter()
            .filter(|m| m.step_index == step_index)
            .collect()
    }

    /// Returns true while any overview, step, inline, or thread reply draft holds unsent text.
    pub fn has_unsent_drafts(&self, cx: &App) -> bool {
        if !self.overview_composer.read(cx).value().trim().is_empty()
            || !self.step_composer.read(cx).value().trim().is_empty()
            || self.step_drafts.values().any(|d| !d.trim().is_empty())
        {
            return true;
        }
        if self
            .inline_composer
            .as_ref()
            .is_some_and(|c| !c.input.read(cx).value().trim().is_empty())
        {
            return true;
        }
        self.reply_composers.values().any(|entry| {
            entry.open_slot.is_some() && !entry.input.read(cx).value().trim().is_empty()
        })
    }

    fn clear_step_file_state(&mut self) {
        self.step_files_generation = self.step_files_generation.wrapping_add(1);
        self.step_files_cache = BoundedLru::new(STEP_CACHE_CAPACITY);
        self.step_files_tasks.clear();
        self.step_files_errors.clear();
        self.guided_diffs.clear();
        self.last_diff_signature = None;
    }

    /// Updates connection state when switching endpoints and reloads detail + stream when connected.
    pub fn reset_for_connection(
        &mut self,
        connected: bool,
        clear_drafts: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.load_generation = self.load_generation.wrapping_add(1);
        self.load_task = None;
        self.action_task = None;
        self.archive_task = None;
        self.debounced_refresh_task = None;
        self.watch_subscription = None;
        self.watch_pump_task = None;
        self.clear_step_file_state();
        self.last_tree_paths = None;
        let history_changed = !self.nav_back.is_empty() || !self.nav_forward.is_empty();
        self.nav_back.clear();
        self.nav_forward.clear();
        self.resizing_pane = None;
        self.pending_diff_target = None;
        self.overview_scroll_handle.set_offset(Point::default());
        self.guided_scroll_handle.set_offset(Point::default());
        if clear_drafts {
            self.step_drafts.clear();
            self.step_composer
                .update(cx, |s, cx| s.set_value("", window, cx));
            self.overview_composer
                .update(cx, |s, cx| s.set_value("", window, cx));
            self.inline_composer = None;
            self.reply_composers.clear();
        }
        self.detail = None;
        self.error = None;
        self.loading = false;
        self.busy = false;
        self.downloading_archive = false;
        self.connected = connected;
        if history_changed {
            cx.emit(TutorialDetailEvent::NavHistoryChanged);
        }
        if connected {
            self.reload(window, cx);
            self.start_watch_events(window, cx);
        } else {
            cx.notify();
        }
    }

    /// Drops the live stream and clears active requests when a connection attempt fails.
    pub fn disconnect_for_connection(&mut self, cx: &mut Context<Self>) {
        self.load_generation = self.load_generation.wrapping_add(1);
        self.step_files_generation = self.step_files_generation.wrapping_add(1);
        self.load_task = None;
        self.action_task = None;
        self.archive_task = None;
        self.debounced_refresh_task = None;
        self.step_files_tasks.clear();
        self.watch_subscription = None;
        self.watch_pump_task = None;
        let history_changed = !self.nav_back.is_empty() || !self.nav_forward.is_empty();
        self.nav_back.clear();
        self.nav_forward.clear();
        self.resizing_pane = None;
        self.pending_diff_target = None;
        self.connected = false;
        self.loading = false;
        self.busy = false;
        self.downloading_archive = false;
        self.stream_interrupted = true;
        self.watch_stream_state = WatchStreamState::Reconnecting("disconnected".to_string());
        if history_changed {
            cx.emit(TutorialDetailEvent::NavHistoryChanged);
        }
        cx.notify();
    }

    /// Restarts the per-tutorial `WatchTutorialEvents` gRPC subscription cleanly.
    pub fn reconnect_watch_stream(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.connected {
            return;
        }
        self.stream_interrupted = true;
        self.start_watch_events(window, cx);
        cx.notify();
    }

    /// Reloads full tutorial metadata, steps, notes, and Q&A threads while preserving open drafts.
    pub fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.load_generation = self.load_generation.wrapping_add(1);
        let generation = self.load_generation;
        if !self.connected {
            self.loading = false;
            self.load_task = None;
            cx.notify();
            return;
        }

        let call = cx
            .global::<GrpcClient>()
            .get_tutorial(self.tutorial_id.clone());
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
                    Ok(data) => this.apply_loaded_detail(data, window, cx),
                    Err(err) => {
                        this.error = Some(err.to_string());
                        cx.notify();
                    }
                }
            });
        }));
    }

    fn showing_step_code_panes(&self) -> bool {
        matches!(self.selection, TutorialSelection::Step(_))
            && self.code_mode != TutorialCodeMode::Guided
    }

    /// Updates whether the shell navigation rail is collapsed for viewport pane clamping.
    pub fn set_sidebar_collapsed(&mut self, collapsed: bool, cx: &mut Context<Self>) {
        if self.sidebar_collapsed == collapsed {
            return;
        }
        self.sidebar_collapsed = collapsed;
        cx.notify();
    }

    pub(super) fn content_pane_budget(&self, window: &Window) -> f32 {
        let sidebar_w = if self.sidebar_collapsed {
            Metrics::SIDEBAR_COLLAPSED_W
        } else {
            Metrics::SIDEBAR_W
        };
        (f32::from(window.viewport_size().width) - sidebar_w - Metrics::PANEL_INSET - 2.0).max(0.0)
    }

    pub(super) fn effective_pane_layout(&self, window: &Window) -> TutorialPaneLayout {
        let budget = self.content_pane_budget(window);
        let mut show_files = self.showing_step_code_panes() && self.files_pane_open;
        let mut show_rail = self.curriculum_rail_open;
        let mut show_drawer = self.showing_step_code_panes() && self.checks_drawer_open;

        // Temporarily hide panes in order: files_pane -> curriculum_rail -> checks_drawer.
        if min_required_pane_budget(show_rail, show_files, show_drawer) > budget && show_files {
            show_files = false;
        }
        if min_required_pane_budget(show_rail, show_files, show_drawer) > budget && show_rail {
            show_rail = false;
        }
        if min_required_pane_budget(show_rail, show_files, show_drawer) > budget && show_drawer {
            show_drawer = false;
        }

        let drawer_w = if show_drawer {
            TUTORIAL_CHECKS_DRAWER_W
        } else {
            0.0
        };
        let side_budget = (budget - TUTORIAL_MIN_CENTER_CODE_W - drawer_w).max(0.0);

        let mut rail = show_rail.then(|| {
            self.curriculum_rail_width
                .clamp(CURRICULUM_RAIL_MIN_W, CURRICULUM_RAIL_MAX_W)
        });
        let mut files = show_files.then(|| {
            self.files_pane_width
                .clamp(TUTORIAL_FILES_PANE_MIN_W, TUTORIAL_FILES_PANE_MAX_W)
        });
        if let (Some(rail_w), Some(files_w)) = (rail.as_mut(), files.as_mut()) {
            if let Some(cap) = self.constrained_rail_cap {
                let max_rail = (cap.rail_width + (side_budget - cap.side_budget).max(0.0))
                    .clamp(CURRICULUM_RAIL_MIN_W, CURRICULUM_RAIL_MAX_W);
                *rail_w = (*rail_w).min(max_rail);
            }
            let overflow = (*rail_w + *files_w - side_budget).max(0.0);
            if overflow > 0.0 {
                if self.last_resized_pane == Some(TutorialResizeTarget::FilesPane) {
                    let rail_shrink = (*rail_w - CURRICULUM_RAIL_MIN_W).min(overflow);
                    *rail_w -= rail_shrink;
                    let files_shrink =
                        (*files_w - TUTORIAL_FILES_PANE_MIN_W).min(overflow - rail_shrink);
                    *files_w -= files_shrink;
                } else {
                    let files_shrink = (*files_w - TUTORIAL_FILES_PANE_MIN_W).min(overflow);
                    *files_w -= files_shrink;
                    let rail_shrink =
                        (*rail_w - CURRICULUM_RAIL_MIN_W).min(overflow - files_shrink);
                    *rail_w -= rail_shrink;
                }
            }
        } else if let Some(rail_w) = rail.as_mut() {
            *rail_w = (*rail_w).clamp(
                CURRICULUM_RAIL_MIN_W,
                side_budget.clamp(CURRICULUM_RAIL_MIN_W, CURRICULUM_RAIL_MAX_W),
            );
        } else if let Some(files_w) = files.as_mut() {
            *files_w = (*files_w).clamp(
                TUTORIAL_FILES_PANE_MIN_W,
                side_budget.clamp(TUTORIAL_FILES_PANE_MIN_W, TUTORIAL_FILES_PANE_MAX_W),
            );
        }

        TutorialPaneLayout {
            curriculum_rail: rail,
            files_pane: files,
            show_checks_drawer: show_drawer,
            side_budget,
        }
    }

    fn is_rail_cap_expired(&self, cap: ConstrainedRailCap, layout: &TutorialPaneLayout) -> bool {
        if layout.curriculum_rail.is_none() || layout.files_pane.is_none() {
            return true;
        }
        let preferred_rail = self
            .curriculum_rail_width
            .clamp(CURRICULUM_RAIL_MIN_W, CURRICULUM_RAIL_MAX_W);
        let max_rail = (cap.rail_width + (layout.side_budget - cap.side_budget).max(0.0))
            .clamp(CURRICULUM_RAIL_MIN_W, CURRICULUM_RAIL_MAX_W);
        max_rail + 0.5 >= preferred_rail
    }

    fn prune_expired_rail_cap(&mut self, window: &Window) {
        let active_files_lock = self
            .resizing_pane
            .filter(|r| r.target == TutorialResizeTarget::FilesPane)
            .and_then(|r| r.locked_rail);
        if self.constrained_rail_cap.is_none() && active_files_lock.is_none() {
            return;
        }
        let layout = self.effective_pane_layout(window);
        if let Some(cap) = self.constrained_rail_cap
            && self.is_rail_cap_expired(cap, &layout)
        {
            self.constrained_rail_cap = None;
        }
        if let Some(lock) = active_files_lock
            && self.is_rail_cap_expired(lock, &layout)
            && let Some(resize) = self.resizing_pane.as_mut()
        {
            resize.locked_rail = None;
        }
    }

    fn set_selection(
        &mut self,
        next: TutorialSelection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.selection == next {
            return;
        }
        if let TutorialSelection::Step(prev_step) = self.selection {
            let current_draft = self.step_composer.read(cx).value().to_string();
            if current_draft.trim().is_empty() {
                self.step_drafts.remove(&prev_step);
            } else {
                self.step_drafts.insert(prev_step, current_draft);
            }
        }
        self.resizing_pane = None;
        self.selection = next;
        let restored = match next {
            TutorialSelection::Step(next_step) => {
                self.step_drafts.remove(&next_step).unwrap_or_default()
            }
            TutorialSelection::Overview => String::new(),
        };
        if self.step_composer.read(cx).value().as_ref() != restored {
            self.step_composer
                .update(cx, |input, cx| input.set_value(restored, window, cx));
        }
    }

    pub(super) fn apply_loaded_detail(
        &mut self,
        data: TutorialDetailData,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.last_notified_status = Some(data.tutorial.status);
        if data.worker_online && self.worker_status == pb::WorkerPresenceStatus::Offline {
            self.worker_status = pb::WorkerPresenceStatus::Online;
        }
        if let TutorialSelection::Step(step_idx) = self.selection
            && !data.steps.iter().any(|s| s.step_index == step_idx)
        {
            self.set_selection(TutorialSelection::Overview, window, cx);
            self.inline_composer = None;
            self.pending_diff_target = None;
            self.selected_file_path = None;
            self.last_diff_signature = None;
            self.last_tree_paths = None;
            self.diff_state.update(cx, |state, cx| {
                state.set_files(Vec::new(), cx);
            });
            self.tree_state.update(cx, |tree, cx| {
                tree.set_items(Vec::new(), cx);
            });
        }
        self.step_drafts
            .retain(|step_idx, _| data.steps.iter().any(|s| s.step_index == *step_idx));
        self.reply_composers.retain(|comment_id, _| {
            data.comments.iter().any(|t| {
                t.root.id == *comment_id
                    && (t.root.step_index <= 0
                        || data.steps.iter().any(|s| s.step_index == t.root.step_index))
            })
        });
        let step_exists = |sel: TutorialSelection| match sel {
            TutorialSelection::Overview => true,
            TutorialSelection::Step(idx) => data.steps.iter().any(|s| s.step_index == idx),
        };
        let back_len = self.nav_back.len();
        let forward_len = self.nav_forward.len();
        self.nav_back.retain(|cp| step_exists(cp.selection));
        self.nav_forward.retain(|cp| step_exists(cp.selection));
        let history_changed =
            self.nav_back.len() != back_len || self.nav_forward.len() != forward_len;
        self.detail = Some(data);
        self.error = None;

        if let TutorialSelection::Step(step_idx) = self.selection {
            self.ensure_step_files_loaded(step_idx, window, cx);
        }
        self.sync_step_views(window, cx);
        if history_changed {
            cx.emit(TutorialDetailEvent::NavHistoryChanged);
        }
        cx.notify();
    }

    fn ensure_step_files_loaded(
        &mut self,
        step_index: i32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.connected {
            return;
        }
        let key = StepFileCacheKey {
            tutorial_id: self.tutorial_id.clone(),
            step_index,
        };
        if self.step_files_cache.get(&key).is_some() || self.step_files_tasks.contains_key(&key) {
            return;
        }
        let generation = self.step_files_generation;
        self.step_files_errors.remove(&key);
        let call = cx
            .global::<GrpcClient>()
            .get_tutorial_step_files(self.tutorial_id.clone(), step_index);
        let key_for_task = key.clone();
        let task = cx.spawn_in(window, async move |view, cx| {
            let outcome = call.recv().await;
            let _ = view.update_in(cx, |this, window, cx| {
                if this.step_files_generation != generation {
                    return;
                }
                this.step_files_tasks.remove(&key_for_task);
                match outcome {
                    Ok(files) => {
                        this.step_files_errors.remove(&key_for_task);
                        this.step_files_cache.insert(key_for_task, files);
                        this.sync_step_views(window, cx);
                    }
                    Err(err) => {
                        this.step_files_errors.insert(key_for_task, err.to_string());
                    }
                }
                cx.notify();
            });
        });
        self.step_files_tasks.insert(key, task);
    }

    pub(super) fn reload_step_files(
        &mut self,
        step_index: i32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = StepFileCacheKey {
            tutorial_id: self.tutorial_id.clone(),
            step_index,
        };
        self.step_files_errors.remove(&key);
        self.step_files_tasks.remove(&key);
        self.ensure_step_files_loaded(step_index, window, cx);
        cx.notify();
    }

    pub(super) fn expected_diff_signature(&self, selected_path: Option<&str>) -> Option<String> {
        let TutorialSelection::Step(step_index) = self.selection else {
            return None;
        };
        let path = selected_path.or(self.selected_file_path.as_deref())?;
        match self.code_mode {
            TutorialCodeMode::Diff => Some(format!("diff:{step_index}:{path}")),
            TutorialCodeMode::Full => Some(format!("full:{step_index}:{path}")),
            TutorialCodeMode::Guided => None,
        }
    }

    pub(super) fn active_diff_is_synced(&self, selected_path: Option<&str>) -> bool {
        self.expected_diff_signature(selected_path)
            .is_some_and(|sig| self.last_diff_signature.as_deref() == Some(sig.as_str()))
    }

    pub(super) fn is_step_diff_ready(
        &self,
        step_index: i32,
        selected_path: Option<&str>,
        cx: &App,
    ) -> bool {
        let key = StepFileCacheKey {
            tutorial_id: self.tutorial_id.clone(),
            step_index,
        };
        let build_hidden = self.build_mode && !self.revealed_steps.contains(&step_index);
        let sel = selected_path.or(self.selected_file_path.as_deref());
        self.selection == TutorialSelection::Step(step_index)
            && !build_hidden
            && !self.step_files_errors.contains_key(&key)
            && sel.is_some_and(|p| {
                self.step_files_cache
                    .peek(&key)
                    .is_some_and(|files| files.iter().any(|f| f.path == p))
            })
            && self.active_diff_is_synced(sel)
            && !self.diff_state.read(cx).files().is_empty()
    }

    fn capture_nav_checkpoint(&self, cx: &App) -> TutorialJumpCheckpoint {
        // #925: Capture live diff scroll only when diff_state holds the active step signature.
        let diff_target = if let Some(pending) = self.pending_diff_target.clone() {
            pending
        } else if self.active_diff_is_synced(None) {
            if let Some(anchor) = self.diff_state.read(cx).top_visible_anchor() {
                TutorialDiffCheckpointTarget::TopAnchor(anchor)
            } else {
                TutorialDiffCheckpointTarget::ScrollOffset(self.diff_state.read(cx).scroll_top())
            }
        } else {
            TutorialDiffCheckpointTarget::ScrollOffset(ListOffset::default())
        };
        TutorialJumpCheckpoint {
            selection: self.selection,
            code_mode: self.code_mode,
            selected_file_path: self.selected_file_path.clone(),
            file_filter: self.file_filter_input.read(cx).value().to_string(),
            checks_drawer_open: self.checks_drawer_open,
            overview_scroll_offset: self.overview_scroll_handle.offset(),
            guided_scroll_offset: self.guided_scroll_handle.offset(),
            diff_target,
        }
    }

    fn push_nav_checkpoint(&mut self, cx: &mut Context<Self>) {
        let cp = self.capture_nav_checkpoint(cx);
        push_bounded_checkpoint(&mut self.nav_back, cp);
        self.nav_forward.clear();
        cx.emit(TutorialDetailEvent::NavHistoryChanged);
    }

    fn has_unsent_inline_draft(&self, cx: &App) -> bool {
        self.inline_composer
            .as_ref()
            .is_some_and(|c| !c.input.read(cx).value().trim().is_empty())
    }

    fn apply_restored_nav_checkpoint(
        &mut self,
        cp: TutorialJumpCheckpoint,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let valid_selection = match cp.selection {
            TutorialSelection::Overview => TutorialSelection::Overview,
            TutorialSelection::Step(step_idx) => {
                if self
                    .detail
                    .as_ref()
                    .is_some_and(|d| d.steps.iter().any(|s| s.step_index == step_idx))
                {
                    TutorialSelection::Step(step_idx)
                } else {
                    TutorialSelection::Overview
                }
            }
        };
        self.set_selection(valid_selection, window, cx);
        self.code_mode = cp.code_mode;
        self.selected_file_path = cp.selected_file_path;
        if self.file_filter_input.read(cx).value().as_ref() != cp.file_filter {
            self.file_filter_input.update(cx, |input, cx| {
                input.set_value(cp.file_filter, window, cx);
            });
        }
        self.checks_drawer_open = cp.checks_drawer_open;
        self.resizing_pane = None;
        self.inline_composer = None;
        self.last_diff_signature = None;
        self.last_tree_paths = None;
        let restore_diff = matches!(self.selection, TutorialSelection::Step(_))
            && self.code_mode != TutorialCodeMode::Guided;
        self.pending_diff_target = restore_diff.then_some(cp.diff_target);
        self.overview_scroll_handle
            .set_offset(cp.overview_scroll_offset);
        self.guided_scroll_handle
            .set_offset(cp.guided_scroll_offset);
        if let TutorialSelection::Step(step_index) = self.selection {
            self.ensure_step_files_loaded(step_index, window, cx);
        }
        self.sync_step_views(window, cx);
        cx.emit(TutorialDetailEvent::NavHistoryChanged);
        cx.notify();
    }

    fn step_history(
        &mut self,
        dir: HistoryStepDirection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let has_target = match dir {
            HistoryStepDirection::Back => !self.nav_back.is_empty(),
            HistoryStepDirection::Forward => !self.nav_forward.is_empty(),
        };
        if !has_target {
            return false;
        }
        if self.has_unsent_inline_draft(cx) {
            let weak: WeakEntity<Self> = cx.entity().downgrade();
            window.open_alert_dialog(cx, move |alert: AlertDialog, _, _| {
                let weak = weak.clone();
                alert
                    .confirm()
                    .title("Discard unsent inline question?")
                    .description("Navigating away discards your unsent inline question draft.")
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
        let current = self.capture_nav_checkpoint(cx);
        let Some(target) =
            commit_history_step(dir, &mut self.nav_back, &mut self.nav_forward, current)
        else {
            return false;
        };
        self.apply_restored_nav_checkpoint(target, window, cx);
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

    pub fn select_overview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.selection == TutorialSelection::Overview {
            return;
        }
        self.push_nav_checkpoint(cx);
        self.set_selection(TutorialSelection::Overview, window, cx);
        self.inline_composer = None;
        self.last_diff_signature = None;
        self.pending_diff_target = None;
        self.sync_step_views(window, cx);
        cx.notify();
    }

    pub fn select_step(&mut self, step_index: i32, window: &mut Window, cx: &mut Context<Self>) {
        self.select_step_inner(step_index, true, window, cx);
    }

    fn select_step_inner(
        &mut self,
        step_index: i32,
        record: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let next = TutorialSelection::Step(step_index);
        if self.selection != next {
            if record {
                self.push_nav_checkpoint(cx);
            }
            self.set_selection(next, window, cx);
            self.inline_composer = None;
            self.selected_file_path = None;
            self.last_diff_signature = None;
            self.last_tree_paths = None;
            self.pending_diff_target = None;
        }
        self.ensure_step_files_loaded(step_index, window, cx);
        self.sync_step_views(window, cx);
        cx.notify();
    }

    pub fn step_prev(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(detail) = &self.detail else {
            return;
        };
        match self.selection {
            TutorialSelection::Overview => {}
            TutorialSelection::Step(cur) => {
                let prev = detail
                    .steps
                    .iter()
                    .rev()
                    .find(|s| s.step_index < cur)
                    .map(|s| s.step_index);
                match prev {
                    Some(idx) => self.select_step(idx, window, cx),
                    None => self.select_overview(window, cx),
                }
            }
        }
    }

    pub fn step_next(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(detail) = &self.detail else {
            return;
        };
        let next = match self.selection {
            TutorialSelection::Overview => detail.steps.first().map(|s| s.step_index),
            TutorialSelection::Step(cur) => detail
                .steps
                .iter()
                .find(|s| s.step_index > cur)
                .map(|s| s.step_index),
        };
        if let Some(idx) = next {
            self.select_step(idx, window, cx);
        }
    }

    pub fn set_code_mode(
        &mut self,
        mode: TutorialCodeMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !matches!(self.selection, TutorialSelection::Step(_)) || self.code_mode == mode {
            return;
        }
        self.push_nav_checkpoint(cx);
        self.resizing_pane = None;
        self.code_mode = mode;
        self.inline_composer = None;
        self.last_diff_signature = None;
        self.pending_diff_target = None;
        self.sync_step_views(window, cx);
        cx.notify();
    }

    pub fn toggle_build_mode(&mut self, cx: &mut Context<Self>) {
        self.build_mode = !self.build_mode;
        self.inline_composer = None;
        cx.notify();
    }

    pub(super) fn toggle_step_revealed(
        &mut self,
        step_index: i32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.revealed_steps.remove(&step_index) {
            self.revealed_steps.insert(step_index);
        }
        self.sync_step_views(window, cx);
        cx.notify();
    }

    pub(super) fn set_diff_mode(&mut self, mode: DiffMode, cx: &mut Context<Self>) {
        if self.diff_mode == mode {
            return;
        }
        self.diff_mode = mode;
        self.diff_state.update(cx, |s, cx| s.set_mode(mode, cx));
        cx.notify();
    }

    pub(super) fn toggle_full_context(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_full_context = !self.show_full_context;
        self.sync_step_views(window, cx);
        cx.notify();
    }

    pub(super) fn toggle_curriculum_rail(&mut self, window: &Window, cx: &mut Context<Self>) {
        let layout = self.effective_pane_layout(window);
        if layout.curriculum_rail.is_some() {
            self.curriculum_rail_open = false;
            if self
                .resizing_pane
                .is_some_and(|r| r.target == TutorialResizeTarget::CurriculumRail)
            {
                self.resizing_pane = None;
            }
            cx.notify();
            return;
        }
        let budget = self.content_pane_budget(window);
        if min_required_pane_budget(true, false, false) > budget {
            return;
        }
        self.curriculum_rail_open = true;
        let step_code = self.showing_step_code_panes();
        // Close Checks drawer before hiding Files pane when opening the curriculum rail (#892).
        if min_required_pane_budget(
            true,
            step_code && self.files_pane_open,
            step_code && self.checks_drawer_open,
        ) > budget
        {
            self.checks_drawer_open = false;
        }
        if min_required_pane_budget(
            true,
            step_code && self.files_pane_open,
            step_code && self.checks_drawer_open,
        ) > budget
        {
            self.files_pane_open = false;
            if self
                .resizing_pane
                .is_some_and(|r| r.target == TutorialResizeTarget::FilesPane)
            {
                self.resizing_pane = None;
            }
        }
        cx.notify();
    }

    pub(super) fn toggle_files_pane(&mut self, window: &Window, cx: &mut Context<Self>) {
        if !self.showing_step_code_panes() {
            return;
        }
        let layout = self.effective_pane_layout(window);
        if layout.files_pane.is_some() {
            self.files_pane_open = false;
            if self
                .resizing_pane
                .is_some_and(|r| r.target == TutorialResizeTarget::FilesPane)
            {
                self.resizing_pane = None;
            }
            cx.notify();
            return;
        }
        let budget = self.content_pane_budget(window);
        if min_required_pane_budget(false, true, false) > budget {
            return;
        }
        self.files_pane_open = true;
        if min_required_pane_budget(self.curriculum_rail_open, true, self.checks_drawer_open)
            > budget
        {
            self.checks_drawer_open = false;
        }
        if min_required_pane_budget(self.curriculum_rail_open, true, self.checks_drawer_open)
            > budget
        {
            self.curriculum_rail_open = false;
            if self
                .resizing_pane
                .is_some_and(|r| r.target == TutorialResizeTarget::CurriculumRail)
            {
                self.resizing_pane = None;
            }
        }
        cx.notify();
    }

    pub(super) fn toggle_checks_drawer(&mut self, window: &Window, cx: &mut Context<Self>) {
        if !self.showing_step_code_panes() {
            return;
        }
        let layout = self.effective_pane_layout(window);
        if layout.show_checks_drawer {
            self.checks_drawer_open = false;
            cx.notify();
            return;
        }
        let budget = self.content_pane_budget(window);
        if min_required_pane_budget(false, false, true) > budget {
            return;
        }
        self.checks_drawer_open = true;
        if min_required_pane_budget(self.curriculum_rail_open, self.files_pane_open, true) > budget
        {
            self.files_pane_open = false;
            if self
                .resizing_pane
                .is_some_and(|r| r.target == TutorialResizeTarget::FilesPane)
            {
                self.resizing_pane = None;
            }
        }
        if min_required_pane_budget(self.curriculum_rail_open, self.files_pane_open, true) > budget
        {
            self.curriculum_rail_open = false;
            if self
                .resizing_pane
                .is_some_and(|r| r.target == TutorialResizeTarget::CurriculumRail)
            {
                self.resizing_pane = None;
            }
        }
        cx.notify();
    }

    pub(super) fn select_file_by_path(
        &mut self,
        path: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.selected_file_path.as_deref() == Some(path) {
            return;
        }
        self.selected_file_path = Some(path.to_string());
        self.last_diff_signature = None;
        self.pending_diff_target = None;
        self.inline_composer = None;
        self.sync_step_views(window, cx);
        cx.notify();
    }

    fn reveal_file_in_filter(
        &mut self,
        file_path: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let query = self
            .file_filter_input
            .read(cx)
            .value()
            .trim()
            .to_ascii_lowercase();
        if !query.is_empty() && !file_path.to_ascii_lowercase().contains(&query) {
            self.file_filter_input
                .update(cx, |input, cx| input.set_value("", window, cx));
        }
    }

    pub(super) fn open_section_in_mode(
        &mut self,
        mode: TutorialCodeMode,
        file_path: &str,
        line: i32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.push_nav_checkpoint(cx);
        self.reveal_file_in_filter(file_path, window, cx);
        self.code_mode = mode;
        self.selected_file_path = Some(file_path.to_string());
        self.inline_composer = None;
        self.last_diff_signature = None;
        self.pending_diff_target = (line > 0).then(|| {
            TutorialDiffCheckpointTarget::PendingLine(DiffLinePosition::new(
                SharedString::from(file_path.to_string()),
                DiffSide::Modified,
                line as usize,
            ))
        });
        self.sync_step_views(window, cx);
        cx.notify();
    }

    pub(super) fn set_diagram_code_visible(
        &mut self,
        key: &str,
        show_code: bool,
        cx: &mut Context<Self>,
    ) {
        if show_code {
            self.show_diagram_code.insert(key.to_string());
        } else {
            self.show_diagram_code.remove(key);
        }
        cx.notify();
    }

    pub(super) fn select_explorer_item(
        &mut self,
        key: ExplorerKey,
        item_idx: usize,
        cx: &mut Context<Self>,
    ) {
        self.explorer_selection.insert(key, item_idx);
        cx.notify();
    }

    pub(super) fn toggle_hint(&mut self, key: String, cx: &mut Context<Self>) {
        if !self.expanded_hints.remove(&key) {
            self.expanded_hints.insert(key);
        }
        cx.notify();
    }

    pub(super) fn jump_to_comment_target(
        &mut self,
        comment: &TutorialComment,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if comment.file_path.is_empty() {
            if comment.step_index == 0 && comment.side == pb::CommentSide::General {
                self.select_overview(window, cx);
            } else {
                let will_change = self.selection != TutorialSelection::Step(comment.step_index)
                    || (self.code_mode != TutorialCodeMode::Guided && !self.checks_drawer_open);
                if will_change {
                    self.push_nav_checkpoint(cx);
                }
                if self.code_mode != TutorialCodeMode::Guided {
                    self.checks_drawer_open = true;
                }
                self.select_step_inner(comment.step_index, false, window, cx);
            }
            return;
        }
        self.jump_to_file_and_line(
            &comment.file_path,
            comment.start_line.max(1),
            Some(comment.step_index),
            Some(comment.side),
            window,
            cx,
        );
    }

    pub(super) fn jump_to_file_and_line(
        &mut self,
        file_path: &str,
        line: i32,
        preferred_step: Option<i32>,
        preferred_side: Option<pb::CommentSide>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(detail) = &self.detail else {
            return;
        };
        let target_step = preferred_step
            .filter(|idx| {
                detail
                    .files_meta
                    .iter()
                    .any(|f| f.step_index == *idx && f.path == file_path)
                    || detail
                        .steps
                        .iter()
                        .find(|s| s.step_index == *idx)
                        .is_some_and(|s| s.sections.iter().any(|sec| sec.file_path == file_path))
            })
            .or_else(|| {
                detail
                    .steps
                    .iter()
                    .find(|s| {
                        s.sections.iter().any(|sec| sec.file_path == file_path)
                            || detail
                                .files_meta
                                .iter()
                                .any(|f| f.step_index == s.step_index && f.path == file_path)
                    })
                    .map(|s| s.step_index)
            });

        if let Some(step_idx) = target_step {
            self.push_nav_checkpoint(cx);
            let next_mode = if preferred_side == Some(pb::CommentSide::Before) {
                TutorialCodeMode::Diff
            } else {
                TutorialCodeMode::Full
            };
            let diff_side = if next_mode == TutorialCodeMode::Diff {
                tutorial_comment_side_to_diff(preferred_side.unwrap_or(pb::CommentSide::After))
            } else {
                DiffSide::Modified
            };
            self.set_selection(TutorialSelection::Step(step_idx), window, cx);
            self.reveal_file_in_filter(file_path, window, cx);
            self.code_mode = next_mode;
            self.inline_composer = None;
            self.selected_file_path = Some(file_path.to_string());
            self.last_diff_signature = None;
            self.last_tree_paths = None;
            self.pending_diff_target = Some(TutorialDiffCheckpointTarget::PendingLine(
                DiffLinePosition::new(
                    SharedString::from(file_path.to_string()),
                    diff_side,
                    line.max(1) as usize,
                ),
            ));
            self.ensure_step_files_loaded(step_idx, window, cx);
            self.sync_step_views(window, cx);
            cx.notify();
            return;
        }

        if let Some(rev_id) = &detail.tutorial.review_id {
            cx.emit(TutorialDetailEvent::OpenReview {
                id: rev_id.clone(),
                file_path: Some(file_path.to_string()),
                line: (line > 0).then_some(line),
            });
            return;
        }

        push_toast(
            window,
            NotificationType::Info,
            format!("File {file_path} is not present in this tutorial."),
            cx,
        );
    }

    pub(super) fn sync_step_views(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(detail) = self.detail.clone() else {
            self.last_diff_signature = None;
            return;
        };
        let TutorialSelection::Step(step_index) = self.selection else {
            self.last_diff_signature = None;
            return;
        };

        let query = self
            .file_filter_input
            .read(cx)
            .value()
            .trim()
            .to_ascii_lowercase();
        let all_step_paths: Vec<String> = detail
            .files_meta
            .iter()
            .filter(|m| m.step_index == step_index)
            .map(|m| m.path.clone())
            .collect();
        let filtered_paths: Vec<String> = all_step_paths
            .iter()
            .filter(|p| query.is_empty() || p.to_ascii_lowercase().contains(&query))
            .cloned()
            .collect();

        if self
            .selected_file_path
            .as_deref()
            .is_none_or(|sel| !filtered_paths.iter().any(|p| p == sel))
        {
            self.selected_file_path = filtered_paths
                .first()
                .cloned()
                .or_else(|| all_step_paths.first().cloned());
        }

        let tree_changed = self.last_tree_paths.as_deref() != Some(filtered_paths.as_slice());
        let selected_tree_id = self
            .selected_file_path
            .as_ref()
            .map(|p| SharedString::from(format!("file:{p}")));
        if tree_changed || selected_tree_id.is_some() {
            let items = tree_changed.then(|| build_tutorial_file_tree_items(&filtered_paths));
            self.tree_state.update(cx, |tree, cx| {
                if let Some(items) = items {
                    tree.set_items(items, cx);
                }
                if let Some(ref id) = selected_tree_id {
                    if tree_changed {
                        tree.reveal_item(id, ScrollStrategy::Center, cx);
                    }
                    if let Some(ix) = tree.index_of(id) {
                        tree.set_selected_index(Some(ix), cx);
                    }
                }
            });
            if tree_changed {
                self.last_tree_paths = Some(filtered_paths);
            }
        }

        let step_files = self.step_files_cache.peek(&StepFileCacheKey {
            tutorial_id: self.tutorial_id.clone(),
            step_index,
        });

        if self.code_mode == TutorialCodeMode::Guided {
            self.last_diff_signature = None;
            if let (Some(step), Some(files)) = (
                detail.steps.iter().find(|s| s.step_index == step_index),
                step_files,
            ) {
                let mut covered = HashSet::new();
                for (idx, sec) in step.sections.iter().enumerate() {
                    if sec.file_path.is_empty() {
                        continue;
                    }
                    covered.insert(sec.file_path.clone());
                    let sec_key = if sec.id.is_empty() {
                        format!("idx-{idx}")
                    } else {
                        sec.id.clone()
                    };
                    let key = GuidedDiffKey {
                        step_index,
                        section_key: sec_key,
                        start_line: sec.start_line,
                        end_line: sec.end_line,
                    };
                    if !self.guided_diffs.contains_key(&key)
                        && let Some(file) = files.iter().find(|f| f.path == sec.file_path)
                        && let Some(df) =
                            build_excerpt_file_for_tutorial(file, sec.start_line, sec.end_line)
                    {
                        let line_count = df.source_lines().count();
                        let state = cx.new(|cx| DiffState::new(vec![df], cx));
                        let _subscription = cx.observe(&state, |_, _, cx| cx.notify());
                        self.guided_diffs.insert(
                            key,
                            CachedGuidedDiff {
                                diff_state: state,
                                line_count,
                                _subscription,
                            },
                        );
                    }
                }
                for (idx, file) in files
                    .iter()
                    .filter(|f| !covered.contains(&f.path))
                    .enumerate()
                {
                    let key = GuidedDiffKey {
                        step_index,
                        section_key: format!("unref-{idx}-{}", file.path),
                        start_line: 0,
                        end_line: 0,
                    };
                    if !self.guided_diffs.contains_key(&key)
                        && let Some(df) = build_excerpt_file_for_tutorial(file, 0, 0)
                    {
                        let line_count = df.source_lines().count();
                        let state = cx.new(|cx| DiffState::new(vec![df], cx));
                        let _subscription = cx.observe(&state, |_, _, cx| cx.notify());
                        self.guided_diffs.insert(
                            key,
                            CachedGuidedDiff {
                                diff_state: state,
                                line_count,
                                _subscription,
                            },
                        );
                    }
                }
            }
            return;
        }

        let Some(selected_path) = self.selected_file_path.as_deref() else {
            self.last_diff_signature = None;
            if step_files.is_some() {
                self.pending_diff_target = None;
            }
            return;
        };
        let Some(file) =
            step_files.and_then(|files| files.iter().find(|f| f.path == selected_path))
        else {
            self.last_diff_signature = None;
            if step_files.is_some() {
                self.pending_diff_target = None;
            }
            return;
        };

        let Some(mode_sig) = self.expected_diff_signature(Some(selected_path)) else {
            return;
        };
        let context_lines = if self.code_mode == TutorialCodeMode::Diff && !self.show_full_context {
            Some(3)
        } else {
            None
        };
        let files_changed = self.last_diff_signature.as_deref() != Some(mode_sig.as_str());
        let diff_file = if files_changed {
            match self.code_mode {
                TutorialCodeMode::Diff => build_diff_from_tutorial(file),
                TutorialCodeMode::Full => build_full_file_for_tutorial(file),
                TutorialCodeMode::Guided => None,
            }
        } else {
            None
        };

        let pending_target = self.pending_diff_target.clone();
        let mut clear_pending_target = false;
        let target_mode = match self.code_mode {
            TutorialCodeMode::Diff => self.diff_mode,
            TutorialCodeMode::Full | TutorialCodeMode::Guided => DiffMode::Unified,
        };

        self.diff_state.update(cx, |state, cx| {
            if files_changed {
                let files = diff_file.into_iter().collect::<Vec<_>>();
                state.set_files(files, cx);
            }
            if state.mode() != target_mode {
                state.set_mode(target_mode, cx);
            }
            if state.context_lines() != context_lines {
                state.set_context_lines(context_lines, cx);
            }
            match pending_target.as_ref() {
                Some(TutorialDiffCheckpointTarget::PendingLine(pos)) => {
                    if state.has_line(pos) {
                        state.scroll_to_line(pos.clone(), cx);
                    } else if state.files().iter().any(|f| f.path() == pos.path()) {
                        state.scroll_to_file(pos.path().as_ref(), cx);
                    }
                    // Step files are loaded, so consume PendingLine even when the target is absent (#912).
                    clear_pending_target = true;
                }
                Some(TutorialDiffCheckpointTarget::TopAnchor(anchor)) => {
                    if !state.files().is_empty() {
                        let _ = state.restore_top_anchor(anchor, true, cx);
                    }
                    clear_pending_target = true;
                }
                Some(TutorialDiffCheckpointTarget::ScrollOffset(scroll_top)) => {
                    if !state.files().is_empty() {
                        state.restore_scroll_top(*scroll_top, cx);
                    }
                    clear_pending_target = true;
                }
                None => {}
            }
        });
        if files_changed {
            self.last_diff_signature = Some(mode_sig);
        }
        if clear_pending_target {
            self.pending_diff_target = None;
        }
    }

    pub(super) fn toggle_step_completed(
        &mut self,
        step_index: i32,
        completed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        let call = cx.global::<GrpcClient>().set_tutorial_step_completed(
            self.tutorial_id.clone(),
            step_index,
            completed,
        );
        self.busy = true;
        cx.notify();

        self.action_task = Some(cx.spawn_in(window, async move |view, cx| {
            let outcome = call.recv().await;
            let _ = view.update_in(cx, |this, window, cx| {
                this.busy = false;
                this.action_task = None;
                match outcome {
                    Ok(updated_step) => {
                        if let Some(d) = &mut this.detail
                            && let Some(step) = d
                                .steps
                                .iter_mut()
                                .find(|s| s.step_index == updated_step.step_index)
                        {
                            step.completed = updated_step.completed;
                        }
                    }
                    Err(err) => {
                        push_toast(
                            window,
                            NotificationType::Error,
                            format!("Step update failed: {err}"),
                            cx,
                        );
                    }
                }
                cx.notify();
            });
        }));
    }

    pub(super) fn retry_tutorial(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let call = cx
            .global::<GrpcClient>()
            .retry_tutorial(self.tutorial_id.clone());
        self.busy = true;
        cx.notify();

        self.action_task = Some(cx.spawn_in(window, async move |view, cx| {
            let outcome = call.recv().await;
            let _ = view.update_in(cx, |this, window, cx| {
                this.busy = false;
                this.action_task = None;
                match outcome {
                    Ok(rec) => {
                        if let Some(d) = &mut this.detail {
                            patch_tutorial_summary(&mut d.tutorial, &rec);
                        }
                        push_toast(window, NotificationType::Success, "Tutorial requeued.", cx);
                    }
                    Err(err) => {
                        push_toast(
                            window,
                            NotificationType::Error,
                            format!("Retry failed: {err}"),
                            cx,
                        );
                    }
                }
                cx.notify();
            });
        }));
    }

    pub(super) fn cancel_tutorial(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let call = cx
            .global::<GrpcClient>()
            .cancel_tutorial(self.tutorial_id.clone());
        self.busy = true;
        cx.notify();

        self.action_task = Some(cx.spawn_in(window, async move |view, cx| {
            let outcome = call.recv().await;
            let _ = view.update_in(cx, |this, window, cx| {
                this.busy = false;
                this.action_task = None;
                match outcome {
                    Ok(rec) => {
                        if let Some(d) = &mut this.detail {
                            patch_tutorial_summary(&mut d.tutorial, &rec);
                        }
                        push_toast(window, NotificationType::Info, "Tutorial cancelled.", cx);
                    }
                    Err(err) => {
                        push_toast(
                            window,
                            NotificationType::Error,
                            format!("Cancel failed: {err}"),
                            cx,
                        );
                    }
                }
                cx.notify();
            });
        }));
    }

    pub(super) fn open_delete_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let weak = cx.entity().downgrade();
        let title = self
            .detail
            .as_ref()
            .map(|d| d.tutorial.title.clone())
            .unwrap_or_else(|| self.tutorial_id.clone());
        window.open_alert_dialog(cx, move |alert: AlertDialog, _, _| {
            let weak = weak.clone();
            alert
                .confirm()
                .title("Delete tutorial?")
                .description(format!(
                    "Delete '{title}' and all steps, notes, and Q&A threads? This action cannot be undone."
                ))
                .ok_text("Delete")
                .ok_variant(ButtonVariant::Danger)
                .cancel_text("Cancel")
                .on_ok(move |_, window, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.delete_tutorial_confirmed(window, cx);
                    });
                    true
                })
        });
    }

    fn delete_tutorial_confirmed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let call = cx
            .global::<GrpcClient>()
            .delete_tutorial(self.tutorial_id.clone());
        self.busy = true;
        cx.notify();

        self.action_task = Some(cx.spawn_in(window, async move |view, cx| {
            let outcome = call.recv().await;
            let _ = view.update_in(cx, |this, window, cx| {
                this.busy = false;
                this.action_task = None;
                match outcome {
                    Ok(_) => {
                        push_toast(window, NotificationType::Success, "Tutorial deleted.", cx);
                        cx.emit(TutorialDetailEvent::Deleted);
                    }
                    Err(err) => {
                        push_toast(
                            window,
                            NotificationType::Error,
                            format!("Delete failed: {err}"),
                            cx,
                        );
                    }
                }
                cx.notify();
            });
        }));
    }

    pub(super) fn prompt_and_download_archive(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.downloading_archive || self.busy {
            return;
        }
        let Some(detail) = &self.detail else {
            return;
        };
        let slug = slugify_filename_part(&detail.tutorial.title);
        let (step_opt, suggested) = match self.selection {
            TutorialSelection::Step(idx) => (Some(idx), format!("{slug}-step-{idx}.tar.gz")),
            TutorialSelection::Overview => (None, format!("{slug}.tar.gz")),
        };
        let dir = default_export_directory();
        let rx = cx.prompt_for_new_path(&dir, Some(&suggested));
        self.downloading_archive = true;
        cx.notify();

        self.archive_task = Some(cx.spawn_in(window, async move |view, cx| {
            let picked = rx.await;
            let _ = view.update_in(cx, |this, window, cx| match picked {
                Ok(Ok(Some(dest))) => this.start_archive_download(step_opt, dest, window, cx),
                Ok(Ok(None)) => {
                    this.downloading_archive = false;
                    this.archive_task = None;
                    cx.notify();
                }
                Ok(Err(err)) => {
                    this.downloading_archive = false;
                    this.archive_task = None;
                    push_toast(
                        window,
                        NotificationType::Error,
                        format!("Save dialog failed: {err:#}"),
                        cx,
                    );
                    cx.notify();
                }
                Err(_) => {
                    this.downloading_archive = false;
                    this.archive_task = None;
                    push_toast(
                        window,
                        NotificationType::Warning,
                        "Save dialog cancelled.",
                        cx,
                    );
                    cx.notify();
                }
            });
        }));
    }

    fn start_archive_download(
        &mut self,
        step_index: Option<i32>,
        destination: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let call = cx.global::<GrpcClient>().download_tutorial_archive_to_path(
            self.tutorial_id.clone(),
            step_index,
            destination,
        );
        self.archive_task = Some(cx.spawn_in(window, async move |view, cx| {
            let outcome = call.recv().await;
            let _ = view.update_in(cx, |this, window, cx| {
                this.downloading_archive = false;
                this.archive_task = None;
                match outcome {
                    Ok(info) => {
                        push_toast(
                            window,
                            NotificationType::Success,
                            format!(
                                "Saved {} ({} bytes) to {}",
                                info.filename,
                                info.bytes_written,
                                info.path.display()
                            ),
                            cx,
                        );
                    }
                    Err(err) => {
                        push_toast(
                            window,
                            NotificationType::Error,
                            format!("Archive export failed: {err}"),
                            cx,
                        );
                    }
                }
                cx.notify();
            });
        }));
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn open_inline_composer(
        &mut self,
        step_index: i32,
        range: &DiffLineRange,
        target_key: String,
        slice_min_line: i32,
        slice_max_line: i32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if range.side() != range.end_side() {
            push_toast(
                window,
                NotificationType::Warning,
                "Select lines on a single side to ask an inline question.",
                cx,
            );
            return;
        }
        let file_path = range.path().to_string();
        let side = match self.code_mode {
            TutorialCodeMode::Diff => match range.side() {
                DiffSide::Original => pb::CommentSide::Before,
                DiffSide::Modified => pb::CommentSide::After,
            },
            TutorialCodeMode::Guided | TutorialCodeMode::Full => pb::CommentSide::File,
        };
        let mut start_line = range.start().min(range.end()).max(1) as i32;
        let mut end_line = range.start().max(range.end()).max(1) as i32;
        if slice_max_line > 0 {
            let lo = slice_min_line.max(1);
            let hi = slice_max_line.max(lo);
            start_line = start_line.clamp(lo, hi);
            end_line = end_line.clamp(start_line, hi);
        }
        let code_snippet = self
            .cached_step_files(step_index)
            .and_then(|files| files.iter().find(|f| f.path == file_path))
            .map(|f| extract_tutorial_code_snippet(f, side, start_line, end_line))
            .unwrap_or_default();

        let sel = InlineSelection {
            step_index,
            file_path,
            side,
            start_line,
            end_line,
            code_snippet,
            target_key,
        };

        if self
            .inline_composer
            .as_ref()
            .is_some_and(|c| !c.input.read(cx).value().trim().is_empty())
        {
            let weak: WeakEntity<Self> = cx.entity().downgrade();
            window.open_alert_dialog(cx, move |alert: AlertDialog, _, _| {
                let weak = weak.clone();
                let sel_clone = sel.clone();
                alert
                    .confirm()
                    .title("Discard unsent inline question?")
                    .description("Opening a new line composer discards your current inline draft.")
                    .ok_text("Discard")
                    .ok_variant(ButtonVariant::Danger)
                    .cancel_text("Keep editing")
                    .on_ok(move |_, window, cx| {
                        let sel = sel_clone.clone();
                        let _ = weak.update(cx, |this, cx| {
                            this.open_inline_composer_confirmed(sel, window, cx);
                        });
                        true
                    })
            });
            return;
        }
        self.open_inline_composer_confirmed(sel, window, cx);
    }

    fn open_inline_composer_confirmed(
        &mut self,
        sel: InlineSelection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder("Ask about these lines...")
                .auto_grow(2, 6)
        });
        input.update(cx, |state, cx| state.focus(window, cx));
        let sub = cx.subscribe_in(&input, window, |this, _, event: &InputEvent, window, cx| {
            if matches!(
                event,
                InputEvent::PressEnter {
                    secondary: true,
                    ..
                }
            ) {
                this.submit_inline_question(window, cx);
            }
        });
        self.inline_composer = Some(TutorialInlineComposerState {
            step_index: sel.step_index,
            file_path: sel.file_path,
            side: sel.side,
            start_line: sel.start_line,
            end_line: sel.end_line,
            code_snippet: sel.code_snippet,
            target_key: sel.target_key,
            input,
            _sub: sub,
        });
        cx.notify();
    }

    pub(super) fn cancel_inline_composer(&mut self, cx: &mut Context<Self>) {
        self.inline_composer = None;
        cx.notify();
    }

    pub(super) fn submit_inline_question(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(composer) = &self.inline_composer else {
            return;
        };
        let body = composer.input.read(cx).value().trim().to_string();
        if body.is_empty() {
            return;
        }
        let input_req = CreateTutorialCommentInput {
            tutorial_id: self.tutorial_id.clone(),
            step_index: composer.step_index,
            parent_id: None,
            file_path: composer.file_path.clone(),
            side: composer.side,
            start_line: composer.start_line,
            end_line: composer.end_line,
            code_snippet: composer.code_snippet.clone(),
            body,
        };
        let call = cx.global::<GrpcClient>().create_tutorial_comment(input_req);
        self.busy = true;
        cx.notify();

        self.action_task = Some(cx.spawn_in(window, async move |view, cx| {
            let outcome = call.recv().await;
            let _ = view.update_in(cx, |this, window, cx| {
                this.busy = false;
                this.action_task = None;
                match outcome {
                    Ok(comment) => {
                        this.inline_composer = None;
                        this.upsert_root_comment(comment);
                    }
                    Err(err) => {
                        push_toast(
                            window,
                            NotificationType::Error,
                            format!("Failed to post question: {err}"),
                            cx,
                        );
                    }
                }
                cx.notify();
            });
        }));
    }

    pub(super) fn submit_general_question(
        &mut self,
        step_index: i32,
        is_overview: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        let composer = if is_overview {
            &self.overview_composer
        } else {
            &self.step_composer
        };
        let submitted = composer.read(cx).value().trim().to_string();
        if submitted.is_empty() {
            return;
        }
        let call = cx
            .global::<GrpcClient>()
            .create_tutorial_comment(CreateTutorialCommentInput {
                tutorial_id: self.tutorial_id.clone(),
                step_index: if is_overview { 0 } else { step_index },
                parent_id: None,
                file_path: String::new(),
                side: pb::CommentSide::General,
                start_line: 0,
                end_line: 0,
                code_snippet: String::new(),
                body: submitted.clone(),
            });
        self.busy = true;
        cx.notify();

        self.action_task = Some(cx.spawn_in(window, async move |view, cx| {
            let outcome = call.recv().await;
            let _ = view.update_in(cx, |this, window, cx| {
                this.busy = false;
                this.action_task = None;
                match outcome {
                    Ok(comment) => {
                        if is_overview {
                            if this.overview_composer.read(cx).value().trim() == submitted {
                                this.overview_composer
                                    .update(cx, |s, cx| s.set_value("", window, cx));
                            }
                        } else if this.selection == TutorialSelection::Step(step_index) {
                            if this.step_composer.read(cx).value().trim() == submitted {
                                this.step_composer
                                    .update(cx, |s, cx| s.set_value("", window, cx));
                                this.step_drafts.remove(&step_index);
                            }
                        } else if this
                            .step_drafts
                            .get(&step_index)
                            .is_some_and(|d| d.trim() == submitted)
                        {
                            this.step_drafts.remove(&step_index);
                        }
                        this.upsert_root_comment(comment);
                    }
                    Err(err) => {
                        push_toast(
                            window,
                            NotificationType::Error,
                            format!("Failed to post question: {err}"),
                            cx,
                        );
                    }
                }
                cx.notify();
            });
        }));
    }

    pub(super) fn open_reply_composer(
        &mut self,
        comment_id: i64,
        slot: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(existing) = self.reply_composers.get_mut(&comment_id) {
            existing.open_slot = Some(slot);
            existing.input.update(cx, |s, cx| s.focus(window, cx));
            cx.notify();
            return;
        }
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder("Write a reply...")
                .auto_grow(2, 6)
        });
        input.update(cx, |s, cx| s.focus(window, cx));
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
                    this.submit_reply(comment_id, window, cx);
                }
            },
        );
        self.reply_composers.insert(
            comment_id,
            TutorialThreadComposerEntry {
                input,
                open_slot: Some(slot),
                _sub: sub,
            },
        );
        cx.notify();
    }

    pub(super) fn close_reply_composer(&mut self, comment_id: i64, cx: &mut Context<Self>) {
        if let Some(entry) = self.reply_composers.get_mut(&comment_id) {
            entry.open_slot = None;
        }
        cx.notify();
    }

    pub(super) fn submit_reply(
        &mut self,
        comment_id: i64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        let Some(entry) = self.reply_composers.get(&comment_id) else {
            return;
        };
        let submitted = entry.input.read(cx).value().trim().to_string();
        if submitted.is_empty() {
            return;
        }
        let step_index = self
            .detail
            .as_ref()
            .and_then(|d| {
                d.comments
                    .iter()
                    .find(|t| t.root.id == comment_id)
                    .map(|t| t.root.step_index)
            })
            .unwrap_or(0);

        let call = cx
            .global::<GrpcClient>()
            .create_tutorial_comment(CreateTutorialCommentInput {
                tutorial_id: self.tutorial_id.clone(),
                step_index,
                parent_id: Some(comment_id),
                file_path: String::new(),
                side: pb::CommentSide::General,
                start_line: 0,
                end_line: 0,
                code_snippet: String::new(),
                body: submitted.clone(),
            });
        self.busy = true;
        cx.notify();

        self.action_task = Some(cx.spawn_in(window, async move |view, cx| {
            let outcome = call.recv().await;
            let _ = view.update_in(cx, |this, window, cx| {
                this.busy = false;
                this.action_task = None;
                match outcome {
                    Ok(reply) => {
                        if let Some(entry) = this.reply_composers.get_mut(&comment_id) {
                            if entry.input.read(cx).value().trim() == submitted {
                                entry.input.update(cx, |s, cx| s.set_value("", window, cx));
                            }
                            entry.open_slot = None;
                        }
                        this.apply_reply_comment(reply, Some(pb::CommentStatus::Open));
                    }
                    Err(err) => {
                        push_toast(
                            window,
                            NotificationType::Error,
                            format!("Reply failed: {err}"),
                            cx,
                        );
                    }
                }
                cx.notify();
            });
        }));
    }

    pub(super) fn update_comment_status(
        &mut self,
        comment_id: i64,
        status: pb::CommentStatus,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        let call = cx.global::<GrpcClient>().update_tutorial_comment_status(
            self.tutorial_id.clone(),
            comment_id,
            status,
        );
        self.busy = true;
        cx.notify();

        self.action_task = Some(cx.spawn_in(window, async move |view, cx| {
            let outcome = call.recv().await;
            let _ = view.update_in(cx, |this, window, cx| {
                this.busy = false;
                this.action_task = None;
                match outcome {
                    Ok(updated) => this.apply_comment_status(updated.id, updated.status),
                    Err(err) => {
                        push_toast(
                            window,
                            NotificationType::Error,
                            format!("Comment status update failed: {err}"),
                            cx,
                        );
                    }
                }
                cx.notify();
            });
        }));
    }

    fn upsert_root_comment(&mut self, comment: TutorialComment) {
        let Some(detail) = &mut self.detail else {
            return;
        };
        if !detail.comments.iter().any(|t| t.root.id == comment.id) {
            detail.comments.push(TutorialCommentThread {
                root: comment,
                replies: Vec::new(),
            });
        }
    }

    fn apply_reply_comment(
        &mut self,
        reply: TutorialComment,
        thread_status: Option<pb::CommentStatus>,
    ) {
        let Some(detail) = &mut self.detail else {
            return;
        };
        let target_parent = reply.parent_id.unwrap_or(reply.id);
        let next_status = thread_status
            .filter(|s| *s != pb::CommentStatus::Unspecified)
            .or_else(|| (reply.status != pb::CommentStatus::Unspecified).then_some(reply.status));

        if let Some(thread) = detail
            .comments
            .iter_mut()
            .find(|t| t.root.id == target_parent)
        {
            if !thread.replies.iter().any(|r| r.id == reply.id) {
                thread.replies.push(reply);
            }
            if let Some(st) = next_status {
                thread.root.status = st;
                for rep in &mut thread.replies {
                    rep.status = st;
                }
            }
        }
    }

    fn apply_comment_status(&mut self, comment_id: i64, status: pb::CommentStatus) {
        let Some(detail) = &mut self.detail else {
            return;
        };
        if let Some(thread) = detail.comments.iter_mut().find(|t| t.root.id == comment_id) {
            thread.root.status = status;
            for rep in &mut thread.replies {
                rep.status = status;
            }
        }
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
            .watch_tutorial_events(self.tutorial_id.clone());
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

    fn schedule_debounced_refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.debounced_refresh_task = Some(cx.spawn_in(window, async move |view, cx| {
            cx.background_executor().timer(WATCH_REFRESH_DEBOUNCE).await;
            let _ = view.update_in(cx, |this, window, cx| {
                this.debounced_refresh_task = None;
                this.reload(window, cx);
            });
        }));
    }

    pub(super) fn handle_watch_stream_event(
        &mut self,
        stream_event: StreamEvent<TutorialStreamItem>,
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
            StreamEvent::Failed(err) => {
                self.watch_stream_state = WatchStreamState::Reconnecting(err.to_string());
                cx.notify();
            }
            StreamEvent::Item(TutorialStreamItem::InitialState(init)) => {
                let is_reconnect = self.stream_had_initial_state || self.stream_interrupted;
                self.stream_had_initial_state = true;
                self.stream_interrupted = false;
                self.watch_stream_state = WatchStreamState::Connected;

                if init.worker_status != pb::WorkerPresenceStatus::Unspecified {
                    self.worker_status = init.worker_status;
                }
                self.workers = init.workers;
                self.replying_comment_id = init.replying_comment_id;

                let mut needs_refresh = is_reconnect
                    || (self.detail.is_none() && self.error.is_some() && !self.loading);
                if let Some(d) = &mut self.detail {
                    d.worker_online = matches!(
                        self.worker_status,
                        pb::WorkerPresenceStatus::Online | pb::WorkerPresenceStatus::Replying
                    ) || self.workers > 0;
                    if init.status != pb::TutorialStatus::Unspecified
                        && d.tutorial.status != init.status
                    {
                        d.tutorial.status = init.status;
                        needs_refresh = true;
                    }
                }
                if needs_refresh {
                    self.schedule_debounced_refresh(window, cx);
                }
                cx.notify();
            }
            StreamEvent::Item(TutorialStreamItem::Event(ev)) => {
                self.apply_tutorial_event(*ev, window, cx);
            }
        }
    }

    fn apply_tutorial_event(
        &mut self,
        ev: TutorialEventDelta,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if ev.worker_status != pb::WorkerPresenceStatus::Unspecified {
            self.worker_status = ev.worker_status;
            self.workers = ev.workers;
            self.replying_comment_id = ev.replying_comment_id;
            if let Some(d) = &mut self.detail {
                d.worker_online = matches!(
                    ev.worker_status,
                    pb::WorkerPresenceStatus::Online | pb::WorkerPresenceStatus::Replying
                ) || ev.workers > 0;
            }
        }

        let prev_status = self.detail.as_ref().map(|d| d.tutorial.status);
        if let Some(summary) = &ev.tutorial_summary
            && let Some(d) = &mut self.detail
        {
            patch_tutorial_summary(&mut d.tutorial, &summary.tutorial);
        }

        match ev.event.as_str() {
            "presence" => {}
            "step.completed" => {
                if let (Some(step_idx), Some(done)) = (ev.step_index, ev.completed)
                    && let Some(d) = &mut self.detail
                    && let Some(step) = d.steps.iter_mut().find(|s| s.step_index == step_idx)
                {
                    step.completed = done;
                }
            }
            "tutorial.comment.created" => {
                if let Some(comment) = ev.comment {
                    self.upsert_root_comment(comment);
                }
            }
            "comment.replied" => {
                if let Some(comment) = ev.comment {
                    let is_agent = comment.author == pb::CommentAuthor::Agent;
                    let body_preview: String = comment.body.chars().take(140).collect();
                    let next_status = (ev.comment_status != pb::CommentStatus::Unspecified)
                        .then_some(ev.comment_status)
                        .or_else(|| {
                            (comment.status != pb::CommentStatus::Unspecified)
                                .then_some(comment.status)
                        });
                    self.apply_reply_comment(comment, next_status);
                    if is_agent {
                        let title = self
                            .detail
                            .as_ref()
                            .map_or_else(|| self.tutorial_id.clone(), |d| d.tutorial.title.clone());
                        cx.show_system_notification(SystemNotification {
                            tag: tutorial_notification_tag(&self.tutorial_id, "comment").into(),
                            title: SharedString::from(format!("Worker replied on {title}")),
                            body: SharedString::from(body_preview),
                            actions: Vec::new(),
                        });
                    }
                }
            }
            "comment.status" => {
                if let Some(comment) = ev.comment {
                    let effective = if ev.comment_status != pb::CommentStatus::Unspecified {
                        ev.comment_status
                    } else {
                        comment.status
                    };
                    self.apply_comment_status(comment.id, effective);
                }
            }
            "tutorial.deleted" => {
                push_toast(
                    window,
                    NotificationType::Info,
                    "This tutorial was deleted.",
                    cx,
                );
                cx.emit(TutorialDetailEvent::Deleted);
                return;
            }
            "tutorial.steps" => {
                self.clear_step_file_state();
                self.schedule_debounced_refresh(window, cx);
            }
            "tutorial.status" | "tutorial.requested" | "tutorial.cancelled" => {
                if let Some(d) = &mut self.detail {
                    if ev.status != pb::TutorialStatus::Unspecified {
                        d.tutorial.status = ev.status;
                    }
                    if !ev.status_message.is_empty() {
                        d.tutorial.status_message = ev.status_message.clone();
                    } else if ev.status == pb::TutorialStatus::Ready {
                        d.tutorial.status_message.clear();
                    }
                    if !ev.error_message.is_empty() {
                        d.tutorial.error_message = ev.error_message.clone();
                    } else if matches!(
                        ev.status,
                        pb::TutorialStatus::Ready
                            | pb::TutorialStatus::Requested
                            | pb::TutorialStatus::Generating
                            | pb::TutorialStatus::Cancelled
                    ) {
                        d.tutorial.error_message.clear();
                    }
                }

                if ev.status == pb::TutorialStatus::Ready
                    && prev_status != Some(pb::TutorialStatus::Ready)
                {
                    self.clear_step_file_state();
                    self.schedule_debounced_refresh(window, cx);
                    if self.last_notified_status != Some(pb::TutorialStatus::Ready) {
                        self.last_notified_status = Some(pb::TutorialStatus::Ready);
                        let title = self
                            .detail
                            .as_ref()
                            .map_or_else(|| self.tutorial_id.clone(), |d| d.tutorial.title.clone());
                        cx.show_system_notification(SystemNotification {
                            tag: tutorial_notification_tag(&self.tutorial_id, "ready").into(),
                            title: SharedString::from("Tutorial ready"),
                            body: SharedString::from(format!("{title} is ready to explore.")),
                            actions: Vec::new(),
                        });
                    }
                }
            }
            _ => {}
        }

        cx.notify();
    }
}

impl Render for TutorialDetailView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = ThemePalette::for_mode(cx.theme().mode);

        if let Some(detail) = self.detail.clone() {
            self.prune_expired_rail_cap(window);
            let main_content = match self.selection {
                TutorialSelection::Overview => {
                    self.render_overview_page(&detail, palette, window, cx)
                }
                TutorialSelection::Step(step_idx) => {
                    if let Some(step) = detail.steps.iter().find(|s| s.step_index == step_idx) {
                        self.render_step_page(&detail, step, palette, window, cx)
                    } else {
                        self.render_overview_page(&detail, palette, window, cx)
                    }
                }
            };

            let view_move = cx.entity();
            let view_up = cx.entity();
            let view_rail_start = cx.entity();
            let view_rail_reset = cx.entity();
            let pane_layout = self.effective_pane_layout(window);
            let curriculum_rail_w = pane_layout.curriculum_rail;
            let any_dragging = self.resizing_pane.is_some();
            let rail_dragging = self
                .resizing_pane
                .is_some_and(|r| r.target == TutorialResizeTarget::CurriculumRail);

            return v_flex()
                .id("tut-detail-root")
                .key_context(TUTORIAL_DETAIL_CONTEXT)
                .track_focus(&self.focus_handle)
                .child(pane_resize_capture_layer(
                    any_dragging,
                    move |ev, window, cx| {
                        if view_move.read(cx).resizing_pane.is_none() {
                            return false;
                        }
                        view_move.update(cx, |this, cx| {
                            let Some(resize) = this.resizing_pane else {
                                return false;
                            };
                            let layout = this.effective_pane_layout(window);
                            let effective_locked_cap = (resize.target
                                == TutorialResizeTarget::FilesPane)
                                .then(|| {
                                    layout.curriculum_rail.map(|curr| {
                                        let rail_width = match resize.locked_rail {
                                            Some(locked) => {
                                                let adjusted = (locked.rail_width
                                                    + (layout.side_budget - locked.side_budget)
                                                        .max(0.0))
                                                .clamp(
                                                    CURRICULUM_RAIL_MIN_W,
                                                    CURRICULUM_RAIL_MAX_W,
                                                );
                                                curr.min(adjusted)
                                            }
                                            None => curr,
                                        };
                                        ConstrainedRailCap {
                                            rail_width,
                                            side_budget: layout.side_budget,
                                        }
                                    })
                                })
                                .flatten();
                            let (mut width, min_w, hard_max_w, peer_min_w) = match resize.target {
                                TutorialResizeTarget::CurriculumRail => {
                                    let Some(current_w) = layout.curriculum_rail else {
                                        this.resizing_pane = None;
                                        cx.notify();
                                        return false;
                                    };
                                    let peer_min = if layout.files_pane.is_some() {
                                        TUTORIAL_FILES_PANE_MIN_W
                                    } else {
                                        0.0
                                    };
                                    (
                                        current_w,
                                        CURRICULUM_RAIL_MIN_W,
                                        CURRICULUM_RAIL_MAX_W,
                                        peer_min,
                                    )
                                }
                                TutorialResizeTarget::FilesPane => {
                                    let Some(current_w) = layout.files_pane else {
                                        this.resizing_pane = None;
                                        cx.notify();
                                        return false;
                                    };
                                    // #922 / #950 / #990: Clamp locked rail cap against current budget.
                                    let peer_min =
                                        effective_locked_cap.map_or(0.0, |cap| cap.rail_width);
                                    (
                                        current_w,
                                        TUTORIAL_FILES_PANE_MIN_W,
                                        TUTORIAL_FILES_PANE_MAX_W,
                                        peer_min,
                                    )
                                }
                            };
                            let side_budget = layout.side_budget;
                            let max_w = (side_budget - peer_min_w).clamp(min_w, hard_max_w);
                            let mut drag_opt = Some(resize.drag);
                            match update_pane_resize_drag(
                                &mut drag_opt,
                                &mut width,
                                ev,
                                min_w,
                                max_w,
                                false,
                            ) {
                                PaneResizeUpdate::Resized => {
                                    match resize.target {
                                        TutorialResizeTarget::CurriculumRail => {
                                            this.curriculum_rail_width = width;
                                            this.constrained_rail_cap = None;
                                        }
                                        TutorialResizeTarget::FilesPane => {
                                            // #961 / #990: Keep preferred curriculum_rail_width intact via transient cap.
                                            this.constrained_rail_cap = effective_locked_cap
                                                .filter(|cap| {
                                                    cap.rail_width + 0.5
                                                        < this.curriculum_rail_width
                                                });
                                            this.files_pane_width = width;
                                        }
                                    }
                                    this.last_resized_pane = Some(resize.target);
                                    this.resizing_pane = drag_opt.map(|drag| TutorialPaneResize {
                                        target: resize.target,
                                        drag,
                                        locked_rail: effective_locked_cap,
                                    });
                                    cx.notify();
                                }
                                PaneResizeUpdate::Ended => {
                                    this.resizing_pane = None;
                                    cx.notify();
                                }
                                PaneResizeUpdate::Unchanged => {}
                            }
                            true
                        })
                    },
                    move |_, cx| {
                        if view_up.read(cx).resizing_pane.is_none() {
                            return false;
                        }
                        view_up.update(cx, |this, cx| {
                            if this.resizing_pane.take().is_some() {
                                cx.notify();
                                true
                            } else {
                                false
                            }
                        })
                    },
                ))
                .on_action(cx.listener(|this, _: &PrevTutorialStep, window, cx| {
                    this.step_prev(window, cx);
                }))
                .on_action(cx.listener(|this, _: &NextTutorialStep, window, cx| {
                    this.step_next(window, cx);
                }))
                .on_action(cx.listener(|this, _: &ToggleBuildMode, _, cx| {
                    this.toggle_build_mode(cx);
                }))
                .on_action(cx.listener(|this, _: &TutorialModeGuided, window, cx| {
                    this.set_code_mode(TutorialCodeMode::Guided, window, cx);
                }))
                .on_action(cx.listener(|this, _: &TutorialModeDiff, window, cx| {
                    this.set_code_mode(TutorialCodeMode::Diff, window, cx);
                }))
                .on_action(cx.listener(|this, _: &TutorialModeFull, window, cx| {
                    this.set_code_mode(TutorialCodeMode::Full, window, cx);
                }))
                .size_full()
                .min_h_0()
                .overflow_hidden()
                .child(self.render_workbench_header(&detail, palette, window, cx))
                .child(
                    h_flex()
                        .relative()
                        .flex_1()
                        .min_w_0()
                        .min_h_0()
                        .w_full()
                        .overflow_hidden()
                        .when_some(curriculum_rail_w, |el, rail_w| {
                            el.child(self.render_step_rail(&detail, rail_w, palette, cx))
                        })
                        .child(main_content)
                        .when_some(curriculum_rail_w, |el, rail_w| {
                            el.child(vertical_resize_handle(
                                "tut-curriculum-resize-handle",
                                ResizeHandleAnchor::Left(rail_w),
                                rail_dragging,
                                palette,
                                move |start_x, window, cx| {
                                    view_rail_start.update(cx, |this, cx| {
                                        let layout = this.effective_pane_layout(window);
                                        let effective_w = layout
                                            .curriculum_rail
                                            .unwrap_or(this.curriculum_rail_width);
                                        this.resizing_pane = Some(TutorialPaneResize {
                                            target: TutorialResizeTarget::CurriculumRail,
                                            drag: PaneResizeDrag {
                                                start_x,
                                                start_width: effective_w,
                                            },
                                            locked_rail: None,
                                        });
                                        cx.notify();
                                    });
                                },
                                move |_, cx| {
                                    view_rail_reset.update(cx, |this, cx| {
                                        this.curriculum_rail_width = CURRICULUM_RAIL_DEFAULT_W;
                                        this.constrained_rail_cap = None;
                                        this.last_resized_pane =
                                            Some(TutorialResizeTarget::CurriculumRail);
                                        if this.resizing_pane.is_some_and(|r| {
                                            r.target == TutorialResizeTarget::CurriculumRail
                                        }) {
                                            this.resizing_pane = None;
                                        }
                                        cx.notify();
                                    });
                                },
                            ))
                        }),
                );
        }

        if let Some(err) = &self.error {
            let view = cx.entity();
            return v_flex()
                .id("tut-detail-error")
                .track_focus(&self.focus_handle)
                .size_full()
                .min_w_0()
                .p(px(Metrics::PAGE_EDGE))
                .child(div().w_full().child(error_panel(
                    "tut-detail-error-panel",
                    err.clone(),
                    palette,
                    Some(Box::new(move |window, cx| {
                        view.update(cx, |this, cx| this.reload(window, cx));
                    })),
                )));
        }

        v_flex()
            .id("tut-detail-loading")
            .track_focus(&self.focus_handle)
            .size_full()
            .min_w_0()
            .p(px(Metrics::PAGE_EDGE))
            .child(
                div()
                    .w_full()
                    .child(surface_card(palette).child(empty_state(
                        if self.connected {
                            IconName::Loader
                        } else {
                            IconName::WifiOff
                        },
                        if self.connected {
                            "Loading tutorial"
                        } else {
                            "Not connected"
                        },
                        if self.connected {
                            "Loading tutorial workbench..."
                        } else {
                            "Connect to a server in Settings to open tutorials."
                        },
                        None,
                        palette,
                    ))),
            )
    }
}
