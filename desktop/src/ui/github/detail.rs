use std::collections::HashMap;
use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, AppContext as _, Context, EventEmitter, FontWeight, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, Task, Window, div, px,
};
use gpui_component::{ActiveTheme as _, h_flex, v_flex};
use gpui_kit_assets::IconName;

use crate::api::{
    ApiError, GitHubCheckRunRecord, GitHubCommentRecord, GitHubEventKind, GitHubEventRecord,
    GitHubEventSubscription, GitHubItemDetailData, GitHubItemRecord, GitHubWatchFilter, GrpcClient,
    StreamEvent, relative_time_label,
};
use crate::assets::{ICON_MICRO, ICON_ROW, lucide_icon};
use crate::state::AppRoute;
use crate::theme::{MONO_FONT, ThemePalette, ToneStyle};
use crate::ui::kit::{
    ActionButtonSpec, ActionSize, ActionVariant, HorizontalScrollViewport, Metrics,
    VerticalScrollViewport, action_button, empty_state, error_panel, markdown_view, neutral_badge,
    surface_card, tone_badge,
};
use crate::ui::mermaid::MermaidMarkdownPlugin;
use crate::ui::review::badges::now_unix_secs;
use crate::ui::review::valid_http_url;

use super::{
    format_pr_branch_label, github_checks_badge, github_item_icon, github_item_state_style,
    github_review_decision_style, render_checks_pill, render_external_link_icon,
};

const LIVE_RELOAD_DEBOUNCE: Duration = Duration::from_millis(150);

/// Events emitted from `GitHubItemDetailView` to `AppShell`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitHubItemDetailEvent {
    Navigate(AppRoute),
}

impl EventEmitter<GitHubItemDetailEvent> for GitHubItemDetailView {}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct TimelineSortKey {
    timestamp: i64,
    github_id: i64,
    stable_id: String,
}

#[derive(Debug, Clone)]
struct InlineThreadGroup {
    thread_key: String,
    path: String,
    line: Option<i32>,
    side: String,
    diff_hunk: String,
    commit_sha: String,
    is_resolved: bool,
    comments: Vec<GitHubCommentRecord>,
}

#[derive(Debug, Clone)]
enum TimelineEntry {
    Comment(Box<GitHubCommentRecord>),
    InlineThread(InlineThreadGroup),
}

#[derive(Debug, Clone)]
struct TimelineItem {
    sort_key: TimelineSortKey,
    entry: TimelineEntry,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CheckGroupKind {
    Failed,
    Pending,
    Passed,
    Neutral,
}

#[derive(Debug, Default)]
pub(super) struct GroupedChecks {
    pub(super) failed: Vec<GitHubCheckRunRecord>,
    pub(super) pending: Vec<GitHubCheckRunRecord>,
    pub(super) passed: Vec<GitHubCheckRunRecord>,
    pub(super) neutral: Vec<GitHubCheckRunRecord>,
}

struct ReviewStateBadge {
    label: String,
    tone: ToneStyle,
}

struct DiffLineColors {
    bg: gpui::Hsla,
    fg: gpui::Hsla,
}

struct CheckSectionSpec<'a> {
    label: &'static str,
    tone: ToneStyle,
    icon: IconName,
    runs: &'a [GitHubCheckRunRecord],
}

fn comment_sort_key(comment: &GitHubCommentRecord) -> TimelineSortKey {
    TimelineSortKey {
        timestamp: comment.github_created_at.unwrap_or(i64::MAX),
        github_id: comment.github_id,
        stable_id: comment.id.clone(),
    }
}

pub(super) fn classify_check_run(run: &GitHubCheckRunRecord) -> CheckGroupKind {
    let conclusion = run.conclusion.trim().to_ascii_lowercase();
    let status = run.status.trim().to_ascii_lowercase();
    if matches!(
        conclusion.as_str(),
        "failure" | "timed_out" | "cancelled" | "action_required"
    ) || matches!(status.as_str(), "error" | "failure")
    {
        return CheckGroupKind::Failed;
    }
    if conclusion.is_empty() && matches!(status.as_str(), "queued" | "in_progress" | "pending") {
        return CheckGroupKind::Pending;
    }
    if matches!(conclusion.as_str(), "success" | "neutral" | "skipped")
        || (conclusion.is_empty() && status == "success")
    {
        return CheckGroupKind::Passed;
    }
    CheckGroupKind::Neutral
}

pub(super) fn group_checks(check_runs: &[GitHubCheckRunRecord]) -> GroupedChecks {
    let mut grouped = GroupedChecks::default();
    for run in check_runs {
        match classify_check_run(run) {
            CheckGroupKind::Failed => grouped.failed.push(run.clone()),
            CheckGroupKind::Pending => grouped.pending.push(run.clone()),
            CheckGroupKind::Passed => grouped.passed.push(run.clone()),
            CheckGroupKind::Neutral => grouped.neutral.push(run.clone()),
        }
    }
    let sort_runs = |runs: &mut Vec<GitHubCheckRunRecord>| {
        runs.sort_by(|a, b| {
            a.name
                .to_ascii_lowercase()
                .cmp(&b.name.to_ascii_lowercase())
                .then_with(|| a.id.cmp(&b.id))
        });
    };
    sort_runs(&mut grouped.failed);
    sort_runs(&mut grouped.pending);
    sort_runs(&mut grouped.passed);
    sort_runs(&mut grouped.neutral);
    grouped
}

fn has_checks_section(detail: &GitHubItemDetailData) -> bool {
    !detail.check_runs.is_empty()
        || detail.item.checks_passed > 0
        || detail.item.checks_failed > 0
        || detail.item.checks_pending > 0
        || !detail.item.checks_state.trim().is_empty()
}

