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
use crate::assets::{ICON_MICRO, ICON_ROW, lucide_icon};
use crate::state::{
    AppRoute, WorkspaceProjectItem, WorkspaceState, WorkspaceStore, WorkspaceStoreGlobal,
};
use crate::theme::{GruvboxPalette, MONO_FONT};
use crate::ui::dashboard::{KpiCardSpec, kpi_card};
use crate::ui::rail::NavigateHandler;
use crate::ui::review::badges::{now_unix_secs, review_status_style, status_pill, tone_pill};
use crate::ui::review::valid_http_url;
use crate::ui::tutorial::{format_short_sha, tutorial_status_style};

use super::{
    benchmark_status_style, job_status_style, render_empty_section, render_error_banner,
    render_section_card, route_for_record_link,
};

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
                        if let Some(ws) = &this.workspace_store {
                            let canonical = data.project.trim();
                            let key = if canonical.is_empty() {
                                &this.project
                            } else {
                                canonical
                            };
                            this.last_signature = project_signature(&ws.read(cx).state, key);
                        }
                        this.detail = Some(data);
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
        let project = self
            .detail
            .as_ref()
            .map(|d| d.project.trim())
            .filter(|p| !p.is_empty())
            .unwrap_or(&self.project)
            .to_string();
        cx.emit(ProjectDetailEvent::OpenFiltered { target, project });
    }

    fn render_header(
        &self,
        display_name: &str,
        subtitle: String,
        palette: GruvboxPalette,
        cx: &Context<Self>,
    ) -> AnyElement {
        h_flex()
            .w_full()
            .px(px(20.))
            .py(px(12.))
            .bg(palette.surface)
            .border_b_1()
            .border_color(palette.border)
            .items_center()
            .justify_between()
            .flex_wrap()
            .gap(px(12.))
            .child(
                h_flex()
                    .items_center()
                    .gap(px(10.))
                    .child(lucide_icon(
                        IconName::FolderGit2,
                        px(ICON_ROW + 4.),
                        palette.accent,
                    ))
                    .child(
                        v_flex()
                            .gap(px(2.))
                            .child(
                                div()
                                    .font_family(MONO_FONT)
                                    .text_lg()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(palette.fg)
                                    .child(display_name.to_string()),
                            )
                            .child(div().text_xs().text_color(palette.fg_muted).child(subtitle)),
                    ),
            )
            .child(
                h_flex()
                    .items_center()
                    .flex_wrap()
                    .gap(px(6.))
                    .child(
                        Button::new("proj-filter-reviews")
                            .debug_selector(|| "proj-filter-reviews".to_string())
                            .outline()
                            .small()
                            .label("Reviews")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.open_filtered(ProjectFilterTarget::Reviews, cx);
                            })),
                    )
                    .child(
                        Button::new("proj-filter-tutorials")
                            .outline()
                            .small()
                            .label("Tutorials")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.open_filtered(ProjectFilterTarget::Tutorials, cx);
                            })),
                    )
                    .child(
                        Button::new("proj-filter-learnings")
                            .outline()
                            .small()
                            .label("Learnings")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.open_filtered(ProjectFilterTarget::Learnings, cx);
                            })),
                    )
                    .child(
                        Button::new("proj-filter-resources")
                            .outline()
                            .small()
                            .label("Resources")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.open_filtered(ProjectFilterTarget::Resources, cx);
                            })),
                    )
                    .child(
                        Button::new("proj-filter-jobs")
                            .outline()
                            .small()
                            .label("Jobs")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.open_filtered(ProjectFilterTarget::Jobs, cx);
                            })),
                    )
                    .child(
                        Button::new("proj-back-dashboard")
                            .outline()
                            .small()
                            .icon(lucide_icon(
                                IconName::ArrowLeft,
                                px(ICON_MICRO),
                                palette.fg_muted,
                            ))
                            .label("Dashboard")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.navigate(AppRoute::Home, cx);
                            })),
                    ),
            )
            .into_any_element()
    }
}

