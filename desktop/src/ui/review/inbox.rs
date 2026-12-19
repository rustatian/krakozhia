use std::cmp::Reverse;
use std::collections::{BTreeSet, HashSet};
use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    Context, Entity, EventEmitter, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window,
    div, px,
};
use gpui_component::combobox::ComboboxEvent;
use gpui_component::notification::NotificationType;
use gpui_component::{ActiveTheme as _, h_flex, v_flex};
use gpui_kit_assets::IconName;

use crate::api::{
    GrpcClient, ListReviewsFilter, ReviewSummary, is_blocking_audit_status, relative_time_label,
};
use crate::assets::{ICON_MICRO, lucide_icon};
use crate::pb;
use crate::state::{WorkspaceState, WorkspaceStore, WorkspaceStoreGlobal};
use crate::theme::{MONO_FONT, ThemePalette};
use crate::ui::kit::{
    ActionButtonSpec, ActionSize, ActionVariant, Metrics, SegmentOption, action_button,
    empty_state, error_panel, grouped_card, neutral_badge, pane_header, segmented_control,
    surface_card, tone_badge,
};
use crate::ui::push_toast;
use crate::ui::tag_filter::{
    ProjectComboboxState, collect_sorted_project_options, new_project_combobox,
    render_project_combobox, render_selected_project_pills, selected_set_from_values,
    sync_project_combobox,
};

use super::badges::{audit_status_style, can_approve_summary, now_unix_secs, review_status_style};

const INBOX_FETCH_LIMIT: i32 = 200;
pub(crate) const COL_STATUS_COMPACT_W: f32 = 82.0;
pub(crate) const COL_STATUS_WIDE_W: f32 = 144.0;
pub(crate) const COL_OPEN_COMMENTS_W: f32 = 82.0;
pub(crate) const COL_AUDIT_COMPACT_W: f32 = 90.0;
pub(crate) const COL_AUDIT_WIDE_W: f32 = 138.0;
pub(crate) const COL_REVIEWER_PROGRESS_W: f32 = 46.0;
pub(crate) const COL_CONFIRMED_W: f32 = 108.0;
pub(crate) const COL_DIFF_ADD_W: f32 = 62.0;
pub(crate) const COL_DIFF_DEL_W: f32 = 56.0;
pub(crate) const COL_DIFF_FILES_W: f32 = 56.0;
pub(crate) const COL_TIME_W: f32 = 82.0;
const COL_APPROVE_BTN_W: f32 = 86.0;
const COL_ACTION_BTN_W: f32 = 84.0;

#[derive(Debug, Clone, Copy, PartialEq)]
struct ReviewInboxColumnLayout {
    status_w: f32,
    show_open_comments: bool,
    audit_w: f32,
    show_reviewer_progress: bool,
    show_confirmed: bool,
    show_approve: bool,
}

impl ReviewInboxColumnLayout {
    fn from_summaries(summaries: &[ReviewSummary]) -> Self {
        let status_w = if summaries
            .iter()
            .any(|s| s.review.status == pb::ReviewStatus::ChangesRequested)
        {
            COL_STATUS_WIDE_W
        } else {
            COL_STATUS_COMPACT_W
        };
        let show_open_comments = summaries.iter().any(|s| s.open_comment_count > 0);
        let audit_w = if summaries.iter().any(|s| {
            s.audit_summary.as_ref().is_some_and(|a| {
                matches!(
                    a.status,
                    pb::AuditStatus::AwaitingTriage
                        | pb::AuditStatus::RebuttalRunning
                        | pb::AuditStatus::AwaitingHuman
                        | pb::AuditStatus::FixesApproved
                )
            })
        }) {
            COL_AUDIT_WIDE_W
        } else {
            COL_AUDIT_COMPACT_W
        };
        let show_reviewer_progress = summaries.iter().any(|s| {
            s.audit_summary
                .as_ref()
                .is_some_and(|a| is_blocking_audit_status(a.status))
        });
        let show_confirmed = summaries.iter().any(|s| {
            s.audit_summary
                .as_ref()
                .is_some_and(|a| a.confirmed_count > 0)
        });
        let show_approve = summaries.iter().any(can_approve_summary);
        Self {
            status_w,
            show_open_comments,
            audit_w,
            show_reviewer_progress,
            show_confirmed,
            show_approve,
        }
    }
}

/// Events emitted from `ReviewsInboxView` to `AppShell`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReviewsInboxEvent {
    OpenReview { id: String },
}

