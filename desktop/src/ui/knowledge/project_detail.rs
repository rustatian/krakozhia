use std::rc::Rc;
use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _,
    IntoElement, ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, Task, Window, div, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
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
use crate::ui::kit::{
    ActionButtonSpec, ActionSize, ActionVariant, Metrics, StatTileSpec, action_button, empty_state,
    error_panel, grouped_card, neutral_badge, pane_header, section_header, stat_tile, surface_card,
    tone_badge,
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
struct ProjectLiveSignature {
    summary: Option<WorkspaceProjectItem>,
    review_count: usize,
    tutorial_count: usize,
    candidate_count: usize,
}

fn project_signature(state: &WorkspaceState, project: &str) -> ProjectLiveSignature {
    ProjectLiveSignature {
        summary: state.project_summary(project).cloned(),
        review_count: state
            .reviews
            .iter()
            .filter(|r| r.review.project == project)
            .count(),
        tutorial_count: state
            .tutorials
            .iter()
            .filter(|t| t.project == project)
            .count(),
        candidate_count: state
            .candidate_learnings
            .iter()
            .filter(|l| l.project == project)
            .count(),
    }
}

/// Live project dashboard powered by `KnowledgeService.GetProjectDetail` and `WorkspaceStore`.
pub struct ProjectDetailView {
    project: String,
    pub(crate) detail: Option<ProjectDetailData>,
    pub(crate) loading: bool,
    pub(crate) error: Option<String>,
    connected: bool,
    load_generation: u64,
    connection_generation: u64,
    last_signature: ProjectLiveSignature,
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
            .map(|ws| project_signature(&ws.read(cx).state, &project))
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
            workspace_store,
            load_task: None,
            debounce_task: None,
            _subscriptions: subscriptions,
        };
        if connected {
            view.reload(true, cx);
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
        self.last_signature = self
            .workspace_store
            .as_ref()
            .map(|ws| project_signature(&ws.read(cx).state, &self.project))
            .unwrap_or_default();
        if connected {
            self.reload(true, cx);
        } else {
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
        cx.notify();
    }

    /// Reloads project detail after connection recovery when missing or errored.
    pub fn reload_if_needed_on_recovery(&mut self, cx: &mut Context<Self>) {
        self.connected = true;
        if self.load_task.is_none() && (self.error.is_some() || self.detail.is_none()) {
            self.reload(self.detail.is_none(), cx);
        }
    }

    fn active_project_slug(&self) -> &str {
        self.detail
            .as_ref()
            .map(|d| d.project.trim())
            .filter(|p| !p.is_empty())
            .unwrap_or(&self.project)
    }

    fn reload(&mut self, show_spinner: bool, cx: &mut Context<Self>) {
        if !self.connected {
            return;
        }
        self.load_generation = self.load_generation.wrapping_add(1);
        let load_gen = self.load_generation;
        let conn_gen = self.connection_generation;
        if show_spinner && self.detail.is_none() {
            self.loading = true;
        }
        self.error = None;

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
                        if let Some(ws) = &this.workspace_store {
                            let canonical = this.active_project_slug();
                            this.last_signature = project_signature(&ws.read(cx).state, canonical);
                        }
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
        if !self.connected {
            return;
        }
        let canonical = self.active_project_slug().to_string();
        let next_sig = project_signature(&ws.read(cx).state, &canonical);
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
        let workspace = self
            .workspace_store
            .as_ref()
            .map(|ws| ws.read(cx).state.clone())
            .unwrap_or_default();
        let display_name = self.active_project_slug();
        let summary = workspace
            .project_summary(display_name)
            .or_else(|| workspace.project_summary(&self.project))
            .cloned()
            .unwrap_or(WorkspaceProjectItem {
                project: display_name.to_string(),
                ..Default::default()
            });

        let subtitle = match &self.detail {
            Some(detail) => format!(
                "{} documents, {} notes, {} reviews, {} tutorials, {} resources",
                detail.documents.len(),
                detail.notes.len(),
                detail.reviews.len(),
                detail.tutorials.len(),
                detail.resources.len(),
            ),
            None => format!(
                "{} docs · {} notes · {} active rules · {} benchmarks",
                summary.documents, summary.notes, summary.active_learnings, summary.benchmarks,
            ),
        };

        let shell_entity = cx.entity();
        let nav_handler: NavigateHandler = Rc::new(move |route, _window, cx| {
            shell_entity.update(cx, |this, cx| this.navigate(route, cx));
        });

        let header = self.render_header(display_name, subtitle, palette, cx);

        let kpis = h_flex()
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
                    let entity = cx.entity();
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
                    let entity = cx.entity();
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
                    let entity = cx.entity();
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
                    let entity = cx.entity();
                    move |_, cx| {
                        entity.update(cx, |this, cx| {
                            this.open_filtered(ProjectFilterTarget::Jobs, cx);
                        });
                    }
                },
            ));

        let mut body = v_flex()
            .w_full()
            .min_w_0()
            .gap(px(Metrics::SECTION_GAP))
            .child(kpis);

        if let Some(err) = &self.error {
            body = body.child(error_panel(
                "project-detail-error",
                err.clone(),
                palette,
                None,
            ));
        } else if !self.connected {
            body = body.child(surface_card(palette).child(empty_state(
                IconName::Unplug,
                "Connection required",
                "Configure endpoint URL and Bearer token in Settings to inspect project records.",
                None,
                palette,
            )));
        } else if self.loading && self.detail.is_none() {
            body = body.child(surface_card(palette).child(empty_state(
                IconName::FolderGit2,
                "Loading project",
                "Fetching project documents, notes, benchmarks, and activity...",
                None,
                palette,
            )));
        }

        if let Some(detail) = &self.detail {
            body = body
                .child(render_documents_card(
                    &detail.documents,
                    now,
                    palette,
                    Rc::clone(&nav_handler),
                ))
                .child(render_notes_card(
                    &detail.notes,
                    now,
                    palette,
                    Rc::clone(&nav_handler),
                ));

            if !detail.benchmarks.is_empty() {
                body = body.child(render_benchmarks_card(
                    &detail.benchmarks,
                    now,
                    palette,
                    Rc::clone(&nav_handler),
                ));
            }
            if !detail.github_repos.is_empty() {
                body = body.child(render_repos_card(&detail.github_repos, palette));
            }
            if !detail.github_items.is_empty() {
                body = body.child(render_github_items_card(&detail.github_items, now, palette));
            }
            if !detail.reviews.is_empty() {
                body = body.child(render_reviews_card(
                    &detail.reviews,
                    now,
                    palette,
                    Rc::clone(&nav_handler),
                ));
            }
            if !detail.tutorials.is_empty() {
                body = body.child(render_tutorials_card(
                    &detail.tutorials,
                    now,
                    palette,
                    Rc::clone(&nav_handler),
                ));
            }
            if !detail.resources.is_empty() {
                body = body.child(render_resources_card(&detail.resources, palette));
            }
            if !detail.jobs.is_empty() {
                let queue_entity = cx.entity();
                body = body.child(render_jobs_card(
                    &detail.jobs,
                    now,
                    palette,
                    Rc::clone(&nav_handler),
                    Rc::new(move |_, cx| {
                        queue_entity.update(cx, |this, cx| {
                            this.open_filtered(ProjectFilterTarget::Jobs, cx);
                        });
                    }),
                ));
            }
        }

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
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .overflow_x_hidden()
                    .overflow_y_scroll()
                    .restrict_scroll_to_axis()
                    .p(px(Metrics::PAGE_EDGE))
                    .child(body),
            )
    }
}

