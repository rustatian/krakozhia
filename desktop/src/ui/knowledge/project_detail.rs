use std::rc::Rc;
use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _,
    IntoElement, ListAlignment, ListOffset, ListState, ParentElement as _, Pixels, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window, div, list, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::scroll::{Scrollbar, ScrollbarMode};
use gpui_component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};
use gpui_kit_assets::IconName;
use tonic::Code;

use crate::api::{
    ApiError, BenchmarkItem, DocumentItem, EnrichmentJobItem, GitHubItemRecord, GitHubRepoItem,
    GrpcClient, KnowledgeRecordKind, NoteItem, ProjectDetailData, ResourceItem, ReviewSummary,
    TutorialSummaryItem, format_benchmark_delta, format_benchmark_value, relative_time_label,
};
use crate::pb;
use crate::state::{
    AppRoute, WorkspaceProjectItem, WorkspaceState, WorkspaceStore, WorkspaceStoreGlobal,
};
use crate::theme::{MONO_FONT, ThemePalette, ToneStyle};
use crate::ui::github::{
    format_pr_branch_label, github_checks_badge, github_item_state_style,
    github_review_decision_style, render_checks_pill, render_external_link_icon,
};
use crate::ui::kit::{
    ActionButtonSpec, ActionSize, ActionVariant, Metrics, StatTileSpec, action_button, empty_state,
    error_panel, neutral_badge, pane_header, section_header, stat_tile, surface_card, tone_badge,
};
use crate::ui::rail::NavigateHandler;
use crate::ui::review::badges::{now_unix_secs, review_status_style};
use crate::ui::review::valid_http_url;
use crate::ui::tutorial::{format_short_sha, tutorial_status_style};

use super::{benchmark_status_style, job_status_style, route_for_record_link};

const WORKSPACE_RELOAD_DEBOUNCE: Duration = Duration::from_millis(200);

/// Filtered destination targets reachable from a project detail header button.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectFilterTarget {
    Reviews,
    Tutorials,
    Learnings,
    Resources,
    Jobs,
}

/// Events emitted by `ProjectDetailView` to `AppShell`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectDetailEvent {
    Navigate(AppRoute),
    OpenFiltered {
        target: ProjectFilterTarget,
        project: String,
    },
}

impl EventEmitter<ProjectDetailEvent> for ProjectDetailView {}

#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) struct ProjectLiveSignature {
    pub(crate) summary: Option<WorkspaceProjectItem>,
    review_count: usize,
    tutorial_count: usize,
    candidate_count: usize,
}

