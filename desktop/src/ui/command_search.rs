use gpui::prelude::FluentBuilder as _;
use gpui::{
    App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, ScrollHandle,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window, div, px,
};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::{ActiveTheme as _, h_flex};
use gpui_kit_assets::IconName;

use crate::assets::{ICON_ROW, lucide_icon};
use crate::state::{AppRoute, WorkspaceState, WorkspaceStoreGlobal};
use crate::theme::{MONO_FONT, ThemePalette};

use super::actions::{
    CloseOverlay, ConfirmSelection, MoveSelectionDown, MoveSelectionUp, SEARCH_CONTEXT,
};
use super::kit::{
    ActionButtonSpec, ActionSize, ActionVariant, Metrics, action_button, keycap, neutral_badge,
};

const MAX_EMPTY_REVIEWS: usize = 4;
const MAX_FILTERED_REVIEWS: usize = 12;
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

fn build_local_quick_items(query: &str, workspace: Option<&WorkspaceState>) -> Vec<LocalQuickItem> {
    let query_lower = query.trim().to_ascii_lowercase();
    let tokens: Vec<&str> = query_lower.split_whitespace().collect();

    let mut all = Vec::new();

    if let Some(ws) = workspace {
        let max_reviews = if tokens.is_empty() {
            MAX_EMPTY_REVIEWS
        } else {
            MAX_FILTERED_REVIEWS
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
            title: "Prompts",
            subtitle: "Audit prompts and skills",
            icon: IconName::Terminal,
            route: AppRoute::Prompts,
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
        return all;
    }

    all.into_iter()
        .filter(|item| tokens.iter().all(|tok| item.search_text.contains(tok)))
        .take(MAX_FILTERED_LOCAL_ITEMS)
        .collect()
}

fn scroll_child_index(item_idx: usize) -> usize {
    item_idx + 1
}

/// Modal `Cmd+K` local quick-jump palette for reviews, pages, and commands.
pub struct CommandSearch {
    pub(crate) query_input: Entity<InputState>,
    pub(crate) selected_index: usize,
    scroll_handle: ScrollHandle,
    focus_handle: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<CommandSearchEvent> for CommandSearch {}

impl Focusable for CommandSearch {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl CommandSearch {
    /// Creates the Command Search overlay entity and wires input change subscriptions.
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let query_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Jump to reviews, pages, or commands...")
        });
        let sub = cx.subscribe_in(
            &query_input,
            window,
            |this, _, event: &InputEvent, _window, cx| {
                if matches!(event, InputEvent::Change) {
                    this.selected_index = 0;
                    this.scroll_handle.set_offset(gpui::point(px(0.), px(0.)));
                    cx.notify();
                }
            },
        );
        Self {
            query_input,
            selected_index: 0,
            scroll_handle: ScrollHandle::new(),
            focus_handle: cx.focus_handle(),
            _subscriptions: vec![sub],
        }
    }

    /// Focuses the query input and resets selection when reopening the overlay.
    pub(crate) fn on_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.query_input.focus_handle(cx).focus(window, cx);
        self.selected_index = 0;
        self.scroll_handle.scroll_to_item(0);
        cx.notify();
    }

    /// No-op retained for shell overlay lifecycle compatibility.
    pub fn cancel_pending(&mut self, _cx: &mut Context<Self>) {}

    /// Resets query text and selection on connection changes.
    pub(crate) fn clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.query_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.clear_results(cx);
    }

    /// Resets selection and scroll position without modifying input text.
    pub(crate) fn clear_results(&mut self, cx: &mut Context<Self>) {
        self.selected_index = 0;
        self.scroll_handle.set_offset(gpui::point(px(0.), px(0.)));
        cx.notify();
    }

    /// Moves keyboard highlight up or down across visible quick-jump items.
    pub fn move_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        let query = self.query_text(cx);
        let len = self.local_items(&query, cx).len();
        if len == 0 {
            self.selected_index = 0;
            return;
        }
        let next = (self.selected_index as isize + delta).rem_euclid(len as isize) as usize;
        self.selected_index = next;
        self.scroll_handle.scroll_to_item(scroll_child_index(next));
        cx.notify();
    }

    fn query_text(&self, cx: &App) -> String {
        self.query_input.read(cx).value().trim().to_string()
    }

    fn local_items(&self, query: &str, cx: &App) -> Vec<LocalQuickItem> {
        let ws_entity = cx.try_global::<WorkspaceStoreGlobal>().map(|g| &g.0);
        let ws = ws_entity.map(|e| &e.read(cx).state);
        build_local_quick_items(query, ws)
    }

    fn confirm_index(&mut self, idx: usize, cx: &mut Context<Self>) {
        let query = self.query_text(cx);
        let locals = self.local_items(&query, cx);
        if let Some(item) = locals.get(idx) {
            cx.emit(item.event.clone());
        }
    }
}

