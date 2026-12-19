use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, Hsla, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, div, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::{Disableable as _, Sizable as _, TitleBar, h_flex};
use gpui_kit_assets::IconName;

use super::rail::{NavigateHandler, ToggleHandler};
use crate::api::ConnectionState;
use crate::assets::{ICON_MICRO, ICON_TOOLBAR, lucide_icon};
use crate::state::{AppRoute, WorkspaceStreamStatus};
use crate::theme::{GruvboxPalette, MONO_FONT, ThemePreference};

/// Input parameters for rendering the unified `38px` macOS window titlebar.
pub struct TitlebarProps<'a> {
    pub route: &'a AppRoute,
    pub detail_title: Option<&'a str>,
    pub connection_state: &'a ConnectionState,
    pub stream_status: &'a WorkspaceStreamStatus,
    pub can_back: bool,
    pub can_forward: bool,
    pub rail_collapsed: bool,
    pub theme_pref: ThemePreference,
    pub palette: GruvboxPalette,
}

/// Interactive handlers invoked by titlebar navigation and utility controls.
pub struct TitlebarHandlers {
    pub on_toggle_rail: ToggleHandler,
    pub on_back: ToggleHandler,
    pub on_forward: ToggleHandler,
    pub on_navigate: NavigateHandler,
    pub on_open_search: ToggleHandler,
    pub on_cycle_theme: ToggleHandler,
    pub on_open_settings: ToggleHandler,
}

struct WarningPill {
    label: String,
    fg: Hsla,
    bg: Hsla,
    border: Hsla,
}

fn warning_pill_style(
    connection_state: &ConnectionState,
    stream_status: &WorkspaceStreamStatus,
    palette: GruvboxPalette,
) -> Option<WarningPill> {
    if let ConnectionState::Failed(_) = connection_state {
        return Some(WarningPill {
            label: "Connection Error".to_string(),
            fg: palette.danger,
            bg: palette.danger_bg,
            border: palette.danger_border,
        });
    }
    if let ConnectionState::Reconnecting { attempt, .. } = connection_state {
        return Some(WarningPill {
            label: format!("Reconnecting #{attempt}"),
            fg: palette.warn,
            bg: palette.warn_bg,
            border: palette.warn_border,
        });
    }
    if let WorkspaceStreamStatus::Reconnecting { attempt, .. } = stream_status {
        return Some(WarningPill {
            label: format!("Stream Reconnecting #{attempt}"),
            fg: palette.warn,
            bg: palette.warn_bg,
            border: palette.warn_border,
        });
    }
    None
}