fn project_signature(
    state: &WorkspaceState,
    canonical: &str,
    fallback_project: &str,
) -> ProjectLiveSignature {
    ProjectLiveSignature {
        summary: state
            .project_summary(canonical)
            .or_else(|| {
                (canonical != fallback_project)
                    .then(|| state.project_summary(fallback_project))
                    .flatten()
            })
            .cloned(),
        review_count: state
            .reviews
            .iter()
            .filter(|r| r.review.project == canonical)
            .count(),
        tutorial_count: state
            .tutorials
            .iter()
            .filter(|t| t.project == canonical)
            .count(),
        candidate_count: state
            .candidate_learnings
            .iter()
            .filter(|l| l.project == canonical)
            .count(),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProjectSectionKind {
    Documents,
    Notes,
    Benchmarks,
    GitHubRepos,
    GitHubItems,
    Reviews,
    Tutorials,
    Resources,
    Jobs,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProjectCardKind {
    Document,
    Note,
    Benchmark,
    GitHubItem,
    Review,
    Tutorial,
    Resource,
    Job,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct ProjectSectionLayout {
    doc_show_type: bool,
    note_show_type: bool,
    gh_show_kind: bool,
    gh_show_state: bool,
    review_status_wide: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProjectRow {
    Kpis,
    ErrorBanner,
    DisconnectedState,
    LoadingState,
    SectionHeader {
        kind: ProjectSectionKind,
        count: usize,
    },
    EmptySection(&'static str),
    ReposCard,
    Card {
        kind: ProjectCardKind,
        index: usize,
    },
}

const PROJECT_ROW_HEIGHT_HINT: f32 = 64.0;

/// Live project dashboard powered by `KnowledgeService.GetProjectDetail` and `WorkspaceStore`.
pub struct ProjectDetailView {
    project: String,
    pub(crate) detail: Option<ProjectDetailData>,
    pub(crate) loading: bool,
    pub(crate) error: Option<String>,
    connected: bool,
    load_generation: u64,
    connection_generation: u64,
    pub(crate) last_signature: ProjectLiveSignature,
    pub(crate) list_state: ListState,
    pub(crate) hinted_width: Option<Pixels>,
    section_layout: ProjectSectionLayout,
    pub(crate) rows: Vec<ProjectRow>,
    workspace_store: Option<Entity<WorkspaceStore>>,
    load_task: Option<Task<()>>,
    debounce_task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl ProjectDetailView {
    /// Initializes the project detail view and starts loading data when connected.
    pub fn new(project: String, connected: bool, cx: &mut Context<Self>) -> Self {
        let workspace_store = cx.try_global::<WorkspaceStoreGlobal>().map(|g| g.0.clone());
        let mut subscriptions = Vec::new();
        let initial_sig = workspace_store
            .as_ref()
            .map(|ws| project_signature(&ws.read(cx).state, &project, &project))
            .unwrap_or_default();
        if let Some(ws) = &workspace_store {
            subscriptions.push(cx.observe(ws, |this, ws, cx| {
                this.on_workspace_changed(&ws, cx);
            }));
        }
        let mut view = Self {
            project,
            detail: None,
            loading: false,
            error: None,
            connected,
            load_generation: 0,
            connection_generation: 0,
            last_signature: initial_sig,
            list_state: ListState::new(0, ListAlignment::Top, px(400.)),
            hinted_width: None,
            section_layout: ProjectSectionLayout::default(),
            rows: Vec::new(),
            workspace_store,
            load_task: None,
            debounce_task: None,
            _subscriptions: subscriptions,
        };
        if connected {
            view.reload(true, cx);
        } else {
            view.rebuild_rows(true);
        }
        view
    }

    /// Returns the project slug currently displayed.
    pub fn project_name(&self) -> &str {
        &self.project
    }

    /// Resets cached state after an endpoint/credential change and reloads when connected.
    pub fn reset_for_connection(&mut self, connected: bool, cx: &mut Context<Self>) {
        self.load_generation = self.load_generation.wrapping_add(1);
        self.connection_generation = self.connection_generation.wrapping_add(1);
        self.load_task = None;
        self.debounce_task = None;
        self.detail = None;
        self.loading = false;
        self.error = None;
        self.connected = connected;
        self.refresh_workspace_signature(cx);
        if connected {
            self.reload(true, cx);
        } else {
            self.rebuild_rows(true);
            cx.notify();
        }
    }

    /// Drops active background RPCs when the gRPC client disconnects or fails authentication.
    pub fn disconnect_for_connection(&mut self, cx: &mut Context<Self>) {
        self.load_generation = self.load_generation.wrapping_add(1);
        self.connection_generation = self.connection_generation.wrapping_add(1);
        self.load_task = None;
        self.debounce_task = None;
        self.loading = false;
        self.connected = false;
        self.last_signature = ProjectLiveSignature::default();
        self.rebuild_rows(false);
        cx.notify();
    }

    /// Reloads project detail after connection recovery when missing or errored.
    pub fn reload_if_needed_on_recovery(&mut self, cx: &mut Context<Self>) {
        let was_connected = self.connected;
        self.connected = true;
        if self.load_task.is_none() && (self.error.is_some() || self.detail.is_none()) {
            self.reload(self.detail.is_none(), cx);
        } else if !was_connected {
            self.refresh_workspace_signature(cx);
            self.rebuild_rows(false);
            cx.notify();
        }
    }

    fn active_project_slug(&self) -> &str {
        self.detail
            .as_ref()
            .map(|d| d.project.trim())
            .filter(|p| !p.is_empty())
            .unwrap_or(&self.project)
    }

    fn refresh_workspace_signature(&mut self, cx: &gpui::App) {
        let Some(ws) = &self.workspace_store else {
            self.last_signature = ProjectLiveSignature::default();
            return;
        };
        let state = &ws.read(cx).state;
        self.last_signature = project_signature(state, self.active_project_slug(), &self.project);
    }

    pub(crate) fn keep_row_height_hint(&mut self) -> bool {
        let width = self.list_state.viewport_bounds().size.width;
        if width <= px(0.) || self.hinted_width == Some(width) {
            return false;
        }
        self.hinted_width = Some(width);
        self.list_state = self
            .list_state
            .clone()
            .with_uniform_item_height(px(PROJECT_ROW_HEIGHT_HINT));
        true
    }

    fn is_status_row(row: Option<&ProjectRow>) -> bool {
        matches!(
            row,
            Some(
                ProjectRow::ErrorBanner | ProjectRow::DisconnectedState | ProjectRow::LoadingState
            )
        )
    }

    fn push_card_section(
        rows: &mut Vec<ProjectRow>,
        section: ProjectSectionKind,
        card_kind: ProjectCardKind,
        len: usize,
        empty_message: Option<&'static str>,
    ) {
        if len == 0 {
            if let Some(message) = empty_message {
                rows.push(ProjectRow::SectionHeader {
                    kind: section,
                    count: 0,
                });
                rows.push(ProjectRow::EmptySection(message));
            }
            return;
        }
        rows.push(ProjectRow::SectionHeader {
            kind: section,
            count: len,
        });
        for index in 0..len {
            rows.push(ProjectRow::Card {
                kind: card_kind,
                index,
            });
        }
    }

    fn rebuild_rows(&mut self, reset_scroll: bool) {
        let mut prev_top = self.list_state.logical_scroll_top();
        let mut rows = vec![ProjectRow::Kpis];
        let mut layout = ProjectSectionLayout::default();

        if self.error.is_some() {
            rows.push(ProjectRow::ErrorBanner);
        } else if !self.connected {
            rows.push(ProjectRow::DisconnectedState);
        } else if self.loading && self.detail.is_none() {
            rows.push(ProjectRow::LoadingState);
        }

        if let Some(detail) = &self.detail {
            layout.doc_show_type = detail
                .documents
                .iter()
                .any(|d| !d.doc_type.trim().is_empty());
            Self::push_card_section(
                &mut rows,
                ProjectSectionKind::Documents,
                ProjectCardKind::Document,
                detail.documents.len(),
                Some("No documents indexed for this project yet."),
            );

            layout.note_show_type = detail.notes.iter().any(|n| !n.note_type.trim().is_empty());
            Self::push_card_section(
                &mut rows,
                ProjectSectionKind::Notes,
                ProjectCardKind::Note,
                detail.notes.len(),
                Some("No memory notes stored for this project yet."),
            );

            Self::push_card_section(
                &mut rows,
                ProjectSectionKind::Benchmarks,
                ProjectCardKind::Benchmark,
                detail.benchmarks.len(),
                None,
            );
            if !detail.github_repos.is_empty() {
                rows.push(ProjectRow::SectionHeader {
                    kind: ProjectSectionKind::GitHubRepos,
                    count: detail.github_repos.len(),
                });
                rows.push(ProjectRow::ReposCard);
            }
            layout.gh_show_kind = detail
                .github_items
                .iter()
                .any(|i| !i.kind.trim().is_empty());
            layout.gh_show_state = detail
                .github_items
                .iter()
                .any(|i| !i.state.trim().is_empty());
            Self::push_card_section(
                &mut rows,
                ProjectSectionKind::GitHubItems,
                ProjectCardKind::GitHubItem,
                detail.github_items.len(),
                None,
            );
            layout.review_status_wide = detail
                .reviews
                .iter()
                .any(|s| s.review.status == pb::ReviewStatus::ChangesRequested);
            Self::push_card_section(
                &mut rows,
                ProjectSectionKind::Reviews,
                ProjectCardKind::Review,
                detail.reviews.len(),
                None,
            );
            Self::push_card_section(
                &mut rows,
                ProjectSectionKind::Tutorials,
                ProjectCardKind::Tutorial,
                detail.tutorials.len(),
                None,
            );
            Self::push_card_section(
                &mut rows,
                ProjectSectionKind::Resources,
                ProjectCardKind::Resource,
                detail.resources.len(),
                None,
            );
            Self::push_card_section(
                &mut rows,
                ProjectSectionKind::Jobs,
                ProjectCardKind::Job,
                detail.jobs.len(),
                None,
            );
        }

        if !reset_scroll && self.rows == rows && self.section_layout == layout {
            return;
        }

        if !reset_scroll {
            let had_status = Self::is_status_row(self.rows.get(1));
            let has_status = Self::is_status_row(rows.get(1));
            match (had_status, has_status) {
                (true, false) => {
                    if prev_top.item_ix > 1 {
                        prev_top.item_ix -= 1;
                    } else if prev_top.item_ix == 1 {
                        prev_top.offset_in_item = px(0.);
                    }
                }
                (false, true) if prev_top.item_ix >= 1 => {
                    prev_top.item_ix += 1;
                }
                _ => {}
            }
        }

        self.rows = rows;
        self.section_layout = layout;
        self.list_state
            .reset_with_uniform_height(self.rows.len(), px(PROJECT_ROW_HEIGHT_HINT));
        if !reset_scroll && !self.rows.is_empty() {
            let target = if prev_top.item_ix < self.rows.len() {
                prev_top
            } else {
                ListOffset {
                    item_ix: self.rows.len() - 1,
                    offset_in_item: px(0.),
                }
            };
            self.list_state.scroll_to(target);
        }
    }

    fn reload(&mut self, show_spinner: bool, cx: &mut Context<Self>) {
        if !self.connected {
            return;
        }
        self.load_generation = self.load_generation.wrapping_add(1);
        let load_gen = self.load_generation;
        let conn_gen = self.connection_generation;
        let prev_had_error = self.error.is_some();
        let started_loading = show_spinner && self.detail.is_none() && !self.loading;
        if started_loading {
            self.loading = true;
        }
        self.error = None;
        if prev_had_error || started_loading {
            self.rebuild_rows(started_loading);
        }

        let project = self.project.clone();
        let call = cx.read_global::<GrpcClient, _>(|client, _| client.get_project_detail(project));
        self.load_task = Some(cx.spawn(async move |view, cx| {
            let result = call.recv().await;
            let _ = view.update(cx, |this, cx| {
                if this.connection_generation != conn_gen || this.load_generation != load_gen {
                    return;
                }
                this.loading = false;
                this.load_task = None;
                match result {
                    Ok(data) => {
                        this.detail = Some(data);
                        this.refresh_workspace_signature(cx);
                        this.error = None;
                    }
                    Err(ApiError::Status {
                        code: Code::NotFound,
                        ..
                    }) => {
                        this.detail = Some(ProjectDetailData {
                            project: this.project.clone(),
                            ..Default::default()
                        });
                        this.refresh_workspace_signature(cx);
                        this.error = None;
                    }
                    Err(err) => {
                        this.error = Some(err.to_string());
                    }
                }
                this.rebuild_rows(false);
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn on_workspace_changed(&mut self, ws: &Entity<WorkspaceStore>, cx: &mut Context<Self>) {
        if !self.connected {
            return;
        }
        let canonical = self.active_project_slug().to_string();
        let state = &ws.read(cx).state;
        let next_sig = project_signature(state, &canonical, &self.project);
        if next_sig == self.last_signature {
            return;
        }
        self.last_signature = next_sig;
        let conn_gen = self.connection_generation;
        self.debounce_task = Some(cx.spawn(async move |view, cx| {
            cx.background_executor()
                .timer(WORKSPACE_RELOAD_DEBOUNCE)
                .await;
            let _ = view.update(cx, |this, cx| {
                if this.connection_generation != conn_gen || !this.connected {
                    return;
                }
                this.debounce_task = None;
                this.reload(false, cx);
            });
        }));
        cx.notify();
    }

    fn navigate(&self, route: AppRoute, cx: &mut Context<Self>) {
        cx.emit(ProjectDetailEvent::Navigate(route));
    }

    pub(crate) fn open_filtered(&self, target: ProjectFilterTarget, cx: &mut Context<Self>) {
        let project = self.active_project_slug().to_string();
        cx.emit(ProjectDetailEvent::OpenFiltered { target, project });
    }

    fn render_header(
        &self,
        display_name: &str,
        subtitle: String,
        palette: ThemePalette,
        cx: &Context<Self>,
    ) -> AnyElement {
        let view = cx.entity();
        let filter_btn = |id: &'static str, label: &'static str, target: ProjectFilterTarget| {
            let entity = view.clone();
            action_button(
                ActionButtonSpec {
                    id: id.into(),
                    label: Some(label.into()),
                    icon: None,
                    variant: ActionVariant::Secondary,
                    size: ActionSize::Standard,
                    disabled: false,
                    tooltip: None,
                    palette,
                },
                move |_window, cx| {
                    entity.update(cx, |this, cx| this.open_filtered(target, cx));
                },
            )
        };
        let view_home = view.clone();
        let right_actions = h_flex()
            .min_w_0()
            .flex_wrap()
            .items_center()
            .gap(px(6.))
            .child(filter_btn(
                "proj-filter-reviews",
                "Reviews",
                ProjectFilterTarget::Reviews,
            ))
            .child(filter_btn(
                "proj-filter-tutorials",
                "Tutorials",
                ProjectFilterTarget::Tutorials,
            ))
            .child(filter_btn(
                "proj-filter-learnings",
                "Learnings",
                ProjectFilterTarget::Learnings,
            ))
            .child(filter_btn(
                "proj-filter-resources",
                "Resources",
                ProjectFilterTarget::Resources,
            ))
            .child(filter_btn(
                "proj-filter-jobs",
                "Jobs",
                ProjectFilterTarget::Jobs,
            ))
            .child(action_button(
                ActionButtonSpec {
                    id: "proj-back-dashboard".into(),
                    label: Some("Dashboard".into()),
                    icon: Some(IconName::ArrowLeft),
                    variant: ActionVariant::Ghost,
                    size: ActionSize::Standard,
                    disabled: false,
                    tooltip: None,
                    palette,
                },
                move |_window, cx| {
                    view_home.update(cx, |this, cx| this.navigate(AppRoute::Home, cx));
                },
            ))
            .into_any_element();

        div()
            .flex_shrink_0()
            .w_full()
            .min_w_0()
            .px(px(Metrics::PAGE_EDGE))
            .py(px(8.))
            .bg(palette.surface)
            .border_b_1()
            .border_color(palette.border)
            .child(pane_header(
                display_name.to_string(),
                Some(subtitle.into()),
                None,
                Some(right_actions),
                palette,
            ))
            .into_any_element()
    }
}

impl gpui::Render for ProjectDetailView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = ThemePalette::for_mode(cx.theme().mode);
        let now = now_unix_secs();
        let display_name = self.active_project_slug();
        let subtitle = match &self.detail {
            Some(detail) => format!(
                "{} documents, {} notes, {} reviews, {} tutorials, {} resources",
                detail.documents.len(),
                detail.notes.len(),
                detail.reviews.len(),
                detail.tutorials.len(),
                detail.resources.len(),
            ),
            None => {
                let fallback = WorkspaceProjectItem::default();
                let summary = self.last_signature.summary.as_ref().unwrap_or(&fallback);
                format!(
                    "{} docs · {} notes · {} active rules · {} benchmarks",
                    summary.documents, summary.notes, summary.active_learnings, summary.benchmarks,
                )
            }
        };

        let header = self.render_header(display_name, subtitle, palette, cx);
        let view_for_rows = cx.entity();
        let view_for_hint = cx.entity();
        let nav_entity = cx.entity();
        let nav_handler: NavigateHandler = Rc::new(move |route, _window, cx| {
            nav_entity.update(cx, |this, cx| this.navigate(route, cx));
        });
        let total_rows = self.rows.len();
        let list_el = list(self.list_state.clone(), move |ix, _window, cx| {
            let content =
                view_for_rows
                    .read(cx)
                    .render_row(ix, now, palette, &view_for_rows, &nav_handler);
            div()
                .w_full()
                .min_w_0()
                .when(ix == 0, |el| el.pt(px(Metrics::PAGE_EDGE)))
                .when(ix + 1 == total_rows, |el| el.pb(px(Metrics::PAGE_EDGE)))
                .child(content)
                .into_any_element()
        })
        .size_full();

        let tracked_list = div()
            .on_children_prepainted(move |_, window, cx| {
                let rehinted = view_for_hint.update(cx, |this, _| this.keep_row_height_hint());
                if rehinted {
                    window.request_animation_frame();
                }
            })
            .size_full()
            .child(list_el);

        v_flex()
            .id("project-detail-view")
            .size_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .child(header)
            .child(
                div()
                    .id("project-detail-scroll")
                    .debug_selector(|| "project-detail-scroll".to_string())
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .overflow_hidden()
                    .child(tracked_list)
                    .child(
                        div().absolute().inset_0().child(
                            Scrollbar::vertical(&self.list_state)
                                .id("project-detail-vbar")
                                .viewport_from_layout()
                                .mode(ScrollbarMode::Always),
                        ),
                    ),
            )
    }
}

impl ProjectDetailView {
    fn render_row(
        &self,
        ix: usize,
        now: i64,
        palette: ThemePalette,
        entity: &Entity<Self>,
        nav_handler: &NavigateHandler,
    ) -> AnyElement {
        let Some(row) = self.rows.get(ix) else {
            return div().into_any_element();
        };

        let is_section_header = matches!(row, ProjectRow::SectionHeader { .. });
        let body = match *row {
            ProjectRow::Card { kind, index } => {
                let is_first = index == 0;
                let is_last = !matches!(
                    self.rows.get(ix + 1),
                    Some(ProjectRow::Card { kind: next, .. }) if *next == kind
                );
                let Some(detail) = &self.detail else {
                    return div().into_any_element();
                };
                let content = match kind {
                    ProjectCardKind::Document => {
                        let Some(doc) = detail.documents.get(index) else {
                            return div().into_any_element();
                        };
                        render_document_row(
                            index,
                            doc,
                            self.section_layout.doc_show_type,
                            now,
                            palette,
                            Rc::clone(nav_handler),
                        )
                    }
                    ProjectCardKind::Note => {
                        let Some(note) = detail.notes.get(index) else {
                            return div().into_any_element();
                        };
                        render_note_row(
                            index,
                            note,
                            self.section_layout.note_show_type,
                            now,
                            palette,
                            Rc::clone(nav_handler),
                        )
                    }
                    ProjectCardKind::Benchmark => {
                        let Some(bench) = detail.benchmarks.get(index) else {
                            return div().into_any_element();
                        };
                        render_benchmark_row(index, bench, now, palette, Rc::clone(nav_handler))
                    }
                    ProjectCardKind::GitHubItem => {
                        let Some(item) = detail.github_items.get(index) else {
                            return div().into_any_element();
                        };
                        render_github_item_row(
                            index,
                            item,
                            self.section_layout.gh_show_kind,
                            self.section_layout.gh_show_state,
                            now,
                            palette,
                            Rc::clone(nav_handler),
                        )
                    }
                    ProjectCardKind::Review => {
                        let Some(summary) = detail.reviews.get(index) else {
                            return div().into_any_element();
                        };
                        let status_w = if self.section_layout.review_status_wide {
                            PROJ_COL_REVIEW_STATUS_WIDE_W
                        } else {
                            PROJ_COL_REVIEW_STATUS_COMPACT_W
                        };
                        render_review_row(
                            index,
                            summary,
                            status_w,
                            now,
                            palette,
                            Rc::clone(nav_handler),
                        )
                    }
                    ProjectCardKind::Tutorial => {
                        let Some(item) = detail.tutorials.get(index) else {
                            return div().into_any_element();
                        };
                        render_tutorial_row(index, item, now, palette, Rc::clone(nav_handler))
                    }
                    ProjectCardKind::Resource => {
                        let Some(res) = detail.resources.get(index) else {
                            return div().into_any_element();
                        };
                        render_resource_row(index, res, palette)
                    }
                    ProjectCardKind::Job => {
                        let Some(job) = detail.jobs.get(index) else {
                            return div().into_any_element();
                        };
                        render_job_row(index, job, now, palette, Rc::clone(nav_handler))
                    }
                };
                return wrap_card_row(content, is_first, is_last, palette);
            }
            ProjectRow::Kpis => {
                let fallback = WorkspaceProjectItem::default();
                let summary = self.last_signature.summary.as_ref().unwrap_or(&fallback);
                render_kpis(summary, entity, palette)
            }
            ProjectRow::ErrorBanner => {
                let err = self.error.clone().unwrap_or_default();
                error_panel("project-detail-error", err, palette, None)
            }
            ProjectRow::DisconnectedState => surface_card(palette)
                .child(empty_state(
                    IconName::Unplug,
                    "Connection required",
                    "Configure endpoint URL and Bearer token in Settings to inspect project records.",
                    None,
                    palette,
                ))
                .into_any_element(),
            ProjectRow::LoadingState => surface_card(palette)
                .child(empty_state(
                    IconName::FolderGit2,
                    "Loading project",
                    "Fetching project documents, notes, benchmarks, and activity...",
                    None,
                    palette,
                ))
                .into_any_element(),
            ProjectRow::SectionHeader { kind, count } => {
                let (title, trailing) = match kind {
                    ProjectSectionKind::Documents => (format!("Documents ({count})"), None),
                    ProjectSectionKind::Notes => (format!("Notes ({count})"), None),
                    ProjectSectionKind::Benchmarks => (format!("Recent benchmarks ({count})"), None),
                    ProjectSectionKind::GitHubRepos => {
                        (format!("GitHub repositories ({count})"), None)
                    }
                    ProjectSectionKind::GitHubItems => {
                        (format!("GitHub issues & PRs ({count})"), None)
                    }
                    ProjectSectionKind::Reviews => (format!("Code reviews ({count})"), None),
                    ProjectSectionKind::Tutorials => (format!("Tutorials ({count})"), None),
                    ProjectSectionKind::Resources => (format!("Curated resources ({count})"), None),
                    ProjectSectionKind::Jobs => {
                        let queue_entity = entity.clone();
                        let btn = action_button(
                            ActionButtonSpec {
                                id: "proj-open-jobs".into(),
                                label: Some("View queue".into()),
                                icon: None,
                                variant: ActionVariant::Ghost,
                                size: ActionSize::Row,
                                disabled: false,
                                tooltip: None,
                                palette,
                            },
                            move |_, cx| {
                                queue_entity.update(cx, |this, cx| {
                                    this.open_filtered(ProjectFilterTarget::Jobs, cx);
                                });
                            },
                        );
                        (format!("Recent enrichment jobs ({count})"), Some(btn))
                    }
                };
                section_header(title, trailing, palette).into_any_element()
            }
            ProjectRow::EmptySection(message) => surface_card(palette)
                .px(px(14.))
                .py(px(12.))
                .child(
                    div()
                        .text_size(px(Metrics::TYPE_DESC))
                        .text_color(palette.fg_muted)
                        .child(message),
                )
                .into_any_element(),
            ProjectRow::ReposCard => {
                let Some(detail) = &self.detail else {
                    return div().into_any_element();
                };
                render_repos_card(&detail.github_repos, now, palette)
            }
        };

        let bottom_gap = if is_section_header {
            px(Metrics::LABEL_GAP)
        } else {
            px(Metrics::SECTION_GAP)
        };
        div()
            .w_full()
            .min_w_0()
            .px(px(Metrics::PAGE_EDGE))
            .pb(bottom_gap)
            .child(body)
            .into_any_element()
    }
}

fn wrap_card_row(
    content: AnyElement,
    is_first: bool,
    is_last: bool,
    palette: ThemePalette,
) -> AnyElement {
    div()
        .w_full()
        .min_w_0()
        .px(px(Metrics::PAGE_EDGE))
        .when(is_last, |el| el.pb(px(Metrics::SECTION_GAP)))
        .child(
            div()
                .w_full()
                .min_w_0()
                .bg(palette.surface)
                .border_l_1()
                .border_r_1()
                .border_color(palette.border)
                .when(is_first, |el| {
                    el.border_t_1().rounded_t(px(Metrics::RADIUS_LG))
                })
                .when(is_last, |el| {
                    el.border_b_1().rounded_b(px(Metrics::RADIUS_LG))
                })
                .overflow_hidden()
                .when(!is_first, |el| {
                    el.child(div().w_full().h(px(1.)).bg(palette.border_subtle))
                })
                .child(content),
        )
        .into_any_element()
}

fn render_kpis(
    summary: &WorkspaceProjectItem,
    entity: &Entity<ProjectDetailView>,
    palette: ThemePalette,
) -> AnyElement {
    h_flex()
        .w_full()
        .min_w_0()
        .gap(px(12.))
        .flex_wrap()
        .child(stat_tile(
            StatTileSpec {
                id: "proj-detail-kpi-reviews",
                icon: IconName::GitPullRequest,
                accent: palette.info,
                title: "Open reviews".into(),
                value: summary.open_reviews.to_string(),
                subtitle: "Filtered project reviews".to_string(),
                palette,
            },
            {
                let entity = entity.clone();
                move |_, cx| {
                    entity.update(cx, |this, cx| {
                        this.open_filtered(ProjectFilterTarget::Reviews, cx);
                    });
                }
            },
        ))
        .child(stat_tile(
            StatTileSpec {
                id: "proj-detail-kpi-tutorials",
                icon: IconName::BookOpen,
                accent: palette.aqua,
                title: "Active tutorials".into(),
                value: summary.active_tutorials.to_string(),
                subtitle: "Filtered project tutorials".to_string(),
                palette,
            },
            {
                let entity = entity.clone();
                move |_, cx| {
                    entity.update(cx, |this, cx| {
                        this.open_filtered(ProjectFilterTarget::Tutorials, cx);
                    });
                }
            },
        ))
        .child(stat_tile(
            StatTileSpec {
                id: "proj-detail-kpi-candidates",
                icon: IconName::Sparkles,
                accent: palette.warn,
                title: "Candidate rules".into(),
                value: summary.candidate_learnings.to_string(),
                subtitle: format!("{} active rules", summary.active_learnings),
                palette,
            },
            {
                let entity = entity.clone();
                move |_, cx| {
                    entity.update(cx, |this, cx| {
                        this.open_filtered(ProjectFilterTarget::Learnings, cx);
                    });
                }
            },
        ))
        .child(stat_tile(
            StatTileSpec {
                id: "proj-detail-kpi-jobs",
                icon: IconName::Activity,
                accent: if summary.failed_jobs > 0 {
                    palette.danger
                } else {
                    palette.ok
                },
                title: "Active jobs".into(),
                value: summary.active_jobs.to_string(),
                subtitle: format!("{} failed", summary.failed_jobs),
                palette,
            },
            {
                let entity = entity.clone();
                move |_, cx| {
                    entity.update(cx, |this, cx| {
                        this.open_filtered(ProjectFilterTarget::Jobs, cx);
                    });
                }
            },
        ))
        .into_any_element()
}

pub(crate) const PROJ_COL_TIME_W: f32 = 76.0;
pub(crate) const PROJ_COL_TYPE_W: f32 = 92.0;
pub(crate) const PROJ_COL_REV_W: f32 = 50.0;
pub(crate) const PROJ_COL_GH_KIND_W: f32 = 94.0;
pub(crate) const PROJ_COL_GH_STATE_W: f32 = 72.0;
pub(crate) const PROJ_COL_REVIEW_STATUS_COMPACT_W: f32 = 82.0;
pub(crate) const PROJ_COL_REVIEW_STATUS_WIDE_W: f32 = 144.0;
pub(crate) const PROJ_COL_TUTORIAL_STATUS_W: f32 = 94.0;
pub(crate) const PROJ_COL_STEPS_W: f32 = 104.0;
pub(crate) const PROJ_COL_JOB_STATUS_W: f32 = 76.0;

fn render_document_row(
    idx: usize,
    doc: &DocumentItem,
    show_type: bool,
    now: i64,
    palette: ThemePalette,
    on_navigate: NavigateHandler,
) -> AnyElement {
    let doc_id = doc.id.clone();
    let title = if doc.title.trim().is_empty() {
        doc.name.clone()
    } else {
        doc.title.clone()
    };
    h_flex()
        .id(SharedString::from(format!("proj-doc-{idx}")))
        .debug_selector(move || format!("proj-doc-{idx}"))
        .w_full()
        .min_w_0()
        .items_start()
        .justify_between()
        .gap(px(10.))
        .px(px(14.))
        .py(px(10.))
        .cursor_pointer()
        .hover(move |s| s.bg(palette.hover))
        .on_click(move |_, window, cx| {
            on_navigate(AppRoute::Document { id: doc_id.clone() }, window, cx);
        })
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(3.))
                .child(
                    div()
                        .min_w_0()
                        .text_size(px(Metrics::TYPE_UI))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(palette.accent)
                        .truncate()
                        .child(title),
                )
                .when(!doc.summary.trim().is_empty(), |el| {
                    el.child(
                        div()
                            .min_w_0()
                            .text_size(px(Metrics::TYPE_DESC))
                            .text_color(palette.fg_muted)
                            .truncate()
                            .child(doc.summary.clone()),
                    )
                }),
        )
        .child(
            h_flex()
                .flex_shrink_0()
                .items_center()
                .gap(px(6.))
                .when(show_type, |el| {
                    el.child(if !doc.doc_type.trim().is_empty() {
                        neutral_badge(doc.doc_type.clone(), palette)
                            .w(px(PROJ_COL_TYPE_W))
                            .justify_center()
                            .into_any_element()
                    } else {
                        div()
                            .w(px(PROJ_COL_TYPE_W))
                            .flex_shrink_0()
                            .into_any_element()
                    })
                })
                .child(
                    tone_badge(
                        format!("r{}", doc.current_revision),
                        ToneStyle {
                            bg: palette.info_bg,
                            border: palette.info_border,
                            fg: palette.info,
                        },
                    )
                    .w(px(PROJ_COL_REV_W))
                    .justify_center()
                    .font_family(MONO_FONT),
                )
                .child(
                    div()
                        .min_w(px(PROJ_COL_TIME_W))
                        .flex_shrink_0()
                        .text_right()
                        .whitespace_nowrap()
                        .font_family(MONO_FONT)
                        .text_size(px(Metrics::TYPE_META))
                        .text_color(palette.fg_subtle)
                        .child(relative_time_label(doc.updated_at, now)),
                ),
        )
        .into_any_element()
}

fn render_note_row(
    idx: usize,
    note: &NoteItem,
    show_type: bool,
    now: i64,
    palette: ThemePalette,
    on_navigate: NavigateHandler,
) -> AnyElement {
    let note_id = note.id.clone();
    let label = if note.name.trim().is_empty() {
        note.id.clone()
    } else {
        note.name.clone()
    };
    h_flex()
        .id(SharedString::from(format!("proj-note-{idx}")))
        .debug_selector(move || format!("proj-note-{idx}"))
        .w_full()
        .min_w_0()
        .items_center()
        .justify_between()
        .gap(px(10.))
        .px(px(14.))
        .py(px(10.))
        .cursor_pointer()
        .hover(move |s| s.bg(palette.hover))
        .on_click(move |_, window, cx| {
            on_navigate(
                AppRoute::Note {
                    id: note_id.clone(),
                },
                window,
                cx,
            );
        })
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .gap(px(8.))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .font_family(MONO_FONT)
                        .text_size(px(Metrics::TYPE_DESC))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(palette.accent)
                        .child(label),
                )
                .when(!note.description.trim().is_empty(), |el| {
                    el.child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(Metrics::TYPE_DESC))
                            .text_color(palette.fg_muted)
                            .truncate()
                            .child(note.description.clone()),
                    )
                }),
        )
        .child(
            h_flex()
                .flex_shrink_0()
                .items_center()
                .gap(px(6.))
                .when(show_type, |el| {
                    el.child(if !note.note_type.trim().is_empty() {
                        neutral_badge(note.note_type.clone(), palette)
                            .w(px(PROJ_COL_TYPE_W))
                            .justify_center()
                            .into_any_element()
                    } else {
                        div()
                            .w(px(PROJ_COL_TYPE_W))
                            .flex_shrink_0()
                            .into_any_element()
                    })
                })
                .child(
                    div()
                        .min_w(px(PROJ_COL_TIME_W))
                        .flex_shrink_0()
                        .text_right()
                        .whitespace_nowrap()
                        .font_family(MONO_FONT)
                        .text_size(px(Metrics::TYPE_META))
                        .text_color(palette.fg_subtle)
                        .child(relative_time_label(note.updated_at, now)),
                ),
        )
        .into_any_element()
}

fn render_benchmark_row(
    idx: usize,
    bench: &BenchmarkItem,
    now: i64,
    palette: ThemePalette,
    on_navigate: NavigateHandler,
) -> AnyElement {
    let short_sha = format_short_sha(&bench.git_commit);
    let doc_id = bench.document_id.clone().filter(|id| !id.trim().is_empty());
    let style = benchmark_status_style(bench.status, palette);
    h_flex()
        .w_full()
        .min_w_0()
        .items_center()
        .justify_between()
        .flex_wrap()
        .gap(px(8.))
        .px(px(14.))
        .py(px(9.))
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .flex_wrap()
                .gap(px(8.))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .font_family(MONO_FONT)
                        .text_size(px(Metrics::TYPE_DESC))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(palette.fg)
                        .child(format!("{} / {}", bench.suite, bench.metric)),
                )
                .child(tone_badge(style.label, style.into()))
                .when(!short_sha.is_empty(), |el| {
                    el.child(
                        div()
                            .font_family(MONO_FONT)
                            .text_size(px(Metrics::TYPE_META))
                            .text_color(palette.fg_subtle)
                            .child(short_sha),
                    )
                }),
        )
        .child(
            h_flex()
                .flex_shrink_0()
                .items_center()
                .gap(px(8.))
                .child(
                    div()
                        .font_family(MONO_FONT)
                        .text_size(px(Metrics::TYPE_DESC))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(palette.fg)
                        .child(format_benchmark_value(bench.value, &bench.unit)),
                )
                .child(
                    div()
                        .font_family(MONO_FONT)
                        .text_size(px(Metrics::TYPE_META))
                        .text_color(palette.fg_muted)
                        .child(format_benchmark_delta(bench.delta_pct)),
                )
                .when_some(doc_id, |el, doc_id| {
                    el.child(
                        Button::new(SharedString::from(format!("proj-bench-doc-{idx}")))
                            .link()
                            .small()
                            .label("Report")
                            .on_click(move |_, window, cx| {
                                on_navigate(AppRoute::Document { id: doc_id.clone() }, window, cx);
                            }),
                    )
                })
                .child(
                    div()
                        .min_w(px(PROJ_COL_TIME_W))
                        .flex_shrink_0()
                        .text_right()
                        .whitespace_nowrap()
                        .font_family(MONO_FONT)
                        .text_size(px(Metrics::TYPE_META))
                        .text_color(palette.fg_subtle)
                        .child(relative_time_label(bench.recorded_at, now)),
                ),
        )
        .into_any_element()
}

fn render_repos_card(repos: &[GitHubRepoItem], now: i64, palette: ThemePalette) -> AnyElement {
    let mut rows = v_flex().w_full().min_w_0();
    for (idx, repo) in repos.iter().enumerate() {
        let safe_url = valid_http_url(&repo.html_url);
        rows = rows
            .when(idx > 0, |el| {
                el.child(div().w_full().h(px(1.)).bg(palette.border_subtle))
            })
            .child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .gap(px(6.))
                    .px(px(14.))
                    .py(px(10.))
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .items_center()
                            .justify_between()
                            .gap(px(8.))
                            .child(
                                h_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .flex_wrap()
                                    .items_center()
                                    .gap(px(6.))
                                    .child(
                                        div()
                                            .font_family(MONO_FONT)
                                            .text_size(px(Metrics::TYPE_DESC))
                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                            .text_color(palette.fg)
                                            .child(repo.full_name.clone()),
                                    )
                                    .when(repo.is_private, |el| {
                                        el.child(neutral_badge("private", palette))
                                    })
                                    .when(repo.is_archived, |el| {
                                        el.child(neutral_badge("archived", palette))
                                    })
                                    .when(!repo.primary_language.trim().is_empty(), |el| {
                                        el.child(neutral_badge(
                                            repo.primary_language.clone(),
                                            palette,
                                        ))
                                    })
                                    .when(!repo.latest_release_tag.trim().is_empty(), |el| {
                                        el.child(
                                            neutral_badge(repo.latest_release_tag.clone(), palette)
                                                .font_family(MONO_FONT),
                                        )
                                    }),
                            )
                            .when_some(safe_url, |el, url| {
                                el.child(render_external_link_icon(
                                    format!("proj-repo-ext-{idx}"),
                                    url,
                                    palette,
                                ))
                            }),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .flex_wrap()
                            .items_center()
                            .gap(px(10.))
                            .font_family(MONO_FONT)
                            .text_size(px(Metrics::TYPE_META))
                            .text_color(palette.fg_subtle)
                            .when(!repo.default_branch.trim().is_empty(), |el| {
                                el.child(
                                    h_flex()
                                        .items_center()
                                        .gap(px(4.))
                                        .child(crate::assets::lucide_icon(
                                            IconName::GitBranch,
                                            px(crate::assets::ICON_MICRO),
                                            palette.fg_subtle,
                                        ))
                                        .child(repo.default_branch.clone()),
                                )
                            })
                            .child(format!("{} PRs", repo.open_prs_count))
                            .child(format!("{} issues", repo.open_issues_count))
                            .when(repo.last_synced_at.is_some(), |el| {
                                el.child(format!(
                                    "synced {}",
                                    relative_time_label(repo.last_synced_at, now)
                                ))
                            })
                            .when(repo.last_webhook_at.is_some(), |el| {
                                el.child(format!(
                                    "webhook {}",
                                    relative_time_label(repo.last_webhook_at, now)
                                ))
                            }),
                    ),
            );
    }
    surface_card(palette).child(rows).into_any_element()
}

fn render_github_item_row(
    idx: usize,
    item: &GitHubItemRecord,
    show_kind: bool,
    show_state: bool,
    now: i64,
    palette: ThemePalette,
    on_navigate: NavigateHandler,
) -> AnyElement {
    let item_id = item.id.clone();
    let safe_url = valid_http_url(&item.url);
    let branch_chip = (item.kind == "pr")
        .then(|| format_pr_branch_label(&item.head_ref, &item.base_ref))
        .flatten();
    let state_style = github_item_state_style(&item.state, item.is_draft, palette);
    let review_badge = github_review_decision_style(&item.review_decision, palette);
    let checks_badge = github_checks_badge(
        &item.checks_state,
        item.checks_passed,
        item.checks_failed,
        item.checks_pending,
        palette,
    );

    h_flex()
        .id(SharedString::from(format!("proj-gh-{idx}")))
        .debug_selector(move || format!("proj-gh-{idx}"))
        .w_full()
        .min_w_0()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .px(px(14.))
        .py(px(9.))
        .cursor_pointer()
        .hover(move |s| s.bg(palette.hover))
        .on_click(move |_, window, cx| {
            on_navigate(
                AppRoute::GitHubItem {
                    id: item_id.clone(),
                },
                window,
                cx,
            );
        })
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .flex_wrap()
                .gap(px(8.))
                .child(
                    div()
                        .flex_shrink_0()
                        .font_family(MONO_FONT)
                        .text_size(px(Metrics::TYPE_META))
                        .text_color(palette.fg_muted)
                        .child(format!("#{}", item.number)),
                )
                .child(
                    div()
                        .min_w_0()
                        .text_size(px(Metrics::TYPE_DESC))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(palette.accent)
                        .truncate()
                        .child(item.title.clone()),
                )
                .when_some(branch_chip, |el, branch| {
                    el.child(neutral_badge(branch, palette).font_family(MONO_FONT))
                }),
        )
        .child(
            h_flex()
                .flex_shrink_0()
                .items_center()
                .gap(px(6.))
                .when(show_kind, |el| {
                    el.child(if !item.kind.trim().is_empty() {
                        neutral_badge(item.kind.clone(), palette)
                            .w(px(PROJ_COL_GH_KIND_W))
                            .justify_center()
                            .into_any_element()
                    } else {
                        div()
                            .w(px(PROJ_COL_GH_KIND_W))
                            .flex_shrink_0()
                            .into_any_element()
                    })
                })
                .when(show_state, |el| {
                    el.child(if !item.state.trim().is_empty() {
                        tone_badge(state_style.label, state_style.into())
                            .w(px(PROJ_COL_GH_STATE_W))
                            .justify_center()
                            .into_any_element()
                    } else {
                        div()
                            .w(px(PROJ_COL_GH_STATE_W))
                            .flex_shrink_0()
                            .into_any_element()
                    })
                })
                .when_some(review_badge, |el, badge| {
                    el.child(tone_badge(badge.label, badge.into()))
                })
                .when_some(checks_badge, |el, badge| {
                    el.child(render_checks_pill(badge))
                })
                .when(item.comment_count > 0, |el| {
                    el.child(
                        h_flex()
                            .flex_shrink_0()
                            .items_center()
                            .gap(px(3.))
                            .font_family(MONO_FONT)
                            .text_size(px(Metrics::TYPE_META))
                            .text_color(palette.fg_muted)
                            .child(crate::assets::lucide_icon(
                                IconName::MessageSquare,
                                px(crate::assets::ICON_MICRO),
                                palette.fg_subtle,
                            ))
                            .child(item.comment_count.to_string()),
                    )
                })
                .child(
                    div()
                        .min_w(px(PROJ_COL_TIME_W))
                        .flex_shrink_0()
                        .text_right()
                        .whitespace_nowrap()
                        .font_family(MONO_FONT)
                        .text_size(px(Metrics::TYPE_META))
                        .text_color(palette.fg_subtle)
                        .child(relative_time_label(item.github_updated_at, now)),
                )
                .when_some(safe_url, |el, url| {
                    el.child(render_external_link_icon(
                        format!("proj-gh-ext-{idx}"),
                        url,
                        palette,
                    ))
                }),
        )
        .into_any_element()
}

