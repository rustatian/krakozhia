use std::collections::BTreeSet;
use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _,
    IntoElement, ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, Task, Window, div, px,
};
use gpui_component::WindowExt as _;
use gpui_component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_component::clipboard::Clipboard;
use gpui_component::dialog::AlertDialog;
use gpui_component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_component::notification::NotificationType;
use gpui_component::text::TextView;
use gpui_component::{ActiveTheme as _, Disableable as _, Sizable as _, h_flex, v_flex};
use gpui_kit_assets::IconName;

use crate::api::{
    GrpcClient, ListResourcesFilter, ResourceItem, SaveResourceParams, format_csv_tokens,
    parse_csv_tokens, relative_time_label,
};
use crate::assets::{ICON_MICRO, lucide_icon};
use crate::pb;
use crate::state::{AppRoute, WorkspaceState, WorkspaceStore, WorkspaceStoreGlobal};
use crate::theme::{GruvboxPalette, MONO_FONT};
use crate::ui::mermaid::MermaidMarkdownPlugin;
use crate::ui::push_toast;
use crate::ui::review::badges::{now_unix_secs, tone_pill};
use crate::ui::review::valid_http_url;

use super::{
    LanguageScopeFilter, ProjectScopeFilter, render_empty_section, render_error_banner,
    resolve_scope_filter,
};

const RESOURCES_LIST_LIMIT: i32 = 200;
const QUERY_DEBOUNCE: Duration = Duration::from_millis(180);
const WORKSPACE_RELOAD_DEBOUNCE: Duration = Duration::from_millis(250);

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

/// Curated Reading Resources browser, creator, editor, and filter workbench.
pub struct ResourcesView {
    pub(crate) project_filter: ProjectScopeFilter,
    pub(crate) language_filter: LanguageScopeFilter,
    pub(crate) topic_filter: String,
    pub(crate) query: String,
    pub(crate) query_input: Entity<InputState>,
    resources: Vec<ResourceItem>,
    known_projects: BTreeSet<String>,
    known_languages: BTreeSet<String>,
    known_topics: BTreeSet<String>,
    pub(crate) form_open: bool,
    pub(crate) editing_id: Option<String>,
    pub(crate) form_project: String,
    pub(crate) form_error: Option<String>,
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
            known_projects,
            known_languages: BTreeSet::new(),
            known_topics: BTreeSet::new(),
            form_open: false,
            editing_id: None,
            form_project: String::new(),
            form_error: None,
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

    /// Returns true if an open resource form has unsaved user edits.
    pub fn has_unsaved_drafts(&self, cx: &App) -> bool {
        if !self.form_open {
            return false;
        }
        !self.form_inputs.title.read(cx).value().trim().is_empty()
            || !self.form_inputs.url.read(cx).value().trim().is_empty()
            || !self
                .form_inputs
                .when_to_read
                .read(cx)
                .value()
                .trim()
                .is_empty()
            || !self.form_inputs.notes.read(cx).value().trim().is_empty()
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
        if self.is_active {
            self.stale = false;
            self.reload(true, cx);
        } else {
            self.stale = true;
            cx.notify();
        }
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
        self.form_error = None;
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
            .update(cx, |i, cx| i.set_value(default_lang, window, cx));
        self.form_inputs.topics.update(cx, |i, cx| {
            i.set_value(self.topic_filter.clone(), window, cx)
        });
        self.form_inputs
            .when_to_read
            .update(cx, |i, cx| i.set_value("", window, cx));
        self.form_inputs
            .notes
            .update(cx, |i, cx| i.set_value("", window, cx));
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
            i.set_value(format_csv_tokens(&item.languages), window, cx);
        });
        self.form_inputs.topics.update(cx, |i, cx| {
            i.set_value(format_csv_tokens(&item.topics), window, cx);
        });
        self.form_inputs.when_to_read.update(cx, |i, cx| {
            i.set_value(item.when_to_read.clone(), window, cx)
        });
        self.form_inputs
            .notes
            .update(cx, |i, cx| i.set_value(item.notes.clone(), window, cx));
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
        let mut set = self.known_projects.clone();
        if let ProjectScopeFilter::Project(p) = &self.project_filter
            && !p.trim().is_empty()
        {
            set.insert(p.trim().to_string());
        }
        if let Some(p) = extra
            && !p.trim().is_empty()
        {
            set.insert(p.trim().to_string());
        }
        set.into_iter().collect()
    }
}

