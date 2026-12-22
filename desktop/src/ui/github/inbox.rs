use std::collections::BTreeSet;
use std::rc::Rc;
use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    Anchor, AnyElement, AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _,
    IntoElement, ListAlignment, ListState, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window, div, list, px,
};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::notification::NotificationType;
use gpui_component::scroll::{Scrollbar, ScrollbarMode};
use gpui_component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};
use gpui_kit_assets::IconName;

use crate::api::{
    GitHubEventKind, GitHubEventRecord, GitHubEventSubscription, GitHubItemRecord,
    GitHubListFilter, GitHubRepoItem, GitHubWatchFilter, GrpcClient, StreamEvent,
    relative_time_label,
};
use crate::state::{AppRoute, WorkspaceStore, WorkspaceStoreGlobal};
use crate::theme::{MONO_FONT, ThemePalette};
use crate::ui::kit::{
    ActionButtonSpec, ActionSize, ActionVariant, DropdownButtonSpec, Metrics, PopoverRowIdMode,
    PopoverWidth, SearchablePopoverSpec, SegmentOption, SelectMenuOption, SelectMenuSpec,
    action_button, empty_state, error_panel, neutral_badge, pane_header, searchable_popover,
    segmented_control, select_menu, status_pill, surface_card, tone_badge,
};
use crate::ui::knowledge::{VirtualizedListSync, VirtualizedListSyncRequest};
use crate::ui::push_toast;
use crate::ui::review::badges::now_unix_secs;
use crate::ui::review::valid_http_url;

use super::{
    format_pr_branch_label, github_checks_badge, github_item_icon, github_item_state_style,
    github_review_decision_style, render_checks_pill, render_external_link_icon,
};

const GITHUB_LIST_LIMIT: i32 = 200;
const LIST_OVERDRAW_PX: f32 = 400.;
const QUERY_DEBOUNCE: Duration = Duration::from_millis(180);
const LIVE_RELOAD_DEBOUNCE: Duration = Duration::from_millis(150);
const ROW_HEIGHT_HINT_PX: f32 = 76.;

/// Top-level tab selection inside `GitHubView`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum GitHubTab {
    #[default]
    PullRequests,
    Issues,
    Repositories,
}

impl GitHubTab {
    const ALL: [Self; 3] = [Self::PullRequests, Self::Issues, Self::Repositories];

    fn label(self) -> &'static str {
        match self {
            Self::PullRequests => "Pull Requests",
            Self::Issues => "Issues",
            Self::Repositories => "Repositories",
        }
    }

    fn kind_filter(self) -> &'static str {
        match self {
            Self::PullRequests => "pr",
            Self::Issues => "issue",
            Self::Repositories => "",
        }
    }

    fn index(self) -> usize {
        match self {
            Self::PullRequests => 0,
            Self::Issues => 1,
            Self::Repositories => 2,
        }
    }

    fn from_index(index: usize) -> Self {
        Self::ALL.get(index).copied().unwrap_or(Self::PullRequests)
    }
}

/// State filter options for GitHub pull requests and issues.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum GitHubItemStateFilter {
    #[default]
    Open,
    Draft,
    Merged,
    Closed,
    All,
}

impl GitHubItemStateFilter {
    const ALL: [Self; 5] = [
        Self::Open,
        Self::Draft,
        Self::Merged,
        Self::Closed,
        Self::All,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Open => "Open",
            Self::Draft => "Draft",
            Self::Merged => "Merged",
            Self::Closed => "Closed",
            Self::All => "All",
        }
    }

    fn api_value(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Draft => "draft",
            Self::Merged => "merged",
            Self::Closed => "closed",
            Self::All => "all",
        }
    }
}

/// Events emitted from `GitHubView` to `AppShell`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitHubViewEvent {
    Navigate(AppRoute),
}

