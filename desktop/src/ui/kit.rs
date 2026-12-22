use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    Anchor, Animation, AnimationExt as _, AnyElement, App, ClickEvent, ClipboardItem, CursorStyle,
    DispatchPhase, Div, ElementId, Entity, FocusHandle, Focusable as _, FontWeight, Hsla,
    InteractiveElement, Interactivity, IntoElement, KeyDownEvent, MouseButton, MouseMoveEvent,
    MouseUpEvent, ParentElement as _, Pixels, Refineable as _, RenderOnce, ScrollEvent,
    ScrollHandle, SharedString, Stateful, StatefulInteractiveElement as _, StyleRefinement, Styled,
    Subscription, Task, Window, canvas, div, ease_out_quint, point, px,
};
use gpui_component::input::{Input, InputState, Textarea, TextareaState};
use gpui_component::notification::NotificationType;
use gpui_component::popover::{Popover, PopoverState};
use gpui_component::scroll::{Scrollbar, ScrollbarMode};
use gpui_component::text::TextView;
use gpui_component::tooltip::Tooltip;
use gpui_component::{Selectable, Sizable as _, h_flex, v_flex};
use gpui_kit_assets::IconName;

use crate::assets::{ICON_MICRO, ICON_NAV, ICON_ROW, lucide_icon};
use crate::theme::{MONO_FONT, ThemePalette, ToneStyle};
use crate::ui::mermaid::MermaidMarkdownPlugin;
use crate::ui::push_toast;
use crate::ui::review::valid_http_url;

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

/// Outcome of applying one pointer move to a split-pane resize drag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaneResizeUpdate {
    Unchanged,
    Resized,
    Ended,
}

/// Applies one pointer move to a split-pane resize drag without overwriting widths on release.
pub fn update_pane_resize_drag(
    drag_slot: &mut Option<PaneResizeDrag>,
    current_width: &mut f32,
    ev: &MouseMoveEvent,
    min_w: f32,
    max_w: f32,
    invert: bool,
) -> PaneResizeUpdate {
    let Some(drag) = *drag_slot else {
        return PaneResizeUpdate::Unchanged;
    };
    if !ev.dragging() {
        *drag_slot = None;
        return PaneResizeUpdate::Ended;
    }
    let delta = f32::from(ev.position.x - drag.start_x);
    let next = clamp_pane_width(drag.start_width, delta, min_w, max_w, invert);
    if (next - *current_width).abs() > 0.5 {
        *current_width = next;
        PaneResizeUpdate::Resized
    } else {
        PaneResizeUpdate::Unchanged
    }
}

/// Maximum number of intra-view jump checkpoints retained per history stack.
pub const MAX_INTRA_VIEW_HISTORY: usize = 64;

/// Direction for stepping through bounded intra-view jump history.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryStepDirection {
    Back,
    Forward,
}

/// Appends a checkpoint to a bounded history stack, skipping consecutive duplicates.
pub fn push_bounded_checkpoint<T: PartialEq>(stack: &mut VecDeque<T>, item: T) {
    if stack.back() == Some(&item) {
        return;
    }
    if stack.len() >= MAX_INTRA_VIEW_HISTORY {
        stack.pop_front();
    }
    stack.push_back(item);
}

