use std::collections::{BTreeSet, HashSet};

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _,
    IntoElement, ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, Task, Window, div, px,
};
use gpui_component::button::Button;
use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};
use gpui_kit_assets::IconName;

use crate::api::{
    EnrichmentJobItem, GrpcClient, JobStatusCounts, JobsStreamSnapshot, ListJobsFilter,
    StreamEvent, WatchJobsFilter, relative_time_label,
};
use crate::assets::{ICON_MICRO, lucide_icon};
use crate::pb;
use crate::state::{
    AppRoute, WorkspaceJobsState, WorkspaceState, WorkspaceStore, WorkspaceStoreGlobal,
};
use crate::theme::{MONO_FONT, ThemePalette, ToneStyle};
use crate::ui::kit::{
    ActionButtonSpec, ActionSize, ActionVariant, Metrics, SegmentOption, action_button,
    empty_state, error_panel, grouped_card, neutral_badge, pane_header, segmented_control,
    status_dot, surface_card, tone_badge,
};
use crate::ui::review::badges::now_unix_secs;

use super::{job_status_style, route_for_record_link};

const JOBS_WATCH_LIMIT: i32 = 100;
const JOBS_RECONCILE_INTERVAL_SECS: i32 = 30;
const COL_ID_W: f32 = 60.0;
const COL_TYPE_W: f32 = 136.0;
const COL_PROJECT_W: f32 = 112.0;
const COL_STATUS_W: f32 = 76.0;
const STATUS_BADGE_W: f32 = 70.0;
const COL_TRIES_W: f32 = 48.0;
const COL_TIME_W: f32 = 58.0;
const ROW_GAP: f32 = 8.0;

/// Events emitted from `JobsView` to `AppShell`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobsViewEvent {
    Navigate(AppRoute),
}

impl EventEmitter<JobsViewEvent> for JobsView {}

/// Status filter tabs displayed by `JobsView`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum JobStatusFilter {
    #[default]
    All,
    Pending,
    Running,
    Done,
    Failed,
}

impl JobStatusFilter {
    pub const ALL: [Self; 5] = [
        Self::All,
        Self::Pending,
        Self::Running,
        Self::Done,
        Self::Failed,
    ];

    /// Short display label for filter tabs.
    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Pending => "Pending",
            Self::Running => "Running",
            Self::Done => "Done",
            Self::Failed => "Failed",
        }
    }

    /// Maps UI selection to protobuf `JobStatus`.
    pub fn to_proto(self) -> pb::JobStatus {
        match self {
            Self::All => pb::JobStatus::Unspecified,
            Self::Pending => pb::JobStatus::Pending,
            Self::Running => pb::JobStatus::Running,
            Self::Done => pb::JobStatus::Done,
            Self::Failed => pb::JobStatus::Failed,
        }
    }

    pub fn index(self) -> usize {
        Self::ALL.iter().position(|opt| *opt == self).unwrap_or(0)
    }

    pub fn from_index(idx: usize) -> Self {
        Self::ALL.get(idx).copied().unwrap_or_default()
    }
}

/// Live stream state indicator rendered in the `JobsView` header.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum JobsStreamHealth {
    #[default]
    Disconnected,
    Idle,
    Connecting,
    Live,
    Paused,
    Reconnecting(String),
    Failed(String),
}

