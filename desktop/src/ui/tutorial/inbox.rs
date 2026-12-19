use std::collections::BTreeSet;
use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, Task, Window, div, px,
};
use gpui_component::WindowExt as _;
use gpui_component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_component::dialog::AlertDialog;
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_component::notification::NotificationType;
use gpui_component::tab::{Tab, TabBar};
use gpui_component::{ActiveTheme as _, Disableable as _, Sizable as _, h_flex, v_flex};
use gpui_kit_assets::IconName;

use crate::api::{
    GrpcClient, ListTutorialsFilter, TutorialRecord, TutorialSummaryItem,
    is_active_tutorial_status, relative_time_label,
};
use crate::assets::{ICON_MICRO, ICON_ROW, lucide_icon};
use crate::pb;
use crate::state::{WorkspaceState, WorkspaceStore, WorkspaceStoreGlobal, WorkspaceTutorialItem};
use crate::theme::{GruvboxPalette, MONO_FONT};
use crate::ui::push_toast;
use crate::ui::review::badges::{now_unix_secs, status_pill, tone_pill};

use super::tutorial_status_style;

const INBOX_FETCH_LIMIT: i32 = 200;
const PROJECT_FILTER_DEBOUNCE_MS: u64 = 180;

/// Events emitted from `TutorialsInboxView` to `AppShell`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TutorialsInboxEvent {
    OpenTutorial { id: String },
}

/// Status filter choices for the Tutorials inbox segmented tab bar.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TutorialStatusFilter {
    #[default]
    Active,
    Ready,
    Generating,
    All,
    Failed,
    Cancelled,
}

struct TutorialStatusQuery {
    all_statuses: bool,
    status: Option<pb::TutorialStatus>,
}

impl TutorialStatusFilter {
    const ALL_OPTIONS: [Self; 6] = [
        Self::Active,
        Self::Ready,
        Self::Generating,
        Self::All,
        Self::Failed,
        Self::Cancelled,
    ];

    /// Short human-readable label displayed in the segmented status bar.
    pub fn label(self) -> &'static str {
        match self {
            Self::Active => "Active",
            Self::Ready => "Ready",
            Self::Generating => "Generating",
            Self::All => "All",
            Self::Failed => "Failed",
            Self::Cancelled => "Cancelled",
        }
    }

    pub fn index(self) -> usize {
        Self::ALL_OPTIONS
            .iter()
            .position(|option| *option == self)
            .unwrap_or(0)
    }

    pub fn from_index(index: usize) -> Self {
        Self::ALL_OPTIONS.get(index).copied().unwrap_or_default()
    }

    fn to_query(self) -> TutorialStatusQuery {
        match self {
            Self::Active => TutorialStatusQuery {
                all_statuses: false,
                status: None,
            },
            Self::All => TutorialStatusQuery {
                all_statuses: true,
                status: None,
            },
            Self::Ready => TutorialStatusQuery {
                all_statuses: false,
                status: Some(pb::TutorialStatus::Ready),
            },
            Self::Generating => TutorialStatusQuery {
                all_statuses: false,
                status: Some(pb::TutorialStatus::Generating),
            },
            Self::Failed => TutorialStatusQuery {
                all_statuses: false,
                status: Some(pb::TutorialStatus::Failed),
            },
            Self::Cancelled => TutorialStatusQuery {
                all_statuses: false,
                status: Some(pb::TutorialStatus::Cancelled),
            },
        }
    }
}

fn summary_from_workspace_item(item: &WorkspaceTutorialItem) -> TutorialSummaryItem {
    TutorialSummaryItem {
        url: item.url.clone(),
        tutorial: TutorialRecord {
            id: item.id.clone(),
            review_id: item.review_id.clone(),
            project: item.project.clone(),
            title: item.title.clone(),
            subtitle: item.subtitle.clone(),
            language: item.language.clone(),
            status: item.status,
            status_message: item.status_message.clone(),
            error_message: item.error_message.clone(),
            worker_id: item.worker_id.clone(),
            created_at: item.created_at,
            updated_at: item.updated_at,
            ..Default::default()
        },
        step_count: item.step_count,
        completed_step_count: item.completed_step_count,
        open_comment_count: item.open_comment_count,
    }
}

