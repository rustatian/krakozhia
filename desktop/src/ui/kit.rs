use std::rc::Rc;
use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    Anchor, Animation, AnimationExt as _, AnyElement, App, ClipboardItem, Div, ElementId, Entity,
    Focusable as _, FontWeight, Hsla, InteractiveElement, Interactivity, IntoElement, MouseButton,
    ParentElement as _, Pixels, RenderOnce, ScrollHandle, SharedString, Stateful,
    StatefulInteractiveElement as _, StyleRefinement, Styled, Window, div, ease_out_quint, px,
};
use gpui_component::input::{Input, InputState, Textarea, TextareaState};
use gpui_component::popover::Popover;
use gpui_component::scroll::Scrollbar;
use gpui_component::text::TextView;
use gpui_component::tooltip::Tooltip;
use gpui_component::{Selectable, Sizable as _, h_flex, v_flex};
use gpui_kit_assets::IconName;

use crate::assets::{ICON_MICRO, ICON_NAV, ICON_ROW, lucide_icon};
use crate::theme::{MONO_FONT, ThemePalette, ToneStyle};
use crate::ui::mermaid::MermaidMarkdownPlugin;

/// Tracks an active horizontal pointer drag on a vertical split-pane resize divider.
#[derive(Debug, Clone, Copy)]
pub struct PaneResizeDrag {
    pub start_x: Pixels,
    pub start_width: f32,
}

/// Computes a clamped pane width from a resize drag delta. Set `invert` for right-side rails.
pub fn clamp_pane_width(
    start_width: f32,
    delta_x: f32,
    min_w: f32,
    max_w: f32,
    invert: bool,
) -> f32 {
    let raw = if invert {
        start_width - delta_x
    } else {
        start_width + delta_x
    };
    raw.clamp(min_w, max_w)
}

/// Horizontal anchor edge for an `.absolute()` split-pane resize overlay (`offset` is measured from that edge).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ResizeHandleAnchor {
    Left(f32),
    Right(f32),
}

/// Renders an invisible 8px vertical resize overlay centered on a pane edge with hover highlight and double-click reset.
pub fn vertical_resize_handle(
    id: impl Into<SharedString>,
    anchor: ResizeHandleAnchor,
    dragging: bool,
    palette: ThemePalette,
    on_start: impl Fn(Pixels, &mut Window, &mut App) + 'static,
    on_reset: impl Fn(&mut Window, &mut App) + 'static,
) -> AnyElement {
    let id_shared: SharedString = id.into();
    let group_name = SharedString::from(format!("{id_shared}-grp"));
    let group_hover_name = group_name.clone();
    let hover_color = if dragging {
        palette.accent
    } else {
        palette.border_strong
    };

    let base = div()
        .id(id_shared)
        .group(group_name)
        .absolute()
        .top_0()
        .bottom_0()
        .w(px(8.))
        .cursor_col_resize()
        .flex()
        .justify_center()
        .on_mouse_down(MouseButton::Left, move |ev, window, cx| {
            if ev.click_count >= 2 {
                on_reset(window, cx);
            } else {
                on_start(ev.position.x, window, cx);
            }
        });
    let positioned = match anchor {
        ResizeHandleAnchor::Left(x) => base.left(px((x - 4.0).max(0.0))),
        ResizeHandleAnchor::Right(x) => base.right(px((x - 4.0).max(0.0))),
    };

    positioned
        .child(
            div()
                .w(px(2.))
                .h_full()
                .when(dragging, |el| el.bg(palette.accent))
                .group_hover(group_hover_name, move |s| s.bg(hover_color)),
        )
        .into_any_element()
}

/// Renders a compact OpenCode-style file-tree filter input with a leading search icon and inline clear button.
pub fn tree_filter_field(
    clear_id: impl Into<ElementId>,
    input: &Entity<InputState>,
    has_value: bool,
    palette: ThemePalette,
    on_clear: impl Fn(&mut Window, &mut App) + 'static,
) -> AnyElement {
    h_flex()
        .flex_shrink_0()
        .w_full()
        .min_w_0()
        .h(px(28.))
        .px(px(8.))
        .gap(px(6.))
        .rounded(px(Metrics::RADIUS_MD))
        .bg(palette.bg)
        .border_1()
        .border_color(palette.border)
        .items_center()
        .child(lucide_icon(IconName::Search, px(13.), palette.fg_subtle))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(Input::new(input).appearance(false).small()),
        )
        .when(has_value, |el| {
            el.child(
                div()
                    .id(clear_id)
                    .w(px(18.))
                    .h(px(18.))
                    .flex_shrink_0()
                    .rounded(px(Metrics::RADIUS_SM))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .hover(move |s| s.bg(palette.hover))
                    .on_click(move |_, window, cx| on_clear(window, cx))
                    .child(lucide_icon(IconName::X, px(12.), palette.fg_subtle)),
            )
        })
        .into_any_element()
}

/// Spatial, radius, and typography tokens aligned with the Hex / OpenCode design system (4pt base).
pub struct Metrics;

impl Metrics {
    pub const SIDEBAR_W: f32 = 200.0;
    pub const SIDEBAR_COLLAPSED_W: f32 = 52.0;
    pub const PANEL_INSET: f32 = 8.0;
    pub const PAGE_EDGE: f32 = 24.0;
    pub const SECTION_GAP: f32 = 24.0;
    pub const LABEL_GAP: f32 = 8.0;
    pub const HEADER_H: f32 = 56.0;
    pub const NAV_H: f32 = 32.0;
    pub const ROW_H: f32 = 44.0;
    pub const ROW_H_DESCRIBED: f32 = 60.0;
    pub const BTN_H: f32 = 28.0;
    pub const ROW_BTN_H: f32 = 24.0;

    pub const RADIUS_XS: f32 = 2.0;
    pub const RADIUS_SM: f32 = 4.0;
    pub const RADIUS_MD: f32 = 6.0;
    pub const RADIUS_LG: f32 = 8.0;
    pub const RADIUS_XL: f32 = 10.0;

    pub const TYPE_HEADLINE: f32 = 22.0;
    pub const TYPE_DISPLAY: f32 = 18.0;
    pub const TYPE_BODY: f32 = 14.0;
    pub const TYPE_UI: f32 = 13.0;
    pub const TYPE_DESC: f32 = 12.0;
    pub const TYPE_META: f32 = 11.0;
}

/// Semantic button hierarchy: at most one `Primary` action per screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionVariant {
    Primary,
    Secondary,
    Ghost,
    Danger,
}

/// Two uniform button heights matching Hex's pane-header (`28px`) and row (`24px`) controls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionSize {
    Standard,
    Row,
}

/// Configuration for a unified Hex / OpenCode action button.
pub struct ActionButtonSpec {
    pub id: SharedString,
    pub label: Option<SharedString>,
    pub icon: Option<IconName>,
    pub variant: ActionVariant,
    pub size: ActionSize,
    pub disabled: bool,
    pub tooltip: Option<SharedString>,
    pub palette: ThemePalette,
}

struct ButtonColors {
    bg: gpui::Hsla,
    hover_bg: gpui::Hsla,
    border: gpui::Hsla,
    hover_border: gpui::Hsla,
    fg: gpui::Hsla,
    hover_fg: gpui::Hsla,
    icon: gpui::Hsla,
}