fn resolve_inline_thread_key(
    comment: &GitHubCommentRecord,
    id_to_parent: &HashMap<i64, i64>,
    id_to_thread_id: &HashMap<i64, String>,
) -> String {
    let explicit = comment.thread_id.trim();
    if !explicit.is_empty() {
        return explicit.to_string();
    }
    let max_hops = id_to_parent.len().saturating_add(1);
    let mut current_id = comment.in_reply_to_id;
    let mut root_id = (comment.github_id > 0).then_some(comment.github_id);
    for _ in 0..max_hops {
        let Some(parent_id) = current_id else {
            break;
        };
        if let Some(tid) = id_to_thread_id.get(&parent_id) {
            return tid.clone();
        }
        root_id = Some(parent_id);
        current_id = id_to_parent.get(&parent_id).copied();
    }
    if let Some(rid) = root_id {
        return format!("inline:{rid}");
    }
    comment.id.clone()
}

fn build_timeline(comments: &[GitHubCommentRecord]) -> Vec<TimelineItem> {
    let mut id_to_parent = HashMap::new();
    let mut id_to_thread_id = HashMap::new();
    for comment in comments {
        if !comment.comment_kind.eq_ignore_ascii_case("review_inline") {
            continue;
        }
        if comment.github_id > 0 {
            if let Some(parent_id) = comment.in_reply_to_id {
                id_to_parent.insert(comment.github_id, parent_id);
            }
            let tid = comment.thread_id.trim();
            if !tid.is_empty() {
                id_to_thread_id.insert(comment.github_id, tid.to_string());
            }
        }
    }

    let mut items = Vec::new();
    let mut inline_groups: HashMap<String, Vec<GitHubCommentRecord>> = HashMap::new();
    for comment in comments {
        if comment.comment_kind.eq_ignore_ascii_case("review_inline") {
            let key = resolve_inline_thread_key(comment, &id_to_parent, &id_to_thread_id);
            inline_groups.entry(key).or_default().push(comment.clone());
        } else {
            items.push(TimelineItem {
                sort_key: comment_sort_key(comment),
                entry: TimelineEntry::Comment(Box::new(comment.clone())),
            });
        }
    }

    for (thread_key, mut thread_comments) in inline_groups {
        thread_comments.sort_by_key(comment_sort_key);
        let first_non_empty = |extract: fn(&GitHubCommentRecord) -> &str| -> String {
            thread_comments
                .iter()
                .map(extract)
                .map(str::trim)
                .find(|s| !s.is_empty())
                .unwrap_or("")
                .to_string()
        };
        let path = first_non_empty(|c| c.path.as_str());
        let side = first_non_empty(|c| c.side.as_str());
        let diff_hunk = thread_comments
            .iter()
            .map(|c| c.diff_hunk.as_str())
            .find(|s| !s.is_empty())
            .unwrap_or("")
            .to_string();
        let commit_sha = first_non_empty(|c| c.commit_sha.as_str());
        let line = thread_comments.iter().find_map(|c| c.line);
        let is_resolved = thread_comments.iter().any(|c| c.is_resolved);
        let sort_key = thread_comments
            .first()
            .map(comment_sort_key)
            .unwrap_or_else(|| TimelineSortKey {
                timestamp: i64::MAX,
                github_id: 0,
                stable_id: thread_key.clone(),
            });

        items.push(TimelineItem {
            sort_key,
            entry: TimelineEntry::InlineThread(InlineThreadGroup {
                thread_key,
                path,
                line,
                side,
                diff_hunk,
                commit_sha,
                is_resolved,
                comments: thread_comments,
            }),
        });
    }

    items.sort_by(|a, b| a.sort_key.cmp(&b.sort_key));
    items
}

fn short_sha(sha: &str) -> Option<&str> {
    let trimmed = sha.trim();
    if trimmed.is_empty() {
        return None;
    }
    trimmed.get(..trimmed.len().min(7))
}

fn format_duration_secs(started_at: Option<i64>, completed_at: Option<i64>) -> Option<String> {
    let start = started_at?;
    let end = completed_at?;
    if end < start {
        return None;
    }
    let elapsed = end - start;
    if elapsed < 60 {
        Some(format!("{elapsed}s"))
    } else if elapsed < 3600 {
        Some(format!("{}m {}s", elapsed / 60, elapsed % 60))
    } else {
        Some(format!("{}h {}m", elapsed / 3600, (elapsed % 3600) / 60))
    }
}

fn check_status_label(run: &GitHubCheckRunRecord) -> String {
    let raw = if !run.conclusion.trim().is_empty() {
        run.conclusion.trim()
    } else {
        run.status.trim()
    };
    raw.to_ascii_lowercase().replace('_', " ")
}

fn comment_kind_label(kind: &str) -> Option<&'static str> {
    match kind.trim().to_ascii_lowercase().as_str() {
        "review" => Some("review"),
        "discussion" => Some("discussion"),
        _ => None,
    }
}

fn review_state_tone(review_state: &str, palette: ThemePalette) -> Option<ReviewStateBadge> {
    let normalized = review_state.trim().to_ascii_lowercase();
    if normalized.is_empty() {
        return None;
    }
    let badge = match normalized.as_str() {
        "approved" => ReviewStateBadge {
            label: "approved".to_string(),
            tone: ToneStyle {
                bg: palette.ok_bg,
                border: palette.ok_border,
                fg: palette.ok,
            },
        },
        "changes_requested" => ReviewStateBadge {
            label: "changes requested".to_string(),
            tone: ToneStyle {
                bg: palette.danger_bg,
                border: palette.danger_border,
                fg: palette.danger,
            },
        },
        "commented" => ReviewStateBadge {
            label: "commented".to_string(),
            tone: ToneStyle {
                bg: palette.info_bg,
                border: palette.info_border,
                fg: palette.info,
            },
        },
        other => ReviewStateBadge {
            label: other.replace('_', " "),
            tone: ToneStyle {
                bg: palette.surface_2,
                border: palette.border,
                fg: palette.fg_muted,
            },
        },
    };
    Some(badge)
}

fn format_thread_location(group: &InlineThreadGroup) -> String {
    let base = if group.path.is_empty() {
        "Inline comment".to_string()
    } else if let Some(line) = group.line {
        format!("{}:{line}", group.path)
    } else {
        group.path.clone()
    };
    if group.side.is_empty() {
        base
    } else {
        format!("{base} ({})", group.side.to_ascii_lowercase())
    }
}

