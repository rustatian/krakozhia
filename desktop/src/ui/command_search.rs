use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, ParentElement as _, Render,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window, div, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::{ActiveTheme as _, Icon, IconName, Sizable as _, h_flex, v_flex};

use crate::api::{GrpcClient, SearchKind, SearchQuery, SearchResult, SearchResultItem};
use crate::state::AppRoute;
use crate::theme::GruvboxPalette;

use super::actions::{
    CloseOverlay, ConfirmSelection, MoveSelectionDown, MoveSelectionUp, SEARCH_CONTEXT,
};

const DEFAULT_SEARCH_DEBOUNCE: Duration = Duration::from_millis(180);
const DEFAULT_SEARCH_LIMIT: i32 = 25;

/// Events emitted when a Command Search selection or close action fires.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandSearchEvent {
    Navigate(AppRoute),
    OpenExternalUrl(String),
    Close,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ExecutedQuery {
    query: String,
    kind: SearchKind,
}

/// Modal `Cmd+K` hybrid search palette over `KnowledgeService.Search`.
pub struct CommandSearch {
    query_input: Entity<InputState>,
    kind: SearchKind,
    result: SearchResult,
    selected_index: usize,
    loading: bool,
    error: Option<String>,
    last_executed: Option<ExecutedQuery>,
    pending_search_task: Option<Task<()>>,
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
pub fn target_for_hit(hit: &SearchResultItem) -> Option<CommandSearchEvent> {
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
            let trimmed_url = hit.url.trim();
            if trimmed_url.starts_with("https://") || trimmed_url.starts_with("http://") {
                Some(CommandSearchEvent::OpenExternalUrl(trimmed_url.to_string()))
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

impl CommandSearch {
    /// Creates the Command Search overlay entity and wires input change subscriptions.
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let query_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Search docs, notes, GitHub items, learnings, and resources...")
        });
        let sub = cx.subscribe_in(
            &query_input,
            window,
            |this, _, event: &InputEvent, _window, cx| match event {
                InputEvent::Change => this.schedule_search(false, cx),
                InputEvent::PressEnter { .. } => this.confirm_or_run_search(cx),
                InputEvent::Focus | InputEvent::Blur => {}
            },
        );
        Self {
            query_input,
            kind: SearchKind::All,
            result: SearchResult::default(),
            selected_index: 0,
            loading: false,
            error: None,
            last_executed: None,
            pending_search_task: None,
            focus_handle: cx.focus_handle(),
            _subscriptions: vec![sub],
        }
    }

    /// Focuses the search input field when the palette opens.
    pub fn focus_input(&self, window: &mut Window, cx: &mut gpui::App) {
        self.query_input.focus_handle(cx).focus(window, cx);
    }

    /// Programmatically sets the search input text (used in tests and deep links).
    pub fn set_query(&mut self, query: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.query_input
            .update(cx, |input, cx| input.set_value(query, window, cx));
        self.schedule_search(false, cx);
    }

    /// Cancels any queued or in-flight search request when closing the overlay.
    pub fn cancel_pending(&mut self, cx: &mut Context<Self>) {
        self.pending_search_task = None;
        self.loading = false;
        cx.notify();
    }

    /// Returns the currently highlighted hit index.
    pub fn selected_index(&self) -> usize {
        self.selected_index
    }

    /// Returns the latest search response.
    pub fn result(&self) -> &SearchResult {
        &self.result
    }

    /// Switches the active kind filter tab and re-queries immediately if query is non-empty.
    pub fn set_kind(&mut self, kind: SearchKind, cx: &mut Context<Self>) {
        if self.kind == kind {
            return;
        }
        self.kind = kind;
        self.selected_index = 0;
        self.schedule_search(true, cx);
    }