fn resolve_button_colors(variant: ActionVariant, palette: ThemePalette) -> ButtonColors {
    match variant {
        ActionVariant::Primary => ButtonColors {
            bg: palette.primary_bg,
            hover_bg: palette.primary_bg.opacity(0.88),
            border: palette.primary_bg,
            hover_border: palette.primary_bg,
            fg: palette.primary_fg,
            hover_fg: palette.primary_fg,
            icon: palette.primary_fg,
        },
        ActionVariant::Secondary => ButtonColors {
            bg: palette.surface_2,
            hover_bg: palette.surface_3,
            border: palette.border,
            hover_border: palette.border_strong,
            fg: palette.fg,
            hover_fg: palette.fg,
            icon: palette.fg_muted,
        },
        ActionVariant::Ghost => ButtonColors {
            bg: gpui::transparent_black(),
            hover_bg: palette.hover,
            border: gpui::transparent_black(),
            hover_border: gpui::transparent_black(),
            fg: palette.fg_muted,
            hover_fg: palette.fg,
            icon: palette.fg_muted,
        },
        ActionVariant::Danger => ButtonColors {
            bg: palette.danger_bg,
            hover_bg: palette.danger_bg.opacity(0.85),
            border: palette.danger_border,
            hover_border: palette.danger,
            fg: palette.danger,
            hover_fg: palette.danger,
            icon: palette.danger,
        },
    }
}

struct ButtonSizeStyle {
    height: f32,
    pad_x: f32,
    radius: f32,
    font_size: f32,
    icon_size: f32,
}

fn resolve_button_size(size: ActionSize, has_label: bool) -> ButtonSizeStyle {
    match size {
        ActionSize::Standard => ButtonSizeStyle {
            height: Metrics::BTN_H,
            pad_x: if has_label { 10.0 } else { 6.0 },
            radius: Metrics::RADIUS_MD,
            font_size: Metrics::TYPE_UI,
            icon_size: ICON_ROW,
        },
        ActionSize::Row => ButtonSizeStyle {
            height: Metrics::ROW_BTN_H,
            pad_x: if has_label { 8.0 } else { 5.0 },
            radius: Metrics::RADIUS_SM,
            font_size: Metrics::TYPE_DESC,
            icon_size: ICON_MICRO,
        },
    }
}

/// Renders a unified action button with guaranteed contrast, fixed height, and zero stretch.
pub fn action_button(
    spec: ActionButtonSpec,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> AnyElement {
    let colors = resolve_button_colors(spec.variant, spec.palette);
    let style = resolve_button_size(spec.size, spec.label.is_some());
    let disabled = spec.disabled;
    let tooltip = spec.tooltip;
    let debug_id = spec.id.clone();

    div()
        .id(spec.id)
        .debug_selector(move || debug_id.to_string())
        .h(px(style.height))
        .px(px(style.pad_x))
        .flex_shrink_0()
        .max_w_full()
        .overflow_hidden()
        .rounded(px(style.radius))
        .border_1()
        .border_color(colors.border)
        .bg(colors.bg)
        .flex()
        .items_center()
        .justify_center()
        .gap(px(5.))
        .text_size(px(style.font_size))
        .font_weight(gpui::FontWeight::MEDIUM)
        .text_color(colors.fg)
        .whitespace_nowrap()
        .when(!disabled, |el| {
            el.cursor_pointer()
                .hover(move |s| {
                    s.bg(colors.hover_bg)
                        .border_color(colors.hover_border)
                        .text_color(colors.hover_fg)
                })
                .on_click(move |_, window, cx| on_click(window, cx))
        })
        .when(disabled, |el| el.opacity(0.45))
        .when_some(tooltip, |el, tip| {
            el.tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
        })
        .when_some(spec.icon, |el, icon| {
            el.child(lucide_icon(icon, px(style.icon_size), colors.icon))
        })
        .when_some(spec.label, |el, label| {
            el.child(div().min_w_0().truncate().child(label))
        })
        .into_any_element()
}

/// Configuration for a unified dropdown trigger button matching `action_button`.
pub struct DropdownButtonSpec {
    pub id: SharedString,
    pub label: SharedString,
    pub icon: Option<IconName>,
    pub size: ActionSize,
    pub disabled: bool,
    pub tooltip: Option<SharedString>,
    pub palette: ThemePalette,
}

/// Selectable dropdown trigger element that implements `gpui_component::menu::DropdownMenu`
/// with exact `kit::action_button` heights, radii, font weights, and OpenCode colors.
#[derive(IntoElement)]
pub struct DropdownTrigger {
    base: Stateful<Div>,
    spec: DropdownButtonSpec,
    selected: bool,
}

impl Styled for DropdownTrigger {
    fn style(&mut self) -> &mut StyleRefinement {
        self.base.style()
    }
}

impl InteractiveElement for DropdownTrigger {
    fn interactivity(&mut self) -> &mut Interactivity {
        self.base.interactivity()
    }
}

impl Selectable for DropdownTrigger {
    fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    fn is_selected(&self) -> bool {
        self.selected
    }
}

impl RenderOnce for DropdownTrigger {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let colors = resolve_button_colors(ActionVariant::Secondary, self.spec.palette);
        let style = resolve_button_size(self.spec.size, true);
        let disabled = self.spec.disabled;
        let selected = self.selected;
        let debug_id = self.spec.id.clone();
        let chevron_size = px(match self.spec.size {
            ActionSize::Standard => 13.0,
            ActionSize::Row => 12.0,
        });
        let bg = if selected { colors.hover_bg } else { colors.bg };
        let border = if selected {
            colors.hover_border
        } else {
            colors.border
        };

        self.base
            .debug_selector(move || debug_id.to_string())
            .h(px(style.height))
            .px(px(style.pad_x))
            .flex_shrink_0()
            .max_w_full()
            .overflow_hidden()
            .rounded(px(style.radius))
            .border_1()
            .border_color(border)
            .bg(bg)
            .flex()
            .items_center()
            .justify_between()
            .gap(px(6.))
            .text_size(px(style.font_size))
            .font_weight(gpui::FontWeight::MEDIUM)
            .text_color(colors.fg)
            .whitespace_nowrap()
            .when(!disabled, |el| {
                el.cursor_pointer().hover(move |s| {
                    s.bg(colors.hover_bg)
                        .border_color(colors.hover_border)
                        .text_color(colors.hover_fg)
                })
            })
            .when(disabled, |el| el.opacity(0.45))
            .when_some(self.spec.tooltip, |el, tip| {
                el.tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
            })
            .when_some(self.spec.icon, |el, icon| {
                el.child(lucide_icon(icon, px(style.icon_size), colors.icon))
            })
            .child(div().min_w_0().truncate().child(self.spec.label))
            .child(lucide_icon(
                IconName::ChevronDown,
                chevron_size,
                self.spec.palette.fg_muted,
            ))
    }
}

/// Renders a unified dropdown button matching `action_button` pixel-for-pixel.
pub fn dropdown_button(spec: DropdownButtonSpec) -> DropdownTrigger {
    let base = div().id(spec.id.clone());
    DropdownTrigger {
        base,
        spec,
        selected: false,
    }
}

/// Default option count above which `select_menu` shows an inline search input.
pub const DEFAULT_SELECT_SEARCH_THRESHOLD: usize = 8;

/// One row displayed inside a unified `select_menu` popover.
#[derive(Debug, Clone)]
pub struct SelectMenuOption {
    pub label: SharedString,
    pub detail: Option<SharedString>,
    pub detail_mono: bool,
    pub selected: bool,
}

