use gpui::{AnyElement, Hsla, IntoElement, ParentElement as _, Styled as _, Window, div, px};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::{Icon, IconName, Sizable as _, TitleBar, h_flex};

use crate::api::ConnectionState;
use crate::state::AppRoute;
use crate::theme::{GruvboxPalette, ThemePreference};

/// Input parameters for rendering the macOS window titlebar chrome.
pub struct TitlebarProps<'a> {
    pub route: &'a AppRoute,
    pub connection_state: &'a ConnectionState,
    pub theme_pref: ThemePreference,
    pub palette: GruvboxPalette,
}

struct StatusBadgeStyle {
    label: String,
    fg: Hsla,
    bg: Hsla,
    border: Hsla,
}

fn status_badge_style(state: &ConnectionState, palette: GruvboxPalette) -> StatusBadgeStyle {
    match state {
        ConnectionState::Connected(meta) => StatusBadgeStyle {
            label: format!("Connected · {}", meta.version),
            fg: palette.ok,
            bg: palette.ok_bg,
            border: palette.ok_border,
        },
        ConnectionState::Connecting => StatusBadgeStyle {
            label: "Connecting...".to_string(),
            fg: palette.info,
            bg: palette.info_bg,
            border: palette.info_border,
        },
        ConnectionState::Reconnecting { attempt, .. } => StatusBadgeStyle {
            label: format!("Reconnecting (#{attempt})"),
            fg: palette.warn,
            bg: palette.warn_bg,
            border: palette.warn_border,
        },
        ConnectionState::Disconnected => StatusBadgeStyle {
            label: "Disconnected".to_string(),
            fg: palette.danger,
            bg: palette.danger_bg,
            border: palette.danger_border,
        },
        ConnectionState::Failed(_) => StatusBadgeStyle {
            label: "Connection Error".to_string(),
            fg: palette.danger,
            bg: palette.danger_bg,
            border: palette.danger_border,
        },
    }
}

/// Renders the custom GPUI Component `TitleBar` with breadcrumb, connection pill, and actions.
pub fn render_titlebar(
    props: TitlebarProps<'_>,
    on_open_search: impl Fn(&mut Window, &mut gpui::App) + 'static,
    on_cycle_theme: impl Fn(&mut Window, &mut gpui::App) + 'static,
    on_open_settings: impl Fn(&mut Window, &mut gpui::App) + 'static,
) -> AnyElement {
    let badge = status_badge_style(props.connection_state, props.palette);
    let breadcrumb = props.route.breadcrumb();
    let theme_label = props.theme_pref.label();
    let theme_icon = match props.theme_pref {
        ThemePreference::Dark => IconName::Moon,
        ThemePreference::Light => IconName::Sun,
        ThemePreference::System => IconName::Palette,
    };

    TitleBar::new()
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
                        .gap_2()
                        .min_w_0()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .text_color(props.palette.fg_muted)
                                .truncate()
                                .child(breadcrumb),
                        )
                        .child(
                            div()
                                .px(px(8.))
                                .py(px(2.))
                                .rounded(px(999.))
                                .border_1()
                                .border_color(badge.border)
                                .bg(badge.bg)
                                .text_xs()
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .text_color(badge.fg)
                                .child(badge.label),
                        ),
                )
                .child(
                    h_flex()
                        .items_center()
                        .gap_1()
                        .child(
                            Button::new("titlebar-search-trigger")
                                .outline()
                                .xsmall()
                                .icon(Icon::new(IconName::Search))
                                .label("Search  Cmd+K")
                                .tooltip("Open hybrid command search (Cmd+K)")
                                .on_click(move |_, window, cx| on_open_search(window, cx)),
                        )
                        .child(
                            Button::new("titlebar-theme-cycle")
                                .ghost()
                                .xsmall()
                                .icon(Icon::new(theme_icon))
                                .label(theme_label)
                                .tooltip("Cycle Dark / Light / System theme")
                                .on_click(move |_, window, cx| on_cycle_theme(window, cx)),
                        )
                        .child(
                            Button::new("titlebar-settings")
                                .ghost()
                                .xsmall()
                                .icon(Icon::new(IconName::Settings))
                                .tooltip("Connection & Settings (Cmd+,)")
                                .on_click(move |_, window, cx| on_open_settings(window, cx)),
                        ),
                ),
        )
        .into_any_element()
}
