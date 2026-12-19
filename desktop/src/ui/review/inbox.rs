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
use gpui_component::tab::{Tab, TabBar};
use gpui_component::{ActiveTheme as _, Disableable as _, Sizable as _, h_flex, v_flex};
use gpui_kit_assets::IconName;

use crate::api::{
    GrpcClient, ListReviewsFilter, ReviewSummary, is_blocking_audit_status, relative_time_label,
};
use crate::assets::{ICON_MICRO, ICON_ROW, lucide_icon};
use crate::pb;
use crate::state::{WorkspaceState, WorkspaceStore, WorkspaceStoreGlobal};
use crate::theme::{GruvboxPalette, MONO_FONT};
use crate::ui::push_toast;

use super::badges::{
    audit_status_style, can_approve_summary, now_unix_secs, review_status_style, status_pill,
    tone_pill,
};

const INBOX_FETCH_LIMIT: i32 = 200;
const WORKSPACE_REVIEW_STREAM_CAP: usize = 50;
const PROJECT_FILTER_DEBOUNCE_MS: u64 = 180;

#[derive(Debug, Clone, PartialEq, Eq)]
struct WorkspaceReviewVersion {
    id: String,
    status: pb::ReviewStatus,
    revision: i32,
    updated_at: Option<i64>,
    open_comments: i32,
    audit_status: Option<pb::AuditStatus>,
    done_reviewers: i32,
    confirmed_count: i32,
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
    last_workspace_reviews: Vec<WorkspaceReviewVersion>,
    project_debounce_task: Option<Task<()>>,
    load_task: Option<Task<()>>,
    action_task: Option<Task<()>>,
    load_generation: u64,
    connection_generation: u64,
    _subscriptions: Vec<Subscription>,
}

fn workspace_review_versions(reviews: &[ReviewSummary]) -> Vec<WorkspaceReviewVersion> {
    reviews
        .iter()
        .map(|summary| WorkspaceReviewVersion {
            id: summary.review.id.clone(),
            status: summary.review.status,
            revision: summary.review.current_revision,
            updated_at: summary.review.updated_at,
            open_comments: summary.open_comment_count,
            audit_status: summary.audit_summary.as_ref().map(|a| a.status),
            done_reviewers: summary
                .audit_summary
                .as_ref()
                .map_or(0, |a| a.done_reviewers),
            confirmed_count: summary
                .audit_summary
                .as_ref()
                .map_or(0, |a| a.confirmed_count),
        })
        .collect()
}

fn can_project_from_workspace(
    state: &WorkspaceState,
    status: InboxStatusFilter,
    project_filter: &str,
) -> bool {
    if !state.has_snapshot {
        return false;
    }
    if matches!(status, InboxStatusFilter::All | InboxStatusFilter::Archived) {
        return false;
    }
    project_filter.is_empty() || state.reviews.len() < WORKSPACE_REVIEW_STREAM_CAP
}