impl SelectMenuOption {
    /// Creates an option with a primary label and selection state.
    pub fn new(label: impl Into<SharedString>, selected: bool) -> Self {
        Self {
            label: label.into(),
            detail: None,
            detail_mono: false,
            selected,
        }
    }

    /// Attaches muted right-aligned detail text (such as `"latest"`).
    pub fn with_detail(mut self, detail: impl Into<SharedString>) -> Self {
        self.detail = Some(detail.into());
        self.detail_mono = false;
        self
    }

    /// Attaches monospace right-aligned detail text (such as a short commit SHA).
    pub fn with_mono_detail(mut self, detail: impl Into<SharedString>) -> Self {
        self.detail = Some(detail.into());
        self.detail_mono = true;
        self
    }
}

/// Configuration for the unified Hex / OpenCode elevated select popover.
pub struct SelectMenuSpec {
    pub trigger: DropdownButtonSpec,
    pub options: Vec<SelectMenuOption>,
    pub anchor: Anchor,
    pub min_width: f32,
    pub max_width: f32,
    pub searchable_threshold: usize,
    pub search_placeholder: Option<SharedString>,
}

impl SelectMenuSpec {
    /// Creates a select menu specification with standard widths and search threshold.
    pub fn new(trigger: DropdownButtonSpec, options: Vec<SelectMenuOption>) -> Self {
        Self {
            trigger,
            options,
            anchor: Anchor::TopLeft,
            min_width: 180.0,
            max_width: 300.0,
            searchable_threshold: DEFAULT_SELECT_SEARCH_THRESHOLD,
            search_placeholder: None,
        }
    }

    pub fn anchor(mut self, anchor: Anchor) -> Self {
        self.anchor = anchor;
        self
    }

    pub fn min_width(mut self, width: f32) -> Self {
        self.min_width = width;
        self
    }

    pub fn max_width(mut self, width: f32) -> Self {
        self.max_width = width;
        self
    }

    pub fn search_placeholder(mut self, placeholder: impl Into<SharedString>) -> Self {
        self.search_placeholder = Some(placeholder.into());
        self
    }
}

struct IndexedSelectOption<'a> {
    orig_idx: usize,
    option: &'a SelectMenuOption,
}

/// Renders an elevated, scrollable, optionally searchable select menu popover matching Hex.
pub fn select_menu(
    spec: SelectMenuSpec,
    on_select: impl Fn(usize, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let trigger_id = spec.trigger.id.clone();
    let palette = spec.trigger.palette;
    let options = Rc::new(spec.options);
    let searchable = options.len() > spec.searchable_threshold;
    let search_placeholder = spec
        .search_placeholder
        .unwrap_or_else(|| "Filter options...".into());
    let on_select = Rc::new(on_select);
    let popover_id = SharedString::from(format!("{trigger_id}-popover"));
    let menu_trigger_id = trigger_id;

    Popover::new(popover_id)
        .anchor(spec.anchor)
        .offset(px(6.))
        .p(px(5.))
        .rounded(px(Metrics::RADIUS_XL))
        .bg(palette.surface_elevated)
        .border_1()
        .border_color(palette.border_strong)
        .min_w(px(spec.min_width))
        .max_w(px(spec.max_width))
        .trigger(dropdown_button(spec.trigger))
        .content(move |_state, window, cx| {
            let popover_entity = cx.entity();
            let search_state = searchable.then(|| {
                let placeholder = search_placeholder.clone();
                window.use_keyed_state(
                    SharedString::from(format!("select-menu-search:{menu_trigger_id}")),
                    cx,
                    |window, cx| {
                        InputState::new(window, cx)
                            .placeholder(placeholder)
                            .clean_on_escape()
                    },
                )
            });
            let query = search_state
                .as_ref()
                .map(|s| s.read(cx).value().trim().to_ascii_lowercase())
                .unwrap_or_default();

            let filtered: Vec<IndexedSelectOption<'_>> = options
                .iter()
                .enumerate()
                .filter(|(_, opt)| {
                    if query.is_empty() {
                        return true;
                    }
                    opt.label.to_ascii_lowercase().contains(&query)
                        || opt
                            .detail
                            .as_ref()
                            .is_some_and(|d| d.to_ascii_lowercase().contains(&query))
                })
                .map(|(orig_idx, option)| IndexedSelectOption { orig_idx, option })
                .collect();

            let scroll_state = window.use_keyed_state(
                SharedString::from(format!("select-menu-scroll:{menu_trigger_id}")),
                cx,
                |_, _| ScrollHandle::new(),
            );
            let scroll_handle = scroll_state.read(cx).clone();
            let needs_scroll = filtered.len() > DEFAULT_SELECT_SEARCH_THRESHOLD;

            let mut list_rows = v_flex()
                .w_full()
                .min_w_0()
                .gap(px(2.))
                .when(needs_scroll, |el| el.pr(px(10.)));
            if filtered.is_empty() {
                list_rows = list_rows.child(
                    div()
                        .h(px(32.))
                        .px(px(10.))
                        .flex()
                        .items_center()
                        .text_size(px(Metrics::TYPE_DESC))
                        .text_color(palette.fg_subtle)
                        .child("No matching options"),
                );
            } else {
                for entry in filtered {
                    let orig_idx = entry.orig_idx;
                    let opt = entry.option;
                    let selected = opt.selected;
                    let row_id = SharedString::from(format!("{menu_trigger_id}-opt-{orig_idx}"));
                    let row_debug_id = row_id.clone();
                    let row_popover = popover_entity.clone();
                    let row_search = search_state.clone();
                    let row_on_select = Rc::clone(&on_select);
                    list_rows = list_rows.child(
                        div()
                            .id(row_id)
                            .debug_selector(move || row_debug_id.to_string())
                            .w_full()
                            .min_w_0()
                            .h(px(32.))
                            .px(px(10.))
                            .rounded(px(Metrics::RADIUS_MD))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(12.))
                            .cursor_pointer()
                            .when(selected, |el| el.bg(palette.hover))
                            .hover(move |s| s.bg(palette.surface_3))
                            .on_click(move |_, window, cx| {
                                if let Some(search) = &row_search {
                                    search.update(cx, |state, cx| {
                                        state.set_value("", window, cx);
                                    });
                                }
                                row_popover.update(cx, |state, cx| {
                                    state.dismiss(window, cx);
                                });
                                row_on_select(orig_idx, window, cx);
                            })
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(Metrics::TYPE_UI))
                                    .font_weight(if selected {
                                        FontWeight::MEDIUM
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .text_color(palette.fg)
                                    .child(opt.label.clone()),
                            )
                            .child(
                                h_flex()
                                    .flex_shrink_0()
                                    .items_center()
                                    .gap(px(8.))
                                    .when_some(opt.detail.clone(), |el, detail| {
                                        el.child(
                                            div()
                                                .when(opt.detail_mono, |d| {
                                                    d.font_family(MONO_FONT)
                                                        .text_size(px(Metrics::TYPE_META))
                                                })
                                                .when(!opt.detail_mono, |d| {
                                                    d.text_size(px(Metrics::TYPE_DESC))
                                                })
                                                .text_color(palette.fg_subtle)
                                                .child(detail),
                                        )
                                    })
                                    .child(
                                        div()
                                            .w(px(14.))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .when(selected, |slot| {
                                                slot.child(lucide_icon(
                                                    IconName::Check,
                                                    px(13.),
                                                    palette.fg,
                                                ))
                                            }),
                                    ),
                            ),
                    );
                }
            }

            let list_debug_id = format!("{menu_trigger_id}-list");
            let search_debug_id = format!("{menu_trigger_id}-search");
            v_flex()
                .w_full()
                .min_w_0()
                .when_some(search_state, |el, search| {
                    el.child(
                        div()
                            .w_full()
                            .min_w_0()
                            .mb(px(4.))
                            .pb(px(5.))
                            .border_b_1()
                            .border_color(palette.border_subtle)
                            .child(
                                h_flex()
                                    .debug_selector(move || search_debug_id)
                                    .w_full()
                                    .min_w_0()
                                    .h(px(28.))
                                    .px(px(8.))
                                    .gap(px(6.))
                                    .rounded(px(Metrics::RADIUS_MD))
                                    .bg(palette.bg)
                                    .border_1()
                                    .border_color(palette.border)
                                    .items_center()
                                    .child(lucide_icon(
                                        IconName::Search,
                                        px(12.),
                                        palette.fg_subtle,
                                    ))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .child(Input::new(&search).appearance(false).small()),
                                    ),
                            ),
                    )
                })
                .child(
                    div()
                        .relative()
                        .w_full()
                        .min_w_0()
                        .child(
                            div()
                                .id(SharedString::from(list_debug_id.clone()))
                                .debug_selector(move || list_debug_id)
                                .w_full()
                                .min_w_0()
                                .max_h(px(300.))
                                .overflow_y_scroll()
                                .overflow_x_hidden()
                                .restrict_scroll_to_axis()
                                .track_scroll(&scroll_handle)
                                .child(list_rows),
                        )
                        .when(needs_scroll, |el| {
                            el.child(Scrollbar::vertical(&scroll_handle))
                        }),
                )
                .with_animation(
                    SharedString::from(format!("anim-select-menu-{menu_trigger_id}")),
                    Animation::new(Duration::from_millis(120)).with_easing(ease_out_quint()),
                    |el, delta| el.opacity(delta),
                )
        })
        .into_any_element()
}