fn project_workspace_jobs(
    ws: &WorkspaceJobsState,
    project: &str,
    status: JobStatusFilter,
) -> JobsStreamSnapshot {
    let target_status = status.to_proto();
    let jobs: Vec<EnrichmentJobItem> = ws
        .jobs
        .iter()
        .filter(|j| project.is_empty() || j.project == project)
        .filter(|j| target_status == pb::JobStatus::Unspecified || j.status == target_status)
        .map(|j| EnrichmentJobItem {
            id: j.id,
            job_type: j.job_type.clone(),
            target_kind: j.target_kind.clone(),
            target_id: j.target_id.clone(),
            project: j.project.clone(),
            status: j.status,
            attempts: j.attempts,
            last_error: j.last_error.clone(),
            lease_owner: j.lease_owner.clone(),
            lease_expires_at: None,
            created_at: j.created_at,
            run_after: None,
            updated_at: j.updated_at,
        })
        .collect();
    let counts = if project.is_empty() {
        JobStatusCounts {
            pending: ws.pending,
            running: ws.running,
            done: ws.done,
            failed: ws.failed,
        }
    } else {
        let mut counts = JobStatusCounts::default();
        for job in ws.jobs.iter().filter(|j| j.project == project) {
            match job.status {
                pb::JobStatus::Pending => counts.pending += 1,
                pb::JobStatus::Running => counts.running += 1,
                pb::JobStatus::Done => counts.done += 1,
                pb::JobStatus::Failed => counts.failed += 1,
                pb::JobStatus::Unspecified => {}
            }
        }
        counts
    };
    JobsStreamSnapshot {
        jobs,
        counts,
        sampled_at: ws.sampled_at,
    }
}

/// Live background enrichment queue monitor driven by `OpsService.WatchJobs`.
pub struct JobsView {
    project_filter: String,
    status_filter: JobStatusFilter,
    paused: bool,
    is_active: bool,
    connected: bool,
    has_stream_frame: bool,
    pub(crate) snapshot: JobsStreamSnapshot,
    known_projects: BTreeSet<String>,
    pub(crate) expanded_errors: HashSet<i64>,
    pub(crate) stream_health: JobsStreamHealth,
    pub(crate) list_error: Option<String>,
    stream_generation: u64,
    list_generation: u64,
    watch_task: Option<Task<()>>,
    list_task: Option<Task<()>>,
    workspace_store: Option<Entity<WorkspaceStore>>,
    _subscriptions: Vec<Subscription>,
}

impl JobsView {
    /// Initializes the jobs view, observing `WorkspaceStore` for project facets and fast startup preview.
    pub fn new(connected: bool, cx: &mut Context<Self>) -> Self {
        let workspace_store = cx.try_global::<WorkspaceStoreGlobal>().map(|g| g.0.clone());
        let mut subscriptions = Vec::new();
        let mut known_projects = BTreeSet::new();
        if let Some(ws) = &workspace_store {
            let state = &ws.read(cx).state;
            ingest_projects_from_workspace(state, &mut known_projects);
            subscriptions.push(cx.observe(ws, |this, ws, cx| {
                this.on_workspace_changed(&ws, cx);
            }));
        }
        Self {
            project_filter: String::new(),
            status_filter: JobStatusFilter::All,
            paused: false,
            is_active: false,
            connected,
            has_stream_frame: false,
            snapshot: JobsStreamSnapshot::default(),
            known_projects,
            expanded_errors: HashSet::new(),
            stream_health: if connected {
                JobsStreamHealth::Idle
            } else {
                JobsStreamHealth::Disconnected
            },
            list_error: None,
            stream_generation: 0,
            list_generation: 0,
            watch_task: None,
            list_task: None,
            workspace_store,
            _subscriptions: subscriptions,
        }
    }

    /// Returns whether live `WatchJobs` updates are currently paused.
    pub fn is_paused(&self) -> bool {
        self.paused
    }

    /// Returns the active jobs snapshot currently displayed.
    pub fn jobs(&self) -> &[EnrichmentJobItem] {
        &self.snapshot.jobs
    }

    /// Sets route activation so the dedicated `OpsService.WatchJobs` stream runs only while viewing `/jobs`.
    pub fn set_active(&mut self, active: bool, cx: &mut Context<Self>) {
        if self.is_active == active {
            return;
        }
        self.is_active = active;
        self.sync_stream(cx);
    }

    /// Pre-filters jobs for a specific project slug and restarts the live stream.
    pub fn set_project_filter(&mut self, project: String, cx: &mut Context<Self>) {
        let trimmed = project.trim().to_string();
        if !trimmed.is_empty() {
            self.known_projects.insert(trimmed.clone());
        }
        if self.project_filter == trimmed {
            return;
        }
        self.project_filter = trimmed;
        if self.paused {
            self.load_once_while_paused(cx);
        } else {
            self.has_stream_frame = false;
            self.sync_stream(cx);
        }
        cx.notify();
    }

