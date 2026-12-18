use std::path::PathBuf;
use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, AppContext as _, Context, Entity, FocusHandle, Focusable, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _,
    Subscription, Task, Window, div, px,
};
use gpui_component::WindowExt as _;
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::notification::{Notification, NotificationType};
use gpui_component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};

use crate::api::{
    ConnectionConfig, ConnectionState, GrpcClient, JobWatchSnapshot, JobWatchSubscription,
    StreamEvent,
};
use crate::state::{AppRoute, DesktopSettings, read_api_token};
use crate::theme::{GruvboxPalette, ThemePreference, apply_theme};

use super::actions::{
    CycleTheme, NavigateHome, NavigateJobs, NavigateLearnings, NavigateResources, NavigateReviews,
    NavigateTutorials, OpenCommandSearch, OpenSettings, QuitApp, SHELL_CONTEXT, ToggleRail,
};
use super::command_search::{CommandSearch, CommandSearchEvent};
use super::rail::{NavigateHandler, ToggleHandler, render_rail};
use super::settings_view::{SettingsEvent, SettingsView};
use super::titlebar::{TitlebarProps, render_titlebar};

const JOB_POLL_INTERVAL_SECS: i32 = 5;

/// Root workspace view hosting the macOS titlebar, collapsible rail, active route, and Cmd+K search overlay.
pub struct AppShell {
    settings: DesktopSettings,
    settings_path: PathBuf,
    route: AppRoute,
    connection_state: ConnectionState,
    job_snapshot: JobWatchSnapshot,
    job_subscription: Option<JobWatchSubscription>,
    job_pump_task: Option<Task<()>>,
    meta_task: Option<Task<()>>,
    boot_task: Option<Task<()>>,
    url_task: Option<Task<()>>,
    settings_view: Entity<SettingsView>,
    command_search: Entity<CommandSearch>,
    search_open: bool,
    focus_handle: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl Focusable for AppShell {
    fn focus_handle(&self, _cx: &gpui::App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

fn stat_card(title: &str, value: String, palette: GruvboxPalette) -> AnyElement {
    v_flex()
        .min_w(px(140.))
        .flex_1()
        .p(px(14.))
        .rounded(px(8.))
        .bg(palette.surface)
        .border_1()
        .border_color(palette.border)
        .gap(px(4.))
        .child(
            div()
                .text_xs()
                .text_color(palette.fg_muted)
                .child(title.to_string()),
        )
        .child(
            div()
                .text_xl()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(palette.fg)
                .child(value),
        )
        .into_any_element()
}

fn phase_placeholder(
    title: &str,
    subtitle: &str,
    detail: &str,
    phase_note: &str,
    palette: GruvboxPalette,
) -> AnyElement {
    v_flex()
        .w_full()
        .max_w(px(820.))
        .p(px(20.))
        .rounded(px(10.))
        .bg(palette.surface)
        .border_1()
        .border_color(palette.border)
        .gap(px(10.))
        .child(
            h_flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_lg()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(palette.fg)
                        .child(title.to_string()),
                )
                .child(
                    div()
                        .px(px(8.))
                        .py(px(2.))
                        .rounded(px(999.))
                        .bg(palette.info_bg)
                        .border_1()
                        .border_color(palette.info_border)
                        .text_xs()
                        .text_color(palette.info)
                        .child(phase_note.to_string()),
                ),
        )
        .child(
            div()
                .text_sm()
                .text_color(palette.fg_muted)
                .child(subtitle.to_string()),
        )
        .child(
            div()
                .p(px(10.))
                .rounded(px(6.))
                .bg(palette.surface_2)
                .border_1()
                .border_color(palette.border)
                .text_xs()
                .text_color(palette.fg)
                .child(detail.to_string()),
        )
        .into_any_element()
}

impl AppShell {
    /// Initializes the shell, subscribes to child views, and starts Keychain/deep-link tasks.
    pub fn new(
        settings: DesktopSettings,
        settings_path: PathBuf,
        url_rx: Option<async_channel::Receiver<String>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let settings_view = cx.new(|cx| {
            SettingsView::new(settings.clone(), settings_path.clone(), false, window, cx)
        });
        let command_search = cx.new(|cx| CommandSearch::new(window, cx));

        let settings_sub = cx.subscribe_in(
            &settings_view,
            window,
            |this, _, event: &SettingsEvent, _window, cx| match event {
                SettingsEvent::SettingsUpdated(next) => {
                    this.settings = next.clone();
                    cx.notify();
                }
                SettingsEvent::ConnectionSaved { settings, meta } => {
                    this.boot_task = None;
                    this.settings = settings.clone();
                    this.connection_state = ConnectionState::Connected(meta.clone());
                    this.start_job_watch(cx);
                    cx.notify();
                }
                SettingsEvent::TokenCleared => {
                    this.boot_task = None;
                    this.stop_job_watch();
                    this.connection_state = ConnectionState::Disconnected;
                    this.job_snapshot = JobWatchSnapshot::default();
                    cx.notify();
                }
            },
        );

        let search_sub = cx.subscribe_in(
            &command_search,
            window,
            |this, _, event: &CommandSearchEvent, window, cx| match event {
                CommandSearchEvent::Navigate(route) => {
                    this.close_command_search(window, cx);
                    this.navigate(route.clone(), window, cx);
                }
                CommandSearchEvent::OpenExternalUrl(external_url) => {
                    this.close_command_search(window, cx);
                    cx.open_url(external_url);
                }
                CommandSearchEvent::Close => {
                    this.close_command_search(window, cx);
                }
            },
        );

        let appearance_sub = cx.observe_window_appearance(window, |this, window, cx| {
            if this.settings.theme == ThemePreference::System {
                if let Err(err) = apply_theme(ThemePreference::System, Some(window), cx) {
                    tracing::error!("failed to sync system theme: {err:#}");
                }
                cx.notify();
            }
        });

        let mut shell = Self {
            settings,
            settings_path,
            route: AppRoute::Home,
            connection_state: ConnectionState::Disconnected,
            job_snapshot: JobWatchSnapshot::default(),
            job_subscription: None,
            job_pump_task: None,
            meta_task: None,
            boot_task: None,
            url_task: None,
            settings_view,
            command_search,
            search_open: false,
            focus_handle: cx.focus_handle(),
            _subscriptions: vec![settings_sub, search_sub, appearance_sub],
        };

        shell.focus_handle.focus(window, cx);
        shell.spawn_deep_link_listener(url_rx, window, cx);
        shell.spawn_keychain_boot(window, cx);
        shell
    }

    /// Returns the active route.
    pub fn route(&self) -> &AppRoute {
        &self.route
    }

    /// Returns the active persisted non-secret settings.
    pub fn settings(&self) -> &DesktopSettings {
        &self.settings
    }

    /// Returns the current gRPC connection state.
    pub fn connection_state(&self) -> &ConnectionState {
        &self.connection_state
    }

    /// Returns true while the `Cmd+K` search modal is open.
    pub fn is_search_open(&self) -> bool {
        self.search_open
    }

    /// Returns the `SettingsView` entity handle.
    pub fn settings_view(&self) -> &Entity<SettingsView> {
        &self.settings_view
    }

    /// Returns the `CommandSearch` entity handle.
    pub fn command_search(&self) -> &Entity<CommandSearch> {
        &self.command_search
    }

    /// Switches the active view route.
    pub fn navigate(&mut self, route: AppRoute, _window: &mut Window, cx: &mut Context<Self>) {
        self.route = route;
        cx.notify();
    }

    /// Parses and routes an incoming `krakozhia://` deep link.
    pub fn handle_deep_link(&mut self, raw_url: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(route) = AppRoute::parse_deep_link(raw_url) {
            self.close_command_search(window, cx);
            self.navigate(route, window, cx);
        } else {
            window.push_notification(
                Notification::new()
                    .with_type(NotificationType::Warning)
                    .message(format!("Ignored unsupported deep link: {raw_url}")),
                cx,
            );
        }
    }

    /// Toggles sidebar collapsed state and persists `settings.json`.
    pub fn toggle_rail(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.settings.rail_collapsed = !self.settings.rail_collapsed;
        self.settings_view.update(cx, |sv, cx| {
            sv.sync_rail_collapsed(self.settings.rail_collapsed, cx);
        });
        if let Err(err) = self.settings.save_to(&self.settings_path) {
            window.push_notification(
                Notification::new()
                    .with_type(NotificationType::Error)
                    .message(format!("Failed to save layout: {err}")),
                cx,
            );
        }
        cx.notify();
    }

    /// Opens the `Cmd+K` hybrid search overlay and focuses its query input.
    pub fn open_command_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_open = true;
        let search_entity = self.command_search.clone();
        search_entity.update(cx, |search, cx| {
            search.focus_input(window, cx);
        });
        cx.notify();
    }

    /// Closes the `Cmd+K` hybrid search overlay and returns focus to the shell.
    pub fn close_command_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.search_open {
            return;
        }
        self.search_open = false;
        self.command_search
            .update(cx, |search, cx| search.cancel_pending(cx));
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    /// Cycles Dark -> Light -> System theme preference and persists `settings.json`.
    pub fn cycle_theme(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let next = self.settings.theme.next();
        self.settings.theme = next;
        if let Err(err) = apply_theme(next, Some(window), cx) {
            window.push_notification(
                Notification::new()
                    .with_type(NotificationType::Error)
                    .message(format!("Theme error: {err}")),
                cx,
            );
            return;
        }
        self.settings_view
            .update(cx, |sv, cx| sv.sync_theme_preference(next, cx));
        if let Err(err) = self.settings.save_to(&self.settings_path) {
            window.push_notification(
                Notification::new()
                    .with_type(NotificationType::Error)
                    .message(format!("Failed to save theme: {err}")),
                cx,
            );
        }
        cx.notify();
    }

    /// Configures `GrpcClient`, runs `OpsService.GetMeta`, and starts `OpsService.WatchJobs`.
    pub fn connect_with_config(&mut self, cfg: &ConnectionConfig, cx: &mut Context<Self>) {
        self.boot_task = None;
        if let Err(err) = cx.global::<GrpcClient>().configure(cfg) {
            self.connection_state = ConnectionState::Disconnected;
            self.stop_job_watch();
            tracing::warn!("grpc client configuration failed: {err}");
            cx.notify();
            return;
        }
        self.connection_state = ConnectionState::Connecting;
        self.refresh_meta(cx);
        self.start_job_watch(cx);
        cx.notify();
    }

    /// Fetches fresh server metadata using the active gRPC channel.
    pub fn refresh_meta(&mut self, cx: &mut Context<Self>) {
        let rx = cx.global::<GrpcClient>().get_meta();
        self.meta_task = Some(cx.spawn(async move |view, cx| {
            let outcome = rx.recv().await;
            let _ = view.update(cx, |this, cx| {
                match outcome {
                    Ok(Ok(meta)) => {
                        this.connection_state = ConnectionState::Connected(meta);
                    }
                    Ok(Err(err)) => {
                        if err.is_retryable() {
                            this.connection_state = ConnectionState::Reconnecting {
                                attempt: 1,
                                last_error: err.to_string(),
                            };
                        } else {
                            this.connection_state = ConnectionState::Failed(err.to_string());
                            this.stop_job_watch();
                        }
                    }
                    Err(_) => {
                        this.connection_state = ConnectionState::Disconnected;
                    }
                }
                cx.notify();
            });
        }));
    }

    fn start_job_watch(&mut self, cx: &mut Context<Self>) {
        self.stop_job_watch();
        let sub = cx.global::<GrpcClient>().watch_jobs(JOB_POLL_INTERVAL_SECS);
        let rx = sub.receiver.clone();
        self.job_subscription = Some(sub);
        self.job_pump_task = Some(cx.spawn(async move |view, cx| {
            while let Ok(event) = rx.recv().await {
                let updated = view.update(cx, |this, cx| {
                    match event {
                        StreamEvent::Connected => {
                            if matches!(
                                this.connection_state,
                                ConnectionState::Disconnected
                                    | ConnectionState::Reconnecting { .. }
                            ) {
                                this.refresh_meta(cx);
                            }
                        }
                        StreamEvent::Item(snapshot) => {
                            this.job_snapshot = snapshot;
                        }
                        StreamEvent::Reconnecting { attempt, error } => {
                            this.connection_state = ConnectionState::Reconnecting {
                                attempt,
                                last_error: error,
                            };
                        }
                        StreamEvent::Failed(error) => {
                            this.connection_state = ConnectionState::Failed(error);
                        }
                    }
                    cx.notify();
                });
                if updated.is_err() {
                    break;
                }
            }
        }));
    }

    fn stop_job_watch(&mut self) {
        self.job_pump_task = None;
        self.job_subscription = None;
    }

    fn spawn_deep_link_listener(
        &mut self,
        url_rx: Option<async_channel::Receiver<String>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(url_rx) = url_rx else {
            return;
        };
        self.url_task = Some(cx.spawn_in(window, async move |view, cx| {
            while let Ok(raw_url) = url_rx.recv().await {
                let res = view.update_in(cx, |this, window, cx| {
                    this.handle_deep_link(&raw_url, window, cx);
                });
                if res.is_err() {
                    break;
                }
            }
        }));
    }

    fn spawn_keychain_boot(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let read_task = read_api_token(cx);
        self.boot_task = Some(cx.spawn_in(window, async move |view, cx| {
            let token_res = read_task.await;
            let _ = view.update_in(cx, |this, window, cx| {
                if !matches!(this.connection_state, ConnectionState::Disconnected) {
                    return;
                }
                match token_res {
                    Ok(Some(token)) => {
                        let sv = this.settings_view.clone();
                        sv.update(cx, |sv, cx| {
                            sv.set_token_from_keychain(Some(token.clone()), window, cx);
                        });
                        if !this.settings.grpc_url.trim().is_empty() {
                            let cfg = ConnectionConfig {
                                grpc_url: this.settings.grpc_url.clone(),
                                token,
                            };
                            this.connect_with_config(&cfg, cx);
                            return;
                        }
                    }
                    Ok(None) => {}
                    Err(err) => {
                        tracing::warn!("keychain token lookup failed: {err:#}");
                    }
                }
                if matches!(this.route, AppRoute::Home) {
                    this.route = AppRoute::Settings;
                    cx.notify();
                }
            });
        }));
    }

    fn render_home(&self, palette: GruvboxPalette, cx: &mut Context<Self>) -> AnyElement {
        match &self.connection_state {
            ConnectionState::Connected(meta) => v_flex()
                .w_full()
                .max_w(px(1080.))
                .gap(px(18.))
                .child(
                    h_flex()
                        .items_center()
                        .justify_between()
                        .child(
                            v_flex()
                                .gap(px(4.))
                                .child(
                                    div()
                                        .text_xl()
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(palette.fg)
                                        .child("Krakozhia Knowledge Base"),
                                )
                                .child(div().text_sm().text_color(palette.fg_muted).child(
                                    format!(
                                        "Connected to {} · DB: {} · Inference: {}",
                                        self.settings.grpc_url,
                                        meta.database_status,
                                        meta.inference_status
                                    ),
                                )),
                        )
                        .child(
                            h_flex()
                                .gap_2()
                                .child(
                                    Button::new("home-open-search")
                                        .outline()
                                        .small()
                                        .label("Search (Cmd+K)")
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.open_command_search(window, cx);
                                        })),
                                )
                                .child(
                                    Button::new("home-refresh-meta")
                                        .primary()
                                        .small()
                                        .label("Refresh")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.refresh_meta(cx);
                                        })),
                                ),
                        ),
                )
                .child(
                    h_flex()
                        .gap(px(12.))
                        .flex_wrap()
                        .child(stat_card(
                            "Documents",
                            meta.stats.documents.to_string(),
                            palette,
                        ))
                        .child(stat_card("Notes", meta.stats.notes.to_string(), palette))
                        .child(stat_card(
                            "Active Learnings",
                            meta.stats.learnings.to_string(),
                            palette,
                        ))
                        .child(stat_card(
                            "Candidate Learnings",
                            meta.stats.candidate_learnings.to_string(),
                            palette,
                        ))
                        .child(stat_card(
                            "Reviews",
                            meta.stats.reviews.to_string(),
                            palette,
                        ))
                        .child(stat_card(
                            "Resources",
                            meta.stats.resources.to_string(),
                            palette,
                        )),
                )
                .child(
                    v_flex()
                        .p(px(16.))
                        .rounded(px(10.))
                        .bg(palette.surface)
                        .border_1()
                        .border_color(palette.border)
                        .gap(px(8.))
                        .child(
                            div()
                                .text_base()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(palette.fg)
                                .child("Live Enrichment Jobs Stream"),
                        )
                        .child(div().text_sm().text_color(palette.fg_muted).child(format!(
                            "Pending: {} · Running: {} · Done: {} · Failed: {}",
                            self.job_snapshot.pending,
                            self.job_snapshot.running,
                            self.job_snapshot.done,
                            self.job_snapshot.failed
                        ))),
                )
                .into_any_element(),
            ConnectionState::Connecting => phase_placeholder(
                "Connecting to Krakozhia gRPC",
                &format!("Dialing {}", self.settings.grpc_url),
                "Validating Bearer token via OpsService.GetMeta...",
                "Connecting",
                palette,
            ),
            ConnectionState::Reconnecting {
                attempt,
                last_error,
            } => v_flex()
                .w_full()
                .max_w(px(820.))
                .gap(px(12.))
                .child(phase_placeholder(
                    &format!("Reconnecting (attempt #{attempt})"),
                    &self.settings.grpc_url,
                    last_error,
                    "Backoff",
                    palette,
                ))
                .child(
                    h_flex().gap_2().child(
                        Button::new("reconnect-open-settings")
                            .outline()
                            .small()
                            .label("Check Connection Settings")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.navigate(AppRoute::Settings, window, cx);
                            })),
                    ),
                )
                .into_any_element(),
            ConnectionState::Disconnected => v_flex()
                .w_full()
                .max_w(px(820.))
                .gap(px(12.))
                .child(phase_placeholder(
                    "Not Connected",
                    "Configure your gRPC endpoint and Bearer token to connect.",
                    "Use Import from CLI config in Settings for zero-copy setup.",
                    "Setup Needed",
                    palette,
                ))
                .child(
                    h_flex().gap_2().child(
                        Button::new("disconnected-open-settings")
                            .primary()
                            .small()
                            .label("Open Settings")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.navigate(AppRoute::Settings, window, cx);
                            })),
                    ),
                )
                .into_any_element(),
            ConnectionState::Failed(error) => v_flex()
                .w_full()
                .max_w(px(820.))
                .gap(px(12.))
                .child(phase_placeholder(
                    "Connection Failed",
                    &self.settings.grpc_url,
                    error,
                    "Error",
                    palette,
                ))
                .child(
                    h_flex().gap_2().child(
                        Button::new("failed-open-settings")
                            .primary()
                            .small()
                            .label("Open Settings")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.navigate(AppRoute::Settings, window, cx);
                            })),
                    ),
                )
                .into_any_element(),
        }
    }

    fn render_content(&self, palette: GruvboxPalette, cx: &mut Context<Self>) -> AnyElement {
        match &self.route {
            AppRoute::Home => self.render_home(palette, cx),
            AppRoute::Settings => self.settings_view.clone().into_any_element(),
            AppRoute::Project { name } => phase_placeholder(
                &format!("Project: {name}"),
                "Project dashboard, documents, notes, benchmarks, and GitHub items.",
                &format!("Selected project slug: {name}"),
                "Phase 6",
                palette,
            ),
            AppRoute::Reviews => phase_placeholder(
                "Code Reviews",
                "Interactive PR reviews, multi-agent Temporal audits, and fix queues.",
                "Select a review or open a krakozhia://reviews/<id> link.",
                "Phase 4",
                palette,
            ),
            AppRoute::ReviewDetail { id } => phase_placeholder(
                &format!("Review {id}"),
                "Native diff viewer, findings triage, and architecture diagram DAG.",
                &format!("Target review ID: {id}"),
                "Phase 4",
                palette,
            ),
            AppRoute::Tutorials => phase_placeholder(
                "Learn the PR Tutorials",
                "Guided PR walkthroughs and interactive codebase tours.",
                "Select a tutorial or open a krakozhia://tutorials/<id> link.",
                "Phase 5",
                palette,
            ),
            AppRoute::TutorialDetail { id } => phase_placeholder(
                &format!("Tutorial {id}"),
                "Step-by-step guided code excerpts and Q&A.",
                &format!("Target tutorial ID: {id}"),
                "Phase 5",
                palette,
            ),
            AppRoute::Document { id } => phase_placeholder(
                &format!("Document: {id}"),
                "Revisioned Markdown viewer with Merman diagrams and linked records.",
                &format!("Target document ID: {id}"),
                "Phase 6",
                palette,
            ),
            AppRoute::Note { id } => phase_placeholder(
                &format!("Note: {id}"),
                "Memory note details and graph links.",
                &format!("Target note ID: {id}"),
                "Phase 6",
                palette,
            ),
            AppRoute::Learnings => phase_placeholder(
                "Learnings",
                "Candidate curation, similarity overlap review, and AI consolidation.",
                "Use Cmd+K to jump straight to any learning.",
                "Phase 6",
                palette,
            ),
            AppRoute::Resources => phase_placeholder(
                "Curated Resources",
                "Saved external articles, documentation links, and topic filters.",
                "Filter and browse curated engineering references.",
                "Phase 6",
                palette,
            ),
            AppRoute::Instructions => phase_placeholder(
                "Global Instructions",
                "Revisioned system guidelines rendered and edited directly over gRPC.",
                "Supports rendered, raw, and editing modes.",
                "Phase 6",
                palette,
            ),
            AppRoute::Prompts => phase_placeholder(
                "Prompts",
                "Base review audit prompt templates and bundled agent skills.",
                "Read via OpsService.GetPrompts.",
                "Phase 6",
                palette,
            ),
            AppRoute::Jobs => phase_placeholder(
                "Enrichment Jobs",
                "Live streaming OpsService.WatchJobs queue status.",
                &format!(
                    "Live counts: Pending: {}, Running: {}, Done: {}, Failed: {} ({} active rows)",
                    self.job_snapshot.pending,
                    self.job_snapshot.running,
                    self.job_snapshot.done,
                    self.job_snapshot.failed,
                    self.job_snapshot.jobs.len()
                ),
                "Phase 6",
                palette,
            ),
        }
    }
}