/// Renders a standardized `28px` live-status pill for pane headers (`Dashboard`, `Jobs`).
pub fn status_pill(
    id: Option<SharedString>,
    dot_color: Hsla,
    label: impl Into<SharedString>,
    palette: ThemePalette,
) -> AnyElement {
    let pill = h_flex()
        .h(px(Metrics::BTN_H))
        .flex_shrink_0()
        .items_center()
        .gap(px(6.))
        .px(px(10.))
        .rounded(px(Metrics::RADIUS_MD))
        .bg(palette.surface_2)
        .border_1()
        .border_color(palette.border_subtle)
        .child(status_dot(dot_color))
        .child(
            div()
                .text_size(px(Metrics::TYPE_DESC))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(palette.fg_muted)
                .whitespace_nowrap()
                .child(label.into()),
        );
    match id {
        Some(el_id) => pill.id(el_id).into_any_element(),
        None => pill.into_any_element(),
    }
}

/// Copy-to-clipboard button matching `action_button` heights and copied checkmark feedback.
#[derive(IntoElement)]
pub struct CopyButton {
    id: SharedString,
    value: SharedString,
    size: ActionSize,
    tooltip: Option<SharedString>,
    palette: ThemePalette,
}

impl CopyButton {
    pub fn tooltip(mut self, tip: impl Into<SharedString>) -> Self {
        self.tooltip = Some(tip.into());
        self
    }
}

impl RenderOnce for CopyButton {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let copied = window.use_keyed_state(
            SharedString::from(format!("copy-btn-state:{}", self.id)),
            cx,
            |_, _| false,
        );
        let is_copied = *copied.read(cx);
        let value = self.value;
        action_button(
            ActionButtonSpec {
                id: self.id,
                label: None,
                icon: Some(if is_copied {
                    IconName::Check
                } else {
                    IconName::Copy
                }),
                variant: ActionVariant::Ghost,
                size: self.size,
                disabled: false,
                tooltip: Some(if is_copied {
                    "Copied".into()
                } else {
                    self.tooltip.unwrap_or_else(|| "Copy".into())
                }),
                palette: self.palette,
            },
            move |_, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(value.to_string()));
                copied.update(cx, |flag, cx| {
                    *flag = true;
                    cx.notify();
                });
                let copied_reset = copied.downgrade();
                cx.spawn(async move |cx| {
                    cx.background_executor().timer(Duration::from_secs(2)).await;
                    let _ = copied_reset.update(cx, |flag, cx| {
                        *flag = false;
                        cx.notify();
                    });
                })
                .detach();
            },
        )
    }
}

/// Builds a unified copy-to-clipboard button matching `action_button` heights and feedback.
pub fn copy_button(
    id: impl Into<SharedString>,
    value: impl Into<SharedString>,
    size: ActionSize,
    palette: ThemePalette,
) -> CopyButton {
    CopyButton {
        id: id.into(),
        value: value.into(),
        size,
        tooltip: None,
        palette,
    }
}

