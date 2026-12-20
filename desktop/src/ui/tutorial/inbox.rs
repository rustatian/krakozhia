use std::cmp::Reverse;
use std::collections::{BTreeSet, HashSet};
use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    Context, Entity, EventEmitter, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window,
    div, px,
};
use gpui_component::WindowExt as _;
use gpui_component::button::ButtonVariant;
use gpui_component::combobox::ComboboxEvent;
use gpui_component::dialog::AlertDialog;
use gpui_component::notification::NotificationType;
use gpui_component::{ActiveTheme as _, h_flex, v_flex};
use gpui_kit_assets::IconName;

use crate::api::{
    GrpcClient, ListTutorialsFilter, TutorialRecord, TutorialSummaryItem,
    is_active_tutorial_status, relative_time_label,
};
use crate::assets::{ICON_MICRO, lucide_icon};
use crate::pb;
use crate::state::{WorkspaceState, WorkspaceStore, WorkspaceStoreGlobal, WorkspaceTutorialItem};
use crate::theme::{MONO_FONT, ThemePalette};
use crate::ui::kit::{
    ActionButtonSpec, ActionSize, ActionVariant, Metrics, SegmentOption, action_button,
    empty_state, error_panel, grouped_card, neutral_badge, pane_header, segmented_control,
    surface_card, tone_badge,
};
use crate::ui::push_toast;
use crate::ui::review::badges::now_unix_secs;
use crate::ui::tag_filter::{
    ProjectComboboxState, collect_sorted_project_options, new_project_combobox,
    render_project_combobox, render_selected_project_pills, selected_set_from_values,
    sync_project_combobox_if_dirty,
};

use super::tutorial_status_style;

