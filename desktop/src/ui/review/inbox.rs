use std::collections::BTreeSet;
use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, Task, Window, div, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_component::notification::NotificationType;
use gpui_component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};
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

use super::badges::{audit_status_style, can_approve_summary, now_unix_secs, review_status_style};

const INBOX_FETCH_LIMIT: i32 = 200;
const PROJECT_FILTER_DEBOUNCE_MS: u64 = 180;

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
    pub(super) project_filter: String,
    pub(super) project_filter_input: Entity<InputState>,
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
    project_debounce_task: Option<Task<()>>,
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
    project_filter: &str,
) -> Vec<ReviewSummary> {
    let slug = project_filter.trim();
    state
        .reviews
        .iter()
        .filter(|summary| slug.is_empty() || summary.review.project == slug)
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

impl EventEmitter<ReviewsInboxEvent> for ReviewsInboxView {}

impl ReviewsInboxView {
    /// Initializes the reviews inbox view, observes `WorkspaceStore`, and loads reviews when connected.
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
        let projected = project_workspace_reviews(state, self.status_filter, &self.project_filter);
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
                    let projected =
                        project_workspace_reviews(state, self.status_filter, &self.project_filter);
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
                self.project_debounce_task = None;
                self.reload(cx);
            }
        }
    }

    /// Updates connection availability and resets cached review rows when switching endpoints.
    pub fn reset_for_connection(&mut self, connected: bool, cx: &mut Context<Self>) {
        self.load_generation = self.load_generation.wrapping_add(1);
        self.connection_generation = self.connection_generation.wrapping_add(1);
        self.project_debounce_task = None;
        self.load_task = None;
        self.action_task = None;
        self.last_workspace_reviews.clear();
        self.pending_workspace_reload = false;
        self.busy = false;
        self.connected = connected;
        self.reviews.clear();
        self.known_projects.clear();
        self.error = None;
        self.loading = false;
        if connected {
            self.refresh_active_view(cx);
        } else {
            cx.notify();
        }
    }

    /// Clears the project slug filter and input text before switching to another server endpoint.
    pub(crate) fn clear_project_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.project_debounce_task = None;
        self.project_filter.clear();
        self.project_filter_input
            .update(cx, |input, cx| input.set_value("", window, cx));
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
            self.project_debounce_task = None;
            self.last_workspace_reviews.clear();
            self.pending_workspace_reload = false;
            self.load_task = None;
            self.action_task = None;
            self.busy = false;
            self.loading = false;
            cx.notify();
        }
    }

    /// Updates the project slug filter and refreshes the review list.
    pub fn set_project_filter(&mut self, project: String, cx: &mut Context<Self>) {
        self.project_debounce_task = None;
        let next = project.trim().to_string();
        if self.project_filter == next {
            return;
        }
        self.project_filter = next;
        self.refresh_active_view(cx);
    }

    pub fn set_project_filter_with_input(
        &mut self,
        project: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let next = project.trim().to_string();
        self.project_filter_input
            .update(cx, |input, cx| input.set_value(next.clone(), window, cx));
        let had_pending = self.project_debounce_task.take().is_some();
        if self.project_filter == next && !had_pending {
            return;
        }
        self.project_filter = next;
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

    pub(super) fn apply_project_input(&mut self, cx: &mut Context<Self>) {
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

    /// Updates the review status filter and refreshes the review list.
    pub fn set_status_filter(&mut self, status: InboxStatusFilter, cx: &mut Context<Self>) {
        if self.status_filter == status {
            return;
        }
        self.project_debounce_task = None;
        self.status_filter = status;
        self.refresh_active_view(cx);
    }

    /// Reloads reviews from `ReviewService.ListReviews` using active filters.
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

        let query = self.status_filter.to_query();
        let filter = ListReviewsFilter {
            project: self.project_filter.clone(),
            status: query.status,
            all_statuses: query.all_statuses,
            limit: INBOX_FETCH_LIMIT,
        };
        let call = cx.global::<GrpcClient>().list_reviews(filter);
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
                    Ok(rows) => {
                        for row in &rows {
                            let proj = row.review.project.trim();
                            if !proj.is_empty() {
                                this.known_projects.insert(proj.to_string());
                            }
                        }
                        this.reviews = rows;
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
        let mut projects = self.known_projects.clone();
        if !self.project_filter.trim().is_empty() {
            projects.insert(self.project_filter.trim().to_string());
        }
        projects.into_iter().collect()
    }
}

impl Render for ReviewsInboxView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = ThemePalette::for_mode(cx.theme().mode);
        let now = now_unix_secs();
        let view = cx.entity();
        let project_options = self.project_options();
        let active_project = self.project_filter.clone();
        let menu_project = active_project.clone();
        let active_status = self.status_filter;
        let project_label = if active_project.is_empty() {
            "All projects".to_string()
        } else {
            format!("Project: {active_project}")
        };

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

        let right_controls = h_flex()
            .min_w_0()
            .max_w_full()
            .items_center()
            .gap(px(8.))
            .flex_wrap()
            .child(
                Button::new("reviews-project-filter")
                    .outline()
                    .small()
                    .icon(IconName::Folder)
                    .label(project_label)
                    .dropdown_menu({
                        let view = view.clone();
                        move |mut menu, _, _| {
                            let entity = view.clone();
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
                                let entity = view.clone();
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
                        }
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
                let view = view.clone();
                el.child(action_button(
                    ActionButtonSpec {
                        id: "reviews-project-clear".into(),
                        label: Some("Clear".into()),
                        icon: Some(IconName::X),
                        variant: ActionVariant::Ghost,
                        size: ActionSize::Standard,
                        disabled: false,
                        tooltip: None,
                        palette,
                    },
                    move |window, cx| {
                        view.update(cx, |this, cx| {
                            this.set_project_filter_with_input(String::new(), window, cx);
                        });
                    },
                ))
            })
            .into_any_element();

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
            );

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
            let mut rows: Vec<gpui::AnyElement> = Vec::with_capacity(self.reviews.len());
            for summary in &self.reviews {
                let review_id = summary.review.id.clone();
                let current_rev = summary.review.current_revision;
                let busy = self.busy;
                let show_approve = can_approve_summary(summary);
                let is_archived = summary.review.status == pb::ReviewStatus::Archived;
                let rev_style = review_status_style(summary.review.status, palette);

                let audit_cell = if let Some(audit) = &summary.audit_summary {
                    let st = audit_status_style(audit.status, palette);
                    h_flex()
                        .items_center()
                        .gap(px(6.))
                        .child(tone_badge(st.label, st.into()))
                        .when(audit.confirmed_count > 0, |el| {
                            el.child(tone_badge(
                                format!("{} confirmed", audit.confirmed_count),
                                warn_tone,
                            ))
                        })
                        .when(is_blocking_audit_status(audit.status), |el| {
                            el.child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(px(Metrics::TYPE_DESC))
                                    .text_color(palette.ai)
                                    .child(format!(
                                        "{}/{}",
                                        audit.done_reviewers, audit.total_reviewers
                                    )),
                            )
                        })
                        .into_any_element()
                } else {
                    div()
                        .flex_shrink_0()
                        .text_size(px(Metrics::TYPE_DESC))
                        .text_color(palette.fg_subtle)
                        .child("No audit")
                        .into_any_element()
                };

                rows.push(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap(px(12.))
                        .px(px(16.))
                        .py(px(12.))
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w(px(220.))
                                .gap(px(4.))
                                .child(
                                    h_flex()
                                        .min_w_0()
                                        .flex_wrap()
                                        .items_center()
                                        .gap(px(8.))
                                        .child(
                                            Button::new(SharedString::from(format!(
                                                "inbox-open-{review_id}"
                                            )))
                                            .link()
                                            .small()
                                            .label(summary.review.title.clone())
                                            .on_click({
                                                let id = review_id.clone();
                                                cx.listener(move |_, _, _, cx| {
                                                    cx.emit(ReviewsInboxEvent::OpenReview {
                                                        id: id.clone(),
                                                    });
                                                })
                                            }),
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
                                .min_w_0()
                                .flex_wrap()
                                .items_center()
                                .gap(px(8.))
                                .child(tone_badge(rev_style.label, rev_style.into()))
                                .when(summary.open_comment_count > 0, |el| {
                                    el.child(tone_badge(
                                        format!("{} open", summary.open_comment_count),
                                        warn_tone,
                                    ))
                                })
                                .child(audit_cell)
                                .child(
                                    h_flex()
                                        .flex_shrink_0()
                                        .items_center()
                                        .gap(px(4.))
                                        .text_size(px(Metrics::TYPE_DESC))
                                        .font_family(MONO_FONT)
                                        .child(
                                            div()
                                                .text_color(palette.ok)
                                                .child(format!("+{}", summary.added_lines)),
                                        )
                                        .child(
                                            div()
                                                .text_color(palette.danger)
                                                .child(format!("-{}", summary.deleted_lines)),
                                        )
                                        .child(
                                            div()
                                                .text_color(palette.fg_subtle)
                                                .child(format!("({}f)", summary.file_count)),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .whitespace_nowrap()
                                        .text_size(px(Metrics::TYPE_DESC))
                                        .text_color(palette.fg_subtle)
                                        .child(relative_time_label(summary.review.updated_at, now)),
                                )
                                .when(show_approve, |el| {
                                    let id = review_id.clone();
                                    let view = view.clone();
                                    el.child(action_button(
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
                                })
                                .when(!is_archived, |el| {
                                    let id = review_id.clone();
                                    let view = view.clone();
                                    el.child(action_button(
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
                                    ))
                                })
                                .when(is_archived, |el| {
                                    let id = review_id.clone();
                                    let view = view.clone();
                                    el.child(action_button(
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
                                    ))
                                }),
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
            .overflow_y_scroll()
            .p(px(Metrics::PAGE_EDGE))
            .child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .max_w(px(1200.))
                    .gap(px(16.))
                    .child(header)
                    .child(body),
            )
    }
}