/// Renders a left-aligned disclosure toggle that never stretches or centers inside a `v_flex()`.
pub fn disclosure_button(
    id: impl Into<SharedString>,
    expanded: bool,
    label: impl Into<SharedString>,
    palette: ThemePalette,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> AnyElement {
    let icon = if expanded {
        IconName::ChevronDown
    } else {
        IconName::ChevronRight
    };
    h_flex()
        .w_full()
        .items_center()
        .child(
            div()
                .id(id.into())
                .h(px(Metrics::ROW_BTN_H))
                .px(px(6.))
                .ml(px(-6.))
                .rounded(px(Metrics::RADIUS_SM))
                .flex()
                .items_center()
                .gap(px(5.))
                .cursor_pointer()
                .text_size(px(Metrics::TYPE_DESC))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(palette.fg_muted)
                .hover(move |s| s.bg(palette.hover).text_color(palette.fg))
                .on_click(move |_, window, cx| on_click(window, cx))
                .child(lucide_icon(icon, px(ICON_MICRO), palette.fg_subtle))
                .child(label.into()),
        )
        .into_any_element()
}

/// One exclusive choice inside `segmented_control`.
pub struct SegmentOption {
    pub label: SharedString,
    pub count: Option<usize>,
}

impl SegmentOption {
    pub fn new(label: impl Into<SharedString>) -> Self {
        Self {
            label: label.into(),
            count: None,
        }
    }

    /// Always displays `count` beside the segment label, including zero.
    pub fn with_count(mut self, count: usize) -> Self {
        self.count = Some(count);
        self
    }

    /// Displays `count` beside the segment label only when greater than zero.
    pub fn with_nonzero_count(mut self, count: usize) -> Self {
        self.count = (count > 0).then_some(count);
        self
    }

    /// Formats the rendered segment text with any configured count suffix.
    pub fn format_label(&self) -> SharedString {
        match self.count {
            Some(c) => SharedString::from(format!("{} ({c})", self.label)),
            None => self.label.clone(),
        }
    }
}

/// Renders the single unified Hex / OpenCode segmented control (`6px` track, `2px` groove, `4px` thumb).
pub fn segmented_control(
    id_prefix: impl Into<SharedString>,
    options: Vec<SegmentOption>,
    selected_index: usize,
    palette: ThemePalette,
    on_select: impl Fn(usize, &mut Window, &mut App) + 'static,
) -> AnyElement {
    if options.is_empty() {
        return div().into_any_element();
    }
    let id_prefix: SharedString = id_prefix.into();
    let on_select = std::rc::Rc::new(on_select);
    let mut track = h_flex()
        .id(id_prefix.clone())
        .flex_shrink_0()
        .p(px(2.))
        .gap(px(2.))
        .rounded(px(Metrics::RADIUS_MD))
        .bg(palette.surface_2)
        .border_1()
        .border_color(palette.border_subtle);

    for (idx, opt) in options.into_iter().enumerate() {
        let selected = idx == selected_index;
        let handler = std::rc::Rc::clone(&on_select);
        let seg_id = SharedString::from(format!("{id_prefix}-{idx}"));
        let text = opt.format_label();
        track = track.child(
            div()
                .id(seg_id)
                .h(px(22.))
                .px(px(10.))
                .rounded(px(Metrics::RADIUS_SM))
                .flex()
                .items_center()
                .justify_center()
                .whitespace_nowrap()
                .cursor_pointer()
                .text_size(px(Metrics::TYPE_DESC))
                .font_weight(if selected {
                    gpui::FontWeight::MEDIUM
                } else {
                    gpui::FontWeight::NORMAL
                })
                .text_color(if selected {
                    palette.fg
                } else {
                    palette.fg_muted
                })
                .when(selected, |el| {
                    el.bg(palette.surface_elevated)
                        .border_1()
                        .border_color(palette.border)
                })
                .when(!selected, |el| {
                    el.border_1()
                        .border_color(gpui::transparent_black())
                        .hover(move |s| s.text_color(palette.fg))
                })
                .on_click(move |_, window, cx| handler(idx, window, cx))
                .child(text),
        );
    }

    track.into_any_element()
}

/// Renders the standardized `56px` pane header: title and optional view switch on the left, actions on the right.
pub fn pane_header(
    title: impl Into<SharedString>,
    subtitle: Option<SharedString>,
    left_extra: Option<AnyElement>,
    right_actions: Option<AnyElement>,
    palette: ThemePalette,
) -> AnyElement {
    h_flex()
        .w_full()
        .min_w_0()
        .min_h(px(Metrics::HEADER_H))
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(12.))
        .child(
            h_flex()
                .min_w_0()
                .flex_1()
                .flex_wrap()
                .items_center()
                .gap(px(12.))
                .child(
                    v_flex()
                        .min_w_0()
                        .gap(px(2.))
                        .child(
                            div()
                                .text_size(px(Metrics::TYPE_DISPLAY))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(palette.fg)
                                .truncate()
                                .child(title.into()),
                        )
                        .when_some(subtitle, |el, sub| {
                            el.child(
                                div()
                                    .text_size(px(Metrics::TYPE_DESC))
                                    .text_color(palette.fg_muted)
                                    .truncate()
                                    .child(sub),
                            )
                        }),
                )
                .when_some(left_extra, |el, extra| el.child(extra)),
        )
        .when_some(right_actions, |el, actions| {
            el.child(
                h_flex()
                    .min_w_0()
                    .max_w_full()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.))
                    .child(actions),
            )
        })
        .into_any_element()
}

/// Renders a quiet section label (`13px` medium muted) with an optional trailing action or note.
pub fn section_header(
    label: impl Into<SharedString>,
    trailing: Option<AnyElement>,
    palette: ThemePalette,
) -> AnyElement {
    h_flex()
        .w_full()
        .min_w_0()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_size(px(Metrics::TYPE_UI))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(palette.fg_muted)
                .child(label.into()),
        )
        .when_some(trailing, |el, right| {
            el.child(div().flex_shrink_0().child(right))
        })
        .into_any_element()
}

/// Optional cancel button displayed beside the submit action in `composer_card`.
pub struct ComposerCancelSpec {
    pub id: SharedString,
    pub label: SharedString,
    pub on_click: ActionCallback,
}

/// Configuration for a calm neutral Hex-style comment or question composer card.
pub struct ComposerCardSpec {
    pub title: Option<SharedString>,
    pub location: Option<SharedString>,
    pub header_hint: Option<SharedString>,
    pub footer_hint: Option<SharedString>,
    pub submit_id: SharedString,
    pub submit_label: SharedString,
    pub submit_icon: Option<IconName>,
    pub submit_variant: ActionVariant,
    pub button_size: ActionSize,
    pub disabled: bool,
    pub palette: ThemePalette,
}

/// Renders a recessed neutral textarea container without a neon outer focus ring.
pub fn recessed_textarea(
    input: &Entity<TextareaState>,
    disabled: bool,
    palette: ThemePalette,
    window: &Window,
    cx: &App,
) -> AnyElement {
    let focused = input.read(cx).focus_handle(cx).is_focused(window);
    div()
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .rounded(px(Metrics::RADIUS_MD))
        .bg(palette.bg)
        .border_1()
        .border_color(if focused {
            palette.border_strong
        } else {
            palette.border
        })
        .child(Textarea::new(input).appearance(false).disabled(disabled))
        .into_any_element()
}

/// Renders a single-shell OpenCode comment composer card with a borderless textarea inside.
pub fn composer_card(
    spec: ComposerCardSpec,
    input: &Entity<TextareaState>,
    cancel: Option<ComposerCancelSpec>,
    on_submit: impl Fn(&mut Window, &mut App) + 'static,
    window: &Window,
    cx: &App,
) -> AnyElement {
    let palette = spec.palette;
    let focused = input.read(cx).focus_handle(cx).is_focused(window);
    let is_inline = spec.location.is_some();
    let mut inner = v_flex().w_full().min_w_0();

    if !is_inline && let Some(title) = spec.title {
        inner = inner.child(
            h_flex()
                .w_full()
                .min_w_0()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .px(px(12.))
                .pt(px(10.))
                .child(
                    div()
                        .flex_shrink_0()
                        .text_size(px(Metrics::TYPE_UI))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.fg)
                        .child(title),
                )
                .when_some(spec.header_hint, |el, hint| {
                    el.child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(Metrics::TYPE_META))
                            .text_color(palette.fg_subtle)
                            .child(hint),
                    )
                }),
        );
    }

    let mut actions = h_flex().flex_shrink_0().items_center().gap(px(6.));
    if let Some(cancel_spec) = cancel {
        let on_cancel = cancel_spec.on_click;
        actions = actions.child(action_button(
            ActionButtonSpec {
                id: cancel_spec.id,
                label: Some(cancel_spec.label),
                icon: None,
                variant: ActionVariant::Ghost,
                size: spec.button_size,
                disabled: false,
                tooltip: None,
                palette,
            },
            move |window, cx| on_cancel(window, cx),
        ));
    }
    let anim_id = SharedString::from(format!("anim-{}", spec.submit_id));
    actions = actions.child(action_button(
        ActionButtonSpec {
            id: spec.submit_id,
            label: Some(spec.submit_label),
            icon: spec.submit_icon,
            variant: spec.submit_variant,
            size: spec.button_size,
            disabled: spec.disabled,
            tooltip: None,
            palette,
        },
        on_submit,
    ));

    let footer_meta = h_flex()
        .flex_1()
        .min_w_0()
        .flex_wrap()
        .items_center()
        .gap(px(8.))
        .when_some(spec.location, |el, loc| {
            el.child(
                div()
                    .min_w_0()
                    .truncate()
                    .font_family(MONO_FONT)
                    .text_size(px(Metrics::TYPE_META))
                    .text_color(palette.fg_muted)
                    .child(loc),
            )
        })
        .when_some(spec.footer_hint, |el, hint| {
            el.child(
                div()
                    .flex_shrink_0()
                    .text_size(px(Metrics::TYPE_META))
                    .text_color(palette.fg_subtle)
                    .child(hint),
            )
        });

    inner = inner
        .child(
            div().w_full().min_w_0().px(px(2.)).pt(px(2.)).child(
                Textarea::new(input)
                    .appearance(false)
                    .disabled(spec.disabled),
            ),
        )
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .px(px(12.))
                .pb(px(10.))
                .pt(px(2.))
                .child(footer_meta)
                .child(actions),
        );

    let card = div()
        .w_full()
        .min_w_0()
        .flex_shrink_0()
        .rounded(px(Metrics::RADIUS_MD))
        .bg(palette.surface)
        .border_1()
        .border_color(if focused {
            palette.border_strong
        } else {
            palette.border
        })
        .shadow_sm()
        .overflow_hidden()
        .child(inner);

    if is_inline {
        card.with_animation(
            anim_id,
            Animation::new(Duration::from_millis(120)).with_easing(ease_out_quint()),
            |el, delta| el.opacity(delta),
        )
        .into_any_element()
    } else {
        card.into_any_element()
    }
}

