use std::collections::BTreeSet;
use std::rc::Rc;
use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    Anchor, AnyElement, App, AppContext as _, Context, Entity, EventEmitter,
    InteractiveElement as _, IntoElement, ListAlignment, ListOffset, ListState, ParentElement as _,
    SharedString, Styled as _, Subscription, Task, Window, div, list, px,
};
use gpui_component::WindowExt as _;
use gpui_component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_component::dialog::AlertDialog;
use gpui_component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_component::notification::NotificationType;
use gpui_component::scroll::Scrollbar;
use gpui_component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};
use gpui_kit_assets::IconName;

use crate::api::{
    GrpcClient, ListResourcesFilter, ResourceItem, SaveResourceParams, format_csv_tokens,
    parse_csv_tokens, relative_time_label,
};
use crate::pb;
use crate::state::{AppRoute, WorkspaceState, WorkspaceStore, WorkspaceStoreGlobal};
use crate::theme::{MONO_FONT, ThemePalette, ToneStyle};
use crate::ui::kit::{
    ActionButtonSpec, ActionSize, ActionVariant, DropdownButtonSpec, Metrics, SelectMenuOption,
    SelectMenuSpec, action_button, copy_button, empty_state, error_panel, markdown_view,
    neutral_badge, pane_header, select_menu, surface_card, tone_badge,
};
use crate::ui::mermaid::MermaidMarkdownPlugin;
use crate::ui::push_toast;
use crate::ui::review::badges::now_unix_secs;
use crate::ui::review::valid_http_url;

use super::{
    LanguageScopeFilter, ProjectScopeFilter, collect_project_options, open_safe_markdown_link,
    render_language_scope_menu, render_project_scope_menu, resolve_scope_filter,
};

const RESOURCES_LIST_LIMIT: i32 = 200;
const LIST_OVERDRAW_PX: f32 = 400.;
const QUERY_DEBOUNCE: Duration = Duration::from_millis(180);
const WORKSPACE_RELOAD_DEBOUNCE: Duration = Duration::from_millis(250);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResourcesListRow {
    Error,
    FormCard,
    EmptyState,
    Card(usize),
}

/// Events emitted from `ResourcesView` to `AppShell`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResourcesViewEvent {
    Navigate(AppRoute),
    OpenExternalUrl(String),
}

impl EventEmitter<ResourcesViewEvent> for ResourcesView {}

/// Builds a `ListResourcesFilter` aligned with backend `parseScopeFilter` semantics.
pub fn build_list_resources_filter(
    project: &ProjectScopeFilter,
    language: &LanguageScopeFilter,
    topic: &str,
    query: &str,
) -> ListResourcesFilter {
    let scope = resolve_scope_filter(project, language);
    let topic_trimmed = topic.trim().to_ascii_lowercase();
    ListResourcesFilter {
        project: scope.project,
        include_general: scope.include_general,
        languages: scope.languages,
        languages_none: scope.languages_none,
        include_agnostic: scope.include_agnostic,
        topics: if topic_trimmed.is_empty() {
            Vec::new()
        } else {
            vec![topic_trimmed]
        },
        q: query.trim().to_string(),
        limit: RESOURCES_LIST_LIMIT,
        include_facets: true,
    }
}

pub(crate) struct ResourceFormInputs {
    pub(crate) id: Entity<InputState>,
    pub(crate) title: Entity<InputState>,
    pub(crate) url: Entity<InputState>,
    pub(crate) languages: Entity<InputState>,
    pub(crate) topics: Entity<InputState>,
    pub(crate) when_to_read: Entity<TextareaState>,
    pub(crate) notes: Entity<TextareaState>,
}

#[derive(Clone, Default, PartialEq, Eq)]
struct ResourcesWorkspaceSignature {
    total_resources: i64,
    latest_activity_seq: u64,
}