    /// Switches status tab filter and restarts the live stream (or runs one-shot query if paused).
    pub fn set_status_filter(&mut self, status: JobStatusFilter, cx: &mut Context<Self>) {
        if self.status_filter == status {
            return;
        }
        self.status_filter = status;
        if self.paused {
            self.load_once_while_paused(cx);
        } else {
            self.has_stream_frame = false;
            self.sync_stream(cx);
        }
        cx.notify();
    }

    /// Toggles live `WatchJobs` stream pause/resume without discarding the frozen table.
    pub fn toggle_pause(&mut self, cx: &mut Context<Self>) {
        self.paused = !self.paused;
        self.list_error = None;
        if self.paused && !self.has_stream_frame {
            self.snapshot = self
                .workspace_store
                .as_ref()
                .map(|ws| {
                    project_workspace_jobs(
                        &ws.read(cx).state.jobs,
                        &self.project_filter,
                        self.status_filter,
                    )
                })
                .unwrap_or_default();
            self.has_stream_frame = true;
        }
        self.sync_stream(cx);
        cx.notify();
    }

    /// Resets stream and optionally clears filters when switching server endpoints.
    pub fn reset_for_connection(
        &mut self,
        connected: bool,
        clear_filters: bool,
        cx: &mut Context<Self>,
    ) {
        self.stream_generation = self.stream_generation.wrapping_add(1);
        self.list_generation = self.list_generation.wrapping_add(1);
        self.watch_task = None;
        self.list_task = None;
        self.connected = connected;
        self.has_stream_frame = false;
        self.snapshot = JobsStreamSnapshot::default();
        self.expanded_errors.clear();
        self.list_error = None;
        if clear_filters {
            self.project_filter.clear();
            self.known_projects.clear();
        }
        self.sync_stream(cx);
    }

    /// Stops active streams when gRPC disconnects or fails authentication.
    pub fn disconnect_for_connection(&mut self, cx: &mut Context<Self>) {
        self.stream_generation = self.stream_generation.wrapping_add(1);
        self.list_generation = self.list_generation.wrapping_add(1);
        self.watch_task = None;
        self.list_task = None;
        self.connected = false;
        self.list_error = None;
        self.stream_health = JobsStreamHealth::Disconnected;
        cx.notify();
    }

    /// Restarts live watching after connection recovery when `JobsView` is active.
    pub fn reload_if_needed_on_recovery(&mut self, cx: &mut Context<Self>) {
        self.connected = true;
        self.sync_stream(cx);
    }

    fn on_workspace_changed(&mut self, ws: &Entity<WorkspaceStore>, cx: &mut Context<Self>) {
        let state = &ws.read(cx).state;
        let changed = ingest_projects_from_workspace(state, &mut self.known_projects);
        if changed || !self.has_stream_frame {
            cx.notify();
        }
    }