/// Builds a selectable Markdown `TextView` with Mermaid diagram support and OpenCode translucent inline code pills.
pub fn markdown_view(
    id: impl Into<ElementId>,
    source: impl Into<SharedString>,
    mermaid_plugin: MermaidMarkdownPlugin,
    palette: ThemePalette,
) -> TextView {
    TextView::markdown(id, source)
        .plugin(mermaid_plugin)
        .selectable(true)
        .inline_code_style(StyleRefinement::default().bg(palette.inline_code_bg))
}

/// Returns a standard `8px` radius card with subtle hairline border sitting on `bg_base`.
pub fn surface_card(palette: ThemePalette) -> Div {
    div()
        .w_full()
        .min_w_0()
        .flex_shrink_0()
        .rounded(px(Metrics::RADIUS_LG))
        .bg(palette.surface)
        .border_1()
        .border_color(palette.border)
        .overflow_hidden()
}

/// Renders a 6px circular indicator dot for live stream or worker states.
pub fn status_dot(color: gpui::Hsla) -> Div {
    div()
        .w(px(6.))
        .h(px(6.))
        .flex_shrink_0()
        .rounded(px(999.))
        .bg(color)
}

/// Configuration for a clickable summary metric tile used on Dashboard and Project views.
pub struct StatTileSpec {
    pub id: &'static str,
    pub icon: IconName,
    pub accent: gpui::Hsla,
    pub title: SharedString,
    pub value: String,
    pub subtitle: String,
    pub palette: ThemePalette,
}

/// Renders a clickable metric card aligned with Hex typography and `8px` card corners.
pub fn stat_tile(
    spec: StatTileSpec,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> AnyElement {
    let palette = spec.palette;
    let debug_id = spec.id;
    div()
        .id(spec.id)
        .debug_selector(move || debug_id.to_string())
        .min_w(px(150.))
        .flex_1()
        .overflow_hidden()
        .p(px(12.))
        .rounded(px(Metrics::RADIUS_LG))
        .bg(palette.surface)
        .border_1()
        .border_color(palette.border)
        .cursor_pointer()
        .hover(move |s| s.bg(palette.surface_2).border_color(palette.border_strong))
        .on_click(move |_, window, cx| on_click(window, cx))
        .child(
            v_flex()
                .min_w_0()
                .gap(px(4.))
                .child(
                    h_flex()
                        .min_w_0()
                        .items_center()
                        .justify_between()
                        .gap(px(6.))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(Metrics::TYPE_DESC))
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .text_color(palette.fg_muted)
                                .child(spec.title),
                        )
                        .child(div().flex_shrink_0().child(lucide_icon(
                            spec.icon,
                            px(ICON_ROW),
                            spec.accent,
                        ))),
                )
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(px(Metrics::TYPE_DISPLAY))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(palette.fg)
                        .child(spec.value),
                )
                .child(
                    div()
                        .min_w_0()
                        .text_size(px(Metrics::TYPE_META))
                        .text_color(palette.fg_subtle)
                        .truncate()
                        .child(spec.subtitle),
                ),
        )
        .into_any_element()
}

/// Renders one settings row inside a `grouped_card` with no hover fill on the row itself.
pub fn setting_row(
    title: impl Into<SharedString>,
    description: Option<SharedString>,
    control: AnyElement,
    palette: ThemePalette,
) -> AnyElement {
    let min_h = if description.is_some() {
        Metrics::ROW_H_DESCRIBED
    } else {
        Metrics::ROW_H
    };
    h_flex()
        .w_full()
        .min_w_0()
        .min_h(px(min_h))
        .px(px(16.))
        .py(px(12.))
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(12.))
        .child(
            v_flex()
                .flex_1()
                .min_w(px(180.))
                .gap(px(2.))
                .child(
                    div()
                        .text_size(px(Metrics::TYPE_UI))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(palette.fg)
                        .child(title.into()),
                )
                .when_some(description, |el, desc| {
                    el.child(
                        div()
                            .text_size(px(Metrics::TYPE_DESC))
                            .text_color(palette.fg_muted)
                            .child(desc),
                    )
                }),
        )
        .child(div().flex_shrink_0().child(control))
        .into_any_element()
}

/// Wraps rows inside one rounded card separated by edge-to-edge hairline rules.
pub fn grouped_card(rows: Vec<AnyElement>, palette: ThemePalette) -> AnyElement {
    if rows.is_empty() {
        return div().into_any_element();
    }
    let mut stack = v_flex().w_full().min_w_0();
    for (idx, row) in rows.into_iter().enumerate() {
        let mut cell = div().w_full().min_w_0();
        if idx > 0 {
            cell = cell.border_t_1().border_color(palette.border_subtle);
        }
        stack = stack.child(cell.child(row));
    }
    surface_card(palette).child(stack).into_any_element()
}

/// Renders a quiet non-clickable status badge (`22px` height, `4px` radius, `12px` medium).
pub fn tone_badge(label: impl Into<SharedString>, tone: ToneStyle) -> Div {
    h_flex()
        .h(px(22.))
        .flex_shrink_0()
        .max_w_full()
        .overflow_hidden()
        .items_center()
        .gap(px(4.))
        .px(px(7.))
        .rounded(px(Metrics::RADIUS_SM))
        .bg(tone.bg)
        .border_1()
        .border_color(tone.border)
        .text_size(px(Metrics::TYPE_DESC))
        .font_weight(gpui::FontWeight::MEDIUM)
        .text_color(tone.fg)
        .whitespace_nowrap()
        .child(div().min_w_0().truncate().child(label.into()))
}

/// Renders a neutral metadata badge matching Hex's "Built in" pill style.
pub fn neutral_badge(label: impl Into<SharedString>, palette: ThemePalette) -> Div {
    tone_badge(
        label,
        ToneStyle {
            bg: palette.surface_2,
            border: palette.border_subtle,
            fg: palette.fg_muted,
        },
    )
}

