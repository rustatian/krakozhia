use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, ScrollHandle,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window, div, px,
};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::{ActiveTheme as _, h_flex, v_flex};
use gpui_kit_assets::IconName;

use crate::api::{GrpcClient, SearchKind, SearchQuery, SearchResult, SearchResultItem};
use crate::assets::{ICON_ROW, lucide_icon};
use crate::state::{AppRoute, WorkspaceState, WorkspaceStoreGlobal};
use crate::theme::{MONO_FONT, ThemePalette};

use super::actions::{
    CloseOverlay, ConfirmSelection, MoveSelectionDown, MoveSelectionUp, SEARCH_CONTEXT,
};
use super::kit::{
    ActionButtonSpec, ActionSize, ActionVariant, Metrics, SegmentOption, action_button,
    error_panel, keycap, neutral_badge, segmented_control,
};

const DEFAULT_SEARCH_DEBOUNCE: Duration = Duration::from_millis(180);
const DEFAULT_SEARCH_LIMIT: i32 = 25;
const MAX_EMPTY_LOCAL_ITEMS: usize = 20;
const MAX_EMPTY_REVIEWS: usize = 4;
const MAX_EMPTY_TUTORIALS: usize = 2;
const MAX_EMPTY_PROJECTS: usize = 3;
const MAX_FILTERED_LOCAL_ITEMS: usize = 10;

struct PageQuickJump {
    title: &'static str,
    subtitle: &'static str,
    icon: IconName,
    route: AppRoute,
}

struct CommandQuickJump {
    title: &'static str,
    subtitle: &'static str,
    icon: IconName,
    action: PaletteAction,
}

/// Instant local command triggered from the `Cmd+K` palette.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaletteAction {
    ToggleRail,
    CycleTheme,
}

/// Events emitted when a Command Search selection or close action fires.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandSearchEvent {
    Navigate(AppRoute),
    OpenExternalUrl(String),
    RunAction(PaletteAction),
    Close,
}

