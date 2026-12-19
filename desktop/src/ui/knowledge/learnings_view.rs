use std::collections::{BTreeSet, HashMap, HashSet};
use std::rc::Rc;
use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    Anchor, AnyElement, App, AppContext as _, Context, Entity, EventEmitter,
    InteractiveElement as _, IntoElement, ListAlignment, ListOffset, ListState, ParentElement as _,
    SharedString, Styled as _, Subscription, Task, Window, div, list, px,
};
use gpui_component::WindowExt as _;
use gpui_component::button::ButtonVariant;
use gpui_component::checkbox::Checkbox;
use gpui_component::dialog::AlertDialog;
use gpui_component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_component::notification::NotificationType;
use gpui_component::scroll::Scrollbar;
use gpui_component::{ActiveTheme as _, Disableable as _, Sizable as _, h_flex, v_flex};
use gpui_kit_assets::IconName;

use crate::api::{
    ApplyLearningMergeParams, DraftLearningMergeResult, GrpcClient, LearningItem,
    ListLearningsFilter, SaveLearningParams, SimilarLearningItem, format_csv_tokens,
    parse_csv_tokens, relative_time_label,
};
use crate::pb;
use crate::state::{
    AppRoute, WorkspaceLearningItem, WorkspaceState, WorkspaceStore, WorkspaceStoreGlobal,
};
use crate::theme::{MONO_FONT, ThemePalette, ToneStyle};
use crate::ui::kit::{
    ActionButtonSpec, ActionSize, ActionVariant, DropdownButtonSpec, Metrics, SegmentOption,
    SelectMenuOption, SelectMenuSpec, action_button, disclosure_button, empty_state, error_panel,
    markdown_view, neutral_badge, pane_header, segmented_control, select_menu, surface_card,
    tone_badge,
};
use crate::ui::mermaid::MermaidMarkdownPlugin;
use crate::ui::push_toast;
use crate::ui::review::badges::now_unix_secs;

use super::{
    LEARNING_CONTENT_SOFT_LIMIT, LanguageScopeFilter, MAX_MERGE_LEARNINGS, ProjectScopeFilter,
    collect_project_options, learning_category_label, learning_status_style,
    open_safe_markdown_link, render_language_scope_menu, render_project_scope_menu,
    resolve_scope_filter,
};

const LEARNINGS_LIST_LIMIT: i32 = 200;
const LIST_OVERDRAW_PX: f32 = 400.;
const QUERY_DEBOUNCE: Duration = Duration::from_millis(180);
const WORKSPACE_RELOAD_DEBOUNCE: Duration = Duration::from_millis(250);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LearningsListRow {
    Error,
    SaveWarning,
    ActivePanel,
    EmptyState,
    Card(usize),
}

/// Events emitted from `LearningsView` to `AppShell`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LearningsViewEvent {
    Navigate(AppRoute),
}

impl EventEmitter<LearningsViewEvent> for LearningsView {}

/// Status filter tabs on the Learnings workbench.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LearningStatusFilter {
    #[default]
    All,
    Candidate,
    Active,
    Promoted,
    Archived,
    Rejected,
}

impl LearningStatusFilter {
    pub const ALL: [Self; 6] = [
        Self::All,
        Self::Candidate,
        Self::Active,
        Self::Promoted,
        Self::Archived,
        Self::Rejected,
    ];

    /// Short tab label.
    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Candidate => "Candidate",
            Self::Active => "Active",
            Self::Promoted => "Promoted",
            Self::Archived => "Archived",
            Self::Rejected => "Rejected",
        }
    }

    pub fn index(self) -> usize {
        Self::ALL.iter().position(|opt| *opt == self).unwrap_or(0)
    }

    pub fn from_index(idx: usize) -> Self {
        Self::ALL.get(idx).copied().unwrap_or_default()
    }
}

/// Category filter selector for `ListLearnings`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LearningCategoryFilter {
    #[default]
    All,
    Engineering,
    Workflow,
    Style,
    Communication,
    Discussion,
}

impl LearningCategoryFilter {
    pub const ALL: [Self; 6] = [
        Self::All,
        Self::Engineering,
        Self::Workflow,
        Self::Style,
        Self::Communication,
        Self::Discussion,
    ];

    /// Display label for category filter menus.
    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All categories",
            Self::Engineering => "engineering",
            Self::Workflow => "workflow",
            Self::Style => "style",
            Self::Communication => "communication",
            Self::Discussion => "discussion",
        }
    }

    /// Maps filter option to protobuf `LearningCategory`.
    pub fn to_proto(self) -> pb::LearningCategory {
        match self {
            Self::All => pb::LearningCategory::Unspecified,
            Self::Engineering => pb::LearningCategory::Engineering,
            Self::Workflow => pb::LearningCategory::Workflow,
            Self::Style => pb::LearningCategory::Style,
            Self::Communication => pb::LearningCategory::Communication,
            Self::Discussion => pb::LearningCategory::Discussion,
        }
    }
}

const MUTABLE_LEARNING_CATEGORIES: [pb::LearningCategory; 5] = [
    pb::LearningCategory::Engineering,
    pb::LearningCategory::Workflow,
    pb::LearningCategory::Style,
    pb::LearningCategory::Communication,
    pb::LearningCategory::Discussion,
];

struct StatusFilterSpec {
    all_statuses: bool,
    status: pb::LearningStatus,
}

struct ActivePanelProps {
    title: &'static str,
    project: String,
    category: pb::LearningCategory,
    status: pb::LearningStatus,
    drafting: bool,
    loaded: bool,
    warnings: Vec<String>,
    source_ids: Vec<String>,
}

/// Builds a `ListLearningsFilter` aligned with backend `parseScopeFilter` and `all_statuses` rules.
pub fn build_list_learnings_filter(
    status: LearningStatusFilter,
    project: &ProjectScopeFilter,
    language: &LanguageScopeFilter,
    category: LearningCategoryFilter,
    query: &str,
) -> ListLearningsFilter {
    let scope = resolve_scope_filter(project, language);
    let status_spec = match status {
        LearningStatusFilter::All => StatusFilterSpec {
            all_statuses: true,
            status: pb::LearningStatus::Unspecified,
        },
        LearningStatusFilter::Candidate => StatusFilterSpec {
            all_statuses: false,
            status: pb::LearningStatus::Candidate,
        },
        LearningStatusFilter::Active => StatusFilterSpec {
            all_statuses: false,
            status: pb::LearningStatus::Active,
        },
        LearningStatusFilter::Promoted => StatusFilterSpec {
            all_statuses: false,
            status: pb::LearningStatus::Promoted,
        },
        LearningStatusFilter::Archived => StatusFilterSpec {
            all_statuses: false,
            status: pb::LearningStatus::Archived,
        },
        LearningStatusFilter::Rejected => StatusFilterSpec {
            all_statuses: false,
            status: pb::LearningStatus::Rejected,
        },
    };
    ListLearningsFilter {
        project: scope.project,
        include_general: scope.include_general,
        languages: scope.languages,
        languages_none: scope.languages_none,
        include_agnostic: scope.include_agnostic,
        category: category.to_proto(),
        status: status_spec.status,
        all_statuses: status_spec.all_statuses,
        q: query.trim().to_string(),
        limit: LEARNINGS_LIST_LIMIT,
        include_overlaps: true,
        include_facets: true,
    }
}

/// Toggles `id` inside `selected`, refusing additions beyond `max_items`.
pub fn toggle_merge_selection(selected: &mut Vec<String>, id: &str, max_items: usize) -> bool {
    if let Some(pos) = selected.iter().position(|existing| existing == id) {
        selected.remove(pos);
        return true;
    }
    if selected.len() >= max_items {
        return false;
    }
    selected.push(id.to_string());
    true
}