impl gpui::Render for ProjectDetailView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = GruvboxPalette::for_mode(cx.theme().mode);
        let now = now_unix_secs();
        let workspace = self
            .workspace_store
            .as_ref()
            .map(|ws| ws.read(cx).state.clone())
            .unwrap_or_default();
        let display_name = self
            .detail
            .as_ref()
            .map(|d| d.project.trim())
            .filter(|p| !p.is_empty())
            .unwrap_or(&self.project);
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
            .gap(px(10.))
            .flex_wrap()
            .child(kpi_card(
                KpiCardSpec {
                    id: "proj-detail-kpi-reviews",
                    icon: IconName::GitPullRequest,
                    accent: palette.info,
                    title: "Open Reviews",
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
            .child(kpi_card(
                KpiCardSpec {
                    id: "proj-detail-kpi-tutorials",
                    icon: IconName::BookOpen,
                    accent: palette.aqua,
                    title: "Active Tutorials",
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
            .child(kpi_card(
                KpiCardSpec {
                    id: "proj-detail-kpi-candidates",
                    icon: IconName::Sparkles,
                    accent: palette.warn,
                    title: "Candidate Rules",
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
            .child(kpi_card(
                KpiCardSpec {
                    id: "proj-detail-kpi-jobs",
                    icon: IconName::Activity,
                    accent: if summary.failed_jobs > 0 {
                        palette.danger
                    } else {
                        palette.ok
                    },
                    title: "Active Jobs",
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

        let mut body = v_flex().w_full().max_w(px(1140.)).gap(px(14.)).child(kpis);

        if let Some(err) = &self.error {
            body = body.child(render_error_banner("project-detail-error", err, palette));
        } else if !self.connected {
            body = body.child(render_section_card(
                "Connection Required",
                None,
                None,
                palette,
                render_empty_section(
                    "Configure endpoint URL and Bearer token in Settings to inspect project records.",
                    palette,
                ),
            ));
        } else if self.loading && self.detail.is_none() {
            body = body.child(render_section_card(
                "Loading Project",
                None,
                None,
                palette,
                render_empty_section(
                    "Fetching project documents, notes, benchmarks, and activity...",
                    palette,
                ),
            ));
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
            .min_h_0()
            .overflow_hidden()
            .child(header)
            .child(
                div()
                    .id("project-detail-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p(px(20.))
                    .child(body),
            )
    }
}

fn render_documents_card(
    docs: &[DocumentItem],
    now: i64,
    palette: GruvboxPalette,
    on_navigate: NavigateHandler,
) -> AnyElement {
    let body = if docs.is_empty() {
        render_empty_section("No documents indexed for this project yet.", palette)
    } else {
        v_flex()
            .gap(px(6.))
            .children(docs.iter().enumerate().map(|(idx, doc)| {
                let doc_id = doc.id.clone();
                let title = if doc.title.trim().is_empty() {
                    doc.name.clone()
                } else {
                    doc.title.clone()
                };
                let nav = Rc::clone(&on_navigate);
                h_flex()
                    .id(SharedString::from(format!("proj-doc-{idx}")))
                    .items_start()
                    .justify_between()
                    .gap(px(10.))
                    .px(px(10.))
                    .py(px(8.))
                    .rounded(px(6.))
                    .bg(palette.surface_2)
                    .border_1()
                    .border_color(palette.border_subtle)
                    .cursor_pointer()
                    .hover(|s| s.border_color(palette.border_strong))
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
                                    .text_sm()
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .text_color(palette.accent)
                                    .truncate()
                                    .child(title),
                            )
                            .when(!doc.summary.trim().is_empty(), |el| {
                                el.child(
                                    div()
                                        .text_xs()
                                        .text_color(palette.fg_muted)
                                        .truncate()
                                        .child(doc.summary.clone()),
                                )
                            }),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(6.))
                            .when(!doc.doc_type.trim().is_empty(), |el| {
                                el.child(tone_pill(
                                    doc.doc_type.clone(),
                                    palette.bg,
                                    palette.border,
                                    palette.fg_muted,
                                ))
                            })
                            .child(
                                tone_pill(
                                    format!("r{}", doc.current_revision),
                                    palette.info_bg,
                                    palette.info_border,
                                    palette.info,
                                )
                                .font_family(MONO_FONT),
                            )
                            .child(
                                div()
                                    .font_family(MONO_FONT)
                                    .text_xs()
                                    .text_color(palette.fg_subtle)
                                    .child(relative_time_label(doc.updated_at, now)),
                            ),
                    )
            }))
            .into_any_element()
    };

    render_section_card("Documents", Some(docs.len()), None, palette, body)
}

fn render_notes_card(
    notes: &[NoteItem],
    now: i64,
    palette: GruvboxPalette,
    on_navigate: NavigateHandler,
) -> AnyElement {
    let body = if notes.is_empty() {
        render_empty_section("No memory notes stored for this project yet.", palette)
    } else {
        v_flex()
            .gap(px(6.))
            .children(notes.iter().enumerate().map(|(idx, note)| {
                let note_id = note.id.clone();
                let label = if note.name.trim().is_empty() {
                    note.id.clone()
                } else {
                    note.name.clone()
                };
                let nav = Rc::clone(&on_navigate);
                h_flex()
                    .id(SharedString::from(format!("proj-note-{idx}")))
                    .items_center()
                    .justify_between()
                    .gap(px(10.))
                    .px(px(10.))
                    .py(px(8.))
                    .rounded(px(6.))
                    .bg(palette.surface_2)
                    .border_1()
                    .border_color(palette.border_subtle)
                    .cursor_pointer()
                    .hover(|s| s.border_color(palette.border_strong))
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
                                    .font_family(MONO_FONT)
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .text_color(palette.accent)
                                    .child(label),
                            )
                            .when(!note.description.trim().is_empty(), |el| {
                                el.child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_xs()
                                        .text_color(palette.fg_muted)
                                        .truncate()
                                        .child(note.description.clone()),
                                )
                            }),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(6.))
                            .when(!note.note_type.trim().is_empty(), |el| {
                                el.child(tone_pill(
                                    note.note_type.clone(),
                                    palette.bg,
                                    palette.border,
                                    palette.fg_muted,
                                ))
                            })
                            .child(
                                div()
                                    .font_family(MONO_FONT)
                                    .text_xs()
                                    .text_color(palette.fg_subtle)
                                    .child(relative_time_label(note.updated_at, now)),
                            ),
                    )
            }))
            .into_any_element()
    };

    render_section_card("Notes", Some(notes.len()), None, palette, body)
}

fn render_benchmarks_card(
    benchmarks: &[BenchmarkItem],
    now: i64,
    palette: GruvboxPalette,
    on_navigate: NavigateHandler,
) -> AnyElement {
    let rows = v_flex()
        .gap(px(6.))
        .children(benchmarks.iter().enumerate().map(|(idx, bench)| {
            let short_sha = format_short_sha(&bench.git_commit);
            let doc_id = bench.document_id.clone().filter(|id| !id.trim().is_empty());
            let nav = Rc::clone(&on_navigate);
            h_flex()
                .items_center()
                .justify_between()
                .flex_wrap()
                .gap(px(8.))
                .px(px(10.))
                .py(px(7.))
                .rounded(px(6.))
                .bg(palette.surface_2)
                .border_1()
                .border_color(palette.border_subtle)
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .flex_wrap()
                        .gap(px(8.))
                        .child(
                            div()
                                .font_family(MONO_FONT)
                                .text_xs()
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .text_color(palette.fg)
                                .child(format!("{} / {}", bench.suite, bench.metric)),
                        )
                        .child({
                            let style = benchmark_status_style(bench.status, palette);
                            status_pill(style.label, style)
                        })
                        .when(!short_sha.is_empty(), |el| {
                            el.child(
                                div()
                                    .font_family(MONO_FONT)
                                    .text_xs()
                                    .text_color(palette.fg_subtle)
                                    .child(short_sha),
                            )
                        }),
                )
                .child(
                    h_flex()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            div()
                                .font_family(MONO_FONT)
                                .text_xs()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(palette.fg)
                                .child(format_benchmark_value(bench.value, &bench.unit)),
                        )
                        .child(
                            div()
                                .font_family(MONO_FONT)
                                .text_xs()
                                .text_color(palette.fg_muted)
                                .child(format_benchmark_delta(bench.delta_pct)),
                        )
                        .when_some(doc_id, |el, doc_id| {
                            el.child(
                                Button::new(SharedString::from(format!("proj-bench-doc-{idx}")))
                                    .link()
                                    .xsmall()
                                    .label("Report")
                                    .on_click(move |_, window, cx| {
                                        nav(AppRoute::Document { id: doc_id.clone() }, window, cx);
                                    }),
                            )
                        })
                        .child(
                            div()
                                .font_family(MONO_FONT)
                                .text_xs()
                                .text_color(palette.fg_subtle)
                                .child(relative_time_label(bench.recorded_at, now)),
                        ),
                )
        }))
        .into_any_element();

    render_section_card(
        "Recent Benchmarks",
        Some(benchmarks.len()),
        None,
        palette,
        rows,
    )
}

fn render_repos_card(repos: &[GitHubRepoItem], palette: GruvboxPalette) -> AnyElement {
    let chips = h_flex()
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
            tone_pill(
                format!("{}{}", repo.full_name, suffix),
                palette.surface_2,
                palette.border,
                palette.fg,
            )
            .font_family(MONO_FONT)
        }))
        .into_any_element();
    render_section_card(
        "GitHub Repositories",
        Some(repos.len()),
        None,
        palette,
        chips,
    )
}