#[derive(Clone)]
struct LocalQuickItem {
    kind_label: &'static str,
    icon: IconName,
    title: String,
    subtitle: String,
    search_text: String,
    event: CommandSearchEvent,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ExecutedQuery {
    query: String,
    kind: SearchKind,
}

/// Modal `Cmd+K` hybrid search palette over `KnowledgeService.Search`.
pub struct CommandSearch {
    pub(crate) query_input: Entity<InputState>,
    pub(crate) kind: SearchKind,
    pub(crate) result: SearchResult,
    pub(crate) selected_index: usize,
    pub(crate) loading: bool,
    pub(crate) error: Option<String>,
    user_moved_selection: bool,
    last_executed: Option<ExecutedQuery>,
    pending_search_task: Option<Task<()>>,
    scroll_handle: ScrollHandle,
    focus_handle: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<CommandSearchEvent> for CommandSearch {}

impl Focusable for CommandSearch {
    fn focus_handle(&self, _cx: &gpui::App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

/// Resolves the navigation target for one search hit.
fn target_for_hit(hit: &SearchResultItem) -> Option<CommandSearchEvent> {
    match hit.kind.as_str() {
        "doc" => {
            let doc_id = if !hit.document_id.trim().is_empty() {
                hit.document_id.trim()
            } else {
                hit.id.trim()
            };
            if doc_id.is_empty() {
                None
            } else {
                Some(CommandSearchEvent::Navigate(AppRoute::Document {
                    id: doc_id.to_string(),
                }))
            }
        }
        "note" => {
            let note_id = hit.id.trim();
            if note_id.is_empty() {
                None
            } else {
                Some(CommandSearchEvent::Navigate(AppRoute::Note {
                    id: note_id.to_string(),
                }))
            }
        }
        "learning" => Some(CommandSearchEvent::Navigate(AppRoute::Learnings)),
        "resource" => Some(CommandSearchEvent::Navigate(AppRoute::Resources)),
        "github" => {
            let item_id = hit.id.trim();
            if !item_id.is_empty() {
                Some(CommandSearchEvent::Navigate(AppRoute::GitHubItem {
                    id: item_id.to_string(),
                }))
            } else if let Some(safe) = crate::ui::review::valid_http_url(&hit.url) {
                Some(CommandSearchEvent::OpenExternalUrl(safe))
            } else if !hit.project.trim().is_empty() {
                Some(CommandSearchEvent::Navigate(AppRoute::Project {
                    name: hit.project.trim().to_string(),
                }))
            } else {
                None
            }
        }
        _ => None,
    }
}

fn build_local_quick_items(
    query: &str,
    kind: SearchKind,
    workspace: Option<&WorkspaceState>,
) -> Vec<LocalQuickItem> {
    if kind != SearchKind::Default {
        return Vec::new();
    }

    let query_lower = query.trim().to_ascii_lowercase();
    let tokens: Vec<&str> = query_lower.split_whitespace().collect();

    let mut all = Vec::new();

    if let Some(ws) = workspace {
        let (max_reviews, max_tutorials, max_projects) = if tokens.is_empty() {
            (MAX_EMPTY_REVIEWS, MAX_EMPTY_TUTORIALS, MAX_EMPTY_PROJECTS)
        } else {
            (12, 8, 12)
        };
        for rev in ws.attention_reviews().into_iter().take(max_reviews) {
            let title = if rev.review.title.trim().is_empty() {
                rev.review.id.clone()
            } else {
                rev.review.title.clone()
            };
            let subtitle = format!("{} · {}", rev.review.project, rev.review.branch);
            let search_text =
                format!("review {} {} {}", title, subtitle, rev.review.id).to_ascii_lowercase();
            all.push(LocalQuickItem {
                kind_label: "review",
                icon: IconName::GitPullRequest,
                title,
                subtitle,
                search_text,
                event: CommandSearchEvent::Navigate(AppRoute::ReviewDetail {
                    id: rev.review.id.clone(),
                }),
            });
        }
        for tut in ws.tutorials.iter().take(max_tutorials) {
            let title = if tut.title.trim().is_empty() {
                tut.id.clone()
            } else {
                tut.title.clone()
            };
            let subtitle = tut.project.clone();
            let search_text =
                format!("tutorial {} {} {}", title, subtitle, tut.id).to_ascii_lowercase();
            all.push(LocalQuickItem {
                kind_label: "tutorial",
                icon: IconName::BookOpen,
                title,
                subtitle,
                search_text,
                event: CommandSearchEvent::Navigate(AppRoute::TutorialDetail {
                    id: tut.id.clone(),
                }),
            });
        }
        for proj in ws.projects.iter().take(max_projects) {
            let subtitle = format!(
                "{} open rev · {} docs · {} rules",
                proj.open_reviews, proj.documents, proj.active_learnings
            );
            let search_text = format!("project {} {}", proj.project, subtitle).to_ascii_lowercase();
            all.push(LocalQuickItem {
                kind_label: "project",
                icon: IconName::FolderGit2,
                title: proj.project.clone(),
                subtitle,
                search_text,
                event: CommandSearchEvent::Navigate(AppRoute::Project {
                    name: proj.project.clone(),
                }),
            });
        }
    }

    let pages = [
        PageQuickJump {
            title: "Dashboard",
            subtitle: "Overview & attention queue",
            icon: IconName::LayoutDashboard,
            route: AppRoute::Home,
        },
        PageQuickJump {
            title: "Reviews",
            subtitle: "Code review inbox",
            icon: IconName::GitPullRequest,
            route: AppRoute::Reviews,
        },
        PageQuickJump {
            title: "Tutorials",
            subtitle: "Learn the PR walkthroughs",
            icon: IconName::BookOpen,
            route: AppRoute::Tutorials,
        },
        PageQuickJump {
            title: "GitHub",
            subtitle: "Synced repositories, PRs, and issues",
            icon: IconName::FolderGit2,
            route: AppRoute::GitHub,
        },
        PageQuickJump {
            title: "Learnings",
            subtitle: "Engineering learnings triage",
            icon: IconName::Sparkles,
            route: AppRoute::Learnings,
        },
        PageQuickJump {
            title: "Resources",
            subtitle: "Curated engineering resources",
            icon: IconName::Bookmark,
            route: AppRoute::Resources,
        },
        PageQuickJump {
            title: "Instructions",
            subtitle: "Global repository guidelines",
            icon: IconName::ScrollText,
            route: AppRoute::Instructions,
        },
        PageQuickJump {
            title: "Prompts",
            subtitle: "Audit prompts and skills",
            icon: IconName::Terminal,
            route: AppRoute::Prompts,
        },
        PageQuickJump {
            title: "Jobs",
            subtitle: "Enrichment worker queue",
            icon: IconName::Activity,
            route: AppRoute::Jobs,
        },
        PageQuickJump {
            title: "Settings",
            subtitle: "gRPC endpoint & Keychain token",
            icon: IconName::Settings,
            route: AppRoute::Settings,
        },
    ];
    for page in pages {
        all.push(LocalQuickItem {
            kind_label: "page",
            icon: page.icon,
            title: page.title.to_string(),
            subtitle: page.subtitle.to_string(),
            search_text: format!("page {} {}", page.title, page.subtitle).to_ascii_lowercase(),
            event: CommandSearchEvent::Navigate(page.route),
        });
    }

    let commands = [
        CommandQuickJump {
            title: "Toggle Sidebar",
            subtitle: "Cmd+B or [",
            icon: IconName::PanelLeft,
            action: PaletteAction::ToggleRail,
        },
        CommandQuickJump {
            title: "Cycle Theme",
            subtitle: "Dark / Light / System",
            icon: IconName::Palette,
            action: PaletteAction::CycleTheme,
        },
    ];
    for cmd in commands {
        all.push(LocalQuickItem {
            kind_label: "command",
            icon: cmd.icon,
            title: cmd.title.to_string(),
            subtitle: cmd.subtitle.to_string(),
            search_text: format!("command {} {}", cmd.title, cmd.subtitle).to_ascii_lowercase(),
            event: CommandSearchEvent::RunAction(cmd.action),
        });
    }

    if tokens.is_empty() {
        all.truncate(MAX_EMPTY_LOCAL_ITEMS);
        return all;
    }

    all.into_iter()
        .filter(|item| tokens.iter().all(|tok| item.search_text.contains(tok)))
        .take(MAX_FILTERED_LOCAL_ITEMS)
        .collect()
}

fn icon_for_remote_kind(kind: &str) -> IconName {
    match kind {
        "doc" => IconName::FileText,
        "note" => IconName::ScrollText,
        "learning" => IconName::Sparkles,
        "resource" => IconName::Bookmark,
        "github" => IconName::GitPullRequest,
        _ => IconName::Search,
    }
}

fn format_timing_label(result: &SearchResult) -> String {
    let degraded_suffix = if result.degraded { " · degraded" } else { "" };
    format!(
        "{} hits · {:.0} ms query / {:.0} ms rerank{}",
        result.hits.len(),
        result.query_ms,
        result.rerank_ms,
        degraded_suffix
    )
}

struct VisibleQueryState {
    query: String,
    remote_len: usize,
}

fn scroll_child_index(query_empty: bool, remote_len: usize, item_idx: usize) -> usize {
    if query_empty || item_idx >= remote_len {
        item_idx + 1
    } else {
        item_idx
    }
}

impl CommandSearch {
    /// Creates the Command Search overlay entity and wires input change subscriptions.
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let query_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(
                "Search docs, notes, GitHub, and resources (use Learnings tab for learnings)...",
            )
        });
        let sub = cx.subscribe_in(
            &query_input,
            window,
            |this, _, event: &InputEvent, _window, cx| {
                if matches!(event, InputEvent::Change) {
                    this.schedule_search(false, cx);
                }
            },
        );
        Self {
            query_input,
            kind: SearchKind::Default,
            result: SearchResult::default(),
            selected_index: 0,
            loading: false,
            error: None,
            user_moved_selection: false,
            last_executed: None,
            pending_search_task: None,
            scroll_handle: ScrollHandle::new(),
            focus_handle: cx.focus_handle(),
            _subscriptions: vec![sub],
        }
    }