fn is_merge_eligible(status: pb::LearningStatus) -> bool {
    matches!(
        status,
        pb::LearningStatus::Candidate | pb::LearningStatus::Active
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ActiveLearningPanel {
    None,
    Create {
        project: String,
        category: pb::LearningCategory,
        status: pb::LearningStatus,
        initial_languages: String,
    },
    MergeDraft {
        source_ids: Vec<String>,
        project: String,
        category: pb::LearningCategory,
        status: pb::LearningStatus,
        warnings: Vec<String>,
        drafting: bool,
        loaded: bool,
    },
}

pub(crate) struct LearningFormInputs {
    pub(crate) id: Entity<InputState>,
    pub(crate) title: Entity<InputState>,
    pub(crate) languages: Entity<InputState>,
    pub(crate) content: Entity<TextareaState>,
    pub(crate) evidence: Entity<TextareaState>,
}

pub(crate) struct SaveWarningNotice {
    pub(crate) saved_id: String,
    pub(crate) warning: String,
    pub(crate) similar: Vec<SimilarLearningItem>,
}

#[derive(Clone, Default, PartialEq, Eq)]
struct LearningsWorkspaceSignature {
    candidate_learnings: Vec<WorkspaceLearningItem>,
    total_learnings: i64,
    latest_activity_seq: u64,
}

fn workspace_learnings_signature(state: &WorkspaceState) -> LearningsWorkspaceSignature {
    let latest_activity_seq = state
        .recent_activity
        .iter()
        .filter(|entry| entry.kind == pb::WorkspaceActivityKind::Learning)
        .map(|entry| entry.seq)
        .max()
        .unwrap_or(0);
    LearningsWorkspaceSignature {
        candidate_learnings: state.candidate_learnings.clone(),
        total_learnings: state.stats.as_ref().map(|s| s.learnings).unwrap_or(0),
        latest_activity_seq,
    }
}

/// Interactive Learnings curation, overlap inspection, and 2-step AI merge workbench.
pub struct LearningsView {
    pub(crate) status_filter: LearningStatusFilter,
    pub(crate) project_filter: ProjectScopeFilter,
    pub(crate) language_filter: LanguageScopeFilter,
    pub(crate) category_filter: LearningCategoryFilter,
    pub(crate) query: String,
    pub(crate) query_input: Entity<InputState>,
    learnings: Vec<LearningItem>,
    list_state: ListState,
    list_prefix_rows: Vec<LearningsListRow>,
    list_rows: Vec<LearningsListRow>,
    list_tail_len: usize,
    list_tail_is_empty: bool,
    pub(crate) overlaps: HashMap<String, Vec<SimilarLearningItem>>,
    known_projects: BTreeSet<String>,
    known_languages: BTreeSet<String>,
    expanded_evidence: HashSet<String>,
    selected_merge_ids: Vec<String>,
    pub(crate) editing_scope_id: Option<String>,
    pub(crate) editing_scope_project: String,
    pub(crate) scope_langs_input: Entity<InputState>,
    pub(crate) panel: ActiveLearningPanel,
    pub(crate) form_inputs: LearningFormInputs,
    pub(crate) save_warning: Option<SaveWarningNotice>,
    pub(crate) form_error: Option<String>,
    pub(crate) pending_item_tasks: HashMap<String, Task<()>>,
    pub(crate) loading: bool,
    pub(crate) busy: bool,
    pub(crate) error: Option<String>,
    connected: bool,
    is_active: bool,
    stale: bool,
    load_generation: u64,
    connection_generation: u64,
    last_ws_sig: LearningsWorkspaceSignature,
    mermaid_plugin: MermaidMarkdownPlugin,
    workspace_store: Option<Entity<WorkspaceStore>>,
    query_debounce_task: Option<Task<()>>,
    ws_debounce_task: Option<Task<()>>,
    load_task: Option<Task<()>>,
    draft_task: Option<Task<()>>,
    submit_task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl LearningsView {
    /// Initializes filters, forms, and live `WorkspaceStore` observation.
    pub fn new(connected: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let query_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Search rules by title, content, or ID...")
                .clean_on_escape()
        });
        let scope_langs_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("go, rust, typescript"));
        let form_inputs = LearningFormInputs {
            id: cx.new(|cx| InputState::new(window, cx).placeholder("optional-ascii-slug")),
            title: cx.new(|cx| InputState::new(window, cx).placeholder("Short rule summary...")),
            languages: cx.new(|cx| InputState::new(window, cx).placeholder("go, rust, sql")),
            content: cx.new(|cx| {
                TextareaState::new(window, cx)
                    .placeholder("Write concise engineering or workflow rule (Markdown)...")
                    .auto_grow(4, 12)
            }),
            evidence: cx.new(|cx| {
                TextareaState::new(window, cx)
                    .placeholder("Optional evidence, file paths, or user correction...")
                    .auto_grow(2, 6)
            }),
        };

        let query_sub = cx.subscribe(
            &query_input,
            |this, _, event: &InputEvent, cx| match event {
                InputEvent::PressEnter { .. } => this.apply_query_immediately(cx),
                InputEvent::Change => this.on_query_changed(cx),
                _ => {}
            },
        );
        let title_sub = cx.subscribe(&form_inputs.title, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        let content_sub = cx.subscribe(&form_inputs.content, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });

        let workspace_store = cx.try_global::<WorkspaceStoreGlobal>().map(|g| g.0.clone());
        let mut subscriptions = vec![query_sub, title_sub, content_sub];
        let mut known_projects = BTreeSet::new();
        let initial_sig = if let Some(ws) = &workspace_store {
            let state = &ws.read(cx).state;
            ingest_ws_projects(state, &mut known_projects);
            workspace_learnings_signature(state)
        } else {
            LearningsWorkspaceSignature::default()
        };
        if let Some(ws) = &workspace_store {
            subscriptions.push(cx.observe(ws, |this, ws, cx| {
                this.on_workspace_changed(&ws, cx);
            }));
        }

        Self {
            status_filter: LearningStatusFilter::All,
            project_filter: ProjectScopeFilter::All,
            language_filter: LanguageScopeFilter::All,
            category_filter: LearningCategoryFilter::All,
            query: String::new(),
            query_input,
            learnings: Vec::new(),
            list_state: ListState::new(0, ListAlignment::Top, px(LIST_OVERDRAW_PX)),
            list_prefix_rows: Vec::new(),
            list_rows: Vec::new(),
            list_tail_len: 0,
            list_tail_is_empty: true,
            overlaps: HashMap::new(),
            known_projects,
            known_languages: BTreeSet::new(),
            expanded_evidence: HashSet::new(),
            selected_merge_ids: Vec::new(),
            editing_scope_id: None,
            editing_scope_project: String::new(),
            scope_langs_input,
            panel: ActiveLearningPanel::None,
            form_inputs,
            save_warning: None,
            form_error: None,
            pending_item_tasks: HashMap::new(),
            loading: false,
            busy: false,
            error: None,
            connected,
            is_active: false,
            stale: false,
            load_generation: 0,
            connection_generation: 0,
            last_ws_sig: initial_sig,
            mermaid_plugin: MermaidMarkdownPlugin::new(),
            workspace_store,
            query_debounce_task: None,
            ws_debounce_task: None,
            load_task: None,
            draft_task: None,
            submit_task: None,
            _subscriptions: subscriptions,
        }
    }

    /// Returns visible learnings from the latest `ListLearnings` response.
    pub fn learnings(&self) -> &[LearningItem] {
        &self.learnings
    }

    /// Returns IDs currently checked for multi-select AI merge.
    pub fn selected_merge_ids(&self) -> &[String] {
        &self.selected_merge_ids
    }

    /// Returns true if a Create form, AI merge draft, or inline scope editor has unsaved edits.
    pub fn has_unsaved_drafts(&self, cx: &App) -> bool {
        let scope_dirty = self.editing_scope_id.as_ref().is_some_and(|edit_id| {
            let next_langs = parse_csv_tokens(self.scope_langs_input.read(cx).value().as_ref());
            self.learnings
                .iter()
                .find(|l| &l.id == edit_id)
                .is_some_and(|l| {
                    self.editing_scope_project.trim() != l.project.trim()
                        || next_langs != l.languages
                })
        });
        if scope_dirty {
            return true;
        }
        match &self.panel {
            ActiveLearningPanel::None => false,
            ActiveLearningPanel::Create {
                initial_languages, ..
            } => {
                !self.form_inputs.title.read(cx).value().trim().is_empty()
                    || !self.form_inputs.content.read(cx).value().trim().is_empty()
                    || !self.form_inputs.id.read(cx).value().trim().is_empty()
                    || !self.form_inputs.evidence.read(cx).value().trim().is_empty()
                    || self.form_inputs.languages.read(cx).value().trim()
                        != initial_languages.trim()
            }
            ActiveLearningPanel::MergeDraft { loaded, .. } => *loaded,
        }
    }

    /// Discards open create, AI merge, and inline scope drafts when confirmed leaving `/learnings`.
    pub fn discard_drafts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.draft_task = None;
        self.panel = ActiveLearningPanel::None;
        self.editing_scope_id = None;
        self.editing_scope_project.clear();
        self.form_error = None;
        self.save_warning = None;
        for input in [
            &self.form_inputs.id,
            &self.form_inputs.title,
            &self.form_inputs.languages,
            &self.scope_langs_input,
        ] {
            input.update(cx, |i, cx| i.set_value("", window, cx));
        }
        for textarea in [&self.form_inputs.content, &self.form_inputs.evidence] {
            textarea.update(cx, |i, cx| i.set_value("", window, cx));
        }
        cx.notify();
    }

    /// Tracks active route state and loads learnings when entering `AppRoute::Learnings`.
    pub fn set_active(&mut self, active: bool, cx: &mut Context<Self>) {
        if self.is_active == active {
            return;
        }
        self.is_active = active;
        if active
            && self.connected
            && (self.learnings.is_empty() || self.stale || self.error.is_some())
            && self.load_task.is_none()
        {
            let show_spinner = self.learnings.is_empty();
            self.stale = false;
            self.reload(show_spinner, cx);
        }
    }

    /// Applies an external project filter (for example from `ProjectDetailView`) and reloads when active.
    pub fn set_project_filter(
        &mut self,
        project: String,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let next = if project.trim().is_empty() {
            ProjectScopeFilter::All
        } else if project
            .trim()
            .eq_ignore_ascii_case(super::GENERAL_PROJECT_TOKEN)
        {
            ProjectScopeFilter::GeneralOnly
        } else {
            let trimmed = project.trim().to_string();
            self.known_projects.insert(trimmed.clone());
            ProjectScopeFilter::Project(trimmed)
        };
        if self.project_filter == next
            && !self.learnings.is_empty()
            && !self.stale
            && self.error.is_none()
        {
            return;
        }
        self.project_filter = next;
        self.scroll_list_to_top();
        if self.is_active {
            self.stale = false;
            self.reload(true, cx);
        } else {
            self.stale = true;
            cx.notify();
        }
    }

    fn sync_list_rows(&mut self) {
        let mut next_prefix = Vec::with_capacity(3);
        if self.error.is_some() {
            next_prefix.push(LearningsListRow::Error);
        }
        if self.save_warning.is_some() {
            next_prefix.push(LearningsListRow::SaveWarning);
        }
        if !matches!(self.panel, ActiveLearningPanel::None) {
            next_prefix.push(LearningsListRow::ActivePanel);
        }

        let next_tail_is_empty = !self.connected
            || (self.loading && self.learnings.is_empty())
            || self.learnings.is_empty();
        let next_tail_len = if next_tail_is_empty {
            1
        } else {
            self.learnings.len()
        };

        let mut changed = false;
        if next_prefix != self.list_prefix_rows {
            self.list_state
                .splice(0..self.list_prefix_rows.len(), next_prefix.len());
            self.list_prefix_rows = next_prefix;
            changed = true;
        }
        if next_tail_len != self.list_tail_len || next_tail_is_empty != self.list_tail_is_empty {
            let prefix_len = self.list_prefix_rows.len();
            self.list_state
                .splice(prefix_len..prefix_len + self.list_tail_len, next_tail_len);
            self.list_tail_len = next_tail_len;
            self.list_tail_is_empty = next_tail_is_empty;
            changed = true;
        }
        if changed || (self.list_rows.is_empty() && self.list_tail_len > 0) {
            self.list_rows.clear();
            self.list_rows.extend_from_slice(&self.list_prefix_rows);
            if next_tail_is_empty {
                self.list_rows.push(LearningsListRow::EmptyState);
            } else {
                self.list_rows
                    .extend((0..self.learnings.len()).map(LearningsListRow::Card));
            }
        }
    }

    fn scroll_list_to_top(&mut self) {
        self.sync_list_rows();
        self.list_state.scroll_to(ListOffset {
            item_ix: 0,
            offset_in_item: px(0.),
        });
    }

    /// Resets lists and filters across connection switches.
    pub fn reset_for_connection(
        &mut self,
        connected: bool,
        clear_filters: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.load_generation = self.load_generation.wrapping_add(1);
        self.connection_generation = self.connection_generation.wrapping_add(1);
        self.query_debounce_task = None;
        self.ws_debounce_task = None;
        self.load_task = None;
        self.draft_task = None;
        self.submit_task = None;
        self.learnings.clear();
        self.overlaps.clear();
        self.selected_merge_ids.clear();
        self.editing_scope_id = None;
        self.panel = ActiveLearningPanel::None;
        self.save_warning = None;
        self.form_error = None;
        self.pending_item_tasks.clear();
        self.loading = false;
        self.busy = false;
        self.error = None;
        self.connected = connected;
        self.stale = connected && !self.is_active;
        if clear_filters {
            self.project_filter = ProjectScopeFilter::All;
            self.language_filter = LanguageScopeFilter::All;
            self.category_filter = LearningCategoryFilter::All;
            self.status_filter = LearningStatusFilter::All;
            self.query.clear();
            self.known_projects.clear();
            self.known_languages.clear();
            self.query_input
                .update(cx, |input, cx| input.set_value("", window, cx));
        }
        if let Some(ws) = &self.workspace_store {
            let state = &ws.read(cx).state;
            ingest_ws_projects(state, &mut self.known_projects);
            self.last_ws_sig = workspace_learnings_signature(state);
        }
        self.scroll_list_to_top();
        if connected && self.is_active {
            self.reload(true, cx);
        } else {
            cx.notify();
        }
    }

    /// Stops in-flight RPCs on disconnect without discarding open drafts.
    pub fn disconnect_for_connection(&mut self, cx: &mut Context<Self>) {
        self.load_generation = self.load_generation.wrapping_add(1);
        self.connection_generation = self.connection_generation.wrapping_add(1);
        self.query_debounce_task = None;
        self.ws_debounce_task = None;
        self.load_task = None;
        self.draft_task = None;
        self.submit_task = None;
        self.pending_item_tasks.clear();
        self.loading = false;
        self.busy = false;
        self.connected = false;
        cx.notify();
    }

    /// Reloads learnings on reconnect recovery while active if missing, stale, or errored.
    pub fn reload_if_needed_on_recovery(&mut self, cx: &mut Context<Self>) {
        self.connected = true;
        if self.is_active
            && self.load_task.is_none()
            && (self.error.is_some() || self.stale || self.learnings.is_empty())
        {
            let show_spinner = self.learnings.is_empty();
            self.stale = false;
            self.reload(show_spinner, cx);
        }
    }

    pub(crate) fn reload(&mut self, show_spinner: bool, cx: &mut Context<Self>) {
        if !self.connected {
            return;
        }
        self.load_generation = self.load_generation.wrapping_add(1);
        let load_gen = self.load_generation;
        let conn_gen = self.connection_generation;
        if show_spinner && self.learnings.is_empty() {
            self.loading = true;
        }
        self.error = None;

        let filter = build_list_learnings_filter(
            self.status_filter,
            &self.project_filter,
            &self.language_filter,
            self.category_filter,
            &self.query,
        );
        let call = cx.read_global::<GrpcClient, _>(|client, _| client.list_learnings(filter));
        self.load_task = Some(cx.spawn(async move |view, cx| {
            let outcome = call.recv().await;
            let _ = view.update(cx, |this, cx| {
                if this.connection_generation != conn_gen || this.load_generation != load_gen {
                    return;
                }
                this.loading = false;
                this.load_task = None;
                match outcome {
                    Ok(res) => {
                        for p in res.facets.projects {
                            let trimmed = p.trim();
                            if !trimmed.is_empty() {
                                this.known_projects.insert(trimmed.to_string());
                            }
                        }
                        for lang in res.facets.languages {
                            let trimmed = lang.trim();
                            if !trimmed.is_empty() {
                                this.known_languages.insert(trimmed.to_string());
                            }
                        }
                        for item in &res.learnings {
                            let proj = item.project.trim();
                            if !proj.is_empty() {
                                this.known_projects.insert(proj.to_string());
                            }
                            for lang in &item.languages {
                                let trimmed = lang.trim();
                                if !trimmed.is_empty() {
                                    this.known_languages.insert(trimmed.to_string());
                                }
                            }
                        }
                        this.learnings = res.learnings;
                        this.overlaps = res.overlaps;
                        this.stale = false;
                        this.error = None;
                        let prev_tail = this.list_tail_len;
                        let prev_empty = this.list_tail_is_empty;
                        this.sync_list_rows();
                        if this.list_tail_len == prev_tail && this.list_tail_is_empty == prev_empty
                        {
                            this.list_state.remeasure();
                        }
                    }
                    Err(err) => {
                        this.error = Some(err.to_string());
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn on_workspace_changed(&mut self, ws: &Entity<WorkspaceStore>, cx: &mut Context<Self>) {
        let state = &ws.read(cx).state;
        let projects_changed = ingest_ws_projects(state, &mut self.known_projects);
        let next_sig = workspace_learnings_signature(state);
        if next_sig == self.last_ws_sig {
            if projects_changed {
                cx.notify();
            }
            return;
        }
        self.last_ws_sig = next_sig;
        if !self.connected {
            cx.notify();
            return;
        }
        if !self.is_active {
            self.stale = true;
            cx.notify();
            return;
        }
        let conn_gen = self.connection_generation;
        self.ws_debounce_task = Some(cx.spawn(async move |view, cx| {
            cx.background_executor()
                .timer(WORKSPACE_RELOAD_DEBOUNCE)
                .await;
            let _ = view.update(cx, |this, cx| {
                if this.connection_generation != conn_gen || !this.connected {
                    return;
                }
                this.ws_debounce_task = None;
                this.reload(false, cx);
            });
        }));
        cx.notify();
    }

    fn on_query_changed(&mut self, cx: &mut Context<Self>) {
        let next = self.query_input.read(cx).value().trim().to_string();
        if self.query == next {
            return;
        }
        self.query = next;
        if !self.connected {
            cx.notify();
            return;
        }
        let conn_gen = self.connection_generation;
        self.query_debounce_task = Some(cx.spawn(async move |view, cx| {
            cx.background_executor().timer(QUERY_DEBOUNCE).await;
            let _ = view.update(cx, |this, cx| {
                if this.connection_generation != conn_gen {
                    return;
                }
                this.query_debounce_task = None;
                this.reload(false, cx);
            });
        }));
        cx.notify();
    }

    fn apply_query_immediately(&mut self, cx: &mut Context<Self>) {
        self.query_debounce_task = None;
        self.query = self.query_input.read(cx).value().trim().to_string();
        self.scroll_list_to_top();
        self.reload(true, cx);
    }

    pub(crate) fn clear_filters(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.query_debounce_task = None;
        self.status_filter = LearningStatusFilter::All;
        self.project_filter = ProjectScopeFilter::All;
        self.language_filter = LanguageScopeFilter::All;
        self.category_filter = LearningCategoryFilter::All;
        self.query.clear();
        self.query_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.scroll_list_to_top();
        self.reload(true, cx);
    }

    pub(crate) fn toggle_merge_id(
        &mut self,
        id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !toggle_merge_selection(&mut self.selected_merge_ids, &id, MAX_MERGE_LEARNINGS) {
            push_toast(
                window,
                NotificationType::Warning,
                format!("You can select at most {MAX_MERGE_LEARNINGS} learnings to merge."),
                cx,
            );
            return;
        }
        cx.notify();
    }

    pub(crate) fn open_create_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.draft_task = None;
        self.form_error = None;
        self.save_warning = None;
        let default_project = match &self.project_filter {
            ProjectScopeFilter::Project(p) => p.clone(),
            ProjectScopeFilter::All | ProjectScopeFilter::GeneralOnly => String::new(),
        };
        let default_langs = match &self.language_filter {
            LanguageScopeFilter::Language(l) => l.clone(),
            LanguageScopeFilter::All | LanguageScopeFilter::AgnosticOnly => String::new(),
        };
        self.form_inputs
            .id
            .update(cx, |i, cx| i.set_value("", window, cx));
        self.form_inputs
            .title
            .update(cx, |i, cx| i.set_value("", window, cx));
        self.form_inputs
            .languages
            .update(cx, |i, cx| i.set_value(default_langs.clone(), window, cx));
        self.form_inputs
            .content
            .update(cx, |i, cx| i.set_value("", window, cx));
        self.form_inputs
            .evidence
            .update(cx, |i, cx| i.set_value("", window, cx));
        self.panel = ActiveLearningPanel::Create {
            project: default_project,
            category: match self.category_filter {
                LearningCategoryFilter::All => pb::LearningCategory::Engineering,
                other => other.to_proto(),
            },
            status: pb::LearningStatus::Active,
            initial_languages: default_langs,
        };
        self.scroll_list_to_top();
        cx.notify();
    }

    pub(crate) fn submit_create_learning(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.connected || self.busy {
            return;
        }
        let ActiveLearningPanel::Create {
            project,
            category,
            status,
            ..
        } = &self.panel
        else {
            return;
        };
        let title = self.form_inputs.title.read(cx).value().trim().to_string();
        let content = self.form_inputs.content.read(cx).value().trim().to_string();
        if title.is_empty() || content.is_empty() {
            self.form_error = Some("Title and rule content are required.".to_string());
            cx.notify();
            return;
        }
        let params = SaveLearningParams {
            id: self.form_inputs.id.read(cx).value().trim().to_string(),
            project: project.clone(),
            languages: parse_csv_tokens(self.form_inputs.languages.read(cx).value().as_ref()),
            category: *category,
            title,
            content,
            evidence: self
                .form_inputs
                .evidence
                .read(cx)
                .value()
                .trim()
                .to_string(),
            status: *status,
            source_agent: "human".to_string(),
            create_only: true,
        };
        let conn_gen = self.connection_generation;
        self.busy = true;
        self.form_error = None;
        let call = cx.read_global::<GrpcClient, _>(|client, _| client.save_learning(params));
        self.submit_task = Some(cx.spawn_in(window, async move |view, cx| {
            let outcome = call.recv().await;
            let _ = view.update_in(cx, |this, window, cx| {
                if this.connection_generation != conn_gen {
                    return;
                }
                this.busy = false;
                this.submit_task = None;
                match outcome {
                    Ok(res) => {
                        let pb_learning = res.learning.to_pb();
                        if let Some(ws) = &this.workspace_store {
                            ws.update(cx, |store, cx| {
                                store.apply_local_learning_updated(pb_learning, cx);
                            });
                        }
                        if !res.warning.trim().is_empty() || !res.similar.is_empty() {
                            this.save_warning = Some(SaveWarningNotice {
                                saved_id: res.learning.id.clone(),
                                warning: res.warning,
                                similar: res.similar,
                            });
                        }
                        this.panel = ActiveLearningPanel::None;
                        this.form_error = None;
                        push_toast(
                            window,
                            NotificationType::Success,
                            format!("Created learning {}", res.learning.id),
                            cx,
                        );
                        this.reload(false, cx);
                    }
                    Err(err) => {
                        this.form_error = Some(err.to_string());
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Starts `KnowledgeService.DraftLearningMerge` for the currently checked learning IDs.
    pub fn start_merge_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let source_ids = self.selected_merge_ids.clone();
        self.start_merge_draft_for_ids(source_ids, window, cx);
    }

    fn start_merge_draft_for_ids(
        &mut self,
        source_ids: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.connected
            || self.busy
            || self.draft_task.is_some()
            || source_ids.len() < 2
            || source_ids.len() > MAX_MERGE_LEARNINGS
        {
            return;
        }
        let conn_gen = self.connection_generation;
        self.form_error = None;
        self.save_warning = None;
        self.panel = ActiveLearningPanel::MergeDraft {
            source_ids: source_ids.clone(),
            project: String::new(),
            category: pb::LearningCategory::Engineering,
            status: pb::LearningStatus::Active,
            warnings: Vec::new(),
            drafting: true,
            loaded: false,
        };
        self.scroll_list_to_top();
        let call = cx.read_global::<GrpcClient, _>(|client, _| {
            client.draft_learning_merge(source_ids.clone())
        });
        self.draft_task = Some(cx.spawn_in(window, async move |view, cx| {
            let outcome = call.recv().await;
            let _ = view.update_in(cx, |this, window, cx| {
                if this.connection_generation != conn_gen {
                    return;
                }
                this.draft_task = None;
                match outcome {
                    Ok(draft) => {
                        this.apply_draft_result(draft, window, cx);
                    }
                    Err(err) => {
                        this.form_error = Some(err.to_string());
                        if let ActiveLearningPanel::MergeDraft { drafting, .. } = &mut this.panel {
                            *drafting = false;
                        }
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn apply_draft_result(
        &mut self,
        draft: DraftLearningMergeResult,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.form_inputs
            .id
            .update(cx, |i, cx| i.set_value(draft.id.clone(), window, cx));
        self.form_inputs
            .title
            .update(cx, |i, cx| i.set_value(draft.title.clone(), window, cx));
        self.form_inputs.languages.update(cx, |i, cx| {
            i.set_value(format_csv_tokens(&draft.languages), window, cx);
        });
        self.form_inputs
            .content
            .update(cx, |i, cx| i.set_value(draft.content.clone(), window, cx));
        self.form_inputs
            .evidence
            .update(cx, |i, cx| i.set_value(draft.evidence.clone(), window, cx));

        let category = if draft.category == pb::LearningCategory::Unspecified {
            pb::LearningCategory::Engineering
        } else {
            draft.category
        };
        let status = if matches!(
            draft.status,
            pb::LearningStatus::Active | pb::LearningStatus::Candidate
        ) {
            draft.status
        } else {
            pb::LearningStatus::Active
        };
        self.panel = ActiveLearningPanel::MergeDraft {
            source_ids: draft.source_ids,
            project: draft.project,
            category,
            status,
            warnings: draft.warnings,
            drafting: false,
            loaded: true,
        };
        self.form_error = None;
    }

    pub(crate) fn submit_apply_merge(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.connected || self.busy {
            return;
        }
        let ActiveLearningPanel::MergeDraft {
            source_ids,
            project,
            category,
            status,
            loaded: true,
            ..
        } = &self.panel
        else {
            return;
        };
        let target_id = self.form_inputs.id.read(cx).value().trim().to_string();
        let title = self.form_inputs.title.read(cx).value().trim().to_string();
        let content = self.form_inputs.content.read(cx).value().trim().to_string();
        if target_id.is_empty() || title.is_empty() || content.is_empty() {
            self.form_error =
                Some("Target ID, title, and consolidated content are required.".to_string());
            cx.notify();
            return;
        }
        let params = ApplyLearningMergeParams {
            source_ids: source_ids.clone(),
            target: SaveLearningParams {
                id: target_id,
                project: project.clone(),
                languages: parse_csv_tokens(self.form_inputs.languages.read(cx).value().as_ref()),
                category: *category,
                title,
                content,
                evidence: self
                    .form_inputs
                    .evidence
                    .read(cx)
                    .value()
                    .trim()
                    .to_string(),
                status: *status,
                source_agent: "human".to_string(),
                create_only: false,
            },
        };
        let conn_gen = self.connection_generation;
        self.busy = true;
        self.form_error = None;
        let call = cx.read_global::<GrpcClient, _>(|client, _| client.apply_learning_merge(params));
        self.submit_task = Some(cx.spawn_in(window, async move |view, cx| {
            let outcome = call.recv().await;
            let _ = view.update_in(cx, |this, window, cx| {
                if this.connection_generation != conn_gen {
                    return;
                }
                this.busy = false;
                this.submit_task = None;
                match outcome {
                    Ok(res) => {
                        let pb_learning = res.learning.to_pb();
                        if let Some(ws) = &this.workspace_store {
                            ws.update(cx, |store, cx| {
                                store.apply_local_learning_updated(pb_learning, cx);
                            });
                        }
                        let merged_id = res.learning.id.clone();
                        this.panel = ActiveLearningPanel::None;
                        this.selected_merge_ids.clear();
                        push_toast(
                            window,
                            NotificationType::Success,
                            format!(
                                "Consolidated into {merged_id} ({} superseded removed)",
                                res.deleted_ids.len()
                            ),
                            cx,
                        );
                        this.reload(false, cx);
                    }
                    Err(err) => {
                        this.form_error = Some(err.to_string());
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(crate) fn update_status(
        &mut self,
        id: String,
        status: pb::LearningStatus,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.pending_item_tasks.contains_key(&id) || !self.connected {
            return;
        }
        let conn_gen = self.connection_generation;
        let call = cx.read_global::<GrpcClient, _>(|client, _| {
            client.update_learning_status(id.clone(), status)
        });
        let id_for_call = id.clone();
        let task = cx.spawn_in(window, async move |view, cx| {
            let outcome = call.recv().await;
            let _ = view.update_in(cx, |this, window, cx| {
                if this.connection_generation != conn_gen {
                    return;
                }
                this.pending_item_tasks.remove(&id_for_call);
                match outcome {
                    Ok(pb_learning) => {
                        let new_status = pb::LearningStatus::try_from(pb_learning.status)
                            .unwrap_or(pb::LearningStatus::Unspecified);
                        if !is_merge_eligible(new_status) {
                            this.selected_merge_ids.retain(|s| s != &id_for_call);
                        }
                        if let Some(ws) = &this.workspace_store {
                            ws.update(cx, |store, cx| {
                                store.apply_local_learning_updated(pb_learning, cx);
                            });
                        }
                        let toast_msg = match status {
                            pb::LearningStatus::Active => "Learning activated",
                            pb::LearningStatus::Archived => "Learning archived",
                            pb::LearningStatus::Rejected => "Learning rejected",
                            _ => "Learning updated",
                        };
                        push_toast(window, NotificationType::Success, toast_msg, cx);
                        this.reload(false, cx);
                    }
                    Err(err) => {
                        push_toast(window, NotificationType::Error, err.to_string(), cx);
                    }
                }
                cx.notify();
            });
        });
        self.pending_item_tasks.insert(id, task);
        cx.notify();
    }

    pub(crate) fn open_scope_editor(
        &mut self,
        learning: &LearningItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.editing_scope_id.as_deref() == Some(&learning.id) {
            self.editing_scope_id = None;
            cx.notify();
            return;
        }
        self.editing_scope_id = Some(learning.id.clone());
        self.editing_scope_project = learning.project.clone();
        self.scope_langs_input.update(cx, |input, cx| {
            input.set_value(format_csv_tokens(&learning.languages), window, cx);
        });
        cx.notify();
    }

    pub(crate) fn save_scope_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.editing_scope_id.clone() else {
            return;
        };
        if self.pending_item_tasks.contains_key(&id) || !self.connected {
            return;
        }
        let project = self.editing_scope_project.trim().to_string();
        let languages = parse_csv_tokens(self.scope_langs_input.read(cx).value().as_ref());
        let conn_gen = self.connection_generation;
        let id_for_call = id.clone();
        let call = cx.read_global::<GrpcClient, _>(|client, _| {
            client.update_learning_scope(id_for_call.clone(), project, languages)
        });
        let task = cx.spawn_in(window, async move |view, cx| {
            let outcome = call.recv().await;
            let _ = view.update_in(cx, |this, window, cx| {
                if this.connection_generation != conn_gen {
                    return;
                }
                this.pending_item_tasks.remove(&id);
                match outcome {
                    Ok(updated) => {
                        let pb_learning = updated.to_pb();
                        if let Some(ws) = &this.workspace_store {
                            ws.update(cx, |store, cx| {
                                store.apply_local_learning_updated(pb_learning, cx);
                            });
                        }
                        this.editing_scope_id = None;
                        push_toast(window, NotificationType::Success, "Scope updated", cx);
                        this.reload(false, cx);
                    }
                    Err(err) => {
                        push_toast(window, NotificationType::Error, err.to_string(), cx);
                    }
                }
                cx.notify();
            });
        });
        self.pending_item_tasks.insert(id_for_call, task);
        cx.notify();
    }

    fn confirm_delete(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let weak = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert: AlertDialog, _, _| {
            let weak = weak.clone();
            let target_id = id.clone();
            alert
                .confirm()
                .title(format!("Delete learning {target_id}?"))
                .description("This permanently removes the learning from PostgreSQL and search.")
                .ok_text("Delete")
                .ok_variant(ButtonVariant::Danger)
                .cancel_text("Cancel")
                .on_ok(move |_, window, cx| {
                    let id = target_id.clone();
                    let _ = weak.update(cx, |this, cx| {
                        this.delete_confirmed(id, window, cx);
                    });
                    true
                })
        });
    }

    pub(crate) fn delete_confirmed(
        &mut self,
        id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.pending_item_tasks.contains_key(&id) || !self.connected {
            return;
        }
        let conn_gen = self.connection_generation;
        let id_for_call = id.clone();
        let call = cx
            .read_global::<GrpcClient, _>(|client, _| client.delete_learning(id_for_call.clone()));
        let task = cx.spawn_in(window, async move |view, cx| {
            let outcome = call.recv().await;
            let _ = view.update_in(cx, |this, window, cx| {
                if this.connection_generation != conn_gen {
                    return;
                }
                this.pending_item_tasks.remove(&id);
                match outcome {
                    Ok(_) => {
                        this.selected_merge_ids.retain(|s| s != &id);
                        if this.editing_scope_id.as_deref() == Some(&id) {
                            this.editing_scope_id = None;
                        }
                        push_toast(
                            window,
                            NotificationType::Success,
                            format!("Deleted {id}"),
                            cx,
                        );
                        this.reload(false, cx);
                    }
                    Err(err) => {
                        push_toast(window, NotificationType::Error, err.to_string(), cx);
                    }
                }
                cx.notify();
            });
        });
        self.pending_item_tasks.insert(id_for_call, task);
        cx.notify();
    }

    fn project_options(&self, include_extra: Option<&str>) -> Vec<String> {
        collect_project_options(&self.known_projects, &self.project_filter, include_extra)
    }
}

fn ingest_ws_projects(state: &WorkspaceState, target: &mut BTreeSet<String>) -> bool {
    let mut changed = false;
    for proj in &state.projects {
        let slug = proj.project.trim();
        if !slug.is_empty() && target.insert(slug.to_string()) {
            changed = true;
        }
    }
    for cand in &state.candidate_learnings {
        let slug = cand.project.trim();
        if !slug.is_empty() && target.insert(slug.to_string()) {
            changed = true;
        }
    }
    changed
}

impl gpui::Render for LearningsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = ThemePalette::for_mode(cx.theme().mode);
        let now = now_unix_secs();
        let candidate_count = self
            .workspace_store
            .as_ref()
            .map(|ws| ws.read(cx).state.candidate_learning_count())
            .unwrap_or(0);
        let entity = cx.entity();

        let view_tabs = cx.entity();
        let status_tabs = segmented_control(
            "learnings-status-tabs",
            LearningStatusFilter::ALL
                .into_iter()
                .map(|opt| {
                    let option = SegmentOption::new(opt.label());
                    if opt == LearningStatusFilter::Candidate {
                        option.with_nonzero_count(candidate_count)
                    } else {
                        option
                    }
                })
                .collect(),
            self.status_filter.index(),
            palette,
            move |idx, _window, cx| {
                view_tabs.update(cx, |this, cx| {
                    this.status_filter = LearningStatusFilter::from_index(idx);
                    this.scroll_list_to_top();
                    this.reload(true, cx);
                });
            },
        );

        let project_options = self.project_options(None);
        let proj_entity = entity;
        let project_menu = render_project_scope_menu(
            "learnings-project-filter",
            self.project_filter.clone(),
            project_options,
            palette,
            Rc::new(move |next, _, cx| {
                proj_entity.update(cx, |this, cx| {
                    this.project_filter = next;
                    this.scroll_list_to_top();
                    this.reload(true, cx);
                });
            }),
        );

        let lang_options: Vec<String> = self.known_languages.iter().cloned().collect();
        let lang_entity = cx.entity();
        let lang_menu = render_language_scope_menu(
            "learnings-lang-filter",
            self.language_filter.clone(),
            lang_options,
            palette,
            Rc::new(move |next, _, cx| {
                lang_entity.update(cx, |this, cx| {
                    this.language_filter = next;
                    this.scroll_list_to_top();
                    this.reload(true, cx);
                });
            }),
        );

        let active_cat = self.category_filter;
        let cat_entity = cx.entity();
        let cat_options: Vec<SelectMenuOption> = LearningCategoryFilter::ALL
            .into_iter()
            .map(|opt| SelectMenuOption::new(opt.label(), active_cat == opt))
            .collect();
        let cat_menu = select_menu(
            SelectMenuSpec::new(
                DropdownButtonSpec {
                    id: "learnings-category-filter".into(),
                    label: active_cat.label().into(),
                    icon: None,
                    size: ActionSize::Standard,
                    disabled: false,
                    tooltip: None,
                    palette,
                },
                cat_options,
            )
            .anchor(Anchor::TopLeft)
            .min_width(180.0),
            move |idx, _, cx| {
                if let Some(&opt) = LearningCategoryFilter::ALL.get(idx) {
                    cat_entity.update(cx, |this, cx| {
                        this.category_filter = opt;
                        this.scroll_list_to_top();
                        this.reload(true, cx);
                    });
                }
            },
        );

        let has_active_filters = self.status_filter != LearningStatusFilter::All
            || self.project_filter != ProjectScopeFilter::All
            || self.language_filter != LanguageScopeFilter::All
            || self.category_filter != LearningCategoryFilter::All
            || !self.query.is_empty();

        let panel_open = !matches!(self.panel, ActiveLearningPanel::None);
        let merge_ready = (2..=MAX_MERGE_LEARNINGS).contains(&self.selected_merge_ids.len())
            && !self.busy
            && self.connected;
        let scope_open = self.editing_scope_id.is_some();

        let view_new = cx.entity();
        let view_clear = cx.entity();
        let new_btn = action_button(
            ActionButtonSpec {
                id: "learnings-new-btn".into(),
                label: Some("New learning".into()),
                icon: Some(IconName::Plus),
                variant: if panel_open || merge_ready || scope_open {
                    ActionVariant::Secondary
                } else {
                    ActionVariant::Primary
                },
                size: ActionSize::Standard,
                disabled: !self.connected || self.busy,
                tooltip: None,
                palette,
            },
            move |window, cx| {
                view_new.update(cx, |this, cx| this.open_create_form(window, cx));
            },
        );

        let header = v_flex()
            .debug_selector(|| "learnings-header".to_string())
            .flex_shrink_0()
            .w_full()
            .min_w_0()
            .px(px(Metrics::PAGE_EDGE))
            .py(px(8.))
            .bg(palette.surface)
            .border_b_1()
            .border_color(palette.border)
            .gap(px(8.))
            .child(pane_header(
                "Learnings",
                Some(
                    format!(
                        "{} learnings · select 2 to {} candidate/active rules to run AI merge",
                        self.learnings.len(),
                        MAX_MERGE_LEARNINGS
                    )
                    .into(),
                ),
                None,
                Some(new_btn),
                palette,
            ))
            .child(h_flex().w_full().min_w_0().flex_wrap().child(status_tabs))
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .pb(px(4.))
                    .items_center()
                    .flex_wrap()
                    .gap(px(8.))
                    .child(project_menu)
                    .child(lang_menu)
                    .child(cat_menu)
                    .child(
                        div().w(px(220.)).min_w_0().child(
                            Input::new(&self.query_input)
                                .small()
                                .h(px(Metrics::BTN_H))
                                .rounded(px(Metrics::RADIUS_MD)),
                        ),
                    )
                    .when(has_active_filters, |el| {
                        let view_clear = view_clear.clone();
                        el.child(action_button(
                            ActionButtonSpec {
                                id: "learnings-clear-filters".into(),
                                label: Some("Clear filters".into()),
                                icon: None,
                                variant: ActionVariant::Ghost,
                                size: ActionSize::Standard,
                                disabled: false,
                                tooltip: None,
                                palette,
                            },
                            move |window, cx| {
                                view_clear.update(cx, |this, cx| this.clear_filters(window, cx));
                            },
                        ))
                    }),
            );

        self.sync_list_rows();
        let list_view = cx.entity();
        let total_rows = self.list_rows.len();
        let list_el = list(self.list_state.clone(), move |ix, _window, cx| {
            let content = list_view
                .read(cx)
                .render_list_row(ix, now, palette, &list_view, cx);
            div()
                .w_full()
                .min_w_0()
                .px(px(Metrics::PAGE_EDGE))
                .pt(if ix == 0 {
                    px(Metrics::PAGE_EDGE)
                } else {
                    px(0.)
                })
                .pb(if ix + 1 == total_rows {
                    px(Metrics::PAGE_EDGE)
                } else {
                    px(12.)
                })
                .child(content)
                .into_any_element()
        })
        .size_full();

        let merge_bar = (!self.selected_merge_ids.is_empty()).then(|| {
            let count = self.selected_merge_ids.len();
            let view_merge_clear = cx.entity();
            let view_merge_draft = cx.entity();
            let view_chip = cx.entity();
            h_flex()
                .id("learnings-merge-bar")
                .flex_shrink_0()
                .w_full()
                .min_w_0()
                .px(px(Metrics::PAGE_EDGE))
                .py(px(10.))
                .bg(palette.surface)
                .border_t_1()
                .border_color(palette.border_strong)
                .items_center()
                .justify_between()
                .flex_wrap()
                .gap(px(10.))
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .flex_wrap()
                        .gap(px(6.))
                        .child(tone_badge(
                            format!("{count} selected"),
                            ToneStyle {
                                bg: palette.info_bg,
                                border: palette.info_border,
                                fg: palette.info,
                            },
                        ))
                        .children(self.selected_merge_ids.iter().enumerate().map(|(ix, sid)| {
                            let remove_id = sid.clone();
                            let view_chip = view_chip.clone();
                            action_button(
                                ActionButtonSpec {
                                    id: format!("merge-chip-{ix}").into(),
                                    label: Some(sid.clone().into()),
                                    icon: Some(IconName::X),
                                    variant: ActionVariant::Secondary,
                                    size: ActionSize::Row,
                                    disabled: false,
                                    tooltip: Some("Remove from merge selection".into()),
                                    palette,
                                },
                                move |window, cx| {
                                    view_chip.update(cx, |this, cx| {
                                        this.toggle_merge_id(remove_id.clone(), window, cx);
                                    });
                                },
                            )
                        }))
                        .child(
                            div()
                                .text_size(px(Metrics::TYPE_DESC))
                                .text_color(palette.fg_muted)
                                .child(format!(
                                    "Select 2 to {MAX_MERGE_LEARNINGS} candidate/active rules to consolidate."
                                )),
                        ),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap(px(8.))
                        .child(action_button(
                            ActionButtonSpec {
                                id: "learnings-merge-clear".into(),
                                label: Some("Clear".into()),
                                icon: None,
                                variant: ActionVariant::Ghost,
                                size: ActionSize::Standard,
                                disabled: false,
                                tooltip: None,
                                palette,
                            },
                            move |_window, cx| {
                                view_merge_clear.update(cx, |this, cx| {
                                    this.selected_merge_ids.clear();
                                    cx.notify();
                                });
                            },
                        ))
                        .child(action_button(
                            ActionButtonSpec {
                                id: "learnings-merge-draft-btn".into(),
                                label: Some("Merge selected (AI)".into()),
                                icon: Some(IconName::Sparkles),
                                variant: if !panel_open && merge_ready {
                                    ActionVariant::Primary
                                } else {
                                    ActionVariant::Secondary
                                },
                                size: ActionSize::Standard,
                                disabled: !merge_ready,
                                tooltip: None,
                                palette,
                            },
                            move |window, cx| {
                                view_merge_draft.update(cx, |this, cx| {
                                    this.start_merge_draft(window, cx);
                                });
                            },
                        )),
                )
        });

        v_flex()
            .id("learnings-view")
            .size_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .child(header)
            .child(
                div()
                    .id("learnings-view-scroll")
                    .debug_selector(|| "learnings-view-scroll".to_string())
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .overflow_hidden()
                    .child(list_el)
                    .child(
                        div()
                            .absolute()
                            .inset_0()
                            .child(Scrollbar::vertical(&self.list_state).viewport_from_layout()),
                    ),
            )
            .when_some(merge_bar, |el, bar| el.child(bar))
    }
}

impl LearningsView {
    fn render_list_row(
        &self,
        ix: usize,
        now: i64,
        palette: ThemePalette,
        view: &Entity<Self>,
        cx: &App,
    ) -> AnyElement {
        match self.list_rows.get(ix).copied() {
            Some(LearningsListRow::Error) => match &self.error {
                Some(err) => error_panel("learnings-view-error", err.clone(), palette, None),
                None => div().into_any_element(),
            },
            Some(LearningsListRow::SaveWarning) => match &self.save_warning {
                Some(warn) => self.render_save_warning_banner(warn, palette, view),
                None => div().into_any_element(),
            },
            Some(LearningsListRow::ActivePanel) => self.render_active_panel(palette, view, cx),
            Some(LearningsListRow::EmptyState) => {
                if !self.connected {
                    surface_card(palette)
                        .child(empty_state(
                            IconName::Unplug,
                            "Connection required",
                            "Connect to Krakozhia in Settings to curate learnings.",
                            None,
                            palette,
                        ))
                        .into_any_element()
                } else if self.loading && self.learnings.is_empty() {
                    surface_card(palette)
                        .child(empty_state(
                            IconName::Sparkles,
                            "Loading learnings",
                            "Loading learnings and overlap matches...",
                            None,
                            palette,
                        ))
                        .into_any_element()
                } else {
                    surface_card(palette)
                        .child(empty_state(
                            IconName::Sparkles,
                            "No matching learnings",
                            "No learnings match the current filters.",
                            None,
                            palette,
                        ))
                        .into_any_element()
                }
            }
            Some(LearningsListRow::Card(idx)) => match self.learnings.get(idx) {
                Some(item) => self.render_learning_card(idx, item, now, palette, view),
                None => div().into_any_element(),
            },
            None => div().into_any_element(),
        }
    }

    fn render_save_warning_banner(
        &self,
        warn: &SaveWarningNotice,
        palette: ThemePalette,
        view: &Entity<Self>,
    ) -> AnyElement {
        let view_dismiss = view.clone();
        v_flex()
            .id("learnings-save-warning")
            .w_full()
            .min_w_0()
            .p(px(12.))
            .rounded(px(Metrics::RADIUS_MD))
            .bg(palette.warn_bg)
            .border_1()
            .border_color(palette.warn_border)
            .gap(px(6.))
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(Metrics::TYPE_DESC))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(palette.warn)
                            .child(format!("Saved '{}' with similarity notice", warn.saved_id)),
                    )
                    .child(action_button(
                        ActionButtonSpec {
                            id: "learnings-dismiss-warning".into(),
                            label: Some("Dismiss".into()),
                            icon: None,
                            variant: ActionVariant::Ghost,
                            size: ActionSize::Row,
                            disabled: false,
                            tooltip: None,
                            palette,
                        },
                        move |_window, cx| {
                            view_dismiss.update(cx, |this, cx| {
                                this.save_warning = None;
                                cx.notify();
                            });
                        },
                    )),
            )
            .when(!warn.warning.trim().is_empty(), |el| {
                el.child(
                    div()
                        .text_size(px(Metrics::TYPE_DESC))
                        .text_color(palette.fg)
                        .child(warn.warning.clone()),
                )
            })
            .when(!warn.similar.is_empty(), |el| {
                el.child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .flex_wrap()
                        .gap(px(6.))
                        .children(warn.similar.iter().map(|sim| {
                            tone_badge(
                                format!("{} ({:.2})", sim.id, sim.distance),
                                ToneStyle {
                                    bg: palette.surface,
                                    border: palette.warn_border,
                                    fg: palette.warn,
                                },
                            )
                            .font_family(MONO_FONT)
                        })),
                )
            })
            .into_any_element()
    }

    fn render_active_panel(
        &self,
        palette: ThemePalette,
        view: &Entity<Self>,
        cx: &App,
    ) -> AnyElement {
        let is_merge = matches!(self.panel, ActiveLearningPanel::MergeDraft { .. });
        let props = match &self.panel {
            ActiveLearningPanel::Create {
                project,
                category,
                status,
                ..
            } => ActivePanelProps {
                title: "Create Learning",
                project: project.clone(),
                category: *category,
                status: *status,
                drafting: false,
                loaded: true,
                warnings: Vec::new(),
                source_ids: Vec::new(),
            },
            ActiveLearningPanel::MergeDraft {
                source_ids,
                project,
                category,
                status,
                warnings,
                drafting,
                loaded,
            } => ActivePanelProps {
                title: "AI Merge Preview",
                project: project.clone(),
                category: *category,
                status: *status,
                drafting: *drafting,
                loaded: *loaded,
                warnings: warnings.clone(),
                source_ids: source_ids.clone(),
            },
            ActiveLearningPanel::None => return div().into_any_element(),
        };

        let content_chars = self.form_inputs.content.read(cx).value().chars().count();
        let over_soft_limit = content_chars > LEARNING_CONTENT_SOFT_LIMIT;
        let project_options = self.project_options(Some(&props.project));
        let entity = view.clone();

        let picker_proj = props.project.clone();
        let mut proj_values = Vec::with_capacity(project_options.len() + 1);
        let mut proj_menu_options = Vec::with_capacity(project_options.len() + 1);
        proj_values.push(String::new());
        proj_menu_options.push(SelectMenuOption::new(
            "General (all projects)",
            picker_proj.trim().is_empty(),
        ));
        for proj in project_options {
            proj_menu_options.push(SelectMenuOption::new(proj.clone(), picker_proj == proj));
            proj_values.push(proj);
        }
        let project_picker = select_menu(
            SelectMenuSpec::new(
                DropdownButtonSpec {
                    id: "learning-form-project".into(),
                    label: if props.project.trim().is_empty() {
                        "General (all projects)".into()
                    } else {
                        props.project.clone().into()
                    },
                    icon: None,
                    size: ActionSize::Standard,
                    disabled: false,
                    tooltip: None,
                    palette,
                },
                proj_menu_options,
            )
            .anchor(Anchor::TopLeft)
            .min_width(220.0)
            .search_placeholder("Search projects..."),
            move |idx, _, cx| {
                if let Some(target) = proj_values.get(idx) {
                    entity.update(cx, |this, cx| {
                        this.set_panel_project(target.clone(), cx);
                    });
                }
            },
        );

        let cat_entity = view.clone();
        let current_category = props.category;
        let form_cat_options: Vec<SelectMenuOption> = MUTABLE_LEARNING_CATEGORIES
            .into_iter()
            .map(|cat| SelectMenuOption::new(learning_category_label(cat), current_category == cat))
            .collect();
        let category_picker = select_menu(
            SelectMenuSpec::new(
                DropdownButtonSpec {
                    id: "learning-form-category".into(),
                    label: learning_category_label(current_category).into(),
                    icon: None,
                    size: ActionSize::Standard,
                    disabled: false,
                    tooltip: None,
                    palette,
                },
                form_cat_options,
            )
            .anchor(Anchor::TopLeft)
            .min_width(180.0),
            move |idx, _, cx| {
                if let Some(&cat) = MUTABLE_LEARNING_CATEGORIES.get(idx) {
                    cat_entity.update(cx, |this, cx| {
                        this.set_panel_category(cat, cx);
                    });
                }
            },
        );

        let status_entity = view.clone();
        let current_status = props.status;
        let status_choices = [pb::LearningStatus::Active, pb::LearningStatus::Candidate];
        let status_options: Vec<SelectMenuOption> = status_choices
            .into_iter()
            .map(|st| {
                SelectMenuOption::new(
                    learning_status_style(st, palette).label,
                    current_status == st,
                )
            })
            .collect();
        let status_picker = select_menu(
            SelectMenuSpec::new(
                DropdownButtonSpec {
                    id: "learning-form-status".into(),
                    label: learning_status_style(current_status, palette).label.into(),
                    icon: None,
                    size: ActionSize::Standard,
                    disabled: false,
                    tooltip: None,
                    palette,
                },
                status_options,
            )
            .anchor(Anchor::TopLeft)
            .min_width(160.0),
            move |idx, _, cx| {
                if let Some(&st) = status_choices.get(idx) {
                    status_entity.update(cx, |this, cx| {
                        this.set_panel_status(st, cx);
                    });
                }
            },
        );

        let regen_sources = props.source_ids.clone();
        let view_close = view.clone();
        let view_regen = view.clone();
        let view_submit = view.clone();

        surface_card(palette)
            .id("learning-active-panel")
            .border_color(palette.border_strong)
            .p(px(16.))
            .child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .gap(px(12.))
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .items_center()
                            .justify_between()
                            .gap(px(8.))
                            .child(
                                div()
                                    .text_size(px(Metrics::TYPE_BODY))
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(palette.fg)
                                    .child(props.title),
                            )
                            .child(action_button(
                                ActionButtonSpec {
                                    id: "learning-panel-close".into(),
                                    label: Some("Cancel".into()),
                                    icon: Some(IconName::X),
                                    variant: ActionVariant::Ghost,
                                    size: ActionSize::Row,
                                    disabled: false,
                                    tooltip: None,
                                    palette,
                                },
                                move |_window, cx| {
                                    view_close.update(cx, |this, cx| {
                                        this.draft_task = None;
                                        this.panel = ActiveLearningPanel::None;
                                        this.form_error = None;
                                        cx.notify();
                                    });
                                },
                            )),
                    )
                    .when(is_merge && !props.source_ids.is_empty(), |el| {
                        el.child(
                            h_flex()
                                .w_full()
                                .min_w_0()
                                .flex_wrap()
                                .items_center()
                                .gap(px(6.))
                                .child(
                                    div()
                                        .text_size(px(Metrics::TYPE_DESC))
                                        .text_color(palette.fg_muted)
                                        .child(format!(
                                            "Replaces {} sources:",
                                            props.source_ids.len()
                                        )),
                                )
                                .children(props.source_ids.iter().map(|sid| {
                                    neutral_badge(sid.clone(), palette).font_family(MONO_FONT)
                                })),
                        )
                    })
                    .when(!props.warnings.is_empty(), |el| {
                        el.child(
                            div()
                                .w_full()
                                .min_w_0()
                                .p(px(10.))
                                .rounded(px(Metrics::RADIUS_MD))
                                .bg(palette.warn_bg)
                                .border_1()
                                .border_color(palette.warn_border)
                                .text_size(px(Metrics::TYPE_DESC))
                                .text_color(palette.warn)
                                .child(props.warnings.join(" ")),
                        )
                    })
                    .when_some(self.form_error.as_ref(), |el, err| {
                        el.child(error_panel("learning-panel-error", err.clone(), palette, None))
                    })
                    .child(if props.drafting {
                        div()
                            .py(px(18.))
                            .text_size(px(Metrics::TYPE_DESC))
                            .text_color(palette.fg_muted)
                            .child("Synthesizing consolidated learning draft with server AI...")
                            .into_any_element()
                    } else if !props.loaded {
                        div()
                            .text_size(px(Metrics::TYPE_DESC))
                            .text_color(palette.fg_muted)
                            .child("Draft failed to load.")
                            .into_any_element()
                    } else {
                        v_flex()
                            .w_full()
                            .min_w_0()
                            .gap(px(10.))
                            .child(
                                h_flex()
                                    .w_full()
                                    .min_w_0()
                                    .flex_wrap()
                                    .gap(px(8.))
                                    .child(
                                        v_flex()
                                            .flex_1()
                                            .min_w(px(180.))
                                            .gap(px(4.))
                                            .child(
                                                div()
                                                    .text_size(px(Metrics::TYPE_DESC))
                                                    .text_color(palette.fg_muted)
                                                    .child(if is_merge {
                                                        "Target ID"
                                                    } else {
                                                        "ID slug (optional)"
                                                    }),
                                            )
                                            .child(
                                                Input::new(&self.form_inputs.id)
                                                    .small()
                                                    .h(px(Metrics::BTN_H))
                                                    .rounded(px(Metrics::RADIUS_MD)),
                                            ),
                                    )
                                    .child(
                                        v_flex()
                                            .flex_1()
                                            .min_w(px(200.))
                                            .gap(px(4.))
                                            .child(
                                                div()
                                                    .text_size(px(Metrics::TYPE_DESC))
                                                    .text_color(palette.fg_muted)
                                                    .child("Title"),
                                            )
                                            .child(
                                                Input::new(&self.form_inputs.title)
                                                    .small()
                                                    .h(px(Metrics::BTN_H))
                                                    .rounded(px(Metrics::RADIUS_MD)),
                                            ),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .w_full()
                                    .min_w_0()
                                    .flex_wrap()
                                    .items_end()
                                    .gap(px(8.))
                                    .child(
                                        v_flex()
                                            .gap(px(4.))
                                            .child(
                                                div()
                                                    .text_size(px(Metrics::TYPE_DESC))
                                                    .text_color(palette.fg_muted)
                                                    .child("Project"),
                                            )
                                            .child(project_picker),
                                    )
                                    .child(
                                        v_flex()
                                            .gap(px(4.))
                                            .child(
                                                div()
                                                    .text_size(px(Metrics::TYPE_DESC))
                                                    .text_color(palette.fg_muted)
                                                    .child("Category"),
                                            )
                                            .child(category_picker),
                                    )
                                    .child(
                                        v_flex()
                                            .gap(px(4.))
                                            .child(
                                                div()
                                                    .text_size(px(Metrics::TYPE_DESC))
                                                    .text_color(palette.fg_muted)
                                                    .child("Status"),
                                            )
                                            .child(status_picker),
                                    )
                                    .child(
                                        v_flex()
                                            .flex_1()
                                            .min_w(px(160.))
                                            .gap(px(4.))
                                            .child(
                                                div()
                                                    .text_size(px(Metrics::TYPE_DESC))
                                                    .text_color(palette.fg_muted)
                                                    .child("Languages (CSV)"),
                                            )
                                            .child(
                                                Input::new(&self.form_inputs.languages)
                                                    .small()
                                                    .h(px(Metrics::BTN_H))
                                                    .rounded(px(Metrics::RADIUS_MD)),
                                            ),
                                    ),
                            )
                            .child(
                                v_flex()
                                    .w_full()
                                    .min_w_0()
                                    .gap(px(4.))
                                    .child(
                                        h_flex()
                                            .w_full()
                                            .min_w_0()
                                            .items_center()
                                            .justify_between()
                                            .gap(px(8.))
                                            .child(
                                                div()
                                                    .text_size(px(Metrics::TYPE_DESC))
                                                    .text_color(palette.fg_muted)
                                                    .child("Rule content (Markdown)"),
                                            )
                                            .child(
                                                div()
                                                    .font_family(MONO_FONT)
                                                    .text_size(px(Metrics::TYPE_META))
                                                    .text_color(if over_soft_limit {
                                                        palette.warn
                                                    } else {
                                                        palette.fg_subtle
                                                    })
                                                    .child(format!(
                                                        "{content_chars} / {LEARNING_CONTENT_SOFT_LIMIT} chars"
                                                    )),
                                            ),
                                    )
                                    .child(
                                        Textarea::new(&self.form_inputs.content).disabled(self.busy),
                                    ),
                            )
                            .child(
                                v_flex()
                                    .w_full()
                                    .min_w_0()
                                    .gap(px(4.))
                                    .child(
                                        div()
                                            .text_size(px(Metrics::TYPE_DESC))
                                            .text_color(palette.fg_muted)
                                            .child("Evidence (optional)"),
                                    )
                                    .child(
                                        Textarea::new(&self.form_inputs.evidence)
                                            .disabled(self.busy),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .w_full()
                                    .items_center()
                                    .justify_end()
                                    .gap(px(8.))
                                    .when(is_merge, |el| {
                                        let regen_sources = regen_sources.clone();
                                        let view_regen = view_regen.clone();
                                        el.child(action_button(
                                            ActionButtonSpec {
                                                id: "learning-merge-regenerate".into(),
                                                label: Some("Regenerate".into()),
                                                icon: Some(IconName::RotateCcw),
                                                variant: ActionVariant::Secondary,
                                                size: ActionSize::Standard,
                                                disabled: !self.connected || self.busy,
                                                tooltip: None,
                                                palette,
                                            },
                                            move |window, cx| {
                                                view_regen.update(cx, |this, cx| {
                                                    this.start_merge_draft_for_ids(
                                                        regen_sources.clone(),
                                                        window,
                                                        cx,
                                                    );
                                                });
                                            },
                                        ))
                                    })
                                    .child(action_button(
                                        ActionButtonSpec {
                                            id: "learning-panel-submit".into(),
                                            label: Some(
                                                if self.busy {
                                                    "Saving..."
                                                } else if is_merge {
                                                    "Apply merge"
                                                } else {
                                                    "Create learning"
                                                }
                                                .into(),
                                            ),
                                            icon: Some(IconName::Check),
                                            variant: ActionVariant::Primary,
                                            size: ActionSize::Standard,
                                            disabled: self.busy,
                                            tooltip: None,
                                            palette,
                                        },
                                        move |window, cx| {
                                            view_submit.update(cx, |this, cx| {
                                                if is_merge {
                                                    this.submit_apply_merge(window, cx);
                                                } else {
                                                    this.submit_create_learning(window, cx);
                                                }
                                            });
                                        },
                                    )),
                            )
                            .into_any_element()
                    }),
            )
            .into_any_element()
    }

    fn set_panel_project(&mut self, next_project: String, cx: &mut Context<Self>) {
        match &mut self.panel {
            ActiveLearningPanel::Create { project, .. }
            | ActiveLearningPanel::MergeDraft { project, .. } => {
                *project = next_project;
                cx.notify();
            }
            ActiveLearningPanel::None => {}
        }
    }

    fn set_panel_category(&mut self, next_cat: pb::LearningCategory, cx: &mut Context<Self>) {
        match &mut self.panel {
            ActiveLearningPanel::Create { category, .. }
            | ActiveLearningPanel::MergeDraft { category, .. } => {
                *category = next_cat;
                cx.notify();
            }
            ActiveLearningPanel::None => {}
        }
    }

    fn set_panel_status(&mut self, next_status: pb::LearningStatus, cx: &mut Context<Self>) {
        match &mut self.panel {
            ActiveLearningPanel::Create { status, .. }
            | ActiveLearningPanel::MergeDraft { status, .. } => {
                *status = next_status;
                cx.notify();
            }
            ActiveLearningPanel::None => {}
        }
    }

    fn render_learning_card(
        &self,
        idx: usize,
        item: &LearningItem,
        now: i64,
        palette: ThemePalette,
        view: &Entity<Self>,
    ) -> AnyElement {
        let st_style = learning_status_style(item.status, palette);
        let editable = is_merge_eligible(item.status);
        let is_pending = self.pending_item_tasks.contains_key(&item.id);
        let is_selected = self.selected_merge_ids.contains(&item.id);
        let merge_full = self.selected_merge_ids.len() >= MAX_MERGE_LEARNINGS && !is_selected;
        let show_evidence = self.expanded_evidence.contains(&item.id);
        let is_editing_scope = self.editing_scope_id.as_deref() == Some(&item.id);
        let overlaps = self.overlaps.get(&item.id);

        let view = view.clone();
        let project_pill = if item.project.trim().is_empty() {
            neutral_badge("general", palette).into_any_element()
        } else {
            let proj = item.project.clone();
            let view_proj = view.clone();
            action_button(
                ActionButtonSpec {
                    id: format!("learning-proj-{idx}").into(),
                    label: Some(proj.clone().into()),
                    icon: None,
                    variant: ActionVariant::Secondary,
                    size: ActionSize::Row,
                    disabled: false,
                    tooltip: None,
                    palette,
                },
                move |_window, cx| {
                    view_proj.update(cx, |_, cx| {
                        cx.emit(LearningsViewEvent::Navigate(AppRoute::Project {
                            name: proj.clone(),
                        }));
                    });
                },
            )
        };

        let panel_open = !matches!(self.panel, ActiveLearningPanel::None);
        let merge_ready = (2..=MAX_MERGE_LEARNINGS).contains(&self.selected_merge_ids.len())
            && !self.busy
            && self.connected;

        surface_card(palette)
            .id(SharedString::from(format!("learning-card-{idx}")))
            .debug_selector(move || format!("learning-card-{idx}"))
            .border_color(if is_selected {
                palette.accent
            } else {
                palette.border
            })
            .p(px(14.))
            .child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .gap(px(10.))
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .items_start()
                            .justify_between()
                            .flex_wrap()
                            .gap(px(8.))
                            .child(
                                h_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .items_center()
                                    .flex_wrap()
                                    .gap(px(6.))
                                    .when(editable, |el| {
                                        let id_select = item.id.clone();
                                        let view_cb = view.clone();
                                        el.child(
                                            Checkbox::new(SharedString::from(format!(
                                                "learning-check-{idx}"
                                            )))
                                            .accessibility_label(format!(
                                                "Select {} for merge",
                                                item.id
                                            ))
                                            .checked(is_selected)
                                            .disabled(merge_full || is_pending)
                                            .small()
                                            .on_change(move |_, window, cx| {
                                                let id_select = id_select.clone();
                                                view_cb.update(cx, |this, cx| {
                                                    this.toggle_merge_id(id_select, window, cx);
                                                });
                                            }),
                                        )
                                    })
                                    .child(
                                        div()
                                            .min_w_0()
                                            .text_size(px(Metrics::TYPE_UI))
                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                            .text_color(palette.fg)
                                            .child(item.title.clone()),
                                    )
                                    .child(tone_badge(st_style.label, st_style.into()))
                                    .child(neutral_badge(
                                        learning_category_label(item.category),
                                        palette,
                                    ))
                                    .child(project_pill)
                                    .children(item.languages.iter().map(|lang| {
                                        tone_badge(
                                            lang.clone(),
                                            ToneStyle {
                                                bg: palette.ai_bg,
                                                border: palette.ai_border,
                                                fg: palette.ai,
                                            },
                                        )
                                        .font_family(MONO_FONT)
                                    })),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .font_family(MONO_FONT)
                                    .text_size(px(Metrics::TYPE_META))
                                    .text_color(palette.fg_subtle)
                                    .child(format!(
                                        "{} · {}",
                                        item.id,
                                        relative_time_label(item.updated_at, now)
                                    )),
                            ),
                    )
                    .child(
                        markdown_view(
                            SharedString::from(format!("learning-md-{}", item.id)),
                            item.content.clone(),
                            self.mermaid_plugin.clone(),
                            palette,
                        )
                        .on_link_click(open_safe_markdown_link),
                    )
                    .when(!item.evidence.trim().is_empty(), |el| {
                        let id_ev = item.id.clone();
                        let view_ev = view.clone();
                        el.child(
                            v_flex()
                                .w_full()
                                .min_w_0()
                                .gap(px(6.))
                                .child(disclosure_button(
                                    format!("learning-ev-toggle-{idx}"),
                                    show_evidence,
                                    "Evidence",
                                    palette,
                                    move |_window, cx| {
                                        view_ev.update(cx, |this, cx| {
                                            if !this.expanded_evidence.remove(&id_ev) {
                                                this.expanded_evidence.insert(id_ev.clone());
                                            }
                                            cx.notify();
                                        });
                                    },
                                ))
                                .when(show_evidence, |col| {
                                    col.child(
                                        div()
                                            .w_full()
                                            .min_w_0()
                                            .p(px(10.))
                                            .rounded(px(Metrics::RADIUS_MD))
                                            .bg(palette.surface_2)
                                            .border_1()
                                            .border_color(palette.border_subtle)
                                            .child(
                                                markdown_view(
                                                    SharedString::from(format!(
                                                        "learning-ev-md-{}",
                                                        item.id
                                                    )),
                                                    item.evidence.clone(),
                                                    self.mermaid_plugin.clone(),
                                                    palette,
                                                )
                                                .on_link_click(open_safe_markdown_link),
                                            ),
                                    )
                                }),
                        )
                    })
                    .when_some(overlaps.filter(|list| !list.is_empty()), |el, list| {
                        el.child(
                            h_flex()
                                .w_full()
                                .min_w_0()
                                .items_center()
                                .flex_wrap()
                                .gap(px(6.))
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .text_size(px(Metrics::TYPE_DESC))
                                        .font_weight(gpui::FontWeight::MEDIUM)
                                        .text_color(palette.warn)
                                        .child("Overlaps:"),
                                )
                                .children(list.iter().enumerate().map(|(ov_ix, ov)| {
                                    let eligible = is_merge_eligible(ov.status);
                                    let checked = self.selected_merge_ids.contains(&ov.id);
                                    let label = format!("{} ({:.2})", ov.id, ov.distance);
                                    if eligible {
                                        let toggle_id = ov.id.clone();
                                        let view_ov = view.clone();
                                        action_button(
                                            ActionButtonSpec {
                                                id: format!("learning-ov-{idx}-{ov_ix}").into(),
                                                label: Some(
                                                    if checked {
                                                        format!("Selected: {label}")
                                                    } else {
                                                        label
                                                    }
                                                    .into(),
                                                ),
                                                icon: None,
                                                variant: ActionVariant::Secondary,
                                                size: ActionSize::Row,
                                                disabled: false,
                                                tooltip: None,
                                                palette,
                                            },
                                            move |window, cx| {
                                                view_ov.update(cx, |this, cx| {
                                                    this.toggle_merge_id(
                                                        toggle_id.clone(),
                                                        window,
                                                        cx,
                                                    );
                                                });
                                            },
                                        )
                                    } else {
                                        tone_badge(
                                            label,
                                            ToneStyle {
                                                bg: palette.warn_bg,
                                                border: palette.warn_border,
                                                fg: palette.warn,
                                            },
                                        )
                                        .font_family(MONO_FONT)
                                        .into_any_element()
                                    }
                                })),
                        )
                    })
                    .when(is_editing_scope, |el| {
                        let scope_projects =
                            self.project_options(Some(&self.editing_scope_project));
                        let scope_proj = self.editing_scope_project.clone();
                        let mut scope_values = Vec::with_capacity(scope_projects.len() + 1);
                        let mut scope_options = Vec::with_capacity(scope_projects.len() + 1);
                        scope_values.push(String::new());
                        scope_options.push(SelectMenuOption::new(
                            "General",
                            scope_proj.trim().is_empty(),
                        ));
                        for p in scope_projects {
                            scope_options.push(SelectMenuOption::new(p.clone(), scope_proj == p));
                            scope_values.push(p);
                        }
                        let scope_entity = view.clone();
                        let view_scope_save = view.clone();
                        let view_scope_cancel = view.clone();
                        el.child(
                            h_flex()
                                .w_full()
                                .min_w_0()
                                .items_center()
                                .flex_wrap()
                                .gap(px(8.))
                                .p(px(10.))
                                .rounded(px(Metrics::RADIUS_MD))
                                .bg(palette.surface_2)
                                .border_1()
                                .border_color(palette.border_subtle)
                                .child(select_menu(
                                    SelectMenuSpec::new(
                                        DropdownButtonSpec {
                                            id: SharedString::from(format!(
                                                "learning-scope-proj-{idx}"
                                            )),
                                            label: if scope_proj.trim().is_empty() {
                                                "General".into()
                                            } else {
                                                scope_proj.into()
                                            },
                                            icon: None,
                                            size: ActionSize::Row,
                                            disabled: false,
                                            tooltip: None,
                                            palette,
                                        },
                                        scope_options,
                                    )
                                    .anchor(Anchor::TopLeft)
                                    .min_width(200.0)
                                    .search_placeholder("Search projects..."),
                                    move |opt_idx, _, cx| {
                                        if let Some(target) = scope_values.get(opt_idx) {
                                            scope_entity.update(cx, |this, cx| {
                                                this.editing_scope_project = target.clone();
                                                cx.notify();
                                            });
                                        }
                                    },
                                ))
                                .child(
                                    div().w(px(200.)).min_w_0().child(
                                        Input::new(&self.scope_langs_input)
                                            .small()
                                            .h(px(Metrics::ROW_BTN_H))
                                            .rounded(px(Metrics::RADIUS_SM)),
                                    ),
                                )
                                .child(action_button(
                                    ActionButtonSpec {
                                        id: format!("learning-scope-save-{idx}").into(),
                                        label: Some("Save scope".into()),
                                        icon: Some(IconName::Check),
                                        variant: if !panel_open && !merge_ready {
                                            ActionVariant::Primary
                                        } else {
                                            ActionVariant::Secondary
                                        },
                                        size: ActionSize::Row,
                                        disabled: is_pending,
                                        tooltip: None,
                                        palette,
                                    },
                                    move |window, cx| {
                                        view_scope_save.update(cx, |this, cx| {
                                            this.save_scope_edit(window, cx);
                                        });
                                    },
                                ))
                                .child(action_button(
                                    ActionButtonSpec {
                                        id: format!("learning-scope-cancel-{idx}").into(),
                                        label: Some("Cancel".into()),
                                        icon: None,
                                        variant: ActionVariant::Ghost,
                                        size: ActionSize::Row,
                                        disabled: false,
                                        tooltip: None,
                                        palette,
                                    },
                                    move |_window, cx| {
                                        view_scope_cancel.update(cx, |this, cx| {
                                            this.editing_scope_id = None;
                                            cx.notify();
                                        });
                                    },
                                )),
                        )
                    })
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .items_center()
                            .justify_between()
                            .flex_wrap()
                            .gap(px(6.))
                            .child(
                                h_flex()
                                    .items_center()
                                    .flex_wrap()
                                    .gap(px(6.))
                                    .when(item.status == pb::LearningStatus::Candidate, |row| {
                                        let id_approve = item.id.clone();
                                        let view_approve = view.clone();
                                        row.child(action_button(
                                            ActionButtonSpec {
                                                id: format!("learning-approve-{idx}").into(),
                                                label: Some("Approve".into()),
                                                icon: Some(IconName::Check),
                                                variant: ActionVariant::Secondary,
                                                size: ActionSize::Row,
                                                disabled: is_pending,
                                                tooltip: None,
                                                palette,
                                            },
                                            move |window, cx| {
                                                view_approve.update(cx, |this, cx| {
                                                    this.update_status(
                                                        id_approve.clone(),
                                                        pb::LearningStatus::Active,
                                                        window,
                                                        cx,
                                                    );
                                                });
                                            },
                                        ))
                                    })
                                    .when(item.status == pb::LearningStatus::Active, |row| {
                                        let id_archive = item.id.clone();
                                        let view_archive = view.clone();
                                        row.child(action_button(
                                            ActionButtonSpec {
                                                id: format!("learning-archive-{idx}").into(),
                                                label: Some("Archive".into()),
                                                icon: None,
                                                variant: ActionVariant::Secondary,
                                                size: ActionSize::Row,
                                                disabled: is_pending,
                                                tooltip: None,
                                                palette,
                                            },
                                            move |window, cx| {
                                                view_archive.update(cx, |this, cx| {
                                                    this.update_status(
                                                        id_archive.clone(),
                                                        pb::LearningStatus::Archived,
                                                        window,
                                                        cx,
                                                    );
                                                });
                                            },
                                        ))
                                    })
                                    .when(editable, |row| {
                                        let id_reject = item.id.clone();
                                        let view_reject = view.clone();
                                        row.child(action_button(
                                            ActionButtonSpec {
                                                id: format!("learning-reject-{idx}").into(),
                                                label: Some("Reject".into()),
                                                icon: None,
                                                variant: ActionVariant::Secondary,
                                                size: ActionSize::Row,
                                                disabled: is_pending,
                                                tooltip: None,
                                                palette,
                                            },
                                            move |window, cx| {
                                                view_reject.update(cx, |this, cx| {
                                                    this.update_status(
                                                        id_reject.clone(),
                                                        pb::LearningStatus::Rejected,
                                                        window,
                                                        cx,
                                                    );
                                                });
                                            },
                                        ))
                                    })
                                    .when(
                                        matches!(
                                            item.status,
                                            pb::LearningStatus::Archived
                                                | pb::LearningStatus::Rejected
                                        ),
                                        |row| {
                                            let id_restore = item.id.clone();
                                            let view_restore = view.clone();
                                            row.child(action_button(
                                                ActionButtonSpec {
                                                    id: format!("learning-restore-{idx}").into(),
                                                    label: Some("Restore".into()),
                                                    icon: None,
                                                    variant: ActionVariant::Secondary,
                                                    size: ActionSize::Row,
                                                    disabled: is_pending,
                                                    tooltip: None,
                                                    palette,
                                                },
                                                move |window, cx| {
                                                    view_restore.update(cx, |this, cx| {
                                                        this.update_status(
                                                            id_restore.clone(),
                                                            pb::LearningStatus::Active,
                                                            window,
                                                            cx,
                                                        );
                                                    });
                                                },
                                            ))
                                        },
                                    )
                                    .child({
                                        let id_delete = item.id.clone();
                                        let view_delete = view.clone();
                                        action_button(
                                            ActionButtonSpec {
                                                id: format!("learning-delete-{idx}").into(),
                                                label: Some("Delete".into()),
                                                icon: None,
                                                variant: ActionVariant::Ghost,
                                                size: ActionSize::Row,
                                                disabled: is_pending,
                                                tooltip: None,
                                                palette,
                                            },
                                            move |window, cx| {
                                                view_delete.update(cx, |this, cx| {
                                                    this.confirm_delete(
                                                        id_delete.clone(),
                                                        window,
                                                        cx,
                                                    );
                                                });
                                            },
                                        )
                                    }),
                            )
                            .when(editable, |el| {
                                let item_for_scope = item.clone();
                                let view_scope_btn = view.clone();
                                el.child(action_button(
                                    ActionButtonSpec {
                                        id: format!("learning-scope-btn-{idx}").into(),
                                        label: Some("Edit scope".into()),
                                        icon: None,
                                        variant: ActionVariant::Ghost,
                                        size: ActionSize::Row,
                                        disabled: is_pending,
                                        tooltip: None,
                                        palette,
                                    },
                                    move |window, cx| {
                                        view_scope_btn.update(cx, |this, cx| {
                                            this.open_scope_editor(&item_for_scope, window, cx);
                                        });
                                    },
                                ))
                            }),
                    ),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_list_learnings_filter_table() {
        struct FilterCase {
            status: LearningStatusFilter,
            project: ProjectScopeFilter,
            language: LanguageScopeFilter,
            category: LearningCategoryFilter,
            query: &'static str,
            want_project: &'static str,
            want_include_general: bool,
            want_all_statuses: bool,
            want_status: pb::LearningStatus,
            want_langs_none: bool,
        }
        let cases = [
            FilterCase {
                status: LearningStatusFilter::All,
                project: ProjectScopeFilter::All,
                language: LanguageScopeFilter::All,
                category: LearningCategoryFilter::All,
                query: "  sql  ",
                want_project: "",
                want_include_general: true,
                want_all_statuses: true,
                want_status: pb::LearningStatus::Unspecified,
                want_langs_none: false,
            },
            FilterCase {
                status: LearningStatusFilter::Candidate,
                project: ProjectScopeFilter::GeneralOnly,
                language: LanguageScopeFilter::AgnosticOnly,
                category: LearningCategoryFilter::Workflow,
                query: "",
                want_project: "general",
                want_include_general: false,
                want_all_statuses: false,
                want_status: pb::LearningStatus::Candidate,
                want_langs_none: true,
            },
            FilterCase {
                status: LearningStatusFilter::Active,
                project: ProjectScopeFilter::Project("krakozhia".to_string()),
                language: LanguageScopeFilter::Language("Rust".to_string()),
                category: LearningCategoryFilter::Engineering,
                query: "tuple",
                want_project: "krakozhia",
                want_include_general: false,
                want_all_statuses: false,
                want_status: pb::LearningStatus::Active,
                want_langs_none: false,
            },
        ];

        for case in cases {
            let filter = build_list_learnings_filter(
                case.status,
                &case.project,
                &case.language,
                case.category,
                case.query,
            );
            assert_eq!(filter.project, case.want_project);
            assert_eq!(filter.include_general, case.want_include_general);
            assert_eq!(filter.all_statuses, case.want_all_statuses);
            assert_eq!(filter.status, case.want_status);
            assert_eq!(filter.languages_none, case.want_langs_none);
            assert!(filter.include_overlaps);
            assert!(filter.include_facets);
        }
    }

    #[test]
    fn toggle_merge_selection_enforces_bound() {
        let mut selected = Vec::new();
        for idx in 1..=MAX_MERGE_LEARNINGS {
            assert!(toggle_merge_selection(
                &mut selected,
                &format!("l-{idx}"),
                MAX_MERGE_LEARNINGS
            ));
        }
        assert!(!toggle_merge_selection(
            &mut selected,
            "l-extra",
            MAX_MERGE_LEARNINGS
        ));
        assert_eq!(selected.len(), MAX_MERGE_LEARNINGS);
        assert!(toggle_merge_selection(
            &mut selected,
            "l-3",
            MAX_MERGE_LEARNINGS
        ));
        assert_eq!(selected.len(), MAX_MERGE_LEARNINGS - 1);
    }
}