fn render_github_items_card(
    items: &[GitHubItemRecord],
    now: i64,
    palette: GruvboxPalette,
) -> AnyElement {
    let rows = v_flex()
        .gap(px(6.))
        .children(items.iter().enumerate().map(|(idx, item)| {
            let safe_url = valid_http_url(&item.url);
            h_flex()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .px(px(10.))
                .py(px(7.))
                .rounded(px(6.))
                .bg(palette.surface_2)
                .border_1()
                .border_color(palette.border_subtle)
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            div()
                                .font_family(MONO_FONT)
                                .text_xs()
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
                                .text_xs()
                                .text_color(palette.fg)
                                .truncate()
                                .child(item.title.clone())
                                .into_any_element(),
                        }),
                )
                .child(
                    h_flex()
                        .items_center()
                        .gap(px(6.))
                        .when(!item.kind.trim().is_empty(), |el| {
                            el.child(tone_pill(
                                item.kind.clone(),
                                palette.bg,
                                palette.border,
                                palette.fg_muted,
                            ))
                        })
                        .when(!item.state.trim().is_empty(), |el| {
                            el.child(tone_pill(
                                item.state.clone(),
                                palette.info_bg,
                                palette.info_border,
                                palette.info,
                            ))
                        })
                        .child(
                            div()
                                .font_family(MONO_FONT)
                                .text_xs()
                                .text_color(palette.fg_subtle)
                                .child(relative_time_label(item.github_updated_at, now)),
                        ),
                )
        }))
        .into_any_element();

    render_section_card(
        "GitHub Issues & PRs",
        Some(items.len()),
        None,
        palette,
        rows,
    )
}