    fn sync_stream(&mut self, cx: &mut Context<Self>) {
        self.stream_generation = self.stream_generation.wrapping_add(1);
        self.list_generation = self.list_generation.wrapping_add(1);
        let stream_gen = self.stream_generation;
        self.watch_task = None;
        self.list_task = None;

        if !self.connected {
            self.stream_health = JobsStreamHealth::Disconnected;
            cx.notify();
            return;
        }
        if self.paused {
            self.stream_health = JobsStreamHealth::Paused;
            cx.notify();
            return;
        }
        if !self.is_active {
            self.stream_health = JobsStreamHealth::Idle;
            cx.notify();
            return;
        }

        self.stream_health = JobsStreamHealth::Connecting;
        let filter = WatchJobsFilter {
            project: self.project_filter.clone(),
            status: self.status_filter.to_proto(),
            limit: JOBS_WATCH_LIMIT,
            poll_interval_seconds: JOBS_RECONCILE_INTERVAL_SECS,
        };
        let sub = cx.read_global::<GrpcClient, _>(|client, _| client.watch_jobs_filtered(filter));
        self.watch_task = Some(cx.spawn(async move |view, cx| {
            let rx = sub.receiver.clone();
            while let Ok(event) = rx.recv().await {
                let keep_going = view.update(cx, |this, cx| {
                    if this.stream_generation != stream_gen || !this.connected || this.paused {
                        return false;
                    }
                    match event {
                        StreamEvent::Connected => {
                            this.stream_health = JobsStreamHealth::Live;
                        }
                        StreamEvent::Item(snap) => {
                            this.stream_health = JobsStreamHealth::Live;
                            this.list_error = None;
                            for job in &snap.jobs {
                                let proj = job.project.trim();
                                if !proj.is_empty() {
                                    this.known_projects.insert(proj.to_string());
                                }
                            }
                            this.snapshot = snap;
                            this.has_stream_frame = true;
                        }
                        StreamEvent::Reconnecting { attempt, error } => {
                            this.stream_health = JobsStreamHealth::Reconnecting(format!(
                                "attempt #{attempt}: {error}"
                            ));
                        }
                        StreamEvent::Failed(err) => {
                            this.stream_health = JobsStreamHealth::Failed(err.to_string());
                            this.watch_task = None;
                            cx.notify();
                            return false;
                        }
                    }
                    cx.notify();
                    true
                });
                if !matches!(keep_going, Ok(true)) {
                    break;
                }
            }
            drop(sub);
        }));
        cx.notify();
    }

    fn load_once_while_paused(&mut self, cx: &mut Context<Self>) {
        if !self.connected {
            return;
        }
        self.list_generation = self.list_generation.wrapping_add(1);
        let list_gen = self.list_generation;
        let filter = ListJobsFilter {
            project: self.project_filter.clone(),
            status: self.status_filter.to_proto(),
            limit: JOBS_WATCH_LIMIT,
        };
        let call = cx.read_global::<GrpcClient, _>(|client, _| client.list_jobs(filter));
        self.list_task = Some(cx.spawn(async move |view, cx| {
            let outcome = call.recv().await;
            let _ = view.update(cx, |this, cx| {
                if this.list_generation != list_gen || !this.connected || !this.paused {
                    return;
                }
                this.list_task = None;
                match outcome {
                    Ok(page) => {
                        for job in &page.jobs {
                            let proj = job.project.trim();
                            if !proj.is_empty() {
                                this.known_projects.insert(proj.to_string());
                            }
                        }
                        this.snapshot = JobsStreamSnapshot {
                            jobs: page.jobs,
                            counts: page.counts,
                            sampled_at: this.snapshot.sampled_at,
                        };
                        this.has_stream_frame = true;
                        this.list_error = None;
                    }
                    Err(err) => {
                        this.list_error = Some(err.to_string());
                    }
                }
                cx.notify();
            });
        }));
    }

    pub(crate) fn toggle_error_expanded(&mut self, job_id: i64, cx: &mut Context<Self>) {
        if !self.expanded_errors.remove(&job_id) {
            self.expanded_errors.insert(job_id);
        }
        cx.notify();
    }
}

fn ingest_projects_from_workspace(state: &WorkspaceState, target: &mut BTreeSet<String>) -> bool {
    let mut changed = false;
    for proj in &state.projects {
        let slug = proj.project.trim();
        if !slug.is_empty() && target.insert(slug.to_string()) {
            changed = true;
        }
    }
    for job in &state.jobs.jobs {
        let slug = job.project.trim();
        if !slug.is_empty() && target.insert(slug.to_string()) {
            changed = true;
        }
    }
    changed
}