/// Renders the `38px` Linear/OpenCode-style macOS titlebar with history, clickable breadcrumbs, and `Cmd+K`.
pub fn render_titlebar(props: TitlebarProps<'_>, handlers: TitlebarHandlers) -> AnyElement {
    let palette = props.palette;
    let segments = props.route.breadcrumb_segments(props.detail_title);
    let last_idx = segments.len().saturating_sub(1);

    let toggle_icon = if props.rail_collapsed {
        IconName::PanelLeftOpen
    } else {
        IconName::PanelLeftClose
    };
    let theme_icon = match props.theme_pref {
        ThemePreference::Dark => IconName::Moon,
        ThemePreference::Light => IconName::Sun,
        ThemePreference::System => IconName::Monitor,
    };

    let warning_pill = warning_pill_style(props.connection_state, props.stream_status, palette);

    let mut crumbs = h_flex()
        .items_center()
        .gap(px(4.))
        .min_w_0()
        .overflow_hidden();
    for (idx, seg) in segments.into_iter().enumerate() {
        if idx > 0 {
            crumbs = crumbs.child(div().flex_shrink_0().child(lucide_icon(
                IconName::ChevronRight,
                px(ICON_MICRO),
                palette.fg_subtle,
            )));
        }
        let is_last = idx == last_idx;
        if let Some(target) = seg.route {
            let on_navigate = Rc::clone(&handlers.on_navigate);
            crumbs = crumbs.child(
                div()
                    .id(("titlebar-crumb", idx))
                    .flex_shrink_0()
                    .px(px(5.))
                    .py(px(2.))
                    .rounded(px(4.))
                    .text_xs()
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(palette.fg_muted)
                    .whitespace_nowrap()
                    .cursor_pointer()
                    .hover(|s| s.bg(palette.surface_3).text_color(palette.fg))
                    .on_click(move |_, window, cx| on_navigate(target.clone(), window, cx))
                    .child(seg.label),
            );
        } else {
            crumbs = crumbs.child(
                div()
                    .when(!is_last, |el| el.flex_shrink_0().whitespace_nowrap())
                    .when(is_last, |el| el.min_w_0().truncate())
                    .px(px(4.))
                    .py(px(2.))
                    .text_xs()
                    .font_weight(if is_last {
                        gpui::FontWeight::SEMIBOLD
                    } else {
                        gpui::FontWeight::MEDIUM
                    })
                    .text_color(palette.fg)
                    .child(seg.label),
            );
        }
    }

    let on_toggle_rail = handlers.on_toggle_rail;
    let on_back = handlers.on_back;
    let on_forward = handlers.on_forward;
    let on_open_search = handlers.on_open_search;
    let on_cycle_theme = handlers.on_cycle_theme;
    let on_open_settings = handlers.on_open_settings;
    let on_warning_settings = Rc::clone(&on_open_settings);

    TitleBar::new()
        .h(px(38.))
        .child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .pr_3()
                .gap_3()
                .child(
                    h_flex()
                        .items_center()
                        .gap_1()
                        .min_w_0()
                        .child(
                            Button::new("titlebar-toggle-rail")
                                .ghost()
                                .xsmall()
                                .icon(lucide_icon(toggle_icon, px(ICON_TOOLBAR), palette.fg_muted))
                                .tooltip("Toggle sidebar (Cmd+B or [)")
                                .on_click(move |_, window, cx| on_toggle_rail(window, cx)),
                        )
                        .child(
                            Button::new("titlebar-nav-back")
                                .ghost()
                                .xsmall()
                                .disabled(!props.can_back)
                                .icon(lucide_icon(
                                    IconName::ArrowLeft,
                                    px(ICON_TOOLBAR),
                                    if props.can_back {
                                        palette.fg_muted
                                    } else {
                                        palette.fg_subtle
                                    },
                                ))
                                .tooltip("Back (Cmd+[)")
                                .on_click(move |_, window, cx| on_back(window, cx)),
                        )
                        .child(
                            Button::new("titlebar-nav-forward")
                                .ghost()
                                .xsmall()
                                .disabled(!props.can_forward)
                                .icon(lucide_icon(
                                    IconName::ArrowRight,
                                    px(ICON_TOOLBAR),
                                    if props.can_forward {
                                        palette.fg_muted
                                    } else {
                                        palette.fg_subtle
                                    },
                                ))
                                .tooltip("Forward (Cmd+])")
                                .on_click(move |_, window, cx| on_forward(window, cx)),
                        )
                        .child(
                            div()
                                .w(px(1.))
                                .h(px(14.))
                                .mx(px(4.))
                                .bg(palette.border_subtle),
                        )
                        .child(crumbs)
                        .when_some(warning_pill, |el, pill| {
                            el.child(
                                div()
                                    .id("titlebar-warning-pill")
                                    .flex_shrink_0()
                                    .ml(px(6.))
                                    .px(px(8.))
                                    .py(px(2.))
                                    .rounded(px(999.))
                                    .border_1()
                                    .border_color(pill.border)
                                    .bg(pill.bg)
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .text_color(pill.fg)
                                    .whitespace_nowrap()
                                    .cursor_pointer()
                                    .on_click(move |_, window, cx| on_warning_settings(window, cx))
                                    .child(pill.label),
                            )
                        }),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            div()
                                .id("titlebar-search-trigger")
                                .h(px(25.))
                                .px(px(9.))
                                .rounded(px(6.))
                                .bg(palette.surface_2)
                                .border_1()
                                .border_color(palette.border)
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .cursor_pointer()
                                .hover(|s| {
                                    s.bg(palette.surface_elevated)
                                        .border_color(palette.border_strong)
                                })
                                .on_click(move |_, window, cx| on_open_search(window, cx))
                                .child(lucide_icon(IconName::Search, px(13.5), palette.fg_muted))
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(palette.fg_muted)
                                        .whitespace_nowrap()
                                        .child("Search or jump..."),
                                )
                                .child(
                                    div()
                                        .px(px(5.))
                                        .py(px(1.))
                                        .rounded(px(4.))
                                        .bg(palette.surface_3)
                                        .font_family(MONO_FONT)
                                        .text_size(px(10.5))
                                        .text_color(palette.fg_muted)
                                        .child("⌘K"),
                                ),
                        )
                        .child(
                            Button::new("titlebar-theme-cycle")
                                .ghost()
                                .xsmall()
                                .icon(lucide_icon(theme_icon, px(ICON_TOOLBAR), palette.fg_muted))
                                .tooltip(format!(
                                    "Theme: {} (click to cycle)",
                                    props.theme_pref.label()
                                ))
                                .on_click(move |_, window, cx| on_cycle_theme(window, cx)),
                        )
                        .child(
                            Button::new("titlebar-settings")
                                .ghost()
                                .xsmall()
                                .icon(lucide_icon(
                                    IconName::Settings,
                                    px(ICON_TOOLBAR),
                                    palette.fg_muted,
                                ))
                                .tooltip("Connection & Settings (Cmd+,)")
                                .on_click(move |_, window, cx| on_open_settings(window, cx)),
                        ),
                ),
        )
        .into_any_element()
}