fn render_reviews_card(
    reviews: &[ReviewSummary],
    now: i64,
    palette: GruvboxPalette,
    on_navigate: NavigateHandler,
) -> AnyElement {
    let rows = v_flex()
        .gap(px(6.))
        .children(reviews.iter().enumerate().map(|(idx, summary)| {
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
                .items_center()
                .justify_between()
                .gap(px(8.))
                .px(px(10.))
                .py(px(7.))
                .rounded(px(6.))
                .bg(palette.surface_2)
                .border_1()
                .border_color(palette.border_subtle)
                .cursor_pointer()
                .hover(|s| s.border_color(palette.border_strong))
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
                                .text_xs()
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .text_color(palette.accent)
                                .truncate()
                                .child(title),
                        )
                        .when(!summary.review.branch.trim().is_empty(), |el| {
                            el.child(
                                div()
                                    .font_family(MONO_FONT)
                                    .text_xs()
                                    .text_color(palette.fg_subtle)
                                    .child(summary.review.branch.clone()),
                            )
                        }),
                )
                .child(
                    h_flex()
                        .items_center()
                        .gap(px(6.))
                        .child(status_pill(style.label, style))
                        .child(
                            div()
                                .font_family(MONO_FONT)
                                .text_xs()
                                .text_color(palette.fg_subtle)
                                .child(relative_time_label(summary.review.updated_at, now)),
                        ),
                )
        }))
        .into_any_element();

    render_section_card("Code Reviews", Some(reviews.len()), None, palette, rows)
}