fn project_section(
    title: impl Into<SharedString>,
    trailing: Option<AnyElement>,
    body: AnyElement,
    palette: ThemePalette,
) -> AnyElement {
    v_flex()
        .w_full()
        .min_w_0()
        .gap(px(Metrics::LABEL_GAP))
        .child(section_header(title, trailing, palette))
        .child(body)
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

fn render_documents_card(
    docs: &[DocumentItem],
    now: i64,
    palette: ThemePalette,
    on_navigate: NavigateHandler,
) -> AnyElement {
    let body = if docs.is_empty() {
        surface_card(palette)
            .px(px(14.))
            .py(px(12.))
            .child(
                div()
                    .text_size(px(Metrics::TYPE_DESC))
                    .text_color(palette.fg_muted)
                    .child("No documents indexed for this project yet."),
            )
            .into_any_element()
    } else {
        let show_type = docs.iter().any(|d| !d.doc_type.trim().is_empty());
        let rows = docs
            .iter()
            .enumerate()
            .map(|(idx, doc)| {
                let doc_id = doc.id.clone();
                let title = if doc.title.trim().is_empty() {
                    doc.name.clone()
                } else {
                    doc.title.clone()
                };
                let nav = Rc::clone(&on_navigate);
                h_flex()
                    .id(SharedString::from(format!("proj-doc-{idx}")))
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
                        nav(AppRoute::Document { id: doc_id.clone() }, window, cx);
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
            })
            .collect();
        grouped_card(rows, palette)
    };

    project_section(format!("Documents ({})", docs.len()), None, body, palette)
}

fn render_notes_card(
    notes: &[NoteItem],
    now: i64,
    palette: ThemePalette,
    on_navigate: NavigateHandler,
) -> AnyElement {
    let body = if notes.is_empty() {
        surface_card(palette)
            .px(px(14.))
            .py(px(12.))
            .child(
                div()
                    .text_size(px(Metrics::TYPE_DESC))
                    .text_color(palette.fg_muted)
                    .child("No memory notes stored for this project yet."),
            )
            .into_any_element()
    } else {
        let show_type = notes.iter().any(|n| !n.note_type.trim().is_empty());
        let rows = notes
            .iter()
            .enumerate()
            .map(|(idx, note)| {
                let note_id = note.id.clone();
                let label = if note.name.trim().is_empty() {
                    note.id.clone()
                } else {
                    note.name.clone()
                };
                let nav = Rc::clone(&on_navigate);
                h_flex()
                    .id(SharedString::from(format!("proj-note-{idx}")))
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
                        nav(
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
            })
            .collect();
        grouped_card(rows, palette)
    };

    project_section(format!("Notes ({})", notes.len()), None, body, palette)
}

fn render_benchmarks_card(
    benchmarks: &[BenchmarkItem],
    now: i64,
    palette: ThemePalette,
    on_navigate: NavigateHandler,
) -> AnyElement {
    let rows = benchmarks
        .iter()
        .enumerate()
        .map(|(idx, bench)| {
            let short_sha = format_short_sha(&bench.git_commit);
            let doc_id = bench.document_id.clone().filter(|id| !id.trim().is_empty());
            let nav = Rc::clone(&on_navigate);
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
                                        nav(AppRoute::Document { id: doc_id.clone() }, window, cx);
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
        })
        .collect();

    project_section(
        format!("Recent benchmarks ({})", benchmarks.len()),
        None,
        grouped_card(rows, palette),
        palette,
    )
}

fn render_repos_card(repos: &[GitHubRepoItem], palette: ThemePalette) -> AnyElement {
    let chips = surface_card(palette)
        .p(px(14.))
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .flex_wrap()
                .gap(px(6.))
                .children(repos.iter().map(|repo| {
                    let suffix = if repo.is_archived {
                        " (archived)"
                    } else if repo.is_private {
                        " (private)"
                    } else {
                        ""
                    };
                    neutral_badge(format!("{}{}", repo.full_name, suffix), palette)
                        .font_family(MONO_FONT)
                })),
        )
        .into_any_element();
    project_section(
        format!("GitHub repositories ({})", repos.len()),
        None,
        chips,
        palette,
    )
}

fn render_github_items_card(
    items: &[GitHubItemRecord],
    now: i64,
    palette: ThemePalette,
) -> AnyElement {
    let show_kind = items.iter().any(|i| !i.kind.trim().is_empty());
    let show_state = items.iter().any(|i| !i.state.trim().is_empty());
    let rows = items
        .iter()
        .enumerate()
        .map(|(idx, item)| {
            let safe_url = valid_http_url(&item.url);
            h_flex()
                .w_full()
                .min_w_0()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .px(px(14.))
                .py(px(9.))
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            div()
                                .flex_shrink_0()
                                .font_family(MONO_FONT)
                                .text_size(px(Metrics::TYPE_META))
                                .text_color(palette.fg_muted)
                                .child(format!("#{}", item.number)),
                        )
                        .child(match safe_url {
                            Some(url) => Button::new(SharedString::from(format!("proj-gh-{idx}")))
                                .link()
                                .small()
                                .icon(IconName::ExternalLink)
                                .label(item.title.clone())
                                .on_click(move |_, _, cx| {
                                    cx.open_url(&url);
                                })
                                .into_any_element(),
                            None => div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(Metrics::TYPE_DESC))
                                .text_color(palette.fg)
                                .truncate()
                                .child(item.title.clone())
                                .into_any_element(),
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
                                tone_badge(
                                    item.state.clone(),
                                    ToneStyle {
                                        bg: palette.info_bg,
                                        border: palette.info_border,
                                        fg: palette.info,
                                    },
                                )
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
                        ),
                )
                .into_any_element()
        })
        .collect();

    project_section(
        format!("GitHub issues & PRs ({})", items.len()),
        None,
        grouped_card(rows, palette),
        palette,
    )
}