fn workspace_resources_signature(state: &WorkspaceState) -> ResourcesWorkspaceSignature {
    let latest_activity_seq = state
        .recent_activity
        .iter()
        .filter(|entry| entry.kind == pb::WorkspaceActivityKind::Resource)
        .map(|entry| entry.seq)
        .max()
        .unwrap_or(0);
    ResourcesWorkspaceSignature {
        total_resources: state.stats.as_ref().map(|s| s.resources).unwrap_or(0),
        latest_activity_seq,
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ResourceFormSnapshot {
    id: String,
    project: String,
    title: String,
    url: String,
    languages: String,
    topics: String,
    when_to_read: String,
    notes: String,
}

/// Curated Reading Resources browser, creator, editor, and filter workbench.
pub struct ResourcesView {
    pub(crate) project_filter: ProjectScopeFilter,
    pub(crate) language_filter: LanguageScopeFilter,
    pub(crate) topic_filter: String,
    pub(crate) query: String,
    pub(crate) query_input: Entity<InputState>,
    resources: Vec<ResourceItem>,
    list_state: ListState,
    list_prefix_rows: Vec<ResourcesListRow>,
    list_rows: Vec<ResourcesListRow>,
    list_tail_len: usize,
    list_tail_is_empty: bool,
    known_projects: BTreeSet<String>,
    known_languages: BTreeSet<String>,
    known_topics: BTreeSet<String>,
    pub(crate) form_open: bool,
    pub(crate) editing_id: Option<String>,
    pub(crate) form_project: String,
    pub(crate) form_error: Option<String>,
    form_baseline: Option<ResourceFormSnapshot>,
    pub(crate) form_inputs: ResourceFormInputs,
    pub(crate) loading: bool,
    pub(crate) busy: bool,
    pub(crate) error: Option<String>,
    connected: bool,
    is_active: bool,
    stale: bool,
    load_generation: u64,
    connection_generation: u64,
    last_ws_sig: ResourcesWorkspaceSignature,
    mermaid_plugin: MermaidMarkdownPlugin,
    workspace_store: Option<Entity<WorkspaceStore>>,
    query_debounce_task: Option<Task<()>>,
    ws_debounce_task: Option<Task<()>>,
    load_task: Option<Task<()>>,
    action_task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl ResourcesView {
    /// Initializes resource filters, single-mounted create/edit form, and live workspace sync.
    pub fn new(connected: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let query_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Search curated resources...")
                .clean_on_escape()
        });
        let form_inputs = ResourceFormInputs {
            id: cx.new(|cx| InputState::new(window, cx).placeholder("auto-generated slug")),
            title: cx.new(|cx| InputState::new(window, cx).placeholder("Reference title...")),
            url: cx.new(|cx| InputState::new(window, cx).placeholder("https://...")),
            languages: cx.new(|cx| InputState::new(window, cx).placeholder("go, rust")),
            topics: cx.new(|cx| InputState::new(window, cx).placeholder("performance, sql")),
            when_to_read: cx.new(|cx| {
                TextareaState::new(window, cx)
                    .placeholder("Describe when an agent or developer should read this...")
                    .auto_grow(2, 6)
            }),
            notes: cx.new(|cx| {
                TextareaState::new(window, cx)
                    .placeholder("Optional Markdown summary or takeaways...")
                    .auto_grow(3, 10)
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
        let workspace_store = cx.try_global::<WorkspaceStoreGlobal>().map(|g| g.0.clone());
        let mut subscriptions = vec![query_sub];
        let mut known_projects = BTreeSet::new();
        let initial_sig = if let Some(ws) = &workspace_store {
            let state = &ws.read(cx).state;
            for proj in &state.projects {
                let slug = proj.project.trim();
                if !slug.is_empty() {
                    known_projects.insert(slug.to_string());
                }
            }
            workspace_resources_signature(state)
        } else {
            ResourcesWorkspaceSignature::default()
        };
        if let Some(ws) = &workspace_store {
            subscriptions.push(cx.observe(ws, |this, ws, cx| {
                this.on_workspace_changed(&ws, cx);
            }));
        }

        Self {
            project_filter: ProjectScopeFilter::All,
            language_filter: LanguageScopeFilter::All,
            topic_filter: String::new(),
            query: String::new(),
            query_input,
            resources: Vec::new(),
            list_state: ListState::new(0, ListAlignment::Top, px(LIST_OVERDRAW_PX)),
            list_prefix_rows: Vec::new(),
            list_rows: Vec::new(),
            list_tail_len: 0,
            list_tail_is_empty: true,
            known_projects,
            known_languages: BTreeSet::new(),
            known_topics: BTreeSet::new(),
            form_open: false,
            editing_id: None,
            form_project: String::new(),
            form_error: None,
            form_baseline: None,
            form_inputs,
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
            action_task: None,
            _subscriptions: subscriptions,
        }
    }

    /// Returns currently loaded curated resources.
    pub fn resources(&self) -> &[ResourceItem] {
        &self.resources
    }

    fn current_form_snapshot(&self, cx: &App) -> ResourceFormSnapshot {
        ResourceFormSnapshot {
            id: self.form_inputs.id.read(cx).value().to_string(),
            project: self.form_project.clone(),
            title: self.form_inputs.title.read(cx).value().to_string(),
            url: self.form_inputs.url.read(cx).value().to_string(),
            languages: self.form_inputs.languages.read(cx).value().to_string(),
            topics: self.form_inputs.topics.read(cx).value().to_string(),
            when_to_read: self.form_inputs.when_to_read.read(cx).value().to_string(),
            notes: self.form_inputs.notes.read(cx).value().to_string(),
        }
    }

    /// Returns true if an open resource form differs from the values loaded when opened.
    pub fn has_unsaved_drafts(&self, cx: &App) -> bool {
        if !self.form_open {
            return false;
        }
        let current = self.current_form_snapshot(cx);
        self.form_baseline
            .as_ref()
            .is_none_or(|baseline| *baseline != current)
    }

    /// Discards open resource form state when confirmed leaving `/resources`.
    pub fn discard_drafts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.form_open = false;
        self.editing_id = None;
        self.form_project.clear();
        self.form_error = None;
        self.form_baseline = None;
        for input in [
            &self.form_inputs.id,
            &self.form_inputs.title,
            &self.form_inputs.url,
            &self.form_inputs.languages,
            &self.form_inputs.topics,
        ] {
            input.update(cx, |i, cx| i.set_value("", window, cx));
        }
        for textarea in [&self.form_inputs.when_to_read, &self.form_inputs.notes] {
            textarea.update(cx, |i, cx| i.set_value("", window, cx));
        }
        cx.notify();
    }

    /// Tracks active route state and loads resources when navigating to `AppRoute::Resources`.
    pub fn set_active(&mut self, active: bool, cx: &mut Context<Self>) {
        if self.is_active == active {
            return;
        }
        self.is_active = active;
        if active
            && self.connected
            && (self.resources.is_empty() || self.stale || self.error.is_some())
            && self.load_task.is_none()
        {
            let show_spinner = self.resources.is_empty();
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
            && !self.resources.is_empty()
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
        let mut next_prefix = Vec::with_capacity(2);
        if self.error.is_some() {
            next_prefix.push(ResourcesListRow::Error);
        }
        if self.form_open {
            next_prefix.push(ResourcesListRow::FormCard);
        }

        let next_tail_is_empty = !self.connected
            || (self.loading && self.resources.is_empty())
            || self.resources.is_empty();
        let next_tail_len = if next_tail_is_empty {
            1
        } else {
            self.resources.len()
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
                self.list_rows.push(ResourcesListRow::EmptyState);
            } else {
                self.list_rows
                    .extend((0..self.resources.len()).map(ResourcesListRow::Card));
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

    /// Resets cached resources across connection switches.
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
        self.action_task = None;
        self.resources.clear();
        self.form_open = false;
        self.editing_id = None;
        self.form_project.clear();
        self.form_error = None;
        self.form_baseline = None;
        self.loading = false;
        self.busy = false;
        self.error = None;
        self.connected = connected;
        self.stale = connected && !self.is_active;
        if clear_filters {
            self.project_filter = ProjectScopeFilter::All;
            self.language_filter = LanguageScopeFilter::All;
            self.topic_filter.clear();
            self.query.clear();
            self.known_projects.clear();
            self.known_languages.clear();
            self.known_topics.clear();
            self.query_input
                .update(cx, |input, cx| input.set_value("", window, cx));
        }
        if let Some(ws) = &self.workspace_store {
            let state = &ws.read(cx).state;
            for proj in &state.projects {
                let slug = proj.project.trim();
                if !slug.is_empty() {
                    self.known_projects.insert(slug.to_string());
                }
            }
            self.last_ws_sig = workspace_resources_signature(state);
        }
        self.scroll_list_to_top();
        if connected && self.is_active {
            self.reload(true, cx);
        } else {
            cx.notify();
        }
    }

    /// Stops in-flight RPCs on disconnect without losing open form text.
    pub fn disconnect_for_connection(&mut self, cx: &mut Context<Self>) {
        self.load_generation = self.load_generation.wrapping_add(1);
        self.connection_generation = self.connection_generation.wrapping_add(1);
        self.query_debounce_task = None;
        self.ws_debounce_task = None;
        self.load_task = None;
        self.action_task = None;
        self.loading = false;
        self.busy = false;
        self.connected = false;
        cx.notify();
    }

    /// Reloads resources on reconnect recovery while active if missing, stale, or errored.
    pub fn reload_if_needed_on_recovery(&mut self, cx: &mut Context<Self>) {
        self.connected = true;
        if self.is_active
            && self.load_task.is_none()
            && (self.error.is_some() || self.stale || self.resources.is_empty())
        {
            let show_spinner = self.resources.is_empty();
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
        if show_spinner && self.resources.is_empty() {
            self.loading = true;
        }
        self.error = None;

        let filter = build_list_resources_filter(
            &self.project_filter,
            &self.language_filter,
            &self.topic_filter,
            &self.query,
        );
        let call = cx.read_global::<GrpcClient, _>(|client, _| client.list_resources(filter));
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
                            let t = p.trim();
                            if !t.is_empty() {
                                this.known_projects.insert(t.to_string());
                            }
                        }
                        for l in res.facets.languages {
                            let t = l.trim();
                            if !t.is_empty() {
                                this.known_languages.insert(t.to_string());
                            }
                        }
                        for topic in res.facets.topics {
                            let t = topic.trim();
                            if !t.is_empty() {
                                this.known_topics.insert(t.to_string());
                            }
                        }
                        for item in &res.resources {
                            if !item.project.trim().is_empty() {
                                this.known_projects.insert(item.project.trim().to_string());
                            }
                            for lang in &item.languages {
                                if !lang.trim().is_empty() {
                                    this.known_languages.insert(lang.trim().to_string());
                                }
                            }
                            for topic in &item.topics {
                                if !topic.trim().is_empty() {
                                    this.known_topics.insert(topic.trim().to_string());
                                }
                            }
                        }
                        this.resources = res.resources;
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
        let mut proj_added = false;
        for proj in &state.projects {
            let slug = proj.project.trim();
            if !slug.is_empty() && self.known_projects.insert(slug.to_string()) {
                proj_added = true;
            }
        }
        let next_sig = workspace_resources_signature(state);
        if next_sig == self.last_ws_sig {
            if proj_added {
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
        self.project_filter = ProjectScopeFilter::All;
        self.language_filter = LanguageScopeFilter::All;
        self.topic_filter.clear();
        self.query.clear();
        self.query_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.scroll_list_to_top();
        self.reload(true, cx);
    }

    pub(crate) fn open_create_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.form_open = true;
        self.editing_id = None;
        self.form_error = None;
        self.form_project = match &self.project_filter {
            ProjectScopeFilter::Project(p) => p.clone(),
            ProjectScopeFilter::All | ProjectScopeFilter::GeneralOnly => String::new(),
        };
        let default_lang = match &self.language_filter {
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
            .url
            .update(cx, |i, cx| i.set_value("", window, cx));
        self.form_inputs
            .languages
            .update(cx, |i, cx| i.set_value(default_lang.clone(), window, cx));
        self.form_inputs.topics.update(cx, |i, cx| {
            i.set_value(self.topic_filter.clone(), window, cx)
        });
        self.form_inputs
            .when_to_read
            .update(cx, |i, cx| i.set_value("", window, cx));
        self.form_inputs
            .notes
            .update(cx, |i, cx| i.set_value("", window, cx));
        self.form_baseline = Some(ResourceFormSnapshot {
            id: String::new(),
            project: self.form_project.clone(),
            title: String::new(),
            url: String::new(),
            languages: default_lang,
            topics: self.topic_filter.clone(),
            when_to_read: String::new(),
            notes: String::new(),
        });
        self.scroll_list_to_top();
        cx.notify();
    }

    pub(crate) fn open_edit_form(
        &mut self,
        item: &ResourceItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.form_open = true;
        self.editing_id = Some(item.id.clone());
        self.form_error = None;
        self.form_project = item.project.clone();
        let langs_csv = format_csv_tokens(&item.languages);
        let topics_csv = format_csv_tokens(&item.topics);
        self.form_inputs
            .id
            .update(cx, |i, cx| i.set_value(item.id.clone(), window, cx));
        self.form_inputs
            .title
            .update(cx, |i, cx| i.set_value(item.title.clone(), window, cx));
        self.form_inputs
            .url
            .update(cx, |i, cx| i.set_value(item.url.clone(), window, cx));
        self.form_inputs.languages.update(cx, |i, cx| {
            i.set_value(langs_csv.clone(), window, cx);
        });
        self.form_inputs.topics.update(cx, |i, cx| {
            i.set_value(topics_csv.clone(), window, cx);
        });
        self.form_inputs.when_to_read.update(cx, |i, cx| {
            i.set_value(item.when_to_read.clone(), window, cx)
        });
        self.form_inputs
            .notes
            .update(cx, |i, cx| i.set_value(item.notes.clone(), window, cx));
        self.form_baseline = Some(ResourceFormSnapshot {
            id: item.id.clone(),
            project: item.project.clone(),
            title: item.title.clone(),
            url: item.url.clone(),
            languages: langs_csv,
            topics: topics_csv,
            when_to_read: item.when_to_read.clone(),
            notes: item.notes.clone(),
        });
        self.scroll_list_to_top();
        cx.notify();
    }

    pub(crate) fn submit_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.connected || self.busy {
            return;
        }
        let title = self.form_inputs.title.read(cx).value().trim().to_string();
        let raw_url = self.form_inputs.url.read(cx).value().trim().to_string();
        let when_to_read = self
            .form_inputs
            .when_to_read
            .read(cx)
            .value()
            .trim()
            .to_string();
        if title.is_empty() {
            self.form_error = Some("Title is required.".to_string());
            cx.notify();
            return;
        }
        let Some(safe_url) = valid_http_url(&raw_url) else {
            self.form_error = Some("URL must be a valid http:// or https:// address.".to_string());
            cx.notify();
            return;
        };
        if when_to_read.is_empty() {
            self.form_error = Some("'When to read' description is required.".to_string());
            cx.notify();
            return;
        }
        let id = self
            .editing_id
            .clone()
            .unwrap_or_else(|| self.form_inputs.id.read(cx).value().trim().to_string());
        let params = SaveResourceParams {
            id,
            project: self.form_project.trim().to_string(),
            languages: parse_csv_tokens(self.form_inputs.languages.read(cx).value().as_ref()),
            topics: parse_csv_tokens(self.form_inputs.topics.read(cx).value().as_ref()),
            title,
            url: safe_url,
            when_to_read,
            notes: self.form_inputs.notes.read(cx).value().trim().to_string(),
            source_agent: "human".to_string(),
        };
        let is_edit = self.editing_id.is_some();
        let conn_gen = self.connection_generation;
        self.busy = true;
        self.form_error = None;
        let call = cx.read_global::<GrpcClient, _>(|client, _| client.save_resource(params));
        self.action_task = Some(cx.spawn_in(window, async move |view, cx| {
            let outcome = call.recv().await;
            let _ = view.update_in(cx, |this, window, cx| {
                if this.connection_generation != conn_gen {
                    return;
                }
                this.busy = false;
                this.action_task = None;
                match outcome {
                    Ok(saved) => {
                        this.form_open = false;
                        this.editing_id = None;
                        this.form_error = None;
                        this.form_baseline = None;
                        let verb = if is_edit { "Updated" } else { "Saved" };
                        push_toast(
                            window,
                            NotificationType::Success,
                            format!("{verb} resource {}", saved.id),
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

    fn confirm_delete(
        &mut self,
        id: String,
        title: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let weak = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert: AlertDialog, _, _| {
            let weak = weak.clone();
            let target_id = id.clone();
            alert
                .confirm()
                .title(format!("Delete resource {title}?"))
                .description(format!(
                    "Permanently delete curated resource '{target_id}'."
                ))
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
        if self.busy || !self.connected {
            return;
        }
        let conn_gen = self.connection_generation;
        self.busy = true;
        let call = cx.read_global::<GrpcClient, _>(|client, _| client.delete_resource(id.clone()));
        self.action_task = Some(cx.spawn_in(window, async move |view, cx| {
            let outcome = call.recv().await;
            let _ = view.update_in(cx, |this, window, cx| {
                if this.connection_generation != conn_gen {
                    return;
                }
                this.busy = false;
                this.action_task = None;
                match outcome {
                    Ok(_) => {
                        if this.editing_id.as_deref() == Some(&id) {
                            this.form_open = false;
                            this.editing_id = None;
                            this.form_baseline = None;
                        }
                        push_toast(
                            window,
                            NotificationType::Success,
                            format!("Deleted resource {id}"),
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
        }));
        cx.notify();
    }

    fn project_options(&self, extra: Option<&str>) -> Vec<String> {
        collect_project_options(&self.known_projects, &self.project_filter, extra)
    }
}

impl gpui::Render for ResourcesView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = ThemePalette::for_mode(cx.theme().mode);
        let now = now_unix_secs();

        let project_options = self.project_options(None);
        let proj_entity = cx.entity();
        let project_menu = render_project_scope_menu(
            "resources-project-filter",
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
            "resources-lang-filter",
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

        let topic_options: Vec<String> = self.known_topics.iter().cloned().collect();
        let active_topic = self.topic_filter.clone();
        let topic_entity = cx.entity();
        let mut topic_values = Vec::with_capacity(topic_options.len() + 1);
        let mut topic_menu_options = Vec::with_capacity(topic_options.len() + 1);
        topic_values.push(String::new());
        topic_menu_options.push(SelectMenuOption::new("All topics", active_topic.is_empty()));
        for topic in topic_options {
            topic_menu_options.push(SelectMenuOption::new(topic.clone(), active_topic == topic));
            topic_values.push(topic);
        }
        let topic_menu = select_menu(
            SelectMenuSpec::new(
                DropdownButtonSpec {
                    id: "resources-topic-filter".into(),
                    label: if active_topic.is_empty() {
                        "All topics".into()
                    } else {
                        format!("Topic: {active_topic}").into()
                    },
                    icon: None,
                    size: ActionSize::Standard,
                    disabled: false,
                    tooltip: None,
                    palette,
                },
                topic_menu_options,
            )
            .anchor(Anchor::TopLeft)
            .min_width(200.0)
            .search_placeholder("Search topics..."),
            move |idx, _, cx| {
                if let Some(target) = topic_values.get(idx) {
                    topic_entity.update(cx, |this, cx| {
                        this.topic_filter = target.clone();
                        this.scroll_list_to_top();
                        this.reload(true, cx);
                    });
                }
            },
        );

        let has_active_filters = self.project_filter != ProjectScopeFilter::All
            || self.language_filter != LanguageScopeFilter::All
            || !self.topic_filter.is_empty()
            || !self.query.is_empty();

        let view_add = cx.entity();
        let view_clear = cx.entity();

        let add_btn = action_button(
            ActionButtonSpec {
                id: "resources-add-btn".into(),
                label: Some("Add resource".into()),
                icon: Some(IconName::Plus),
                variant: if self.form_open {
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
                view_add.update(cx, |this, cx| this.open_create_form(window, cx));
            },
        );

        let header = v_flex()
            .debug_selector(|| "resources-header".to_string())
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
                "Curated resources",
                Some(
                    format!(
                        "{} references surfaced across project, language, and topic filters",
                        self.resources.len()
                    )
                    .into(),
                ),
                None,
                Some(add_btn),
                palette,
            ))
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
                    .child(topic_menu)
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
                                id: "resources-clear-filters".into(),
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
                .render_list_row(ix, now, palette, &list_view);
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

        v_flex()
            .id("resources-view")
            .size_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .child(header)
            .child(
                div()
                    .id("resources-view-scroll")
                    .debug_selector(|| "resources-view-scroll".to_string())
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
    }
}

impl ResourcesView {
    fn render_list_row(
        &self,
        ix: usize,
        now: i64,
        palette: ThemePalette,
        view: &Entity<Self>,
    ) -> AnyElement {
        match self.list_rows.get(ix).copied() {
            Some(ResourcesListRow::Error) => match &self.error {
                Some(err) => error_panel("resources-view-error", err.clone(), palette, None),
                None => div().into_any_element(),
            },
            Some(ResourcesListRow::FormCard) => self.render_form_card(palette, view),
            Some(ResourcesListRow::EmptyState) => {
                if !self.connected {
                    surface_card(palette)
                        .child(empty_state(
                            IconName::Unplug,
                            "Connection required",
                            "Connect to Krakozhia in Settings to manage curated resources.",
                            None,
                            palette,
                        ))
                        .into_any_element()
                } else if self.loading && self.resources.is_empty() {
                    surface_card(palette)
                        .child(empty_state(
                            IconName::Bookmark,
                            "Loading resources",
                            "Loading curated reading resources...",
                            None,
                            palette,
                        ))
                        .into_any_element()
                } else {
                    surface_card(palette)
                        .child(empty_state(
                            IconName::Bookmark,
                            "No curated resources",
                            "No curated resources match the active filters.",
                            None,
                            palette,
                        ))
                        .into_any_element()
                }
            }
            Some(ResourcesListRow::Card(idx)) => match self.resources.get(idx) {
                Some(res) => self.render_resource_card(idx, res, now, palette, view),
                None => div().into_any_element(),
            },
            None => div().into_any_element(),
        }
    }

    fn render_form_card(&self, palette: ThemePalette, view: &Entity<Self>) -> AnyElement {
        let is_edit = self.editing_id.is_some();
        let project_options = self.project_options(Some(&self.form_project));
        let cur_proj = self.form_project.clone();
        let entity = view.clone();

        let mut proj_values = Vec::with_capacity(project_options.len() + 1);
        let mut proj_menu_options = Vec::with_capacity(project_options.len() + 1);
        proj_values.push(String::new());
        proj_menu_options.push(SelectMenuOption::new(
            "General (all projects)",
            cur_proj.trim().is_empty(),
        ));
        for p in project_options {
            proj_menu_options.push(SelectMenuOption::new(p.clone(), cur_proj == p));
            proj_values.push(p);
        }
        let project_picker = select_menu(
            SelectMenuSpec::new(
                DropdownButtonSpec {
                    id: "resource-form-project".into(),
                    label: if cur_proj.trim().is_empty() {
                        "General (all projects)".into()
                    } else {
                        cur_proj.into()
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
                        this.form_project = target.clone();
                        cx.notify();
                    });
                }
            },
        );

        let view_cancel = view.clone();
        let view_submit = view.clone();

        surface_card(palette)
            .id("resource-form-card")
            .border_color(palette.accent)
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
                                    .child(if is_edit {
                                        "Edit curated resource"
                                    } else {
                                        "Add curated resource"
                                    }),
                            )
                            .child(action_button(
                                ActionButtonSpec {
                                    id: "resource-form-cancel".into(),
                                    label: Some("Cancel".into()),
                                    icon: Some(IconName::X),
                                    variant: ActionVariant::Ghost,
                                    size: ActionSize::Row,
                                    disabled: false,
                                    tooltip: None,
                                    palette,
                                },
                                move |_window, cx| {
                                    view_cancel.update(cx, |this, cx| {
                                        this.form_open = false;
                                        this.editing_id = None;
                                        this.form_error = None;
                                        cx.notify();
                                    });
                                },
                            )),
                    )
                    .when_some(self.form_error.as_ref(), |el, err| {
                        el.child(error_panel(
                            "resource-form-error",
                            err.clone(),
                            palette,
                            None,
                        ))
                    })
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
                                            .child("Title"),
                                    )
                                    .child(
                                        Input::new(&self.form_inputs.title)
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
                                            .child("URL (http/https)"),
                                    )
                                    .child(
                                        Input::new(&self.form_inputs.url)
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
                            .when(!is_edit, |el| {
                                el.child(
                                    v_flex()
                                        .flex_1()
                                        .min_w(px(150.))
                                        .gap(px(4.))
                                        .child(
                                            div()
                                                .text_size(px(Metrics::TYPE_DESC))
                                                .text_color(palette.fg_muted)
                                                .child("ID slug (optional)"),
                                        )
                                        .child(
                                            Input::new(&self.form_inputs.id)
                                                .small()
                                                .h(px(Metrics::BTN_H))
                                                .rounded(px(Metrics::RADIUS_MD)),
                                        ),
                                )
                            })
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
                                            .child("Topics (CSV)"),
                                    )
                                    .child(
                                        Input::new(&self.form_inputs.topics)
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
                                div()
                                    .text_size(px(Metrics::TYPE_DESC))
                                    .text_color(palette.fg_muted)
                                    .child("When to read"),
                            )
                            .child(
                                Textarea::new(&self.form_inputs.when_to_read).disabled(self.busy),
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
                                    .child("Notes (Markdown, optional)"),
                            )
                            .child(Textarea::new(&self.form_inputs.notes).disabled(self.busy)),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .justify_end()
                            .child(action_button(
                                ActionButtonSpec {
                                    id: "resource-form-submit".into(),
                                    label: Some(
                                        if self.busy {
                                            "Saving..."
                                        } else if is_edit {
                                            "Update resource"
                                        } else {
                                            "Save resource"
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
                                    view_submit.update(cx, |this, cx| this.submit_form(window, cx));
                                },
                            )),
                    ),
            )
            .into_any_element()
    }

    fn render_resource_card(
        &self,
        idx: usize,
        item: &ResourceItem,
        now: i64,
        palette: ThemePalette,
        view: &Entity<Self>,
    ) -> AnyElement {
        let safe_url = valid_http_url(&item.url);
        let id_del = item.id.clone();
        let title_del = item.title.clone();
        let item_for_edit = item.clone();
        let view_proj = view.clone();
        let view_edit = view.clone();
        let view_del = view.clone();
        let view_url = view.clone();

        let project_chip = if item.project.trim().is_empty() {
            neutral_badge("general", palette).into_any_element()
        } else {
            let proj = item.project.clone();
            action_button(
                ActionButtonSpec {
                    id: format!("res-proj-{idx}").into(),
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
                        cx.emit(ResourcesViewEvent::Navigate(AppRoute::Project {
                            name: proj.clone(),
                        }));
                    });
                },
            )
        };

        surface_card(palette)
            .id(SharedString::from(format!("resource-card-{idx}")))
            .debug_selector(move || format!("resource-card-{idx}"))
            .p(px(14.))
            .child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .gap(px(8.))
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
                                    .child(match safe_url {
                                        Some(url) => Button::new(SharedString::from(format!(
                                            "res-link-{idx}"
                                        )))
                                        .link()
                                        .small()
                                        .icon(IconName::ExternalLink)
                                        .label(item.title.clone())
                                        .on_click(move |_, _, cx| {
                                            let url = url.clone();
                                            view_url.update(cx, |_, cx| {
                                                cx.emit(ResourcesViewEvent::OpenExternalUrl(url));
                                            });
                                        })
                                        .into_any_element(),
                                        None => div()
                                            .min_w_0()
                                            .text_size(px(Metrics::TYPE_UI))
                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                            .text_color(palette.fg)
                                            .child(item.title.clone())
                                            .into_any_element(),
                                    })
                                    .child(project_chip)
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
                                    }))
                                    .children(
                                        item.topics
                                            .iter()
                                            .map(|topic| neutral_badge(topic.clone(), palette)),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .flex_shrink_0()
                                    .items_center()
                                    .gap(px(6.))
                                    .child(
                                        div()
                                            .font_family(MONO_FONT)
                                            .text_size(px(Metrics::TYPE_META))
                                            .text_color(palette.fg_subtle)
                                            .child(format!(
                                                "{} · {}",
                                                item.id,
                                                relative_time_label(item.updated_at, now)
                                            )),
                                    )
                                    .child(
                                        copy_button(
                                            format!("res-copy-{idx}"),
                                            item.url.clone(),
                                            ActionSize::Row,
                                            palette,
                                        )
                                        .tooltip("Copy URL"),
                                    )
                                    .child(action_button(
                                        ActionButtonSpec {
                                            id: format!("res-edit-{idx}").into(),
                                            label: Some("Edit".into()),
                                            icon: None,
                                            variant: ActionVariant::Secondary,
                                            size: ActionSize::Row,
                                            disabled: self.busy,
                                            tooltip: None,
                                            palette,
                                        },
                                        move |window, cx| {
                                            view_edit.update(cx, |this, cx| {
                                                this.open_edit_form(&item_for_edit, window, cx);
                                            });
                                        },
                                    ))
                                    .child(action_button(
                                        ActionButtonSpec {
                                            id: format!("res-del-{idx}").into(),
                                            label: Some("Delete".into()),
                                            icon: None,
                                            variant: ActionVariant::Ghost,
                                            size: ActionSize::Row,
                                            disabled: self.busy,
                                            tooltip: None,
                                            palette,
                                        },
                                        move |window, cx| {
                                            view_del.update(cx, |this, cx| {
                                                this.confirm_delete(
                                                    id_del.clone(),
                                                    title_del.clone(),
                                                    window,
                                                    cx,
                                                );
                                            });
                                        },
                                    )),
                            ),
                    )
                    .when(!item.url.trim().is_empty(), |el| {
                        el.child(
                            div()
                                .min_w_0()
                                .font_family(MONO_FONT)
                                .text_size(px(Metrics::TYPE_DESC))
                                .text_color(palette.fg_subtle)
                                .truncate()
                                .child(item.url.clone()),
                        )
                    })
                    .when(!item.when_to_read.trim().is_empty(), |el| {
                        el.child(
                            h_flex()
                                .w_full()
                                .min_w_0()
                                .items_start()
                                .gap(px(6.))
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .text_size(px(Metrics::TYPE_DESC))
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(palette.fg_muted)
                                        .child("When to read:"),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_size(px(Metrics::TYPE_DESC))
                                        .text_color(palette.fg)
                                        .child(item.when_to_read.clone()),
                                ),
                        )
                    })
                    .when(!item.notes.trim().is_empty(), |el| {
                        el.child(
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
                                        SharedString::from(format!("res-notes-md-{}", item.id)),
                                        item.notes.clone(),
                                        self.mermaid_plugin.clone(),
                                        palette,
                                    )
                                    .on_link_click(open_safe_markdown_link),
                                ),
                        )
                    }),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_list_resources_filter_table() {
        struct ResourceFilterCase {
            project: ProjectScopeFilter,
            language: LanguageScopeFilter,
            topic: &'static str,
            query: &'static str,
            want_project: &'static str,
            want_include_general: bool,
            want_langs_none: bool,
            want_topics: &'static [&'static str],
        }
        let cases = [
            ResourceFilterCase {
                project: ProjectScopeFilter::All,
                language: LanguageScopeFilter::All,
                topic: "",
                query: " perf ",
                want_project: "",
                want_include_general: true,
                want_langs_none: false,
                want_topics: &[],
            },
            ResourceFilterCase {
                project: ProjectScopeFilter::GeneralOnly,
                language: LanguageScopeFilter::AgnosticOnly,
                topic: " SQL ",
                query: "",
                want_project: "general",
                want_include_general: false,
                want_langs_none: true,
                want_topics: &["sql"],
            },
            ResourceFilterCase {
                project: ProjectScopeFilter::Project("krakozhia".to_string()),
                language: LanguageScopeFilter::Language("Go".to_string()),
                topic: "grpc",
                query: "",
                want_project: "krakozhia",
                want_include_general: false,
                want_langs_none: false,
                want_topics: &["grpc"],
            },
        ];

        for case in cases {
            let filter =
                build_list_resources_filter(&case.project, &case.language, case.topic, case.query);
            assert_eq!(filter.project, case.want_project);
            assert_eq!(filter.include_general, case.want_include_general);
            assert_eq!(filter.languages_none, case.want_langs_none);
            let expected_topics: Vec<String> =
                case.want_topics.iter().map(|s| (*s).to_string()).collect();
            assert_eq!(filter.topics, expected_topics);
            assert!(filter.include_facets);
        }
    }
}