impl EventEmitter<GitHubViewEvent> for GitHubView {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GitHubListRow {
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct GitHubRowSlot {
    key: String,
    source_ix: usize,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct WebhookHealthSnapshot {
    enabled: bool,
    last_webhook_at: Option<i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct ScopeFilterArgs {
    owner: String,
    repo_full_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ScopeOptionKind {
    Owner(String),
    Repo(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ScopeOptionEntry {
    kind: ScopeOptionKind,
    label: String,
    detail: &'static str,
    selected: bool,
}

fn read_webhook_health(
    store: Option<&Entity<WorkspaceStore>>,
    cx: &gpui::App,
) -> WebhookHealthSnapshot {
    let Some(store) = store else {
        return WebhookHealthSnapshot::default();
    };
    match store.read(cx).state.health.as_ref() {
        Some(h) => WebhookHealthSnapshot {
            enabled: h.github_webhook_enabled,
            last_webhook_at: h.last_github_webhook_at,
        },
        None => WebhookHealthSnapshot::default(),
    }
}

fn compute_scope_args(
    selected_owners: &BTreeSet<String>,
    selected_repos: &BTreeSet<String>,
) -> ScopeFilterArgs {
    if selected_repos.len() == 1 && selected_owners.is_empty() {
        return ScopeFilterArgs {
            owner: String::new(),
            repo_full_name: selected_repos.iter().next().cloned().unwrap_or_default(),
        };
    }
    if selected_owners.len() == 1 && selected_repos.is_empty() {
        return ScopeFilterArgs {
            owner: selected_owners.iter().next().cloned().unwrap_or_default(),
            repo_full_name: String::new(),
        };
    }
    if !selected_repos.is_empty() {
        let mut owners = BTreeSet::new();
        for repo in selected_repos {
            if let Some((owner, _)) = repo.split_once('/') {
                owners.insert(owner.to_ascii_lowercase());
            }
        }
        if owners.len() == 1 {
            let repo_owner = owners.into_iter().next().unwrap_or_default();
            if selected_owners.is_empty()
                || (selected_owners.len() == 1
                    && selected_owners
                        .iter()
                        .next()
                        .is_some_and(|o| o.eq_ignore_ascii_case(&repo_owner)))
            {
                return ScopeFilterArgs {
                    owner: repo_owner,
                    repo_full_name: String::new(),
                };
            }
        }
    }
    ScopeFilterArgs::default()
}

fn matches_scope_filter(
    owner: &str,
    repo_full_name: &str,
    selected_owners: &BTreeSet<String>,
    selected_repos: &BTreeSet<String>,
) -> bool {
    if selected_owners.is_empty() && selected_repos.is_empty() {
        return true;
    }
    selected_owners
        .iter()
        .any(|o| o.eq_ignore_ascii_case(owner))
        || selected_repos
            .iter()
            .any(|r| r.eq_ignore_ascii_case(repo_full_name))
}

fn scope_trigger_label(
    selected_owners: &BTreeSet<String>,
    selected_repos: &BTreeSet<String>,
) -> String {
    let total = selected_owners.len() + selected_repos.len();
    match total {
        0 => "All repos".to_string(),
        1 => selected_repos
            .iter()
            .next()
            .or_else(|| selected_owners.iter().next())
            .cloned()
            .unwrap_or_default(),
        n => format!("{n} selected"),
    }
}

/// Singleton workspace view for synced GitHub pull requests, issues, and repositories.
pub struct GitHubView {
    active_tab: GitHubTab,
    state_filter: GitHubItemStateFilter,
    selected_owners: BTreeSet<String>,
    selected_repos: BTreeSet<String>,
    query: String,
    pub(crate) query_input: Entity<InputState>,
    repos: Vec<GitHubRepoItem>,
    items: Vec<GitHubItemRecord>,
    items_truncated: bool,
    visible_rows: Vec<GitHubRowSlot>,
    list_state: ListState,
    list_sync: VirtualizedListSync<GitHubListRow>,
    loading: bool,
    syncing: bool,
    error: Option<String>,
    connected: bool,
    is_active: bool,
    stale: bool,
    pending_scroll_to_top: bool,
    pending_reload_repos: bool,
    pending_reload_items: bool,
    stream_had_connected: bool,
    load_generation: u64,
    repos_generation: u64,
    connection_generation: u64,
    last_webhook_health: WebhookHealthSnapshot,
    workspace_store: Option<Entity<WorkspaceStore>>,
    watch_subscription: Option<GitHubEventSubscription>,
    watch_pump_task: Option<Task<()>>,
    query_debounce_task: Option<Task<()>>,
    live_reload_task: Option<Task<()>>,
    load_task: Option<Task<()>>,
    repos_task: Option<Task<()>>,
    sync_task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl GitHubView {
    /// Initializes the GitHub inbox view, search input, and webhook health observation.
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let query_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Search PRs, issues, or repos...")
                .clean_on_escape()
        });
        let query_sub = cx.subscribe(
            &query_input,
            |this, _, event: &InputEvent, cx| match event {
                InputEvent::PressEnter { .. } => this.apply_query_immediately(cx),
                InputEvent::Change => this.on_query_changed(cx),
                _ => {}
            },
        );
        let workspace_store = cx.try_global::<WorkspaceStoreGlobal>().map(|g| g.0.clone());
        let last_webhook_health = read_webhook_health(workspace_store.as_ref(), cx);
        let mut subscriptions = vec![query_sub];
        if let Some(ws) = &workspace_store {
            subscriptions.push(cx.observe(ws, |this, ws, cx| {
                let next = read_webhook_health(Some(&ws), cx);
                if next != this.last_webhook_health {
                    this.last_webhook_health = next;
                    cx.notify();
                }
            }));
        }

        Self {
            active_tab: GitHubTab::PullRequests,
            state_filter: GitHubItemStateFilter::Open,
            selected_owners: BTreeSet::new(),
            selected_repos: BTreeSet::new(),
            query: String::new(),
            query_input,
            repos: Vec::new(),
            items: Vec::new(),
            items_truncated: false,
            visible_rows: Vec::new(),
            list_state: ListState::new(0, ListAlignment::Top, px(LIST_OVERDRAW_PX)),
            list_sync: VirtualizedListSync::new(px(ROW_HEIGHT_HINT_PX)),
            loading: false,
            syncing: false,
            error: None,
            connected: false,
            is_active: false,
            stale: false,
            pending_scroll_to_top: false,
            pending_reload_repos: false,
            pending_reload_items: false,
            stream_had_connected: false,
            load_generation: 0,
            repos_generation: 0,
            connection_generation: 0,
            last_webhook_health,
            workspace_store,
            watch_subscription: None,
            watch_pump_task: None,
            query_debounce_task: None,
            live_reload_task: None,
            load_task: None,
            repos_task: None,
            sync_task: None,
            _subscriptions: subscriptions,
        }
    }

    /// Returns the currently loaded GitHub items.
    pub fn items(&self) -> &[GitHubItemRecord] {
        &self.items
    }

    /// Returns the currently loaded GitHub repositories.
    pub fn repos(&self) -> &[GitHubRepoItem] {
        &self.repos
    }

    /// Updates connection availability and starts or stops live streaming accordingly.
    pub fn set_connected(&mut self, connected: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.connected == connected {
            return;
        }
        self.connected = connected;
        if !connected {
            self.stop_live_and_tasks();
            self.loading = false;
            self.syncing = false;
            cx.notify();
            return;
        }
        if self.is_active {
            self.start_watch_stream(window, cx);
            if self.items.is_empty() || self.repos.is_empty() || self.stale || self.error.is_some()
            {
                self.stale = false;
                self.reload(window, cx);
            }
        } else {
            self.stale = true;
        }
    }

    /// Clears cached rows, filters, and active streams for a fresh connection.
    pub fn reset_for_connection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.reset_with_connection(self.connected, true, window, cx);
    }

    pub(crate) fn reset_with_connection(
        &mut self,
        connected: bool,
        clear_filters: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.stop_live_and_tasks();
        self.connected = connected;
        self.items.clear();
        self.items_truncated = false;
        self.repos.clear();
        self.visible_rows.clear();
        self.loading = false;
        self.syncing = false;
        self.error = None;
        self.stale = connected && !self.is_active;
        self.pending_reload_repos = false;
        self.pending_reload_items = false;
        self.stream_had_connected = false;
        self.last_webhook_health = read_webhook_health(self.workspace_store.as_ref(), cx);
        if clear_filters {
            self.selected_owners.clear();
            self.selected_repos.clear();
            self.query.clear();
            self.query_input
                .update(cx, |input, cx| input.set_value("", window, cx));
        }
        self.rebuild_visible_rows();
        if connected && self.is_active {
            self.pending_scroll_to_top = true;
            self.start_watch_stream(window, cx);
            self.reload(window, cx);
        } else {
            self.pending_scroll_to_top = false;
            self.sync_list_rows_with_scroll(true);
            cx.notify();
        }
    }

    /// Drops active RPCs and stream subscriptions without requiring a window reference.
    pub fn disconnect_for_connection(&mut self, cx: &mut Context<Self>) {
        self.stop_live_and_tasks();
        self.loading = false;
        self.syncing = false;
        self.connected = false;
        self.pending_scroll_to_top = false;
        cx.notify();
    }

    /// Tracks active route state so streams and reloads only run while the view is visible.
    pub fn set_active(&mut self, active: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_active == active {
            return;
        }
        self.is_active = active;
        if !active {
            let dropped_live = self.watch_subscription.is_some() || self.live_reload_task.is_some();
            self.watch_pump_task = None;
            self.watch_subscription = None;
            self.query_debounce_task = None;
            self.live_reload_task = None;
            self.pending_reload_repos = false;
            self.pending_reload_items = false;
            if self.connected || dropped_live {
                self.stale = true;
            }
            return;
        }
        if self.connected {
            self.start_watch_stream(window, cx);
            if (self.items.is_empty() && self.active_tab != GitHubTab::Repositories)
                || self.repos.is_empty()
                || self.stale
                || self.error.is_some()
            {
                self.stale = false;
                self.reload(window, cx);
            }
        }
    }

    /// Reloads repositories and active tab items immediately when connected.
    pub fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.connected {
            return;
        }
        if self.is_active && self.watch_subscription.is_none() {
            self.start_watch_stream(window, cx);
        }
        self.fetch_repos(cx);
        if self.active_tab != GitHubTab::Repositories {
            self.fetch_items(self.items.is_empty(), cx);
        }
    }

    /// Reloads active data after connection recovery when missing, stale, or errored.
    pub fn reload_if_needed_on_recovery(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.connected = true;
        if self.is_active {
            if self.watch_subscription.is_none() {
                self.start_watch_stream(window, cx);
            }
            if self.load_task.is_none()
                && (self.error.is_some()
                    || self.stale
                    || self.repos.is_empty()
                    || (self.active_tab != GitHubTab::Repositories && self.items.is_empty()))
            {
                self.stale = false;
                self.reload(window, cx);
            }
        }
    }

    /// Switches between Pull Requests, Issues, and Repositories tabs.
    pub fn set_tab(&mut self, tab: GitHubTab, _window: &mut Window, cx: &mut Context<Self>) {
        if self.active_tab == tab {
            return;
        }
        self.active_tab = tab;
        self.error = None;
        self.query_debounce_task = None;
        self.pending_scroll_to_top = true;
        self.items_truncated = false;
        if !self.connected {
            self.loading = false;
            self.items.clear();
            self.rebuild_visible_rows();
            self.sync_list_rows_with_scroll(true);
            cx.notify();
            return;
        }
        match tab {
            GitHubTab::Repositories => {
                self.load_generation = self.load_generation.wrapping_add(1);
                self.load_task = None;
                self.loading = false;
                self.items.clear();
                self.rebuild_visible_rows();
                self.sync_list_rows_with_scroll(true);
                self.fetch_repos(cx);
            }
            GitHubTab::PullRequests | GitHubTab::Issues => {
                self.items.clear();
                self.rebuild_visible_rows();
                self.sync_list_rows_with_scroll(true);
                self.fetch_items(true, cx);
            }
        }
        cx.notify();
    }

    /// Updates the item state filter (`Open`, `Draft`, `Merged`, `Closed`, `All`).
    pub fn set_state_filter(
        &mut self,
        filter: GitHubItemStateFilter,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.state_filter == filter {
            return;
        }
        self.state_filter = filter;
        self.reload_active_from_top(true, cx);
    }

    /// Triggers manual repository synchronization via `KnowledgeService.SyncGitHub`.
    pub fn sync_now(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.connected || self.syncing {
            return;
        }
        self.syncing = true;
        let conn_gen = self.connection_generation;
        let call = cx.read_global::<GrpcClient, _>(|client, _| client.sync_github());
        self.sync_task = Some(cx.spawn_in(window, async move |view, cx| {
            let outcome = call.recv().await;
            let _ = view.update_in(cx, |this, window, cx| {
                if this.connection_generation != conn_gen {
                    return;
                }
                this.syncing = false;
                this.sync_task = None;
                match outcome {
                    Ok(res) => {
                        let msg = if res.errors.is_empty() {
                            format!(
                                "Synced {} repos ({} updated)",
                                res.repos_scanned, res.items_changed
                            )
                        } else {
                            format!(
                                "Synced {} repos with {} errors",
                                res.repos_scanned,
                                res.errors.len()
                            )
                        };
                        let kind = if res.errors.is_empty() {
                            NotificationType::Success
                        } else {
                            NotificationType::Warning
                        };
                        push_toast(window, kind, msg, cx);
                        if this.is_active {
                            this.reload(window, cx);
                        } else {
                            this.stale = true;
                        }
                    }
                    Err(err) => {
                        push_toast(window, NotificationType::Error, err.to_string(), cx);
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn stop_live_and_tasks(&mut self) {
        self.load_generation = self.load_generation.wrapping_add(1);
        self.repos_generation = self.repos_generation.wrapping_add(1);
        self.connection_generation = self.connection_generation.wrapping_add(1);
        self.watch_pump_task = None;
        self.watch_subscription = None;
        self.query_debounce_task = None;
        self.live_reload_task = None;
        self.load_task = None;
        self.repos_task = None;
        self.sync_task = None;
        self.pending_reload_repos = false;
        self.pending_reload_items = false;
    }

    fn start_watch_stream(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.watch_pump_task = None;
        self.watch_subscription = None;
        self.stream_had_connected = false;
        if !self.connected || !self.is_active {
            return;
        }
        let sub = cx.read_global::<GrpcClient, _>(|client, _| {
            client.watch_github_events(GitHubWatchFilter::default())
        });
        let rx = sub.receiver.clone();
        let conn_gen = self.connection_generation;
        self.watch_subscription = Some(sub);
        self.watch_pump_task = Some(cx.spawn_in(window, async move |view, cx| {
            while let Ok(stream_ev) = rx.recv().await {
                let res = view.update_in(cx, |this, window, cx| {
                    if this.connection_generation != conn_gen || !this.connected || !this.is_active
                    {
                        return;
                    }
                    this.handle_watch_event(stream_ev, window, cx);
                });
                if res.is_err() {
                    break;
                }
            }
        }));
    }

    fn handle_watch_event(
        &mut self,
        stream_ev: StreamEvent<GitHubEventRecord>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match stream_ev {
            StreamEvent::Connected => {
                if self.stream_had_connected {
                    self.live_reload_task = None;
                    self.pending_reload_repos = false;
                    self.pending_reload_items = false;
                    self.reload(window, cx);
                } else {
                    self.stream_had_connected = true;
                }
            }
            StreamEvent::Reconnecting { .. } => {}
            StreamEvent::Failed(err) => {
                self.watch_subscription = None;
                self.watch_pump_task = None;
                self.error = Some(err.to_string());
                self.sync_list_rows();
                cx.notify();
            }
            StreamEvent::Item(ev) => match ev.kind {
                GitHubEventKind::Connected | GitHubEventKind::Unspecified => {}
                GitHubEventKind::ItemDeleted => {
                    self.remove_item_immediately(&ev.item_id, cx);
                }
                GitHubEventKind::ItemUpdated if ev.deleted => {
                    self.remove_item_immediately(&ev.item_id, cx);
                }
                GitHubEventKind::ResyncRequired => {
                    self.live_reload_task = None;
                    self.pending_reload_repos = false;
                    self.pending_reload_items = false;
                    self.reload(window, cx);
                }
                GitHubEventKind::RepoUpdated | GitHubEventKind::Reconciled => {
                    self.pending_reload_repos = true;
                    self.pending_reload_items = true;
                    self.schedule_live_reload(cx);
                }
                GitHubEventKind::ItemUpdated
                | GitHubEventKind::CommentUpdated
                | GitHubEventKind::CommentDeleted
                | GitHubEventKind::ChecksUpdated => {
                    self.pending_reload_items = true;
                    self.schedule_live_reload(cx);
                }
            },
        }
    }

    fn remove_item_immediately(&mut self, item_id: &str, cx: &mut Context<Self>) {
        if item_id.is_empty() {
            return;
        }
        let before = self.items.len();
        self.items.retain(|it| it.id != item_id);
        if self.items.len() != before {
            self.rebuild_visible_rows();
            self.sync_list_rows();
            cx.notify();
        }
        self.pending_reload_repos = true;
        if self.items_truncated {
            self.pending_reload_items = true;
        }
        self.schedule_live_reload(cx);
    }

    fn schedule_live_reload(&mut self, cx: &mut Context<Self>) {
        if !self.connected || !self.is_active {
            return;
        }
        let conn_gen = self.connection_generation;
        self.live_reload_task = Some(cx.spawn(async move |view, cx| {
            cx.background_executor().timer(LIVE_RELOAD_DEBOUNCE).await;
            let _ = view.update(cx, |this, cx| {
                if this.connection_generation != conn_gen || !this.connected || !this.is_active {
                    return;
                }
                this.live_reload_task = None;
                let reload_repos = std::mem::take(&mut this.pending_reload_repos);
                let reload_items = std::mem::take(&mut this.pending_reload_items);
                if reload_repos || this.active_tab == GitHubTab::Repositories {
                    this.fetch_repos(cx);
                }
                if reload_items && this.active_tab != GitHubTab::Repositories {
                    this.fetch_items(false, cx);
                }
            });
        }));
    }

    fn reload_active_from_top(&mut self, show_spinner: bool, cx: &mut Context<Self>) {
        self.pending_scroll_to_top = true;
        if !self.connected {
            self.rebuild_visible_rows();
            self.sync_list_rows_with_scroll(true);
            cx.notify();
            return;
        }
        match self.active_tab {
            GitHubTab::Repositories => self.fetch_repos(cx),
            GitHubTab::PullRequests | GitHubTab::Issues => self.fetch_items(show_spinner, cx),
        }
    }

    fn fetch_repos(&mut self, cx: &mut Context<Self>) {
        if !self.connected {
            return;
        }
        self.repos_generation = self.repos_generation.wrapping_add(1);
        let repos_gen = self.repos_generation;
        let conn_gen = self.connection_generation;
        let call = cx.read_global::<GrpcClient, _>(|client, _| {
            client.list_github_repos(GitHubListFilter {
                include_archived: false,
                ..Default::default()
            })
        });
        self.repos_task = Some(cx.spawn(async move |view, cx| {
            let outcome = call.recv().await;
            let _ = view.update(cx, |this, cx| {
                if this.connection_generation != conn_gen || this.repos_generation != repos_gen {
                    return;
                }
                this.repos_task = None;
                match outcome {
                    Ok(repos) => {
                        this.repos = repos;
                        if this.active_tab == GitHubTab::Repositories {
                            let force_top = std::mem::take(&mut this.pending_scroll_to_top);
                            this.error = None;
                            this.rebuild_visible_rows();
                            let changed = this.sync_list_rows_with_scroll(force_top);
                            if !changed {
                                this.list_state.remeasure();
                            }
                        }
                    }
                    Err(err) => {
                        if this.active_tab == GitHubTab::Repositories {
                            this.error = Some(err.to_string());
                            this.sync_list_rows();
                        }
                    }
                }
                cx.notify();
            });
        }));
    }

    fn fetch_items(&mut self, show_spinner: bool, cx: &mut Context<Self>) {
        if !self.connected || self.active_tab == GitHubTab::Repositories {
            return;
        }
        self.load_generation = self.load_generation.wrapping_add(1);
        let load_gen = self.load_generation;
        let conn_gen = self.connection_generation;
        if show_spinner && self.items.is_empty() {
            self.loading = true;
        }
        self.error = None;

        let scope = compute_scope_args(&self.selected_owners, &self.selected_repos);
        let filter = GitHubListFilter {
            owner: scope.owner,
            repo_full_name: scope.repo_full_name,
            kind: self.active_tab.kind_filter().to_string(),
            state: self.state_filter.api_value().to_string(),
            query: self.query.clone(),
            limit: GITHUB_LIST_LIMIT,
            ..Default::default()
        };
        let call = cx.read_global::<GrpcClient, _>(|client, _| client.list_github_items(filter));
        self.load_task = Some(cx.spawn(async move |view, cx| {
            let outcome = call.recv().await;
            let _ = view.update(cx, |this, cx| {
                if this.connection_generation != conn_gen || this.load_generation != load_gen {
                    return;
                }
                this.loading = false;
                this.load_task = None;
                let force_top = std::mem::take(&mut this.pending_scroll_to_top);
                match outcome {
                    Ok(page) => {
                        this.items_truncated = !page.next_cursor.is_empty();
                        this.items = page.items;
                        this.stale = !(this.is_active && this.watch_subscription.is_some());
                        this.error = None;
                        this.rebuild_visible_rows();
                        let changed = this.sync_list_rows_with_scroll(force_top);
                        if !changed {
                            this.list_state.remeasure();
                        }
                    }
                    Err(err) => {
                        this.items_truncated = false;
                        this.error = Some(err.to_string());
                        this.sync_list_rows_with_scroll(force_top);
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn on_query_changed(&mut self, cx: &mut Context<Self>) {
        let next = self.query_input.read(cx).value().trim().to_string();
        if self.query == next {
            return;
        }
        self.query = next;
        if self.active_tab == GitHubTab::Repositories {
            self.rebuild_visible_rows();
            self.sync_list_rows_with_scroll(true);
            cx.notify();
            return;
        }
        if !self.connected {
            cx.notify();
            return;
        }
        let conn_gen = self.connection_generation;
        self.query_debounce_task = Some(cx.spawn(async move |view, cx| {
            cx.background_executor().timer(QUERY_DEBOUNCE).await;
            let _ = view.update(cx, |this, cx| {
                if this.connection_generation != conn_gen || !this.is_active {
                    return;
                }
                this.query_debounce_task = None;
                this.reload_active_from_top(false, cx);
            });
        }));
        cx.notify();
    }

    fn apply_query_immediately(&mut self, cx: &mut Context<Self>) {
        self.query_debounce_task = None;
        self.query = self.query_input.read(cx).value().trim().to_string();
        if self.active_tab == GitHubTab::Repositories {
            self.rebuild_visible_rows();
            self.sync_list_rows_with_scroll(true);
            cx.notify();
            return;
        }
        self.reload_active_from_top(true, cx);
    }

    fn clear_filters(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.query_debounce_task = None;
        self.selected_owners.clear();
        self.selected_repos.clear();
        self.state_filter = GitHubItemStateFilter::Open;
        self.query.clear();
        self.query_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.reload_active_from_top(true, cx);
    }

    fn toggle_scope_option(&mut self, kind: ScopeOptionKind, cx: &mut Context<Self>) {
        match kind {
            ScopeOptionKind::Owner(owner) => {
                if !self.selected_owners.remove(&owner) {
                    self.selected_owners.insert(owner);
                }
            }
            ScopeOptionKind::Repo(repo) => {
                if !self.selected_repos.remove(&repo) {
                    self.selected_repos.insert(repo);
                }
            }
        }
        if self.active_tab == GitHubTab::Repositories {
            self.rebuild_visible_rows();
            self.sync_list_rows_with_scroll(true);
            cx.notify();
        } else {
            self.reload_active_from_top(false, cx);
        }
    }

    fn scope_options(&self) -> Vec<ScopeOptionEntry> {
        let mut owners = BTreeSet::new();
        let mut repos = BTreeSet::new();
        for repo in &self.repos {
            if !repo.owner.trim().is_empty() {
                owners.insert(repo.owner.trim().to_string());
            }
            if !repo.full_name.trim().is_empty() {
                repos.insert(repo.full_name.trim().to_string());
            }
        }
        for owner in &self.selected_owners {
            owners.insert(owner.clone());
        }
        for repo in &self.selected_repos {
            repos.insert(repo.clone());
        }

        let mut out = Vec::with_capacity(owners.len() + repos.len());
        for owner in owners {
            let selected = self.selected_owners.contains(&owner);
            out.push(ScopeOptionEntry {
                kind: ScopeOptionKind::Owner(owner.clone()),
                label: owner,
                detail: "owner",
                selected,
            });
        }
        for repo in repos {
            let selected = self.selected_repos.contains(&repo);
            out.push(ScopeOptionEntry {
                kind: ScopeOptionKind::Repo(repo.clone()),
                label: repo,
                detail: "repo",
                selected,
            });
        }
        out
    }

    fn rebuild_visible_rows(&mut self) {
        self.visible_rows.clear();
        match self.active_tab {
            GitHubTab::Repositories => {
                let q = self.query.trim().to_ascii_lowercase();
                for (ix, repo) in self.repos.iter().enumerate() {
                    if !matches_scope_filter(
                        &repo.owner,
                        &repo.full_name,
                        &self.selected_owners,
                        &self.selected_repos,
                    ) {
                        continue;
                    }
                    if !q.is_empty()
                        && !repo.full_name.to_ascii_lowercase().contains(&q)
                        && !repo.description.to_ascii_lowercase().contains(&q)
                        && !repo.primary_language.to_ascii_lowercase().contains(&q)
                    {
                        continue;
                    }
                    self.visible_rows.push(GitHubRowSlot {
                        key: format!("repo:{}", repo.full_name),
                        source_ix: ix,
                    });
                }
            }
            GitHubTab::PullRequests | GitHubTab::Issues => {
                for (ix, item) in self.items.iter().enumerate() {
                    if !matches_scope_filter(
                        &item.owner,
                        &item.repo_full_name,
                        &self.selected_owners,
                        &self.selected_repos,
                    ) {
                        continue;
                    }
                    self.visible_rows.push(GitHubRowSlot {
                        key: format!("item:{}", item.id),
                        source_ix: ix,
                    });
                }
            }
        }
    }

    fn sync_list_rows(&mut self) -> bool {
        self.sync_list_rows_with_scroll(false)
    }

    fn sync_list_rows_with_scroll(&mut self, force_scroll_top: bool) -> bool {
        let next_prefix = if self.error.is_some() {
            vec![GitHubListRow::Error]
        } else {
            Vec::new()
        };
        let next_prefix_handles = vec![None; next_prefix.len()];
        self.list_sync.sync(
            &mut self.list_state,
            VirtualizedListSyncRequest {
                next_prefix,
                next_prefix_handles,
                next_tail: &self.visible_rows,
                id_of: |slot: &GitHubRowSlot| slot.key.as_str(),
                tail_focus_handles: Vec::new(),
                connected: self.connected,
                force_scroll_top,
                should_scroll_top: |prev: &[GitHubListRow], next: &[GitHubListRow]| {
                    next.contains(&GitHubListRow::Error) && !prev.contains(&GitHubListRow::Error)
                },
            },
        )
    }

    fn render_scope_filter(&self, palette: ThemePalette, cx: &Context<Self>) -> AnyElement {
        let entries = Rc::new(self.scope_options());
        let menu_options: Vec<SelectMenuOption> = entries
            .iter()
            .map(|entry| {
                SelectMenuOption::new(entry.label.clone(), entry.selected).with_detail(entry.detail)
            })
            .collect();
        let view = cx.entity();
        searchable_popover(SearchablePopoverSpec {
            trigger: DropdownButtonSpec {
                id: "github-scope-filter-trigger".into(),
                label: scope_trigger_label(&self.selected_owners, &self.selected_repos).into(),
                icon: Some(IconName::FolderGit2),
                size: ActionSize::Standard,
                disabled: false,
                tooltip: None,
                palette,
            },
            state_prefix: "github-scope-filter".into(),
            row_id_prefix: "github-scope-filter".into(),
            options: menu_options,
            anchor: Anchor::TopLeft,
            width: PopoverWidth::Fixed(280.),
            searchable: true,
            search_placeholder: "Filter owners or repos...".into(),
            empty_label: "No matching owners or repos",
            initial_select_first_checked: false,
            dismiss_on_select: false,
            row_id_mode: PopoverRowIdMode::ByLabel,
            on_select: Rc::new(move |idx, _, cx| {
                if let Some(entry) = entries.get(idx) {
                    let kind = entry.kind.clone();
                    view.update(cx, |this, cx| this.toggle_scope_option(kind, cx));
                }
            }),
            on_submit_query: None,
        })
    }

    fn render_selected_scope_pills(
        &self,
        palette: ThemePalette,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        if self.selected_owners.is_empty() && self.selected_repos.is_empty() {
            return None;
        }
        let mut row = h_flex()
            .w_full()
            .min_w_0()
            .flex_wrap()
            .items_center()
            .gap(px(6.));
        for owner in &self.selected_owners {
            let label = owner.clone();
            let target = ScopeOptionKind::Owner(label.clone());
            let view = cx.entity();
            row = row.child(action_button(
                ActionButtonSpec {
                    id: format!("github-pill-owner-{label}").into(),
                    label: Some(label.into()),
                    icon: Some(IconName::X),
                    variant: ActionVariant::Secondary,
                    size: ActionSize::Row,
                    disabled: false,
                    tooltip: Some("Remove owner filter".into()),
                    palette,
                },
                move |_, cx| {
                    let target = target.clone();
                    view.update(cx, |this, cx| this.toggle_scope_option(target, cx));
                },
            ));
        }
        for repo in &self.selected_repos {
            let label = repo.clone();
            let target = ScopeOptionKind::Repo(label.clone());
            let view = cx.entity();
            row = row.child(action_button(
                ActionButtonSpec {
                    id: format!("github-pill-repo-{label}").into(),
                    label: Some(label.into()),
                    icon: Some(IconName::X),
                    variant: ActionVariant::Secondary,
                    size: ActionSize::Row,
                    disabled: false,
                    tooltip: Some("Remove repository filter".into()),
                    palette,
                },
                move |_, cx| {
                    let target = target.clone();
                    view.update(cx, |this, cx| this.toggle_scope_option(target, cx));
                },
            ));
        }
        Some(row.into_any_element())
    }

    fn render_list_row(
        &self,
        ix: usize,
        now: i64,
        palette: ThemePalette,
        view: &Entity<Self>,
    ) -> AnyElement {
        if let Some(prefix) = self.list_sync.prefix_rows.get(ix).copied() {
            return match prefix {
                GitHubListRow::Error => match &self.error {
                    Some(err) => {
                        let view = view.clone();
                        error_panel(
                            "github-view-error",
                            err.clone(),
                            palette,
                            Some(Box::new(move |window, cx| {
                                view.update(cx, |this, cx| this.reload(window, cx));
                            })),
                        )
                    }
                    None => div().into_any_element(),
                },
            };
        }
        if self.list_sync.is_empty() {
            let card = if !self.connected {
                surface_card(palette).child(empty_state(
                    IconName::Unplug,
                    "Connection required",
                    "Connect to Krakozhia in Settings to inspect synced GitHub records.",
                    None,
                    palette,
                ))
            } else if self.loading {
                surface_card(palette).child(empty_state(
                    IconName::FolderGit2,
                    "Loading GitHub",
                    "Fetching synced pull requests, issues, and repositories...",
                    None,
                    palette,
                ))
            } else {
                let (title, body) = match self.active_tab {
                    GitHubTab::PullRequests => (
                        "No pull requests",
                        "No synced pull requests match the active filters.",
                    ),
                    GitHubTab::Issues => {
                        ("No issues", "No synced issues match the active filters.")
                    }
                    GitHubTab::Repositories => (
                        "No repositories",
                        "No synced repositories match the active filters.",
                    ),
                };
                surface_card(palette).child(empty_state(
                    IconName::FolderGit2,
                    title,
                    body,
                    None,
                    palette,
                ))
            };
            return card
                .debug_selector(|| "github-empty-state".to_string())
                .into_any_element();
        }
        let slot_ix = ix - self.list_sync.prefix_rows.len();
        let Some(slot) = self.visible_rows.get(slot_ix) else {
            return div().into_any_element();
        };
        match self.active_tab {
            GitHubTab::Repositories => match self.repos.get(slot.source_ix) {
                Some(repo) => render_repo_card(slot_ix, repo, now, palette),
                None => div().into_any_element(),
            },
            GitHubTab::PullRequests | GitHubTab::Issues => match self.items.get(slot.source_ix) {
                Some(item) => render_item_card(slot_ix, item, now, palette, view),
                None => div().into_any_element(),
            },
        }
    }
}

fn render_webhook_pill(
    health: WebhookHealthSnapshot,
    now: i64,
    palette: ThemePalette,
) -> AnyElement {
    let dot = if health.enabled {
        palette.ok
    } else {
        palette.warn
    };
    let mode = if health.enabled { "Live" } else { "Polling" };
    let label = match health.last_webhook_at {
        Some(ts) => format!("{mode} · {}", relative_time_label(Some(ts), now)),
        None => mode.to_string(),
    };
    div()
        .debug_selector(|| "github-webhook-pill".to_string())
        .child(status_pill(dot, label, palette))
        .into_any_element()
}

fn render_item_card(
    idx: usize,
    item: &GitHubItemRecord,
    now: i64,
    palette: ThemePalette,
    view: &Entity<GitHubView>,
) -> AnyElement {
    let item_id = item.id.clone();
    let dbg_id = item.id.clone();
    let view_nav = view.clone();
    let state_style = github_item_state_style(&item.state, item.is_draft, palette);
    let item_icon = github_item_icon(&item.kind, &item.state, item.is_draft);
    let branch_chip = (item.kind == "pr")
        .then(|| format_pr_branch_label(&item.head_ref, &item.base_ref))
        .flatten();
    let review_badge = github_review_decision_style(&item.review_decision, palette);
    let checks_badge = github_checks_badge(
        &item.checks_state,
        item.checks_passed,
        item.checks_failed,
        item.checks_pending,
        palette,
    );
    let safe_url = valid_http_url(&item.url);

    surface_card(palette)
        .id(SharedString::from(format!("github-item-{idx}")))
        .debug_selector(move || format!("github-item-{dbg_id}"))
        .p(px(14.))
        .cursor_pointer()
        .hover(move |s| s.bg(palette.hover))
        .on_click(move |_, _, cx| {
            let id = item_id.clone();
            view_nav.update(cx, |_, cx| {
                cx.emit(GitHubViewEvent::Navigate(AppRoute::GitHubItem { id }));
            });
        })
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .items_start()
                .justify_between()
                .gap(px(12.))
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .items_start()
                        .gap(px(10.))
                        .child(
                            div()
                                .pt(px(2.))
                                .flex_shrink_0()
                                .child(crate::assets::lucide_icon(
                                    item_icon,
                                    px(crate::assets::ICON_ROW),
                                    state_style.fg,
                                )),
                        )
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap(px(5.))
                                .child(
                                    h_flex()
                                        .w_full()
                                        .min_w_0()
                                        .items_center()
                                        .gap(px(8.))
                                        .child(
                                            div()
                                                .flex_shrink_0()
                                                .font_family(MONO_FONT)
                                                .text_size(px(Metrics::TYPE_META))
                                                .text_color(palette.fg_subtle)
                                                .child(format!("#{}", item.number)),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .text_size(px(Metrics::TYPE_UI))
                                                .font_weight(gpui::FontWeight::MEDIUM)
                                                .text_color(palette.fg)
                                                .child(item.title.clone()),
                                        ),
                                )
                                .child(
                                    h_flex()
                                        .w_full()
                                        .min_w_0()
                                        .flex_wrap()
                                        .items_center()
                                        .gap(px(6.))
                                        .child(
                                            neutral_badge(item.repo_full_name.clone(), palette)
                                                .font_family(MONO_FONT),
                                        )
                                        .when_some(branch_chip, |el, branch| {
                                            el.child(
                                                neutral_badge(branch, palette)
                                                    .font_family(MONO_FONT),
                                            )
                                        })
                                        .when(!item.author_login.trim().is_empty(), |el| {
                                            el.child(
                                                div()
                                                    .text_size(px(Metrics::TYPE_META))
                                                    .text_color(palette.fg_subtle)
                                                    .child(format!("@{}", item.author_login)),
                                            )
                                        })
                                        .children(
                                            item.labels
                                                .iter()
                                                .take(3)
                                                .map(|label| neutral_badge(label.clone(), palette)),
                                        ),
                                ),
                        ),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap(px(6.))
                        .child(tone_badge(state_style.label, state_style.into()))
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
                                .min_w(px(64.))
                                .text_right()
                                .whitespace_nowrap()
                                .font_family(MONO_FONT)
                                .text_size(px(Metrics::TYPE_META))
                                .text_color(palette.fg_subtle)
                                .child(relative_time_label(item.github_updated_at, now)),
                        )
                        .when_some(safe_url, |el, url| {
                            el.child(render_external_link_icon(
                                format!("github-item-ext-{idx}"),
                                url,
                                palette,
                            ))
                        }),
                ),
        )
        .into_any_element()
}

fn render_repo_card(
    idx: usize,
    repo: &GitHubRepoItem,
    now: i64,
    palette: ThemePalette,
) -> AnyElement {
    let safe_url = valid_http_url(&repo.html_url);
    surface_card(palette)
        .id(SharedString::from(format!("github-repo-{idx}")))
        .debug_selector(move || format!("github-repo-{idx}"))
        .p(px(14.))
        .child(
            v_flex()
                .w_full()
                .min_w_0()
                .gap(px(8.))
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
                                .items_center()
                                .flex_wrap()
                                .gap(px(6.))
                                .child(
                                    div()
                                        .font_family(MONO_FONT)
                                        .text_size(px(Metrics::TYPE_UI))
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
                                    el.child(neutral_badge(repo.primary_language.clone(), palette))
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
                                format!("github-repo-ext-{idx}"),
                                url,
                                palette,
                            ))
                        }),
                )
                .when(!repo.description.trim().is_empty(), |el| {
                    el.child(
                        div()
                            .min_w_0()
                            .text_size(px(Metrics::TYPE_DESC))
                            .text_color(palette.fg_muted)
                            .child(repo.description.clone()),
                    )
                })
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .flex_wrap()
                        .items_center()
                        .gap(px(12.))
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
                        .child(format!("{} open PRs", repo.open_prs_count))
                        .child(format!("{} open issues", repo.open_issues_count))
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
        )
        .into_any_element()
}

impl Render for GitHubView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = ThemePalette::for_mode(cx.theme().mode);
        let now = now_unix_secs();

        let view_tab = cx.entity();
        let tabs = segmented_control(
            "github-tabs",
            GitHubTab::ALL
                .into_iter()
                .map(|tab| SegmentOption::new(tab.label()))
                .collect(),
            self.active_tab.index(),
            palette,
            move |idx, window, cx| {
                let target = GitHubTab::from_index(idx);
                view_tab.update(cx, |this, cx| this.set_tab(target, window, cx));
            },
        );

        let state_menu = (self.active_tab != GitHubTab::Repositories).then(|| {
            let active = self.state_filter;
            let options = GitHubItemStateFilter::ALL
                .into_iter()
                .map(|opt| SelectMenuOption::new(opt.label(), opt == active))
                .collect();
            let view_state = cx.entity();
            select_menu(
                SelectMenuSpec::new(
                    DropdownButtonSpec {
                        id: "github-state-filter".into(),
                        label: format!("State: {}", active.label()).into(),
                        icon: None,
                        size: ActionSize::Standard,
                        disabled: false,
                        tooltip: None,
                        palette,
                    },
                    options,
                )
                .anchor(Anchor::TopLeft)
                .min_width(160.),
                move |idx, window, cx| {
                    if let Some(opt) = GitHubItemStateFilter::ALL.get(idx).copied() {
                        view_state.update(cx, |this, cx| this.set_state_filter(opt, window, cx));
                    }
                },
            )
        });

        let scope_menu = self.render_scope_filter(palette, cx);
        let selected_pills = self.render_selected_scope_pills(palette, cx);
        let has_filters = !self.selected_owners.is_empty()
            || !self.selected_repos.is_empty()
            || self.state_filter != GitHubItemStateFilter::Open
            || !self.query.is_empty();

        let view_sync = cx.entity();
        let right_actions = h_flex()
            .items_center()
            .gap(px(8.))
            .child(render_webhook_pill(self.last_webhook_health, now, palette))
            .child(action_button(
                ActionButtonSpec {
                    id: "github-sync-now".into(),
                    label: Some(
                        if self.syncing {
                            "Syncing..."
                        } else {
                            "Sync now"
                        }
                        .into(),
                    ),
                    icon: Some(IconName::RefreshCw),
                    variant: ActionVariant::Primary,
                    size: ActionSize::Standard,
                    disabled: !self.connected || self.syncing,
                    tooltip: None,
                    palette,
                },
                move |window, cx| {
                    view_sync.update(cx, |this, cx| this.sync_now(window, cx));
                },
            ))
            .into_any_element();

        let subtitle = match self.active_tab {
            GitHubTab::Repositories => format!("{} synced repositories", self.visible_rows.len()),
            GitHubTab::PullRequests => format!("{} pull requests", self.visible_rows.len()),
            GitHubTab::Issues => format!("{} issues", self.visible_rows.len()),
        };

        let view_clear = cx.entity();
        let header = v_flex()
            .debug_selector(|| "github-header".to_string())
            .flex_shrink_0()
            .w_full()
            .min_w_0()
            .px(px(Metrics::PAGE_EDGE))
            .py(px(8.))
            .bg(palette.surface)
            .border_b_1()
            .border_color(palette.border)
            .gap(px(8.))
            .child(pane_header(
                "GitHub",
                Some(subtitle.into()),
                None,
                Some(right_actions),
                palette,
            ))
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .pb(px(4.))
                    .items_center()
                    .flex_wrap()
                    .gap(px(8.))
                    .child(tabs)
                    .child(scope_menu)
                    .when_some(state_menu, |el, menu| el.child(menu))
                    .child(
                        div().w(px(240.)).min_w_0().child(
                            Input::new(&self.query_input)
                                .small()
                                .h(px(Metrics::BTN_H))
                                .rounded(px(Metrics::RADIUS_MD)),
                        ),
                    )
                    .when(has_filters, |el| {
                        el.child(action_button(
                            ActionButtonSpec {
                                id: "github-clear-filters".into(),
                                label: Some("Clear filters".into()),
                                icon: None,
                                variant: ActionVariant::Ghost,
                                size: ActionSize::Standard,
                                disabled: false,
                                tooltip: None,
                                palette,
                            },
                            move |window, cx| {
                                view_clear.update(cx, |this, cx| this.clear_filters(window, cx));
                            },
                        ))
                    }),
            )
            .when_some(selected_pills, |el, pills| el.child(pills))
            .when(
                self.items_truncated && self.active_tab != GitHubTab::Repositories,
                |el| {
                    let hint_text = if self.visible_rows.len() == self.items.len() {
                        format!(
                            "Showing first {} matching items - narrow filters to see more.",
                            self.items.len()
                        )
                    } else {
                        format!(
                            "Showing {} matches from the first {} items - narrow filters to see more.",
                            self.visible_rows.len(),
                            self.items.len()
                        )
                    };
                    el.child(
                        div()
                            .id("github-truncated-hint")
                            .debug_selector(|| "github-truncated-hint".to_string())
                            .w_full()
                            .px(px(10.))
                            .py(px(6.))
                            .rounded(px(Metrics::RADIUS_SM))
                            .bg(palette.warn_bg)
                            .border_1()
                            .border_color(palette.warn_border)
                            .text_size(px(Metrics::TYPE_META))
                            .text_color(palette.warn)
                            .child(hint_text),
                    )
                },
            );

        self.sync_list_rows();
        let list_view = cx.entity();
        let total_rows = self.list_sync.total_len();
        let list_el = list(self.list_state.clone(), move |ix, _window, cx| {
            let content = list_view
                .read(cx)
                .render_list_row(ix, now, palette, &list_view);
            div()
                .w_full()
                .min_w_0()
                .px(px(Metrics::PAGE_EDGE))
                .pt(if ix == 0 {
                    px(Metrics::PAGE_EDGE)
                } else {
                    px(0.)
                })
                .pb(if ix + 1 == total_rows {
                    px(Metrics::PAGE_EDGE)
                } else {
                    px(10.)
                })
                .child(content)
                .into_any_element()
        })
        .size_full();

        let list_hint_view = cx.entity();
        let tracked_list = div()
            .on_children_prepainted(move |_, window, cx| {
                let rehinted = list_hint_view.update(cx, |this, _| {
                    this.list_sync.keep_row_height_hint(&mut this.list_state)
                });
                if rehinted {
                    window.request_animation_frame();
                }
            })
            .size_full()
            .child(list_el);

        v_flex()
            .id("github-view")
            .size_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .child(header)
            .child(
                div()
                    .id("github-view-scroll")
                    .debug_selector(|| "github-view-scroll".to_string())
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .overflow_hidden()
                    .child(tracked_list)
                    .child(
                        div()
                            .absolute()
                            .inset_0()
                            .debug_selector(|| "github-view-vbar".to_string())
                            .child(
                                Scrollbar::vertical(&self.list_state)
                                    .viewport_from_layout()
                                    .mode(ScrollbarMode::Always),
                            ),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::time::Duration;

    use gpui::{Entity, Focusable as _, Modifiers, TestAppContext, VisualTestContext};
    use gpui_component::Root;

    use super::*;
    use crate::api::{ApiError, ConnectionConfig, GrpcClient};
    use crate::pb;
    use crate::state::{WorkspaceStore, WorkspaceStoreGlobal};
    use crate::test_support::{
        MockGrpcServer, MockServerConfig, TEST_BEARER_TOKEN, draw_frames, pump_until,
    };
    use crate::theme::{ThemePreference, apply_theme, register_bundled_fonts};
    use crate::ui::bind_keys;

    fn sample_repo() -> pb::GitHubRepo {
        pb::GitHubRepo {
            full_name: "rustatian/krakozhia".to_string(),
            owner: "rustatian".to_string(),
            name: "krakozhia".to_string(),
            project: "krakozhia".to_string(),
            default_branch: "main".to_string(),
            primary_language: "Rust".to_string(),
            open_prs_count: 2,
            open_issues_count: 1,
            html_url: "https://github.com/rustatian/krakozhia".to_string(),
            ..Default::default()
        }
    }

    fn sample_pr(
        id: &str,
        number: i32,
        state: &str,
        title: &str,
        checks_state: &str,
    ) -> pb::GitHubItem {
        pb::GitHubItem {
            id: id.to_string(),
            repo_full_name: "rustatian/krakozhia".to_string(),
            owner: "rustatian".to_string(),
            project: "krakozhia".to_string(),
            kind: "pr".to_string(),
            number,
            state: state.to_string(),
            is_draft: state == "draft",
            title: title.to_string(),
            head_ref: "feat/github".to_string(),
            base_ref: "main".to_string(),
            checks_state: checks_state.to_string(),
            url: format!("https://github.com/rustatian/krakozhia/pull/{number}"),
            ..Default::default()
        }
    }

    fn sample_issue(id: &str, number: i32, title: &str) -> pb::GitHubItem {
        pb::GitHubItem {
            id: id.to_string(),
            repo_full_name: "rustatian/krakozhia".to_string(),
            owner: "rustatian".to_string(),
            project: "krakozhia".to_string(),
            kind: "issue".to_string(),
            number,
            state: "open".to_string(),
            title: title.to_string(),
            url: format!("https://github.com/rustatian/krakozhia/issues/{number}"),
            ..Default::default()
        }
    }

    fn open_github_view<'a>(
        cx: &'a mut TestAppContext,
        grpc_url: &str,
    ) -> (Entity<GitHubView>, &'a mut VisualTestContext) {
        cx.update(|cx| {
            register_bundled_fonts(cx).expect("register fonts");
            gpui_component::init(cx);
            bind_keys(cx);
            apply_theme(ThemePreference::Dark, None, cx).expect("apply theme");
            let client = GrpcClient::new().expect("create GrpcClient");
            client
                .configure(&ConnectionConfig {
                    grpc_url: grpc_url.to_string(),
                    token: TEST_BEARER_TOKEN.to_string(),
                })
                .expect("configure GrpcClient");
            cx.set_global(client);
            let store = cx.new(|_| WorkspaceStore::new());
            cx.set_global(WorkspaceStoreGlobal(store));
        });

        let captured: Rc<RefCell<Option<Entity<GitHubView>>>> = Rc::new(RefCell::new(None));
        let captured_ref = Rc::clone(&captured);
        let (_root, visual_cx) = cx.add_window_view(move |window, cx| {
            let view = cx.new(|cx| GitHubView::new(window, cx));
            *captured_ref.borrow_mut() = Some(view.clone());
            Root::new(view, window, cx)
        });
        let view = captured.borrow_mut().take().expect("captured GitHubView");
        visual_cx.update(|window, cx| {
            view.update(cx, |this, cx| {
                this.set_connected(true, window, cx);
                this.set_active(true, window, cx);
            });
        });
        draw_frames(visual_cx, 2);
        (view, visual_cx)
    }

    #[gpui::test]
    fn github_view_tabs_filters_debounced_search_and_live_updates(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let server = MockGrpcServer::start_with(MockServerConfig {
            github_repos: vec![sample_repo()],
            github_items: vec![
                sample_pr(
                    "rustatian/krakozhia#pr:10",
                    10,
                    "open",
                    "Add live GitHub inbox",
                    "pending",
                ),
                sample_pr(
                    "rustatian/krakozhia#pr:11",
                    11,
                    "draft",
                    "Draft webhook docs",
                    "",
                ),
                sample_issue("rustatian/krakozhia#issue:20", 20, "Track CI burst"),
            ],
            ..Default::default()
        });
        let (view, visual_cx) = open_github_view(cx, &server.grpc_url);

        pump_until(visual_cx, "initial PR list loaded", || {
            let reqs = server.recorded_github_item_requests();
            reqs.iter().any(|r| r.kind == "pr" && r.state == "open")
        });

        visual_cx.update(|window, cx| {
            view.update(cx, |this, cx| {
                this.set_tab(GitHubTab::Issues, window, cx);
            });
        });
        pump_until(visual_cx, "issue tab RPC fired", || {
            server
                .recorded_github_item_requests()
                .iter()
                .any(|r| r.kind == "issue")
        });

        visual_cx.update(|window, cx| {
            view.update(cx, |this, cx| {
                this.set_tab(GitHubTab::PullRequests, window, cx);
            });
        });
        pump_until(visual_cx, "PR tab reloaded", || {
            server
                .recorded_github_item_requests()
                .iter()
                .filter(|r| r.kind == "pr")
                .count()
                >= 2
        });

        let before_search = server.recorded_github_item_requests().len();
        visual_cx.update(|window, cx| {
            view.read(cx).query_input.focus_handle(cx).focus(window, cx);
        });
        visual_cx.simulate_input("live");
        visual_cx.run_until_parked();
        assert_eq!(
            server.recorded_github_item_requests().len(),
            before_search,
            "search input must debounce before issuing ListGitHubItems"
        );
        visual_cx
            .executor()
            .advance_clock(Duration::from_millis(180));
        pump_until(visual_cx, "debounced search fired once", || {
            server
                .recorded_github_item_requests()
                .iter()
                .skip(before_search)
                .any(|r| r.query == "live")
        });
        let search_count = server
            .recorded_github_item_requests()
            .into_iter()
            .skip(before_search)
            .filter(|r| r.query == "live")
            .count();
        assert_eq!(search_count, 1);

        pump_until(visual_cx, "watch stream connected", || {
            visual_cx.read_entity(&view, |this, _| this.stream_had_connected)
        });
        let mut updated = sample_pr(
            "rustatian/krakozhia#pr:10",
            10,
            "open",
            "Updated live GitHub inbox",
            "success",
        );
        updated.checks_passed = 4;
        server.set_github_items(vec![updated]);
        server.push_github_event(pb::GitHubEvent {
            seq: 2,
            kind: pb::GitHubEventKind::ChecksUpdated as i32,
            repo_full_name: "rustatian/krakozhia".to_string(),
            item_id: "rustatian/krakozhia#pr:10".to_string(),
            ..Default::default()
        });
        server.push_github_event(pb::GitHubEvent {
            seq: 3,
            kind: pb::GitHubEventKind::ItemUpdated as i32,
            repo_full_name: "rustatian/krakozhia".to_string(),
            item_id: "rustatian/krakozhia#pr:10".to_string(),
            ..Default::default()
        });
        pump_until(visual_cx, "live reload debounce armed", || {
            visual_cx.read_entity(&view, |this, _| this.live_reload_task.is_some())
        });
        visual_cx
            .executor()
            .advance_clock(Duration::from_millis(150));
        pump_until(visual_cx, "live event updated PR row", || {
            visual_cx.read_entity(&view, |this, _| {
                this.items().iter().any(|it| {
                    it.id == "rustatian/krakozhia#pr:10"
                        && it.title == "Updated live GitHub inbox"
                        && it.checks_state == "success"
                        && it.checks_passed == 4
                })
            })
        });
    }

    #[gpui::test]
    fn github_view_resync_required_reloads_and_preserves_scrollbar(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let items: Vec<pb::GitHubItem> = (1..=30)
            .map(|n| {
                sample_pr(
                    &format!("rustatian/krakozhia#pr:{n}"),
                    n,
                    "open",
                    &format!("PR number {n}"),
                    "success",
                )
            })
            .collect();
        let server = MockGrpcServer::start_with(MockServerConfig {
            github_repos: vec![sample_repo()],
            github_items: items,
            ..Default::default()
        });
        let (view, visual_cx) = open_github_view(cx, &server.grpc_url);

        pump_until(
            visual_cx,
            "initial 30 PRs loaded and stream connected",
            || {
                !server.recorded_github_item_requests().is_empty()
                    && visual_cx.read_entity(&view, |this, _| this.stream_had_connected)
            },
        );
        draw_frames(visual_cx, 2);
        assert!(
            visual_cx.debug_bounds("github-view-vbar").is_some(),
            "vertical scrollbar must remain visible"
        );

        let before_resync = server.recorded_github_item_requests().len();
        server.push_github_event(pb::GitHubEvent {
            seq: 10,
            kind: pb::GitHubEventKind::ResyncRequired as i32,
            action: "resync_required".to_string(),
            ..Default::default()
        });
        pump_until(
            visual_cx,
            "resync_required triggered fresh ListGitHubItems",
            || server.recorded_github_item_requests().len() > before_resync,
        );
        draw_frames(visual_cx, 2);
        assert!(
            visual_cx.debug_bounds("github-view-vbar").is_some(),
            "vertical scrollbar must remain present after resync_required"
        );
    }

    #[gpui::test]
    fn github_view_inactive_reload_tab_switch_and_truncation_hint(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let mut items: Vec<pb::GitHubItem> = (1..=201)
            .map(|n| {
                sample_pr(
                    &format!("rustatian/krakozhia#pr:{n}"),
                    n,
                    "open",
                    &format!("PR number {n}"),
                    "success",
                )
            })
            .collect();
        items.push(sample_issue(
            "rustatian/krakozhia#issue:300",
            300,
            "Open issue",
        ));
        let server = MockGrpcServer::start_with(MockServerConfig {
            github_repos: vec![sample_repo()],
            github_items: items,
            ..Default::default()
        });
        let (view, visual_cx) = open_github_view(cx, &server.grpc_url);

        pump_until(visual_cx, "initial truncated PR page loaded", || {
            visual_cx.read_entity(&view, |this, _| this.items().len() == 200)
        });
        draw_frames(visual_cx, 2);
        visual_cx.read_entity(&view, |this, _| {
            assert!(this.items_truncated);
            assert!(this.watch_subscription.is_some());
        });
        assert!(
            visual_cx.debug_bounds("github-truncated-hint").is_some(),
            "truncation hint banner must render when next_cursor is non-empty"
        );

        let before_inactive = server.recorded_github_item_requests().len();
        visual_cx.update(|window, cx| {
            view.update(cx, |this, cx| {
                this.set_active(false, window, cx);
                assert!(this.watch_subscription.is_none());
                assert!(this.stale);
                this.set_active(true, window, cx);
            });
        });
        pump_until(visual_cx, "returning to active view reloads items", || {
            server.recorded_github_item_requests().len() > before_inactive
                && visual_cx.read_entity(&view, |this, _| this.watch_subscription.is_some())
        });

        visual_cx.update(|window, cx| {
            view.update(cx, |this, cx| {
                this.set_tab(GitHubTab::Issues, window, cx);
                assert!(
                    this.items().is_empty(),
                    "switching PR -> Issues must clear stale PR rows immediately"
                );
                assert!(!this.items_truncated);
            });
        });
        pump_until(visual_cx, "issues tab loaded", || {
            visual_cx.read_entity(&view, |this, _| {
                this.items().len() == 1 && this.items()[0].kind == "issue"
            })
        });

        let before_repos = server.recorded_github_item_requests().len();
        visual_cx.update(|window, cx| {
            view.read(cx).query_input.focus_handle(cx).focus(window, cx);
        });
        visual_cx.simulate_input("debounce");
        visual_cx.run_until_parked();
        visual_cx.update(|window, cx| {
            view.update(cx, |this, cx| {
                assert!(this.query_debounce_task.is_some());
                this.set_tab(GitHubTab::Repositories, window, cx);
                assert!(this.query_debounce_task.is_none());
                assert!(!this.loading);
                assert!(this.items().is_empty());
            });
        });
        visual_cx
            .executor()
            .advance_clock(Duration::from_millis(180));
        visual_cx.run_until_parked();
        assert_eq!(
            server.recorded_github_item_requests().len(),
            before_repos,
            "switching to Repositories must cancel pending item search debounce"
        );
    }

    #[gpui::test]
    fn github_view_retry_after_stream_failure_restarts_watch(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let item_id = "rustatian/krakozhia#pr:501";
        let server = MockGrpcServer::start_with(MockServerConfig {
            github_repos: vec![sample_repo()],
            github_items: vec![sample_pr(
                item_id,
                501,
                "open",
                "Initial inbox PR",
                "pending",
            )],
            ..Default::default()
        });
        let (view, visual_cx) = open_github_view(cx, &server.grpc_url);

        pump_until(
            visual_cx,
            "initial inbox item loaded and watch stream active",
            || {
                visual_cx.read_entity(&view, |this, _| {
                    !this.items().is_empty() && this.watch_subscription.is_some()
                }) && server.active_github_subscribers_for_item("") == 1
            },
        );

        visual_cx.update(|window, cx| {
            view.update(cx, |this, cx| {
                this.handle_watch_event(
                    StreamEvent::Failed(ApiError::Transport("stream reset".to_string())),
                    window,
                    cx,
                );
                assert!(this.watch_subscription.is_none());
                assert!(this.error.is_some());
            });
        });
        pump_until(visual_cx, "failed watch stream dropped on server", || {
            server.active_github_subscribers_for_item("") == 0
        });
        draw_frames(visual_cx, 2);

        let retry = visual_cx
            .debug_bounds("github-view-error-retry")
            .expect("retry button bounds");
        visual_cx.simulate_click(retry.center(), Modifiers::none());
        pump_until(
            visual_cx,
            "watch stream restarted after retry click",
            || {
                visual_cx.read_entity(&view, |this, _| {
                    this.watch_subscription.is_some() && this.error.is_none()
                }) && server.active_github_subscribers_for_item("") == 1
            },
        );

        server.set_github_items(vec![sample_pr(
            item_id,
            501,
            "open",
            "Updated after retry",
            "success",
        )]);
        server.push_github_event(pb::GitHubEvent {
            seq: 2,
            kind: pb::GitHubEventKind::ItemUpdated as i32,
            repo_full_name: "rustatian/krakozhia".to_string(),
            item_id: item_id.to_string(),
            ..Default::default()
        });
        pump_until(visual_cx, "restarted stream armed live reload", || {
            visual_cx.read_entity(&view, |this, _| this.live_reload_task.is_some())
        });
        visual_cx
            .executor()
            .advance_clock(Duration::from_millis(150));
        pump_until(visual_cx, "restarted stream applied live delta", || {
            visual_cx.read_entity(&view, |this, _| {
                this.items()
                    .iter()
                    .any(|it| it.id == item_id && it.title == "Updated after retry")
            })
        });
    }

    #[gpui::test]
    fn github_view_inactive_cancels_query_debounce_and_preserves_stale(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let server = MockGrpcServer::start_with(MockServerConfig {
            github_repos: vec![sample_repo()],
            github_items: vec![sample_pr(
                "rustatian/krakozhia#pr:502",
                502,
                "open",
                "Visible PR",
                "success",
            )],
            ..Default::default()
        });
        let (view, visual_cx) = open_github_view(cx, &server.grpc_url);

        pump_until(visual_cx, "initial PR loaded with active watch", || {
            visual_cx.read_entity(&view, |this, _| {
                !this.items().is_empty() && this.watch_subscription.is_some() && !this.stale
            })
        });

        let before_search = server.recorded_github_item_requests().len();
        visual_cx.update(|window, cx| {
            view.read(cx).query_input.focus_handle(cx).focus(window, cx);
        });
        visual_cx.simulate_input("hidden");
        visual_cx.run_until_parked();
        visual_cx.update(|window, cx| {
            view.update(cx, |this, cx| {
                assert!(this.query_debounce_task.is_some());
                this.set_active(false, window, cx);
                assert!(this.query_debounce_task.is_none());
                assert!(this.watch_subscription.is_none());
                assert!(this.stale);
            });
        });
        visual_cx
            .executor()
            .advance_clock(Duration::from_millis(180));
        visual_cx.run_until_parked();

        assert_eq!(
            server.recorded_github_item_requests().len(),
            before_search,
            "deactivating GitHubView must cancel pending query debounce"
        );
        visual_cx.read_entity(&view, |this, _| {
            assert!(this.stale);
        });
    }
}