/// Native detail view for a synced GitHub pull request, issue, or discussion.
pub struct GitHubItemDetailView {
    item_id: String,
    detail: Option<GitHubItemDetailData>,
    loading: bool,
    pub(super) error: Option<String>,
    deleted: bool,
    connected: bool,
    pub(super) stale: bool,
    stream_had_connected: bool,
    checks_expanded_override: Option<bool>,
    thread_expanded_overrides: HashMap<String, bool>,
    load_generation: u64,
    connection_generation: u64,
    mermaid_plugin: MermaidMarkdownPlugin,
    pub(super) watch_subscription: Option<GitHubEventSubscription>,
    watch_pump_task: Option<Task<()>>,
    live_reload_task: Option<Task<()>>,
    load_task: Option<Task<()>>,
}

impl GitHubItemDetailView {
    /// Initializes a disconnected detail view for `item_id`.
    pub fn new(item_id: String, _window: &mut Window, _cx: &mut Context<Self>) -> Self {
        Self {
            item_id,
            detail: None,
            loading: false,
            error: None,
            deleted: false,
            connected: false,
            stale: false,
            stream_had_connected: false,
            checks_expanded_override: None,
            thread_expanded_overrides: HashMap::new(),
            load_generation: 0,
            connection_generation: 0,
            mermaid_plugin: MermaidMarkdownPlugin::new(),
            watch_subscription: None,
            watch_pump_task: None,
            live_reload_task: None,
            load_task: None,
        }
    }

    /// Returns the GitHub item ID rendered by this view.
    pub fn item_id(&self) -> &str {
        &self.item_id
    }

    /// Returns the loaded item title for window breadcrumbs.
    pub fn item_title(&self) -> Option<&str> {
        self.detail
            .as_ref()
            .map(|d| d.item.title.trim())
            .filter(|t| !t.is_empty())
    }

    /// Returns the currently loaded detail payload.
    pub fn detail(&self) -> Option<&GitHubItemDetailData> {
        self.detail.as_ref()
    }

    /// Returns true if the item was deleted or reported unavailable.
    pub fn is_deleted(&self) -> bool {
        self.deleted
    }

    /// Returns true when a debounced live reload is queued.
    #[cfg(test)]
    pub(crate) fn has_pending_live_reload(&self) -> bool {
        self.live_reload_task.is_some()
    }

    /// Returns whether the collapsible CI Checks card is currently expanded.
    pub fn checks_expanded(&self) -> bool {
        if let Some(override_val) = self.checks_expanded_override {
            return override_val;
        }
        self.default_checks_expanded()
    }

    /// Returns whether the inline review thread `thread_key` is currently expanded.
    pub fn is_thread_expanded(&self, thread_key: &str) -> bool {
        if let Some(override_val) = self.thread_expanded_overrides.get(thread_key).copied() {
            return override_val;
        }
        let Some(detail) = &self.detail else {
            return false;
        };
        build_timeline(&detail.comments).into_iter().any(|item| {
            matches!(
                item.entry,
                TimelineEntry::InlineThread(ref group)
                    if group.thread_key == thread_key && !group.is_resolved
            )
        })
    }

    /// Updates connection state and starts or cancels the live watch stream accordingly.
    pub fn set_connected(&mut self, connected: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.connected == connected {
            return;
        }
        self.connected = connected;
        if !connected {
            self.stop_live_and_tasks();
            self.loading = false;
            if self.detail.is_some() {
                self.stale = true;
            }
            cx.notify();
            return;
        }
        self.start_watch_stream(window, cx);
        if self.detail.is_none() || self.error.is_some() || self.stale {
            self.reload_internal(self.detail.is_none(), cx);
        }
    }

