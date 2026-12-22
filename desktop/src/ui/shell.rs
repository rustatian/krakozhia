use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, AppContext as _, Context, DispatchPhase, Entity, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, MouseButton, MouseMoveEvent, MouseUpEvent,
    ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _, Subscription, Task,
    WeakEntity, Window, canvas, div, px,
};
use gpui_component::WindowExt as _;
use gpui_component::button::ButtonVariant;
use gpui_component::dialog::AlertDialog;
use gpui_component::notification::NotificationType;
use gpui_component::{ActiveTheme as _, h_flex};

use crate::api::{ConnectionConfig, ConnectionState, GrpcClient, ServerMeta, normalize_grpc_url};
use crate::macos_window::{
    WindowResizeDrag, WindowResizeEdge, begin_window_resize, update_window_resize,
};
use crate::state::{
    AppRoute, DesktopSettings, NavHistory, WorkspaceState, WorkspaceStore, WorkspaceStoreGlobal,
    WorkspaceStreamStatus, read_api_token,
};
use crate::theme::{
    ThemePalette, ThemePreference, apply_prepared_theme, apply_theme, prepare_theme,
};

use super::actions::{
    CycleTheme, NavigateBack, NavigateForward, NavigateHome, NavigatePrompts, NavigateReviews,
    OpenCommandSearch, OpenSettings, QuitApp, SHELL_CONTEXT, ToggleRail,
};
use super::command_search::{CommandSearch, CommandSearchEvent, PaletteAction};
use super::dashboard::{DashboardHandlers, DashboardProps, render_dashboard};
use super::kit::{HistoryStepDirection, Metrics};
use super::prompts_view::PromptsView;
use super::push_toast;
use super::rail::{NavigateHandler, RailHandlers, RailProps, ToggleHandler, render_rail};
use super::review::{
    ReviewDetailEvent, ReviewDetailView, ReviewsInboxEvent, ReviewsInboxView,
    parse_review_notification_tag,
};
use super::settings_view::{SettingsEvent, SettingsView};
use super::status_bar::{SidebarHealthHandlers, SidebarHealthProps, render_sidebar_health_footer};
use super::titlebar::{TitlebarHandlers, TitlebarProps, render_titlebar};

const DEFAULT_META_RETRY_BACKOFF: Duration = Duration::from_millis(500);
const MAX_META_RETRY_BACKOFF: Duration = Duration::from_secs(10);

fn current_epoch_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or_default()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum NavTransition {
    Record,
    History,
}