/// Status filter choices mirroring the web Reviews inbox filter bar.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum InboxStatusFilter {
    #[default]
    Active,
    All,
    Open,
    ChangesRequested,
    Approved,
    Archived,
    Draft,
}

struct StatusFilterQuery {
    all_statuses: bool,
    status: pb::ReviewStatus,
}

impl InboxStatusFilter {
    const ALL_OPTIONS: [Self; 7] = [
        Self::Active,
        Self::All,
        Self::Open,
        Self::ChangesRequested,
        Self::Approved,
        Self::Archived,
        Self::Draft,
    ];

    /// Human-readable label shown inside the status segmented tab bar.
    pub fn label(self) -> &'static str {
        match self {
            Self::Active => "Active",
            Self::All => "All",
            Self::Open => "Open",
            Self::ChangesRequested => "Changes",
            Self::Approved => "Approved",
            Self::Archived => "Archived",
            Self::Draft => "Draft",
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

    fn to_query(self) -> StatusFilterQuery {
        match self {
            Self::Active => StatusFilterQuery {
                all_statuses: false,
                status: pb::ReviewStatus::Unspecified,
            },
            Self::All => StatusFilterQuery {
                all_statuses: true,
                status: pb::ReviewStatus::Unspecified,
            },
            Self::Open => StatusFilterQuery {
                all_statuses: false,
                status: pb::ReviewStatus::Open,
            },
            Self::ChangesRequested => StatusFilterQuery {
                all_statuses: false,
                status: pb::ReviewStatus::ChangesRequested,
            },
            Self::Approved => StatusFilterQuery {
                all_statuses: false,
                status: pb::ReviewStatus::Approved,
            },
            Self::Archived => StatusFilterQuery {
                all_statuses: false,
                status: pb::ReviewStatus::Archived,
            },
            Self::Draft => StatusFilterQuery {
                all_statuses: false,
                status: pb::ReviewStatus::Draft,
            },
        }
    }
}

/// Interactive code reviews inbox view backed by `WorkspaceStore` and `ReviewService.ListReviews`.
pub struct ReviewsInboxView {
    pub(super) selected_projects: BTreeSet<String>,
    project_combobox: Entity<ProjectComboboxState>,
    items_dirty: bool,
    selection_dirty: bool,
    status_filter: InboxStatusFilter,
    pub(super) reviews: Vec<ReviewSummary>,
    known_projects: BTreeSet<String>,
    pub(super) loading: bool,
    error: Option<String>,
    pub(super) busy: bool,
    connected: bool,
    workspace_store: Option<Entity<WorkspaceStore>>,
    last_workspace_reviews: Vec<ReviewSummary>,
    pending_workspace_reload: bool,
    load_task: Option<Task<()>>,
    action_task: Option<Task<()>>,
    load_generation: u64,
    connection_generation: u64,
    _subscriptions: Vec<Subscription>,
}

fn can_project_from_workspace(state: &WorkspaceState, status: InboxStatusFilter) -> bool {
    state.has_snapshot
        && !state.reviews_snapshot_capped
        && !matches!(status, InboxStatusFilter::All | InboxStatusFilter::Archived)
}

fn project_workspace_reviews(
    state: &WorkspaceState,
    status: InboxStatusFilter,
    selected_projects: &BTreeSet<String>,
) -> Vec<ReviewSummary> {
    state
        .reviews
        .iter()
        .filter(|summary| {
            selected_projects.is_empty() || selected_projects.contains(&summary.review.project)
        })
        .filter(|summary| match status {
            InboxStatusFilter::Active => summary.review.status != pb::ReviewStatus::Archived,
            InboxStatusFilter::All => true,
            InboxStatusFilter::Open => summary.review.status == pb::ReviewStatus::Open,
            InboxStatusFilter::ChangesRequested => {
                summary.review.status == pb::ReviewStatus::ChangesRequested
            }
            InboxStatusFilter::Approved => summary.review.status == pb::ReviewStatus::Approved,
            InboxStatusFilter::Archived => summary.review.status == pb::ReviewStatus::Archived,
            InboxStatusFilter::Draft => summary.review.status == pb::ReviewStatus::Draft,
        })
        .cloned()
        .collect()
}

fn merge_review_pages(pages: Vec<Vec<ReviewSummary>>) -> Vec<ReviewSummary> {
    let mut seen = HashSet::new();
    let mut merged = Vec::new();
    for page in pages {
        for row in page {
            if seen.insert(row.review.id.clone()) {
                merged.push(row);
            }
        }
    }
    merged.sort_by(|a, b| {
        Reverse(a.review.updated_at.unwrap_or(i64::MIN))
            .cmp(&Reverse(b.review.updated_at.unwrap_or(i64::MIN)))
            .then_with(|| a.review.id.cmp(&b.review.id))
    });
    merged.truncate(INBOX_FETCH_LIMIT as usize);
    merged
}

impl EventEmitter<ReviewsInboxEvent> for ReviewsInboxView {}

impl ReviewsInboxView {
    /// Initializes the reviews inbox view, observes `WorkspaceStore`, and loads reviews when connected.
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
            items_dirty: true,
            selection_dirty: false,
            status_filter: InboxStatusFilter::Active,
            reviews: Vec::new(),
            known_projects: BTreeSet::new(),
            loading: false,
            error: None,
            busy: false,
            connected,
            workspace_store,
            last_workspace_reviews: Vec::new(),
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
        for row in &state.reviews {
            let slug = row.review.project.trim();
            if !slug.is_empty() && self.known_projects.insert(slug.to_string()) {
                changed = true;
            }
        }
        if changed {
            self.items_dirty = true;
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
            project_workspace_reviews(state, self.status_filter, &self.selected_projects);
        self.cancel_in_flight_load();
        self.reviews = projected;
        self.error = None;
        true
    }