/// Renders a compact monospace shortcut keycap (`⌘K`, `[`).
pub fn keycap(label: impl Into<SharedString>, palette: ThemePalette) -> Div {
    div()
        .flex_shrink_0()
        .px(px(5.))
        .py(px(1.))
        .rounded(px(Metrics::RADIUS_SM))
        .bg(palette.surface_3)
        .font_family(MONO_FONT)
        .text_size(px(Metrics::TYPE_META))
        .text_color(palette.fg_muted)
        .child(label.into())
}

/// Owned UI click callback used by `kit` banner and empty-state actions.
pub type ActionCallback = Box<dyn Fn(&mut Window, &mut App)>;

/// Renders an inline error banner with an optional Retry action.
pub fn error_panel(
    id: impl Into<SharedString>,
    message: impl Into<SharedString>,
    palette: ThemePalette,
    on_retry: Option<ActionCallback>,
) -> AnyElement {
    let id = id.into();
    h_flex()
        .id(id.clone())
        .w_full()
        .min_w_0()
        .flex_shrink_0()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(10.))
        .px(px(12.))
        .py(px(10.))
        .rounded(px(Metrics::RADIUS_MD))
        .bg(palette.danger_bg)
        .border_1()
        .border_color(palette.danger_border)
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .gap(px(8.))
                .child(lucide_icon(
                    IconName::CircleAlert,
                    px(ICON_ROW),
                    palette.danger,
                ))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(Metrics::TYPE_DESC))
                        .text_color(palette.danger)
                        .child(message.into()),
                ),
        )
        .when_some(on_retry, |el, retry| {
            let retry_id = SharedString::from(format!("{id}-retry"));
            el.child(action_button(
                ActionButtonSpec {
                    id: retry_id,
                    label: Some("Retry".into()),
                    icon: Some(IconName::RotateCcw),
                    variant: ActionVariant::Secondary,
                    size: ActionSize::Row,
                    disabled: false,
                    tooltip: None,
                    palette,
                },
                move |window, cx| retry(window, cx),
            ))
        })
        .into_any_element()
}

