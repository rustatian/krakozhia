use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    Anchor, AnyElement, Hsla, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, div, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::popover::Popover;
use gpui_component::status_bar::StatusBar;
use gpui_component::{Sizable as _, h_flex, v_flex};
use gpui_kit_assets::IconName;

use crate::api::ConnectionState;
use crate::assets::{ICON_MICRO, lucide_icon};
use crate::state::{AppRoute, WorkspaceState, WorkspaceStreamStatus};
use crate::theme::{GruvboxPalette, MONO_FONT, ToneStyle};

use super::UrlHandler;
use super::rail::{NavigateHandler, ToggleHandler};
use super::tutorial::TutorialBarMetrics;

/// Contextual diff metrics displayed on the right side of the status bar when viewing a review.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewBarMetrics {
    pub project: String,
    pub revision: i32,
    pub file_count: usize,
    pub added_lines: i32,
    pub deleted_lines: i32,
}

/// Input properties for rendering the `24px` bottom workspace `StatusBar`.
pub struct StatusBarProps<'a> {
    pub route: &'a AppRoute,
    pub grpc_url: &'a str,
    pub connection_state: &'a ConnectionState,
    pub workspace: &'a WorkspaceState,
    pub active_review_metrics: Option<ReviewBarMetrics>,
    pub active_tutorial_metrics: Option<TutorialBarMetrics>,
    pub palette: GruvboxPalette,
}

/// Callbacks triggered from status bar buttons and the health popover.
pub struct StatusBarHandlers {
    pub on_navigate: NavigateHandler,
    pub on_open_url: UrlHandler,
    pub on_open_search: ToggleHandler,
}

struct StreamPillStyle {
    dot: Hsla,
    label: String,
}

fn stream_pill_style(
    connection_state: &ConnectionState,
    workspace: &WorkspaceState,
    palette: GruvboxPalette,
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
            }
        }
        (WorkspaceStreamStatus::Reconnecting { attempt, .. }, _) => StreamPillStyle {
            dot: palette.warn,
            label: format!("Stream Reconnecting #{attempt}"),
        },
        (_, ConnectionState::Reconnecting { attempt, .. }) => StreamPillStyle {
            dot: palette.warn,
            label: format!("Reconnecting #{attempt}"),
        },
        (WorkspaceStreamStatus::Live { .. }, _) => StreamPillStyle {
            dot: palette.ok,
            label: format!("Live{version_suffix}"),
        },
        (WorkspaceStreamStatus::Unavailable(_), ConnectionState::Connected(_)) => StreamPillStyle {
            dot: palette.info,
            label: format!("Connected{version_suffix}"),
        },
        (WorkspaceStreamStatus::Connecting, _) | (_, ConnectionState::Connecting) => {
            StreamPillStyle {
                dot: palette.warn,
                label: "Connecting...".to_string(),
            }
        }
        _ => StreamPillStyle {
            dot: palette.fg_subtle,
            label: "Offline".to_string(),
        },
    }
}

fn capability_chip(label: &str, enabled: bool, palette: GruvboxPalette) -> AnyElement {
    let tone = if enabled {
        ToneStyle {
            bg: palette.ok_bg,
            border: palette.ok_border,
            fg: palette.ok,
        }
    } else {
        ToneStyle {
            bg: palette.surface_2,
            border: palette.border,
            fg: palette.fg_subtle,
        }
    };
    div()
        .px(px(6.))
        .py(px(2.))
        .rounded(px(4.))
        .bg(tone.bg)
        .border_1()
        .border_color(tone.border)
        .text_size(px(10.5))
        .font_weight(gpui::FontWeight::MEDIUM)
        .text_color(tone.fg)
        .child(label.to_string())
        .into_any_element()
}