fn can_project_from_workspace(state: &WorkspaceState, status: TutorialStatusFilter) -> bool {
    state.has_snapshot
        && !state.tutorials_snapshot_capped
        && matches!(
            status,
            TutorialStatusFilter::Active
                | TutorialStatusFilter::Ready
                | TutorialStatusFilter::Generating
        )
}

fn project_workspace_tutorials(
    state: &WorkspaceState,
    status: TutorialStatusFilter,
    project_filter: &str,
) -> Vec<TutorialSummaryItem> {
    let slug = project_filter.trim();
    state
        .tutorials
        .iter()
        .filter(|item| slug.is_empty() || item.project == slug)
        .filter(|item| match status {
            TutorialStatusFilter::Active => item.is_active(),
            TutorialStatusFilter::Ready => item.status == pb::TutorialStatus::Ready,
            TutorialStatusFilter::Generating => item.status == pb::TutorialStatus::Generating,
            TutorialStatusFilter::All => true,
            TutorialStatusFilter::Failed => item.status == pb::TutorialStatus::Failed,
            TutorialStatusFilter::Cancelled => item.status == pb::TutorialStatus::Cancelled,
        })
        .map(summary_from_workspace_item)
        .collect()
}

/// Interactive Learn the PR tutorials inbox bound to live `WorkspaceStore` state with gRPC fallback.
pub struct TutorialsInboxView {
    pub(super) project_filter: String,
    project_filter_input: Entity<InputState>,
    pub(super) status_filter: TutorialStatusFilter,
    pub(super) tutorials: Vec<TutorialSummaryItem>,
    known_projects: BTreeSet<String>,
    pub(super) loading: bool,
    pub(super) error: Option<String>,
    pub(super) busy: bool,
    connected: bool,
    workspace_store: Option<Entity<WorkspaceStore>>,
    last_workspace_tutorials: Vec<WorkspaceTutorialItem>,
    pending_workspace_reload: bool,
    project_debounce_task: Option<Task<()>>,
    load_task: Option<Task<()>>,
    action_task: Option<Task<()>>,
    load_generation: u64,
    connection_generation: u64,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<TutorialsInboxEvent> for TutorialsInboxView {}

impl TutorialsInboxView {
    /// Initializes the tutorials inbox, subscribes to live workspace deltas, and loads rows when connected.
    pub fn new(connected: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let project_filter_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Filter project...")
                .clean_on_escape()
        });
        let filter_sub =
            cx.subscribe(
                &project_filter_input,
                |this, _, event: &InputEvent, cx| match event {
                    InputEvent::PressEnter { .. } => this.apply_project_input(cx),
                    InputEvent::Change => this.on_project_input_changed(cx),
                    _ => {}
                },
            );
        let workspace_store = cx.try_global::<WorkspaceStoreGlobal>().map(|g| g.0.clone());
        let mut subscriptions = vec![filter_sub];
        if let Some(ws) = &workspace_store {
            subscriptions.push(cx.observe(ws, |this, ws, cx| {
                this.on_workspace_changed(&ws, cx);
            }));
        }
        let mut view = Self {
            project_filter: String::new(),
            project_filter_input,
            status_filter: TutorialStatusFilter::Active,
            tutorials: Vec::new(),
            known_projects: BTreeSet::new(),
            loading: false,
            error: None,
            busy: false,
            connected,
            workspace_store,
            last_workspace_tutorials: Vec::new(),
            pending_workspace_reload: false,
            project_debounce_task: None,
            load_task: None,
            action_task: None,
            load_generation: 0,
            connection_generation: 0,
            _subscriptions: subscriptions,
        };
        if connected {
            view.refresh_active_view(cx);
        }
        view
    }

    /// Returns the currently visible tutorial summary rows.
    pub fn tutorials(&self) -> &[TutorialSummaryItem] {
        &self.tutorials
    }

    /// Returns the active status filter tab.
    pub fn status_filter(&self) -> TutorialStatusFilter {
        self.status_filter
    }

    fn cancel_in_flight_load(&mut self) {
        self.load_generation = self.load_generation.wrapping_add(1);
        self.load_task = None;
        self.loading = false;
        self.pending_workspace_reload = false;
    }

    fn ingest_known_projects(&mut self, state: &WorkspaceState) -> bool {
        let mut changed = false;
        for proj in &state.projects {
            let slug = proj.project.trim();
            if !slug.is_empty() && self.known_projects.insert(slug.to_string()) {
                changed = true;
            }
        }
        for row in &state.tutorials {
            let slug = row.project.trim();
            if !slug.is_empty() && self.known_projects.insert(slug.to_string()) {
                changed = true;
            }
        }
        changed
    }

    fn try_project_from_workspace(&mut self, cx: &Context<Self>) -> bool {
        if !self.connected {
            return false;
        }
        let Some(ws) = self.workspace_store.clone() else {
            return false;
        };
        let state = &ws.read(cx).state;
        self.ingest_known_projects(state);
        if !can_project_from_workspace(state, self.status_filter) {
            return false;
        }
        let projected =
            project_workspace_tutorials(state, self.status_filter, &self.project_filter);
        self.cancel_in_flight_load();
        self.tutorials = projected;
        self.error = None;
        true
    }

    /// Refreshes visible tutorials from `WorkspaceStore` when eligible, or reloads via gRPC otherwise.
    pub fn refresh_active_view(&mut self, cx: &mut Context<Self>) {
        if self.try_project_from_workspace(cx) {
            cx.notify();
        } else {
            self.reload(cx);
        }
    }

    fn on_workspace_changed(&mut self, ws: &Entity<WorkspaceStore>, cx: &mut Context<Self>) {
        enum WorkspaceSyncAction {
            Updated { should_notify: bool },
            ReloadServer,
        }

        let action = {
            let state = &ws.read(cx).state;
            let projects_changed = self.ingest_known_projects(state);
            let ws_changed = state.tutorials != self.last_workspace_tutorials;
            if ws_changed {
                self.last_workspace_tutorials = state.tutorials.clone();
            }

            if self.connected && state.has_snapshot {
                if can_project_from_workspace(state, self.status_filter) {
                    let projected = project_workspace_tutorials(
                        state,
                        self.status_filter,
                        &self.project_filter,
                    );
                    let updated =
                        self.tutorials != projected || self.error.is_some() || self.loading;
                    if updated {
                        self.cancel_in_flight_load();
                        self.tutorials = projected;
                        self.error = None;
                    }
                    WorkspaceSyncAction::Updated {
                        should_notify: updated || projects_changed,
                    }
                } else if ws_changed {
                    if self.loading {
                        self.pending_workspace_reload = true;
                        WorkspaceSyncAction::Updated {
                            should_notify: projects_changed,
                        }
                    } else {
                        WorkspaceSyncAction::ReloadServer
                    }
                } else {
                    WorkspaceSyncAction::Updated {
                        should_notify: projects_changed,
                    }
                }
            } else {
                WorkspaceSyncAction::Updated {
                    should_notify: projects_changed,
                }
            }
        };

        match action {
            WorkspaceSyncAction::Updated { should_notify } => {
                if should_notify {
                    cx.notify();
                }
            }
            WorkspaceSyncAction::ReloadServer => {
                self.project_debounce_task = None;
                self.reload(cx);
            }
        }
    }

    /// Updates connection availability and clears cached tutorial rows when switching endpoints.
    pub fn reset_for_connection(&mut self, connected: bool, cx: &mut Context<Self>) {
        self.load_generation = self.load_generation.wrapping_add(1);
        self.connection_generation = self.connection_generation.wrapping_add(1);
        self.project_debounce_task = None;
        self.load_task = None;
        self.action_task = None;
        self.last_workspace_tutorials.clear();
        self.pending_workspace_reload = false;
        self.busy = false;
        self.connected = connected;
        self.tutorials.clear();
        self.known_projects.clear();
        self.error = None;
        self.loading = false;
        if connected {
            self.refresh_active_view(cx);
        } else {
            cx.notify();
        }
    }

    /// Updates connection availability without discarding already loaded rows when still connected.
    pub fn set_connected(&mut self, connected: bool, cx: &mut Context<Self>) {
        if self.connected == connected {
            return;
        }
        self.connected = connected;
        if !connected {
            self.cancel_in_flight_load();
            self.project_debounce_task = None;
            self.action_task = None;
            self.busy = false;
            cx.notify();
        } else {
            self.refresh_active_view(cx);
        }
    }

    /// Re-queries the server after stream reconnect when the current filter cannot project locally.
    pub fn reload_if_needed_on_recovery(&mut self, cx: &mut Context<Self>) {
        if self.connected && !self.try_project_from_workspace(cx) {
            self.reload(cx);
        }
    }

    /// Clears any active project filter and updates the search input control.
    pub fn clear_project_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_project_filter_with_input(String::new(), window, cx);
    }

    /// Programmatically sets the project filter and synchronizes the visible input control.
    pub fn set_project_filter_with_input(
        &mut self,
        project: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.project_debounce_task = None;
        let trimmed = project.trim().to_string();
        if self.project_filter == trimmed {
            return;
        }
        self.project_filter = trimmed.clone();
        self.project_filter_input.update(cx, |input, cx| {
            input.set_value(trimmed, window, cx);
        });
        self.refresh_active_view(cx);
    }

    fn on_project_input_changed(&mut self, cx: &mut Context<Self>) {
        let next = self
            .project_filter_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        if self.project_filter == next {
            return;
        }
        self.project_filter = next;
        if self.try_project_from_workspace(cx) || !self.connected {
            self.project_debounce_task = None;
            cx.notify();
            return;
        }
        self.project_debounce_task = Some(cx.spawn(async move |view, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(PROJECT_FILTER_DEBOUNCE_MS))
                .await;
            let _ = view.update(cx, |this, cx| {
                this.project_debounce_task = None;
                this.refresh_active_view(cx);
            });
        }));
        cx.notify();
    }

    fn apply_project_input(&mut self, cx: &mut Context<Self>) {
        let had_pending_debounce = self.project_debounce_task.take().is_some();
        let next = self
            .project_filter_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        let changed = self.project_filter != next;
        self.project_filter = next;
        if !self.try_project_from_workspace(cx) {
            if changed || had_pending_debounce {
                self.reload(cx);
            }
        } else {
            cx.notify();
        }
    }

    /// Updates the active status tab filter and refreshes visible rows immediately.
    pub fn set_status_filter(&mut self, status: TutorialStatusFilter, cx: &mut Context<Self>) {
        if self.status_filter == status {
            return;
        }
        self.project_debounce_task = None;
        self.status_filter = status;
        self.refresh_active_view(cx);
    }

    /// Loads matching tutorials from `TutorialService.ListTutorials` when local projection does not apply.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.load_generation = self.load_generation.wrapping_add(1);
        self.project_debounce_task = None;
        self.pending_workspace_reload = false;
        let generation = self.load_generation;
        if !self.connected {
            self.loading = false;
            self.load_task = None;
            cx.notify();
            return;
        }

        let status_filter = self.status_filter;
        let query = status_filter.to_query();
        let filter = ListTutorialsFilter {
            project: self.project_filter.clone(),
            status: query.status,
            all_statuses: query.all_statuses,
            limit: INBOX_FETCH_LIMIT,
        };
        let call = cx.global::<GrpcClient>().list_tutorials(filter);
        self.loading = true;
        self.error = None;
        cx.notify();

        self.load_task = Some(cx.spawn(async move |view, cx| {
            let outcome = call.recv().await;
            let _ = view.update(cx, |this, cx| {
                if this.load_generation != generation {
                    return;
                }
                this.loading = false;
                this.load_task = None;
                match outcome {
                    Ok(mut rows) => {
                        for row in &rows {
                            let proj = row.tutorial.project.trim();
                            if !proj.is_empty() {
                                this.known_projects.insert(proj.to_string());
                            }
                        }
                        if status_filter == TutorialStatusFilter::Active {
                            rows.retain(|row| is_active_tutorial_status(row.tutorial.status));
                        }
                        this.tutorials = rows;
                        this.error = None;
                    }
                    Err(err) => {
                        this.error = Some(err.to_string());
                    }
                }
                if std::mem::take(&mut this.pending_workspace_reload) {
                    this.reload(cx);
                    return;
                }
                cx.notify();
            });
        }));
    }

    fn open_delete_dialog(
        &mut self,
        tutorial_id: String,
        title: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let weak = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert: AlertDialog, _, _| {
            let weak = weak.clone();
            let id = tutorial_id.clone();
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
                    let id = id.clone();
                    let _ = weak.update(cx, |this, cx| {
                        this.delete_tutorial_confirmed(id, window, cx);
                    });
                    true
                })
        });
    }

    fn delete_tutorial_confirmed(
        &mut self,
        tutorial_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        let generation = self.connection_generation;
        let call = cx
            .global::<GrpcClient>()
            .delete_tutorial(tutorial_id.clone());
        self.busy = true;
        cx.notify();

        self.action_task = Some(cx.spawn_in(window, async move |view, cx| {
            let outcome = call.recv().await;
            let _ = view.update_in(cx, |this, window, cx| {
                this.busy = false;
                this.action_task = None;
                if this.connection_generation != generation {
                    cx.notify();
                    return;
                }
                match outcome {
                    Ok(_) => {
                        this.tutorials.retain(|row| row.tutorial.id != tutorial_id);
                        this.last_workspace_tutorials
                            .retain(|row| row.id != tutorial_id);
                        push_toast(window, NotificationType::Success, "Tutorial deleted.", cx);
                        let projecting_locally = this.workspace_store.as_ref().is_some_and(|ws| {
                            can_project_from_workspace(&ws.read(cx).state, this.status_filter)
                        });
                        if projecting_locally {
                            cx.notify();
                        } else {
                            this.reload(cx);
                        }
                    }
                    Err(err) => {
                        push_toast(
                            window,
                            NotificationType::Error,
                            format!("Tutorial delete failed: {err}"),
                            cx,
                        );
                        cx.notify();
                    }
                }
            });
        }));
    }

    fn project_options(&self) -> Vec<String> {
        let mut projects = self.known_projects.clone();
        for row in &self.last_workspace_tutorials {
            let proj = row.project.trim();
            if !proj.is_empty() {
                projects.insert(proj.to_string());
            }
        }
        for row in &self.tutorials {
            let proj = row.tutorial.project.trim();
            if !proj.is_empty() {
                projects.insert(proj.to_string());
            }
        }
        projects.into_iter().collect()
    }
}