/// Renders a centered empty state with a subtle icon tile, title, short description, and optional action.
pub fn empty_state(
    icon: IconName,
    title: impl Into<SharedString>,
    description: impl Into<SharedString>,
    action: Option<AnyElement>,
    palette: ThemePalette,
) -> AnyElement {
    v_flex()
        .w_full()
        .py(px(36.))
        .px(px(24.))
        .items_center()
        .justify_center()
        .gap(px(10.))
        .child(
            div()
                .w(px(36.))
                .h(px(36.))
                .rounded(px(Metrics::RADIUS_LG))
                .bg(palette.surface_2)
                .border_1()
                .border_color(palette.border_subtle)
                .flex()
                .items_center()
                .justify_center()
                .child(lucide_icon(icon, px(ICON_NAV), palette.fg_muted)),
        )
        .child(
            div()
                .text_size(px(Metrics::TYPE_BODY))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(palette.fg)
                .child(title.into()),
        )
        .child(
            div()
                .max_w(px(320.))
                .text_size(px(Metrics::TYPE_DESC))
                .text_color(palette.fg_muted)
                .text_center()
                .child(description.into()),
        )
        .when_some(action, |el, btn| el.child(div().pt(px(4.)).child(btn)))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use gpui_component::ThemeMode;

    use super::*;

    #[test]
    fn primary_and_secondary_button_colors_preserve_contrast_across_themes() {
        for mode in [ThemeMode::Dark, ThemeMode::Light] {
            let palette = ThemePalette::for_mode(mode);
            let primary = resolve_button_colors(ActionVariant::Primary, palette);
            assert_eq!(primary.bg, palette.primary_bg);
            assert_eq!(primary.fg, palette.primary_fg);
            assert_eq!(primary.icon, palette.primary_fg);
            assert_ne!(primary.bg, primary.fg);

            let secondary = resolve_button_colors(ActionVariant::Secondary, palette);
            assert_ne!(secondary.bg, palette.surface);
            assert_ne!(secondary.bg, secondary.hover_bg);
            assert_eq!(secondary.fg, palette.fg);
        }
    }

    #[test]
    fn segment_option_count_formatting_table() {
        struct SegmentCase {
            option: SegmentOption,
            expected: &'static str,
        }
        let cases = [
            SegmentCase {
                option: SegmentOption::new("All"),
                expected: "All",
            },
            SegmentCase {
                option: SegmentOption::new("Failed").with_count(0),
                expected: "Failed (0)",
            },
            SegmentCase {
                option: SegmentOption::new("Running").with_count(4),
                expected: "Running (4)",
            },
            SegmentCase {
                option: SegmentOption::new("Candidate").with_nonzero_count(0),
                expected: "Candidate",
            },
            SegmentCase {
                option: SegmentOption::new("Candidate").with_nonzero_count(3),
                expected: "Candidate (3)",
            },
        ];
        for case in cases {
            assert_eq!(case.option.format_label().as_ref(), case.expected);
        }
    }

    #[test]
    fn metrics_keep_concentric_segmented_radius_invariant() {
        assert_eq!(Metrics::RADIUS_MD - 2.0, Metrics::RADIUS_SM);
    }

    #[test]
    fn palette_tone_helpers_match_semantic_tokens_across_themes() {
        for mode in [ThemeMode::Dark, ThemeMode::Light] {
            let palette = ThemePalette::for_mode(mode);
            let cases = [
                (
                    palette.ok_tone(),
                    palette.ok_bg,
                    palette.ok_border,
                    palette.ok,
                ),
                (
                    palette.warn_tone(),
                    palette.warn_bg,
                    palette.warn_border,
                    palette.warn,
                ),
                (
                    palette.danger_tone(),
                    palette.danger_bg,
                    palette.danger_border,
                    palette.danger,
                ),
                (
                    palette.info_tone(),
                    palette.info_bg,
                    palette.info_border,
                    palette.info,
                ),
                (
                    palette.ai_tone(),
                    palette.ai_bg,
                    palette.ai_border,
                    palette.ai,
                ),
            ];
            for (tone, bg, border, fg) in cases {
                assert_eq!(tone.bg, bg);
                assert_eq!(tone.border, border);
                assert_eq!(tone.fg, fg);
            }
        }
    }

    #[test]
    fn segmented_control_accepts_dynamic_and_static_prefixes() {
        let palette = ThemePalette::for_mode(ThemeMode::Dark);
        let _static = segmented_control(
            "static-prefix",
            vec![SegmentOption::new("A"), SegmentOption::new("B")],
            0,
            palette,
            |_, _, _| {},
        );
        let dynamic_prefix = format!("{}-mode", "step-1-vis-0");
        let _dynamic = segmented_control(
            dynamic_prefix,
            vec![SegmentOption::new("Preview"), SegmentOption::new("Code")],
            1,
            palette,
            |_, _, _| {},
        );
    }

    #[gpui::test]
    fn select_menu_opens_filters_with_space_selects_original_index_and_dismisses(
        cx: &mut gpui::TestAppContext,
    ) {
        use std::cell::Cell;

        use gpui::{AppContext as _, Context, Modifiers, Render, VisualTestContext};
        use gpui_component::Root;

        struct SelectHarness {
            selected: Rc<Cell<Option<usize>>>,
            labels: Vec<&'static str>,
        }

        impl Render for SelectHarness {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> impl IntoElement {
                let palette = ThemePalette::for_mode(ThemeMode::Dark);
                let active = self.selected.get().unwrap_or(0);
                let options = self
                    .labels
                    .iter()
                    .enumerate()
                    .map(|(idx, label)| SelectMenuOption::new(*label, idx == active))
                    .collect();
                let selected = Rc::clone(&self.selected);
                div().size_full().p(px(24.)).child(select_menu(
                    SelectMenuSpec::new(
                        DropdownButtonSpec {
                            id: "test-select".into(),
                            label: self.labels[active].into(),
                            icon: None,
                            size: ActionSize::Standard,
                            disabled: false,
                            tooltip: None,
                            palette,
                        },
                        options,
                    )
                    .search_placeholder("Search items..."),
                    move |idx, _, _| {
                        selected.set(Some(idx));
                    },
                ))
            }
        }

        cx.update(|cx| {
            gpui_component::init(cx);
        });
        let selected = Rc::new(Cell::new(None));
        let selected_ref = Rc::clone(&selected);
        let window_handle = cx.add_window(|window, cx| {
            let view = cx.new(|_| SelectHarness {
                selected: selected_ref,
                labels: vec![
                    "alpha zero",
                    "alpha one",
                    "alpha two",
                    "alpha three",
                    "alpha four",
                    "alpha five",
                    "alpha six",
                    "alpha seven",
                    "alpha eight",
                    "beta nine",
                ],
            });
            Root::new(view, window, cx)
        });
        let mut visual_cx = VisualTestContext::from_window(window_handle.into(), cx);
        visual_cx.update(|window, cx| window.draw(cx).clear(cx));

        let trigger = visual_cx
            .debug_bounds("test-select")
            .expect("select trigger bounds");
        visual_cx.simulate_click(trigger.center(), Modifiers::none());
        visual_cx.run_until_parked();
        visual_cx.update(|window, cx| window.draw(cx).clear(cx));

        let search_bounds = visual_cx
            .debug_bounds("test-select-search")
            .expect("search input shown when option count exceeds threshold");
        assert!(visual_cx.debug_bounds("test-select-opt-0").is_some());
        assert!(visual_cx.debug_bounds("test-select-opt-9").is_some());

        visual_cx.simulate_click(search_bounds.center(), Modifiers::none());
        visual_cx.simulate_input("beta nine");
        visual_cx.run_until_parked();
        visual_cx.update(|window, cx| window.draw(cx).clear(cx));

        assert!(
            visual_cx.debug_bounds("test-select-opt-0").is_none(),
            "non-matching option should be filtered out"
        );
        let target = visual_cx
            .debug_bounds("test-select-opt-9")
            .expect("filtered option opt-9 must remain visible");
        visual_cx.simulate_click(target.center(), Modifiers::none());
        visual_cx.run_until_parked();
        visual_cx.update(|window, cx| window.draw(cx).clear(cx));

        assert_eq!(selected.get(), Some(9));
        assert!(
            visual_cx.debug_bounds("test-select-list").is_none(),
            "popover must dismiss after selection"
        );
    }

    #[test]
    fn clamp_pane_width_handles_normal_inverted_and_bounds() {
        struct ClampCase {
            name: &'static str,
            start: f32,
            delta: f32,
            min_w: f32,
            max_w: f32,
            invert: bool,
            expected: f32,
        }

        let cases = [
            ClampCase {
                name: "left rail widens on positive delta",
                start: 260.0,
                delta: 40.0,
                min_w: 200.0,
                max_w: 440.0,
                invert: false,
                expected: 300.0,
            },
            ClampCase {
                name: "left rail clamps to max",
                start: 400.0,
                delta: 120.0,
                min_w: 200.0,
                max_w: 440.0,
                invert: false,
                expected: 440.0,
            },
            ClampCase {
                name: "left rail clamps to min",
                start: 220.0,
                delta: -80.0,
                min_w: 200.0,
                max_w: 440.0,
                invert: false,
                expected: 200.0,
            },
            ClampCase {
                name: "right rail widens on negative delta",
                start: 280.0,
                delta: -50.0,
                min_w: 220.0,
                max_w: 480.0,
                invert: true,
                expected: 330.0,
            },
            ClampCase {
                name: "right rail clamps to min on large positive delta",
                start: 280.0,
                delta: 100.0,
                min_w: 220.0,
                max_w: 480.0,
                invert: true,
                expected: 220.0,
            },
            ClampCase {
                name: "zero delta preserves start width",
                start: 270.0,
                delta: 0.0,
                min_w: 220.0,
                max_w: 480.0,
                invert: false,
                expected: 270.0,
            },
        ];

        for case in cases {
            assert_eq!(
                clamp_pane_width(case.start, case.delta, case.min_w, case.max_w, case.invert),
                case.expected,
                "case '{}' mismatch",
                case.name
            );
        }
    }

    #[gpui::test]
    async fn vertical_resize_handle_receives_clicks_across_seam_and_double_click_reset(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::{
            AppContext as _, Context, Modifiers, MouseDownEvent, Render, VisualTestContext, point,
        };
        use gpui_component::{Root, ThemeMode};
        use std::cell::Cell;

        struct ResizeHarness {
            starts: Rc<Cell<usize>>,
            resets: Rc<Cell<usize>>,
        }

        impl Render for ResizeHarness {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> impl IntoElement {
                let palette = ThemePalette::for_mode(ThemeMode::Dark);
                let starts = Rc::clone(&self.starts);
                let resets = Rc::clone(&self.resets);
                h_flex()
                    .relative()
                    .size_full()
                    .child(
                        div()
                            .w(px(200.))
                            .h_full()
                            .flex_shrink_0()
                            .overflow_hidden()
                            .border_r_1()
                            .border_color(palette.border),
                    )
                    .child(div().flex_1().h_full().occlude())
                    .child(vertical_resize_handle(
                        "test-resize-overlay",
                        ResizeHandleAnchor::Left(200.0),
                        false,
                        palette,
                        move |_, _, _| starts.set(starts.get() + 1),
                        move |_, _| resets.set(resets.get() + 1),
                    ))
            }
        }

        cx.update(|cx| {
            gpui_component::init(cx);
        });
        let starts = Rc::new(Cell::new(0usize));
        let resets = Rc::new(Cell::new(0usize));
        let starts_ref = Rc::clone(&starts);
        let resets_ref = Rc::clone(&resets);
        let window_handle = cx.add_window(|window, cx| {
            let view = cx.new(|_| ResizeHarness {
                starts: starts_ref,
                resets: resets_ref,
            });
            Root::new(view, window, cx)
        });
        let mut visual_cx = VisualTestContext::from_window(window_handle.into(), cx);
        visual_cx.update(|window, cx| window.draw(cx).clear(cx));

        // 3px left of seam (inside overflow_hidden left pane).
        visual_cx.simulate_click(point(px(197.), px(80.)), Modifiers::none());
        // 3px right of seam (above occluding right pane).
        visual_cx.simulate_click(point(px(203.), px(80.)), Modifiers::none());
        assert_eq!(
            starts.get(),
            2,
            "overlay must capture clicks on both sides of seam"
        );

        // Double-click at seam triggers reset instead of start.
        visual_cx.simulate_event(MouseDownEvent {
            button: MouseButton::Left,
            position: point(px(200.), px(80.)),
            modifiers: Modifiers::none(),
            click_count: 2,
            first_mouse: false,
        });
        assert_eq!(resets.get(), 1, "double-click on seam must trigger reset");
        assert_eq!(starts.get(), 2, "double-click must not increment starts");
    }
}