    /// Focuses the query input and executes any pending query when reopening the overlay.
    pub(crate) fn on_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.query_input.focus_handle(cx).focus(window, cx);
        self.user_moved_selection = false;
        let query = self.query_input.read(cx).value().trim().to_string();
        if query.is_empty() {
            self.selected_index = 0;
            self.scroll_handle.scroll_to_item(0);
            cx.notify();
            return;
        }
        if self.loading {
            return;
        }
        let current = ExecutedQuery {
            query,
            kind: self.kind,
        };
        if self.error.is_some() || self.last_executed.as_ref() != Some(&current) {
            self.schedule_search(true, cx);
        }
    }

    /// Cancels any queued or in-flight search request when closing the overlay.
    pub fn cancel_pending(&mut self, cx: &mut Context<Self>) {
        self.pending_search_task = None;
        if self.loading {
            self.loading = false;
            cx.notify();
        }
    }

    /// Resets query text, cached hits, and active filters on connection changes.
    pub(crate) fn clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.query_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.kind = SearchKind::Default;
        self.clear_results(cx);
    }

    /// Clears pending search state and cached remote results without modifying input text.
    pub(crate) fn clear_results(&mut self, cx: &mut Context<Self>) {
        self.pending_search_task = None;
        self.result = SearchResult::default();
        self.selected_index = 0;
        self.loading = false;
        self.error = None;
        self.user_moved_selection = false;
        self.last_executed = None;
        self.scroll_handle.set_offset(gpui::point(px(0.), px(0.)));
        cx.notify();
    }

    /// Switches the active kind filter tab and re-queries immediately if query is non-empty.
    pub fn set_kind(&mut self, kind: SearchKind, cx: &mut Context<Self>) {
        if self.kind == kind {
            return;
        }
        self.kind = kind;
        self.selected_index = 0;
        self.user_moved_selection = false;
        self.schedule_search(true, cx);
    }

    /// Moves keyboard highlight up or down across visible remote and local hits.
    pub fn move_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        let len = self.visible_item_count(cx);
        if len == 0 {
            self.selected_index = 0;
            return;
        }
        let state = self.visible_query_state(cx);
        let next = (self.selected_index as isize + delta).rem_euclid(len as isize) as usize;
        self.selected_index = next;
        self.user_moved_selection = true;
        self.scroll_handle.scroll_to_item(scroll_child_index(
            state.query.is_empty(),
            state.remote_len,
            next,
        ));
        cx.notify();
    }

    fn local_items(&self, query: &str, cx: &App) -> Vec<LocalQuickItem> {
        let ws_entity = cx.try_global::<WorkspaceStoreGlobal>().map(|g| &g.0);
        let ws = ws_entity.map(|e| &e.read(cx).state);
        build_local_quick_items(query, self.kind, ws)
    }

    fn visible_query_state(&self, cx: &App) -> VisibleQueryState {
        let query = self.query_input.read(cx).value().trim().to_string();
        let remote_len = if query.is_empty() {
            0
        } else {
            self.result.hits.len()
        };
        VisibleQueryState { query, remote_len }
    }

    fn visible_item_count(&self, cx: &App) -> usize {
        let state = self.visible_query_state(cx);
        state.remote_len + self.local_items(&state.query, cx).len()
    }

    fn confirm_or_run_search(&mut self, cx: &mut Context<Self>) {
        let state = self.visible_query_state(cx);
        let locals = self.local_items(&state.query, cx);
        if state.query.is_empty() {
            if let Some(item) = locals.get(self.selected_index) {
                cx.emit(item.event.clone());
            }
            return;
        }
        let current = ExecutedQuery {
            query: state.query.clone(),
            kind: self.kind,
        };
        if self.loading || self.last_executed.as_ref() != Some(&current) {
            if state.remote_len == 0
                && !locals.is_empty()
                && (self.error.is_some() || self.user_moved_selection)
            {
                self.confirm_index(self.selected_index, cx);
                return;
            }
            self.schedule_search(true, cx);
            return;
        }
        self.confirm_index(self.selected_index, cx);
    }

    fn confirm_index(&mut self, idx: usize, cx: &mut Context<Self>) {
        let state = self.visible_query_state(cx);
        if idx < state.remote_len {
            if let Some(hit) = self.result.hits.get(idx)
                && let Some(event) = target_for_hit(hit)
            {
                cx.emit(event);
                return;
            }
        } else {
            let local_idx = idx - state.remote_len;
            let locals = self.local_items(&state.query, cx);
            if let Some(item) = locals.get(local_idx) {
                cx.emit(item.event.clone());
                return;
            }
        }
        if state.remote_len == 0 && !state.query.is_empty() {
            self.schedule_search(true, cx);
        }
    }

    fn schedule_search(&mut self, immediate: bool, cx: &mut Context<Self>) {
        let query_text = self.query_input.read(cx).value().trim().to_string();
        self.pending_search_task = None;
        self.result = SearchResult::default();
        self.selected_index = 0;
        self.error = None;
        self.user_moved_selection = false;
        self.last_executed = None;
        self.scroll_handle.set_offset(gpui::point(px(0.), px(0.)));

        if query_text.is_empty() {
            self.loading = false;
            cx.notify();
            return;
        }

        let kind = self.kind;
        self.loading = true;
        cx.notify();

        self.pending_search_task = Some(cx.spawn(async move |view, cx| {
            if !immediate {
                cx.background_executor()
                    .timer(DEFAULT_SEARCH_DEBOUNCE)
                    .await;
            }
            let call = cx.read_global::<GrpcClient, _>(|client, _| {
                client.search(SearchQuery {
                    query: query_text.clone(),
                    kind,
                    limit: DEFAULT_SEARCH_LIMIT,
                })
            });
            let outcome = call.recv().await;
            let _ = view.update(cx, |this, cx| {
                this.loading = false;
                this.scroll_handle.set_offset(gpui::point(px(0.), px(0.)));
                match outcome {
                    Ok(res) => {
                        this.last_executed = Some(ExecutedQuery {
                            query: query_text,
                            kind,
                        });
                        this.selected_index = 0;
                        this.result = res;
                        this.error = None;
                    }
                    Err(err) => {
                        this.last_executed = None;
                        this.result = SearchResult::default();
                        this.selected_index = 0;
                        this.error = Some(err.to_string());
                    }
                }
                cx.notify();
            });
        }));
    }
}