fn render_review_row(
    idx: usize,
    summary: &ReviewSummary,
    status_w: f32,
    now: i64,
    palette: ThemePalette,
    on_navigate: NavigateHandler,
) -> AnyElement {
    let rev_id = summary.review.id.clone();
    let title = if summary.review.title.trim().is_empty() {
        rev_id.clone()
    } else {
        summary.review.title.clone()
    };
    let style = review_status_style(summary.review.status, palette);
    h_flex()
        .id(SharedString::from(format!("proj-review-{idx}")))
        .w_full()
        .min_w_0()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .px(px(14.))
        .py(px(9.))
        .cursor_pointer()
        .hover(move |s| s.bg(palette.hover))
        .on_click(move |_, window, cx| {
            on_navigate(AppRoute::ReviewDetail { id: rev_id.clone() }, window, cx);
        })
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .gap(px(8.))
                .child(
                    div()
                        .min_w_0()
                        .text_size(px(Metrics::TYPE_UI))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(palette.accent)
                        .truncate()
                        .child(title),
                )
                .when(!summary.review.branch.trim().is_empty(), |el| {
                    el.child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_family(MONO_FONT)
                            .text_size(px(Metrics::TYPE_META))
                            .text_color(palette.fg_subtle)
                            .child(summary.review.branch.clone()),
                    )
                }),
        )
        .child(
            h_flex()
                .flex_shrink_0()
                .items_center()
                .gap(px(6.))
                .child(
                    tone_badge(style.label, style.into())
                        .w(px(status_w))
                        .justify_center(),
                )
                .child(
                    div()
                        .min_w(px(PROJ_COL_TIME_W))
                        .flex_shrink_0()
                        .text_right()
                        .whitespace_nowrap()
                        .font_family(MONO_FONT)
                        .text_size(px(Metrics::TYPE_META))
                        .text_color(palette.fg_subtle)
                        .child(relative_time_label(summary.review.updated_at, now)),
                ),
        )
        .into_any_element()
}