impl Render for AppShell {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = GruvboxPalette::for_mode(cx.theme().mode);
        let shell_entity = cx.entity();

        let on_navigate: NavigateHandler = {
            let shell = shell_entity.clone();
            Rc::new(move |route, window, cx| {
                shell.update(cx, |this, cx| this.navigate(route, window, cx));
            })
        };
        let on_toggle_collapse: ToggleHandler = {
            let shell = shell_entity.clone();
            Rc::new(move |window, cx| {
                shell.update(cx, |this, cx| this.toggle_rail(window, cx));
            })
        };

        let titlebar = render_titlebar(
            TitlebarProps {
                route: &self.route,
                connection_state: &self.connection_state,
                theme_pref: self.settings.theme,
                palette,
            },
            {
                let shell = shell_entity.clone();
                move |window, cx| {
                    shell.update(cx, |this, cx| this.open_command_search(window, cx));
                }
            },
            {
                let shell = shell_entity.clone();
                move |window, cx| {
                    shell.update(cx, |this, cx| this.cycle_theme(window, cx));
                }
            },
            {
                let shell = shell_entity;
                move |window, cx| {
                    shell.update(cx, |this, cx| this.navigate(AppRoute::Settings, window, cx));
                }
            },
        );

        let rail = render_rail(
            self.route.nav_section(),
            self.settings.rail_collapsed,
            palette,
            on_navigate,
            on_toggle_collapse,
        );