impl gpui::Render for JobsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = ThemePalette::for_mode(cx.theme().mode);
        let now = now_unix_secs();
        let active_snapshot = if self.has_stream_frame {
            self.snapshot.clone()
        } else if let Some(ws) = &self.workspace_store {
            project_workspace_jobs(
                &ws.read(cx).state.jobs,
                &self.project_filter,
                self.status_filter,
            )
        } else {
            self.snapshot.clone()
        };

        struct StreamChip {
            dot: gpui::Hsla,
            label: &'static str,
        }
        let chip = match &self.stream_health {
            JobsStreamHealth::Live => StreamChip {
                dot: palette.ok,
                label: "Live stream",
            },
            JobsStreamHealth::Paused => StreamChip {
                dot: palette.warn,
                label: "Paused",
            },
            JobsStreamHealth::Idle => StreamChip {
                dot: palette.fg_subtle,
                label: "Idle",
            },
            JobsStreamHealth::Connecting => StreamChip {
                dot: palette.info,
                label: "Connecting",
            },
            JobsStreamHealth::Reconnecting(_) => StreamChip {
                dot: palette.warn,
                label: "Reconnecting",
            },
            JobsStreamHealth::Failed(_) => StreamChip {
                dot: palette.danger,
                label: "Stream error",
            },
            JobsStreamHealth::Disconnected => StreamChip {
                dot: palette.fg_subtle,
                label: "Offline",
            },
        };
        let status_badge = h_flex()
            .h(px(Metrics::ROW_BTN_H))
            .flex_shrink_0()
            .items_center()
            .gap(px(6.))
            .px(px(8.))
            .rounded(px(Metrics::RADIUS_SM))
            .bg(palette.surface_2)
            .border_1()
            .border_color(palette.border_subtle)
            .child(status_dot(chip.dot))
            .child(
                div()
                    .text_size(px(Metrics::TYPE_META))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(palette.fg_muted)
                    .whitespace_nowrap()
                    .child(chip.label),
            );

        let entity = cx.entity();
        let projects: Vec<String> = self.known_projects.iter().cloned().collect();
        let current_project = self.project_filter.clone();
        let project_label = if current_project.is_empty() {
            "All projects".to_string()
        } else {
            format!("Project: {current_project}")
        };
        let project_menu = Button::new("jobs-project-filter")
            .outline()
            .small()
            .label(project_label)
            .dropdown_menu(move |mut menu, _, _| {
                let all_entity = entity.clone();
                menu = menu.item(
                    PopupMenuItem::new("All projects")
                        .checked(current_project.is_empty())
                        .on_click(move |_, _, cx| {
                            all_entity.update(cx, |this, cx| {
                                this.set_project_filter(String::new(), cx);
                            });
                        }),
                );
                for proj in &projects {
                    let target_proj = proj.clone();
                    let row_entity = entity.clone();
                    menu = menu.item(
                        PopupMenuItem::new(proj.clone())
                            .checked(current_project == *proj)
                            .on_click(move |_, _, cx| {
                                row_entity.update(cx, |this, cx| {
                                    this.set_project_filter(target_proj.clone(), cx);
                                });
                            }),
                    );
                }
                menu
            });

        let counts = &active_snapshot.counts;
        let segment_options = JobStatusFilter::ALL
            .into_iter()
            .map(|opt| {
                let option = SegmentOption::new(opt.label());
                match opt {
                    JobStatusFilter::All => option,
                    JobStatusFilter::Pending => option.with_count(counts.pending.max(0) as usize),
                    JobStatusFilter::Running => option.with_count(counts.running.max(0) as usize),
                    JobStatusFilter::Done => option.with_count(counts.done.max(0) as usize),
                    JobStatusFilter::Failed => option.with_count(counts.failed.max(0) as usize),
                }
            })
            .collect();
        let view_tabs = cx.entity();
        let status_tabs = segmented_control(
            "jobs-status-tabs",
            segment_options,
            self.status_filter.index(),
            palette,
            move |idx, _window, cx| {
                view_tabs.update(cx, |this, cx| {
                    this.set_status_filter(JobStatusFilter::from_index(idx), cx);
                });
            },
        );

        let view_pause = cx.entity();
        let subtitle = active_snapshot.sampled_at.map(|ts| {
            SharedString::from(format!("Updated {}", relative_time_label(Some(ts), now)))
        });
        let right_actions = h_flex()
            .min_w_0()
            .items_center()
            .flex_wrap()
            .gap(px(8.))
            .child(status_badge)
            .child(project_menu)
            .child(action_button(
                ActionButtonSpec {
                    id: "jobs-pause-toggle".into(),
                    label: Some(
                        if self.paused {
                            "Resume stream"
                        } else {
                            "Pause stream"
                        }
                        .into(),
                    ),
                    icon: Some(if self.paused {
                        IconName::Play
                    } else {
                        IconName::Pause
                    }),
                    variant: ActionVariant::Secondary,
                    size: ActionSize::Standard,
                    disabled: false,
                    tooltip: None,
                    palette,
                },
                move |_window, cx| {
                    view_pause.update(cx, |this, cx| this.toggle_pause(cx));
                },
            ))
            .into_any_element();

        let header = div()
            .w_full()
            .min_w_0()
            .px(px(Metrics::PAGE_EDGE))
            .py(px(8.))
            .bg(palette.surface)
            .border_b_1()
            .border_color(palette.border)
            .child(pane_header(
                "Background jobs",
                subtitle,
                Some(status_tabs),
                Some(right_actions),
                palette,
            ));

        let mut body = v_flex().w_full().min_w_0().gap(px(12.));

        if let JobsStreamHealth::Failed(err) = &self.stream_health {
            body = body.child(error_panel("jobs-stream-error", err.clone(), palette, None));
        } else if let Some(err) = &self.list_error {
            body = body.child(error_panel("jobs-list-error", err.clone(), palette, None));
        } else if let JobsStreamHealth::Reconnecting(msg) = &self.stream_health {
            body = body.child(
                div()
                    .w_full()
                    .min_w_0()
                    .px(px(12.))
                    .py(px(10.))
                    .rounded(px(Metrics::RADIUS_MD))
                    .bg(palette.warn_bg)
                    .border_1()
                    .border_color(palette.warn_border)
                    .text_size(px(Metrics::TYPE_DESC))
                    .text_color(palette.warn)
                    .child(format!("Reconnecting WatchJobs stream ({msg})")),
            );
        }

        if !self.connected {
            body = body.child(surface_card(palette).child(empty_state(
                IconName::Unplug,
                "Connection required",
                "Connect to Krakozhia in Settings to stream enrichment jobs.",
                None,
                palette,
            )));
        } else if active_snapshot.jobs.is_empty() {
            body = body.child(surface_card(palette).child(empty_state(
                IconName::Activity,
                "No matching jobs",
                "No enrichment jobs match the active filters.",
                None,
                palette,
            )));
        } else {
            let mut rows = Vec::with_capacity(active_snapshot.jobs.len() + 1);
            rows.push(render_jobs_header_row(palette));
            for (idx, job) in active_snapshot.jobs.iter().enumerate() {
                rows.push(self.render_job_row(idx, job, now, palette, cx));
            }
            body = body.child(grouped_card(rows, palette));
        }

        v_flex()
            .id("jobs-view")
            .size_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .child(header)
            .child(
                div()
                    .id("jobs-view-scroll")
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p(px(Metrics::PAGE_EDGE))
                    .child(body),
            )
    }
}