impl gpui::Render for ResourcesView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = GruvboxPalette::for_mode(cx.theme().mode);
        let now = now_unix_secs();

        let project_options = self.project_options(None);
        let active_proj = self.project_filter.clone();
        let proj_entity = cx.entity();
        let project_menu = Button::new("resources-project-filter")
            .outline()
            .small()
            .label(active_proj.label())
            .dropdown_menu(move |mut menu, _, _| {
                let e_all = proj_entity.clone();
                menu = menu.item(
                    PopupMenuItem::new("All projects")
                        .checked(active_proj == ProjectScopeFilter::All)
                        .on_click(move |_, _, cx| {
                            e_all.update(cx, |this, cx| {
                                this.project_filter = ProjectScopeFilter::All;
                                this.reload(true, cx);
                            });
                        }),
                );
                let e_gen = proj_entity.clone();
                menu = menu.item(
                    PopupMenuItem::new("General only")
                        .checked(active_proj == ProjectScopeFilter::GeneralOnly)
                        .on_click(move |_, _, cx| {
                            e_gen.update(cx, |this, cx| {
                                this.project_filter = ProjectScopeFilter::GeneralOnly;
                                this.reload(true, cx);
                            });
                        }),
                );
                for proj in &project_options {
                    let target = proj.clone();
                    let e_p = proj_entity.clone();
                    menu = menu.item(
                        PopupMenuItem::new(proj.clone())
                            .checked(active_proj == ProjectScopeFilter::Project(proj.clone()))
                            .on_click(move |_, _, cx| {
                                e_p.update(cx, |this, cx| {
                                    this.project_filter =
                                        ProjectScopeFilter::Project(target.clone());
                                    this.reload(true, cx);
                                });
                            }),
                    );
                }
                menu
            });

        let lang_options: Vec<String> = self.known_languages.iter().cloned().collect();
        let active_lang = self.language_filter.clone();
        let lang_entity = cx.entity();
        let lang_menu = Button::new("resources-lang-filter")
            .outline()
            .small()
            .label(active_lang.label())
            .dropdown_menu(move |mut menu, _, _| {
                let e_all = lang_entity.clone();
                menu = menu.item(
                    PopupMenuItem::new("All languages")
                        .checked(active_lang == LanguageScopeFilter::All)
                        .on_click(move |_, _, cx| {
                            e_all.update(cx, |this, cx| {
                                this.language_filter = LanguageScopeFilter::All;
                                this.reload(true, cx);
                            });
                        }),
                );
                let e_none = lang_entity.clone();
                menu = menu.item(
                    PopupMenuItem::new("Language-agnostic")
                        .checked(active_lang == LanguageScopeFilter::AgnosticOnly)
                        .on_click(move |_, _, cx| {
                            e_none.update(cx, |this, cx| {
                                this.language_filter = LanguageScopeFilter::AgnosticOnly;
                                this.reload(true, cx);
                            });
                        }),
                );
                for lang in &lang_options {
                    let target = lang.clone();
                    let e_l = lang_entity.clone();
                    menu = menu.item(
                        PopupMenuItem::new(lang.clone())
                            .checked(active_lang == LanguageScopeFilter::Language(lang.clone()))
                            .on_click(move |_, _, cx| {
                                e_l.update(cx, |this, cx| {
                                    this.language_filter =
                                        LanguageScopeFilter::Language(target.clone());
                                    this.reload(true, cx);
                                });
                            }),
                    );
                }
                menu
            });

        let topic_options: Vec<String> = self.known_topics.iter().cloned().collect();
        let active_topic = self.topic_filter.clone();
        let topic_entity = cx.entity();
        let topic_menu = Button::new("resources-topic-filter")
            .outline()
            .small()
            .label(if active_topic.is_empty() {
                "All topics".to_string()
            } else {
                format!("Topic: {active_topic}")
            })
            .dropdown_menu(move |mut menu, _, _| {
                let e_all = topic_entity.clone();
                menu = menu.item(
                    PopupMenuItem::new("All topics")
                        .checked(active_topic.is_empty())
                        .on_click(move |_, _, cx| {
                            e_all.update(cx, |this, cx| {
                                this.topic_filter.clear();
                                this.reload(true, cx);
                            });
                        }),
                );
                for topic in &topic_options {
                    let target = topic.clone();
                    let e_t = topic_entity.clone();
                    menu = menu.item(
                        PopupMenuItem::new(topic.clone())
                            .checked(active_topic == *topic)
                            .on_click(move |_, _, cx| {
                                e_t.update(cx, |this, cx| {
                                    this.topic_filter = target.clone();
                                    this.reload(true, cx);
                                });
                            }),
                    );
                }
                menu
            });

        let has_active_filters = self.project_filter != ProjectScopeFilter::All
            || self.language_filter != LanguageScopeFilter::All
            || !self.topic_filter.is_empty()
            || !self.query.is_empty();

        let header = v_flex()
            .w_full()
            .px(px(20.))
            .py(px(12.))
            .bg(palette.surface)
            .border_b_1()
            .border_color(palette.border)
            .gap(px(10.))
            .child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .flex_wrap()
                    .gap(px(10.))
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(8.))
                            .child(lucide_icon(IconName::Bookmark, px(18.), palette.accent))
                            .child(
                                v_flex()
                                    .gap(px(2.))
                                    .child(
                                        div()
                                            .text_lg()
                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                            .text_color(palette.fg)
                                            .child("Curated Resources"),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(palette.fg_muted)
                                            .child(format!(
                                                "{} references surfaced across project, language, and topic filters",
                                                self.resources.len()
                                            )),
                                    ),
                            ),
                    )
                    .child(
                        Button::new("resources-add-btn")
                            .primary()
                            .small()
                            .disabled(!self.connected || self.busy)
                            .icon(lucide_icon(IconName::Plus, px(ICON_MICRO), palette.fg))
                            .label("Add resource")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_create_form(window, cx);
                            })),
                    ),
            )
            .child(
                h_flex()
                    .items_center()
                    .flex_wrap()
                    .gap(px(6.))
                    .child(project_menu)
                    .child(lang_menu)
                    .child(topic_menu)
                    .child(div().w(px(240.)).child(Input::new(&self.query_input).small()))
                    .when(has_active_filters, |el| {
                        el.child(
                            Button::new("resources-clear-filters")
                                .ghost()
                                .small()
                                .label("Clear filters")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.clear_filters(window, cx);
                                })),
                        )
                    }),
            );

        let mut body = v_flex().w_full().max_w(px(1140.)).gap(px(12.));

        if let Some(err) = &self.error {
            body = body.child(render_error_banner("resources-view-error", err, palette));
        }

        if self.form_open {
            body = body.child(self.render_form_card(palette, cx));
        }

        if !self.connected {
            body = body.child(
                div()
                    .p(px(16.))
                    .rounded(px(8.))
                    .bg(palette.surface)
                    .border_1()
                    .border_color(palette.border)
                    .child(render_empty_section(
                        "Connect to Krakozhia in Settings to manage curated resources.",
                        palette,
                    )),
            );
        } else if self.loading && self.resources.is_empty() {
            body = body.child(
                div()
                    .p(px(16.))
                    .rounded(px(8.))
                    .bg(palette.surface)
                    .border_1()
                    .border_color(palette.border)
                    .child(render_empty_section(
                        "Loading curated reading resources...",
                        palette,
                    )),
            );
        } else if self.resources.is_empty() {
            body = body.child(
                div()
                    .p(px(16.))
                    .rounded(px(8.))
                    .bg(palette.surface)
                    .border_1()
                    .border_color(palette.border)
                    .child(render_empty_section(
                        "No curated resources match the active filters.",
                        palette,
                    )),
            );
        } else {
            for (idx, res) in self.resources.iter().enumerate() {
                body = body.child(self.render_resource_card(idx, res, now, palette, cx));
            }
        }

        v_flex()
            .id("resources-view")
            .size_full()
            .min_h_0()
            .overflow_hidden()
            .child(header)
            .child(
                div()
                    .id("resources-view-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p(px(20.))
                    .child(body),
            )
    }
}