        let content = self.render_content(palette, cx);

        div()
            .id("krakozhia-shell")
            .key_context(SHELL_CONTEXT)
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &ToggleRail, window, cx| {
                this.toggle_rail(window, cx);
            }))
            .on_action(cx.listener(|this, _: &OpenCommandSearch, window, cx| {
                this.open_command_search(window, cx);
            }))
            .on_action(cx.listener(|this, _: &OpenSettings, window, cx| {
                this.navigate(AppRoute::Settings, window, cx);
            }))
            .on_action(cx.listener(|this, _: &CycleTheme, window, cx| {
                this.cycle_theme(window, cx);
            }))
            .on_action(cx.listener(|this, _: &NavigateHome, window, cx| {
                this.navigate(AppRoute::Home, window, cx);
            }))
            .on_action(cx.listener(|this, _: &NavigateReviews, window, cx| {
                this.navigate(AppRoute::Reviews, window, cx);
            }))
            .on_action(cx.listener(|this, _: &NavigateTutorials, window, cx| {
                this.navigate(AppRoute::Tutorials, window, cx);
            }))
            .on_action(cx.listener(|this, _: &NavigateLearnings, window, cx| {
                this.navigate(AppRoute::Learnings, window, cx);
            }))
            .on_action(cx.listener(|this, _: &NavigateResources, window, cx| {
                this.navigate(AppRoute::Resources, window, cx);
            }))
            .on_action(cx.listener(|this, _: &NavigateJobs, window, cx| {
                this.navigate(AppRoute::Jobs, window, cx);
            }))
            .on_action(|_: &QuitApp, _, cx| {
                cx.quit();
            })
            .relative()
            .size_full()
            .bg(palette.bg)
            .text_color(palette.fg)
            .flex()
            .flex_col()
            .child(titlebar)
            .child(
                h_flex().flex_1().min_h_0().w_full().child(rail).child(
                    div()
                        .id("krakozhia-workspace-scroll")
                        .flex_1()
                        .h_full()
                        .overflow_y_scroll()
                        .p(px(24.))
                        .child(content),
                ),
            )
            .when(self.search_open, |el| {
                el.child(
                    div()
                        .id("command-search-backdrop")
                        .absolute()
                        .inset_0()
                        .bg(gpui::rgba(0x00000088))
                        .flex()
                        .items_start()
                        .justify_center()
                        .pt(px(88.))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.close_command_search(window, cx);
                        }))
                        .child(
                            div()
                                .id("command-search-dialog-shell")
                                .on_click(|_, _, cx| {
                                    cx.stop_propagation();
                                })
                                .child(self.command_search.clone()),
                        ),
                )
            })
    }
}