fn render_jobs_header_row(palette: ThemePalette) -> AnyElement {
    let header_cell = |label: &'static str, width: f32, right_align: bool, center: bool| {
        div()
            .w(px(width))
            .flex_shrink_0()
            .when(right_align, |d| d.text_right())
            .when(center, |d| d.flex().justify_center())
            .text_size(px(Metrics::TYPE_META))
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .text_color(palette.fg_subtle)
            .child(label)
    };
    h_flex()
        .w_full()
        .min_w_0()
        .items_center()
        .gap(px(ROW_GAP))
        .px(px(14.))
        .py(px(8.))
        .bg(palette.surface_2)
        .child(header_cell("ID", COL_ID_W, false, false))
        .child(header_cell("TYPE", COL_TYPE_W, false, false))
        .child(
            div()
                .flex_1()
                .min_w(px(100.))
                .text_size(px(Metrics::TYPE_META))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(palette.fg_subtle)
                .child("TARGET"),
        )
        .child(header_cell("PROJECT", COL_PROJECT_W, false, false))
        .child(header_cell("STATUS", COL_STATUS_W, false, true))
        .child(header_cell("TRIES", COL_TRIES_W, true, false))
        .child(header_cell("UPDATED", COL_TIME_W, true, false))
        .into_any_element()
}

