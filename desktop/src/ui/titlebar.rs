use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, div, px,
};
use gpui_component::{TitleBar, h_flex};
use gpui_kit_assets::IconName;

use crate::api::ConnectionState;
use crate::assets::{ICON_MICRO, lucide_icon};
use crate::state::{AppRoute, WorkspaceStreamStatus};
use crate::theme::{ThemePalette, ThemePreference, ToneStyle};

use super::kit::{
    ActionButtonSpec, ActionSize, ActionVariant, Metrics, action_button, keycap, tone_badge,
};
use super::rail::{NavigateHandler, ToggleHandler};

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
    pub palette: ThemePalette,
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
    tone: ToneStyle,
}

fn warning_pill_style(
    connection_state: &ConnectionState,
    stream_status: &WorkspaceStreamStatus,
    palette: ThemePalette,
) -> Option<WarningPill> {
    if let ConnectionState::Failed(_) = connection_state {
        return Some(WarningPill {
            label: "Connection Error".to_string(),
            tone: ToneStyle {
                fg: palette.danger,
                bg: palette.danger_bg,
                border: palette.danger_border,
            },
        });
    }
    if let ConnectionState::Reconnecting { attempt, .. } = connection_state {
        return Some(WarningPill {
            label: format!("Reconnecting #{attempt}"),
            tone: ToneStyle {
                fg: palette.warn,
                bg: palette.warn_bg,
                border: palette.warn_border,
            },
        });
    }
    if let WorkspaceStreamStatus::Reconnecting { attempt, .. } = stream_status {
        return Some(WarningPill {
            label: format!("Stream Reconnecting #{attempt}"),
            tone: ToneStyle {
                fg: palette.warn,
                bg: palette.warn_bg,
                border: palette.warn_border,
            },
        });
    }
    None
}

/// Renders the flat `38px` Hex / OpenCode macOS titlebar with history, clickable breadcrumbs, and `Cmd+K`.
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
                    .rounded(px(Metrics::RADIUS_SM))
                    .text_size(px(Metrics::TYPE_DESC))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(palette.fg_muted)
                    .whitespace_nowrap()
                    .cursor_pointer()
                    .hover(|s| s.bg(palette.hover).text_color(palette.fg))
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
                    .text_size(px(Metrics::TYPE_DESC))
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
        .bg(palette.bg_deep)
        .border_b_0()
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .items_center()
                .justify_between()
                .pr(px(Metrics::PANEL_INSET))
                .gap_3()
                .child(
                    h_flex()
                        .flex_1()
                        .items_center()
                        .gap_1()
                        .min_w_0()
                        .child(action_button(
                            ActionButtonSpec {
                                id: SharedString::from("titlebar-toggle-rail"),
                                label: None,
                                icon: Some(toggle_icon),
                                variant: ActionVariant::Ghost,
                                size: ActionSize::Row,
                                disabled: false,
                                tooltip: Some("Toggle sidebar (Cmd+B or [)".into()),
                                palette,
                            },
                            move |window, cx| on_toggle_rail(window, cx),
                        ))
                        .child(action_button(
                            ActionButtonSpec {
                                id: SharedString::from("titlebar-nav-back"),
                                label: None,
                                icon: Some(IconName::ArrowLeft),
                                variant: ActionVariant::Ghost,
                                size: ActionSize::Row,
                                disabled: !props.can_back,
                                tooltip: Some("Back (Cmd+[)".into()),
                                palette,
                            },
                            move |window, cx| on_back(window, cx),
                        ))
                        .child(action_button(
                            ActionButtonSpec {
                                id: SharedString::from("titlebar-nav-forward"),
                                label: None,
                                icon: Some(IconName::ArrowRight),
                                variant: ActionVariant::Ghost,
                                size: ActionSize::Row,
                                disabled: !props.can_forward,
                                tooltip: Some("Forward (Cmd+])".into()),
                                palette,
                            },
                            move |window, cx| on_forward(window, cx),
                        ))
                        .child(
                            div()
                                .flex_shrink_0()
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
                                    .cursor_pointer()
                                    .on_click(move |_, window, cx| on_warning_settings(window, cx))
                                    .child(tone_badge(pill.label, pill.tone)),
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
                                .h(px(Metrics::ROW_BTN_H))
                                .px(px(8.))
                                .rounded(px(Metrics::RADIUS_SM))
                                .bg(palette.bg)
                                .border_1()
                                .border_color(palette.border)
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .cursor_pointer()
                                .hover(|s| {
                                    s.bg(palette.surface).border_color(palette.border_strong)
                                })
                                .on_click(move |_, window, cx| on_open_search(window, cx))
                                .child(lucide_icon(IconName::Search, px(13.), palette.fg_muted))
                                .child(
                                    div()
                                        .text_size(px(Metrics::TYPE_DESC))
                                        .text_color(palette.fg_muted)
                                        .whitespace_nowrap()
                                        .child("Search or jump..."),
                                )
                                .child(keycap("⌘K", palette)),
                        )
                        .child(action_button(
                            ActionButtonSpec {
                                id: SharedString::from("titlebar-theme-cycle"),
                                label: None,
                                icon: Some(theme_icon),
                                variant: ActionVariant::Ghost,
                                size: ActionSize::Row,
                                disabled: false,
                                tooltip: Some(
                                    format!("Theme: {} (click to cycle)", props.theme_pref.label())
                                        .into(),
                                ),
                                palette,
                            },
                            move |window, cx| on_cycle_theme(window, cx),
                        ))
                        .child(action_button(
                            ActionButtonSpec {
                                id: SharedString::from("titlebar-settings"),
                                label: None,
                                icon: Some(IconName::Settings),
                                variant: ActionVariant::Ghost,
                                size: ActionSize::Row,
                                disabled: false,
                                tooltip: Some("Connection & Settings (Cmd+,)".into()),
                                palette,
                            },
                            move |window, cx| on_open_settings(window, cx),
                        )),
                ),
        )
        .into_any_element()
}