/// Renders the `24px` bottom `StatusBar` with a live health/workers popover and contextual metrics.
pub fn render_status_bar(props: StatusBarProps<'_>, handlers: StatusBarHandlers) -> AnyElement {
    let palette = props.palette;
    let workspace = props.workspace;
    let pill = stream_pill_style(props.connection_state, workspace, palette);

    let agents = workspace
        .health
        .as_ref()
        .map(|h| h.active_review_agents)
        .unwrap_or(0);
    let workers = workspace
        .health
        .as_ref()
        .map(|h| h.online_tutorial_workers)
        .unwrap_or(0);
    let active_jobs = workspace.active_job_count();
    let failed_jobs = workspace.failed_job_count();

    let popover_endpoint = props.grpc_url.to_string();
    let popover_seq = workspace.last_seq;
    let popover_health = workspace.health.clone();
    let popover_jobs = workspace.jobs.clone();
    let popover_status = workspace.stream_status.clone();
    let temporal_url = popover_health
        .as_ref()
        .map(|h| h.temporal_ui_url.trim().to_string())
        .filter(|url| url.starts_with("https://") || url.starts_with("http://"))
        .unwrap_or_default();

    let on_jobs_nav = Rc::clone(&handlers.on_navigate);
    let on_settings_nav = Rc::clone(&handlers.on_navigate);
    let on_open_temporal = Rc::clone(&handlers.on_open_url);

    let health_popover = Popover::new("statusbar-health-popover")
        .anchor(Anchor::BottomLeft)
        .offset(px(6.))
        .trigger(
            Button::new("statusbar-health-trigger")
                .ghost()
                .xsmall()
                .compact()
                .child(
                    h_flex()
                        .items_center()
                        .gap(px(6.))
                        .child(div().w(px(6.)).h(px(6.)).rounded(px(999.)).bg(pill.dot))
                        .child(
                            div()
                                .text_size(px(11.))
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .text_color(palette.fg)
                                .child(pill.label),
                        ),
                ),
        )
        .content(move |_state, _window, cx| {
            let mut body = v_flex()
                .w(px(332.))
                .p(px(12.))
                .gap(px(10.))
                .child(
                    h_flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(palette.fg)
                                .child("Workspace Stream & Health"),
                        )
                        .child(
                            div()
                                .font_family(MONO_FONT)
                                .text_size(px(10.5))
                                .text_color(palette.fg_muted)
                                .child(format!(
                                    "{} · seq #{popover_seq}",
                                    popover_status.short_label()
                                )),
                        ),
                )
                .child(
                    v_flex()
                        .p(px(8.))
                        .rounded(px(6.))
                        .bg(palette.surface_2)
                        .border_1()
                        .border_color(palette.border_subtle)
                        .gap(px(4.))
                        .child(
                            div()
                                .font_family(MONO_FONT)
                                .text_size(px(11.))
                                .text_color(palette.fg)
                                .truncate()
                                .child(popover_endpoint.clone()),
                        )
                        .when_some(popover_health.as_ref(), |el, health| {
                            el.child(div().text_size(px(11.)).text_color(palette.fg_muted).child(
                                format!(
                                    "DB: {} · Inference: {} · Agents: {} · Workers: {}",
                                    health.database_status,
                                    health.inference_status,
                                    health.active_review_agents,
                                    health.online_tutorial_workers
                                ),
                            ))
                        }),
                );

            if let Some(health) = popover_health.as_ref() {
                body = body.child(
                    h_flex()
                        .gap(px(6.))
                        .flex_wrap()
                        .child(capability_chip(
                            "Inference",
                            health.inference_enabled,
                            palette,
                        ))
                        .child(capability_chip(
                            "GitHub",
                            health.github_sync_enabled,
                            palette,
                        ))
                        .child(capability_chip(
                            "Temporal",
                            health.temporal_enabled,
                            palette,
                        ))
                        .child(capability_chip(
                            "Branch Sync",
                            health.branch_sync_enabled,
                            palette,
                        )),
                );
            }

            let state_jobs = cx.entity().downgrade();
            let state_settings = cx.entity().downgrade();
            let state_temporal = cx.entity().downgrade();
            let on_jobs = Rc::clone(&on_jobs_nav);
            let on_settings = Rc::clone(&on_settings_nav);
            let on_temporal = Rc::clone(&on_open_temporal);
            let temporal_link = temporal_url.clone();

            body = body
                .child(
                    div()
                        .font_family(MONO_FONT)
                        .text_size(px(11.))
                        .text_color(palette.fg_muted)
                        .child(format!(
                            "Jobs: {} pending · {} running · {} done · {} failed",
                            popover_jobs.pending,
                            popover_jobs.running,
                            popover_jobs.done,
                            popover_jobs.failed
                        )),
                )
                .child(
                    h_flex()
                        .items_center()
                        .justify_between()
                        .pt(px(4.))
                        .border_t_1()
                        .border_color(palette.border_subtle)
                        .child(
                            h_flex()
                                .gap(px(6.))
                                .child(
                                    Button::new("statusbar-popover-jobs")
                                        .outline()
                                        .xsmall()
                                        .label("Jobs")
                                        .on_click(move |_, window, cx| {
                                            let _ = state_jobs.update(cx, |pop, cx| {
                                                pop.dismiss(window, cx);
                                            });
                                            on_jobs(AppRoute::Jobs, window, cx);
                                        }),
                                )
                                .child(
                                    Button::new("statusbar-popover-settings")
                                        .outline()
                                        .xsmall()
                                        .label("Settings")
                                        .on_click(move |_, window, cx| {
                                            let _ = state_settings.update(cx, |pop, cx| {
                                                pop.dismiss(window, cx);
                                            });
                                            on_settings(AppRoute::Settings, window, cx);
                                        }),
                                ),
                        )
                        .when(!temporal_link.is_empty(), |el| {
                            el.child(
                                Button::new("statusbar-popover-temporal")
                                    .ghost()
                                    .xsmall()
                                    .icon(lucide_icon(
                                        IconName::ExternalLink,
                                        px(12.),
                                        palette.accent,
                                    ))
                                    .label("Temporal UI")
                                    .on_click(move |_, window, cx| {
                                        let _ = state_temporal.update(cx, |pop, cx| {
                                            pop.dismiss(window, cx);
                                        });
                                        on_temporal(temporal_link.clone(), window, cx);
                                    }),
                            )
                        }),
                );

            body
        });

    let on_jobs_pill = Rc::clone(&handlers.on_navigate);
    let on_open_search = handlers.on_open_search;

    let left_region = h_flex()
        .items_center()
        .gap(px(8.))
        .child(health_popover)
        .when(agents > 0 || workers > 0, |el| {
            el.child(
                div()
                    .font_family(MONO_FONT)
                    .text_size(px(10.5))
                    .text_color(palette.fg_subtle)
                    .child(format!("{agents}a · {workers}w")),
            )
        })
        .when(active_jobs > 0 || failed_jobs > 0, |el| {
            let fg = if failed_jobs > 0 {
                palette.danger
            } else {
                palette.info
            };
            let text = if failed_jobs > 0 {
                format!("{failed_jobs} failed")
            } else {
                format!("{active_jobs} active")
            };
            el.child(
                div()
                    .id("statusbar-jobs-pill")
                    .px(px(6.))
                    .py(px(1.))
                    .rounded(px(4.))
                    .bg(if failed_jobs > 0 {
                        palette.danger_bg
                    } else {
                        palette.info_bg
                    })
                    .font_family(MONO_FONT)
                    .text_size(px(10.5))
                    .text_color(fg)
                    .cursor_pointer()
                    .on_click(move |_, window, cx| on_jobs_pill(AppRoute::Jobs, window, cx))
                    .child(text),
            )
        });

    let context_metrics = match (
        props.route,
        &props.active_review_metrics,
        &props.active_tutorial_metrics,
    ) {
        (AppRoute::ReviewDetail { .. }, Some(metrics), _) => format!(
            "{} · rev {} · {} files · +{} -{}",
            metrics.project,
            metrics.revision,
            metrics.file_count,
            metrics.added_lines,
            metrics.deleted_lines
        ),
        (AppRoute::TutorialDetail { .. }, _, Some(metrics)) => {
            let build_suffix = if metrics.build_mode { " · Build" } else { "" };
            format!(
                "{} · {} · {}/{} done · {}{}",
                metrics.project,
                metrics.step_label,
                metrics.completed_steps,
                metrics.total_steps,
                metrics.mode_label,
                build_suffix
            )
        }
        _ => match &workspace.stats {
            Some(stats) => format!(
                "{} docs · {} notes · {} rules · {} rev",
                stats.documents, stats.notes, stats.learnings, stats.reviews
            ),
            None => "ready".to_string(),
        },
    };

    let right_region = h_flex()
        .items_center()
        .gap(px(10.))
        .child(
            div()
                .font_family(MONO_FONT)
                .text_size(px(10.5))
                .text_color(palette.fg_muted)
                .child(context_metrics),
        )
        .child(
            div()
                .id("statusbar-cmd-k")
                .px(px(5.))
                .py(px(1.))
                .rounded(px(4.))
                .cursor_pointer()
                .hover(|s| s.bg(palette.surface_3).text_color(palette.fg))
                .on_click(move |_, window, cx| on_open_search(window, cx))
                .child(
                    h_flex()
                        .items_center()
                        .gap(px(3.))
                        .child(lucide_icon(
                            IconName::Command,
                            px(ICON_MICRO),
                            palette.fg_subtle,
                        ))
                        .child(
                            div()
                                .font_family(MONO_FONT)
                                .text_size(px(10.5))
                                .text_color(palette.fg_subtle)
                                .child("K"),
                        ),
                ),
        );

    StatusBar::new()
        .h(px(24.))
        .py_0()
        .px_2()
        .left(left_region)
        .right(right_region)
        .into_any_element()
}