    /// Clears cached detail state, disclosure overrides, and streams for a fresh connection.
    pub fn reset_for_connection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.reset_with_connection(self.connected, window, cx);
    }

    pub(crate) fn reset_with_connection(
        &mut self,
        connected: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.stop_live_and_tasks();
        self.connected = connected;
        self.detail = None;
        self.loading = false;
        self.error = None;
        self.deleted = false;
        self.stale = false;
        self.stream_had_connected = false;
        self.checks_expanded_override = None;
        self.thread_expanded_overrides.clear();
        if connected {
            self.start_watch_stream(window, cx);
            self.reload_internal(true, cx);
        } else {
            cx.notify();
        }
    }

    /// Drops active RPC tasks and stream subscriptions without requiring a window reference.
    pub fn disconnect_for_connection(&mut self, cx: &mut Context<Self>) {
        self.stop_live_and_tasks();
        self.loading = false;
        self.connected = false;
        if self.detail.is_some() {
            self.stale = true;
        }
        cx.notify();
    }

    /// Reloads item details immediately when connected, restarting the watch stream if stopped.
    pub fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.connected && self.watch_subscription.is_none() {
            self.start_watch_stream(window, cx);
        }
        self.reload_internal(self.detail.is_none(), cx);
    }

    /// Reloads item details after connection recovery when missing, stale, or errored.
    pub fn reload_if_needed_on_recovery(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.connected = true;
        if self.watch_subscription.is_none() {
            self.start_watch_stream(window, cx);
        }
        if self.load_task.is_none() && (self.error.is_some() || self.detail.is_none() || self.stale)
        {
            self.reload_internal(self.detail.is_none(), cx);
        }
    }

    fn default_checks_expanded(&self) -> bool {
        let Some(detail) = &self.detail else {
            return false;
        };
        detail.item.checks_failed > 0
            || detail.item.checks_pending > 0
            || detail.check_runs.iter().any(|run| {
                matches!(
                    classify_check_run(run),
                    CheckGroupKind::Failed | CheckGroupKind::Pending
                )
            })
    }

    fn toggle_checks_expanded(&mut self, cx: &mut Context<Self>) {
        let next = !self.checks_expanded();
        self.checks_expanded_override = Some(next);
        cx.notify();
    }

    fn toggle_thread_expanded(
        &mut self,
        thread_key: String,
        default_expanded: bool,
        cx: &mut Context<Self>,
    ) {
        let current = self
            .thread_expanded_overrides
            .get(&thread_key)
            .copied()
            .unwrap_or(default_expanded);
        self.thread_expanded_overrides.insert(thread_key, !current);
        cx.notify();
    }

    fn stop_live_and_tasks(&mut self) {
        self.load_generation = self.load_generation.wrapping_add(1);
        self.connection_generation = self.connection_generation.wrapping_add(1);
        self.watch_pump_task = None;
        self.watch_subscription = None;
        self.live_reload_task = None;
        self.load_task = None;
    }

    fn start_watch_stream(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.watch_pump_task = None;
        self.watch_subscription = None;
        self.stream_had_connected = false;
        if !self.connected {
            return;
        }
        let filter = GitHubWatchFilter {
            item_id: self.item_id.clone(),
            ..Default::default()
        };
        let sub = cx.read_global::<GrpcClient, _>(|client, _| client.watch_github_events(filter));
        let rx = sub.receiver.clone();
        let conn_gen = self.connection_generation;
        self.watch_subscription = Some(sub);
        self.watch_pump_task = Some(cx.spawn_in(window, async move |view, cx| {
            while let Ok(stream_ev) = rx.recv().await {
                let res = view.update_in(cx, |this, _window, cx| {
                    if this.connection_generation != conn_gen || !this.connected {
                        return;
                    }
                    this.handle_watch_event(stream_ev, cx);
                });
                if res.is_err() {
                    break;
                }
            }
        }));
    }

    fn matches_repo(&self, repo_full_name: &str) -> bool {
        let target = repo_full_name.trim();
        if target.is_empty() {
            return false;
        }
        self.item_id
            .split_once('#')
            .is_some_and(|(repo, _)| repo.eq_ignore_ascii_case(target))
    }

    fn mark_deleted(&mut self, cx: &mut Context<Self>) {
        self.load_generation = self.load_generation.wrapping_add(1);
        self.load_task = None;
        self.live_reload_task = None;
        self.detail = None;
        self.loading = false;
        self.error = None;
        self.deleted = true;
        cx.notify();
    }

    pub(super) fn handle_watch_event(
        &mut self,
        stream_ev: StreamEvent<GitHubEventRecord>,
        cx: &mut Context<Self>,
    ) {
        match stream_ev {
            StreamEvent::Connected => {
                if self.stream_had_connected {
                    self.live_reload_task = None;
                    self.reload_internal(false, cx);
                } else {
                    self.stream_had_connected = true;
                }
            }
            StreamEvent::Reconnecting { .. } => {}
            StreamEvent::Failed(err) => {
                self.watch_subscription = None;
                self.watch_pump_task = None;
                self.error = Some(err.to_string());
                cx.notify();
            }
            StreamEvent::Item(ev) => match ev.kind {
                GitHubEventKind::Connected
                | GitHubEventKind::Unspecified
                | GitHubEventKind::RepoUpdated => {}
                GitHubEventKind::ItemDeleted if ev.item_id == self.item_id => {
                    self.mark_deleted(cx);
                }
                GitHubEventKind::ItemUpdated if ev.deleted && ev.item_id == self.item_id => {
                    self.mark_deleted(cx);
                }
                GitHubEventKind::ItemDeleted => {}
                GitHubEventKind::ResyncRequired => {
                    self.live_reload_task = None;
                    self.reload_internal(false, cx);
                }
                GitHubEventKind::Reconciled => {
                    if ev.item_id == self.item_id
                        || (ev.item_id.is_empty()
                            && (ev.repo_full_name.is_empty()
                                || self.matches_repo(&ev.repo_full_name)))
                    {
                        self.schedule_live_reload(cx);
                    }
                }
                GitHubEventKind::ItemUpdated
                | GitHubEventKind::CommentUpdated
                | GitHubEventKind::CommentDeleted
                | GitHubEventKind::ChecksUpdated => {
                    if ev.item_id == self.item_id
                        || (ev.item_id.is_empty() && self.matches_repo(&ev.repo_full_name))
                    {
                        self.schedule_live_reload(cx);
                    }
                }
            },
        }
    }

    fn schedule_live_reload(&mut self, cx: &mut Context<Self>) {
        if !self.connected {
            return;
        }
        let conn_gen = self.connection_generation;
        self.live_reload_task = Some(cx.spawn(async move |view, cx| {
            cx.background_executor().timer(LIVE_RELOAD_DEBOUNCE).await;
            let _ = view.update(cx, |this, cx| {
                if this.connection_generation != conn_gen || !this.connected {
                    return;
                }
                this.live_reload_task = None;
                this.reload_internal(false, cx);
            });
        }));
    }

    fn reload_internal(&mut self, show_spinner: bool, cx: &mut Context<Self>) {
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
        let id = self.item_id.clone();
        let call = cx.read_global::<GrpcClient, _>(|client, _| client.get_github_item(id));
        self.load_task = Some(cx.spawn(async move |view, cx| {
            let outcome = call.recv().await;
            let _ = view.update(cx, |this, cx| {
                if this.connection_generation != conn_gen || this.load_generation != load_gen {
                    return;
                }
                this.loading = false;
                this.load_task = None;
                match outcome {
                    Ok(data) => {
                        this.detail = Some(data);
                        this.error = None;
                        this.deleted = false;
                        this.stale = false;
                    }
                    Err(ApiError::Status {
                        code: tonic::Code::NotFound,
                        ..
                    }) => {
                        this.detail = None;
                        this.error = None;
                        this.deleted = true;
                        this.stale = false;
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

    fn navigate_to_github_inbox(&self, cx: &mut Context<Self>) {
        cx.emit(GitHubItemDetailEvent::Navigate(AppRoute::GitHub));
    }

    fn render_header(
        &self,
        item: &GitHubItemRecord,
        now: i64,
        palette: ThemePalette,
    ) -> AnyElement {
        let state_style = github_item_state_style(&item.state, item.is_draft, palette);
        let item_icon = github_item_icon(&item.kind, &item.state, item.is_draft);
        let is_pr = item.kind.eq_ignore_ascii_case("pr");
        let branch_chip = is_pr
            .then(|| format_pr_branch_label(&item.head_ref, &item.base_ref))
            .flatten();
        let sha_short = is_pr.then(|| short_sha(&item.head_sha)).flatten();
        let show_diff_stats =
            is_pr || item.additions > 0 || item.deletions > 0 || item.changed_files > 0;
        let review_badge = github_review_decision_style(&item.review_decision, palette);
        let checks_badge = github_checks_badge(
            &item.checks_state,
            item.checks_passed,
            item.checks_failed,
            item.checks_pending,
            palette,
        );
        let safe_url = valid_http_url(&item.url);
        let ref_label = if item.repo_full_name.trim().is_empty() {
            item.id.clone()
        } else {
            format!("{} #{}", item.repo_full_name, item.number)
        };

        v_flex()
            .w_full()
            .min_w_0()
            .gap(px(10.))
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_start()
                    .justify_between()
                    .gap(px(12.))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(4.))
                            .child(
                                h_flex()
                                    .w_full()
                                    .min_w_0()
                                    .items_center()
                                    .gap(px(6.))
                                    .child(lucide_icon(item_icon, px(ICON_ROW), state_style.fg))
                                    .child(
                                        div()
                                            .font_family(MONO_FONT)
                                            .text_size(px(Metrics::TYPE_META))
                                            .text_color(palette.fg_subtle)
                                            .child(ref_label),
                                    ),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .text_size(px(Metrics::TYPE_DISPLAY))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette.fg)
                                    .child(item.title.clone()),
                            ),
                    )
                    .when_some(safe_url, |el, url| {
                        el.child(
                            div()
                                .flex_shrink_0()
                                .debug_selector(|| "github-detail-open-external".to_string())
                                .child(action_button(
                                    ActionButtonSpec {
                                        id: "github-detail-open-github".into(),
                                        label: Some("Open on GitHub".into()),
                                        icon: Some(IconName::ExternalLink),
                                        variant: ActionVariant::Secondary,
                                        size: ActionSize::Standard,
                                        disabled: false,
                                        tooltip: None,
                                        palette,
                                    },
                                    move |_, cx| {
                                        cx.open_url(&url);
                                    },
                                )),
                        )
                    }),
            )
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.))
                    .child(tone_badge(state_style.label, state_style.into()))
                    .when_some(review_badge, |el, badge| {
                        el.child(tone_badge(badge.label, badge.into()))
                    })
                    .when_some(checks_badge, |el, badge| {
                        el.child(render_checks_pill(badge))
                    })
                    .when(!item.author_login.trim().is_empty(), |el| {
                        el.child(
                            div()
                                .font_family(MONO_FONT)
                                .text_size(px(Metrics::TYPE_META))
                                .text_color(palette.fg_muted)
                                .child(format!("@{}", item.author_login)),
                        )
                    })
                    .when_some(item.github_created_at, |el, _| {
                        el.child(
                            div()
                                .font_family(MONO_FONT)
                                .text_size(px(Metrics::TYPE_META))
                                .text_color(palette.fg_subtle)
                                .child(format!(
                                    "opened {}",
                                    relative_time_label(item.github_created_at, now)
                                )),
                        )
                    })
                    .when_some(branch_chip, |el, branch| {
                        el.child(neutral_badge(branch, palette).font_family(MONO_FONT))
                    })
                    .when_some(sha_short, |el, sha| {
                        el.child(neutral_badge(sha.to_string(), palette).font_family(MONO_FONT))
                    })
                    .when(show_diff_stats, |el| {
                        el.child(
                            h_flex()
                                .flex_shrink_0()
                                .items_center()
                                .gap(px(6.))
                                .font_family(MONO_FONT)
                                .text_size(px(Metrics::TYPE_META))
                                .child(
                                    div()
                                        .text_color(palette.ok)
                                        .child(format!("+{}", item.additions)),
                                )
                                .child(
                                    div()
                                        .text_color(palette.danger)
                                        .child(format!("-{}", item.deletions)),
                                )
                                .child(
                                    div()
                                        .text_color(palette.fg_subtle)
                                        .child(format!("({} files)", item.changed_files)),
                                ),
                        )
                    })
                    .when_some(item.parent_number, |el, parent| {
                        el.child(
                            neutral_badge(format!("parent #{parent}"), palette)
                                .font_family(MONO_FONT),
                        )
                    })
                    .when(item.sub_issues_total > 0, |el| {
                        el.child(
                            neutral_badge(
                                format!(
                                    "sub-issues {}/{}",
                                    item.sub_issues_completed, item.sub_issues_total
                                ),
                                palette,
                            )
                            .font_family(MONO_FONT),
                        )
                    })
                    .children(
                        item.labels
                            .iter()
                            .map(|label| neutral_badge(label.clone(), palette)),
                    ),
            )
            .into_any_element()
    }

    fn render_body_card(&self, item: &GitHubItemRecord, palette: ThemePalette) -> AnyElement {
        let body = if item.body.trim().is_empty() {
            div()
                .text_size(px(Metrics::TYPE_DESC))
                .text_color(palette.fg_subtle)
                .child("No description provided.")
                .into_any_element()
        } else {
            markdown_view(
                "github-item-body-md",
                item.body.clone(),
                self.mermaid_plugin.clone(),
                palette,
            )
            .into_any_element()
        };
        surface_card(palette)
            .p(px(16.))
            .child(body)
            .into_any_element()
    }

    fn render_checks_card(
        &self,
        detail: &GitHubItemDetailData,
        palette: ThemePalette,
        cx: &Context<Self>,
    ) -> AnyElement {
        let expanded = self.checks_expanded();
        let grouped = group_checks(&detail.check_runs);
        let rollup_badge = github_checks_badge(
            &detail.item.checks_state,
            detail.item.checks_passed,
            detail.item.checks_failed,
            detail.item.checks_pending,
            palette,
        );
        let total = detail.check_runs.len();
        let view = cx.entity();
        let chevron = if expanded {
            IconName::ChevronDown
        } else {
            IconName::ChevronRight
        };

        let header = h_flex()
            .id("github-detail-checks-toggle")
            .debug_selector(|| "github-detail-checks-toggle".to_string())
            .w_full()
            .min_w_0()
            .px(px(14.))
            .py(px(10.))
            .items_center()
            .justify_between()
            .gap(px(10.))
            .cursor_pointer()
            .hover(move |s| s.bg(palette.hover))
            .on_click(move |_, _, cx| {
                view.update(cx, |this, cx| this.toggle_checks_expanded(cx));
            })
            .child(
                h_flex()
                    .items_center()
                    .gap(px(8.))
                    .child(lucide_icon(chevron, px(ICON_MICRO), palette.fg_subtle))
                    .child(
                        div()
                            .text_size(px(Metrics::TYPE_UI))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette.fg)
                            .child("CI Checks"),
                    )
                    .when(total > 0, |el| {
                        el.child(
                            div()
                                .font_family(MONO_FONT)
                                .text_size(px(Metrics::TYPE_META))
                                .text_color(palette.fg_subtle)
                                .child(format!("{total} runs")),
                        )
                    }),
            )
            .when_some(rollup_badge, |el, badge| {
                el.child(render_checks_pill(badge))
            });

        let sections = [
            CheckSectionSpec {
                label: "Failed",
                tone: ToneStyle {
                    bg: palette.danger_bg,
                    border: palette.danger_border,
                    fg: palette.danger,
                },
                icon: IconName::CircleX,
                runs: &grouped.failed,
            },
            CheckSectionSpec {
                label: "Pending",
                tone: ToneStyle {
                    bg: palette.warn_bg,
                    border: palette.warn_border,
                    fg: palette.warn,
                },
                icon: IconName::Clock,
                runs: &grouped.pending,
            },
            CheckSectionSpec {
                label: "Passed",
                tone: ToneStyle {
                    bg: palette.ok_bg,
                    border: palette.ok_border,
                    fg: palette.ok,
                },
                icon: IconName::CircleCheck,
                runs: &grouped.passed,
            },
            CheckSectionSpec {
                label: "Other",
                tone: ToneStyle {
                    bg: palette.surface_2,
                    border: palette.border,
                    fg: palette.fg_muted,
                },
                icon: IconName::Info,
                runs: &grouped.neutral,
            },
        ];

        let mut card = surface_card(palette).child(header);
        if expanded {
            let mut body = v_flex()
                .w_full()
                .min_w_0()
                .border_t_1()
                .border_color(palette.border_subtle)
                .px(px(14.))
                .py(px(10.))
                .gap(px(10.))
                .debug_selector(|| "github-detail-checks-body".to_string());

            let has_runs = !detail.check_runs.is_empty();
            if !has_runs {
                body = body.child(
                    div()
                        .text_size(px(Metrics::TYPE_DESC))
                        .text_color(palette.fg_subtle)
                        .child("No individual check run records loaded for this head commit."),
                );
            } else {
                for section in sections {
                    if section.runs.is_empty() {
                        continue;
                    }
                    body = body.child(render_check_section(section, palette));
                }
            }
            card = card.child(body);
        }

        card.into_any_element()
    }

    fn render_timeline_card(
        &self,
        comments: &[GitHubCommentRecord],
        now: i64,
        palette: ThemePalette,
        cx: &Context<Self>,
    ) -> AnyElement {
        let timeline = build_timeline(comments);
        if timeline.is_empty() {
            return surface_card(palette)
                .p(px(16.))
                .child(
                    div()
                        .text_size(px(Metrics::TYPE_DESC))
                        .text_color(palette.fg_subtle)
                        .child("No comments or reviews yet."),
                )
                .into_any_element();
        }

        let mut stack = v_flex().w_full().min_w_0().gap(px(12.));
        for item in timeline {
            let entry_el = match item.entry {
                TimelineEntry::Comment(comment) => self.render_comment_card(&comment, now, palette),
                TimelineEntry::InlineThread(group) => {
                    self.render_inline_thread_card(group, now, palette, cx)
                }
            };
            stack = stack.child(entry_el);
        }
        stack.into_any_element()
    }

    fn render_comment_card(
        &self,
        comment: &GitHubCommentRecord,
        now: i64,
        palette: ThemePalette,
    ) -> AnyElement {
        let dbg_id = comment.id.clone();
        let kind_label = comment_kind_label(&comment.comment_kind);
        let review_tone = review_state_tone(&comment.review_state, palette);
        let safe_url = valid_http_url(&comment.url);

        surface_card(palette)
            .id(SharedString::from(format!("github-comment-{}", comment.id)))
            .debug_selector(move || format!("github-comment-{dbg_id}"))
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
                                    .flex_wrap()
                                    .items_center()
                                    .gap(px(6.))
                                    .when(!comment.author_login.trim().is_empty(), |el| {
                                        el.child(
                                            div()
                                                .font_family(MONO_FONT)
                                                .text_size(px(Metrics::TYPE_META))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(palette.fg)
                                                .child(format!("@{}", comment.author_login)),
                                        )
                                    })
                                    .when(!comment.author_association.trim().is_empty(), |el| {
                                        el.child(neutral_badge(
                                            comment.author_association.to_ascii_lowercase(),
                                            palette,
                                        ))
                                    })
                                    .when_some(kind_label, |el, label| {
                                        el.child(neutral_badge(label, palette))
                                    })
                                    .when_some(review_tone, |el, badge| {
                                        el.child(tone_badge(badge.label, badge.tone))
                                    })
                                    .when(comment.github_created_at.is_some(), |el| {
                                        el.child(
                                            div()
                                                .font_family(MONO_FONT)
                                                .text_size(px(Metrics::TYPE_META))
                                                .text_color(palette.fg_subtle)
                                                .child(relative_time_label(
                                                    comment.github_created_at,
                                                    now,
                                                )),
                                        )
                                    }),
                            )
                            .when_some(safe_url, |el, url| {
                                el.child(render_external_link_icon(
                                    format!("github-comment-ext-{}", comment.id),
                                    url,
                                    palette,
                                ))
                            }),
                    )
                    .when(!comment.body.trim().is_empty(), |el| {
                        el.child(markdown_view(
                            SharedString::from(format!("github-comment-md-{}", comment.id)),
                            comment.body.clone(),
                            self.mermaid_plugin.clone(),
                            palette,
                        ))
                    }),
            )
            .into_any_element()
    }

    fn render_inline_thread_card(
        &self,
        group: InlineThreadGroup,
        now: i64,
        palette: ThemePalette,
        cx: &Context<Self>,
    ) -> AnyElement {
        let default_expanded = !group.is_resolved;
        let expanded = self
            .thread_expanded_overrides
            .get(&group.thread_key)
            .copied()
            .unwrap_or(default_expanded);
        let thread_key = group.thread_key.clone();
        let dbg_toggle_key = thread_key.clone();
        let dbg_body_key = thread_key.clone();
        let location = format_thread_location(&group);
        let sha_short = short_sha(&group.commit_sha).map(str::to_string);
        let reply_count = group.comments.len();
        let chevron = if expanded {
            IconName::ChevronDown
        } else {
            IconName::ChevronRight
        };
        let view = cx.entity();

        let header = h_flex()
            .id(SharedString::from(format!(
                "github-thread-toggle-{thread_key}"
            )))
            .debug_selector(move || format!("github-thread-toggle-{dbg_toggle_key}"))
            .w_full()
            .min_w_0()
            .px(px(14.))
            .py(px(10.))
            .items_center()
            .justify_between()
            .gap(px(8.))
            .cursor_pointer()
            .hover(move |s| s.bg(palette.hover))
            .on_click(move |_, _, cx| {
                let key = thread_key.clone();
                view.update(cx, |this, cx| {
                    this.toggle_thread_expanded(key, default_expanded, cx);
                });
            })
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.))
                    .child(lucide_icon(chevron, px(ICON_MICRO), palette.fg_subtle))
                    .child(
                        div()
                            .font_family(MONO_FONT)
                            .text_size(px(Metrics::TYPE_META))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette.fg)
                            .child(location),
                    )
                    .when_some(sha_short, |el, sha| {
                        el.child(neutral_badge(sha, palette).font_family(MONO_FONT))
                    })
                    .child(
                        div()
                            .font_family(MONO_FONT)
                            .text_size(px(Metrics::TYPE_META))
                            .text_color(palette.fg_subtle)
                            .child(if reply_count == 1 {
                                "1 comment".to_string()
                            } else {
                                format!("{reply_count} comments")
                            }),
                    ),
            )
            .when(group.is_resolved, |el| {
                el.child(tone_badge(
                    "resolved",
                    ToneStyle {
                        bg: palette.ok_bg,
                        border: palette.ok_border,
                        fg: palette.ok,
                    },
                ))
            });

        let mut card = surface_card(palette).child(header);
        if expanded {
            let mut body = v_flex()
                .w_full()
                .min_w_0()
                .border_t_1()
                .border_color(palette.border_subtle)
                .p(px(14.))
                .gap(px(10.))
                .debug_selector(move || format!("github-thread-body-{dbg_body_key}"));

            if !group.diff_hunk.is_empty() {
                body = body.child(render_diff_hunk(
                    &group.thread_key,
                    &group.diff_hunk,
                    palette,
                ));
            }

            for (idx, comment) in group.comments.iter().enumerate() {
                let dbg_id = comment.id.clone();
                let safe_url = valid_http_url(&comment.url);
                let mut row = v_flex()
                    .id(SharedString::from(format!("github-comment-{}", comment.id)))
                    .debug_selector(move || format!("github-comment-{dbg_id}"))
                    .w_full()
                    .min_w_0()
                    .gap(px(6.));
                if idx > 0 {
                    row = row
                        .pl(px(12.))
                        .border_l_2()
                        .border_color(palette.border_subtle);
                }
                row = row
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
                                    .when(!comment.author_login.trim().is_empty(), |el| {
                                        el.child(
                                            div()
                                                .font_family(MONO_FONT)
                                                .text_size(px(Metrics::TYPE_META))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(palette.fg)
                                                .child(format!("@{}", comment.author_login)),
                                        )
                                    })
                                    .when(idx > 0, |el| el.child(neutral_badge("reply", palette)))
                                    .when(comment.github_created_at.is_some(), |el| {
                                        el.child(
                                            div()
                                                .font_family(MONO_FONT)
                                                .text_size(px(Metrics::TYPE_META))
                                                .text_color(palette.fg_subtle)
                                                .child(relative_time_label(
                                                    comment.github_created_at,
                                                    now,
                                                )),
                                        )
                                    }),
                            )
                            .when_some(safe_url, |el, url| {
                                el.child(render_external_link_icon(
                                    format!("github-comment-ext-{}", comment.id),
                                    url,
                                    palette,
                                ))
                            }),
                    )
                    .when(!comment.body.trim().is_empty(), |el| {
                        el.child(markdown_view(
                            SharedString::from(format!("github-comment-md-{}", comment.id)),
                            comment.body.clone(),
                            self.mermaid_plugin.clone(),
                            palette,
                        ))
                    });
                body = body.child(row);
            }
            card = card.child(body);
        }

        card.into_any_element()
    }
}