    fn refresh_active_view(&mut self, cx: &mut Context<Self>) {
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
            let ws_reviews_changed = state.reviews != self.last_workspace_reviews;
            if ws_reviews_changed {
                self.last_workspace_reviews = state.reviews.clone();
            }

            if self.connected && state.has_snapshot {
                if can_project_from_workspace(state, self.status_filter) {
                    let projected = project_workspace_reviews(
                        state,
                        self.status_filter,
                        &self.selected_projects,
                    );
                    let reviews_updated =
                        self.reviews != projected || self.error.is_some() || self.loading;
                    if reviews_updated {
                        self.cancel_in_flight_load();
                        self.reviews = projected;
                        self.error = None;
                    }
                    WorkspaceSyncAction::Updated {
                        should_notify: reviews_updated || projects_changed,
                    }
                } else if ws_reviews_changed {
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

    /// Updates connection availability and resets cached review rows when switching endpoints.
    pub fn reset_for_connection(&mut self, connected: bool, cx: &mut Context<Self>) {
        self.load_generation = self.load_generation.wrapping_add(1);
        self.connection_generation = self.connection_generation.wrapping_add(1);
        self.load_task = None;
        self.action_task = None;
        self.last_workspace_reviews.clear();
        self.pending_workspace_reload = false;
        self.busy = false;
        self.connected = connected;
        self.reviews.clear();
        self.known_projects.clear();
        self.items_dirty = true;
        self.error = None;
        self.loading = false;
        if connected {
            self.refresh_active_view(cx);
        } else {
            cx.notify();
        }
    }

    /// Clears all selected project filters before switching to another server endpoint.
    pub(crate) fn clear_project_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let had_any = !self.selected_projects.is_empty();
        self.selected_projects.clear();
        self.items_dirty = true;
        self.selection_dirty = true;
        self.sync_combobox_if_dirty(window, cx);
        if had_any {
            self.refresh_active_view(cx);
        } else {
            cx.notify();
        }
    }

    /// Refreshes the inbox after connection recovery when rows are empty or an error is shown.
    pub(crate) fn reload_if_needed_on_recovery(&mut self, cx: &mut Context<Self>) {
        self.connected = true;
        if self.try_project_from_workspace(cx) {
            cx.notify();
            return;
        }
        if !self.loading && (self.error.is_some() || self.reviews.is_empty()) {
            self.reload(cx);
        }
    }

    /// Synchronizes connection state without dropping existing rows unless newly connected.
    pub fn set_connected(&mut self, connected: bool, cx: &mut Context<Self>) {
        let was_connected = self.connected;
        self.connected = connected;
        if connected && !was_connected && self.reviews.is_empty() && !self.loading {
            self.refresh_active_view(cx);
        } else if !connected && was_connected {
            self.load_generation = self.load_generation.wrapping_add(1);
            self.connection_generation = self.connection_generation.wrapping_add(1);
            self.last_workspace_reviews.clear();
            self.pending_workspace_reload = false;
            self.load_task = None;
            self.action_task = None;
            self.busy = false;
            self.loading = false;
            cx.notify();
        }
    }

    /// Replaces active project filters with a single project slug (or clears when empty).
    pub fn set_project_filter(&mut self, project: String, cx: &mut Context<Self>) {
        let trimmed = project.trim().to_string();
        let next = if trimmed.is_empty() {
            BTreeSet::new()
        } else {
            BTreeSet::from([trimmed])
        };
        self.set_project_filters(next, cx);
    }

    /// Replaces active project filters with `projects` and refreshes matching reviews.
    pub fn set_project_filters(&mut self, projects: BTreeSet<String>, cx: &mut Context<Self>) {
        let next: BTreeSet<String> = projects
            .into_iter()
            .map(|p| p.trim().to_string())
            .filter(|p| !p.is_empty())
            .collect();
        if self.selected_projects == next {
            return;
        }
        for slug in &next {
            self.known_projects.insert(slug.clone());
        }
        self.selected_projects = next;
        self.items_dirty = true;
        self.selection_dirty = true;
        self.refresh_active_view(cx);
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
        self.items_dirty = true;
        self.selection_dirty = true;
        self.refresh_active_view(cx);
    }

    /// Removes one project slug from the active filter set.
    pub fn remove_project_filter(&mut self, project: &str, cx: &mut Context<Self>) {
        if !self.selected_projects.remove(project.trim()) {
            return;
        }
        self.selection_dirty = true;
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
        self.items_dirty = true;
        self.selection_dirty = true;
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
        if !self.items_dirty && !self.selection_dirty {
            return;
        }
        let items_dirty = std::mem::take(&mut self.items_dirty);
        let selection_dirty = std::mem::take(&mut self.selection_dirty);
        if selection_dirty {
            let options = self.project_options();
            sync_project_combobox(
                &self.project_combobox,
                &options,
                &self.selected_projects,
                window,
                cx,
            );
        } else if items_dirty {
            let options = self.project_options();
            let items: Vec<SharedString> = options.into_iter().map(SharedString::from).collect();
            self.project_combobox.update(cx, |state, cx| {
                state.set_items(
                    gpui_component::searchable_list::SearchableVec::new(items),
                    window,
                    cx,
                );
            });
        }
    }

    /// Updates the review status filter and refreshes the review list.
    pub fn set_status_filter(&mut self, status: InboxStatusFilter, cx: &mut Context<Self>) {
        if self.status_filter == status {
            return;
        }
        self.status_filter = status;
        self.refresh_active_view(cx);
    }

    /// Reloads reviews from `ReviewService.ListReviews` using active filters.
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

        let query = self.status_filter.to_query();
        let projects: Vec<String> = if self.selected_projects.is_empty() {
            vec![String::new()]
        } else {
            self.selected_projects.iter().cloned().collect()
        };
        let client = cx.global::<GrpcClient>();
        let calls: Vec<_> = projects
            .into_iter()
            .map(|project| {
                client.list_reviews(ListReviewsFilter {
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
                        let merged = merge_review_pages(pages);
                        for row in &merged {
                            let proj = row.review.project.trim();
                            if !proj.is_empty() && this.known_projects.insert(proj.to_string()) {
                                this.items_dirty = true;
                            }
                        }
                        this.reviews = merged;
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

    /// Updates the status of one review row via `ReviewService.UpdateReviewStatus`.
    pub fn update_row_status(
        &mut self,
        review_id: String,
        status: pb::ReviewStatus,
        expected_revision: i32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        let generation = self.connection_generation;
        let call =
            cx.global::<GrpcClient>()
                .update_review_status(review_id, status, expected_revision);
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
                        this.refresh_active_view(cx);
                    }
                    Err(err) => {
                        push_toast(
                            window,
                            NotificationType::Error,
                            format!("Review status update failed: {err}"),
                            cx,
                        );
                        cx.notify();
                    }
                }
            });
        }));
    }