impl Render for CommandSearch {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = ThemePalette::for_mode(cx.theme().mode);
        let state = self.visible_query_state(cx);
        let query_text = state.query;
        let query_empty = query_text.is_empty();
        let local_items = self.local_items(&query_text, cx);
        let remote_len = state.remote_len;
        let total_visible = remote_len + local_items.len();

        let selected_tab_idx = SearchKind::ALL_TABS
            .iter()
            .position(|&tab| tab == self.kind)
            .unwrap_or(0);
        let view_tabs = cx.entity();
        let kind_tabs = segmented_control(
            "search-kind-tabs",
            SearchKind::ALL_TABS
                .into_iter()
                .map(|tab| SegmentOption::new(tab.label()))
                .collect(),
            selected_tab_idx,
            palette,
            move |idx, _window, cx| {
                if let Some(&tab) = SearchKind::ALL_TABS.get(idx) {
                    view_tabs.update(cx, |this, cx| this.set_kind(tab, cx));
                }
            },
        );

        let selected_index = if total_visible == 0 {
            0
        } else {
            self.selected_index.min(total_visible - 1)
        };

        let remote_rows = if query_empty {
            Vec::new()
        } else {
            self.result
                .hits
                .iter()
                .enumerate()
                .map(|(idx, hit)| {
                    let is_selected = idx == selected_index;
                    let title = if hit.title.trim().is_empty() {
                        hit.id.clone()
                    } else {
                        hit.title.clone()
                    };
                    let meta_line = match (
                        hit.project.trim().is_empty(),
                        hit.heading_path.trim().is_empty(),
                    ) {
                        (false, false) => format!("{} · {}", hit.project, hit.heading_path),
                        (false, true) => hit.project.clone(),
                        (true, false) => hit.heading_path.clone(),
                        (true, true) => String::new(),
                    };
                    let snippet = if !hit.snippet.trim().is_empty() {
                        hit.snippet.clone()
                    } else {
                        hit.description.clone()
                    };

                    div()
                        .id(("command-search-hit", idx))
                        .w_full()
                        .min_w_0()
                        .flex_shrink_0()
                        .px(px(10.))
                        .py(px(8.))
                        .rounded(px(Metrics::RADIUS_SM))
                        .border_1()
                        .cursor_pointer()
                        .when(is_selected, |el| {
                            el.bg(palette.surface_2).border_color(palette.border_strong)
                        })
                        .when(!is_selected, |el| {
                            el.bg(gpui::transparent_black())
                                .border_color(gpui::transparent_black())
                                .hover(move |s| s.bg(palette.hover))
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.confirm_index(idx, cx);
                        }))
                        .child(
                            v_flex()
                                .w_full()
                                .min_w_0()
                                .gap(px(4.))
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
                                                .items_center()
                                                .gap(px(8.))
                                                .min_w_0()
                                                .child(div().flex_shrink_0().child(lucide_icon(
                                                    icon_for_remote_kind(hit.kind.as_str()),
                                                    px(ICON_ROW),
                                                    palette.aqua,
                                                )))
                                                .child(neutral_badge(hit.kind.clone(), palette))
                                                .child(
                                                    div()
                                                        .min_w_0()
                                                        .text_size(px(Metrics::TYPE_UI))
                                                        .font_weight(gpui::FontWeight::MEDIUM)
                                                        .text_color(palette.fg)
                                                        .truncate()
                                                        .child(title),
                                                ),
                                        )
                                        .when(!meta_line.trim().is_empty(), |el| {
                                            el.child(
                                                div()
                                                    .min_w_0()
                                                    .max_w(px(220.))
                                                    .text_size(px(Metrics::TYPE_META))
                                                    .text_color(palette.fg_muted)
                                                    .truncate()
                                                    .child(meta_line),
                                            )
                                        }),
                                )
                                .when(!snippet.trim().is_empty(), |el| {
                                    el.child(
                                        div()
                                            .min_w_0()
                                            .text_size(px(Metrics::TYPE_DESC))
                                            .text_color(palette.fg_muted)
                                            .truncate()
                                            .child(snippet),
                                    )
                                }),
                        )
                        .into_any_element()
                })
                .collect()
        };

        let local_rows: Vec<_> = local_items
            .iter()
            .enumerate()
            .map(|(offset, item)| {
                let global_idx = remote_len + offset;
                let is_selected = global_idx == selected_index;
                div()
                    .id(("command-search-local", global_idx))
                    .w_full()
                    .min_w_0()
                    .flex_shrink_0()
                    .px(px(10.))
                    .py(px(8.))
                    .rounded(px(Metrics::RADIUS_SM))
                    .border_1()
                    .cursor_pointer()
                    .when(is_selected, |el| {
                        el.bg(palette.surface_2).border_color(palette.border_strong)
                    })
                    .when(!is_selected, |el| {
                        el.bg(gpui::transparent_black())
                            .border_color(gpui::transparent_black())
                            .hover(move |s| s.bg(palette.hover))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.confirm_index(global_idx, cx);
                    }))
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
                                    .items_center()
                                    .gap(px(8.))
                                    .min_w_0()
                                    .child(div().flex_shrink_0().child(lucide_icon(
                                        item.icon,
                                        px(ICON_ROW),
                                        palette.accent,
                                    )))
                                    .child(neutral_badge(item.kind_label, palette))
                                    .child(
                                        div()
                                            .min_w_0()
                                            .text_size(px(Metrics::TYPE_UI))
                                            .font_weight(gpui::FontWeight::MEDIUM)
                                            .text_color(palette.fg)
                                            .truncate()
                                            .child(item.title.clone()),
                                    ),
                            )
                            .when(!item.subtitle.trim().is_empty(), |el| {
                                el.child(
                                    div()
                                        .min_w_0()
                                        .max_w(px(220.))
                                        .font_family(MONO_FONT)
                                        .text_size(px(Metrics::TYPE_META))
                                        .text_color(palette.fg_subtle)
                                        .truncate()
                                        .child(item.subtitle.clone()),
                                )
                            }),
                    )
                    .into_any_element()
            })
            .collect();

        let timing_label = if !query_empty && !self.loading && self.error.is_none() {
            Some(format_timing_label(&self.result))
        } else if query_empty && self.kind == SearchKind::Default {
            Some(format!("{} quick jumps", local_rows.len()))
        } else {
            None
        };

        let group_label = |label: &'static str, pad_top: f32| {
            div()
                .flex_shrink_0()
                .px(px(6.))
                .pt(px(pad_top))
                .pb(px(2.))
                .text_size(px(Metrics::TYPE_META))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(palette.fg_subtle)
                .child(label)
        };

        let mut result_items: Vec<gpui::AnyElement> = Vec::new();
        if query_empty {
            if self.kind == SearchKind::Default {
                result_items.push(group_label("Quick jump", 2.).into_any_element());
                result_items.extend(local_rows);
            } else {
                result_items.push(
                    div()
                        .flex_shrink_0()
                        .p(px(12.))
                        .text_size(px(Metrics::TYPE_UI))
                        .text_color(palette.fg_muted)
                        .child(format!("Type to search {}...", self.kind.label()))
                        .into_any_element(),
                );
            }
        } else if self.loading {
            if !local_rows.is_empty() {
                result_items.push(group_label("Local quick jumps", 2.).into_any_element());
                result_items.extend(local_rows);
            }
            result_items.push(
                div()
                    .flex_shrink_0()
                    .p(px(10.))
                    .text_size(px(Metrics::TYPE_DESC))
                    .text_color(palette.fg_muted)
                    .child("Searching knowledge base...")
                    .into_any_element(),
            );
        } else if let Some(err) = self.error.clone() {
            if !local_rows.is_empty() {
                result_items.push(group_label("Local quick jumps", 2.).into_any_element());
                result_items.extend(local_rows);
            }
            result_items.push(error_panel("command-search-error", err, palette, None));
        } else if remote_rows.is_empty() && local_rows.is_empty() {
            result_items.push(
                div()
                    .flex_shrink_0()
                    .p(px(12.))
                    .text_size(px(Metrics::TYPE_UI))
                    .text_color(palette.fg_muted)
                    .child("No matching records found.")
                    .into_any_element(),
            );
        } else {
            result_items.extend(remote_rows);
            if !local_rows.is_empty() {
                result_items.push(group_label("Local quick jumps", 6.).into_any_element());
                result_items.extend(local_rows);
            }
        }

        let view_close = cx.entity();

        div()
            .id("command-search-overlay")
            .key_context(SEARCH_CONTEXT)
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|_, _: &CloseOverlay, _, cx| {
                cx.emit(CommandSearchEvent::Close);
            }))
            .on_action(cx.listener(|this, _: &MoveSelectionUp, _, cx| {
                this.move_selection(-1, cx);
            }))
            .on_action(cx.listener(|this, _: &MoveSelectionDown, _, cx| {
                this.move_selection(1, cx);
            }))
            .on_action(cx.listener(|this, _: &ConfirmSelection, _, cx| {
                this.confirm_or_run_search(cx);
            }))
            .w_full()
            .max_w(px(720.))
            .max_h(px(560.))
            .bg(palette.surface)
            .border_1()
            .border_color(palette.border_strong)
            .rounded(px(Metrics::RADIUS_XL))
            .shadow_lg()
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(
                h_flex()
                    .flex_shrink_0()
                    .w_full()
                    .min_w_0()
                    .px(px(12.))
                    .py(px(10.))
                    .gap(px(8.))
                    .border_b_1()
                    .border_color(palette.border)
                    .items_center()
                    .child(div().flex_shrink_0().child(lucide_icon(
                        IconName::Search,
                        px(ICON_ROW),
                        palette.fg_muted,
                    )))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&self.query_input).appearance(false)),
                    )
                    .child(action_button(
                        ActionButtonSpec {
                            id: "command-search-close".into(),
                            label: None,
                            icon: Some(IconName::X),
                            variant: ActionVariant::Ghost,
                            size: ActionSize::Standard,
                            disabled: false,
                            tooltip: Some("Close (Esc)".into()),
                            palette,
                        },
                        move |_window, cx| {
                            view_close.update(cx, |_, cx| cx.emit(CommandSearchEvent::Close));
                        },
                    )),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .w_full()
                    .min_w_0()
                    .flex_wrap()
                    .px(px(12.))
                    .py(px(8.))
                    .gap(px(8.))
                    .border_b_1()
                    .border_color(palette.border)
                    .bg(palette.surface_2)
                    .items_center()
                    .justify_between()
                    .child(kind_tabs)
                    .when_some(timing_label, |el, text| {
                        el.child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(Metrics::TYPE_META))
                                .text_color(palette.fg_muted)
                                .child(text),
                        )
                    }),
            )
            .child(
                crate::ui::kit::VerticalScrollViewport::with_children(
                    "command-search-results",
                    result_items,
                )
                .track_scroll(self.scroll_handle.clone())
                .flex_1()
                .w_full()
                .content_gap(px(2.))
                .content_p(px(8.)),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .w_full()
                    .min_w_0()
                    .px(px(12.))
                    .py(px(8.))
                    .border_t_1()
                    .border_color(palette.border)
                    .bg(palette.surface_2)
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .text_size(px(Metrics::TYPE_META))
                    .text_color(palette.fg_subtle)
                    .child("↑↓ navigate · ↵ open · Esc close")
                    .child(keycap("⌘K", palette)),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_hit(
        kind: &str,
        id: &str,
        document_id: &str,
        project: &str,
        url: &str,
    ) -> SearchResultItem {
        SearchResultItem {
            kind: kind.to_string(),
            id: id.to_string(),
            document_id: document_id.to_string(),
            project: project.to_string(),
            item_type: String::new(),
            state: String::new(),
            title: "Sample".to_string(),
            heading_path: String::new(),
            description: String::new(),
            snippet: String::new(),
            url: url.to_string(),
            score: 1.0,
        }
    }

    #[test]
    fn target_for_hit_table() {
        struct HitCase {
            name: &'static str,
            hit: SearchResultItem,
            expected: Option<CommandSearchEvent>,
        }

        let cases = [
            HitCase {
                name: "doc prefers document_id over chunk id",
                hit: make_hit("doc", "krakozhia/spec#0", "krakozhia/spec", "krakozhia", ""),
                expected: Some(CommandSearchEvent::Navigate(AppRoute::Document {
                    id: "krakozhia/spec".to_string(),
                })),
            },
            HitCase {
                name: "doc falls back to id when document_id blank",
                hit: make_hit("doc", "krakozhia/spec", "  ", "krakozhia", ""),
                expected: Some(CommandSearchEvent::Navigate(AppRoute::Document {
                    id: "krakozhia/spec".to_string(),
                })),
            },
            HitCase {
                name: "doc rejects both blank",
                hit: make_hit("doc", " ", "", "krakozhia", ""),
                expected: None,
            },
            HitCase {
                name: "note navigates by id",
                hit: make_hit("note", "infra/vip", "", "infra", ""),
                expected: Some(CommandSearchEvent::Navigate(AppRoute::Note {
                    id: "infra/vip".to_string(),
                })),
            },
            HitCase {
                name: "note rejects blank id",
                hit: make_hit("note", "", "", "infra", ""),
                expected: None,
            },
            HitCase {
                name: "learning opens learnings section",
                hit: make_hit("learning", "l1", "", "", ""),
                expected: Some(CommandSearchEvent::Navigate(AppRoute::Learnings)),
            },
            HitCase {
                name: "resource opens resources section",
                hit: make_hit("resource", "r1", "", "", ""),
                expected: Some(CommandSearchEvent::Navigate(AppRoute::Resources)),
            },
            HitCase {
                name: "github navigates internally when id present",
                hit: make_hit(
                    "github",
                    "rustatian/krakozhia#pr:115",
                    "",
                    "rustatian/krakozhia",
                    "https://github.com/rustatian/krakozhia/pull/115",
                ),
                expected: Some(CommandSearchEvent::Navigate(AppRoute::GitHubItem {
                    id: "rustatian/krakozhia#pr:115".to_string(),
                })),
            },
            HitCase {
                name: "github opens https url when id blank",
                hit: make_hit(
                    "github",
                    "  ",
                    "",
                    "rustatian/krakozhia",
                    "https://github.com/rustatian/krakozhia/pull/115",
                ),
                expected: Some(CommandSearchEvent::OpenExternalUrl(
                    "https://github.com/rustatian/krakozhia/pull/115".to_string(),
                )),
            },
            HitCase {
                name: "github opens http url when id blank",
                hit: make_hit("github", "", "", "p", "http://example.local/pr/1"),
                expected: Some(CommandSearchEvent::OpenExternalUrl(
                    "http://example.local/pr/1".to_string(),
                )),
            },
            HitCase {
                name: "github falls back to project when id blank and url scheme invalid",
                hit: make_hit("github", "", "", "krakozhia", "ftp://invalid"),
                expected: Some(CommandSearchEvent::Navigate(AppRoute::Project {
                    name: "krakozhia".to_string(),
                })),
            },
            HitCase {
                name: "github returns none without id, url, or project",
                hit: make_hit("github", "", "", "  ", ""),
                expected: None,
            },
            HitCase {
                name: "unknown kind returns none",
                hit: make_hit("review", "rev_1", "", "", ""),
                expected: None,
            },
        ];

        for case in cases {
            assert_eq!(
                target_for_hit(&case.hit),
                case.expected,
                "case '{}' mismatch",
                case.name
            );
        }
    }

    #[test]
    fn format_timing_label_uses_generic_degraded_indicator() {
        let degraded = SearchResult {
            hits: Vec::new(),
            embed_ms: 0.0,
            query_ms: 5.0,
            rerank_ms: 0.0,
            degraded: true,
        };
        let label = format_timing_label(&degraded);
        assert!(label.contains(" · degraded"));
        assert!(!label.contains("text fallback"));

        let healthy = SearchResult {
            degraded: false,
            ..degraded
        };
        assert!(!format_timing_label(&healthy).contains("degraded"));
    }

    #[test]
    fn build_local_quick_items_filters_by_query_and_kind() {
        let ws = WorkspaceState::default();
        let all = build_local_quick_items("", SearchKind::Default, Some(&ws));
        assert!(all.iter().any(|item| item.title == "Reviews"));
        assert!(all.iter().any(|item| item.title == "Cycle Theme"));

        let filtered = build_local_quick_items("theme", SearchKind::Default, Some(&ws));
        assert_eq!(filtered.len(), 1);
        assert_eq!(
            filtered[0].event,
            CommandSearchEvent::RunAction(PaletteAction::CycleTheme)
        );

        assert!(build_local_quick_items("theme", SearchKind::Doc, Some(&ws)).is_empty());
    }

    #[test]
    fn build_local_quick_items_keeps_pages_and_commands_with_many_active_items() {
        let mut ws = WorkspaceState::default();
        for idx in 0..12 {
            ws.reviews
                .push(crate::api::ReviewSummary::from(crate::pb::ReviewSummary {
                    review: Some(crate::pb::Review {
                        id: format!("rev_{idx}"),
                        project: "krakozhia".to_string(),
                        title: format!("Open Review {idx}"),
                        status: crate::pb::ReviewStatus::Open as i32,
                        ..Default::default()
                    }),
                    ..Default::default()
                }));
            ws.projects.push(crate::state::WorkspaceProjectItem {
                project: format!("proj_{idx}"),
                ..Default::default()
            });
        }
        let items = build_local_quick_items("", SearchKind::Default, Some(&ws));
        assert_eq!(items.len(), 4 + 3 + 10 + 2);
        assert!(items.iter().any(|item| item.title == "Reviews"));
        assert!(items.iter().any(|item| item.title == "GitHub"));
        assert!(items.iter().any(|item| item.title == "Settings"));
        assert!(items.iter().any(|item| item.title == "Toggle Sidebar"));
        assert!(items.iter().any(|item| item.title == "Cycle Theme"));
    }

    #[test]
    fn scroll_child_index_accounts_for_section_headers() {
        assert_eq!(scroll_child_index(true, 0, 0), 1);
        assert_eq!(scroll_child_index(false, 0, 0), 1);
        assert_eq!(scroll_child_index(false, 3, 2), 2);
        assert_eq!(scroll_child_index(false, 3, 3), 4);
    }
}