fn render_step_progress(completed: i32, total: i32, palette: GruvboxPalette) -> gpui::Div {
    let pct = if total > 0 {
        (completed.clamp(0, total) as f32 / total as f32).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let fill_color = if total > 0 && completed >= total {
        palette.ok
    } else {
        palette.aqua
    };
    h_flex()
        .items_center()
        .gap(px(6.))
        .child(
            div()
                .w(px(56.))
                .h(px(5.))
                .rounded(px(999.))
                .bg(palette.surface_3)
                .overflow_hidden()
                .child(
                    div()
                        .h_full()
                        .w(px(56. * pct))
                        .rounded(px(999.))
                        .bg(fill_color),
                ),
        )
        .child(
            div()
                .text_xs()
                .font_family(MONO_FONT)
                .text_color(palette.fg_muted)
                .child(format!("{completed}/{total} steps")),
        )
}

impl Render for TutorialsInboxView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = GruvboxPalette::for_mode(cx.theme().mode);
        let now = now_unix_secs();
        let inbox_entity = cx.entity();
        let project_options = self.project_options();
        let active_project = self.project_filter.clone();
        let menu_project = active_project.clone();
        let active_status = self.status_filter;
        let project_label = if active_project.is_empty() {
            "All projects".to_string()
        } else {
            format!("Project: {active_project}")
        };

        let status_tabs = TutorialStatusFilter::ALL_OPTIONS
            .iter()
            .fold(
                TabBar::new("tutorials-status-tabs")
                    .segmented()
                    .small()
                    .selected_index(active_status.index()),
                |bar, option| bar.child(Tab::new().label(option.label())),
            )
            .on_click(cx.listener(|this, &idx, _, cx| {
                this.set_status_filter(TutorialStatusFilter::from_index(idx), cx);
            }));

        let mut filter_bar = h_flex()
            .items_center()
            .justify_between()
            .flex_wrap()
            .gap_3()
            .child(status_tabs);

        if !project_options.is_empty() {
            let mut chips = h_flex().items_center().gap(px(4.)).flex_wrap().child(
                Button::new("tutorials-chip-all")
                    .when(active_project.is_empty(), |b| b.primary())
                    .when(!active_project.is_empty(), |b| b.ghost())
                    .xsmall()
                    .label("All projects")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.set_project_filter_with_input(String::new(), window, cx);
                    })),
            );
            for proj in &project_options {
                let is_selected = active_project == *proj;
                let proj_val = proj.clone();
                chips = chips.child(
                    Button::new(SharedString::from(format!("tutorials-chip-{proj}")))
                        .when(is_selected, |b| b.primary())
                        .when(!is_selected, |b| b.outline())
                        .xsmall()
                        .label(proj.clone())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.set_project_filter_with_input(proj_val.clone(), window, cx);
                        })),
                );
            }
            filter_bar = filter_bar.child(chips);
        }

        let header = v_flex()
            .gap_3()
            .child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .flex_wrap()
                    .gap_3()
                    .child(
                        v_flex()
                            .gap(px(2.))
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap(px(8.))
                                    .child(lucide_icon(
                                        IconName::BookOpen,
                                        px(ICON_ROW),
                                        palette.aqua,
                                    ))
                                    .child(
                                        div()
                                            .text_xl()
                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                            .text_color(palette.fg)
                                            .child("Learn the PR Tutorials"),
                                    ),
                            )
                            .child(div().text_xs().text_color(palette.fg_muted).child(
                                "Interactive walkthroughs, scope budgets, diagrams, and live worker Q&A",
                            )),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .flex_wrap()
                            .child(
                                Button::new("tutorials-project-filter")
                                    .outline()
                                    .small()
                                    .icon(IconName::Folder)
                                    .label(project_label)
                                    .dropdown_menu(move |mut menu, _, _| {
                                        let entity = inbox_entity.clone();
                                        let current_proj = menu_project.clone();
                                        menu = menu.item(
                                            PopupMenuItem::new("All projects")
                                                .checked(current_proj.is_empty())
                                                .on_click(move |_, window, cx| {
                                                    entity.update(cx, |this, cx| {
                                                        this.set_project_filter_with_input(
                                                            String::new(),
                                                            window,
                                                            cx,
                                                        );
                                                    });
                                                }),
                                        );
                                        for proj in &project_options {
                                            let proj_val = proj.clone();
                                            let is_selected = current_proj == proj_val;
                                            let entity = inbox_entity.clone();
                                            menu = menu.item(
                                                PopupMenuItem::new(proj.clone())
                                                    .checked(is_selected)
                                                    .on_click(move |_, window, cx| {
                                                        entity.update(cx, |this, cx| {
                                                            this.set_project_filter_with_input(
                                                                proj_val.clone(),
                                                                window,
                                                                cx,
                                                            );
                                                        });
                                                    }),
                                            );
                                        }
                                        menu
                                    }),
                            )
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .child(lucide_icon(
                                        IconName::Search,
                                        px(ICON_MICRO),
                                        palette.fg_subtle,
                                    ))
                                    .child(
                                        div()
                                            .w(px(180.))
                                            .child(Input::new(&self.project_filter_input).small()),
                                    ),
                            )
                            .when(!active_project.is_empty(), |el| {
                                el.child(
                                    Button::new("tutorials-project-clear")
                                        .ghost()
                                        .small()
                                        .icon(IconName::X)
                                        .label("Clear")
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.set_project_filter_with_input(
                                                String::new(),
                                                window,
                                                cx,
                                            );
                                        })),
                                )
                            }),
                    ),
            )
            .child(filter_bar);

        let body = if !self.connected && self.tutorials.is_empty() {
            v_flex()
                .p(px(20.))
                .rounded(px(8.))
                .bg(palette.surface)
                .border_1()
                .border_color(palette.border)
                .gap(px(6.))
                .child(
                    h_flex()
                        .items_center()
                        .gap(px(8.))
                        .child(lucide_icon(
                            IconName::WifiOff,
                            px(ICON_ROW),
                            palette.fg_muted,
                        ))
                        .child(
                            div()
                                .text_sm()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(palette.fg)
                                .child("Connect to a server in Settings to load tutorials."),
                        ),
                )
                .into_any_element()
        } else if let Some(err) = &self.error {
            v_flex()
                .p(px(16.))
                .rounded(px(8.))
                .bg(palette.danger_bg)
                .border_1()
                .border_color(palette.danger_border)
                .gap(px(8.))
                .child(
                    div()
                        .text_sm()
                        .text_color(palette.danger)
                        .child(err.clone()),
                )
                .child(
                    h_flex().child(
                        Button::new("tutorials-error-retry")
                            .outline()
                            .small()
                            .icon(IconName::RotateCcw)
                            .label("Retry")
                            .on_click(cx.listener(|this, _, _, cx| this.reload(cx))),
                    ),
                )
                .into_any_element()
        } else if self.tutorials.is_empty() && self.loading {
            v_flex()
                .p(px(24.))
                .rounded(px(8.))
                .bg(palette.surface)
                .border_1()
                .border_color(palette.border)
                .child(
                    h_flex()
                        .items_center()
                        .gap(px(8.))
                        .child(lucide_icon(
                            IconName::Loader,
                            px(ICON_ROW),
                            palette.fg_muted,
                        ))
                        .child(
                            div()
                                .text_sm()
                                .text_color(palette.fg_muted)
                                .child("Loading tutorials..."),
                        ),
                )
                .into_any_element()
        } else if self.tutorials.is_empty() {
            v_flex()
                .p(px(24.))
                .rounded(px(8.))
                .bg(palette.surface)
                .border_1()
                .border_color(palette.border)
                .gap(px(6.))
                .child(
                    div()
                        .text_sm()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(palette.fg)
                        .child("No tutorials match the current filter."),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(palette.fg_muted)
                        .child("Start a tutorial from any PR review using the Learn PR action."),
                )
                .into_any_element()
        } else {
            let busy = self.busy;
            let mut list = v_flex().gap(px(8.));
            for row in &self.tutorials {
                let id = row.tutorial.id.clone();
                let title = if row.tutorial.title.is_empty() {
                    id.clone()
                } else {
                    row.tutorial.title.clone()
                };
                let st_style = tutorial_status_style(row.tutorial.status, palette);
                let secondary_text = if !row.tutorial.subtitle.is_empty() {
                    Some(row.tutorial.subtitle.clone())
                } else if !row.tutorial.focus_prompt.is_empty() {
                    Some(format!("Focus: {}", row.tutorial.focus_prompt))
                } else {
                    None
                };
                struct RowStateNote {
                    message: String,
                    is_error: bool,
                }
                let state_note = if !row.tutorial.error_message.is_empty() {
                    Some(RowStateNote {
                        message: row.tutorial.error_message.clone(),
                        is_error: true,
                    })
                } else if row.tutorial.status != pb::TutorialStatus::Ready
                    && !row.tutorial.status_message.is_empty()
                {
                    Some(RowStateNote {
                        message: row.tutorial.status_message.clone(),
                        is_error: false,
                    })
                } else {
                    None
                };

                let mut left = v_flex().flex_1().min_w_0().gap(px(4.)).child(
                    h_flex()
                        .items_center()
                        .gap(px(8.))
                        .flex_wrap()
                        .child(
                            Button::new(SharedString::from(format!("tutorial-inbox-open-{id}")))
                                .link()
                                .small()
                                .label(title.clone())
                                .on_click({
                                    let open_id = id.clone();
                                    cx.listener(move |_, _, _, cx| {
                                        cx.emit(TutorialsInboxEvent::OpenTutorial {
                                            id: open_id.clone(),
                                        });
                                    })
                                }),
                        )
                        .when(!row.tutorial.project.is_empty(), |el| {
                            el.child(tone_pill(
                                row.tutorial.project.clone(),
                                palette.surface_2,
                                palette.border,
                                palette.fg_muted,
                            ))
                        })
                        .when(!row.tutorial.language.is_empty(), |el| {
                            el.child(
                                tone_pill(
                                    row.tutorial.language.clone(),
                                    palette.surface_2,
                                    palette.border_subtle,
                                    palette.fg_subtle,
                                )
                                .font_family(MONO_FONT),
                            )
                        }),
                );

                if let Some(sub) = secondary_text {
                    left = left.child(
                        div()
                            .text_xs()
                            .text_color(palette.fg_muted)
                            .truncate()
                            .child(sub),
                    );
                }
                if let Some(note) = state_note {
                    left = left.child(
                        div()
                            .text_xs()
                            .text_color(if note.is_error {
                                palette.danger
                            } else {
                                palette.info
                            })
                            .truncate()
                            .child(note.message),
                    );
                }

                let right = h_flex()
                    .items_center()
                    .gap(px(10.))
                    .flex_wrap()
                    .child(status_pill(st_style.label, st_style))
                    .child(render_step_progress(
                        row.completed_step_count,
                        row.step_count,
                        palette,
                    ))
                    .when(row.open_comment_count > 0, |el| {
                        el.child(
                            tone_pill(
                                format!("{} open", row.open_comment_count),
                                palette.warn_bg,
                                palette.warn_border,
                                palette.warn,
                            )
                            .child(lucide_icon(
                                IconName::MessageSquare,
                                px(ICON_MICRO),
                                palette.warn,
                            )),
                        )
                    })
                    .child(
                        div()
                            .w(px(72.))
                            .text_xs()
                            .font_family(MONO_FONT)
                            .text_color(palette.fg_subtle)
                            .child(relative_time_label(row.tutorial.updated_at, now)),
                    )
                    .child(
                        Button::new(SharedString::from(format!("tutorial-inbox-delete-{id}")))
                            .ghost()
                            .xsmall()
                            .icon(IconName::Trash)
                            .disabled(busy)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_delete_dialog(id.clone(), title.clone(), window, cx);
                            })),
                    );

                list = list.child(
                    h_flex()
                        .items_center()
                        .justify_between()
                        .gap(px(12.))
                        .px(px(14.))
                        .py(px(12.))
                        .rounded(px(8.))
                        .bg(palette.surface)
                        .border_1()
                        .border_color(palette.border)
                        .child(left)
                        .child(right),
                );
            }
            list.into_any_element()
        };

        div()
            .id("tutorials-inbox-scroll")
            .size_full()
            .min_h_0()
            .overflow_y_scroll()
            .p(px(24.))
            .child(
                v_flex()
                    .w_full()
                    .max_w(px(1200.))
                    .gap(px(16.))
                    .child(header)
                    .child(body),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tutorial_inbox_projection_table() {
        let state = WorkspaceState {
            has_snapshot: true,
            tutorials_snapshot_capped: false,
            tutorials: vec![
                WorkspaceTutorialItem {
                    id: "tut_ready".to_string(),
                    project: "krakozhia".to_string(),
                    title: "Ready Tour".to_string(),
                    status: pb::TutorialStatus::Ready,
                    step_count: 4,
                    completed_step_count: 2,
                    ..Default::default()
                },
                WorkspaceTutorialItem {
                    id: "tut_gen".to_string(),
                    project: "rapira".to_string(),
                    title: "Generating Tour".to_string(),
                    status: pb::TutorialStatus::Generating,
                    step_count: 3,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };

        struct ProjCase<'a> {
            name: &'a str,
            capped: bool,
            status: TutorialStatusFilter,
            project: &'a str,
            can_project: bool,
            want_ids: &'a [&'a str],
        }
        let cases = [
            ProjCase {
                name: "active projects all active across projects",
                capped: false,
                status: TutorialStatusFilter::Active,
                project: "",
                can_project: true,
                want_ids: &["tut_ready", "tut_gen"],
            },
            ProjCase {
                name: "ready filters to project and ready status",
                capped: false,
                status: TutorialStatusFilter::Ready,
                project: "krakozhia",
                can_project: true,
                want_ids: &["tut_ready"],
            },
            ProjCase {
                name: "generating tab projects generating only",
                capped: false,
                status: TutorialStatusFilter::Generating,
                project: "",
                can_project: true,
                want_ids: &["tut_gen"],
            },
            ProjCase {
                name: "all tab disables local projection",
                capped: false,
                status: TutorialStatusFilter::All,
                project: "",
                can_project: false,
                want_ids: &["tut_ready", "tut_gen"],
            },
            ProjCase {
                name: "failed tab disables local projection",
                capped: false,
                status: TutorialStatusFilter::Failed,
                project: "",
                can_project: false,
                want_ids: &[],
            },
            ProjCase {
                name: "capped snapshot disables local projection",
                capped: true,
                status: TutorialStatusFilter::Active,
                project: "",
                can_project: false,
                want_ids: &["tut_ready", "tut_gen"],
            },
        ];

        for case in cases {
            let mut s = state.clone();
            s.tutorials_snapshot_capped = case.capped;
            assert_eq!(
                can_project_from_workspace(&s, case.status),
                case.can_project,
                "case '{}'",
                case.name
            );
            let got: Vec<String> = project_workspace_tutorials(&s, case.status, case.project)
                .into_iter()
                .map(|t| t.tutorial.id)
                .collect();
            let want: Vec<String> = case.want_ids.iter().map(|s| (*s).to_string()).collect();
            assert_eq!(got, want, "case '{}'", case.name);
        }
    }
}