    /// Moves keyboard highlight up or down across visible hits.
    pub fn move_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        let len = self.result.hits.len();
        if len == 0 {
            self.selected_index = 0;
            return;
        }
        let next = (self.selected_index as isize + delta).rem_euclid(len as isize) as usize;
        self.selected_index = next;
        cx.notify();
    }

    fn confirm_or_run_search(&mut self, cx: &mut Context<Self>) {
        let current = ExecutedQuery {
            query: self.query_input.read(cx).value().trim().to_string(),
            kind: self.kind,
        };
        if self.loading || self.last_executed.as_ref() != Some(&current) {
            self.schedule_search(true, cx);
            return;
        }
        self.confirm_index(self.selected_index, cx);
    }

    fn confirm_index(&mut self, idx: usize, cx: &mut Context<Self>) {
        if let Some(hit) = self.result.hits.get(idx)
            && let Some(event) = target_for_hit(hit)
        {
            cx.emit(event);
            return;
        }
        if self.result.hits.is_empty() && !self.query_input.read(cx).value().trim().is_empty() {
            self.schedule_search(true, cx);
        }
    }

    fn schedule_search(&mut self, immediate: bool, cx: &mut Context<Self>) {
        let query_text = self.query_input.read(cx).value().trim().to_string();
        self.pending_search_task = None;
        if query_text.is_empty() {
            self.result = SearchResult::default();
            self.selected_index = 0;
            self.loading = false;
            self.error = None;
            self.last_executed = None;
            cx.notify();
            return;
        }

        let kind = self.kind;
        self.loading = true;
        self.error = None;
        cx.notify();

        self.pending_search_task = Some(cx.spawn(async move |view, cx| {
            if !immediate {
                cx.background_executor()
                    .timer(DEFAULT_SEARCH_DEBOUNCE)
                    .await;
            }
            let rx = cx.read_global::<GrpcClient, _>(|client, _| {
                client.search(SearchQuery {
                    query: query_text.clone(),
                    kind,
                    limit: DEFAULT_SEARCH_LIMIT,
                })
            });
            let outcome = rx.recv().await;
            let _ = view.update(cx, |this, cx| {
                this.loading = false;
                this.last_executed = Some(ExecutedQuery {
                    query: query_text,
                    kind,
                });
                match outcome {
                    Ok(Ok(res)) => {
                        this.selected_index = 0;
                        this.result = res;
                        this.error = None;
                    }
                    Ok(Err(err)) => {
                        this.result = SearchResult::default();
                        this.selected_index = 0;
                        this.error = Some(err.to_string());
                    }
                    Err(_) => {
                        this.result = SearchResult::default();
                        this.selected_index = 0;
                        this.error = Some("Search request was cancelled".to_string());
                    }
                }
                cx.notify();
            });
        }));
    }
}

impl Render for CommandSearch {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = GruvboxPalette::for_mode(cx.theme().mode);
        let query_empty = self.query_input.read(cx).value().trim().is_empty();

        let tabs = SearchKind::ALL_TABS.into_iter().map(|tab| {
            let active = tab == self.kind;
            let btn = Button::new(("search-kind-tab", tab as usize))
                .xsmall()
                .label(tab.label())
                .on_click(cx.listener(move |this, _, _, cx| this.set_kind(tab, cx)));
            if active { btn.primary() } else { btn.ghost() }
        });