impl ResourcesView {
    fn render_form_card(&self, palette: GruvboxPalette, cx: &Context<Self>) -> AnyElement {
        let is_edit = self.editing_id.is_some();
        let project_options = self.project_options(Some(&self.form_project));
        let cur_proj = self.form_project.clone();
        let entity = cx.entity();

        let project_picker = Button::new("resource-form-project")
            .outline()
            .small()
            .label(if cur_proj.trim().is_empty() {
                "General (all projects)".to_string()
            } else {
                cur_proj.clone()
            })
            .dropdown_menu(move |mut menu, _, _| {
                let e_g = entity.clone();
                menu = menu.item(
                    PopupMenuItem::new("General (all projects)")
                        .checked(cur_proj.trim().is_empty())
                        .on_click(move |_, _, cx| {
                            e_g.update(cx, |this, cx| {
                                this.form_project.clear();
                                cx.notify();
                            });
                        }),
                );
                for p in &project_options {
                    let target = p.clone();
                    let e_p = entity.clone();
                    menu = menu.item(
                        PopupMenuItem::new(p.clone())
                            .checked(cur_proj == *p)
                            .on_click(move |_, _, cx| {
                                e_p.update(cx, |this, cx| {
                                    this.form_project = target.clone();
                                    cx.notify();
                                });
                            }),
                    );
                }
                menu
            });

        v_flex()
            .id("resource-form-card")
            .p(px(16.))
            .rounded(px(8.))
            .bg(palette.surface)
            .border_1()
            .border_color(palette.accent)
            .gap(px(10.))
            .child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(palette.fg)
                            .child(if is_edit {
                                "Edit Curated Resource"
                            } else {
                                "Add Curated Resource"
                            }),
                    )
                    .child(
                        Button::new("resource-form-cancel")
                            .ghost()
                            .xsmall()
                            .icon(IconName::X)
                            .label("Cancel")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.form_open = false;
                                this.editing_id = None;
                                this.form_error = None;
                                cx.notify();
                            })),
                    ),
            )
            .when_some(self.form_error.as_ref(), |el, err| {
                el.child(render_error_banner("resource-form-error", err, palette))
            })
            .child(
                h_flex()
                    .flex_wrap()
                    .gap(px(8.))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w(px(220.))
                            .gap(px(4.))
                            .child(div().text_xs().text_color(palette.fg_muted).child("Title"))
                            .child(Input::new(&self.form_inputs.title).small()),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w(px(260.))
                            .gap(px(4.))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(palette.fg_muted)
                                    .child("URL (http/https)"),
                            )
                            .child(Input::new(&self.form_inputs.url).small()),
                    ),
            )
            .child(
                h_flex()
                    .flex_wrap()
                    .items_end()
                    .gap(px(8.))
                    .child(
                        v_flex()
                            .gap(px(4.))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(palette.fg_muted)
                                    .child("Project"),
                            )
                            .child(project_picker),
                    )
                    .when(!is_edit, |el| {
                        el.child(
                            v_flex()
                                .flex_1()
                                .min_w(px(160.))
                                .gap(px(4.))
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(palette.fg_muted)
                                        .child("ID slug (optional)"),
                                )
                                .child(Input::new(&self.form_inputs.id).small()),
                        )
                    })
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w(px(180.))
                            .gap(px(4.))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(palette.fg_muted)
                                    .child("Languages (CSV)"),
                            )
                            .child(Input::new(&self.form_inputs.languages).small()),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w(px(180.))
                            .gap(px(4.))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(palette.fg_muted)
                                    .child("Topics (CSV)"),
                            )
                            .child(Input::new(&self.form_inputs.topics).small()),
                    ),
            )
            .child(
                v_flex()
                    .gap(px(4.))
                    .child(
                        div()
                            .text_xs()
                            .text_color(palette.fg_muted)
                            .child("When to read"),
                    )
                    .child(Textarea::new(&self.form_inputs.when_to_read).disabled(self.busy)),
            )
            .child(
                v_flex()
                    .gap(px(4.))
                    .child(
                        div()
                            .text_xs()
                            .text_color(palette.fg_muted)
                            .child("Notes (Markdown, optional)"),
                    )
                    .child(Textarea::new(&self.form_inputs.notes).disabled(self.busy)),
            )
            .child(
                h_flex().items_center().justify_end().child(
                    Button::new("resource-form-submit")
                        .primary()
                        .small()
                        .disabled(self.busy)
                        .label(if self.busy {
                            "Saving..."
                        } else if is_edit {
                            "Update resource"
                        } else {
                            "Save resource"
                        })
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.submit_form(window, cx);
                        })),
                ),
            )
            .into_any_element()
    }

    fn render_resource_card(
        &self,
        idx: usize,
        item: &ResourceItem,
        now: i64,
        palette: GruvboxPalette,
        cx: &Context<Self>,
    ) -> AnyElement {
        let safe_url = valid_http_url(&item.url);
        let id_del = item.id.clone();
        let title_del = item.title.clone();
        let item_for_edit = item.clone();

        let project_chip = if item.project.trim().is_empty() {
            tone_pill(
                "general",
                palette.surface_2,
                palette.border,
                palette.fg_muted,
            )
            .into_any_element()
        } else {
            let proj = item.project.clone();
            Button::new(SharedString::from(format!("res-proj-{idx}")))
                .outline()
                .xsmall()
                .label(proj.clone())
                .on_click(cx.listener(move |_, _, _, cx| {
                    cx.emit(ResourcesViewEvent::Navigate(AppRoute::Project {
                        name: proj.clone(),
                    }));
                }))
                .into_any_element()
        };

        v_flex()
            .id(SharedString::from(format!("resource-card-{idx}")))
            .p(px(14.))
            .rounded(px(8.))
            .bg(palette.surface)
            .border_1()
            .border_color(palette.border)
            .gap(px(8.))
            .child(
                h_flex()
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
                                Some(url) => {
                                    Button::new(SharedString::from(format!("res-link-{idx}")))
                                        .link()
                                        .small()
                                        .icon(IconName::ExternalLink)
                                        .label(item.title.clone())
                                        .on_click(cx.listener(move |_, _, _, cx| {
                                            cx.emit(ResourcesViewEvent::OpenExternalUrl(
                                                url.clone(),
                                            ));
                                        }))
                                        .into_any_element()
                                }
                                None => div()
                                    .text_sm()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(palette.fg)
                                    .child(item.title.clone())
                                    .into_any_element(),
                            })
                            .child(project_chip)
                            .children(item.languages.iter().map(|lang| {
                                tone_pill(
                                    lang.clone(),
                                    palette.ai_bg,
                                    palette.ai_border,
                                    palette.ai,
                                )
                                .font_family(MONO_FONT)
                            }))
                            .children(item.topics.iter().map(|topic| {
                                tone_pill(
                                    topic.clone(),
                                    palette.surface_2,
                                    palette.border,
                                    palette.fg_muted,
                                )
                            })),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                div()
                                    .font_family(MONO_FONT)
                                    .text_xs()
                                    .text_color(palette.fg_subtle)
                                    .child(format!(
                                        "{} · {}",
                                        item.id,
                                        relative_time_label(item.updated_at, now)
                                    )),
                            )
                            .child(
                                Clipboard::new(SharedString::from(format!("res-copy-{idx}")))
                                    .value(item.url.clone())
                                    .tooltip("Copy URL"),
                            )
                            .child(
                                Button::new(SharedString::from(format!("res-edit-{idx}")))
                                    .outline()
                                    .xsmall()
                                    .disabled(self.busy)
                                    .label("Edit")
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.open_edit_form(&item_for_edit, window, cx);
                                    })),
                            )
                            .child(
                                Button::new(SharedString::from(format!("res-del-{idx}")))
                                    .ghost()
                                    .xsmall()
                                    .disabled(self.busy)
                                    .label("Delete")
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.confirm_delete(
                                            id_del.clone(),
                                            title_del.clone(),
                                            window,
                                            cx,
                                        );
                                    })),
                            ),
                    ),
            )
            .when(!item.url.trim().is_empty(), |el| {
                el.child(
                    div()
                        .font_family(MONO_FONT)
                        .text_xs()
                        .text_color(palette.fg_subtle)
                        .truncate()
                        .child(item.url.clone()),
                )
            })
            .when(!item.when_to_read.trim().is_empty(), |el| {
                el.child(
                    h_flex()
                        .items_start()
                        .gap(px(6.))
                        .child(
                            div()
                                .text_xs()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(palette.fg_muted)
                                .child("When to read:"),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .text_color(palette.fg)
                                .child(item.when_to_read.clone()),
                        ),
                )
            })
            .when(!item.notes.trim().is_empty(), |el| {
                el.child(
                    div()
                        .p(px(10.))
                        .rounded(px(6.))
                        .bg(palette.surface_2)
                        .border_1()
                        .border_color(palette.border_subtle)
                        .child(
                            TextView::markdown(
                                SharedString::from(format!("res-notes-md-{idx}")),
                                item.notes.clone(),
                            )
                            .plugin(self.mermaid_plugin.clone())
                            .selectable(true),
                        ),
                )
            })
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
