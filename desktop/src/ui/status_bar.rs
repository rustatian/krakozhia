use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    Anchor, AnyElement, Hsla, IntoElement, ParentElement as _, SharedString, Styled as _, div, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::popover::Popover;
use gpui_component::{Sizable as _, h_flex, v_flex};
use gpui_kit_assets::IconName;

use crate::api::ConnectionState;
use crate::state::{AppRoute, WorkspaceState, WorkspaceStreamStatus};
use crate::theme::{MONO_FONT, ThemePalette, ToneStyle};

use super::UrlHandler;
use super::kit::{
    ActionButtonSpec, ActionSize, ActionVariant, Metrics, action_button, neutral_badge, tone_badge,
};
use super::rail::NavigateHandler;

/// Input properties for rendering the sidebar footer stream health indicator and popover.
pub struct SidebarHealthProps<'a> {
    pub grpc_url: &'a str,
    pub connection_state: &'a ConnectionState,
    pub workspace: &'a WorkspaceState,
    pub collapsed: bool,
    pub palette: ThemePalette,
}

/// Callbacks triggered from the sidebar health popover actions.
pub struct SidebarHealthHandlers {
    pub on_navigate: NavigateHandler,
    pub on_open_url: UrlHandler,
}

struct StreamPillStyle {
    dot: Hsla,
    label: String,
    is_error: bool,
}

fn stream_pill_style(
    connection_state: &ConnectionState,
    workspace: &WorkspaceState,
    palette: ThemePalette,
) -> StreamPillStyle {
    let version_suffix = workspace
        .health
        .as_ref()
        .map(|h| h.version.as_str())
        .or(match connection_state {
            ConnectionState::Connected(meta) => Some(meta.version.as_str()),
            _ => None,
        })
        .filter(|v| !v.is_empty())
        .map(|v| format!(" · {v}"))
        .unwrap_or_default();

    match (&workspace.stream_status, connection_state) {
        (_, ConnectionState::Failed(_)) | (WorkspaceStreamStatus::Failed { .. }, _) => {
            StreamPillStyle {
                dot: palette.danger,
                label: "Connection Error".to_string(),
                is_error: true,
            }
        }
        (WorkspaceStreamStatus::Reconnecting { attempt, .. }, _) => StreamPillStyle {
            dot: palette.warn,
            label: format!("Reconnecting #{attempt}"),
            is_error: false,
        },
        (_, ConnectionState::Reconnecting { attempt, .. }) => StreamPillStyle {
            dot: palette.warn,
            label: format!("Reconnecting #{attempt}"),
            is_error: false,
        },
        (WorkspaceStreamStatus::Live { .. }, _) => StreamPillStyle {
            dot: palette.ok,
            label: format!("Live{version_suffix}"),
            is_error: false,
        },
        (WorkspaceStreamStatus::Unavailable(_), ConnectionState::Connected(_)) => StreamPillStyle {
            dot: palette.info,
            label: format!("Connected{version_suffix}"),
            is_error: false,
        },
        (WorkspaceStreamStatus::Connecting, _) | (_, ConnectionState::Connecting) => {
            StreamPillStyle {
                dot: palette.warn,
                label: "Connecting...".to_string(),
                is_error: false,
            }
        }
        _ => StreamPillStyle {
            dot: palette.fg_subtle,
            label: "Offline".to_string(),
            is_error: false,
        },
    }
}

fn capability_chip(label: &'static str, enabled: bool, palette: ThemePalette) -> AnyElement {
    if enabled {
        tone_badge(
            label,
            ToneStyle {
                bg: palette.ok_bg,
                border: palette.ok_border,
                fg: palette.ok,
            },
        )
        .into_any_element()
    } else {
        neutral_badge(label, palette).into_any_element()
    }
}