fn render_check_section(section: CheckSectionSpec<'_>, palette: ThemePalette) -> AnyElement {
    let mut col =
        v_flex()
            .w_full()
            .min_w_0()
            .gap(px(6.))
            .child(h_flex().items_center().gap(px(6.)).child(tone_badge(
                format!("{} ({})", section.label, section.runs.len()),
                section.tone,
            )));

    for run in section.runs {
        let safe_url = valid_http_url(&run.details_url);
        let status_label = check_status_label(run);
        let duration = format_duration_secs(run.started_at, run.completed_at);
        col = col.child(
            h_flex()
                .w_full()
                .min_w_0()
                .px(px(10.))
                .py(px(7.))
                .rounded(px(Metrics::RADIUS_SM))
                .bg(palette.surface_2)
                .border_1()
                .border_color(palette.border_subtle)
                .items_center()
                .justify_between()
                .gap(px(10.))
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .items_start()
                        .gap(px(8.))
                        .child(div().pt(px(2.)).flex_shrink_0().child(lucide_icon(
                            section.icon,
                            px(ICON_MICRO),
                            section.tone.fg,
                        )))
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap(px(2.))
                                .child(
                                    h_flex()
                                        .w_full()
                                        .min_w_0()
                                        .flex_wrap()
                                        .items_center()
                                        .gap(px(6.))
                                        .child(
                                            div()
                                                .font_family(MONO_FONT)
                                                .text_size(px(Metrics::TYPE_META))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(palette.fg)
                                                .child(run.name.clone()),
                                        )
                                        .when(!run.app_name.trim().is_empty(), |el| {
                                            el.child(
                                                div()
                                                    .text_size(px(Metrics::TYPE_META))
                                                    .text_color(palette.fg_subtle)
                                                    .child(run.app_name.clone()),
                                            )
                                        }),
                                )
                                .when(!run.summary.trim().is_empty(), |el| {
                                    el.child(
                                        div()
                                            .text_size(px(Metrics::TYPE_META))
                                            .text_color(palette.fg_muted)
                                            .child(run.summary.clone()),
                                    )
                                }),
                        ),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap(px(8.))
                        .when_some(duration, |el, dur| {
                            el.child(
                                div()
                                    .font_family(MONO_FONT)
                                    .text_size(px(Metrics::TYPE_META))
                                    .text_color(palette.fg_subtle)
                                    .child(dur),
                            )
                        })
                        .when(!status_label.is_empty(), |el| {
                            el.child(
                                div()
                                    .font_family(MONO_FONT)
                                    .text_size(px(Metrics::TYPE_META))
                                    .text_color(section.tone.fg)
                                    .child(status_label),
                            )
                        })
                        .when_some(safe_url, |el, url| {
                            el.child(render_external_link_icon(
                                format!("github-check-ext-{}", run.id),
                                url,
                                palette,
                            ))
                        }),
                ),
        );
    }

    col.into_any_element()
}