impl JobsView {
    fn render_job_row(
        &self,
        idx: usize,
        job: &EnrichmentJobItem,
        now: i64,
        palette: ThemePalette,
        cx: &Context<Self>,
    ) -> AnyElement {
        let st_style = job_status_style(job.status, palette);
        let kind = crate::api::KnowledgeRecordKind::from_proto_str(&job.target_kind);
        let target_route = route_for_record_link(&kind, &job.target_id);
        let target_label = if job.target_kind.is_empty() {
            job.target_id.clone()
        } else {
            format!("{}:{}", job.target_kind, job.target_id)
        };
        let error_expanded = self.expanded_errors.contains(&job.id);
        let job_id = job.id;
        let view_proj = cx.entity();

        let target_el = match target_route {
            Some(route) => div()
                .id(SharedString::from(format!("job-target-{idx}")))
                .min_w_0()
                .truncate()
                .cursor_pointer()
                .font_family(MONO_FONT)
                .text_size(px(Metrics::TYPE_UI))
                .text_color(palette.accent)
                .hover(|s| s.underline())
                .on_click(cx.listener(move |_, _, _, cx| {
                    cx.emit(JobsViewEvent::Navigate(route.clone()));
                }))
                .child(target_label)
                .into_any_element(),
            None => div()
                .min_w_0()
                .truncate()
                .font_family(MONO_FONT)
                .text_size(px(Metrics::TYPE_UI))
                .text_color(palette.fg)
                .child(target_label)
                .into_any_element(),
        };

        let target_col = h_flex()
            .flex_1()
            .min_w(px(100.))
            .overflow_hidden()
            .items_center()
            .gap(px(6.))
            .child(target_el)
            .when(!job.lease_owner.trim().is_empty(), |el| {
                el.child(
                    tone_badge(
                        job.lease_owner.clone(),
                        ToneStyle {
                            bg: palette.info_bg,
                            border: palette.info_border,
                            fg: palette.info,
                        },
                    )
                    .font_family(MONO_FONT),
                )
            });

        let project_col = div()
            .w(px(COL_PROJECT_W))
            .flex_shrink_0()
            .overflow_hidden()
            .flex()
            .items_center()
            .child(if !job.project.trim().is_empty() {
                let proj = job.project.clone();
                action_button(
                    ActionButtonSpec {
                        id: format!("job-proj-{idx}").into(),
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
                            cx.emit(JobsViewEvent::Navigate(AppRoute::Project {
                                name: proj.clone(),
                            }));
                        });
                    },
                )
            } else {
                div()
                    .text_size(px(Metrics::TYPE_DESC))
                    .text_color(palette.fg_subtle)
                    .child("-")
                    .into_any_element()
            });

        v_flex()
            .w_full()
            .min_w_0()
            .px(px(14.))
            .py(px(10.))
            .gap(px(6.))
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .gap(px(ROW_GAP))
                    .child(
                        div()
                            .w(px(COL_ID_W))
                            .flex_shrink_0()
                            .truncate()
                            .font_family(MONO_FONT)
                            .text_size(px(Metrics::TYPE_DESC))
                            .text_color(palette.fg_subtle)
                            .child(format!("#{}", job.id)),
                    )
                    .child(
                        div()
                            .w(px(COL_TYPE_W))
                            .flex_shrink_0()
                            .overflow_hidden()
                            .flex()
                            .items_center()
                            .child(
                                neutral_badge(job.job_type.clone(), palette).font_family(MONO_FONT),
                            ),
                    )
                    .child(target_col)
                    .child(project_col)
                    .child(
                        div()
                            .w(px(COL_STATUS_W))
                            .flex_shrink_0()
                            .flex()
                            .justify_center()
                            .child(
                                tone_badge(st_style.label, st_style.into())
                                    .w(px(STATUS_BADGE_W))
                                    .justify_center(),
                            ),
                    )
                    .child(
                        div()
                            .w(px(COL_TRIES_W))
                            .flex_shrink_0()
                            .text_right()
                            .whitespace_nowrap()
                            .font_family(MONO_FONT)
                            .text_size(px(Metrics::TYPE_DESC))
                            .text_color(palette.fg_muted)
                            .child(format!("{} try", job.attempts)),
                    )
                    .child(
                        div()
                            .w(px(COL_TIME_W))
                            .flex_shrink_0()
                            .text_right()
                            .whitespace_nowrap()
                            .font_family(MONO_FONT)
                            .text_size(px(Metrics::TYPE_DESC))
                            .text_color(palette.fg_subtle)
                            .child(relative_time_label(job.updated_at, now)),
                    ),
            )
            .when(!job.last_error.trim().is_empty(), |el| {
                el.child(
                    h_flex()
                        .id(SharedString::from(format!("job-err-{job_id}")))
                        .w_full()
                        .min_w_0()
                        .items_start()
                        .gap(px(6.))
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.toggle_error_expanded(job_id, cx);
                        }))
                        .child(div().flex_shrink_0().pt(px(2.)).child(lucide_icon(
                            IconName::TriangleAlert,
                            px(ICON_MICRO),
                            palette.danger,
                        )))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .font_family(MONO_FONT)
                                .text_size(px(Metrics::TYPE_DESC))
                                .text_color(palette.danger)
                                .when(!error_expanded, |d| d.truncate())
                                .child(job.last_error.clone()),
                        ),
                )
            })
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::WorkspaceJobItem;

    fn sample_job(id: i64, project: &str, status: pb::JobStatus) -> WorkspaceJobItem {
        WorkspaceJobItem {
            id,
            job_type: "embed_doc".to_string(),
            target_kind: "document".to_string(),
            target_id: format!("doc-{id}"),
            project: project.to_string(),
            status,
            attempts: 1,
            last_error: String::new(),
            lease_owner: String::new(),
            created_at: Some(100),
            updated_at: Some(200),
        }
    }

    #[test]
    fn project_workspace_jobs_preserves_other_status_counts_table() {
        let ws = WorkspaceJobsState {
            pending: 4,
            running: 2,
            done: 10,
            failed: 1,
            sampled_at: Some(300),
            jobs: vec![
                sample_job(1, "alpha", pb::JobStatus::Running),
                sample_job(2, "alpha", pb::JobStatus::Failed),
                sample_job(3, "beta", pb::JobStatus::Pending),
            ],
        };

        struct ProjectJobsCase {
            project: &'static str,
            status: JobStatusFilter,
            want_len: usize,
            want_counts: JobStatusCounts,
        }

        let cases = [
            ProjectJobsCase {
                project: "",
                status: JobStatusFilter::Failed,
                want_len: 1,
                want_counts: JobStatusCounts {
                    pending: 4,
                    running: 2,
                    done: 10,
                    failed: 1,
                },
            },
            ProjectJobsCase {
                project: "alpha",
                status: JobStatusFilter::Failed,
                want_len: 1,
                want_counts: JobStatusCounts {
                    pending: 0,
                    running: 1,
                    done: 0,
                    failed: 1,
                },
            },
            ProjectJobsCase {
                project: "alpha",
                status: JobStatusFilter::All,
                want_len: 2,
                want_counts: JobStatusCounts {
                    pending: 0,
                    running: 1,
                    done: 0,
                    failed: 1,
                },
            },
        ];

        for case in cases {
            let snap = project_workspace_jobs(&ws, case.project, case.status);
            assert_eq!(snap.jobs.len(), case.want_len);
            assert_eq!(snap.counts, case.want_counts);
        }
    }
}