const INBOX_FETCH_LIMIT: i32 = 200;
pub(crate) const COL_STATUS_W: f32 = 94.0;
pub(crate) const COL_STEPS_LABEL_W: f32 = 88.0;
pub(crate) const COL_OPEN_COMMENTS_W: f32 = 92.0;
pub(crate) const COL_TIME_W: f32 = 82.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TutorialInboxColumnLayout {
    show_open_comments: bool,
}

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
            updated_at_nanos: item.updated_at_nanos,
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
    selected_projects: &BTreeSet<String>,
) -> Vec<TutorialSummaryItem> {
    state
        .tutorials
        .iter()
        .filter(|item| selected_projects.is_empty() || selected_projects.contains(&item.project))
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

fn merge_tutorial_pages(
    pages: Vec<Vec<TutorialSummaryItem>>,
    status_filter: TutorialStatusFilter,
) -> Vec<TutorialSummaryItem> {
    let multi_page = pages.len() > 1;
    let mut seen = HashSet::new();
    let mut merged = Vec::new();
    for page in pages {
        for row in page {
            if status_filter == TutorialStatusFilter::Active
                && !is_active_tutorial_status(row.tutorial.status)
            {
                continue;
            }
            if seen.insert(row.tutorial.id.clone()) {
                merged.push(row);
            }
        }
    }
    if multi_page {
        merged.sort_by(|a, b| {
            let key = |r: &TutorialSummaryItem| {
                r.tutorial
                    .updated_at
                    .map_or((i64::MIN, 0), |s| (s, r.tutorial.updated_at_nanos))
            };
            Reverse(key(a))
                .cmp(&Reverse(key(b)))
                .then_with(|| Reverse(&a.tutorial.id).cmp(&Reverse(&b.tutorial.id)))
        });
    }
    merged.truncate(INBOX_FETCH_LIMIT as usize);
    merged
}

/// Interactive Learn the PR tutorials inbox bound to live `WorkspaceStore` state with gRPC fallback.
pub struct TutorialsInboxView {
    pub(crate) selected_projects: BTreeSet<String>,
    project_combobox: Entity<ProjectComboboxState>,
    project_combobox_sync: crate::ui::tag_filter::ProjectComboboxSync,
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
        let project_combobox = new_project_combobox(window, cx);
        let combobox_sub = cx.subscribe(
            &project_combobox,
            |this, _, event: &ComboboxEvent<_>, cx| {
                if let ComboboxEvent::Change(values) = event {
                    this.apply_combobox_selection(selected_set_from_values(values), cx);
                }
            },
        );
        let workspace_store = cx.try_global::<WorkspaceStoreGlobal>().map(|g| g.0.clone());
        let mut subscriptions = vec![combobox_sub];
        if let Some(ws) = &workspace_store {
            subscriptions.push(cx.observe(ws, |this, ws, cx| {
                this.on_workspace_changed(&ws, cx);
            }));
        }
        let mut view = Self {
            selected_projects: BTreeSet::new(),
            project_combobox,
            project_combobox_sync: crate::ui::tag_filter::ProjectComboboxSync::new_items(),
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
        if changed {
            self.project_combobox_sync.mark_items();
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
            project_workspace_tutorials(state, self.status_filter, &self.selected_projects);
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
                        &self.selected_projects,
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
                self.reload(cx);
            }
        }
    }

    /// Updates connection availability and clears cached tutorial rows when switching endpoints.
    pub fn reset_for_connection(
        &mut self,
        connected: bool,
        clear_filters: bool,
        cx: &mut Context<Self>,
    ) {
        self.load_generation = self.load_generation.wrapping_add(1);
        self.connection_generation = self.connection_generation.wrapping_add(1);
        self.load_task = None;
        self.action_task = None;
        self.last_workspace_tutorials.clear();
        self.pending_workspace_reload = false;
        self.busy = false;
        self.connected = connected;
        self.tutorials.clear();
        self.known_projects.clear();
        if clear_filters {
            self.selected_projects.clear();
            self.project_combobox_sync.mark_full();
        } else {
            self.project_combobox_sync.mark_items();
        }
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

    /// Clears all selected project filters and synchronizes the combobox.
    pub fn clear_project_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let had_any = !self.selected_projects.is_empty();
        self.selected_projects.clear();
        self.project_combobox_sync.mark_full();
        self.sync_combobox_if_dirty(window, cx);
        if had_any {
            self.refresh_active_view(cx);
        } else {
            cx.notify();
        }
    }

    /// Adds one project slug (including unlisted custom slugs) to the active filter set.
    pub fn add_project_filter(&mut self, project: String, cx: &mut Context<Self>) {
        let trimmed = project.trim().to_string();
        if trimmed.is_empty() {
            return;
        }
        let added_known = self.known_projects.insert(trimmed.clone());
        let added_selected = self.selected_projects.insert(trimmed);
        if !added_known && !added_selected {
            return;
        }
        self.project_combobox_sync.mark_full();
        self.refresh_active_view(cx);
    }

    /// Removes one project slug from the active filter set.
    pub fn remove_project_filter(&mut self, project: &str, cx: &mut Context<Self>) {
        if !self.selected_projects.remove(project.trim()) {
            return;
        }
        self.project_combobox_sync.mark_full();
        self.refresh_active_view(cx);
    }

    /// Programmatically sets a single project filter (or clears when empty) and synchronizes the combobox.
    pub fn set_project_filter_with_input(
        &mut self,
        project: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let trimmed = project.trim().to_string();
        let next = if trimmed.is_empty() {
            BTreeSet::new()
        } else {
            BTreeSet::from([trimmed])
        };
        let changed = self.selected_projects != next;
        for slug in &next {
            self.known_projects.insert(slug.clone());
        }
        self.selected_projects = next;
        self.project_combobox_sync.mark_full();
        self.sync_combobox_if_dirty(window, cx);
        if changed {
            self.refresh_active_view(cx);
        }
    }

    fn apply_combobox_selection(&mut self, next: BTreeSet<String>, cx: &mut Context<Self>) {
        if self.selected_projects == next {
            return;
        }
        self.selected_projects = next;
        self.refresh_active_view(cx);
    }

    fn sync_combobox_if_dirty(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.project_combobox_sync.is_clean() {
            return;
        }
        let options = collect_sorted_project_options(&self.known_projects, &self.selected_projects);
        sync_project_combobox_if_dirty(
            &self.project_combobox,
            &options,
            &self.selected_projects,
            &mut self.project_combobox_sync,
            window,
            cx,
        );
    }

    /// Updates the active status tab filter and refreshes visible rows immediately.
    pub fn set_status_filter(&mut self, status: TutorialStatusFilter, cx: &mut Context<Self>) {
        if self.status_filter == status {
            return;
        }
        self.status_filter = status;
        self.refresh_active_view(cx);
    }

    /// Loads matching tutorials from `TutorialService.ListTutorials` when local projection does not apply.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.load_generation = self.load_generation.wrapping_add(1);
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
        let projects: Vec<String> = if self.selected_projects.is_empty() {
            vec![String::new()]
        } else {
            self.selected_projects.iter().cloned().collect()
        };
        let client = cx.global::<GrpcClient>();
        let calls: Vec<_> = projects
            .into_iter()
            .map(|project| {
                client.list_tutorials(ListTutorialsFilter {
                    project,
                    status: query.status,
                    all_statuses: query.all_statuses,
                    limit: INBOX_FETCH_LIMIT,
                })
            })
            .collect();
        self.loading = true;
        self.error = None;
        cx.notify();

        self.load_task = Some(cx.spawn(async move |view, cx| {
            let mut pages = Vec::with_capacity(calls.len());
            let mut first_error = None;
            for call in calls {
                match call.recv().await {
                    Ok(rows) => pages.push(rows),
                    Err(err) => {
                        first_error = Some(err.to_string());
                        break;
                    }
                }
            }
            let _ = view.update(cx, |this, cx| {
                if this.load_generation != generation {
                    return;
                }
                this.loading = false;
                this.load_task = None;
                match first_error {
                    None => {
                        let merged = merge_tutorial_pages(pages, status_filter);
                        for row in &merged {
                            let proj = row.tutorial.project.trim();
                            if !proj.is_empty() && this.known_projects.insert(proj.to_string()) {
                                this.project_combobox_sync.mark_items();
                            }
                        }
                        this.tutorials = merged;
                        this.error = None;
                    }
                    Some(err) => {
                        this.error = Some(err);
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
}

fn render_step_progress(completed: i32, total: i32, palette: ThemePalette) -> gpui::Div {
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
        .flex_shrink_0()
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
                .min_w(px(COL_STEPS_LABEL_W))
                .flex_shrink_0()
                .text_right()
                .whitespace_nowrap()
                .text_size(px(Metrics::TYPE_DESC))
                .font_family(MONO_FONT)
                .text_color(palette.fg_muted)
                .child(format!("{completed}/{total} steps")),
        )
}

impl Render for TutorialsInboxView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let query_non_empty = !self.project_combobox.read(cx).query(cx).trim().is_empty();
        let needs_sync = !self.project_combobox_sync.is_clean();
        let project_options = if needs_sync || query_non_empty {
            collect_sorted_project_options(&self.known_projects, &self.selected_projects)
        } else {
            Vec::new()
        };
        if needs_sync {
            sync_project_combobox_if_dirty(
                &self.project_combobox,
                &project_options,
                &self.selected_projects,
                &mut self.project_combobox_sync,
                window,
                cx,
            );
        }
        let palette = ThemePalette::for_mode(cx.theme().mode);
        let now = now_unix_secs();
        let view = cx.entity();
        let active_status = self.status_filter;

        let status_tabs = segmented_control(
            "tutorials-status-tabs",
            TutorialStatusFilter::ALL_OPTIONS
                .iter()
                .map(|option| SegmentOption::new(option.label()))
                .collect(),
            active_status.index(),
            palette,
            {
                let view = view.clone();
                move |idx, _, cx| {
                    view.update(cx, |this, cx| {
                        this.set_status_filter(TutorialStatusFilter::from_index(idx), cx);
                    });
                }
            },
        );

        let right_controls = render_project_combobox(
            "tutorials-project-filter",
            &self.project_combobox,
            &project_options,
            palette,
            cx,
            {
                let view = view.clone();
                Rc::new(move |slug, _, cx| {
                    view.update(cx, |this, cx| this.add_project_filter(slug, cx));
                })
            },
        );

        let selected_pills = render_selected_project_pills(
            "tutorials-project-filter",
            &self.selected_projects,
            palette,
            {
                let view = view.clone();
                Rc::new(move |slug, _, cx| {
                    view.update(cx, |this, cx| this.remove_project_filter(&slug, cx));
                })
            },
            {
                let view = view.clone();
                Rc::new(move |window, cx| {
                    view.update(cx, |this, cx| this.clear_project_filter(window, cx));
                })
            },
        );

        let header = v_flex()
            .w_full()
            .min_w_0()
            .gap(px(10.))
            .child(pane_header(
                "Learn the PR Tutorials",
                Some(
                    "Interactive walkthroughs, scope budgets, diagrams, and live worker Q&A".into(),
                ),
                None,
                Some(right_controls),
                palette,
            ))
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(10.))
                    .child(status_tabs),
            )
            .when_some(selected_pills, |el, pills| el.child(pills));

        let body = if !self.connected && self.tutorials.is_empty() {
            surface_card(palette)
                .child(empty_state(
                    IconName::WifiOff,
                    "Not connected",
                    "Connect to a server in Settings to load tutorials.",
                    None,
                    palette,
                ))
                .into_any_element()
        } else if let Some(err) = &self.error {
            error_panel(
                "tutorials-error",
                err.clone(),
                palette,
                Some(Box::new(move |_, cx| {
                    view.update(cx, |this, cx| this.reload(cx));
                })),
            )
        } else if self.tutorials.is_empty() && self.loading {
            surface_card(palette)
                .child(empty_state(
                    IconName::Loader,
                    "Loading tutorials",
                    "Fetching Learn the PR walkthroughs from the server...",
                    None,
                    palette,
                ))
                .into_any_element()
        } else if self.tutorials.is_empty() {
            surface_card(palette)
                .child(empty_state(
                    IconName::BookOpen,
                    "No matching tutorials",
                    "Start a tutorial from any PR review using the Learn PR action.",
                    None,
                    palette,
                ))
                .into_any_element()
        } else {
            let busy = self.busy;
            let warn_tone = palette.warn_tone();
            let layout = TutorialInboxColumnLayout {
                show_open_comments: self.tutorials.iter().any(|t| t.open_comment_count > 0),
            };
            let mut rows: Vec<gpui::AnyElement> = Vec::with_capacity(self.tutorials.len());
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

                let id_dbg = id.clone();
                let id_proj = id.clone();
                let mut left = v_flex()
                    .flex_1()
                    .min_w(px(220.))
                    .overflow_hidden()
                    .gap(px(4.))
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .overflow_hidden()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                div()
                                    .id(SharedString::from(format!("tutorial-inbox-open-{id}")))
                                    .debug_selector(move || format!("tutorial-inbox-open-{id_dbg}"))
                                    .flex_initial()
                                    .min_w(px(80.))
                                    .truncate()
                                    .cursor_pointer()
                                    .text_size(px(Metrics::TYPE_BODY))
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .text_color(palette.fg)
                                    .hover(move |s| s.text_color(palette.accent))
                                    .on_click({
                                        let open_id = id.clone();
                                        cx.listener(move |_, _, _, cx| {
                                            cx.emit(TutorialsInboxEvent::OpenTutorial {
                                                id: open_id.clone(),
                                            });
                                        })
                                    })
                                    .child(title.clone()),
                            )
                            .when(!row.tutorial.project.is_empty(), |el| {
                                el.child(
                                    div()
                                        .debug_selector(move || {
                                            format!("tutorial-inbox-project-{id_proj}")
                                        })
                                        .min_w_0()
                                        .max_w(px(140.))
                                        .overflow_hidden()
                                        .child(neutral_badge(
                                            row.tutorial.project.clone(),
                                            palette,
                                        )),
                                )
                            })
                            .when(!row.tutorial.language.is_empty(), |el| {
                                el.child(
                                    div().min_w_0().max_w(px(96.)).overflow_hidden().child(
                                        neutral_badge(row.tutorial.language.clone(), palette)
                                            .font_family(MONO_FONT),
                                    ),
                                )
                            }),
                    );

                if let Some(sub) = secondary_text {
                    left = left.child(
                        div()
                            .min_w_0()
                            .text_size(px(Metrics::TYPE_DESC))
                            .text_color(palette.fg_muted)
                            .truncate()
                            .child(sub),
                    );
                }
                if let Some(note) = state_note {
                    left = left.child(
                        div()
                            .min_w_0()
                            .text_size(px(Metrics::TYPE_DESC))
                            .text_color(if note.is_error {
                                palette.danger
                            } else {
                                palette.info
                            })
                            .truncate()
                            .child(note.message),
                    );
                }

                let required_single_line_w = 332.0
                    + 374.0
                    + if layout.show_open_comments {
                        100.0
                    } else {
                        0.0
                    };
                let available_row_w = f32::from(window.viewport_size().width) - 292.0;
                let use_two_line = available_row_w < required_single_line_w;

                let view_del = view.clone();
                let status_badge = tone_badge(st_style.label, st_style.into())
                    .when(!use_two_line, |b| b.w(px(COL_STATUS_W)).justify_center());
                let step_progress =
                    render_step_progress(row.completed_step_count, row.step_count, palette);
                let open_comments_el = (layout.show_open_comments
                    && (!use_two_line || row.open_comment_count > 0))
                    .then(|| {
                        if row.open_comment_count > 0 {
                            tone_badge(format!("{} open", row.open_comment_count), warn_tone)
                                .when(!use_two_line, |b| {
                                    b.w(px(COL_OPEN_COMMENTS_W)).justify_center()
                                })
                                .child(lucide_icon(
                                    IconName::MessageSquare,
                                    px(ICON_MICRO),
                                    palette.warn,
                                ))
                                .into_any_element()
                        } else {
                            div()
                                .w(px(COL_OPEN_COMMENTS_W))
                                .flex_shrink_0()
                                .into_any_element()
                        }
                    });
                let time_el = div()
                    .when(!use_two_line, |d| d.min_w(px(COL_TIME_W)).text_right())
                    .flex_shrink_0()
                    .whitespace_nowrap()
                    .text_size(px(Metrics::TYPE_DESC))
                    .font_family(MONO_FONT)
                    .text_color(palette.fg_subtle)
                    .child(relative_time_label(row.tutorial.updated_at, now));
                let delete_btn = action_button(
                    ActionButtonSpec {
                        id: SharedString::from(format!("tutorial-inbox-delete-{id}")),
                        label: None,
                        icon: Some(IconName::Trash),
                        variant: ActionVariant::Ghost,
                        size: ActionSize::Row,
                        disabled: busy,
                        tooltip: Some("Delete tutorial".into()),
                        palette,
                    },
                    move |window, cx| {
                        view_del.update(cx, |this, cx| {
                            this.open_delete_dialog(id.clone(), title.clone(), window, cx);
                        });
                    },
                );

                let row_el = if use_two_line {
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .gap(px(8.))
                        .px(px(16.))
                        .py(px(12.))
                        .child(
                            h_flex()
                                .w_full()
                                .min_w_0()
                                .items_center()
                                .justify_between()
                                .gap(px(12.))
                                .child(left)
                                .child(delete_btn),
                        )
                        .child(
                            h_flex()
                                .w_full()
                                .min_w_0()
                                .flex_wrap()
                                .items_center()
                                .gap(px(8.))
                                .child(status_badge)
                                .child(step_progress)
                                .when_some(open_comments_el, |el, c| el.child(c))
                                .child(time_el),
                        )
                        .into_any_element()
                } else {
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .items_center()
                        .justify_between()
                        .gap(px(12.))
                        .px(px(16.))
                        .py(px(12.))
                        .child(left)
                        .child(
                            h_flex()
                                .flex_shrink_0()
                                .items_center()
                                .gap(px(8.))
                                .child(status_badge)
                                .child(step_progress)
                                .when_some(open_comments_el, |el, c| el.child(c))
                                .child(time_el)
                                .child(delete_btn),
                        )
                        .into_any_element()
                };
                rows.push(row_el);
            }
            grouped_card(rows, palette)
        };

        div()
            .id("tutorials-inbox-scroll")
            .size_full()
            .min_w_0()
            .min_h_0()
            .overflow_x_hidden()
            .overflow_y_scroll()
            .restrict_scroll_to_axis()
            .p(px(Metrics::PAGE_EDGE))
            .child(
                v_flex()
                    .w_full()
                    .min_w_0()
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
            projects: &'a [&'a str],
            can_project: bool,
            want_ids: &'a [&'a str],
        }
        let cases = [
            ProjCase {
                name: "active projects all active across projects",
                capped: false,
                status: TutorialStatusFilter::Active,
                projects: &[],
                can_project: true,
                want_ids: &["tut_ready", "tut_gen"],
            },
            ProjCase {
                name: "ready filters to project and ready status",
                capped: false,
                status: TutorialStatusFilter::Ready,
                projects: &["krakozhia"],
                can_project: true,
                want_ids: &["tut_ready"],
            },
            ProjCase {
                name: "active filters to multiple selected projects",
                capped: false,
                status: TutorialStatusFilter::Active,
                projects: &["krakozhia", "rapira"],
                can_project: true,
                want_ids: &["tut_ready", "tut_gen"],
            },
            ProjCase {
                name: "active excludes unmatched projects",
                capped: false,
                status: TutorialStatusFilter::Active,
                projects: &["infra"],
                can_project: true,
                want_ids: &[],
            },
            ProjCase {
                name: "generating tab projects generating only",
                capped: false,
                status: TutorialStatusFilter::Generating,
                projects: &[],
                can_project: true,
                want_ids: &["tut_gen"],
            },
            ProjCase {
                name: "all tab disables local projection",
                capped: false,
                status: TutorialStatusFilter::All,
                projects: &[],
                can_project: false,
                want_ids: &["tut_ready", "tut_gen"],
            },
            ProjCase {
                name: "failed tab disables local projection",
                capped: false,
                status: TutorialStatusFilter::Failed,
                projects: &[],
                can_project: false,
                want_ids: &[],
            },
            ProjCase {
                name: "capped snapshot disables local projection",
                capped: true,
                status: TutorialStatusFilter::Active,
                projects: &[],
                can_project: false,
                want_ids: &["tut_ready", "tut_gen"],
            },
        ];

        for case in cases {
            let mut s = state.clone();
            s.tutorials_snapshot_capped = case.capped;
            let selected: BTreeSet<String> =
                case.projects.iter().map(|p| (*p).to_string()).collect();
            assert_eq!(
                can_project_from_workspace(&s, case.status),
                case.can_project,
                "case '{}'",
                case.name
            );
            let got: Vec<String> = project_workspace_tutorials(&s, case.status, &selected)
                .into_iter()
                .map(|t| t.tutorial.id)
                .collect();
            let want: Vec<String> = case.want_ids.iter().map(|s| (*s).to_string()).collect();
            assert_eq!(got, want, "case '{}'", case.name);
        }
    }

    #[test]
    fn merge_tutorial_pages_dedups_filters_active_and_sorts_desc() {
        let row = |id: &str, updated_at: i64, nanos: i32, status: pb::TutorialStatus| {
            TutorialSummaryItem {
                tutorial: TutorialRecord {
                    id: id.to_string(),
                    updated_at: Some(updated_at),
                    updated_at_nanos: nanos,
                    status,
                    ..Default::default()
                },
                ..Default::default()
            }
        };
        // Single-page response preserves backend order while removing duplicates.
        let single_ids: Vec<String> = merge_tutorial_pages(
            vec![vec![
                row("tut_first", 10, 0, pb::TutorialStatus::Ready),
                row("tut_second", 30, 0, pb::TutorialStatus::Ready),
                row("tut_first", 10, 0, pb::TutorialStatus::Ready),
            ]],
            TutorialStatusFilter::Active,
        )
        .into_iter()
        .map(|r| r.tutorial.id)
        .collect();
        assert_eq!(single_ids, vec!["tut_first", "tut_second"]);

        let pages = vec![
            vec![
                row("tut_old", 10, 0, pb::TutorialStatus::Ready),
                row("tut_dup", 20, 0, pb::TutorialStatus::Ready),
                row("tut_subsec_lo", 25, 100, pb::TutorialStatus::Ready),
                row("tut_tie_a", 25, 500, pb::TutorialStatus::Ready),
                row("tut_failed", 50, 0, pb::TutorialStatus::Failed),
            ],
            vec![
                row("tut_dup", 20, 0, pb::TutorialStatus::Ready),
                row("tut_tie_b", 25, 500, pb::TutorialStatus::Ready),
                row("tut_new", 30, 0, pb::TutorialStatus::Generating),
            ],
        ];
        let active_ids: Vec<String> =
            merge_tutorial_pages(pages.clone(), TutorialStatusFilter::Active)
                .into_iter()
                .map(|r| r.tutorial.id)
                .collect();
        assert_eq!(
            active_ids,
            vec![
                "tut_new",
                "tut_tie_b",
                "tut_tie_a",
                "tut_subsec_lo",
                "tut_dup",
                "tut_old"
            ]
        );

        let all_ids: Vec<String> = merge_tutorial_pages(pages, TutorialStatusFilter::All)
            .into_iter()
            .map(|r| r.tutorial.id)
            .collect();
        assert_eq!(
            all_ids,
            vec![
                "tut_failed",
                "tut_new",
                "tut_tie_b",
                "tut_tie_a",
                "tut_subsec_lo",
                "tut_dup",
                "tut_old"
            ]
        );
    }
}