fn render_reviews_card(
    reviews: &[ReviewSummary],
    now: i64,
    palette: ThemePalette,
    on_navigate: NavigateHandler,
) -> AnyElement {
    let status_w = if reviews
        .iter()
        .any(|s| s.review.status == pb::ReviewStatus::ChangesRequested)
    {
        PROJ_COL_REVIEW_STATUS_WIDE_W
    } else {
        PROJ_COL_REVIEW_STATUS_COMPACT_W
    };
    let rows = reviews
        .iter()
        .enumerate()
        .map(|(idx, summary)| {
            let rev_id = summary.review.id.clone();
            let title = if summary.review.title.trim().is_empty() {
                rev_id.clone()
            } else {
                summary.review.title.clone()
            };
            let style = review_status_style(summary.review.status, palette);
            let nav = Rc::clone(&on_navigate);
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
                    nav(AppRoute::ReviewDetail { id: rev_id.clone() }, window, cx);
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
        })
        .collect();

    project_section(
        format!("Code reviews ({})", reviews.len()),
        None,
        grouped_card(rows, palette),
        palette,
    )
}

fn render_tutorials_card(
    tutorials: &[TutorialSummaryItem],
    now: i64,
    palette: ThemePalette,
    on_navigate: NavigateHandler,
) -> AnyElement {
    let rows = tutorials
        .iter()
        .enumerate()
        .map(|(idx, item)| {
            let tut_id = item.tutorial.id.clone();
            let title = if item.tutorial.title.trim().is_empty() {
                tut_id.clone()
            } else {
                item.tutorial.title.clone()
            };
            let style = tutorial_status_style(item.tutorial.status, palette);
            let nav = Rc::clone(&on_navigate);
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
                    nav(AppRoute::TutorialDetail { id: tut_id.clone() }, window, cx);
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
        })
        .collect();

    project_section(
        format!("Tutorials ({})", tutorials.len()),
        None,
        grouped_card(rows, palette),
        palette,
    )
}