/// Root workspace view hosting the macOS titlebar, collapsible rail, active route, and Cmd+K search overlay.
pub struct AppShell {
    settings: DesktopSettings,
    pub(crate) settings_path: PathBuf,
    route: AppRoute,
    nav_history: NavHistory,
    active_reviews_expanded: bool,
    connection_state: ConnectionState,
    connection_generation: u64,
    pub(crate) meta_retry_backoff: Duration,
    meta_task: Option<Task<()>>,
    pub(crate) boot_task: Option<Task<()>>,
    url_task: Option<Task<()>>,
    pub(crate) workspace_store: Entity<WorkspaceStore>,
    pub(crate) settings_view: Entity<SettingsView>,
    pub(crate) command_search: Entity<CommandSearch>,
    pub(crate) reviews_inbox: Entity<ReviewsInboxView>,
    pub(crate) review_detail: Option<Entity<ReviewDetailView>>,
    review_detail_sub: Option<Subscription>,
    pub(crate) prompts_view: Entity<PromptsView>,
    window_handle: gpui::AnyWindowHandle,
    active_window_resize: Option<WindowResizeDrag>,
    pending_window_resize: Option<Task<()>>,
    search_open: bool,
    pub(crate) focus_handle: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl Focusable for AppShell {
    fn focus_handle(&self, _cx: &gpui::App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

fn reset_review_detail(
    detail: Option<Entity<ReviewDetailView>>,
    connected: bool,
    window: &mut Window,
    cx: &mut gpui::App,
) {
    if let Some(detail) = detail {
        detail.update(cx, |view, cx| {
            view.reset_for_connection(connected, window, cx)
        });
    }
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
        let workspace_store = cx.new(|_| WorkspaceStore::new());
        cx.set_global(WorkspaceStoreGlobal(workspace_store.clone()));
        let workspace_sub = cx.observe(&workspace_store, |this, store, cx| {
            this.on_workspace_updated(store, cx);
        });

        let settings_view =
            cx.new(|cx| SettingsView::new(&settings, &settings_path, false, window, cx));
        let command_search = cx.new(|cx| CommandSearch::new(window, cx));
        let reviews_inbox = cx.new(|cx| ReviewsInboxView::new(false, cx));
        let prompts_view = cx.new(|cx| PromptsView::new(false, window, cx));

        let settings_sub = cx.subscribe_in(
            &settings_view,
            window,
            |this, _, event: &SettingsEvent, window, cx| match event {
                SettingsEvent::ConnectionEdited => {
                    this.boot_task = None;
                }
                SettingsEvent::CommitConnection { cfg, meta } => {
                    this.commit_saved_connection(cfg.clone(), meta.as_ref().clone(), window, cx);
                }
                SettingsEvent::TokenCleared => {
                    this.handle_token_cleared(window, cx);
                }
                SettingsEvent::SetTheme(pref) => {
                    this.apply_and_save_theme(*pref, window, cx);
                }
            },
        );

        let search_sub = cx.subscribe_in(
            &command_search,
            window,
            |this, _, event: &CommandSearchEvent, window, cx| match event {
                CommandSearchEvent::Navigate(route) => {
                    this.navigate(route.clone(), window, cx);
                }
                CommandSearchEvent::RunAction(action) => {
                    this.close_command_search(window, cx);
                    match action {
                        PaletteAction::ToggleRail => this.toggle_rail(window, cx),
                        PaletteAction::CycleTheme => this.cycle_theme(window, cx),
                    }
                }
                CommandSearchEvent::Close => {
                    this.close_command_search(window, cx);
                }
            },
        );

        let reviews_sub = cx.subscribe_in(
            &reviews_inbox,
            window,
            |this, _, event: &ReviewsInboxEvent, window, cx| match event {
                ReviewsInboxEvent::OpenReview { id } => {
                    this.navigate(AppRoute::ReviewDetail { id: id.clone() }, window, cx);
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

        let notif_shell = cx.entity().downgrade();
        let notif_window = window.window_handle();
        cx.on_system_notification_response(move |resp, cx| {
            let tag = resp.tag.as_ref();
            let route =
                parse_review_notification_tag(tag).map(|review_id| AppRoute::ReviewDetail {
                    id: review_id.to_string(),
                });
            if let Some(route) = route {
                let _ = notif_window.update(cx, |_, window, cx| {
                    cx.activate(true);
                    window.activate_window();
                    let _ = notif_shell.update(cx, |this, cx| {
                        this.navigate(route.clone(), window, cx);
                    });
                });
            }
        });

        let mut shell = Self {
            settings,
            settings_path,
            route: AppRoute::Home,
            nav_history: NavHistory::default(),
            active_reviews_expanded: true,
            connection_state: ConnectionState::Disconnected,
            connection_generation: 0,
            meta_retry_backoff: DEFAULT_META_RETRY_BACKOFF,
            meta_task: None,
            boot_task: None,
            url_task: None,
            workspace_store,
            settings_view,
            command_search,
            reviews_inbox,
            review_detail: None,
            review_detail_sub: None,
            prompts_view,
            window_handle: window.window_handle(),
            active_window_resize: None,
            pending_window_resize: None,
            search_open: false,
            focus_handle: cx.focus_handle(),
            _subscriptions: vec![
                workspace_sub,
                settings_sub,
                search_sub,
                reviews_sub,
                appearance_sub,
            ],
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

    fn commit_settings(
        &mut self,
        next: DesktopSettings,
        err_prefix: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if let Err(err) = next.save_to(&self.settings_path) {
            push_toast(
                window,
                NotificationType::Error,
                format!("{err_prefix}: {err}"),
                cx,
            );
            return false;
        }
        self.settings = next;
        let collapsed = self.settings.rail_collapsed;
        if let Some(detail) = &self.review_detail {
            detail.update(cx, |view, cx| {
                view.set_sidebar_collapsed(collapsed, cx);
            });
        }
        self.settings_view
            .update(cx, |sv, cx| sv.sync_settings(&self.settings, cx));
        cx.notify();
        true
    }

    fn apply_and_save_theme(
        &mut self,
        pref: ThemePreference,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let prepared = match prepare_theme(pref, Some(&*window), cx) {
            Ok(prepared) => prepared,
            Err(err) => {
                push_toast(
                    window,
                    NotificationType::Error,
                    format!("Theme error: {err}"),
                    cx,
                );
                return;
            }
        };
        let mut next = self.settings.clone();
        next.theme = pref;
        if !self.commit_settings(next, "Failed to save theme", window, cx) {
            return;
        }
        apply_prepared_theme(&prepared, Some(window), cx);
        cx.notify();
    }

    fn commit_saved_connection(
        &mut self,
        cfg: ConnectionConfig,
        meta: ServerMeta,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let prev_grpc_url = self.settings.grpc_url.clone();
        let mut next = self.settings.clone();
        next.grpc_url = cfg.grpc_url.clone();
        if let Err(err) = next.save_to(&self.settings_path) {
            self.settings_view.update(cx, |sv, cx| {
                sv.finish_save_failed(err.to_string(), &prev_grpc_url, &cfg.grpc_url, window, cx);
            });
            return;
        }
        if let Err(err) = cx.global::<GrpcClient>().configure(&cfg) {
            let _ = self.settings.save_to(&self.settings_path);
            self.settings_view.update(cx, |sv, cx| {
                sv.finish_save_failed(err.to_string(), &prev_grpc_url, &cfg.grpc_url, window, cx);
            });
            return;
        }

        self.boot_task = None;
        self.meta_task = None;
        self.connection_generation = self.connection_generation.wrapping_add(1);
        self.settings = next;
        self.connection_state = ConnectionState::Connected(Box::new(meta.clone()));
        self.command_search
            .update(cx, |search, cx| search.clear(window, cx));
        let endpoint_changed = prev_grpc_url.trim() != cfg.grpc_url.trim();
        self.reset_persistent_non_window_views(true, endpoint_changed, cx);
        reset_review_detail(self.review_detail.clone(), true, window, cx);
        self.workspace_store
            .update(cx, |store, cx| store.connect(cx));
        self.settings_view.update(cx, |sv, cx| {
            sv.finish_save_succeeded(&self.settings, &meta, window, cx);
        });
        cx.notify();
    }

    fn handle_token_cleared(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.boot_task = None;
        self.meta_task = None;
        self.connection_generation = self.connection_generation.wrapping_add(1);
        self.workspace_store
            .update(cx, |store, cx| store.disconnect(cx));
        self.connection_state = ConnectionState::Disconnected;
        self.command_search
            .update(cx, |search, cx| search.clear(window, cx));
        self.reset_persistent_non_window_views(false, false, cx);
        reset_review_detail(self.review_detail.clone(), false, window, cx);
        cx.notify();
    }

    fn reset_persistent_non_window_views(
        &self,
        connected: bool,
        clear_filters: bool,
        cx: &mut Context<Self>,
    ) {
        self.reviews_inbox.update(cx, |inbox, cx| {
            inbox.reset_for_connection(connected, clear_filters, cx);
        });
        self.prompts_view
            .update(cx, |view, cx| view.reset_for_connection(connected, cx));
    }

    fn has_configured_client(&self) -> bool {
        !matches!(
            self.connection_state,
            ConnectionState::Disconnected | ConnectionState::Failed(_)
        )
    }

    fn ensure_review_detail(
        &mut self,
        review_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let same_review = self
            .review_detail
            .as_ref()
            .is_some_and(|d| d.read(cx).review_id == review_id);
        if same_review {
            return;
        }
        let connected = self.has_configured_client();
        let rail_collapsed = self.settings.rail_collapsed;
        let id = review_id.to_string();
        let detail = cx.new(|cx| ReviewDetailView::new(id, connected, rail_collapsed, window, cx));
        let sub = cx.subscribe_in(
            &detail,
            window,
            |this, _, event: &ReviewDetailEvent, window, cx| match event {
                ReviewDetailEvent::Navigate(next) => {
                    this.navigate(next.clone(), window, cx);
                }
                ReviewDetailEvent::NavHistoryChanged => {
                    cx.notify();
                }
                ReviewDetailEvent::ReviewDeleted { .. } => {
                    push_toast(window, NotificationType::Success, "Review deleted", cx);
                    this.apply_navigation(AppRoute::Reviews, NavTransition::History, window, cx);
                }
            },
        );
        self.review_detail = Some(detail);
        self.review_detail_sub = Some(sub);
    }

    fn focus_active_view(&self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(&self.route, AppRoute::ReviewDetail { .. })
            && let Some(detail) = &self.review_detail
        {
            detail.read(cx).focus_handle(cx).focus(window, cx);
            return;
        }
        self.focus_handle.focus(window, cx);
    }

    fn confirm_leave_unsaved_then(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        on_proceed: impl Fn(&mut Self, &mut Window, &mut Context<Self>) -> bool + Clone + 'static,
    ) {
        let has_unsent_drafts = matches!(&self.route, AppRoute::ReviewDetail { .. })
            && self
                .review_detail
                .as_ref()
                .is_some_and(|d| d.read(cx).has_unsent_drafts(cx));
        if has_unsent_drafts {
            let weak: WeakEntity<Self> = cx.entity().downgrade();
            window.open_alert_dialog(cx, move |alert: AlertDialog, _, _| {
                let weak = weak.clone();
                let on_proceed = on_proceed.clone();
                alert
                    .confirm()
                    .title("Discard unsent review drafts?")
                    .description("Leaving this review discards unsent comment or question drafts.")
                    .ok_text("Discard and leave")
                    .ok_variant(ButtonVariant::Danger)
                    .cancel_text("Stay")
                    .on_ok(move |_, window, cx| {
                        let on_proceed = on_proceed.clone();
                        let closed = weak
                            .update(cx, |this, cx| on_proceed(this, window, cx))
                            .unwrap_or(false);
                        !closed
                    })
            });
            return;
        }
        let _ = on_proceed(self, window, cx);
    }

    /// Switches the active view route, confirming before discarding unsent review drafts.
    pub fn navigate(&mut self, route: AppRoute, window: &mut Window, cx: &mut Context<Self>) {
        if self.route == route {
            self.close_command_search(window, cx);
            return;
        }
        self.confirm_leave_unsaved_then(window, cx, move |this, window, cx| {
            this.navigate_confirmed(route.clone(), window, cx)
        });
    }

    fn active_detail_can_go_back(&self, cx: &App) -> bool {
        matches!(&self.route, AppRoute::ReviewDetail { .. })
            && self
                .review_detail
                .as_ref()
                .is_some_and(|view| view.read(cx).can_go_back())
    }

    fn active_detail_can_go_forward(&self, cx: &App) -> bool {
        matches!(&self.route, AppRoute::ReviewDetail { .. })
            && self
                .review_detail
                .as_ref()
                .is_some_and(|view| view.read(cx).can_go_forward())
    }

    fn step_active_detail_history(
        &mut self,
        dir: HistoryStepDirection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !matches!(&self.route, AppRoute::ReviewDetail { .. }) {
            return false;
        }
        let Some(detail) = self.review_detail.clone() else {
            return false;
        };
        let can_step = match dir {
            HistoryStepDirection::Back => detail.read(cx).can_go_back(),
            HistoryStepDirection::Forward => detail.read(cx).can_go_forward(),
        };
        if !can_step {
            return false;
        }
        self.close_command_search(window, cx);
        let handled = detail.update(cx, |this, cx| match dir {
            HistoryStepDirection::Back => this.go_back(window, cx),
            HistoryStepDirection::Forward => this.go_forward(window, cx),
        });
        if handled {
            if !window.has_active_dialog(cx) {
                self.focus_active_view(window, cx);
            }
            cx.notify();
        }
        handled
    }

    /// Steps backward in intra-view jump history or route history, prompting before discarding unsent drafts when leaving a route.
    pub fn navigate_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.step_active_detail_history(HistoryStepDirection::Back, window, cx) {
            return;
        }
        if !self.nav_history.can_back() {
            return;
        }
        self.confirm_leave_unsaved_then(window, cx, |this, window, cx| {
            let Some(target) = this.nav_history.go_back(this.route.clone()) else {
                return false;
            };
            this.apply_navigation(target, NavTransition::History, window, cx)
        });
    }

    /// Steps forward in intra-view jump history or route history, prompting before discarding unsent drafts when leaving a route.
    pub fn navigate_forward(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.step_active_detail_history(HistoryStepDirection::Forward, window, cx) {
            return;
        }
        if !self.nav_history.can_forward() {
            return;
        }
        self.confirm_leave_unsaved_then(window, cx, |this, window, cx| {
            let Some(target) = this.nav_history.go_forward(this.route.clone()) else {
                return false;
            };
            this.apply_navigation(target, NavTransition::History, window, cx)
        });
    }

    /// Toggles sidebar active-reviews quick-jump list visibility.
    pub fn toggle_active_reviews(&mut self, cx: &mut Context<Self>) {
        self.active_reviews_expanded = !self.active_reviews_expanded;
        cx.notify();
    }

    pub(crate) fn navigate_confirmed(
        &mut self,
        route: AppRoute,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.apply_navigation(route, NavTransition::Record, window, cx)
    }

    fn apply_navigation(
        &mut self,
        route: AppRoute,
        transition: NavTransition,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if transition == NavTransition::Record && self.route != route {
            self.nav_history.push(self.route.clone());
        }
        let leaving_route = self.route != route;
        self.close_command_search(window, cx);
        let closed_dialogs = leaving_route && window.has_active_dialog(cx);
        if closed_dialogs {
            window.close_all_dialogs(cx);
        }

        if !matches!(route, AppRoute::ReviewDetail { .. }) {
            self.review_detail_sub = None;
            self.review_detail = None;
        }

        let is_prompts = matches!(route, AppRoute::Prompts);
        self.prompts_view
            .update(cx, |view, cx| view.set_active(is_prompts, cx));

        let connected = self.has_configured_client();
        match &route {
            AppRoute::ReviewDetail { id } => {
                self.ensure_review_detail(id, window, cx);
            }
            AppRoute::Reviews => {
                self.reviews_inbox.update(cx, |inbox, cx| {
                    inbox.set_connected(connected, cx);
                    inbox.reload(cx);
                });
            }
            _ => {}
        }
        self.route = route;
        self.focus_active_view(window, cx);
        cx.notify();
        closed_dialogs
    }

    /// Parses and routes an incoming `krakozhia://` deep link.
    pub fn handle_deep_link(&mut self, raw_url: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(route) = AppRoute::parse_deep_link(raw_url) {
            self.navigate(route, window, cx);
        } else {
            push_toast(
                window,
                NotificationType::Warning,
                format!("Ignored unsupported deep link: {raw_url}"),
                cx,
            );
        }
    }

    /// Toggles sidebar collapsed state and persists `settings.json`.
    pub fn toggle_rail(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut next = self.settings.clone();
        next.rail_collapsed = !next.rail_collapsed;
        self.commit_settings(next, "Failed to save layout", window, cx);
    }

    /// Opens the `Cmd+K` hybrid search overlay and focuses its query input.
    pub fn open_command_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_open = true;
        let search_entity = self.command_search.clone();
        search_entity.update(cx, |search, cx| {
            search.on_open(window, cx);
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
        if !window.has_active_dialog(cx) {
            self.focus_active_view(window, cx);
        }
        cx.notify();
    }

    /// Cycles Dark -> Light -> System theme preference and persists `settings.json`.
    pub fn cycle_theme(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.apply_and_save_theme(self.settings.theme.next(), window, cx);
    }

    fn mark_connection_failed(&mut self, err: String, cx: &mut Context<Self>) {
        self.connection_state = ConnectionState::Failed(err);
        cx.global::<GrpcClient>().disconnect();
        self.command_search
            .update(cx, |search, cx| search.clear_results(cx));
        self.workspace_store
            .update(cx, |store, cx| store.disconnect(cx));
        self.reviews_inbox
            .update(cx, |inbox, cx| inbox.reset_for_connection(false, false, cx));
        if let Some(detail) = &self.review_detail {
            detail.update(cx, |view, cx| view.disconnect_for_connection(cx));
        }
        self.prompts_view
            .update(cx, |view, cx| view.disconnect_for_connection(cx));
    }

    /// Configures `GrpcClient`, runs `OpsService.GetMeta`, and starts `WorkspaceService.WatchWorkspace`.
    pub fn connect_with_config(&mut self, cfg: &ConnectionConfig, cx: &mut Context<Self>) -> bool {
        self.boot_task = None;
        self.meta_task = None;
        self.connection_generation = self.connection_generation.wrapping_add(1);
        if let Err(err) = cx.global::<GrpcClient>().configure(cfg) {
            self.mark_connection_failed(err.to_string(), cx);
            tracing::warn!("grpc client configuration failed: {err}");
            cx.notify();
            return false;
        }
        self.connection_state = ConnectionState::Connecting;
        self.reset_persistent_non_window_views(true, false, cx);

        let window_handle = self.window_handle;
        let shell_weak = cx.entity().downgrade();
        cx.defer(move |cx| {
            let connected = shell_weak
                .read_with(cx, |s, _| s.has_configured_client())
                .unwrap_or(false);
            if !connected {
                return;
            }
            let Ok(review_detail) = shell_weak.read_with(cx, |s, _| s.review_detail.clone()) else {
                return;
            };
            let _ = window_handle.update(cx, |_, window, cx| {
                reset_review_detail(review_detail, true, window, cx);
            });
        });

        self.refresh_meta(cx);
        self.workspace_store
            .update(cx, |store, cx| store.connect(cx));
        cx.notify();
        true
    }

    /// Fetches fresh server metadata using the active gRPC channel with bounded retry backoff.
    pub fn refresh_meta(&mut self, cx: &mut Context<Self>) {
        let generation = self.connection_generation;
        let mut backoff = self
            .meta_retry_backoff
            .clamp(Duration::from_millis(10), MAX_META_RETRY_BACKOFF);
        let mut attempt: u32 = 0;

        self.meta_task = Some(cx.spawn(async move |view, cx| {
            loop {
                let call = cx.read_global::<GrpcClient, _>(|client, _| client.get_meta());
                let outcome = call.recv().await;
                let mut should_retry = false;

                let updated = view.update(cx, |this, cx| {
                    if this.connection_generation != generation {
                        return;
                    }
                    match outcome {
                        Ok(meta) => {
                            this.connection_state = ConnectionState::Connected(Box::new(meta));
                            this.meta_task = None;
                            match &this.route {
                                AppRoute::Reviews => {
                                    this.reviews_inbox.update(cx, |inbox, cx| {
                                        inbox.reload_if_needed_on_recovery(cx);
                                    });
                                }
                                AppRoute::Prompts => {
                                    this.prompts_view.update(cx, |view, cx| {
                                        view.reload_if_needed_on_recovery(cx);
                                    });
                                }
                                _ => {}
                            }
                        }
                        Err(err) if err.is_retryable() => {
                            attempt = attempt.saturating_add(1);
                            this.connection_state = ConnectionState::Reconnecting {
                                attempt,
                                last_error: err.to_string(),
                            };
                            should_retry = true;
                        }
                        Err(err) => {
                            this.meta_task = None;
                            this.mark_connection_failed(err.to_string(), cx);
                            if err.is_unauthenticated() && matches!(this.route, AppRoute::Home) {
                                this.search_open = false;
                                this.route = AppRoute::Settings;
                                let window_handle = this.window_handle;
                                let shell_weak = cx.entity().downgrade();
                                cx.defer(move |cx| {
                                    let _ = window_handle.update(cx, |_, window, cx| {
                                        let _ = shell_weak.update(cx, |this, cx| {
                                            if !window.has_active_dialog(cx) {
                                                this.focus_active_view(window, cx);
                                            }
                                        });
                                    });
                                });
                            }
                        }
                    }
                    cx.notify();
                });

                if updated.is_err() || !should_retry {
                    break;
                }
                cx.background_executor().timer(backoff).await;
                backoff = backoff.saturating_mul(2).min(MAX_META_RETRY_BACKOFF);
            }
        }));
    }

    fn on_workspace_updated(&mut self, store: Entity<WorkspaceStore>, cx: &mut Context<Self>) {
        enum SyncAction {
            None,
            RefreshMeta,
            SetReconnecting { attempt: u32, last_error: String },
            FailConnection(String),
        }

        struct WorkspaceSyncPlan {
            live_meta: Option<ServerMeta>,
            action: SyncAction,
        }

        let plan = {
            let ws = &store.read(cx).state;
            let live_meta = if matches!(ws.stream_status, WorkspaceStreamStatus::Live { .. })
                && matches!(self.connection_state, ConnectionState::Connected(_))
            {
                ws.to_server_meta()
            } else {
                None
            };
            let action = match &ws.stream_status {
                WorkspaceStreamStatus::Live { .. }
                    if self.meta_task.is_none()
                        && matches!(
                            self.connection_state,
                            ConnectionState::Disconnected | ConnectionState::Reconnecting { .. }
                        ) =>
                {
                    SyncAction::RefreshMeta
                }
                WorkspaceStreamStatus::Reconnecting {
                    attempt,
                    last_error,
                } if self.meta_task.is_none()
                    && matches!(
                        self.connection_state,
                        ConnectionState::Connected(_) | ConnectionState::Reconnecting { .. }
                    ) =>
                {
                    SyncAction::SetReconnecting {
                        attempt: *attempt,
                        last_error: last_error.clone(),
                    }
                }
                WorkspaceStreamStatus::Failed {
                    message,
                    unauthenticated: true,
                } if self.meta_task.is_none()
                    && matches!(
                        self.connection_state,
                        ConnectionState::Connected(_) | ConnectionState::Reconnecting { .. }
                    ) =>
                {
                    SyncAction::FailConnection(message.clone())
                }
                WorkspaceStreamStatus::Disconnected
                | WorkspaceStreamStatus::Connecting
                | WorkspaceStreamStatus::Live { .. }
                | WorkspaceStreamStatus::Reconnecting { .. }
                | WorkspaceStreamStatus::Unavailable(_)
                | WorkspaceStreamStatus::Failed { .. } => SyncAction::None,
            };
            WorkspaceSyncPlan { live_meta, action }
        };

        if let (ConnectionState::Connected(current), Some(mut live_meta)) =
            (&self.connection_state, plan.live_meta)
        {
            if live_meta.version.is_empty() {
                live_meta.version = current.version.clone();
            }
            if live_meta.stats.is_none() {
                live_meta.stats = current.stats.clone();
            }
            if &live_meta != current.as_ref() {
                self.connection_state = ConnectionState::Connected(Box::new(live_meta));
            }
        }

        match plan.action {
            SyncAction::None => {}
            SyncAction::RefreshMeta => self.refresh_meta(cx),
            SyncAction::SetReconnecting {
                attempt,
                last_error,
            } => {
                self.connection_state = ConnectionState::Reconnecting {
                    attempt,
                    last_error,
                };
            }
            SyncAction::FailConnection(err) => self.mark_connection_failed(err, cx),
        }

        cx.notify();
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
        let raw_url = self.settings.grpc_url.clone();
        if let Err(err) = normalize_grpc_url(&raw_url) {
            self.connection_state = ConnectionState::Failed(err.to_string());
            if matches!(self.route, AppRoute::Home) {
                self.route = AppRoute::Settings;
            }
            cx.notify();
            return;
        }
        let read_task = read_api_token(&raw_url, cx);
        self.boot_task = Some(cx.spawn_in(window, async move |view, cx| {
            let token_res = read_task.await;
            let _ = view.update_in(cx, |this, window, cx| {
                this.boot_task = None;
                if !matches!(this.connection_state, ConnectionState::Disconnected)
                    || this.settings_view.read(cx).has_user_connection_edits()
                {
                    return;
                }
                match token_res {
                    Ok(Some(token)) => {
                        let sv = this.settings_view.clone();
                        sv.update(cx, |sv, cx| {
                            sv.set_token_from_keychain(Some(token.clone()), window, cx);
                        });
                        let cfg = ConnectionConfig {
                            grpc_url: this.settings.grpc_url.clone(),
                            token,
                        };
                        if this.connect_with_config(&cfg, cx) {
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

    pub(crate) fn detail_title<'a>(
        &'a self,
        workspace: &'a WorkspaceState,
        cx: &'a gpui::App,
    ) -> Option<&'a str> {
        match &self.route {
            AppRoute::ReviewDetail { id } => self
                .review_detail
                .as_ref()
                .and_then(|detail| detail.read(cx).review_title())
                .or_else(|| workspace.review_title(id)),
            _ => None,
        }
    }

    fn render_content(&self, palette: ThemePalette, cx: &mut Context<Self>) -> AnyElement {
        match &self.route {
            AppRoute::Home => {
                let shell_weak = cx.entity().downgrade();
                let shell_nav = shell_weak.clone();
                let shell_search = shell_weak;
                let workspace = &self.workspace_store.read(cx).state;
                let handlers = DashboardHandlers {
                    on_navigate: Rc::new(move |route, window, cx| {
                        let _ = shell_nav.update(cx, |this, cx| this.navigate(route, window, cx));
                    }),
                    on_open_search: Rc::new(move |window, cx| {
                        let _ = shell_search.update(cx, |this, cx| {
                            this.open_command_search(window, cx);
                        });
                    }),
                };
                render_dashboard(
                    DashboardProps {
                        grpc_url: &self.settings.grpc_url,
                        connection_state: &self.connection_state,
                        workspace,
                        now_epoch_secs: current_epoch_secs(),
                        palette,
                    },
                    handlers,
                )
            }
            AppRoute::Settings => self.settings_view.clone().into_any_element(),
            AppRoute::Reviews => self.reviews_inbox.clone().into_any_element(),
            AppRoute::ReviewDetail { .. } => self.review_detail.as_ref().map_or_else(
                || div().into_any_element(),
                |v| v.clone().into_any_element(),
            ),
            AppRoute::Prompts => self.prompts_view.clone().into_any_element(),
        }
    }
}

impl Render for AppShell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        struct ShellChrome {
            titlebar: AnyElement,
            rail: AnyElement,
        }

        let palette = ThemePalette::for_mode(cx.theme().mode);
        let shell_weak = cx.entity().downgrade();

        let chrome = {
            let workspace = &self.workspace_store.read(cx).state;
            let detail_title = self.detail_title(workspace, cx);

            let on_navigate: NavigateHandler = {
                let shell = shell_weak.clone();
                Rc::new(move |route, window, cx| {
                    let _ = shell.update(cx, |this, cx| this.navigate(route, window, cx));
                })
            };
            let on_toggle_collapse: ToggleHandler = {
                let shell = shell_weak.clone();
                Rc::new(move |window, cx| {
                    let _ = shell.update(cx, |this, cx| this.toggle_rail(window, cx));
                })
            };

            let on_open_search: ToggleHandler = {
                let shell = shell_weak.clone();
                Rc::new(move |window, cx| {
                    let _ = shell.update(cx, |this, cx| this.open_command_search(window, cx));
                })
            };

            let titlebar = render_titlebar(
                TitlebarProps {
                    route: &self.route,
                    detail_title,
                    connection_state: &self.connection_state,
                    stream_status: &workspace.stream_status,
                    can_back: self.active_detail_can_go_back(cx) || self.nav_history.can_back(),
                    can_forward: self.active_detail_can_go_forward(cx)
                        || self.nav_history.can_forward(),
                    rail_collapsed: self.settings.rail_collapsed,
                    theme_pref: self.settings.theme,
                    palette,
                },
                TitlebarHandlers {
                    on_toggle_rail: Rc::clone(&on_toggle_collapse),
                    on_back: {
                        let shell = shell_weak.clone();
                        Rc::new(move |window, cx| {
                            let _ = shell.update(cx, |this, cx| this.navigate_back(window, cx));
                        })
                    },
                    on_forward: {
                        let shell = shell_weak.clone();
                        Rc::new(move |window, cx| {
                            let _ = shell.update(cx, |this, cx| this.navigate_forward(window, cx));
                        })
                    },
                    on_navigate: Rc::clone(&on_navigate),
                    on_open_search,
                    on_cycle_theme: {
                        let shell = shell_weak.clone();
                        Rc::new(move |window, cx| {
                            let _ = shell.update(cx, |this, cx| this.cycle_theme(window, cx));
                        })
                    },
                    on_open_settings: {
                        let shell = shell_weak.clone();
                        Rc::new(move |window, cx| {
                            let _ = shell.update(cx, |this, cx| {
                                this.navigate(AppRoute::Settings, window, cx)
                            });
                        })
                    },
                },
            );

            let health_footer = render_sidebar_health_footer(
                SidebarHealthProps {
                    grpc_url: &self.settings.grpc_url,
                    connection_state: &self.connection_state,
                    workspace,
                    collapsed: self.settings.rail_collapsed,
                    palette,
                },
                SidebarHealthHandlers {
                    on_navigate: Rc::clone(&on_navigate),
                    on_open_url: Rc::new(move |url, _window, cx| {
                        cx.open_url(&url);
                    }),
                },
            );

            let rail = render_rail(
                RailProps {
                    active_section: self.route.nav_section(),
                    active_route: &self.route,
                    collapsed: self.settings.rail_collapsed,
                    active_reviews_expanded: self.active_reviews_expanded,
                    workspace,
                    health_footer,
                    palette,
                },
                RailHandlers {
                    on_navigate,
                    on_toggle_collapse,
                    on_toggle_active_reviews: {
                        let shell = shell_weak;
                        Rc::new(move |_window, cx| {
                            let _ = shell.update(cx, |this, cx| this.toggle_active_reviews(cx));
                        })
                    },
                },
            );

            ShellChrome { titlebar, rail }
        };

        let content = self.render_content(palette, cx);
        let workspace_body = match &self.route {
            AppRoute::Home | AppRoute::Settings => {
                crate::ui::kit::VerticalScrollViewport::new("krakozhia-workspace-scroll", content)
                    .flex_1()
                    .size_full()
                    .content_p(px(Metrics::PAGE_EDGE))
                    .into_any_element()
            }
            _ => div()
                .id("krakozhia-workspace-fixed")
                .flex_1()
                .size_full()
                .min_w_0()
                .min_h_0()
                .overflow_hidden()
                .child(content)
                .into_any_element(),
        };

        let content_panel = div()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .h_full()
            .pr(px(Metrics::PANEL_INSET))
            .pb(px(Metrics::PANEL_INSET))
            .child(
                div()
                    .id("krakozhia-content-panel")
                    .size_full()
                    .min_w_0()
                    .min_h_0()
                    .rounded(px(Metrics::RADIUS_LG))
                    .bg(palette.bg)
                    .border_1()
                    .border_color(palette.border)
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .child(workspace_body),
            );

        let show_resize_handles = cfg!(target_os = "macos") && !window.is_fullscreen();
        if !show_resize_handles {
            self.active_window_resize = None;
            self.pending_window_resize = None;
        }
        let active_resize = self.active_window_resize;
        let shell = cx.entity();
        let resize_overlay = show_resize_handles.then(|| {
            let capture_layer = canvas(
                |_, _, _| (),
                move |_, (), window, _cx| {
                    if let Some(drag) = active_resize {
                        window.set_window_cursor_style(drag.edge.cursor());
                    }
                    let shell_move = shell.clone();
                    window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                        if phase != DispatchPhase::Capture {
                            return;
                        }
                        let Some(drag) = shell_move.read(cx).active_window_resize else {
                            return;
                        };
                        if event.dragging() {
                            let next_task = update_window_resize(window, drag, cx);
                            shell_move.update(cx, |this, _| {
                                this.pending_window_resize = next_task;
                            });
                            cx.stop_propagation();
                        } else {
                            shell_move.update(cx, |this, cx| {
                                this.active_window_resize = None;
                                cx.notify();
                            });
                        }
                    });
                    window.on_mouse_event(move |event: &MouseUpEvent, phase, _window, cx| {
                        if phase != DispatchPhase::Capture || event.button != MouseButton::Left {
                            return;
                        }
                        if shell.read(cx).active_window_resize.is_some() {
                            shell.update(cx, |this, cx| {
                                this.active_window_resize = None;
                                cx.notify();
                            });
                            cx.stop_propagation();
                        }
                    });
                },
            )
            .absolute()
            .inset_0();

            let handles = WindowResizeEdge::ALL.into_iter().map(|edge| {
                let (id, geom) = match edge {
                    WindowResizeEdge::Left => (
                        "window-resize-left",
                        div().left_0().top(px(8.)).bottom(px(10.)).w(px(6.)),
                    ),
                    WindowResizeEdge::Right => (
                        "window-resize-right",
                        div().right_0().top(px(8.)).bottom(px(12.)).w(px(6.)),
                    ),
                    WindowResizeEdge::Top => (
                        "window-resize-top",
                        div().top_0().left(px(8.)).right(px(10.)).h(px(5.)),
                    ),
                    WindowResizeEdge::Bottom => (
                        "window-resize-bottom",
                        div().bottom_0().left(px(10.)).right(px(12.)).h(px(6.)),
                    ),
                    WindowResizeEdge::TopLeft => (
                        "window-resize-top-left",
                        div().top_0().left_0().w(px(8.)).h(px(8.)),
                    ),
                    WindowResizeEdge::TopRight => (
                        "window-resize-top-right",
                        div().top_0().right_0().w(px(10.)).h(px(8.)),
                    ),
                    WindowResizeEdge::BottomLeft => (
                        "window-resize-bottom-left",
                        div().bottom_0().left_0().w(px(10.)).h(px(10.)),
                    ),
                    WindowResizeEdge::BottomRight => (
                        "window-resize-bottom-right",
                        div().bottom_0().right_0().w(px(12.)).h(px(12.)),
                    ),
                };
                geom.id(id).absolute().cursor(edge.cursor()).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, window, cx| {
                        if let Some(drag) = begin_window_resize(window, edge) {
                            this.active_window_resize = Some(drag);
                            cx.notify();
                            cx.stop_propagation();
                        }
                    }),
                )
            });

            div()
                .absolute()
                .inset_0()
                .child(capture_layer)
                .children(handles)
        });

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
            .on_action(cx.listener(|this, _: &NavigateBack, window, cx| {
                this.navigate_back(window, cx);
            }))
            .on_action(cx.listener(|this, _: &NavigateForward, window, cx| {
                this.navigate_forward(window, cx);
            }))
            .on_action(cx.listener(|this, _: &NavigateHome, window, cx| {
                this.navigate(AppRoute::Home, window, cx);
            }))
            .on_action(cx.listener(|this, _: &NavigateReviews, window, cx| {
                this.navigate(AppRoute::Reviews, window, cx);
            }))
            .on_action(cx.listener(|this, _: &NavigatePrompts, window, cx| {
                this.navigate(AppRoute::Prompts, window, cx);
            }))
            .on_action(|_: &QuitApp, _, cx| {
                cx.quit();
            })
            .relative()
            .size_full()
            .bg(palette.bg_deep)
            .text_color(palette.fg)
            .flex()
            .flex_col()
            .child(chrome.titlebar)
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    .child(chrome.rail)
                    .child(content_panel),
            )
            .when_some(resize_overlay, |el, overlay| el.child(overlay))
            .when(self.search_open, |el| {
                el.child(
                    div()
                        .id("command-search-backdrop")
                        .occlude()
                        .absolute()
                        .inset_0()
                        .bg(palette.scrim)
                        .flex()
                        .items_start()
                        .justify_center()
                        .px(px(16.))
                        .pt(px(88.))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.close_command_search(window, cx);
                        }))
                        .child(
                            div()
                                .id("command-search-dialog-shell")
                                .w_full()
                                .max_w(px(720.))
                                .min_w_0()
                                .on_click(|_, _, cx| {
                                    cx.stop_propagation();
                                })
                                .child(self.command_search.clone()),
                        ),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::Duration;

    use gpui::{Entity, Modifiers, TestAppContext, VisualTestContext};
    use gpui_component::Root;
    use tokio::sync::Notify;

    use super::*;
    use crate::pb;
    use crate::state::DesktopSettings;
    use crate::test_support::{
        MockGetMetaMode, MockGrpcServer, MockServerConfig, TEST_BEARER_TOKEN, draw_frames,
        pump_until,
    };
    use crate::theme::{apply_theme, register_bundled_fonts};
    use crate::ui::bind_keys;

    fn open_shell(
        cx: &mut TestAppContext,
        settings: DesktopSettings,
        settings_path: PathBuf,
    ) -> (Entity<AppShell>, &mut VisualTestContext) {
        let theme_pref = settings.theme;
        cx.update(|cx| {
            register_bundled_fonts(cx).expect("register OpenMono fonts");
            gpui_component::init(cx);
            bind_keys(cx);
            apply_theme(theme_pref, None, cx).expect("apply OpenCode theme");
            cx.set_global(GrpcClient::new().expect("create GrpcClient global"));
        });

        let captured: Rc<RefCell<Option<Entity<AppShell>>>> = Rc::new(RefCell::new(None));
        let captured_ref = Rc::clone(&captured);
        let (_root, visual_cx) = cx.add_window_view(move |window, cx| {
            let shell = cx.new(|cx| AppShell::new(settings, settings_path, None, window, cx));
            *captured_ref.borrow_mut() = Some(shell.clone());
            Root::new(shell, window, cx)
        });
        let shell = captured
            .borrow_mut()
            .take()
            .expect("captured AppShell handle");
        draw_frames(visual_cx, 2);
        (shell, visual_cx)
    }

    #[gpui::test]
    fn shell_keybindings_focus_restore_and_backdrop_occlusion(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().expect("create tempdir");
        let settings_path = dir.path().join("settings.json");
        let (shell, visual_cx) = open_shell(cx, DesktopSettings::default(), settings_path);

        // Startup without a Keychain token opens Settings with shell focus intact.
        visual_cx.read_entity(&shell, |this, _| {
            assert_eq!(this.route(), &AppRoute::Settings);
            assert!(!this.settings().rail_collapsed);
        });

        // Real '[' keystroke toggles rail when an Input is NOT focused.
        visual_cx.simulate_keystrokes("[");
        draw_frames(visual_cx, 2);
        visual_cx.read_entity(&shell, |this, _| {
            assert!(this.settings().rail_collapsed);
        });

        // Focusing a Settings Input isolates '[' from ToggleRail and types into the field.
        let sv = visual_cx.read_entity(&shell, |this, _| this.settings_view.clone());
        visual_cx.update(|window, cx| {
            sv.read(cx)
                .grpc_url_input
                .focus_handle(cx)
                .focus(window, cx);
        });
        draw_frames(visual_cx, 1);
        visual_cx.simulate_keystrokes("[");
        draw_frames(visual_cx, 1);
        visual_cx.read_entity(&shell, |this, cx| {
            assert!(this.settings().rail_collapsed);
            assert!(sv.read(cx).grpc_url_input.read(cx).value().contains('['));
        });

        // Navigating away from Settings restores Shell focus so '[' works again.
        visual_cx.dispatch_action(NavigateHome);
        draw_frames(visual_cx, 2);
        visual_cx.simulate_keystrokes("[");
        draw_frames(visual_cx, 2);
        visual_cx.read_entity(&shell, |this, _| {
            assert_eq!(this.route(), &AppRoute::Home);
            assert!(!this.settings().rail_collapsed);
        });

        // Opening Cmd+K via keystrokes renders an occluding backdrop over the rail.
        visual_cx.simulate_keystrokes("cmd-k");
        draw_frames(visual_cx, 2);
        visual_cx.read_entity(&shell, |this, _| assert!(this.is_search_open()));

        let nav_reviews_bounds = visual_cx
            .debug_bounds("nav-reviews")
            .expect("nav-reviews debug bounds");
        visual_cx.simulate_click(nav_reviews_bounds.center(), Modifiers::none());
        draw_frames(visual_cx, 2);
        visual_cx.read_entity(&shell, |this, _| {
            assert!(!this.is_search_open());
            assert_eq!(
                this.route(),
                &AppRoute::Home,
                "backdrop click must not leak to nav-reviews behind it"
            );
        });

        // Route shortcuts close CommandSearch cleanly.
        visual_cx.simulate_keystrokes("cmd-k");
        draw_frames(visual_cx, 1);
        visual_cx.dispatch_action(OpenSettings);
        draw_frames(visual_cx, 2);
        visual_cx.read_entity(&shell, |this, _| {
            assert!(!this.is_search_open());
            assert_eq!(this.route(), &AppRoute::Settings);
        });
    }

    #[gpui::test]
    fn settings_failed_save_preserves_endpoint_clear_token_server_switch_and_stale_meta(
        cx: &mut TestAppContext,
    ) {
        cx.executor().allow_parking();
        let srv_a = MockGrpcServer::start_with(MockServerConfig {
            version: "srv-a-1.0".to_string(),
            ..Default::default()
        });
        let srv_b = MockGrpcServer::start_with(MockServerConfig {
            version: "srv-b-2.0".to_string(),
            ..Default::default()
        });

        let dir = tempfile::tempdir().expect("create tempdir");
        let settings_path = dir.path().join("settings.json");
        let cli_a = dir.path().join("cli-a.json");
        let cli_b = dir.path().join("cli-b.json");
        std::fs::write(
            &cli_a,
            format!(
                r#"{{"grpc_url":"{}","token":"{TEST_BEARER_TOKEN}"}}"#,
                srv_a.grpc_url
            ),
        )
        .unwrap();
        std::fs::write(
            &cli_b,
            format!(
                r#"{{"grpc_url":"{}","token":"{TEST_BEARER_TOKEN}"}}"#,
                srv_b.grpc_url
            ),
        )
        .unwrap();

        let (shell, visual_cx) = open_shell(cx, DesktopSettings::default(), settings_path.clone());
        let sv = visual_cx.read_entity(&shell, |this, _| this.settings_view.clone());
        let search = visual_cx.read_entity(&shell, |this, _| this.command_search.clone());

        // Connect to Server A and type a query in CommandSearch.
        visual_cx.update(|window, cx| {
            sv.update(cx, |sv, cx| {
                sv.import_from_cli_paths(&[cli_a], window, cx);
                sv.test_and_save(window, cx);
            });
        });
        pump_until(visual_cx, "connected to srv-a", || {
            visual_cx.read_entity(&shell, |this, _| {
                matches!(
                    this.connection_state(),
                    ConnectionState::Connected(meta) if meta.version == "srv-a-1.0"
                )
            })
        });
        visual_cx.simulate_keystrokes("cmd-k");
        draw_frames(visual_cx, 1);
        visual_cx.simulate_input("reviews");
        draw_frames(visual_cx, 1);
        visual_cx.simulate_keystrokes("escape");
        draw_frames(visual_cx, 1);

        // Make settings_path unwritable (directory collision) while saving Server B.
        visual_cx.update_entity(&shell, |this, _| {
            this.settings_path = dir.path().to_path_buf();
        });
        visual_cx.update(|window, cx| {
            sv.update(cx, |sv, cx| {
                sv.import_from_cli_paths(std::slice::from_ref(&cli_b), window, cx);
                sv.test_and_save(window, cx);
            });
        });
        pump_until(visual_cx, "failed disk save settles", || {
            visual_cx.read_entity(&sv, |sv, _| matches!(sv.last_status, Some(Err(_))))
        });
        draw_frames(visual_cx, 2);
        visual_cx.read_entity(&shell, |this, _| {
            assert_eq!(this.settings().grpc_url, srv_a.grpc_url);
            assert!(matches!(
                this.connection_state(),
                ConnectionState::Connected(meta) if meta.version == "srv-a-1.0"
            ));
        });

        // Restore valid settings_path and switch to Server B; CommandSearch query must clear.
        visual_cx.update_entity(&shell, |this, _| {
            this.settings_path = settings_path;
        });
        visual_cx.update(|window, cx| {
            sv.update(cx, |sv, cx| sv.test_and_save(window, cx));
        });
        pump_until(visual_cx, "switched to srv-b", || {
            visual_cx.read_entity(&shell, |this, _| {
                matches!(
                    this.connection_state(),
                    ConnectionState::Connected(meta) if meta.version == "srv-b-2.0"
                )
            })
        });
        visual_cx.read_entity(&search, |s, cx| {
            assert!(s.query_input.read(cx).value().is_empty());
        });

        // Clear token resets connection and Keychain badge.
        visual_cx.update(|window, cx| {
            sv.update(cx, |sv, cx| sv.clear_token(window, cx));
        });
        pump_until(visual_cx, "clear_token disconnected", || {
            visual_cx.read_entity(&shell, |this, cx| {
                matches!(this.connection_state(), ConnectionState::Disconnected)
                    && !sv.read(cx).has_saved_token
            })
        });

        // In-flight GetMeta from Server C cannot overwrite a subsequent disconnect or switch.
        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let srv_c = MockGrpcServer::start_with(MockServerConfig {
            version: "srv-c-stale".to_string(),
            get_meta: MockGetMetaMode::HoldUntilNotified {
                entered: Arc::clone(&entered),
                release: Arc::clone(&release),
                stats: None,
            },
            ..Default::default()
        });
        let entered_flag = Arc::new(AtomicU32::new(0));
        let entered_flag_bg = Arc::clone(&entered_flag);
        let entered_bg = Arc::clone(&entered);
        visual_cx.update_entity(&shell, |this, cx| {
            assert!(this.connect_with_config(
                &ConnectionConfig {
                    grpc_url: srv_c.grpc_url.clone(),
                    token: TEST_BEARER_TOKEN.to_string(),
                },
                cx,
            ));
        });
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(entered_bg.notified());
            entered_flag_bg.store(1, Ordering::SeqCst);
        });
        pump_until(visual_cx, "srv-c GetMeta entered", || {
            entered_flag.load(Ordering::SeqCst) == 1
        });
        visual_cx.update(|window, cx| {
            shell.update(cx, |this, cx| {
                assert!(this.connect_with_config(
                    &ConnectionConfig {
                        grpc_url: srv_b.grpc_url.clone(),
                        token: TEST_BEARER_TOKEN.to_string(),
                    },
                    cx,
                ));
                let _ = window;
            });
        });
        pump_until(visual_cx, "switched past held srv-c to srv-b", || {
            visual_cx.read_entity(&shell, |this, _| {
                matches!(
                    this.connection_state(),
                    ConnectionState::Connected(meta) if meta.version == "srv-b-2.0"
                )
            })
        });
        release.notify_waiters();
        draw_frames(visual_cx, 4);
        visual_cx.read_entity(&shell, |this, _| {
            assert!(matches!(
                this.connection_state(),
                ConnectionState::Connected(meta) if meta.version == "srv-b-2.0"
            ));
        });

        // Invalid URL in connect_with_config surfaces ConnectionState::Failed rather than Disconnected.
        visual_cx.update_entity(&shell, |this, cx| {
            assert!(!this.connect_with_config(
                &ConnectionConfig {
                    grpc_url: "wss://invalid.example:443".to_string(),
                    token: TEST_BEARER_TOKEN.to_string(),
                },
                cx,
            ));
            assert!(matches!(
                this.connection_state(),
                ConnectionState::Failed(_)
            ));
        });
    }

    #[gpui::test]
    fn get_meta_retryable_failure_recovers_with_backoff_and_handles_absent_stats(
        cx: &mut TestAppContext,
    ) {
        cx.executor().allow_parking();
        let server = MockGrpcServer::start_with(MockServerConfig {
            version: "retry-ok-1.0".to_string(),
            get_meta: MockGetMetaMode::FailFirstNThenOk {
                remaining_failures: AtomicU32::new(1),
                stats: None,
            },
            ..Default::default()
        });
        let dir = tempfile::tempdir().expect("create tempdir");
        let (shell, visual_cx) = open_shell(
            cx,
            DesktopSettings::default(),
            dir.path().join("settings.json"),
        );

        visual_cx.update_entity(&shell, |this, cx| {
            this.meta_retry_backoff = Duration::from_millis(20);
            assert!(this.connect_with_config(
                &ConnectionConfig {
                    grpc_url: server.grpc_url.clone(),
                    token: TEST_BEARER_TOKEN.to_string(),
                },
                cx,
            ));
        });

        pump_until(
            visual_cx,
            "GetMeta transient retry enters Reconnecting",
            || {
                visual_cx.read_entity(&shell, |this, _| {
                    matches!(
                        this.connection_state(),
                        ConnectionState::Reconnecting { attempt: 1, .. }
                    )
                })
            },
        );
        visual_cx
            .executor()
            .advance_clock(Duration::from_millis(20));

        pump_until(visual_cx, "GetMeta transient retry recovers", || {
            visual_cx.read_entity(&shell, |this, _| {
                matches!(
                    this.connection_state(),
                    ConnectionState::Connected(meta) if meta.version == "retry-ok-1.0" && meta.stats.is_none()
                )
            })
        });
        draw_frames(visual_cx, 2);
    }

    #[gpui::test]
    fn editing_connection_cancels_keychain_boot_and_ignores_late_token(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().expect("create tempdir");
        let (shell, visual_cx) = open_shell(
            cx,
            DesktopSettings::default(),
            dir.path().join("settings.json"),
        );

        // Simulate an in-flight Keychain lookup task still awaiting completion.
        visual_cx.update_entity(&shell, |this, cx| {
            this.boot_task = Some(cx.spawn(async move |_, cx| {
                cx.background_executor()
                    .timer(Duration::from_secs(60))
                    .await;
            }));
        });

        let sv = visual_cx.read_entity(&shell, |this, _| {
            assert!(this.boot_task.is_some());
            this.settings_view.clone()
        });

        // Typing into token_input immediately cancels boot_task and guards late Keychain lookups.
        visual_cx.update(|window, cx| {
            sv.read(cx).token_input.focus_handle(cx).focus(window, cx);
        });
        visual_cx.simulate_input("user-typed-token");
        draw_frames(visual_cx, 1);

        visual_cx.update(|window, cx| {
            assert!(shell.read(cx).boot_task.is_none());
            sv.update(cx, |sv, cx| {
                assert!(sv.has_user_connection_edits());
                sv.set_token_from_keychain(Some("stale-keychain-token".to_string()), window, cx);
                assert_eq!(sv.token_input.read(cx).value().as_str(), "user-typed-token");
            });
        });
    }

    #[gpui::test]
    fn workspace_stream_snapshot_and_delta_updates_live_state_without_refresh_button(
        cx: &mut TestAppContext,
    ) {
        cx.executor().allow_parking();
        let server = MockGrpcServer::start_with(MockServerConfig {
            workspace_snapshot: Some(pb::WorkspaceSnapshot {
                seq: 1,
                reviews: vec![pb::ReviewSummary {
                    review: Some(pb::Review {
                        id: "rev-live-1".to_string(),
                        project: "krakozhia".to_string(),
                        title: "Stream-driven dashboard".to_string(),
                        branch: "feat/dashboard".to_string(),
                        status: pb::ReviewStatus::Open as i32,
                        current_revision: 1,
                        ..Default::default()
                    }),
                    file_count: 4,
                    added_lines: 120,
                    deleted_lines: 20,
                    ..Default::default()
                }],
                stats: Some(pb::StoreStats { reviews: 1 }),
                ..Default::default()
            }),
            ..Default::default()
        });
        let dir = tempfile::tempdir().expect("create tempdir");
        let (shell, visual_cx) = open_shell(
            cx,
            DesktopSettings::default(),
            dir.path().join("settings.json"),
        );

        visual_cx.update_entity(&shell, |this, cx| {
            assert!(this.connect_with_config(
                &ConnectionConfig {
                    grpc_url: server.grpc_url.clone(),
                    token: TEST_BEARER_TOKEN.to_string(),
                },
                cx,
            ));
        });

        pump_until(
            visual_cx,
            "connected and initial WorkspaceSnapshot applied",
            || {
                visual_cx.read_entity(&shell, |this, cx| {
                    let ws = &this.workspace_store.read(cx).state;
                    matches!(this.connection_state(), ConnectionState::Connected(_))
                        && ws.has_snapshot
                        && matches!(
                            ws.stream_status,
                            WorkspaceStreamStatus::Live { last_seq: 1 }
                        )
                })
            },
        );
        visual_cx.dispatch_action(NavigateHome);
        draw_frames(visual_cx, 2);

        visual_cx.read_entity(&shell, |this, cx| {
            let ws = &this.workspace_store.read(cx).state;
            assert_eq!(ws.reviews.len(), 1);
            assert_eq!(ws.stats.as_ref().map(|s| s.reviews), Some(1));
        });
        assert!(
            visual_cx.debug_bounds("home-refresh-meta").is_none(),
            "Dashboard must not render manual Refresh button"
        );
        assert!(
            visual_cx.debug_bounds("dashboard-open-search").is_some(),
            "Dashboard header must render Search Cmd+K button"
        );

        server.push_workspace_delta(pb::WorkspaceDelta {
            seq: 2,
            change: Some(pb::workspace_delta::Change::StatsUpdated(pb::StoreStats {
                reviews: 2,
            })),
        });

        pump_until(visual_cx, "workspace delta updates stats live", || {
            visual_cx.read_entity(&shell, |this, cx| {
                let ws = &this.workspace_store.read(cx).state;
                ws.last_seq == 2 && ws.stats.as_ref().map(|s| s.reviews) == Some(2)
            })
        });
    }

    #[gpui::test]
    fn nav_history_back_and_forward_traverses_routes_via_actions(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().expect("create tempdir");
        let (shell, visual_cx) = open_shell(
            cx,
            DesktopSettings::default(),
            dir.path().join("settings.json"),
        );

        visual_cx.dispatch_action(NavigateHome);
        visual_cx.dispatch_action(NavigateReviews);
        visual_cx.dispatch_action(NavigatePrompts);
        draw_frames(visual_cx, 2);
        visual_cx.read_entity(&shell, |this, _| {
            assert_eq!(this.route(), &AppRoute::Prompts);
        });

        visual_cx.dispatch_action(NavigateBack);
        draw_frames(visual_cx, 1);
        visual_cx.read_entity(&shell, |this, _| {
            assert_eq!(this.route(), &AppRoute::Reviews);
        });

        visual_cx.dispatch_action(NavigateBack);
        draw_frames(visual_cx, 1);
        visual_cx.read_entity(&shell, |this, _| {
            assert_eq!(this.route(), &AppRoute::Home);
        });

        visual_cx.dispatch_action(NavigateForward);
        draw_frames(visual_cx, 1);
        visual_cx.read_entity(&shell, |this, _| {
            assert_eq!(this.route(), &AppRoute::Reviews);
        });

        // Navigating to a new route clears forward history.
        visual_cx.dispatch_action(OpenSettings);
        visual_cx.dispatch_action(NavigateForward);
        draw_frames(visual_cx, 1);
        visual_cx.read_entity(&shell, |this, _| {
            assert_eq!(this.route(), &AppRoute::Settings);
        });
    }

    #[gpui::test]
    fn command_search_local_quick_jumps_and_palette_actions_execute_locally(
        cx: &mut TestAppContext,
    ) {
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().expect("create tempdir");
        let (shell, visual_cx) = open_shell(
            cx,
            DesktopSettings::default(),
            dir.path().join("settings.json"),
        );

        visual_cx.dispatch_action(NavigateHome);
        draw_frames(visual_cx, 2);

        // Open Cmd+K with empty query, pick Reviews via down+enter.
        visual_cx.simulate_keystrokes("cmd-k");
        draw_frames(visual_cx, 1);
        visual_cx.simulate_keystrokes("down enter");
        draw_frames(visual_cx, 2);
        visual_cx.read_entity(&shell, |this, _| {
            assert!(!this.is_search_open());
            assert_eq!(this.route(), &AppRoute::Reviews);
            assert!(!this.settings().rail_collapsed);
        });

        // Open Cmd+K from Reviews, press Enter immediately on Dashboard (item #0).
        visual_cx.simulate_keystrokes("cmd-k");
        draw_frames(visual_cx, 1);
        visual_cx.simulate_keystrokes("enter");
        draw_frames(visual_cx, 2);
        visual_cx.read_entity(&shell, |this, _| {
            assert!(!this.is_search_open());
            assert_eq!(this.route(), &AppRoute::Home);
        });

        // Type a local command query while disconnected, press Down to target local row, and Enter before debounce completes.
        visual_cx.simulate_keystrokes("cmd-k");
        draw_frames(visual_cx, 1);
        visual_cx.simulate_input("toggle sidebar");
        draw_frames(visual_cx, 1);
        visual_cx.simulate_keystrokes("down enter");
        draw_frames(visual_cx, 2);
        visual_cx.read_entity(&shell, |this, _| {
            assert!(!this.is_search_open());
            assert!(this.settings().rail_collapsed);
            assert_eq!(this.settings().theme, ThemePreference::System);
        });

        // Type "cycle theme", trigger offline search error, then press Enter directly on the surviving local command.
        visual_cx.simulate_keystrokes("cmd-k");
        draw_frames(visual_cx, 1);
        let search = visual_cx.read_entity(&shell, |this, _| this.command_search.clone());
        visual_cx.update(|window, cx| {
            search.update(cx, |s, cx| {
                s.query_input.update(cx, |input, cx| {
                    input.set_value("", window, cx);
                });
            });
        });
        draw_frames(visual_cx, 1);
        visual_cx.simulate_input("cycle theme");
        draw_frames(visual_cx, 1);
        visual_cx.simulate_keystrokes("enter");
        draw_frames(visual_cx, 2);
        visual_cx.read_entity(&shell, |this, _| {
            assert!(!this.is_search_open());
            assert_eq!(this.settings().theme, ThemePreference::Dark);
        });
    }

    #[gpui::test]
    fn detail_history_navigation_closes_command_search_overlay(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().expect("create tempdir");
        let (shell, visual_cx) = open_shell(
            cx,
            DesktopSettings::default(),
            dir.path().join("settings.json"),
        );

        visual_cx.update(|window, cx| {
            shell.update(cx, |this, cx| {
                this.navigate_confirmed(
                    AppRoute::ReviewDetail {
                        id: "rev_search_close".to_string(),
                    },
                    window,
                    cx,
                );
                let detail = this.review_detail.clone().expect("review detail mounted");
                detail.update(cx, |d, cx| {
                    d.set_tab(crate::ui::review::ReviewTab::Findings, window, cx);
                });
                this.open_command_search(window, cx);
                assert!(this.is_search_open());
                this.navigate_back(window, cx);
            });
        });
        draw_frames(visual_cx, 2);

        visual_cx.read_entity(&shell, |this, cx| {
            assert!(
                !this.is_search_open(),
                "intra-view NavigateBack must close open CommandSearch overlay"
            );
            let detail = this.review_detail.as_ref().expect("review detail");
            assert_eq!(
                detail.read(cx).active_tab,
                crate::ui::review::ReviewTab::Changes
            );
        });
    }
}