        let selected_index = self.selected_index;
        let hit_rows = self.result.hits.iter().enumerate().map(|(idx, hit)| {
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
                .p(px(10.))
                .rounded(px(7.))
                .border_1()
                .cursor_pointer()
                .when(is_selected, |el| {
                    el.bg(palette.hover).border_color(palette.accent)
                })
                .when(!is_selected, |el| {
                    el.bg(palette.surface).border_color(palette.border)
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.confirm_index(idx, cx);
                }))
                .child(
                    v_flex()
                        .gap(px(4.))
                        .child(
                            h_flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap_2()
                                        .min_w_0()
                                        .child(
                                            div()
                                                .px(px(6.))
                                                .py(px(1.))
                                                .rounded(px(4.))
                                                .bg(palette.surface_3)
                                                .text_xs()
                                                .text_color(palette.aqua)
                                                .child(hit.kind.clone()),
                                        )
                                        .child(
                                            div()
                                                .text_sm()
                                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                                .text_color(palette.fg)
                                                .truncate()
                                                .child(title),
                                        ),
                                )
                                .when(!meta_line.trim().is_empty(), |el| {
                                    el.child(
                                        div()
                                            .text_xs()
                                            .text_color(palette.fg_muted)
                                            .truncate()
                                            .child(meta_line),
                                    )
                                }),
                        )
                        .when(!snippet.trim().is_empty(), |el| {
                            el.child(
                                div()
                                    .text_xs()
                                    .text_color(palette.fg_muted)
                                    .truncate()
                                    .child(snippet),
                            )
                        }),
                )
        });

        let timing_label = if !query_empty && !self.loading && self.error.is_none() {
            let degraded_suffix = if self.result.degraded {
                " · degraded (text fallback)"
            } else {
                ""
            };
            Some(format!(
                "{} hits · {:.0} ms query / {:.0} ms rerank{}",
                self.result.hits.len(),
                self.result.query_ms,
                self.result.rerank_ms,
                degraded_suffix
            ))
        } else {
            None
        };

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
            .w(px(720.))
            .max_h(px(560.))
            .bg(palette.surface)
            .border_1()
            .border_color(palette.border_strong)
            .rounded(px(10.))
            .shadow_lg()
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(
                h_flex()
                    .px(px(12.))
                    .py(px(10.))
                    .gap(px(8.))
                    .border_b_1()
                    .border_color(palette.border)
                    .items_center()
                    .child(Icon::new(IconName::Search).text_color(palette.fg_muted))
                    .child(
                        div()
                            .flex_1()
                            .child(Input::new(&self.query_input).appearance(false)),
                    )
                    .child(
                        Button::new("command-search-close")
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(IconName::Close))
                            .on_click(cx.listener(|_, _, _, cx| {
                                cx.emit(CommandSearchEvent::Close);
                            })),
                    ),
            )
            .child(
                h_flex()
                    .px(px(12.))
                    .py(px(8.))
                    .gap_1()
                    .border_b_1()
                    .border_color(palette.border)
                    .bg(palette.surface_2)
                    .items_center()
                    .justify_between()
                    .child(h_flex().gap_1().children(tabs))
                    .when_some(timing_label, |el, text| {
                        el.child(div().text_xs().text_color(palette.fg_muted).child(text))
                    }),
            )
            .child(
                v_flex()
                    .id("command-search-results")
                    .flex_1()
                    .overflow_y_scroll()
                    .p(px(10.))
                    .gap(px(6.))
                    .when(self.loading, |el| {
                        el.child(
                            div()
                                .p(px(12.))
                                .text_sm()
                                .text_color(palette.fg_muted)
                                .child("Searching knowledge base..."),
                        )
                    })
                    .when_some(self.error.clone(), |el, err| {
                        el.child(
                            div()
                                .p(px(12.))
                                .rounded(px(7.))
                                .bg(palette.danger_bg)
                                .border_1()
                                .border_color(palette.danger_border)
                                .text_sm()
                                .text_color(palette.danger)
                                .child(err),
                        )
                    })
                    .when(!self.loading && self.error.is_none() && query_empty, |el| {
                        el.child(
                            div()
                                .p(px(12.))
                                .text_sm()
                                .text_color(palette.fg_muted)
                                .child("Type a query to run hybrid vector and full-text search."),
                        )
                    })
                    .when(
                        !self.loading
                            && self.error.is_none()
                            && !query_empty
                            && self.result.hits.is_empty(),
                        |el| {
                            el.child(
                                div()
                                    .p(px(12.))
                                    .text_sm()
                                    .text_color(palette.fg_muted)
                                    .child("No matching records found."),
                            )
                        },
                    )
                    .children(hit_rows),
            )
            .child(
                h_flex()
                    .px(px(12.))
                    .py(px(6.))
                    .border_t_1()
                    .border_color(palette.border)
                    .bg(palette.surface_2)
                    .justify_between()
                    .text_xs()
                    .text_color(palette.fg_subtle)
                    .child("Up/Down navigate · Enter open · Esc close")
                    .child("Cmd+K"),
            )
    }
}