/// Renders the sidebar footer stream health row and anchored health popover.
pub fn render_sidebar_health_footer(
    props: SidebarHealthProps<'_>,
    handlers: SidebarHealthHandlers,
) -> AnyElement {
    let palette = props.palette;
    let workspace = props.workspace;
    let pill = stream_pill_style(props.connection_state, workspace, palette);

    let popover_endpoint = props.grpc_url.to_string();
    let popover_seq = workspace.last_seq;
    let popover_health = workspace.health.clone();
    let popover_stats = workspace.stats.clone();
    let popover_status = workspace.stream_status.clone();
    let temporal_url = popover_health
        .as_ref()
        .map(|h| h.temporal_ui_url.trim().to_string())
        .filter(|url| url.starts_with("https://") || url.starts_with("http://"))
        .unwrap_or_default();

    let on_settings_nav = Rc::clone(&handlers.on_navigate);
    let on_open_temporal = Rc::clone(&handlers.on_open_url);

    let trigger = Button::new("sidebar-health-trigger")
        .ghost()
        .xsmall()
        .compact()
        .w_full()
        .h(px(Metrics::BTN_H))
        .px(px(8.))
        .rounded(px(Metrics::RADIUS_MD))
        .tooltip(pill.label.clone())
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .items_center()
                .when(props.collapsed, |el| el.justify_center())
                .when(!props.collapsed, |el| el.justify_between().gap(px(6.)))
                .child(
                    h_flex()
                        .items_center()
                        .gap(px(7.))
                        .min_w_0()
                        .when(!props.collapsed, |el| el.flex_1())
                        .child(
                            div()
                                .w(px(6.))
                                .h(px(6.))
                                .flex_shrink_0()
                                .rounded(px(999.))
                                .bg(pill.dot),
                        )
                        .when(!props.collapsed, |el| {
                            el.child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(Metrics::TYPE_DESC))
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .text_color(if pill.is_error {
                                        palette.danger
                                    } else {
                                        palette.fg_muted
                                    })
                                    .truncate()
                                    .child(pill.label),
                            )
                        }),
                ),
        );

    Popover::new("sidebar-health-popover")
        .anchor(Anchor::BottomLeft)
        .offset(px(6.))
        .trigger(trigger)
        .content(move |_state, _window, cx| {
            let mut body = v_flex()
                .w(px(332.))
                .gap(px(10.))
                .child(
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
                                .text_size(px(Metrics::TYPE_DESC))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(palette.fg)
                                .child("Workspace Stream & Health"),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .font_family(MONO_FONT)
                                .text_size(px(Metrics::TYPE_META))
                                .text_color(palette.fg_muted)
                                .child(format!(
                                    "{} · seq #{popover_seq}",
                                    popover_status.short_label()
                                )),
                        ),
                )
                .child(
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .p(px(8.))
                        .rounded(px(Metrics::RADIUS_MD))
                        .bg(palette.surface_2)
                        .border_1()
                        .border_color(palette.border_subtle)
                        .gap(px(4.))
                        .child(
                            div()
                                .min_w_0()
                                .font_family(MONO_FONT)
                                .text_size(px(Metrics::TYPE_META))
                                .text_color(palette.fg)
                                .truncate()
                                .child(popover_endpoint.clone()),
                        )
                        .when_some(popover_health.as_ref(), |el, health| {
                            el.child(
                                div()
                                    .text_size(px(Metrics::TYPE_META))
                                    .text_color(palette.fg_muted)
                                    .child(format!(
                                        "DB: {} · Agents: {}",
                                        health.database_status, health.active_review_agents
                                    )),
                            )
                        }),
                );

            if let Some(health) = popover_health.as_ref() {
                body = body.child(h_flex().gap(px(6.)).flex_wrap().child(capability_chip(
                    "Temporal",
                    health.temporal_enabled,
                    palette,
                )));
            }

            let state_settings = cx.entity().downgrade();
            let state_temporal = cx.entity().downgrade();
            let on_settings = Rc::clone(&on_settings_nav);
            let on_temporal = Rc::clone(&on_open_temporal);
            let temporal_link = temporal_url.clone();

            body = body
                .when_some(popover_stats.as_ref(), |el, stats| {
                    el.child(
                        div()
                            .font_family(MONO_FONT)
                            .text_size(px(Metrics::TYPE_META))
                            .text_color(palette.fg_subtle)
                            .child(format!("{} reviews", stats.reviews)),
                    )
                })
                .child(
                    h_flex()
                        .items_center()
                        .justify_between()
                        .pt(px(6.))
                        .border_t_1()
                        .border_color(palette.border_subtle)
                        .child(action_button(
                            ActionButtonSpec {
                                id: SharedString::from("sidebar-popover-settings"),
                                label: Some("Settings".into()),
                                icon: None,
                                variant: ActionVariant::Secondary,
                                size: ActionSize::Row,
                                disabled: false,
                                tooltip: None,
                                palette,
                            },
                            move |window, cx| {
                                let _ = state_settings.update(cx, |pop, cx| {
                                    pop.dismiss(window, cx);
                                });
                                on_settings(AppRoute::Settings, window, cx);
                            },
                        ))
                        .when(!temporal_link.is_empty(), |el| {
                            el.child(action_button(
                                ActionButtonSpec {
                                    id: SharedString::from("sidebar-popover-temporal"),
                                    label: Some("Temporal UI".into()),
                                    icon: Some(IconName::ExternalLink),
                                    variant: ActionVariant::Ghost,
                                    size: ActionSize::Row,
                                    disabled: false,
                                    tooltip: None,
                                    palette,
                                },
                                move |window, cx| {
                                    let _ = state_temporal.update(cx, |pop, cx| {
                                        pop.dismiss(window, cx);
                                    });
                                    on_temporal(temporal_link.clone(), window, cx);
                                },
                            ))
                        }),
                );

            body
        })
        .into_any_element()
}