fn render_tutorials_card(
    tutorials: &[TutorialSummaryItem],
    now: i64,
    palette: GruvboxPalette,
    on_navigate: NavigateHandler,
) -> AnyElement {
    let rows = v_flex()
        .gap(px(6.))
        .children(tutorials.iter().enumerate().map(|(idx, item)| {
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
                .items_center()
                .justify_between()
                .gap(px(8.))
                .px(px(10.))
                .py(px(7.))
                .rounded(px(6.))
                .bg(palette.surface_2)
                .border_1()
                .border_color(palette.border_subtle)
                .cursor_pointer()
                .hover(|s| s.border_color(palette.border_strong))
                .on_click(move |_, window, cx| {
                    nav(AppRoute::TutorialDetail { id: tut_id.clone() }, window, cx);
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_xs()
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(palette.accent)
                        .truncate()
                        .child(title),
                )
                .child(
                    h_flex()
                        .items_center()
                        .gap(px(6.))
                        .child(status_pill(style.label, style))
                        .child(
                            div()
                                .font_family(MONO_FONT)
                                .text_xs()
                                .text_color(palette.fg_muted)
                                .child(format!(
                                    "{}/{} steps",
                                    item.completed_step_count, item.step_count
                                )),
                        )
                        .child(
                            div()
                                .font_family(MONO_FONT)
                                .text_xs()
                                .text_color(palette.fg_subtle)
                                .child(relative_time_label(item.tutorial.updated_at, now)),
                        ),
                )
        }))
        .into_any_element();

    render_section_card("Tutorials", Some(tutorials.len()), None, palette, rows)
}

fn render_resources_card(resources: &[ResourceItem], palette: GruvboxPalette) -> AnyElement {
    let rows = v_flex()
        .gap(px(6.))
        .children(resources.iter().enumerate().map(|(idx, res)| {
            let safe_url = valid_http_url(&res.url);
            v_flex()
                .gap(px(3.))
                .px(px(10.))
                .py(px(7.))
                .rounded(px(6.))
                .bg(palette.surface_2)
                .border_1()
                .border_color(palette.border_subtle)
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
                        .text_xs()
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(palette.fg)
                        .child(res.title.clone())
                        .into_any_element(),
                })
                .when(!res.when_to_read.trim().is_empty(), |el| {
                    el.child(
                        div()
                            .text_xs()
                            .text_color(palette.fg_muted)
                            .child(res.when_to_read.clone()),
                    )
                })
        }))
        .into_any_element();

    render_section_card(
        "Curated Resources",
        Some(resources.len()),
        None,
        palette,
        rows,
    )
}

fn render_jobs_card(
    jobs: &[EnrichmentJobItem],
    now: i64,
    palette: GruvboxPalette,
    on_navigate: NavigateHandler,
    on_open_queue: crate::ui::rail::ToggleHandler,
) -> AnyElement {
    let rows = v_flex()
        .gap(px(6.))
        .children(jobs.iter().enumerate().map(|(idx, job)| {
            let style = job_status_style(job.status, palette);
            let target_kind = KnowledgeRecordKind::from_proto_str(&job.target_kind);
            let target_route = route_for_record_link(&target_kind, &job.target_id);
            let target_label = format!("{}:{}", job.target_kind, job.target_id);
            let nav = Rc::clone(&on_navigate);
            h_flex()
                .items_center()
                .justify_between()
                .flex_wrap()
                .gap(px(8.))
                .px(px(10.))
                .py(px(7.))
                .rounded(px(6.))
                .bg(palette.surface_2)
                .border_1()
                .border_color(palette.border_subtle)
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .flex_wrap()
                        .gap(px(8.))
                        .child(
                            div()
                                .font_family(MONO_FONT)
                                .text_xs()
                                .text_color(palette.fg_subtle)
                                .child(format!("#{}", job.id)),
                        )
                        .child(tone_pill(
                            job.job_type.clone(),
                            palette.bg,
                            palette.border,
                            palette.fg,
                        ))
                        .child(match target_route {
                            Some(route) => {
                                Button::new(SharedString::from(format!("proj-job-{idx}")))
                                    .link()
                                    .xsmall()
                                    .label(target_label)
                                    .on_click(move |_, window, cx| {
                                        nav(route.clone(), window, cx);
                                    })
                                    .into_any_element()
                            }
                            None => div()
                                .font_family(MONO_FONT)
                                .text_xs()
                                .text_color(palette.fg_muted)
                                .child(target_label)
                                .into_any_element(),
                        }),
                )
                .child(
                    h_flex()
                        .items_center()
                        .gap(px(6.))
                        .child(status_pill(style.label, style))
                        .child(
                            div()
                                .font_family(MONO_FONT)
                                .text_xs()
                                .text_color(palette.fg_subtle)
                                .child(relative_time_label(job.updated_at, now)),
                        ),
                )
        }))
        .into_any_element();

    let right_slot = Button::new("proj-open-jobs")
        .link()
        .xsmall()
        .label("View queue")
        .on_click(move |_, window, cx| on_open_queue(window, cx))
        .into_any_element();

    render_section_card(
        "Recent Enrichment Jobs",
        Some(jobs.len()),
        Some(right_slot),
        palette,
        rows,
    )
}