fn render_diff_hunk(thread_key: &str, diff_hunk: &str, palette: ThemePalette) -> AnyElement {
    let dbg_hunk = thread_key.to_string();
    let dbg_scroll = thread_key.to_string();
    let mut lines_col = v_flex()
        .min_w_full()
        .debug_selector(move || format!("github-thread-hunk-{dbg_hunk}"));
    for line in diff_hunk.lines() {
        let colors = if line.starts_with("@@") {
            DiffLineColors {
                bg: palette.diff_hunk_bg,
                fg: palette.fg_muted,
            }
        } else if line.starts_with('+') && !line.starts_with("+++") {
            DiffLineColors {
                bg: palette.diff_add_bg,
                fg: palette.diff_add_fg,
            }
        } else if line.starts_with('-') && !line.starts_with("---") {
            DiffLineColors {
                bg: palette.diff_del_bg,
                fg: palette.diff_del_fg,
            }
        } else {
            DiffLineColors {
                bg: palette.surface_2,
                fg: palette.fg_muted,
            }
        };
        lines_col = lines_col.child(
            div()
                .w_full()
                .px(px(8.))
                .py(px(1.))
                .bg(colors.bg)
                .font_family(MONO_FONT)
                .text_size(px(Metrics::TYPE_META))
                .text_color(colors.fg)
                .whitespace_nowrap()
                .child(line.to_string()),
        );
    }

    div()
        .w_full()
        .min_w_0()
        .rounded(px(Metrics::RADIUS_SM))
        .border_1()
        .border_color(palette.border_subtle)
        .bg(palette.surface_2)
        .overflow_hidden()
        .debug_selector(move || format!("github-thread-hunk-scroll-{dbg_scroll}"))
        .child(HorizontalScrollViewport::new(
            SharedString::from(format!("github-thread-hunk-viewport-{thread_key}")),
            lines_col,
        ))
        .into_any_element()
}