fn render_tutorial_row(
    idx: usize,
    item: &TutorialSummaryItem,
    now: i64,
    palette: ThemePalette,
    on_navigate: NavigateHandler,
) -> AnyElement {
    let tut_id = item.tutorial.id.clone();
    let title = if item.tutorial.title.trim().is_empty() {
        tut_id.clone()
    } else {
        item.tutorial.title.clone()
    };
    let style = tutorial_status_style(item.tutorial.status, palette);
    h_flex()
        .id(SharedString::from(format!("proj-tutorial-{idx}")))
        .w_full()
        .min_w_0()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .px(px(14.))
        .py(px(9.))
        .cursor_pointer()
        .hover(move |s| s.bg(palette.hover))
        .on_click(move |_, window, cx| {
            on_navigate(AppRoute::TutorialDetail { id: tut_id.clone() }, window, cx);
        })
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(px(Metrics::TYPE_UI))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(palette.accent)
                .truncate()
                .child(title),
        )
        .child(
            h_flex()
                .flex_shrink_0()
                .items_center()
                .gap(px(6.))
                .child(
                    tone_badge(style.label, style.into())
                        .w(px(PROJ_COL_TUTORIAL_STATUS_W))
                        .justify_center(),
                )
                .child(
                    neutral_badge(
                        format!("{}/{} steps", item.completed_step_count, item.step_count),
                        palette,
                    )
                    .w(px(PROJ_COL_STEPS_W))
                    .justify_center()
                    .font_family(MONO_FONT),
                )
                .child(
                    div()
                        .min_w(px(PROJ_COL_TIME_W))
                        .flex_shrink_0()
                        .text_right()
                        .whitespace_nowrap()
                        .font_family(MONO_FONT)
                        .text_size(px(Metrics::TYPE_META))
                        .text_color(palette.fg_subtle)
                        .child(relative_time_label(item.tutorial.updated_at, now)),
                ),
        )
        .into_any_element()
}