impl Render for CommandSearch {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = ThemePalette::for_mode(cx.theme().mode);
        let query_text = self.query_text(cx);
        let local_items = self.local_items(&query_text, cx);
        let total_visible = local_items.len();

        let selected_index = if total_visible == 0 {
            0
        } else {
            self.selected_index.min(total_visible - 1)
        };

        let local_rows: Vec<_> = local_items
            .iter()
            .enumerate()
            .map(|(idx, item)| {
                let is_selected = idx == selected_index;
                div()
                    .id(("command-search-local", idx))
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

        let count_label = format!("{} quick jumps", local_rows.len());

        let mut result_items: Vec<gpui::AnyElement> = Vec::new();
        if local_rows.is_empty() {
            result_items.push(
                div()
                    .flex_shrink_0()
                    .p(px(12.))
                    .text_size(px(Metrics::TYPE_UI))
                    .text_color(palette.fg_muted)
                    .child("No matching items found.")
                    .into_any_element(),
            );
        } else {
            result_items.push(
                div()
                    .flex_shrink_0()
                    .px(px(6.))
                    .pt(px(2.))
                    .pb(px(2.))
                    .text_size(px(Metrics::TYPE_META))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(palette.fg_subtle)
                    .child("Quick jump")
                    .into_any_element(),
            );
            result_items.extend(local_rows);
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
                this.confirm_index(this.selected_index, cx);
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
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(Metrics::TYPE_META))
                            .text_color(palette.fg_muted)
                            .child(count_label),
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

    #[test]
    fn build_local_quick_items_filters_by_query() {
        let ws = WorkspaceState::default();
        let all = build_local_quick_items("", Some(&ws));
        assert!(all.iter().any(|item| item.title == "Dashboard"));
        assert!(all.iter().any(|item| item.title == "Reviews"));
        assert!(all.iter().any(|item| item.title == "Prompts"));
        assert!(all.iter().any(|item| item.title == "Settings"));
        assert!(all.iter().any(|item| item.title == "Toggle Sidebar"));
        assert!(all.iter().any(|item| item.title == "Cycle Theme"));
        assert_eq!(all.len(), 6);

        let filtered = build_local_quick_items("theme", Some(&ws));
        assert_eq!(filtered.len(), 1);
        assert_eq!(
            filtered[0].event,
            CommandSearchEvent::RunAction(PaletteAction::CycleTheme)
        );

        let prompts = build_local_quick_items("prompts", Some(&ws));
        assert_eq!(prompts.len(), 1);
        assert_eq!(
            prompts[0].event,
            CommandSearchEvent::Navigate(AppRoute::Prompts)
        );

        assert!(build_local_quick_items("no-such-target", Some(&ws)).is_empty());
    }

    #[test]
    fn build_local_quick_items_keeps_pages_and_commands_with_many_active_reviews() {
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
        }
        let items = build_local_quick_items("", Some(&ws));
        assert_eq!(items.len(), MAX_EMPTY_REVIEWS + 4 + 2);
        assert!(items.iter().any(|item| item.title == "Dashboard"));
        assert!(items.iter().any(|item| item.title == "Reviews"));
        assert!(items.iter().any(|item| item.title == "Prompts"));
        assert!(items.iter().any(|item| item.title == "Settings"));
        assert!(items.iter().any(|item| item.title == "Toggle Sidebar"));
        assert!(items.iter().any(|item| item.title == "Cycle Theme"));
    }

    #[test]
    fn scroll_child_index_accounts_for_quick_jump_header() {
        assert_eq!(scroll_child_index(0), 1);
        assert_eq!(scroll_child_index(2), 3);
    }
}