fn project_workspace_reviews(
    state: &WorkspaceState,
    status: InboxStatusFilter,
    project_filter: &str,
) -> Vec<ReviewSummary> {
    let needle = project_filter.trim().to_ascii_lowercase();
    state
        .reviews
        .iter()
        .filter(|summary| {
            needle.is_empty()
                || summary
                    .review
                    .project
                    .to_ascii_lowercase()
                    .contains(&needle)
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
        if !can_project_from_workspace(state, self.status_filter, &self.project_filter) {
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
            let versions = workspace_review_versions(&state.reviews);
            let ws_reviews_changed = versions != self.last_workspace_reviews;
            if ws_reviews_changed {
                self.last_workspace_reviews = versions;
            }

            if self.connected && state.has_snapshot {
                if can_project_from_workspace(state, self.status_filter, &self.project_filter) {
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
                } else if ws_reviews_changed && !self.loading {
                    WorkspaceSyncAction::ReloadServer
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
        self.project_debounce_task = None;
        self.load_task = None;
        self.action_task = None;
        self.last_workspace_reviews.clear();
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

    fn set_project_filter_with_input(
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
        self.status_filter = status;
        self.refresh_active_view(cx);
    }

    /// Reloads reviews from `ReviewService.ListReviews` using active filters.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.load_generation = self.load_generation.wrapping_add(1);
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
                        this.reload(cx);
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

        let status_tabs = InboxStatusFilter::ALL_OPTIONS
            .iter()
            .fold(
                TabBar::new("reviews-status-tabs")
                    .segmented()
                    .small()
                    .selected_index(active_status.index()),
                |bar, option| bar.child(Tab::new().label(option.label())),
            )
            .on_click(cx.listener(|this, &idx, _, cx| {
                this.set_status_filter(InboxStatusFilter::from_index(idx), cx);
            }));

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
                                        IconName::GitPullRequest,
                                        px(ICON_ROW),
                                        palette.aqua,
                                    ))
                                    .child(
                                        div()
                                            .text_xl()
                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                            .text_color(palette.fg)
                                            .child("Code Reviews"),
                                    ),
                            )
                            .child(div().text_xs().text_color(palette.fg_muted).child(
                                "Pre-push reviews, multi-agent audits, and approved fix queues",
                            )),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .flex_wrap()
                            .child(
                                Button::new("reviews-project-filter")
                                    .outline()
                                    .small()
                                    .icon(lucide_icon(
                                        IconName::Folder,
                                        px(ICON_MICRO),
                                        palette.fg_muted,
                                    ))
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
                                    Button::new("reviews-project-clear")
                                        .ghost()
                                        .small()
                                        .icon(lucide_icon(
                                            IconName::X,
                                            px(ICON_MICRO),
                                            palette.fg_muted,
                                        ))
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
            .child(h_flex().items_center().justify_between().child(status_tabs));

        let body = if !self.connected && self.reviews.is_empty() {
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
                                .child("Connect to a server in Settings to load reviews."),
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
                        Button::new("reviews-error-retry")
                            .outline()
                            .small()
                            .icon(lucide_icon(
                                IconName::RotateCcw,
                                px(ICON_MICRO),
                                palette.fg_muted,
                            ))
                            .label("Retry")
                            .on_click(cx.listener(|this, _, _, cx| this.reload(cx))),
                    ),
                )
                .into_any_element()
        } else if self.reviews.is_empty() && !self.loading {
            v_flex()
                .p(px(24.))
                .rounded(px(10.))
                .bg(palette.surface)
                .border_1()
                .border_color(palette.border)
                .items_center()
                .gap(px(8.))
                .child(lucide_icon(
                    IconName::GitPullRequest,
                    px(ICON_ROW),
                    palette.fg_subtle,
                ))
                .child(
                    div()
                        .text_sm()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(palette.fg)
                        .child("No code reviews found"),
                )
                .child(
                    div()
                        .px(px(10.))
                        .py(px(4.))
                        .rounded(px(6.))
                        .bg(palette.surface_2)
                        .border_1()
                        .border_color(palette.border)
                        .font_family(MONO_FONT)
                        .text_xs()
                        .text_color(palette.fg_muted)
                        .child("krakozhia review push --base main"),
                )
                .into_any_element()
        } else {
            let mut list = v_flex().gap(px(8.));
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
                        .child(status_pill(st.label, st))
                        .when(audit.confirmed_count > 0, |el| {
                            el.child(tone_pill(
                                format!("{} confirmed", audit.confirmed_count),
                                palette.warn_bg,
                                palette.warn_border,
                                palette.warn,
                            ))
                        })
                        .when(is_blocking_audit_status(audit.status), |el| {
                            el.child(div().text_xs().text_color(palette.ai).child(format!(
                                "{}/{}",
                                audit.done_reviewers, audit.total_reviewers
                            )))
                        })
                        .into_any_element()
                } else {
                    div()
                        .text_xs()
                        .text_color(palette.fg_subtle)
                        .child("No audit")
                        .into_any_element()
                };

                list =
                    list.child(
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
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap(px(4.))
                                    .child(
                                        h_flex()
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
                                            .child(tone_pill(
                                                summary.review.project.clone(),
                                                palette.surface_2,
                                                palette.border,
                                                palette.fg_muted,
                                            )),
                                    )
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .gap(px(6.))
                                            .child(lucide_icon(
                                                IconName::GitBranch,
                                                px(ICON_MICRO),
                                                palette.fg_subtle,
                                            ))
                                            .child(
                                                div()
                                                    .text_xs()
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
                                    .items_center()
                                    .gap(px(10.))
                                    .flex_wrap()
                                    .child(status_pill(rev_style.label, rev_style))
                                    .when(summary.open_comment_count > 0, |el| {
                                        el.child(tone_pill(
                                            format!("{} open", summary.open_comment_count),
                                            palette.warn_bg,
                                            palette.warn_border,
                                            palette.warn,
                                        ))
                                    })
                                    .child(audit_cell)
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .gap(px(4.))
                                            .text_xs()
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
                                            .w(px(72.))
                                            .text_xs()
                                            .text_color(palette.fg_subtle)
                                            .child(relative_time_label(
                                                summary.review.updated_at,
                                                now,
                                            )),
                                    )
                                    .when(show_approve, |el| {
                                        let id = review_id.clone();
                                        el.child(
                                            Button::new(SharedString::from(format!(
                                                "inbox-approve-{review_id}"
                                            )))
                                            .success()
                                            .xsmall()
                                            .icon(lucide_icon(
                                                IconName::Check,
                                                px(ICON_MICRO),
                                                palette.bg,
                                            ))
                                            .label("Approve")
                                            .disabled(busy)
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.update_row_status(
                                                    id.clone(),
                                                    pb::ReviewStatus::Approved,
                                                    current_rev,
                                                    window,
                                                    cx,
                                                );
                                            })),
                                        )
                                    })
                                    .when(!is_archived, |el| {
                                        let id = review_id.clone();
                                        el.child(
                                            Button::new(SharedString::from(format!(
                                                "inbox-archive-{review_id}"
                                            )))
                                            .outline()
                                            .xsmall()
                                            .icon(lucide_icon(
                                                IconName::Archive,
                                                px(ICON_MICRO),
                                                palette.fg_muted,
                                            ))
                                            .label("Archive")
                                            .disabled(busy)
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.update_row_status(
                                                    id.clone(),
                                                    pb::ReviewStatus::Archived,
                                                    current_rev,
                                                    window,
                                                    cx,
                                                );
                                            })),
                                        )
                                    })
                                    .when(is_archived, |el| {
                                        let id = review_id.clone();
                                        el.child(
                                            Button::new(SharedString::from(format!(
                                                "inbox-reopen-{review_id}"
                                            )))
                                            .outline()
                                            .xsmall()
                                            .icon(lucide_icon(
                                                IconName::RotateCcw,
                                                px(ICON_MICRO),
                                                palette.fg_muted,
                                            ))
                                            .label("Reopen")
                                            .disabled(busy)
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.update_row_status(
                                                    id.clone(),
                                                    pb::ReviewStatus::Open,
                                                    current_rev,
                                                    window,
                                                    cx,
                                                );
                                            })),
                                        )
                                    }),
                            ),
                    );
            }
            list.into_any_element()
        };

        div()
            .id("reviews-inbox-scroll")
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