fn render_resources_card(resources: &[ResourceItem], palette: ThemePalette) -> AnyElement {
    let rows = resources
        .iter()
        .enumerate()
        .map(|(idx, res)| {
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
        })
        .collect();

    project_section(
        format!("Curated resources ({})", resources.len()),
        None,
        grouped_card(rows, palette),
        palette,
    )
}

fn render_jobs_card(
    jobs: &[EnrichmentJobItem],
    now: i64,
    palette: ThemePalette,
    on_navigate: NavigateHandler,
    on_open_queue: crate::ui::rail::ToggleHandler,
) -> AnyElement {
    let rows = jobs
        .iter()
        .enumerate()
        .map(|(idx, job)| {
            let style = job_status_style(job.status, palette);
            let target_kind = KnowledgeRecordKind::from_proto_str(&job.target_kind);
            let target_route = route_for_record_link(&target_kind, &job.target_id);
            let target_label = format!("{}:{}", job.target_kind, job.target_id);
            let nav = Rc::clone(&on_navigate);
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
                            Some(route) => {
                                Button::new(SharedString::from(format!("proj-job-{idx}")))
                                    .link()
                                    .small()
                                    .label(target_label)
                                    .on_click(move |_, window, cx| {
                                        nav(route.clone(), window, cx);
                                    })
                                    .into_any_element()
                            }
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
        })
        .collect();

    let trailing = action_button(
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
        move |window, cx| on_open_queue(window, cx),
    );

    project_section(
        format!("Recent enrichment jobs ({})", jobs.len()),
        Some(trailing),
        grouped_card(rows, palette),
        palette,
    )
}