    fn project_options(&self) -> Vec<String> {
        collect_sorted_project_options(&self.known_projects, &self.selected_projects)
    }
}

impl Render for ReviewsInboxView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_combobox_if_dirty(window, cx);
        let palette = ThemePalette::for_mode(cx.theme().mode);
        let now = now_unix_secs();
        let view = cx.entity();
        let project_options = self.project_options();
        let active_status = self.status_filter;

        let status_tabs = segmented_control(
            "reviews-status-tabs",
            InboxStatusFilter::ALL_OPTIONS
                .iter()
                .map(|option| SegmentOption::new(option.label()))
                .collect(),
            active_status.index(),
            palette,
            {
                let view = view.clone();
                move |idx, _, cx| {
                    view.update(cx, |this, cx| {
                        this.set_status_filter(InboxStatusFilter::from_index(idx), cx);
                    });
                }
            },
        );

        let right_controls = render_project_combobox(
            "reviews-project-filter",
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
            "reviews-project-filter",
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
                "Code Reviews",
                Some("Pre-push reviews, multi-agent audits, and approved fix queues".into()),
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
                    .child(status_tabs),
            )
            .when_some(selected_pills, |el, pills| el.child(pills));

        let body = if !self.connected && self.reviews.is_empty() {
            surface_card(palette)
                .child(empty_state(
                    IconName::WifiOff,
                    "Not connected",
                    "Connect to a server in Settings to load reviews.",
                    None,
                    palette,
                ))
                .into_any_element()
        } else if let Some(err) = &self.error {
            error_panel(
                "reviews-error",
                err.clone(),
                palette,
                Some(Box::new(move |_, cx| {
                    view.update(cx, |this, cx| this.reload(cx));
                })),
            )
        } else if self.reviews.is_empty() && self.loading {
            surface_card(palette)
                .child(empty_state(
                    IconName::GitPullRequest,
                    "Loading reviews",
                    "Fetching code reviews from the server...",
                    None,
                    palette,
                ))
                .into_any_element()
        } else if self.reviews.is_empty() {
            let cli_hint = div()
                .px(px(10.))
                .py(px(4.))
                .rounded(px(Metrics::RADIUS_MD))
                .bg(palette.surface_2)
                .border_1()
                .border_color(palette.border)
                .font_family(MONO_FONT)
                .text_size(px(Metrics::TYPE_DESC))
                .text_color(palette.fg_muted)
                .child("krakozhia review push --base main")
                .into_any_element();
            surface_card(palette)
                .child(empty_state(
                    IconName::GitPullRequest,
                    "No code reviews found",
                    "Push a branch review from your repository to start an audit.",
                    Some(cli_hint),
                    palette,
                ))
                .into_any_element()
        } else {
            let warn_tone = palette.warn_tone();
            let layout = ReviewInboxColumnLayout::from_summaries(&self.reviews);
            let mut rows: Vec<gpui::AnyElement> = Vec::with_capacity(self.reviews.len());
            for summary in &self.reviews {
                let review_id = summary.review.id.clone();
                let current_rev = summary.review.current_revision;
                let busy = self.busy;
                let show_approve = can_approve_summary(summary);
                let is_archived = summary.review.status == pb::ReviewStatus::Archived;
                let rev_style = review_status_style(summary.review.status, palette);

                let audit_status_cell = match &summary.audit_summary {
                    Some(audit) => {
                        let st = audit_status_style(audit.status, palette);
                        tone_badge(st.label, st.into())
                            .w(px(layout.audit_w))
                            .justify_center()
                            .into_any_element()
                    }
                    None => div()
                        .w(px(layout.audit_w))
                        .flex_shrink_0()
                        .flex()
                        .justify_center()
                        .text_size(px(Metrics::TYPE_DESC))
                        .text_color(palette.fg_subtle)
                        .child("No audit")
                        .into_any_element(),
                };
                let reviewer_progress_cell = summary
                    .audit_summary
                    .as_ref()
                    .filter(|a| is_blocking_audit_status(a.status))
                    .map(|a| format!("{}/{}", a.done_reviewers, a.total_reviewers));
                let confirmed_count = summary
                    .audit_summary
                    .as_ref()
                    .map_or(0, |a| a.confirmed_count);

                rows.push(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .items_center()
                        .justify_between()
                        .gap(px(12.))
                        .px(px(16.))
                        .py(px(12.))
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w(px(180.))
                                .overflow_hidden()
                                .gap(px(4.))
                                .child(
                                    h_flex()
                                        .w_full()
                                        .min_w_0()
                                        .items_center()
                                        .gap(px(8.))
                                        .child(
                                            div()
                                                .id(SharedString::from(format!(
                                                    "inbox-open-{review_id}"
                                                )))
                                                .min_w_0()
                                                .truncate()
                                                .cursor_pointer()
                                                .text_size(px(Metrics::TYPE_BODY))
                                                .font_weight(gpui::FontWeight::MEDIUM)
                                                .text_color(palette.fg)
                                                .hover(move |s| s.text_color(palette.accent))
                                                .on_click({
                                                    let id = review_id.clone();
                                                    cx.listener(move |_, _, _, cx| {
                                                        cx.emit(ReviewsInboxEvent::OpenReview {
                                                            id: id.clone(),
                                                        });
                                                    })
                                                })
                                                .child(summary.review.title.clone()),
                                        )
                                        .child(neutral_badge(
                                            summary.review.project.clone(),
                                            palette,
                                        )),
                                )
                                .child(
                                    h_flex()
                                        .min_w_0()
                                        .items_center()
                                        .gap(px(6.))
                                        .child(lucide_icon(
                                            IconName::GitBranch,
                                            px(ICON_MICRO),
                                            palette.fg_subtle,
                                        ))
                                        .child(
                                            div()
                                                .min_w_0()
                                                .flex_1()
                                                .text_size(px(Metrics::TYPE_DESC))
                                                .font_family(MONO_FONT)
                                                .text_color(palette.fg_muted)
                                                .truncate()
                                                .child(format!(
                                                    "{} <- {}  r{}",
                                                    summary.review.branch,
                                                    summary.review.base_ref,
                                                    summary.review.current_revision
                                                )),
                                        ),
                                ),
                        )
                        .child(
                            h_flex()
                                .flex_shrink_0()
                                .items_center()
                                .gap(px(8.))
                                .child(
                                    tone_badge(rev_style.label, rev_style.into())
                                        .w(px(layout.status_w))
                                        .justify_center(),
                                )
                                .when(layout.show_open_comments, |el| {
                                    el.child(if summary.open_comment_count > 0 {
                                        tone_badge(
                                            format!("{} open", summary.open_comment_count),
                                            warn_tone,
                                        )
                                        .w(px(COL_OPEN_COMMENTS_W))
                                        .justify_center()
                                        .into_any_element()
                                    } else {
                                        div()
                                            .w(px(COL_OPEN_COMMENTS_W))
                                            .flex_shrink_0()
                                            .into_any_element()
                                    })
                                })
                                .child(audit_status_cell)
                                .when(layout.show_reviewer_progress, |el| {
                                    el.child(
                                        div()
                                            .min_w(px(COL_REVIEWER_PROGRESS_W))
                                            .flex_shrink_0()
                                            .text_right()
                                            .whitespace_nowrap()
                                            .font_family(MONO_FONT)
                                            .text_size(px(Metrics::TYPE_DESC))
                                            .text_color(palette.ai)
                                            .child(reviewer_progress_cell.unwrap_or_default()),
                                    )
                                })
                                .when(layout.show_confirmed, |el| {
                                    el.child(if confirmed_count > 0 {
                                        tone_badge(
                                            format!("{confirmed_count} confirmed"),
                                            warn_tone,
                                        )
                                        .w(px(COL_CONFIRMED_W))
                                        .justify_center()
                                        .into_any_element()
                                    } else {
                                        div()
                                            .w(px(COL_CONFIRMED_W))
                                            .flex_shrink_0()
                                            .into_any_element()
                                    })
                                })
                                .child(
                                    h_flex()
                                        .flex_shrink_0()
                                        .items_center()
                                        .gap(px(6.))
                                        .text_size(px(Metrics::TYPE_DESC))
                                        .font_family(MONO_FONT)
                                        .child(
                                            div()
                                                .min_w(px(COL_DIFF_ADD_W))
                                                .flex_shrink_0()
                                                .text_right()
                                                .whitespace_nowrap()
                                                .text_color(palette.ok)
                                                .child(format!("+{}", summary.added_lines)),
                                        )
                                        .child(
                                            div()
                                                .min_w(px(COL_DIFF_DEL_W))
                                                .flex_shrink_0()
                                                .text_right()
                                                .whitespace_nowrap()
                                                .text_color(palette.danger)
                                                .child(format!("-{}", summary.deleted_lines)),
                                        )
                                        .child({
                                            let files_id = review_id.clone();
                                            div()
                                                .debug_selector(move || {
                                                    format!("review-inbox-files-{files_id}")
                                                })
                                                .min_w(px(COL_DIFF_FILES_W))
                                                .flex_shrink_0()
                                                .text_right()
                                                .whitespace_nowrap()
                                                .text_color(palette.fg_subtle)
                                                .child(format!("({}f)", summary.file_count))
                                        }),
                                )
                                .child({
                                    let time_id = review_id.clone();
                                    div()
                                        .debug_selector(move || {
                                            format!("review-inbox-time-{time_id}")
                                        })
                                        .min_w(px(COL_TIME_W))
                                        .flex_shrink_0()
                                        .text_right()
                                        .whitespace_nowrap()
                                        .font_family(MONO_FONT)
                                        .text_size(px(Metrics::TYPE_DESC))
                                        .text_color(palette.fg_subtle)
                                        .child(relative_time_label(summary.review.updated_at, now))
                                })
                                .when(layout.show_approve, |el| {
                                    el.child(
                                        div()
                                            .w(px(COL_APPROVE_BTN_W))
                                            .flex_shrink_0()
                                            .flex()
                                            .justify_end()
                                            .when(show_approve, |slot| {
                                                let id = review_id.clone();
                                                let view = view.clone();
                                                slot.child(action_button(
                                                    ActionButtonSpec {
                                                        id: SharedString::from(format!(
                                                            "inbox-approve-{review_id}"
                                                        )),
                                                        label: Some("Approve".into()),
                                                        icon: Some(IconName::Check),
                                                        variant: ActionVariant::Secondary,
                                                        size: ActionSize::Row,
                                                        disabled: busy,
                                                        tooltip: None,
                                                        palette,
                                                    },
                                                    move |window, cx| {
                                                        view.update(cx, |this, cx| {
                                                            this.update_row_status(
                                                                id.clone(),
                                                                pb::ReviewStatus::Approved,
                                                                current_rev,
                                                                window,
                                                                cx,
                                                            );
                                                        });
                                                    },
                                                ))
                                            }),
                                    )
                                })
                                .child(
                                    div()
                                        .w(px(COL_ACTION_BTN_W))
                                        .flex_shrink_0()
                                        .flex()
                                        .justify_end()
                                        .child(if !is_archived {
                                            let id = review_id.clone();
                                            let view = view.clone();
                                            action_button(
                                                ActionButtonSpec {
                                                    id: SharedString::from(format!(
                                                        "inbox-archive-{review_id}"
                                                    )),
                                                    label: Some("Archive".into()),
                                                    icon: Some(IconName::Archive),
                                                    variant: ActionVariant::Secondary,
                                                    size: ActionSize::Row,
                                                    disabled: busy,
                                                    tooltip: None,
                                                    palette,
                                                },
                                                move |window, cx| {
                                                    view.update(cx, |this, cx| {
                                                        this.update_row_status(
                                                            id.clone(),
                                                            pb::ReviewStatus::Archived,
                                                            current_rev,
                                                            window,
                                                            cx,
                                                        );
                                                    });
                                                },
                                            )
                                        } else {
                                            let id = review_id.clone();
                                            let view = view.clone();
                                            action_button(
                                                ActionButtonSpec {
                                                    id: SharedString::from(format!(
                                                        "inbox-reopen-{review_id}"
                                                    )),
                                                    label: Some("Reopen".into()),
                                                    icon: Some(IconName::RotateCcw),
                                                    variant: ActionVariant::Secondary,
                                                    size: ActionSize::Row,
                                                    disabled: busy,
                                                    tooltip: None,
                                                    palette,
                                                },
                                                move |window, cx| {
                                                    view.update(cx, |this, cx| {
                                                        this.update_row_status(
                                                            id.clone(),
                                                            pb::ReviewStatus::Open,
                                                            current_rev,
                                                            window,
                                                            cx,
                                                        );
                                                    });
                                                },
                                            )
                                        }),
                                ),
                        )
                        .into_any_element(),
                );
            }
            grouped_card(rows, palette)
        };

        div()
            .id("reviews-inbox-scroll")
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
    fn merge_and_project_reviews_support_multiple_selected_projects() {
        let row = |id: &str, project: &str, updated_at: i64| ReviewSummary {
            review: crate::api::ReviewInfo {
                id: id.to_string(),
                project: project.to_string(),
                updated_at: Some(updated_at),
                status: pb::ReviewStatus::Open,
                ..Default::default()
            },
            ..Default::default()
        };

        let merged = merge_review_pages(vec![
            vec![row("rev_a", "alpha", 10), row("rev_dup", "alpha", 20)],
            vec![row("rev_dup", "alpha", 20), row("rev_b", "beta", 30)],
        ]);
        let merged_ids: Vec<String> = merged.iter().map(|r| r.review.id.clone()).collect();
        assert_eq!(merged_ids, vec!["rev_b", "rev_dup", "rev_a"]);

        let ws = WorkspaceState {
            has_snapshot: true,
            reviews: vec![
                row("rev_1", "krakozhia", 1),
                row("rev_2", "rapira", 2),
                row("rev_3", "infra", 3),
            ],
            ..Default::default()
        };
        let multi: BTreeSet<String> = ["krakozhia", "rapira"]
            .into_iter()
            .map(str::to_string)
            .collect();
        let projected_ids: Vec<String> =
            project_workspace_reviews(&ws, InboxStatusFilter::Active, &multi)
                .into_iter()
                .map(|r| r.review.id)
                .collect();
        assert_eq!(projected_ids, vec!["rev_1", "rev_2"]);
    }

    #[test]
    fn review_inbox_column_layout_table() {
        use crate::api::{ReviewAuditSummary, ReviewInfo};

        let make_row =
            |status: pb::ReviewStatus,
             open_comments: i32,
             audit: Option<(pb::AuditStatus, i32)>| ReviewSummary {
                review: ReviewInfo {
                    status,
                    ..Default::default()
                },
                open_comment_count: open_comments,
                audit_summary: audit.map(|(audit_status, confirmed_count)| ReviewAuditSummary {
                    status: audit_status,
                    confirmed_count,
                    ..Default::default()
                }),
                ..Default::default()
            };

        struct LayoutCase {
            name: &'static str,
            rows: Vec<ReviewSummary>,
            expected: ReviewInboxColumnLayout,
        }

        let cases = [
            LayoutCase {
                name: "archived compact rows keep compact widths",
                rows: vec![
                    make_row(
                        pb::ReviewStatus::Archived,
                        0,
                        Some((pb::AuditStatus::Cancelled, 0)),
                    ),
                    make_row(
                        pb::ReviewStatus::Archived,
                        0,
                        Some((pb::AuditStatus::Completed, 0)),
                    ),
                ],
                expected: ReviewInboxColumnLayout {
                    status_w: COL_STATUS_COMPACT_W,
                    show_open_comments: false,
                    audit_w: COL_AUDIT_COMPACT_W,
                    show_reviewer_progress: false,
                    show_confirmed: false,
                    show_approve: false,
                },
            },
            LayoutCase {
                name: "changes requested widens status column and permits approve when clear",
                rows: vec![make_row(pb::ReviewStatus::ChangesRequested, 0, None)],
                expected: ReviewInboxColumnLayout {
                    status_w: COL_STATUS_WIDE_W,
                    show_open_comments: false,
                    audit_w: COL_AUDIT_COMPACT_W,
                    show_reviewer_progress: false,
                    show_confirmed: false,
                    show_approve: true,
                },
            },
            LayoutCase {
                name: "blocking audit enables wide audit and progress columns",
                rows: vec![make_row(
                    pb::ReviewStatus::Open,
                    0,
                    Some((pb::AuditStatus::AwaitingTriage, 0)),
                )],
                expected: ReviewInboxColumnLayout {
                    status_w: COL_STATUS_COMPACT_W,
                    show_open_comments: false,
                    audit_w: COL_AUDIT_WIDE_W,
                    show_reviewer_progress: true,
                    show_confirmed: false,
                    show_approve: false,
                },
            },
            LayoutCase {
                name: "open comments confirmed findings and approvable row enable optional columns",
                rows: vec![
                    make_row(
                        pb::ReviewStatus::Open,
                        2,
                        Some((pb::AuditStatus::Completed, 5)),
                    ),
                    make_row(
                        pb::ReviewStatus::Open,
                        0,
                        Some((pb::AuditStatus::Completed, 0)),
                    ),
                ],
                expected: ReviewInboxColumnLayout {
                    status_w: COL_STATUS_COMPACT_W,
                    show_open_comments: true,
                    audit_w: COL_AUDIT_COMPACT_W,
                    show_reviewer_progress: false,
                    show_confirmed: true,
                    show_approve: true,
                },
            },
        ];

        for case in cases {
            assert_eq!(
                ReviewInboxColumnLayout::from_summaries(&case.rows),
                case.expected,
                "case '{}' mismatch",
                case.name
            );
        }
    }
}