impl Render for GitHubItemDetailView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = ThemePalette::for_mode(cx.theme().mode);
        let now = now_unix_secs();

        let mut content = v_flex().w_full().min_w_0().gap(px(Metrics::SECTION_GAP));

        if self.deleted {
            let view = cx.entity();
            let back_btn = action_button(
                ActionButtonSpec {
                    id: "github-detail-back-inbox".into(),
                    label: Some("Back to GitHub".into()),
                    icon: Some(IconName::ArrowLeft),
                    variant: ActionVariant::Secondary,
                    size: ActionSize::Standard,
                    disabled: false,
                    tooltip: None,
                    palette,
                },
                move |_, cx| {
                    view.update(cx, |this, cx| this.navigate_to_github_inbox(cx));
                },
            );
            content = content.child(
                surface_card(palette)
                    .debug_selector(|| "github-detail-deleted".to_string())
                    .child(empty_state(
                        IconName::CircleAlert,
                        "Item unavailable",
                        "This GitHub item was deleted or is no longer available.",
                        Some(back_btn),
                        palette,
                    )),
            );
        } else if let Some(err) = &self.error {
            let view = cx.entity();
            content = content.child(error_panel(
                "github-detail-error",
                err.clone(),
                palette,
                Some(Box::new(move |window, cx| {
                    view.update(cx, |this, cx| this.reload(window, cx));
                })),
            ));
        } else if !self.connected {
            content = content.child(surface_card(palette).child(empty_state(
                IconName::Unplug,
                "Connection required",
                "Connect to Krakozhia in Settings to view GitHub item details.",
                None,
                palette,
            )));
        } else if self.loading && self.detail.is_none() {
            content = content.child(surface_card(palette).child(empty_state(
                IconName::GitPullRequest,
                "Loading GitHub item",
                "Fetching item metadata, CI checks, and timeline...",
                None,
                palette,
            )));
        }

        if !self.deleted
            && let Some(detail) = &self.detail
        {
            content = content
                .child(self.render_header(&detail.item, now, palette))
                .child(self.render_body_card(&detail.item, palette));
            if has_checks_section(detail) {
                content = content.child(self.render_checks_card(detail, palette, cx));
            }
            content = content
                .child(
                    div()
                        .text_size(px(Metrics::TYPE_DESC))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.fg_muted)
                        .child("Timeline"),
                )
                .child(self.render_timeline_card(&detail.comments, now, palette, cx));
        }

        div()
            .id("github-item-detail")
            .relative()
            .size_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .debug_selector(|| "github-detail-vbar".to_string())
            .child(
                VerticalScrollViewport::new("github-item-detail-scroll", content)
                    .size_full()
                    .content_p(px(Metrics::PAGE_EDGE)),
            )
    }
}