fn render_resource_row(idx: usize, res: &ResourceItem, palette: ThemePalette) -> AnyElement {
    let safe_url = valid_http_url(&res.url);
    v_flex()
        .w_full()
        .min_w_0()
        .gap(px(4.))
        .px(px(14.))
        .py(px(10.))
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .items_center()
                .child(match safe_url {
                    Some(url) => Button::new(SharedString::from(format!("proj-res-{idx}")))
                        .link()
                        .small()
                        .icon(IconName::ExternalLink)
                        .label(res.title.clone())
                        .on_click(move |_, _, cx| {
                            cx.open_url(&url);
                        })
                        .into_any_element(),
                    None => div()
                        .min_w_0()
                        .text_size(px(Metrics::TYPE_UI))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(palette.fg)
                        .child(res.title.clone())
                        .into_any_element(),
                }),
        )
        .when(!res.when_to_read.trim().is_empty(), |el| {
            el.child(
                div()
                    .min_w_0()
                    .text_size(px(Metrics::TYPE_DESC))
                    .text_color(palette.fg_muted)
                    .child(res.when_to_read.clone()),
            )
        })
        .into_any_element()
}

fn render_job_row(
    idx: usize,
    job: &EnrichmentJobItem,
    now: i64,
    palette: ThemePalette,
    on_navigate: NavigateHandler,
) -> AnyElement {
    let style = job_status_style(job.status, palette);
    let target_kind = KnowledgeRecordKind::from_proto_str(&job.target_kind);
    let target_route = route_for_record_link(&target_kind, &job.target_id);
    let target_label = format!("{}:{}", job.target_kind, job.target_id);
    h_flex()
        .w_full()
        .min_w_0()
        .items_center()
        .justify_between()
        .flex_wrap()
        .gap(px(8.))
        .px(px(14.))
        .py(px(9.))
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .flex_wrap()
                .gap(px(8.))
                .child(
                    div()
                        .flex_shrink_0()
                        .font_family(MONO_FONT)
                        .text_size(px(Metrics::TYPE_META))
                        .text_color(palette.fg_subtle)
                        .child(format!("#{}", job.id)),
                )
                .child(neutral_badge(job.job_type.clone(), palette).font_family(MONO_FONT))
                .child(match target_route {
                    Some(route) => Button::new(SharedString::from(format!("proj-job-{idx}")))
                        .link()
                        .small()
                        .label(target_label)
                        .on_click(move |_, window, cx| {
                            on_navigate(route.clone(), window, cx);
                        })
                        .into_any_element(),
                    None => div()
                        .min_w_0()
                        .truncate()
                        .font_family(MONO_FONT)
                        .text_size(px(Metrics::TYPE_DESC))
                        .text_color(palette.fg_muted)
                        .child(target_label)
                        .into_any_element(),
                }),
        )
        .child(
            h_flex()
                .flex_shrink_0()
                .items_center()
                .gap(px(6.))
                .child(
                    tone_badge(style.label, style.into())
                        .w(px(PROJ_COL_JOB_STATUS_W))
                        .justify_center(),
                )
                .child(
                    div()
                        .min_w(px(PROJ_COL_TIME_W))
                        .flex_shrink_0()
                        .text_right()
                        .whitespace_nowrap()
                        .font_family(MONO_FONT)
                        .text_size(px(Metrics::TYPE_META))
                        .text_color(palette.fg_subtle)
                        .child(relative_time_label(job.updated_at, now)),
                ),
        )
        .into_any_element()
}