/// Pops the next checkpoint from `back` or `forward` and pushes `current` onto the opposite stack.
pub fn commit_history_step<T: PartialEq>(
    dir: HistoryStepDirection,
    back: &mut VecDeque<T>,
    forward: &mut VecDeque<T>,
    current: T,
) -> Option<T> {
    let target = match dir {
        HistoryStepDirection::Back => back.pop_back(),
        HistoryStepDirection::Forward => forward.pop_back(),
    }?;
    match dir {
        HistoryStepDirection::Back => push_bounded_checkpoint(forward, current),
        HistoryStepDirection::Forward => push_bounded_checkpoint(back, current),
    }
    Some(target)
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
        .occlude()
        .cursor_col_resize()
        .flex()
        .justify_center()
        .on_mouse_down(MouseButton::Left, move |ev, window, cx| {
            cx.stop_propagation();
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

/// Registers window-level capture listeners for a vertical split-pane resize drag.
pub fn pane_resize_capture_layer(
    active: bool,
    on_move: impl Fn(&MouseMoveEvent, &mut Window, &mut App) -> bool + 'static,
    on_up: impl Fn(&mut Window, &mut App) -> bool + 'static,
) -> AnyElement {
    canvas(
        |_, _, _| (),
        move |_, (), window, _| {
            if active {
                window.set_window_cursor_style(CursorStyle::ResizeLeftRight);
            }
            window.on_mouse_event(move |ev: &MouseMoveEvent, phase, window, cx| {
                if phase != DispatchPhase::Capture {
                    return;
                }
                if on_move(ev, window, cx) && ev.dragging() {
                    cx.stop_propagation();
                }
            });
            window.on_mouse_event(move |ev: &MouseUpEvent, phase, window, cx| {
                if phase != DispatchPhase::Capture || ev.button != MouseButton::Left {
                    return;
                }
                if on_up(window, cx) {
                    cx.stop_propagation();
                }
            });
        },
    )
    .absolute()
    .inset_0()
    .into_any_element()
}

fn compact_search_box(
    input: &Entity<InputState>,
    icon_size: f32,
    clear_slot: Option<AnyElement>,
    debug_prefix: Option<SharedString>,
    palette: ThemePalette,
) -> AnyElement {
    let row = h_flex()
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
        .when_some(debug_prefix, |el, prefix| {
            el.debug_selector(move || format!("{prefix}-search"))
        })
        .child(lucide_icon(
            IconName::Search,
            px(icon_size),
            palette.fg_subtle,
        ))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(Input::new(input).appearance(false).small()),
        )
        .when_some(clear_slot, |el, btn| el.child(btn));
    row.into_any_element()
}

/// Renders a compact OpenCode-style file-tree filter input with a leading search icon and inline clear button.
pub fn tree_filter_field(
    clear_id: impl Into<ElementId>,
    input: &Entity<InputState>,
    has_value: bool,
    palette: ThemePalette,
    on_clear: impl Fn(&mut Window, &mut App) + 'static,
) -> AnyElement {
    let clear_slot = has_value.then(|| {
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
            .child(lucide_icon(IconName::X, px(12.), palette.fg_subtle))
            .into_any_element()
    });
    compact_search_box(input, 13.0, clear_slot, None, palette)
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

#[derive(IntoElement)]
struct DropdownTrigger {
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
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = resolve_button_colors(ActionVariant::Secondary, self.spec.palette);
        let style = resolve_button_size(self.spec.size, true);
        let disabled = self.spec.disabled;
        let selected = self.selected;
        let debug_id = self.spec.id.clone();
        let focus_handle = window
            .use_keyed_state(
                SharedString::from(format!("dropdown-trigger-focus:{}", self.spec.id)),
                cx,
                |_, cx| cx.focus_handle(),
            )
            .read(cx)
            .clone();
        let is_focused = !disabled && focus_handle.is_focused(window);
        let chevron_size = px(match self.spec.size {
            ActionSize::Standard => 13.0,
            ActionSize::Row => 12.0,
        });
        let bg = if selected { colors.hover_bg } else { colors.bg };
        let border = if is_focused {
            self.spec.palette.accent
        } else if selected {
            colors.hover_border
        } else {
            colors.border
        };

        self.base
            .debug_selector(move || debug_id.to_string())
            .when(!disabled || focus_handle.is_focused(window), |el| {
                el.track_focus(&focus_handle.tab_index(0).tab_stop(!disabled))
            })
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

fn dropdown_button(spec: DropdownButtonSpec) -> DropdownTrigger {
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

    pub fn search_placeholder(mut self, placeholder: impl Into<SharedString>) -> Self {
        self.search_placeholder = Some(placeholder.into());
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SelectOptionKey {
    label: SharedString,
    detail: Option<SharedString>,
}

#[derive(Hash, PartialEq, Eq)]
struct OptionIdentityKey<'a> {
    label: &'a str,
    detail: Option<&'a str>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PopoverActiveItem {
    Option { row_ix: usize, key: SelectOptionKey },
    AddCustom,
}

impl PopoverActiveItem {
    fn option_row_ix(&self) -> Option<usize> {
        match *self {
            Self::Option { row_ix, .. } => Some(row_ix),
            Self::AddCustom => None,
        }
    }
}

struct SelectMenuRuntimeState {
    needs_focus: bool,
    active_item: Option<PopoverActiveItem>,
    pending_scroll_ix: Option<usize>,
    last_query: String,
    search: Option<Entity<InputState>>,
    focus_handle: FocusHandle,
    _open_sub: Subscription,
}

fn scroll_select_menu_row_into_view(scroll_handle: &ScrollHandle, row_ix: usize) {
    const ROW_HEIGHT: f32 = 32.0;
    const ROW_STRIDE: f32 = 34.0;
    const VIEWPORT_MAX_H: f32 = 300.0;
    let max_y = f32::from(scroll_handle.max_offset().y).max(0.0);
    if max_y <= 0.0 {
        return;
    }
    let bounds_h = f32::from(scroll_handle.bounds().size.height);
    let viewport_h = if bounds_h > 0.0 {
        bounds_h
    } else {
        VIEWPORT_MAX_H
    };
    let offset = scroll_handle.offset();
    let cur_top = (-f32::from(offset.y)).max(0.0);
    let row_top = row_ix as f32 * ROW_STRIDE;
    let row_bottom = row_top + ROW_HEIGHT;
    let next_top = if row_top < cur_top {
        Some(row_top)
    } else if row_bottom > cur_top + viewport_h {
        Some(row_bottom - viewport_h)
    } else {
        None
    };
    if let Some(top) = next_top {
        scroll_handle.set_offset(point(offset.x, px(-top.clamp(0.0, max_y))));
    }
}

fn dismiss_select_menu(
    popover: &Entity<PopoverState>,
    search: Option<&Entity<InputState>>,
    window: &mut Window,
    cx: &mut App,
) {
    if let Some(search) = search {
        search.update(cx, |state, cx| {
            if !state.value().is_empty() {
                state.set_value("", window, cx);
            }
        });
    }
    popover.update(cx, |state, cx| {
        state.dismiss(window, cx);
    });
}

pub(super) enum PopoverWidth {
    MinMax { min: f32, max: f32 },
    Fixed(f32),
}

pub(super) enum PopoverRowIdMode {
    ByIndex,
    ByLabel,
}

type PopoverSelectFn = Rc<dyn Fn(usize, &mut Window, &mut App)>;
type PopoverQueryFn = Rc<dyn Fn(String, &mut Window, &mut App)>;

pub(super) struct SearchablePopoverSpec {
    pub trigger: DropdownButtonSpec,
    pub state_prefix: SharedString,
    pub row_id_prefix: SharedString,
    pub options: Vec<SelectMenuOption>,
    pub anchor: Anchor,
    pub width: PopoverWidth,
    pub searchable: bool,
    pub search_placeholder: SharedString,
    pub empty_label: &'static str,
    pub initial_select_first_checked: bool,
    pub dismiss_on_select: bool,
    pub row_id_mode: PopoverRowIdMode,
    pub on_select: PopoverSelectFn,
    pub on_submit_query: Option<PopoverQueryFn>,
}

/// Renders an elevated, scrollable, optionally searchable menu popover shared by `select_menu` and project filters.
pub(super) fn searchable_popover(spec: SearchablePopoverSpec) -> AnyElement {
    if spec.trigger.disabled {
        return dropdown_button(spec.trigger).into_any_element();
    }
    let trigger_id = spec.trigger.id.clone();
    let palette = spec.trigger.palette;
    let options = Rc::new(spec.options);
    let searchable = spec.searchable;
    let search_placeholder = spec.search_placeholder;
    let empty_label = spec.empty_label;
    let state_prefix = spec.state_prefix;
    let row_id_prefix = spec.row_id_prefix;
    let initial_select_first_checked = spec.initial_select_first_checked;
    let dismiss_on_select = spec.dismiss_on_select;
    let row_id_mode = Rc::new(spec.row_id_mode);
    let on_select = spec.on_select;
    let on_submit_query = spec.on_submit_query;
    let popover_id = SharedString::from(format!("{row_id_prefix}-popover"));

    let mut popover = Popover::new(popover_id)
        .anchor(spec.anchor)
        .offset(px(6.))
        .p(px(5.))
        .rounded(px(Metrics::RADIUS_XL))
        .bg(palette.surface_elevated)
        .border_1()
        .border_color(palette.border_strong)
        .trigger(dropdown_button(spec.trigger));
    popover = match spec.width {
        PopoverWidth::MinMax { min, max } => popover.min_w(px(min)).max_w(px(max)),
        PopoverWidth::Fixed(w) => popover.w(px(w)),
    };

    popover
        .content(move |_state, window, cx| {
            let popover_entity = cx.entity();
            let search_state = searchable.then(|| {
                let placeholder = search_placeholder.clone();
                window.use_keyed_state(
                    SharedString::from(format!("{state_prefix}-search:{trigger_id}")),
                    cx,
                    |window, cx| InputState::new(window, cx).placeholder(placeholder),
                )
            });
            let scroll_state = window.use_keyed_state(
                SharedString::from(format!("{state_prefix}-scroll:{trigger_id}")),
                cx,
                |_, _| ScrollHandle::new(),
            );
            let runtime_state = window.use_keyed_state(
                SharedString::from(format!("{state_prefix}-runtime:{trigger_id}")),
                cx,
                {
                    let popover_obs = popover_entity.clone();
                    let scroll_obs = scroll_state.clone();
                    let initial_search = search_state.clone();
                    move |window, cx| {
                        let focus_handle = cx.focus_handle();
                        let sub = cx.observe_in(
                            &popover_obs,
                            window,
                            move |this: &mut SelectMenuRuntimeState, pop, window, cx| {
                                if !pop.read(cx).is_open() {
                                    this.needs_focus = true;
                                    this.active_item = None;
                                    this.pending_scroll_ix = None;
                                    this.last_query.clear();
                                    scroll_obs.read(cx).set_offset(point(px(0.), px(0.)));
                                    if let Some(search) = &this.search {
                                        search.update(cx, |state, cx| {
                                            if !state.value().is_empty() {
                                                state.set_value("", window, cx);
                                            }
                                        });
                                    }
                                }
                            },
                        );
                        SelectMenuRuntimeState {
                            needs_focus: true,
                            active_item: None,
                            pending_scroll_ix: None,
                            last_query: String::new(),
                            search: initial_search,
                            focus_handle,
                            _open_sub: sub,
                        }
                    }
                },
            );
            let focus_handle = runtime_state.read(cx).focus_handle.clone();
            if let Some(latest_search) = &search_state {
                let prev_search_id = runtime_state
                    .read(cx)
                    .search
                    .as_ref()
                    .map(Entity::entity_id);
                let latest_id = latest_search.entity_id();
                if prev_search_id != Some(latest_id) {
                    let should_focus = prev_search_id.is_none()
                        && !runtime_state.read(cx).needs_focus
                        && focus_handle.contains_focused(window, cx);
                    let latest_search_clone = latest_search.clone();
                    runtime_state.update(cx, |state, _| {
                        state.search = Some(latest_search_clone);
                    });
                    if should_focus {
                        let focus_target = latest_search.focus_handle(cx);
                        let popover_for_focus = popover_entity.clone();
                        let runtime_for_focus = runtime_state.clone();
                        window.defer(cx, move |window, cx| {
                            if popover_for_focus.read(cx).is_open()
                                && runtime_for_focus
                                    .read(cx)
                                    .search
                                    .as_ref()
                                    .map(Entity::entity_id)
                                    == Some(latest_id)
                            {
                                focus_target.focus(window, cx);
                            }
                        });
                    }
                }
            } else if let Some(prev_search) = runtime_state.read(cx).search.clone() {
                let should_focus = !runtime_state.read(cx).needs_focus
                    && (prev_search.focus_handle(cx).contains_focused(window, cx)
                        || focus_handle.contains_focused(window, cx));
                runtime_state.update(cx, |state, _| {
                    state.search = None;
                });
                let popover_for_focus = popover_entity.clone();
                let runtime_for_focus = runtime_state.clone();
                let focus_target = focus_handle.clone();
                window.defer(cx, move |window, cx| {
                    prev_search.update(cx, |state, cx| {
                        if !state.value().is_empty() {
                            state.set_value("", window, cx);
                        }
                    });
                    if should_focus
                        && popover_for_focus.read(cx).is_open()
                        && runtime_for_focus.read(cx).search.is_none()
                    {
                        focus_target.focus(window, cx);
                    }
                });
            }
            let scroll_handle = scroll_state.read(cx).clone();
            let raw_trimmed = search_state
                .as_ref()
                .map(|s| s.read(cx).value().trim().to_string())
                .unwrap_or_default();
            let query = raw_trimmed.to_lowercase();
            let show_add = on_submit_query.is_some()
                && !raw_trimmed.is_empty()
                && !options.iter().any(|opt| opt.label.as_ref() == raw_trimmed);

            let filtered_indices: Rc<Vec<usize>> = Rc::new(
                options
                    .iter()
                    .enumerate()
                    .filter(|(_, opt)| {
                        if query.is_empty() {
                            return true;
                        }
                        opt.label.to_lowercase().contains(&query)
                            || opt
                                .detail
                                .as_ref()
                                .is_some_and(|d| d.to_lowercase().contains(&query))
                    })
                    .map(|(orig_idx, _)| orig_idx)
                    .collect(),
            );
            let option_item_at = |row_pos: usize| {
                filtered_indices
                    .get(row_pos)
                    .and_then(|&orig_idx| options.get(orig_idx))
                    .map(|opt| PopoverActiveItem::Option {
                        row_ix: row_pos,
                        key: SelectOptionKey {
                            label: opt.label.clone(),
                            detail: opt.detail.clone(),
                        },
                    })
            };
            let first_selected_ix = initial_select_first_checked
                .then(|| {
                    filtered_indices
                        .iter()
                        .position(|&orig_idx| options[orig_idx].selected)
                })
                .flatten();
            let mut active_item = runtime_state.read(cx).active_item.clone();
            let needs_focus = runtime_state.read(cx).needs_focus;
            let query_changed = runtime_state.read(cx).last_query != query;

            if needs_focus {
                let initial_item = first_selected_ix
                    .or_else(|| (!filtered_indices.is_empty()).then_some(0))
                    .and_then(option_item_at);
                let initial_scroll = initial_item
                    .as_ref()
                    .and_then(PopoverActiveItem::option_row_ix);
                runtime_state.update(cx, |state, _| {
                    state.needs_focus = false;
                    state.active_item = initial_item.clone();
                    state.pending_scroll_ix = initial_scroll;
                    state.last_query = query.clone();
                });
                active_item = initial_item;
                let focus_target = search_state
                    .as_ref()
                    .map(|s| s.focus_handle(cx))
                    .unwrap_or_else(|| focus_handle.clone());
                let popover_for_focus = popover_entity.clone();
                window.defer(cx, move |window, cx| {
                    if popover_for_focus.read(cx).is_open() {
                        focus_target.focus(window, cx);
                    }
                });
            } else if query_changed {
                let next_item = (!filtered_indices.is_empty())
                    .then_some(0)
                    .and_then(option_item_at);
                runtime_state.update(cx, |state, _| {
                    state.active_item = next_item.clone();
                    state.pending_scroll_ix = None;
                    state.last_query = query.clone();
                });
                active_item = next_item;
                scroll_handle.set_offset(point(px(0.), px(0.)));
            } else {
                let resolved_item = match &active_item {
                    Some(PopoverActiveItem::AddCustom) if show_add => {
                        Some(PopoverActiveItem::AddCustom)
                    }
                    Some(PopoverActiveItem::AddCustom) => filtered_indices
                        .iter()
                        .position(|&orig_idx| options[orig_idx].label.as_ref() == raw_trimmed)
                        .and_then(option_item_at),
                    Some(PopoverActiveItem::Option { row_ix, key }) => {
                        let matched_by_key = filtered_indices.iter().position(|&orig_idx| {
                            let opt = &options[orig_idx];
                            opt.label == key.label && opt.detail == key.detail
                        });
                        matched_by_key
                            .or_else(|| {
                                filtered_indices
                                    .len()
                                    .checked_sub(1)
                                    .map(|last| (*row_ix).min(last))
                            })
                            .and_then(option_item_at)
                    }
                    _ => (!filtered_indices.is_empty())
                        .then_some(0)
                        .and_then(option_item_at),
                };
                if resolved_item != active_item {
                    let prev_ix = active_item
                        .as_ref()
                        .and_then(PopoverActiveItem::option_row_ix);
                    let next_ix = resolved_item
                        .as_ref()
                        .and_then(PopoverActiveItem::option_row_ix);
                    let reveal_ix = (next_ix != prev_ix).then_some(next_ix).flatten();
                    runtime_state.update(cx, |state, _| {
                        state.active_item = resolved_item.clone();
                        state.pending_scroll_ix = reveal_ix;
                    });
                    active_item = resolved_item;
                }
            }
            let active_ix = active_item
                .as_ref()
                .and_then(PopoverActiveItem::option_row_ix);
            let is_add_active = matches!(active_item, Some(PopoverActiveItem::AddCustom))
                || (filtered_indices.is_empty() && show_add);
            let pending_scroll_ix = runtime_state.read(cx).pending_scroll_ix;
            let needs_scroll = filtered_indices.len() > DEFAULT_SELECT_SEARCH_THRESHOLD;

            let mut occurrences: HashMap<OptionIdentityKey<'_>, usize> =
                HashMap::with_capacity(options.len());
            let option_occurrences: Vec<usize> = options
                .iter()
                .map(|opt| {
                    let slot = occurrences
                        .entry(OptionIdentityKey {
                            label: opt.label.as_ref(),
                            detail: opt.detail.as_deref(),
                        })
                        .or_insert(0);
                    let occ = *slot;
                    *slot += 1;
                    occ
                })
                .collect();

            let mut list_rows = v_flex()
                .w_full()
                .min_w_0()
                .gap(px(2.))
                .when(needs_scroll, |el| el.pr(px(10.)));
            if filtered_indices.is_empty() {
                list_rows = list_rows.child(
                    div()
                        .h(px(32.))
                        .px(px(10.))
                        .flex()
                        .items_center()
                        .text_size(px(Metrics::TYPE_DESC))
                        .text_color(palette.fg_subtle)
                        .child(empty_label),
                );
            } else {
                for (row_pos, &orig_idx) in filtered_indices.iter().enumerate() {
                    let opt = &options[orig_idx];
                    let selected = opt.selected;
                    let is_active = active_ix == Some(row_pos);
                    let detail_str = opt.detail.as_deref().unwrap_or("");
                    let occurrence = option_occurrences[orig_idx];
                    let row_elem_id = SharedString::from(format!(
                        "{row_id_prefix}-key-{}:{}-{}:{}-{occurrence}",
                        opt.label.len(),
                        opt.label,
                        detail_str.len(),
                        detail_str
                    ));
                    let row_debug_id = match *row_id_mode {
                        PopoverRowIdMode::ByIndex => {
                            SharedString::from(format!("{row_id_prefix}-opt-{orig_idx}"))
                        }
                        PopoverRowIdMode::ByLabel => {
                            SharedString::from(format!("{row_id_prefix}-opt-{}", opt.label))
                        }
                    };
                    let row_popover = popover_entity.clone();
                    let row_search = search_state.clone();
                    let row_on_select = Rc::clone(&on_select);
                    list_rows = list_rows.child(
                        div()
                            .id(row_elem_id)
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
                            .when(is_active, |el| el.bg(palette.surface_3))
                            .when(!is_active && selected, |el| el.bg(palette.hover))
                            .hover(move |s| s.bg(palette.surface_3))
                            .on_click(move |_, window, cx| {
                                if dismiss_on_select {
                                    dismiss_select_menu(
                                        &row_popover,
                                        row_search.as_ref(),
                                        window,
                                        cx,
                                    );
                                }
                                row_on_select(orig_idx, window, cx);
                                if !dismiss_on_select && let Some(search) = &row_search {
                                    search.focus_handle(cx).focus(window, cx);
                                }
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

            let list_id_prefix = row_id_prefix.clone();
            let search_debug_prefix = row_id_prefix.clone();
            let footer_debug_prefix = row_id_prefix.clone();
            let key_options = Rc::clone(&options);
            let key_filtered = Rc::clone(&filtered_indices);
            let key_runtime = runtime_state.clone();
            let key_scroll = scroll_handle.clone();
            let key_search = search_state.clone();
            let key_popover = popover_entity;
            let key_on_select = Rc::clone(&on_select);
            let key_on_submit = on_submit_query.clone();
            let key_raw_trimmed = raw_trimmed.clone();
            let footer_search = search_state.clone();
            let footer_on_submit = on_submit_query.clone();
            v_flex()
                .w_full()
                .min_w_0()
                .track_focus(&focus_handle)
                .capture_key_down(move |ev: &KeyDownEvent, window, cx| {
                    let mods = ev.keystroke.modifiers;
                    if mods.control || mods.alt || mods.platform || mods.function || mods.shift {
                        return;
                    }
                    match ev.keystroke.key.as_str() {
                        "down" => {
                            if !key_filtered.is_empty() {
                                let len = key_filtered.len();
                                let cur = key_runtime.read(cx).active_item.clone();
                                let next_item = match cur {
                                    Some(PopoverActiveItem::Option { row_ix, .. })
                                        if row_ix + 1 < len =>
                                    {
                                        let next_ix = row_ix + 1;
                                        let opt = &key_options[key_filtered[next_ix]];
                                        PopoverActiveItem::Option {
                                            row_ix: next_ix,
                                            key: SelectOptionKey {
                                                label: opt.label.clone(),
                                                detail: opt.detail.clone(),
                                            },
                                        }
                                    }
                                    Some(PopoverActiveItem::Option { .. }) if show_add => {
                                        PopoverActiveItem::AddCustom
                                    }
                                    _ => {
                                        let opt = &key_options[key_filtered[0]];
                                        PopoverActiveItem::Option {
                                            row_ix: 0,
                                            key: SelectOptionKey {
                                                label: opt.label.clone(),
                                                detail: opt.detail.clone(),
                                            },
                                        }
                                    }
                                };
                                let scroll_ix = next_item.option_row_ix();
                                key_runtime.update(cx, |state, _| {
                                    state.active_item = Some(next_item);
                                    state.pending_scroll_ix = None;
                                });
                                if let Some(ix) = scroll_ix {
                                    scroll_select_menu_row_into_view(&key_scroll, ix);
                                }
                                window.refresh();
                            }
                            cx.stop_propagation();
                        }
                        "up" => {
                            if !key_filtered.is_empty() {
                                let len = key_filtered.len();
                                let cur = key_runtime.read(cx).active_item.clone();
                                let next_item = match cur {
                                    Some(PopoverActiveItem::Option { row_ix: 0, .. })
                                        if show_add =>
                                    {
                                        PopoverActiveItem::AddCustom
                                    }
                                    Some(PopoverActiveItem::Option { row_ix: 0, .. })
                                    | Some(PopoverActiveItem::AddCustom) => {
                                        let next_ix = len - 1;
                                        let opt = &key_options[key_filtered[next_ix]];
                                        PopoverActiveItem::Option {
                                            row_ix: next_ix,
                                            key: SelectOptionKey {
                                                label: opt.label.clone(),
                                                detail: opt.detail.clone(),
                                            },
                                        }
                                    }
                                    Some(PopoverActiveItem::Option { row_ix, .. }) => {
                                        let next_ix = row_ix - 1;
                                        let opt = &key_options[key_filtered[next_ix]];
                                        PopoverActiveItem::Option {
                                            row_ix: next_ix,
                                            key: SelectOptionKey {
                                                label: opt.label.clone(),
                                                detail: opt.detail.clone(),
                                            },
                                        }
                                    }
                                    None if show_add => PopoverActiveItem::AddCustom,
                                    None => {
                                        let next_ix = len - 1;
                                        let opt = &key_options[key_filtered[next_ix]];
                                        PopoverActiveItem::Option {
                                            row_ix: next_ix,
                                            key: SelectOptionKey {
                                                label: opt.label.clone(),
                                                detail: opt.detail.clone(),
                                            },
                                        }
                                    }
                                };
                                let scroll_ix = next_item.option_row_ix();
                                key_runtime.update(cx, |state, _| {
                                    state.active_item = Some(next_item);
                                    state.pending_scroll_ix = None;
                                });
                                if let Some(ix) = scroll_ix {
                                    scroll_select_menu_row_into_view(&key_scroll, ix);
                                }
                                window.refresh();
                            }
                            cx.stop_propagation();
                        }
                        "enter" => {
                            let cur = key_runtime.read(cx).active_item.clone();
                            let submit_custom = matches!(cur, Some(PopoverActiveItem::AddCustom))
                                || (cur.is_none() && show_add);
                            if submit_custom && let Some(on_submit) = &key_on_submit {
                                if let Some(search) = &key_search {
                                    search.update(cx, |state, cx| {
                                        state.set_value("", window, cx);
                                    });
                                    search.focus_handle(cx).focus(window, cx);
                                }
                                on_submit(key_raw_trimmed.clone(), window, cx);
                            } else if let Some(PopoverActiveItem::Option { row_ix, .. }) = cur
                                && let Some(&orig_idx) = key_filtered.get(row_ix)
                            {
                                if dismiss_on_select {
                                    dismiss_select_menu(
                                        &key_popover,
                                        key_search.as_ref(),
                                        window,
                                        cx,
                                    );
                                }
                                key_on_select(orig_idx, window, cx);
                                if !dismiss_on_select && let Some(search) = &key_search {
                                    search.focus_handle(cx).focus(window, cx);
                                }
                            }
                            cx.stop_propagation();
                        }
                        "escape" => {
                            dismiss_select_menu(&key_popover, key_search.as_ref(), window, cx);
                            cx.stop_propagation();
                        }
                        _ => {}
                    }
                })
                .when_some(search_state, |el, search| {
                    el.child(
                        div()
                            .w_full()
                            .min_w_0()
                            .mb(px(4.))
                            .pb(px(5.))
                            .border_b_1()
                            .border_color(palette.border_subtle)
                            .child(compact_search_box(
                                &search,
                                12.0,
                                None,
                                Some(search_debug_prefix),
                                palette,
                            )),
                    )
                })
                .child(
                    div()
                        .relative()
                        .w_full()
                        .min_w_0()
                        .child(
                            div()
                                .when_some(pending_scroll_ix, |el, ix| {
                                    let scroll_for_prepaint = scroll_handle.clone();
                                    let runtime_for_prepaint = runtime_state.clone();
                                    el.on_children_prepainted(move |_, window, cx| {
                                        if scroll_for_prepaint.bounds().size.height <= px(0.) {
                                            return;
                                        }
                                        let before = scroll_for_prepaint.offset().y;
                                        scroll_select_menu_row_into_view(&scroll_for_prepaint, ix);
                                        runtime_for_prepaint.update(cx, |state, _| {
                                            state.pending_scroll_ix = None;
                                        });
                                        if scroll_for_prepaint.offset().y != before {
                                            window.request_animation_frame();
                                        }
                                    })
                                })
                                .id(SharedString::from(format!("{list_id_prefix}-list")))
                                .debug_selector(move || format!("{list_id_prefix}-list"))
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
                            el.child(
                                Scrollbar::vertical(&scroll_handle).mode(ScrollbarMode::Always),
                            )
                        }),
                )
                .when(show_add, |el| {
                    let footer_id = SharedString::from(format!("{footer_debug_prefix}-add-custom"));
                    let footer_dbg = footer_id.clone();
                    let query_for_click = raw_trimmed.clone();
                    let label = format!("Add \"{raw_trimmed}\"");
                    el.child(
                        div()
                            .id(footer_id)
                            .debug_selector(move || footer_dbg.to_string())
                            .w_full()
                            .mt(px(4.))
                            .px(px(8.))
                            .py(px(6.))
                            .border_t_1()
                            .border_color(palette.border_subtle)
                            .rounded(px(Metrics::RADIUS_SM))
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .cursor_pointer()
                            .text_size(px(Metrics::TYPE_DESC))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette.accent)
                            .when(is_add_active, |el| el.bg(palette.surface_3))
                            .hover(move |s| s.bg(palette.surface_3))
                            .on_click(move |_, window, cx| {
                                if let Some(search) = &footer_search {
                                    search.update(cx, |state, cx| {
                                        state.set_value("", window, cx);
                                    });
                                    search.focus_handle(cx).focus(window, cx);
                                }
                                if let Some(on_submit) = &footer_on_submit {
                                    on_submit(query_for_click.clone(), window, cx);
                                }
                            })
                            .child(lucide_icon(IconName::Plus, px(ICON_MICRO), palette.accent))
                            .child(div().min_w_0().truncate().child(label)),
                    )
                })
                .with_animation(
                    SharedString::from(format!("anim-{state_prefix}-{trigger_id}")),
                    Animation::new(Duration::from_millis(120)).with_easing(ease_out_quint()),
                    |el, delta| el.opacity(delta),
                )
        })
        .into_any_element()
}

/// Renders an elevated, scrollable, optionally searchable select menu popover matching Hex.
pub fn select_menu(
    spec: SelectMenuSpec,
    on_select: impl Fn(usize, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let row_id_prefix = spec.trigger.id.clone();
    let searchable = spec.options.len() > spec.searchable_threshold;
    let search_placeholder = spec
        .search_placeholder
        .unwrap_or_else(|| "Filter options...".into());
    searchable_popover(SearchablePopoverSpec {
        trigger: spec.trigger,
        state_prefix: "select-menu".into(),
        row_id_prefix,
        options: spec.options,
        anchor: spec.anchor,
        width: PopoverWidth::MinMax {
            min: spec.min_width,
            max: spec.max_width,
        },
        searchable,
        search_placeholder,
        empty_label: "No matching options",
        initial_select_first_checked: true,
        dismiss_on_select: true,
        row_id_mode: PopoverRowIdMode::ByIndex,
        on_select: Rc::new(on_select),
        on_submit_query: None,
    })
}

/// Renders a standardized `28px` live-status pill for pane headers (`Dashboard`, `Jobs`).
pub fn status_pill(
    dot_color: Hsla,
    label: impl Into<SharedString>,
    palette: ThemePalette,
) -> AnyElement {
    h_flex()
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
        )
        .into_any_element()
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

struct CopyButtonState {
    copied_value: Option<SharedString>,
    reset_task: Option<Task<()>>,
}

impl RenderOnce for CopyButton {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state = window.use_keyed_state(
            SharedString::from(format!("copy-btn-state:{}", self.id)),
            cx,
            |_, _| CopyButtonState {
                copied_value: None,
                reset_task: None,
            },
        );
        let is_copied = state.read(cx).copied_value.as_ref() == Some(&self.value);
        let value = self.value;
        let id_dbg = self.id.clone();
        div()
            .flex_shrink_0()
            .debug_selector(move || {
                if is_copied {
                    format!("{id_dbg}-state-copied")
                } else {
                    format!("{id_dbg}-state-copy")
                }
            })
            .child(action_button(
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
                    let next_value = value.clone();
                    state.update(cx, |s, cx| {
                        s.copied_value = Some(next_value);
                        s.reset_task = Some(cx.spawn(async move |weak, cx| {
                            cx.background_executor().timer(Duration::from_secs(2)).await;
                            let _ = weak.update(cx, |s, cx| {
                                s.copied_value = None;
                                s.reset_task = None;
                                cx.notify();
                            });
                        }));
                        cx.notify();
                    });
                },
            ))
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
    pub indicator_color: Option<gpui::Hsla>,
}

impl SegmentOption {
    pub fn new(label: impl Into<SharedString>) -> Self {
        Self {
            label: label.into(),
            count: None,
            indicator_color: None,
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

    /// Displays a `6px` status dot before the segment label when `active` is true.
    pub fn with_indicator_if(mut self, active: bool, color: gpui::Hsla) -> Self {
        self.indicator_color = active.then_some(color);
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
        let indicator_color = opt.indicator_color;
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
                .gap(px(5.))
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
                .when_some(indicator_color, |el, color| {
                    el.child(
                        div()
                            .w(px(6.))
                            .h(px(6.))
                            .rounded_full()
                            .bg(color)
                            .flex_shrink_0(),
                    )
                })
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

/// Configuration for a horizontally scrollable diagram frame with Shift+wheel support.
pub(crate) struct DiagramViewportSpec {
    pub frame_id: SharedString,
    pub viewport_id: SharedString,
    pub hbar_id: SharedString,
    pub scroll_handle: ScrollHandle,
    pub palette: ThemePalette,
    pub outer_margin_y: f32,
    pub inner_pad: f32,
    pub wrap_flex_shrink_0: bool,
    pub viewport_debug_selector: Option<String>,
    pub content_debug_selector: Option<String>,
}

/// Renders a bordered, horizontally scrollable diagram viewport with Shift+wheel and persistent scrollbar.
pub(crate) fn scrollable_diagram_viewport(
    spec: DiagramViewportSpec,
    content: AnyElement,
) -> AnyElement {
    let shift_handle = spec.scroll_handle.clone();
    let inner_content = if spec.wrap_flex_shrink_0 {
        div()
            .flex_shrink_0()
            .when_some(spec.content_debug_selector, |el, sel| {
                el.debug_selector(move || sel)
            })
            .child(content)
            .into_any_element()
    } else {
        content
    };
    div()
        .id(spec.frame_id)
        .relative()
        .when(spec.outer_margin_y > 0.0, |el| {
            el.my(px(spec.outer_margin_y))
        })
        .w_full()
        .min_w_0()
        .rounded(px(Metrics::RADIUS_LG))
        .bg(spec.palette.bg)
        .border_1()
        .border_color(spec.palette.border)
        .overflow_hidden()
        .child(
            h_flex()
                .id(spec.viewport_id)
                .when_some(spec.viewport_debug_selector, |el, sel| {
                    el.debug_selector(move || sel)
                })
                .w_full()
                .min_w_0()
                .overflow_x_scroll()
                .restrict_scroll_to_axis()
                .track_scroll(&spec.scroll_handle)
                .on_scroll(move |event: &ScrollEvent, window, cx| {
                    if !event.modifiers.shift {
                        return;
                    }
                    let max_x = shift_handle.max_offset().x;
                    if max_x <= px(0.) {
                        return;
                    }
                    let pixel_delta = event.delta.pixel_delta(px(20.));
                    if pixel_delta.x != px(0.) || pixel_delta.y == px(0.) {
                        return;
                    }
                    let offset = shift_handle.offset();
                    let next_x = (offset.x + pixel_delta.y).clamp(-max_x, px(0.));
                    if next_x != offset.x {
                        shift_handle.set_offset(point(next_x, offset.y));
                        window.refresh();
                    }
                    cx.stop_propagation();
                })
                .when(spec.inner_pad > 0.0, |el| el.p(px(spec.inner_pad)))
                .pb(px(18.))
                .child(inner_content),
        )
        .child(
            Scrollbar::horizontal(&spec.scroll_handle)
                .id(spec.hbar_id)
                .mode(ScrollbarMode::Always),
        )
        .into_any_element()
}

/// Reserve space along viewport edges so always-visible overlay scrollbars do not cover text.
pub(crate) const SCROLLBAR_CLEARANCE: Pixels = Scrollbar::width();

enum ScrollViewportContent {
    Single(AnyElement),
    Children(Vec<AnyElement>),
}

/// Bordered or full-bleed vertical scroll viewport with an always-visible overlay scrollbar.
#[derive(IntoElement)]
pub(crate) struct VerticalScrollViewport {
    id: SharedString,
    scroll_handle: Option<ScrollHandle>,
    max_height: Option<Pixels>,
    flex_col: bool,
    content_gap: Option<Pixels>,
    outer_style: StyleRefinement,
    content_style: StyleRefinement,
    content: ScrollViewportContent,
}

impl VerticalScrollViewport {
    pub(crate) fn new(id: impl Into<SharedString>, content: impl IntoElement) -> Self {
        Self {
            id: id.into(),
            scroll_handle: None,
            max_height: None,
            flex_col: false,
            content_gap: None,
            outer_style: StyleRefinement::default(),
            content_style: StyleRefinement::default(),
            content: ScrollViewportContent::Single(content.into_any_element()),
        }
    }

    pub(crate) fn with_children(
        id: impl Into<SharedString>,
        children: impl IntoIterator<Item = AnyElement>,
    ) -> Self {
        Self {
            id: id.into(),
            scroll_handle: None,
            max_height: None,
            flex_col: true,
            content_gap: None,
            outer_style: StyleRefinement::default(),
            content_style: StyleRefinement::default(),
            content: ScrollViewportContent::Children(children.into_iter().collect()),
        }
    }

    pub(crate) fn track_scroll(mut self, handle: ScrollHandle) -> Self {
        self.scroll_handle = Some(handle);
        self
    }

    pub(crate) fn max_h_viewport(mut self, max_height: Pixels) -> Self {
        self.max_height = Some(max_height);
        self
    }

    pub(crate) fn content_gap(mut self, value: Pixels) -> Self {
        self.content_gap = Some(value);
        self
    }

    pub(crate) fn content_p(mut self, value: Pixels) -> Self {
        self.content_style.padding.top = Some(value.into());
        self.content_style.padding.right = Some(value.max(SCROLLBAR_CLEARANCE).into());
        self.content_style.padding.bottom = Some(value.into());
        self.content_style.padding.left = Some(value.into());
        self
    }

    pub(crate) fn content_pr(mut self, value: Pixels) -> Self {
        self.content_style.padding.right = Some(value.into());
        self
    }
}

impl Styled for VerticalScrollViewport {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.outer_style
    }
}

impl RenderOnce for VerticalScrollViewport {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let handle = match self.scroll_handle {
            Some(handle) => handle,
            None => {
                let state = window.use_keyed_state(
                    ElementId::NamedInteger(self.id.clone(), 1),
                    cx,
                    |_, _| ScrollHandle::new(),
                );
                state.read(cx).clone()
            }
        };
        let vbar_id = ElementId::NamedInteger(self.id.clone(), 2);
        let mut inner = div()
            .id(self.id)
            .when(self.flex_col, |el| el.flex().flex_col())
            .when_some(self.content_gap, |el, gap| el.gap(gap))
            .w_full()
            .min_w_0()
            .overflow_x_hidden()
            .overflow_y_scroll()
            .restrict_scroll_to_axis()
            .track_scroll(&handle);
        inner = match self.content {
            ScrollViewportContent::Single(child) => inner.child(child),
            ScrollViewportContent::Children(children) => inner.children(children),
        };
        if let Some(max_h) = self.max_height {
            inner = inner.max_h(max_h);
        } else {
            inner = inner.flex_1().min_h_0();
        }
        inner.style().refine(&self.content_style);

        let mut outer = if self.max_height.is_some() {
            div().relative().w_full().min_w_0().overflow_hidden()
        } else {
            v_flex().relative().min_w_0().min_h_0().overflow_hidden()
        };
        outer.style().refine(&self.outer_style);
        outer.child(inner).child(
            Scrollbar::vertical(&handle)
                .id(vbar_id)
                .mode(ScrollbarMode::Always),
        )
    }
}

/// Horizontal scroll viewport with axis restriction, bottom clearance, and always-visible scrollbar.
#[derive(IntoElement)]
pub(crate) struct HorizontalScrollViewport {
    id: SharedString,
    outer_style: StyleRefinement,
    content_style: StyleRefinement,
    content: AnyElement,
}

impl HorizontalScrollViewport {
    pub(crate) fn new(id: impl Into<SharedString>, content: impl IntoElement) -> Self {
        Self {
            id: id.into(),
            outer_style: StyleRefinement::default(),
            content_style: StyleRefinement::default(),
            content: content.into_any_element(),
        }
    }

    pub(crate) fn content_p(mut self, value: Pixels) -> Self {
        self.content_style.padding.top = Some(value.into());
        self.content_style.padding.right = Some(value.into());
        self.content_style.padding.bottom = Some(value.max(SCROLLBAR_CLEARANCE).into());
        self.content_style.padding.left = Some(value.into());
        self
    }
}

impl Styled for HorizontalScrollViewport {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.outer_style
    }
}

impl RenderOnce for HorizontalScrollViewport {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state = window.use_keyed_state(
            ElementId::NamedInteger(self.id.clone(), 3),
            cx,
            |_, _| ScrollHandle::new(),
        );
        let handle = state.read(cx).clone();
        let hbar_id = ElementId::NamedInteger(self.id.clone(), 4);
        let mut content_box = div()
            .flex_shrink_0()
            .w_auto()
            .min_w_full()
            .whitespace_nowrap()
            .pb(SCROLLBAR_CLEARANCE)
            .child(self.content);
        content_box.style().refine(&self.content_style);

        let inner = h_flex()
            .id(self.id)
            .w_full()
            .min_w_0()
            .overflow_x_scroll()
            .overflow_y_hidden()
            .restrict_scroll_to_axis()
            .track_scroll(&handle)
            .child(content_box);

        let mut outer = div().relative().w_full().min_w_0().overflow_hidden();
        outer.style().refine(&self.outer_style);
        outer.child(inner).child(
            Scrollbar::horizontal(&handle)
                .id(hbar_id)
                .mode(ScrollbarMode::Always),
        )
    }
}

pub(crate) fn open_safe_markdown_link(
    url: &SharedString,
    _event: &ClickEvent,
    window: &mut Window,
    cx: &mut App,
) {
    if let Some(safe) = valid_http_url(url.as_ref()) {
        cx.open_url(&safe);
    } else {
        push_toast(
            window,
            NotificationType::Warning,
            "Blocked unsafe external URL",
            cx,
        );
    }
}

/// Builds a selectable Markdown `TextView` with safe link validation, Mermaid support, and inline code pills.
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
        .on_link_click(open_safe_markdown_link)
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

    #[gpui::test]
    async fn vertical_resize_handle_stops_click_propagation_to_underlying_button(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::{AppContext as _, Context, Modifiers, Render, VisualTestContext, point};
        use gpui_component::{Root, ThemeMode};
        use std::cell::Cell;

        struct OverlapHarness {
            starts: Rc<Cell<usize>>,
            under_clicks: Rc<Cell<usize>>,
        }
        impl Render for OverlapHarness {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> impl IntoElement {
                let palette = ThemePalette::for_mode(ThemeMode::Dark);
                let starts = Rc::clone(&self.starts);
                let under = Rc::clone(&self.under_clicks);
                h_flex()
                    .relative()
                    .size_full()
                    .child(
                        div().w(px(200.)).h_full().flex_shrink_0().child(
                            div()
                                .id("underlying-row-btn")
                                .w_full()
                                .h(px(120.))
                                .on_click(move |_, _, _| under.set(under.get() + 1)),
                        ),
                    )
                    .child(div().flex_1().h_full().occlude())
                    .child(vertical_resize_handle(
                        "test-resize-stop-prop",
                        ResizeHandleAnchor::Left(200.0),
                        false,
                        palette,
                        move |_, _, _| starts.set(starts.get() + 1),
                        move |_, _| {},
                    ))
            }
        }

        cx.update(gpui_component::init);
        let starts = Rc::new(Cell::new(0usize));
        let under_clicks = Rc::new(Cell::new(0usize));
        let starts_ref = Rc::clone(&starts);
        let under_ref = Rc::clone(&under_clicks);
        let window_handle = cx.add_window(|window, cx| {
            let view = cx.new(|_| OverlapHarness {
                starts: starts_ref,
                under_clicks: under_ref,
            });
            Root::new(view, window, cx)
        });
        let mut visual_cx = VisualTestContext::from_window(window_handle.into(), cx);
        visual_cx.update(|window, cx| window.draw(cx).clear(cx));

        visual_cx.simulate_click(point(px(198.), px(60.)), Modifiers::none());
        assert_eq!(starts.get(), 1);
        assert_eq!(
            under_clicks.get(),
            0,
            "resize handle must prevent underlying button click"
        );
    }

    #[gpui::test]
    async fn select_menu_supports_keyboard_selection_autofocus_and_disabled_trigger(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::{AppContext as _, Context, Modifiers, Render, VisualTestContext};
        use gpui_component::{Root, ThemeMode};
        use std::cell::Cell;

        struct MenuHarness {
            selected_idx: Rc<Cell<Option<usize>>>,
            disabled_clicks: Rc<Cell<usize>>,
        }
        impl Render for MenuHarness {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> impl IntoElement {
                let palette = ThemePalette::for_mode(ThemeMode::Dark);
                let selected_idx = Rc::clone(&self.selected_idx);
                let disabled_clicks = Rc::clone(&self.disabled_clicks);
                let options: Vec<SelectMenuOption> = (0..10)
                    .map(|i| SelectMenuOption::new(format!("Option {i}"), i == 0))
                    .collect();
                h_flex()
                    .gap(px(16.))
                    .p(px(20.))
                    .child(select_menu(
                        SelectMenuSpec::new(
                            DropdownButtonSpec {
                                id: "kb-menu".into(),
                                label: "Choose".into(),
                                icon: None,
                                size: ActionSize::Standard,
                                disabled: false,
                                tooltip: None,
                                palette,
                            },
                            options,
                        ),
                        move |idx, _, _| selected_idx.set(Some(idx)),
                    ))
                    .child(select_menu(
                        SelectMenuSpec::new(
                            DropdownButtonSpec {
                                id: "disabled-menu".into(),
                                label: "Disabled".into(),
                                icon: None,
                                size: ActionSize::Standard,
                                disabled: true,
                                tooltip: None,
                                palette,
                            },
                            vec![SelectMenuOption::new("Only", true)],
                        ),
                        move |_, _, _| disabled_clicks.set(disabled_clicks.get() + 1),
                    ))
            }
        }

        cx.update(gpui_component::init);
        let selected_idx = Rc::new(Cell::new(None));
        let disabled_clicks = Rc::new(Cell::new(0usize));
        let sel_ref = Rc::clone(&selected_idx);
        let dis_ref = Rc::clone(&disabled_clicks);
        let window_handle = cx.add_window(|window, cx| {
            let view = cx.new(|_| MenuHarness {
                selected_idx: sel_ref,
                disabled_clicks: dis_ref,
            });
            Root::new(view, window, cx)
        });
        let mut visual_cx = VisualTestContext::from_window(window_handle.into(), cx);
        visual_cx.update(|window, cx| window.draw(cx).clear(cx));

        let disabled_bounds = visual_cx
            .debug_bounds("disabled-menu")
            .expect("disabled trigger bounds");
        visual_cx.simulate_click(disabled_bounds.center(), Modifiers::none());
        visual_cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(
            visual_cx.debug_bounds("disabled-menu-list").is_none(),
            "disabled select_menu must not open popover"
        );

        let trigger_bounds = visual_cx
            .debug_bounds("kb-menu")
            .expect("menu trigger bounds");
        visual_cx.simulate_click(trigger_bounds.center(), Modifiers::none());
        visual_cx.run_until_parked();
        visual_cx.update(|window, cx| window.draw(cx).clear(cx));
        visual_cx.run_until_parked();
        visual_cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(
            visual_cx.debug_bounds("kb-menu-search").is_some(),
            "searchable select_menu must render search field"
        );

        visual_cx.simulate_keystrokes("down enter");
        visual_cx.run_until_parked();
        assert_eq!(
            selected_idx.get(),
            Some(1),
            "ArrowDown then Enter must select Option 1"
        );
        assert_eq!(disabled_clicks.get(), 0);
    }

    #[gpui::test]
    async fn select_menu_handles_empty_filter_dynamic_growth_and_scroll_reset(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::{AppContext as _, Context, Modifiers, Render, VisualTestContext};
        use gpui_component::Root;

        struct DynamicMenuHarness {
            count: usize,
            selected: Option<usize>,
        }

        impl Render for DynamicMenuHarness {
            fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let palette = ThemePalette::for_mode(gpui_component::ThemeMode::Dark);
                let entity = cx.entity();
                let options = (0..self.count)
                    .map(|ix| {
                        SelectMenuOption::new(format!("Option {ix}"), self.selected == Some(ix))
                    })
                    .collect();
                let menu = select_menu(
                    SelectMenuSpec::new(
                        DropdownButtonSpec {
                            id: "dyn-menu".into(),
                            label: "Choose".into(),
                            icon: None,
                            size: ActionSize::Standard,
                            disabled: false,
                            tooltip: None,
                            palette,
                        },
                        options,
                    ),
                    move |ix, _, cx| {
                        entity.update(cx, |this, cx| {
                            this.selected = Some(ix);
                            cx.notify();
                        });
                    },
                );
                h_flex()
                    .size_full()
                    .justify_between()
                    .p(px(20.))
                    .child(menu)
                    .child(
                        div()
                            .id("outside-spot")
                            .debug_selector(|| "outside-spot".to_string())
                            .w(px(40.))
                            .h(px(20.)),
                    )
            }
        }

        cx.update(gpui_component::init);
        let harness_ref: std::rc::Rc<std::cell::RefCell<Option<Entity<DynamicMenuHarness>>>> =
            std::rc::Rc::new(std::cell::RefCell::new(None));
        let slot = std::rc::Rc::clone(&harness_ref);
        let window_handle = cx.add_window(|window, cx| {
            let view = cx.new(|_| DynamicMenuHarness {
                count: 2,
                selected: None,
            });
            *slot.borrow_mut() = Some(view.clone());
            Root::new(view, window, cx)
        });
        let view = harness_ref.borrow().clone().expect("harness entity");
        let mut visual_cx = VisualTestContext::from_window(window_handle.into(), cx);
        visual_cx.update(|window, cx| window.draw(cx).clear(cx));

        // Open once while count <= 8, then grow past threshold while open so runtime_state.search syncs (#756).
        let trigger = visual_cx.debug_bounds("dyn-menu").expect("trigger bounds");
        visual_cx.simulate_click(trigger.center(), Modifiers::none());
        visual_cx.run_until_parked();
        visual_cx.update(|window, cx| window.draw(cx).clear(cx));
        visual_cx.update(|_, cx| {
            view.update(cx, |h, cx| {
                h.count = 16;
                h.selected = Some(14);
                cx.notify();
            });
        });
        visual_cx.update(|window, cx| window.draw(cx).clear(cx));
        let outside = visual_cx
            .debug_bounds("outside-spot")
            .expect("outside spot bounds");
        visual_cx.simulate_click(outside.center(), Modifiers::none());
        visual_cx.run_until_parked();
        visual_cx.update(|window, cx| window.draw(cx).clear(cx));

        // Reopen with preselected Option 14 and confirm it scrolls into view (#757).
        let trigger = visual_cx.debug_bounds("dyn-menu").expect("trigger bounds");
        visual_cx.simulate_click(trigger.center(), Modifiers::none());
        visual_cx.run_until_parked();
        visual_cx.update(|window, cx| window.draw(cx).clear(cx));
        visual_cx.update(|window, cx| window.draw(cx).clear(cx));
        visual_cx.run_until_parked();
        visual_cx.update(|window, cx| window.draw(cx).clear(cx));
        let list_bounds = visual_cx
            .debug_bounds("dyn-menu-list")
            .expect("list bounds");
        let opt0_open = visual_cx
            .debug_bounds("dyn-menu-opt-0")
            .expect("opt0 bounds on reopen");
        let opt14_open = visual_cx
            .debug_bounds("dyn-menu-opt-14")
            .expect("opt14 bounds on reopen");
        assert!(
            opt0_open.top() < list_bounds.top(),
            "opening with preselected Option 14 must scroll Option 0 above viewport (opt0={opt0_open:?}, list={list_bounds:?})"
        );
        assert!(
            opt14_open.top() >= list_bounds.top() && opt14_open.bottom() <= list_bounds.bottom(),
            "preselected Option 14 must be visible inside list viewport (opt14={opt14_open:?}, list={list_bounds:?})"
        );

        // Typing a matching query must reset scroll to top (#757).
        visual_cx.simulate_keystrokes("o p t i o n");
        visual_cx.run_until_parked();
        visual_cx.update(|window, cx| window.draw(cx).clear(cx));
        let list_bounds = visual_cx
            .debug_bounds("dyn-menu-list")
            .expect("list bounds after filter");
        let opt0_filtered = visual_cx
            .debug_bounds("dyn-menu-opt-0")
            .expect("opt0 bounds after matching filter");
        assert!(
            opt0_filtered.top() >= list_bounds.top(),
            "changing filter query must reset scroll to top (opt0={opt0_filtered:?}, list={list_bounds:?})"
        );

        // Extending to a non-matching query must hide options with no underflow panic (#736).
        visual_cx.simulate_keystrokes("z z z");
        visual_cx.run_until_parked();
        visual_cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(
            visual_cx.debug_bounds("dyn-menu-opt-0").is_none(),
            "non-matching query must filter out Option 0"
        );
        assert!(
            visual_cx.debug_bounds("dyn-menu-opt-14").is_none(),
            "non-matching query must hide Option 14 before outside-click dismiss"
        );

        // Dismiss via outside click while search InputState is active; reopen must clear query (#756, #792).
        visual_cx.simulate_click(outside.center(), Modifiers::none());
        visual_cx.run_until_parked();
        visual_cx.update(|window, cx| window.draw(cx).clear(cx));
        let trigger = visual_cx.debug_bounds("dyn-menu").expect("trigger bounds");
        visual_cx.simulate_click(trigger.center(), Modifiers::none());
        visual_cx.run_until_parked();
        visual_cx.update(|window, cx| window.draw(cx).clear(cx));
        visual_cx.update(|window, cx| window.draw(cx).clear(cx));
        visual_cx.run_until_parked();
        visual_cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(
            visual_cx.debug_bounds("dyn-menu-opt-14").is_some(),
            "outside-click dismiss after dynamic growth must clear search query so Option 14 renders on reopen"
        );

        // Search Option 14, then shrink count from 16 to 10 (search stays enabled) to exercise active_ix clamp (#832).
        visual_cx.simulate_keystrokes("1 4");
        visual_cx.run_until_parked();
        visual_cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(
            visual_cx.debug_bounds("dyn-menu-opt-14").is_some(),
            "query '14' must keep Option 14 visible before shrink"
        );
        visual_cx.update(|_, cx| {
            view.update(cx, |h, cx| {
                h.count = 10;
                cx.notify();
            });
        });
        visual_cx.run_until_parked();
        visual_cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(
            visual_cx.debug_bounds("dyn-menu-opt-14").is_none(),
            "shrinking options to 10 must remove Option 14 and clamp active_ix without underflow"
        );

        // Shrink count to 0 (searchable true -> false) while query '14' is active, dismiss, grow back to 16 (#846).
        visual_cx.update(|_, cx| {
            view.update(cx, |h, cx| {
                h.count = 0;
                cx.notify();
            });
        });
        visual_cx.run_until_parked();
        visual_cx.update(|window, cx| window.draw(cx).clear(cx));
        visual_cx.simulate_click(outside.center(), Modifiers::none());
        visual_cx.run_until_parked();
        visual_cx.update(|window, cx| window.draw(cx).clear(cx));
        visual_cx.update(|_, cx| {
            view.update(cx, |h, cx| {
                h.count = 16;
                cx.notify();
            });
        });
        visual_cx.run_until_parked();
        visual_cx.update(|window, cx| window.draw(cx).clear(cx));
        let trigger = visual_cx.debug_bounds("dyn-menu").expect("trigger bounds");
        visual_cx.simulate_click(trigger.center(), Modifiers::none());
        visual_cx.run_until_parked();
        visual_cx.update(|window, cx| window.draw(cx).clear(cx));
        visual_cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(
            visual_cx.debug_bounds("dyn-menu-opt-0").is_some(),
            "clearing search on dismiss across searchable true->false->true must show Option 0"
        );
        assert!(
            visual_cx.debug_bounds("dyn-menu-opt-14").is_some(),
            "clearing search on dismiss across searchable true->false->true must show Option 14"
        );

        // #939: Highlight Option 14 in unfiltered list, shrink to 10, and press Enter -> selects index 9.
        visual_cx.update(|_, cx| {
            view.update(cx, |h, cx| {
                h.selected = None;
                cx.notify();
            });
        });
        visual_cx.run_until_parked();
        visual_cx.update(|window, cx| window.draw(cx).clear(cx));
        for _ in 0..14 {
            visual_cx.simulate_keystrokes("down");
        }
        visual_cx.run_until_parked();
        visual_cx.update(|window, cx| window.draw(cx).clear(cx));
        visual_cx.update(|_, cx| {
            view.update(cx, |h, cx| {
                h.count = 10;
                cx.notify();
            });
        });
        visual_cx.run_until_parked();
        visual_cx.update(|window, cx| window.draw(cx).clear(cx));
        visual_cx.simulate_keystrokes("enter");
        visual_cx.run_until_parked();
        visual_cx.read_entity(&view, |h, _| {
            assert_eq!(h.selected, Some(9));
        });
    }

    #[gpui::test]
    async fn select_menu_tab_focus_and_dynamic_threshold_focus_handoff(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::{AppContext as _, Context, Modifiers, Render, VisualTestContext};
        use gpui_component::{Root, ThemeMode};

        struct TabMenuHarness {
            count: usize,
        }
        impl Render for TabMenuHarness {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> impl IntoElement {
                let palette = ThemePalette::for_mode(ThemeMode::Dark);
                let options = (0..self.count)
                    .map(|ix| SelectMenuOption::new(format!("Item {ix}"), false))
                    .collect();
                div().size_full().child(select_menu(
                    SelectMenuSpec::new(
                        DropdownButtonSpec {
                            id: "tab-menu".into(),
                            label: "Open".into(),
                            icon: None,
                            size: ActionSize::Standard,
                            disabled: false,
                            tooltip: None,
                            palette,
                        },
                        options,
                    ),
                    |_, _, _| {},
                ))
            }
        }

        cx.update(gpui_component::init);
        let slot: std::rc::Rc<std::cell::RefCell<Option<Entity<TabMenuHarness>>>> =
            std::rc::Rc::new(std::cell::RefCell::new(None));
        let slot_copy = std::rc::Rc::clone(&slot);
        let handle = cx.add_window(|window, cx| {
            let v = cx.new(|_| TabMenuHarness { count: 8 });
            *slot_copy.borrow_mut() = Some(v.clone());
            Root::new(v, window, cx)
        });
        let view = slot.borrow().clone().expect("tab menu harness");
        let mut visual_cx = VisualTestContext::from_window(handle.into(), cx);
        visual_cx.update(|window, cx| window.draw(cx).clear(cx));

        // #918: Tab focuses the dropdown trigger and Enter opens the popover.
        visual_cx.update(|window, cx| window.focus_next(cx));
        visual_cx.run_until_parked();
        visual_cx.update(|window, cx| window.draw(cx).clear(cx));
        visual_cx.simulate_keystrokes("enter");
        visual_cx.run_until_parked();
        visual_cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(visual_cx.debug_bounds("tab-menu-list").is_some());
        assert!(visual_cx.debug_bounds("tab-menu-search").is_none());

        // #927: Growing past the search threshold while open hands focus to the new search input.
        visual_cx.update(|_, cx| {
            view.update(cx, |h, cx| {
                h.count = 9;
                cx.notify();
            });
        });
        visual_cx.run_until_parked();
        visual_cx.update(|window, cx| window.draw(cx).clear(cx));
        visual_cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(visual_cx.debug_bounds("tab-menu-search").is_some());
        visual_cx.simulate_keystrokes("8");
        visual_cx.run_until_parked();
        visual_cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(visual_cx.debug_bounds("tab-menu-opt-8").is_some());
        assert!(visual_cx.debug_bounds("tab-menu-opt-0").is_none());
        let _ = Modifiers::none();
    }

    #[gpui::test]
    async fn select_menu_arrow_keys_clear_pending_scroll_and_preserve_key_on_insert(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::{AppContext as _, Context, Modifiers, Render, VisualTestContext};
        use gpui_component::{Root, ThemeMode};

        struct ScrollHarness {
            selected: usize,
        }
        impl Render for ScrollHarness {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> impl IntoElement {
                let palette = ThemePalette::for_mode(ThemeMode::Dark);
                let options: Vec<SelectMenuOption> = (0..16)
                    .map(|i| SelectMenuOption::new(format!("Option {i}"), i == self.selected))
                    .collect();
                div().size_full().child(select_menu(
                    SelectMenuSpec {
                        trigger: DropdownButtonSpec {
                            id: "key-scroll-menu".into(),
                            label: "Pick".into(),
                            icon: None,
                            size: ActionSize::Standard,
                            disabled: false,
                            tooltip: None,
                            palette,
                        },
                        options,
                        anchor: Anchor::TopLeft,
                        min_width: 220.0,
                        max_width: 300.0,
                        searchable_threshold: DEFAULT_SELECT_SEARCH_THRESHOLD,
                        search_placeholder: None,
                    },
                    |_, _, _| {},
                ))
            }
        }

        cx.update(gpui_component::init);

        // Down from Option 15 right after the first open frame (while pending_scroll_ix is armed)
        // must clear pending_scroll_ix so frame 2 keeps Option 0 in view (#791, #846).
        let scroll_handle = cx.add_window(|window, cx| {
            let v = cx.new(|_| ScrollHarness { selected: 15 });
            Root::new(v, window, cx)
        });
        let mut scroll_cx = VisualTestContext::from_window(scroll_handle.into(), cx);
        scroll_cx.update(|window, cx| window.draw(cx).clear(cx));
        let trigger = scroll_cx
            .debug_bounds("key-scroll-menu")
            .expect("menu trigger bounds");
        scroll_cx.simulate_click(trigger.center(), Modifiers::none());
        scroll_cx.run_until_parked();
        scroll_cx.update(|window, cx| window.draw(cx).clear(cx));
        scroll_cx.simulate_keystrokes("down");
        scroll_cx.run_until_parked();
        scroll_cx.update(|window, cx| window.draw(cx).clear(cx));
        scroll_cx.update(|window, cx| window.draw(cx).clear(cx));
        let list_bounds = scroll_cx
            .debug_bounds("key-scroll-menu-list")
            .expect("list bounds");
        let opt0_bounds = scroll_cx
            .debug_bounds("key-scroll-menu-opt-0")
            .expect("opt0 bounds after Down");
        assert!(
            opt0_bounds.top() >= list_bounds.top() && opt0_bounds.bottom() <= list_bounds.bottom(),
            "Down key must keep Option 0 in view instead of snapping to Option 15 (opt0={opt0_bounds:?}, list={list_bounds:?})"
        );

        // Up from Option 0 right after the first open frame must clear pending_scroll_ix and show Option 15.
        let up_handle = cx.add_window(|window, cx| {
            let v = cx.new(|_| ScrollHarness { selected: 0 });
            Root::new(v, window, cx)
        });
        let mut up_cx = VisualTestContext::from_window(up_handle.into(), cx);
        up_cx.update(|window, cx| window.draw(cx).clear(cx));
        let trigger = up_cx
            .debug_bounds("key-scroll-menu")
            .expect("up menu trigger bounds");
        up_cx.simulate_click(trigger.center(), Modifiers::none());
        up_cx.run_until_parked();
        up_cx.update(|window, cx| window.draw(cx).clear(cx));
        up_cx.simulate_keystrokes("up");
        up_cx.run_until_parked();
        up_cx.update(|window, cx| window.draw(cx).clear(cx));
        up_cx.update(|window, cx| window.draw(cx).clear(cx));
        let up_list_bounds = up_cx
            .debug_bounds("key-scroll-menu-list")
            .expect("up list bounds");
        let opt15_bounds = up_cx
            .debug_bounds("key-scroll-menu-opt-15")
            .expect("opt15 bounds after Up");
        assert!(
            opt15_bounds.top() >= up_list_bounds.top()
                && opt15_bounds.bottom() <= up_list_bounds.bottom(),
            "Up key must wrap to Option 15 in view instead of snapping to Option 0 (opt15={opt15_bounds:?}, list={up_list_bounds:?})"
        );

        // Live option insertion before active option preserves keyboard selection by key (#856).
        struct InsertHarness {
            items: Vec<&'static str>,
            picked: std::rc::Rc<std::cell::Cell<Option<usize>>>,
        }
        impl Render for InsertHarness {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> impl IntoElement {
                let palette = ThemePalette::for_mode(ThemeMode::Dark);
                let picked = std::rc::Rc::clone(&self.picked);
                let options = self
                    .items
                    .iter()
                    .map(|&label| SelectMenuOption::new(label, false))
                    .collect();
                div().size_full().child(select_menu(
                    SelectMenuSpec {
                        trigger: DropdownButtonSpec {
                            id: "insert-menu".into(),
                            label: "Project".into(),
                            icon: None,
                            size: ActionSize::Standard,
                            disabled: false,
                            tooltip: None,
                            palette,
                        },
                        options,
                        anchor: Anchor::TopLeft,
                        min_width: 220.0,
                        max_width: 300.0,
                        searchable_threshold: DEFAULT_SELECT_SEARCH_THRESHOLD,
                        search_placeholder: None,
                    },
                    move |idx, _, _| {
                        picked.set(Some(idx));
                    },
                ))
            }
        }

        let picked = std::rc::Rc::new(std::cell::Cell::new(None));
        let picked_for_view = std::rc::Rc::clone(&picked);
        let insert_slot: std::rc::Rc<std::cell::RefCell<Option<Entity<InsertHarness>>>> =
            std::rc::Rc::new(std::cell::RefCell::new(None));
        let insert_slot_copy = std::rc::Rc::clone(&insert_slot);
        let insert_win = cx.add_window(|window, cx| {
            let v = cx.new(|_| InsertHarness {
                items: vec!["General", "beta", "gamma"],
                picked: picked_for_view,
            });
            *insert_slot_copy.borrow_mut() = Some(v.clone());
            Root::new(v, window, cx)
        });
        let insert_view = insert_slot.borrow().clone().expect("insert harness");
        let mut insert_cx = VisualTestContext::from_window(insert_win.into(), cx);
        insert_cx.update(|window, cx| window.draw(cx).clear(cx));
        let trigger = insert_cx
            .debug_bounds("insert-menu")
            .expect("insert menu trigger");
        insert_cx.simulate_click(trigger.center(), Modifiers::none());
        insert_cx.run_until_parked();
        insert_cx.update(|window, cx| window.draw(cx).clear(cx));
        insert_cx.simulate_keystrokes("down");
        insert_cx.run_until_parked();
        insert_cx.update(|_, cx| {
            insert_view.update(cx, |h, cx| {
                h.items = vec!["General", "alpha", "beta", "gamma"];
                cx.notify();
            });
        });
        insert_cx.run_until_parked();
        insert_cx.update(|window, cx| window.draw(cx).clear(cx));
        insert_cx.simulate_keystrokes("enter");
        insert_cx.run_until_parked();
        assert_eq!(
            picked.get(),
            Some(2),
            "inserting 'alpha' before highlighted 'beta' must keep selection on 'beta' (index 2)"
        );

        // #890: Live insertions that shift the highlighted option past the viewport scroll it into view.
        let shift_picked = std::rc::Rc::new(std::cell::Cell::new(None));
        let shift_picked_view = std::rc::Rc::clone(&shift_picked);
        let shift_slot: std::rc::Rc<std::cell::RefCell<Option<Entity<InsertHarness>>>> =
            std::rc::Rc::new(std::cell::RefCell::new(None));
        let shift_slot_copy = std::rc::Rc::clone(&shift_slot);
        let shift_win = cx.add_window(|window, cx| {
            let v = cx.new(|_| InsertHarness {
                items: vec!["target", "z"],
                picked: shift_picked_view,
            });
            *shift_slot_copy.borrow_mut() = Some(v.clone());
            Root::new(v, window, cx)
        });
        let shift_view = shift_slot.borrow().clone().expect("shift harness");
        let mut shift_cx = VisualTestContext::from_window(shift_win.into(), cx);
        shift_cx.update(|window, cx| window.draw(cx).clear(cx));
        let trigger = shift_cx
            .debug_bounds("insert-menu")
            .expect("shift menu trigger");
        shift_cx.simulate_click(trigger.center(), Modifiers::none());
        shift_cx.run_until_parked();
        shift_cx.update(|window, cx| window.draw(cx).clear(cx));
        shift_cx.update(|_, cx| {
            shift_view.update(cx, |h, cx| {
                h.items = vec![
                    "p0", "p1", "p2", "p3", "p4", "p5", "p6", "p7", "p8", "p9", "p10", "p11",
                    "target", "z",
                ];
                cx.notify();
            });
        });
        shift_cx.run_until_parked();
        shift_cx.update(|window, cx| window.draw(cx).clear(cx));
        shift_cx.update(|window, cx| window.draw(cx).clear(cx));
        let shift_list = shift_cx
            .debug_bounds("insert-menu-list")
            .expect("shift list bounds");
        let target_bounds = shift_cx
            .debug_bounds("insert-menu-opt-12")
            .expect("target opt bounds");
        assert!(
            target_bounds.top() >= shift_list.top()
                && target_bounds.bottom() <= shift_list.bottom(),
            "live insert shifting active option must scroll it into view (target={target_bounds:?}, list={shift_list:?})"
        );

        // #891: Transitioning from 0 matching options to >= 1 match recovers highlight on row 0.
        let empty_picked = std::rc::Rc::new(std::cell::Cell::new(None));
        let empty_picked_view = std::rc::Rc::clone(&empty_picked);
        let empty_slot: std::rc::Rc<std::cell::RefCell<Option<Entity<InsertHarness>>>> =
            std::rc::Rc::new(std::cell::RefCell::new(None));
        let empty_slot_copy = std::rc::Rc::clone(&empty_slot);
        let empty_win = cx.add_window(|window, cx| {
            let v = cx.new(|_| InsertHarness {
                items: Vec::new(),
                picked: empty_picked_view,
            });
            *empty_slot_copy.borrow_mut() = Some(v.clone());
            Root::new(v, window, cx)
        });
        let empty_view = empty_slot.borrow().clone().expect("empty harness");
        let mut empty_cx = VisualTestContext::from_window(empty_win.into(), cx);
        empty_cx.update(|window, cx| window.draw(cx).clear(cx));
        let trigger = empty_cx
            .debug_bounds("insert-menu")
            .expect("empty menu trigger");
        empty_cx.simulate_click(trigger.center(), Modifiers::none());
        empty_cx.run_until_parked();
        empty_cx.update(|window, cx| window.draw(cx).clear(cx));
        empty_cx.update(|_, cx| {
            empty_view.update(cx, |h, cx| {
                h.items = vec!["recovered"];
                cx.notify();
            });
        });
        empty_cx.run_until_parked();
        empty_cx.update(|window, cx| window.draw(cx).clear(cx));
        empty_cx.simulate_keystrokes("enter");
        empty_cx.run_until_parked();
        assert_eq!(
            empty_picked.get(),
            Some(0),
            "0-to-1 live option transition must recover active row 0 so Enter selects it"
        );
    }

    #[gpui::test]
    async fn copy_button_displays_copied_per_value_and_resets_timer_on_repeat_click(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::{AppContext as _, Context, Modifiers, Render, VisualTestContext};
        use gpui_component::{Root, ThemeMode};

        struct CopyHarness {
            value: SharedString,
        }
        impl Render for CopyHarness {
            fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let palette = ThemePalette::for_mode(ThemeMode::Dark);
                div().size_full().child(
                    copy_button("reused-copy", self.value.clone(), ActionSize::Row, palette)
                        .render(window, cx),
                )
            }
        }

        cx.update(gpui_component::init);
        let slot: std::rc::Rc<std::cell::RefCell<Option<Entity<CopyHarness>>>> =
            std::rc::Rc::new(std::cell::RefCell::new(None));
        let slot_copy = std::rc::Rc::clone(&slot);
        let handle = cx.add_window(|window, cx| {
            let v = cx.new(|_| CopyHarness {
                value: "first".into(),
            });
            *slot_copy.borrow_mut() = Some(v.clone());
            Root::new(v, window, cx)
        });
        let view = slot.borrow().clone().expect("copy harness");
        let mut visual_cx = VisualTestContext::from_window(handle.into(), cx);
        visual_cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(visual_cx.debug_bounds("reused-copy-state-copy").is_some());

        let btn = visual_cx
            .debug_bounds("reused-copy")
            .expect("copy button bounds");
        visual_cx.simulate_click(btn.center(), Modifiers::none());
        visual_cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(visual_cx.debug_bounds("reused-copy-state-copied").is_some());

        // Changing the bound value drops the rendered copied indicator (#798, #867).
        visual_cx.update(|_, cx| {
            view.update(cx, |h, cx| {
                h.value = "second".into();
                cx.notify();
            });
        });
        visual_cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(visual_cx.debug_bounds("reused-copy-state-copy").is_some());
        assert!(visual_cx.debug_bounds("reused-copy-state-copied").is_none());

        // Repeat click cancels the previous 2s reset timer (#846).
        visual_cx.simulate_click(btn.center(), Modifiers::none());
        visual_cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(visual_cx.debug_bounds("reused-copy-state-copied").is_some());
        visual_cx
            .executor()
            .advance_clock(Duration::from_millis(1500));
        visual_cx.simulate_click(btn.center(), Modifiers::none());
        visual_cx
            .executor()
            .advance_clock(Duration::from_millis(1000));
        visual_cx.run_until_parked();
        visual_cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(
            visual_cx.debug_bounds("reused-copy-state-copied").is_some(),
            "repeat click must cancel earlier 2s reset task"
        );
        visual_cx
            .executor()
            .advance_clock(Duration::from_millis(1100));
        visual_cx.run_until_parked();
        visual_cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(
            visual_cx.debug_bounds("reused-copy-state-copy").is_some(),
            "second reset timer must clear copied indicator after 2s"
        );
    }

    #[gpui::test]
    async fn searchable_popover_shrink_preserves_focus_and_live_insert_keeps_mouse_press_target(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::{
            AppContext as _, Context, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent,
            PlatformInput, Render, VisualTestContext,
        };
        use gpui_component::{Root, ThemeMode};

        struct MenuHarness {
            items: Vec<&'static str>,
            picked: std::rc::Rc<std::cell::RefCell<Option<&'static str>>>,
        }
        impl Render for MenuHarness {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> impl IntoElement {
                let palette = ThemePalette::for_mode(ThemeMode::Dark);
                let picked = std::rc::Rc::clone(&self.picked);
                let items = self.items.clone();
                let options = items
                    .iter()
                    .map(|&label| SelectMenuOption::new(label, false))
                    .collect();
                div().size_full().child(select_menu(
                    SelectMenuSpec {
                        trigger: DropdownButtonSpec {
                            id: "shrink-menu".into(),
                            label: "Pick".into(),
                            icon: None,
                            size: ActionSize::Standard,
                            disabled: false,
                            tooltip: None,
                            palette,
                        },
                        options,
                        anchor: Anchor::TopLeft,
                        min_width: 140.0,
                        max_width: 280.0,
                        searchable_threshold: DEFAULT_SELECT_SEARCH_THRESHOLD,
                        search_placeholder: None,
                    },
                    move |ix, _, _| {
                        *picked.borrow_mut() = Some(items[ix]);
                    },
                ))
            }
        }

        cx.update(gpui_component::init);
        let picked = std::rc::Rc::new(std::cell::RefCell::new(None));
        let slot: std::rc::Rc<std::cell::RefCell<Option<Entity<MenuHarness>>>> =
            std::rc::Rc::new(std::cell::RefCell::new(None));
        let slot_copy = std::rc::Rc::clone(&slot);
        let picked_copy = std::rc::Rc::clone(&picked);
        let handle = cx.add_window(|window, cx| {
            let v = cx.new(|_| MenuHarness {
                items: vec!["i0", "i1", "i2", "i3", "i4", "i5", "i6", "i7", "i8"],
                picked: picked_copy,
            });
            *slot_copy.borrow_mut() = Some(v.clone());
            Root::new(v, window, cx)
        });
        let view = slot.borrow().clone().expect("menu harness");
        let mut visual_cx = VisualTestContext::from_window(handle.into(), cx);
        visual_cx.update(|window, cx| window.draw(cx).clear(cx));

        // #944: Open with 9 items (searchable), type query, shrink to 8 (non-searchable) while open.
        let trigger = visual_cx
            .debug_bounds("shrink-menu")
            .expect("trigger bounds");
        visual_cx.simulate_click(trigger.center(), Modifiers::none());
        visual_cx.run_until_parked();
        visual_cx.update(|window, cx| window.draw(cx).clear(cx));
        visual_cx.update(|window, cx| window.draw(cx).clear(cx));
        visual_cx.simulate_keystrokes("i 8");
        visual_cx.run_until_parked();
        visual_cx.update(|window, cx| window.draw(cx).clear(cx));
        visual_cx.update(|_, cx| {
            view.update(cx, |h, cx| {
                h.items = vec!["i0", "i1", "i2", "i3", "i4", "i5", "i6", "i7"];
                cx.notify();
            });
        });
        visual_cx.run_until_parked();
        visual_cx.update(|window, cx| window.draw(cx).clear(cx));
        visual_cx.update(|window, cx| window.draw(cx).clear(cx));
        // Keyboard Down + Enter must still work after search input unmounts (at 8 items).
        visual_cx.simulate_keystrokes("down enter");
        visual_cx.run_until_parked();
        assert_eq!(
            *picked.borrow(),
            Some("i1"),
            "Down + Enter must select row 1 after searchable true->false transition"
        );
        // Reopen with 9 -> 8 -> 9 transition: stale "i 8" query must clear and search refocus.
        *picked.borrow_mut() = None;
        visual_cx.update(|_, cx| {
            view.update(cx, |h, cx| {
                h.items = vec!["i0", "i1", "i2", "i3", "i4", "i5", "i6", "i7", "i8"];
                cx.notify();
            });
        });
        visual_cx.update(|window, cx| window.draw(cx).clear(cx));
        visual_cx.simulate_click(trigger.center(), Modifiers::none());
        visual_cx.run_until_parked();
        visual_cx.update(|window, cx| window.draw(cx).clear(cx));
        visual_cx.update(|window, cx| window.draw(cx).clear(cx));
        visual_cx.simulate_keystrokes("i 8");
        visual_cx.run_until_parked();
        visual_cx.update(|window, cx| window.draw(cx).clear(cx));
        visual_cx.update(|_, cx| {
            view.update(cx, |h, cx| {
                h.items = vec!["i0", "i1", "i2", "i3", "i4", "i5", "i6", "i7"];
                cx.notify();
            });
        });
        visual_cx.run_until_parked();
        visual_cx.update(|window, cx| window.draw(cx).clear(cx));
        visual_cx.update(|window, cx| window.draw(cx).clear(cx));
        // Grow back to 9 items while open: stale "i 8" query must be cleared and search refocused.
        visual_cx.update(|_, cx| {
            view.update(cx, |h, cx| {
                h.items = vec!["i0", "i1", "i2", "i3", "i4", "i5", "i6", "i7", "i8"];
                cx.notify();
            });
        });
        visual_cx.run_until_parked();
        visual_cx.update(|window, cx| window.draw(cx).clear(cx));
        visual_cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(
            visual_cx.debug_bounds("shrink-menu-opt-0").is_some(),
            "stale query must clear across true->false->true transition"
        );
        visual_cx.simulate_keystrokes("i 7 enter");
        visual_cx.run_until_parked();
        assert_eq!(*picked.borrow(), Some("i7"));

        // #964: MouseDown on row 1 ("beta"), live insert "alpha" above it while held, MouseUp at same point.
        *picked.borrow_mut() = None;
        visual_cx.update(|_, cx| {
            view.update(cx, |h, cx| {
                h.items = vec!["top", "beta", "gamma"];
                cx.notify();
            });
        });
        visual_cx.update(|window, cx| window.draw(cx).clear(cx));
        visual_cx.simulate_click(trigger.center(), Modifiers::none());
        visual_cx.run_until_parked();
        visual_cx.update(|window, cx| window.draw(cx).clear(cx));
        let beta_pos = visual_cx
            .debug_bounds("shrink-menu-opt-1")
            .expect("beta bounds")
            .center();
        visual_cx.update(|window, cx| {
            let _ = window.dispatch_event(
                PlatformInput::MouseDown(MouseDownEvent {
                    button: MouseButton::Left,
                    position: beta_pos,
                    modifiers: Modifiers::none(),
                    click_count: 1,
                    first_mouse: false,
                }),
                cx,
            );
        });
        visual_cx.update(|_, cx| {
            view.update(cx, |h, cx| {
                h.items = vec!["top", "alpha", "beta", "gamma"];
                cx.notify();
            });
        });
        visual_cx.run_until_parked();
        visual_cx.update(|window, cx| window.draw(cx).clear(cx));
        visual_cx.update(|window, cx| {
            let _ = window.dispatch_event(
                PlatformInput::MouseUp(MouseUpEvent {
                    button: MouseButton::Left,
                    position: beta_pos,
                    modifiers: Modifiers::none(),
                    click_count: 1,
                }),
                cx,
            );
        });
        visual_cx.run_until_parked();
        assert_eq!(
            *picked.borrow(),
            None,
            "live option insertion during mouse press must not fire click on newly inserted or shifted row"
        );
    }

    #[gpui::test]
    fn vertical_and_horizontal_scroll_viewports_scroll_and_clamp(cx: &mut gpui::TestAppContext) {
        struct ViewportHarness {
            v_handle: ScrollHandle,
            modal_handle: ScrollHandle,
            children_handle: ScrollHandle,
            modal_tall: bool,
        }

        impl gpui::Render for ViewportHarness {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut gpui::Context<Self>,
            ) -> impl IntoElement {
                let modal_h = if self.modal_tall { 600. } else { 80. };
                let long_snippet = format!(
                    "let very_long_identifier = {};\nlet short_line = 1;",
                    "segment_value_".repeat(24)
                );
                let list_children: Vec<AnyElement> = (0..12)
                    .map(|idx| {
                        div()
                            .w_full()
                            .h(px(48.))
                            .child(format!("Item {idx}"))
                            .into_any_element()
                    })
                    .collect();

                v_flex()
                    .size_full()
                    .gap(px(12.))
                    .p(px(12.))
                    .child(
                        div()
                            .debug_selector(|| "test-vscroll-outer".to_string())
                            .w(px(300.))
                            .h(px(220.))
                            .child(
                                VerticalScrollViewport::new(
                                    "test-vscroll",
                                    v_flex()
                                        .w_full()
                                        .gap(px(8.))
                                        .child(
                                            div()
                                                .debug_selector(|| "test-hscroll-outer".to_string())
                                                .w(px(240.))
                                                .child(
                                                    HorizontalScrollViewport::new(
                                                        "test-hscroll",
                                                        div()
                                                            .debug_selector(|| {
                                                                "test-hscroll-content".to_string()
                                                            })
                                                            .child(long_snippet),
                                                    )
                                                    .content_p(px(8.)),
                                                ),
                                        )
                                        .child(div().w_full().h(px(800.))),
                                )
                                .track_scroll(self.v_handle.clone())
                                .size_full(),
                            ),
                    )
                    .child(
                        div()
                            .debug_selector(|| "test-modal-outer".to_string())
                            .w(px(300.))
                            .child(
                                VerticalScrollViewport::new(
                                    "test-modal-vscroll",
                                    div().w_full().h(px(modal_h)),
                                )
                                .track_scroll(self.modal_handle.clone())
                                .max_h_viewport(px(200.)),
                            ),
                    )
                    .child(
                        VerticalScrollViewport::with_children(
                            "test-children-vscroll",
                            list_children,
                        )
                        .track_scroll(self.children_handle.clone())
                        .content_gap(px(8.))
                        .content_p(px(8.))
                        .w(px(260.))
                        .h(px(160.)),
                    )
                    .child(
                        div()
                            .debug_selector(|| "test-keyed-vscroll-outer".to_string())
                            .w(px(260.))
                            .h(px(120.))
                            .child(
                                VerticalScrollViewport::new(
                                    "test-keyed-vscroll",
                                    div()
                                        .debug_selector(|| "test-keyed-vscroll-content".to_string())
                                        .w_full()
                                        .h(px(500.)),
                                )
                                .size_full(),
                            ),
                    )
            }
        }

        fn draw_frames(vcx: &mut gpui::VisualTestContext, count: usize) {
            for _ in 0..count {
                vcx.run_until_parked();
                vcx.update(|window, cx| window.draw(cx).clear(cx));
            }
        }

        cx.update(|cx| {
            gpui_component::init(cx);
        });
        let (view, visual_cx) = cx.add_window_view(|_, _| ViewportHarness {
            v_handle: ScrollHandle::new(),
            modal_handle: ScrollHandle::new(),
            children_handle: ScrollHandle::new(),
            modal_tall: true,
        });
        draw_frames(visual_cx, 2);

        let (v_handle, modal_handle, children_handle) = visual_cx.update(|_, cx| {
            let h = view.read(cx);
            (
                h.v_handle.clone(),
                h.modal_handle.clone(),
                h.children_handle.clone(),
            )
        });
        assert!(
            v_handle.max_offset().y > px(0.),
            "flex vertical viewport must overflow"
        );
        assert!(
            modal_handle.max_offset().y > px(0.),
            "tall max_h_viewport modal must overflow"
        );
        let modal_tall_h = visual_cx
            .debug_bounds("test-modal-outer")
            .expect("modal outer bounds")
            .size
            .height;
        assert!(
            (modal_tall_h - px(200.)).abs() <= px(1.),
            "tall modal viewport must cap at max_h 200px, got {modal_tall_h:?}"
        );

        let h_outer = visual_cx
            .debug_bounds("test-hscroll-outer")
            .expect("hscroll outer bounds");
        let h_content_before = visual_cx
            .debug_bounds("test-hscroll-content")
            .expect("hscroll content bounds");
        assert!(
            h_content_before.size.width > h_outer.size.width,
            "unfixed-width long snippet must overflow horizontally (content={:?}, outer={:?})",
            h_content_before.size.width,
            h_outer.size.width
        );

        // Drag the horizontal scrollbar thumb rightward before wheel scrolling.
        let hsb_start = point(h_outer.left() + px(16.), h_outer.bottom() - px(6.));
        let hsb_end = point(h_outer.left() + px(120.), h_outer.bottom() - px(6.));
        visual_cx.simulate_mouse_move(hsb_start, None, gpui::Modifiers::none());
        draw_frames(visual_cx, 2);
        visual_cx.simulate_mouse_down(hsb_start, MouseButton::Left, gpui::Modifiers::none());
        visual_cx.simulate_mouse_move(hsb_end, Some(MouseButton::Left), gpui::Modifiers::none());
        visual_cx.simulate_mouse_up(hsb_end, MouseButton::Left, gpui::Modifiers::none());
        draw_frames(visual_cx, 2);
        let h_after_drag = visual_cx
            .debug_bounds("test-hscroll-content")
            .expect("hscroll content bounds after drag")
            .origin
            .x;
        assert!(
            h_after_drag < h_content_before.origin.x,
            "dragging horizontal scrollbar thumb must scroll content (before={:?}, after={h_after_drag:?})",
            h_content_before.origin.x
        );

        // Wheel-scroll horizontally, then over-scroll and confirm clamping.
        visual_cx.simulate_event(ScrollEvent {
            position: h_outer.center(),
            delta: gpui::ScrollDelta::Pixels(point(px(-150.), px(0.))),
            touch_phase: gpui::TouchPhase::Moved,
            ..Default::default()
        });
        draw_frames(visual_cx, 1);
        let h_after = visual_cx
            .debug_bounds("test-hscroll-content")
            .expect("hscroll content bounds after")
            .origin
            .x;
        assert!(
            h_after < h_after_drag,
            "horizontal viewport must scroll horizontally (before={h_after_drag:?}, after={h_after:?})"
        );
        assert_eq!(
            v_handle.offset().y,
            px(0.),
            "horizontal scroll inside nested HorizontalScrollViewport must not scroll parent"
        );
        visual_cx.simulate_event(ScrollEvent {
            position: h_outer.center(),
            delta: gpui::ScrollDelta::Pixels(point(px(-10_000.), px(0.))),
            touch_phase: gpui::TouchPhase::Moved,
            ..Default::default()
        });
        draw_frames(visual_cx, 1);
        let h_clamped = visual_cx
            .debug_bounds("test-hscroll-content")
            .expect("hscroll content bounds clamped")
            .origin
            .x;
        visual_cx.simulate_event(ScrollEvent {
            position: h_outer.center(),
            delta: gpui::ScrollDelta::Pixels(point(px(-1_000.), px(0.))),
            touch_phase: gpui::TouchPhase::Moved,
            ..Default::default()
        });
        draw_frames(visual_cx, 1);
        let h_clamped_repeat = visual_cx
            .debug_bounds("test-hscroll-content")
            .expect("hscroll content bounds clamped repeat")
            .origin
            .x;
        assert!(h_clamped < h_after, "over-scroll must reach right edge");
        assert_eq!(
            h_clamped_repeat, h_clamped,
            "horizontal scroll offset must clamp at max edge"
        );

        // Vertical scroll over HorizontalScrollViewport chains to parent vertical viewport.
        visual_cx.simulate_event(ScrollEvent {
            position: h_outer.center(),
            delta: gpui::ScrollDelta::Pixels(point(px(0.), px(-120.))),
            touch_phase: gpui::TouchPhase::Moved,
            ..Default::default()
        });
        draw_frames(visual_cx, 1);
        assert!(
            v_handle.offset().y < px(0.),
            "vertical scroll over HorizontalScrollViewport must chain to parent vertical viewport"
        );

        // Reset to top, then drag the vertical scrollbar thumb downward.
        let v_outer = visual_cx
            .debug_bounds("test-vscroll-outer")
            .expect("vscroll outer bounds");
        visual_cx.update(|window, _| {
            v_handle.set_offset(point(px(0.), px(0.)));
            window.refresh();
        });
        draw_frames(visual_cx, 2);
        let v_before_drag = v_handle.offset().y;
        let vsb_start = point(v_outer.right() - px(6.), v_outer.top() + px(24.));
        let vsb_end = point(v_outer.right() - px(6.), v_outer.top() + px(140.));
        visual_cx.simulate_mouse_move(vsb_start, None, gpui::Modifiers::none());
        draw_frames(visual_cx, 2);
        visual_cx.simulate_mouse_down(vsb_start, MouseButton::Left, gpui::Modifiers::none());
        visual_cx.simulate_mouse_move(vsb_end, Some(MouseButton::Left), gpui::Modifiers::none());
        visual_cx.simulate_mouse_up(vsb_end, MouseButton::Left, gpui::Modifiers::none());
        draw_frames(visual_cx, 2);
        assert!(
            v_handle.offset().y < v_before_drag,
            "dragging vertical scrollbar thumb must advance scroll offset (before={v_before_drag:?}, after={:?})",
            v_handle.offset().y
        );

        // Verify with_children preserves direct child indexing for scroll_to_top_of_item.
        visual_cx.update(|window, _| {
            children_handle.scroll_to_top_of_item(5);
            window.refresh();
        });
        draw_frames(visual_cx, 2);
        assert!(
            children_handle.offset().y < px(0.),
            "VerticalScrollViewport::with_children must scroll to child item (offset={:?})",
            children_handle.offset().y
        );

        // Verify scroll_handle: None persists scroll state across parent redraws.
        let keyed_outer = visual_cx
            .debug_bounds("test-keyed-vscroll-outer")
            .expect("keyed vscroll outer bounds");
        let keyed_rel_before = visual_cx
            .debug_bounds("test-keyed-vscroll-content")
            .expect("keyed content before")
            .origin
            .y
            - keyed_outer.origin.y;
        visual_cx.simulate_event(ScrollEvent {
            position: keyed_outer.center(),
            delta: gpui::ScrollDelta::Pixels(point(px(0.), px(-120.))),
            touch_phase: gpui::TouchPhase::Moved,
            ..Default::default()
        });
        draw_frames(visual_cx, 1);
        let keyed_rel_scrolled = visual_cx
            .debug_bounds("test-keyed-vscroll-content")
            .expect("keyed content scrolled")
            .origin
            .y
            - visual_cx
                .debug_bounds("test-keyed-vscroll-outer")
                .expect("keyed outer scrolled")
                .origin
                .y;
        assert!(
            keyed_rel_scrolled < keyed_rel_before,
            "viewport without track_scroll must scroll"
        );

        // Scroll modal down BEFORE shrinking it to verify offset clamps back to zero.
        let modal_outer = visual_cx
            .debug_bounds("test-modal-outer")
            .expect("modal outer bounds for scroll");
        visual_cx.simulate_event(ScrollEvent {
            position: modal_outer.center(),
            delta: gpui::ScrollDelta::Pixels(point(px(0.), px(-180.))),
            touch_phase: gpui::TouchPhase::Moved,
            ..Default::default()
        });
        draw_frames(visual_cx, 1);
        assert!(
            modal_handle.offset().y < px(0.),
            "modal viewport must scroll before shrinking"
        );

        visual_cx.update(|_, cx| {
            view.update(cx, |h, cx| {
                h.modal_tall = false;
                cx.notify();
            });
        });
        draw_frames(visual_cx, 2);
        let keyed_rel_after_redraw = visual_cx
            .debug_bounds("test-keyed-vscroll-content")
            .expect("keyed content after redraw")
            .origin
            .y
            - visual_cx
                .debug_bounds("test-keyed-vscroll-outer")
                .expect("keyed outer after redraw")
                .origin
                .y;
        assert_eq!(
            keyed_rel_after_redraw, keyed_rel_scrolled,
            "keyed default scroll handle must persist offset across parent redraws"
        );
        let modal_short_h = visual_cx
            .debug_bounds("test-modal-outer")
            .expect("short modal outer bounds")
            .size
            .height;
        assert!(
            (modal_short_h - px(80.)).abs() <= px(1.),
            "short modal viewport must shrink to content height 80px, got {modal_short_h:?}"
        );
        assert_eq!(
            modal_handle.max_offset().y,
            px(0.),
            "short modal viewport must not overflow"
        );
        assert_eq!(
            modal_handle.offset().y,
            px(0.),
            "short modal viewport must clamp scroll offset back to zero on shrink"
        );
    }
}
