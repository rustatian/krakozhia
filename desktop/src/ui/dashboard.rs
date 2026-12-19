use std::collections::HashSet;
use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, Hsla, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::{Disableable as _, Sizable as _, h_flex, v_flex};
use gpui_kit_assets::IconName;

use crate::api::{ConnectionState, ReviewSummary, relative_time_label};
use crate::assets::{ICON_NAV, ICON_ROW, ICON_TOOLBAR, lucide_icon};
use crate::pb;
use crate::state::{
    AppRoute, WorkspaceActivityEntry, WorkspaceProjectItem, WorkspaceState, WorkspaceStreamStatus,
};
use crate::theme::{GruvboxPalette, MONO_FONT};

use super::rail::{NavigateHandler, ToggleHandler};

/// Callback invoked when triaging a candidate learning inline (`Active` or `Rejected`).
pub type LearningTriageHandler = Rc<dyn Fn(String, pb::LearningStatus, &mut Window, &mut App)>;

/// Input data required to render the real-time Dashboard view (`AppRoute::Home`).
pub struct DashboardProps<'a> {
    pub grpc_url: &'a str,
    pub connection_state: &'a ConnectionState,
    pub workspace: &'a WorkspaceState,
    pub pending_learning_ids: &'a HashSet<String>,
    pub now_epoch_secs: i64,
    pub palette: GruvboxPalette,
}

/// Interactive handlers attached to Dashboard cards and inline actions.
pub struct DashboardHandlers {
    pub on_navigate: NavigateHandler,
    pub on_open_search: ToggleHandler,
    pub on_triage_learning: LearningTriageHandler,
}

fn route_for_activity(entry: &WorkspaceActivityEntry) -> AppRoute {
    let target = entry.target_id.trim();
    match entry.kind {
        pb::WorkspaceActivityKind::Review | pb::WorkspaceActivityKind::Audit
            if !target.is_empty() =>
        {
            AppRoute::ReviewDetail {
                id: target.to_string(),
            }
        }
        pb::WorkspaceActivityKind::Tutorial if !target.is_empty() => AppRoute::TutorialDetail {
            id: target.to_string(),
        },
        pb::WorkspaceActivityKind::Document if !target.is_empty() => AppRoute::Document {
            id: target.to_string(),
        },
        pb::WorkspaceActivityKind::Note if !target.is_empty() => AppRoute::Note {
            id: target.to_string(),
        },
        pb::WorkspaceActivityKind::Learning => AppRoute::Learnings,
        pb::WorkspaceActivityKind::Resource => AppRoute::Resources,
        pb::WorkspaceActivityKind::Job => AppRoute::Jobs,
        _ if !entry.project.trim().is_empty() => AppRoute::Project {
            name: entry.project.trim().to_string(),
        },
        _ => AppRoute::Home,
    }
}

fn icon_for_activity(kind: pb::WorkspaceActivityKind) -> IconName {
    match kind {
        pb::WorkspaceActivityKind::Review => IconName::GitPullRequest,
        pb::WorkspaceActivityKind::Audit => IconName::ShieldCheck,
        pb::WorkspaceActivityKind::Learning => IconName::Sparkles,
        pb::WorkspaceActivityKind::Tutorial => IconName::BookOpen,
        pb::WorkspaceActivityKind::Document => IconName::FileText,
        pb::WorkspaceActivityKind::Note => IconName::ScrollText,
        pb::WorkspaceActivityKind::Resource => IconName::Bookmark,
        pb::WorkspaceActivityKind::Benchmark => IconName::Gauge,
        pb::WorkspaceActivityKind::Job => IconName::Activity,
        pb::WorkspaceActivityKind::Project => IconName::FolderGit2,
        pb::WorkspaceActivityKind::Unspecified => IconName::Layers,
    }
}

fn learning_category_label(cat: pb::LearningCategory) -> &'static str {
    match cat {
        pb::LearningCategory::Style => "style",
        pb::LearningCategory::Discussion => "discussion",
        pb::LearningCategory::Workflow => "workflow",
        pb::LearningCategory::Engineering => "engineering",
        pb::LearningCategory::Communication => "communication",
        pb::LearningCategory::Unspecified => "general",
    }
}

struct KpiCardSpec<'a> {
    id: &'static str,
    icon: IconName,
    accent: Hsla,
    title: &'a str,
    value: String,
    subtitle: String,
    palette: GruvboxPalette,
}

fn kpi_card(
    spec: KpiCardSpec<'_>,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> AnyElement {
    let palette = spec.palette;
    div()
        .id(spec.id)
        .min_w(px(160.))
        .flex_1()
        .p(px(12.))
        .rounded(px(6.))
        .bg(palette.surface)
        .border_1()
        .border_color(palette.border)
        .cursor_pointer()
        .hover(|s| {
            s.bg(palette.surface_elevated)
                .border_color(palette.border_strong)
        })
        .on_click(move |_, window, cx| on_click(window, cx))
        .child(
            v_flex()
                .gap(px(6.))
                .child(
                    h_flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .text_color(palette.fg_muted)
                                .child(spec.title.to_string()),
                        )
                        .child(lucide_icon(spec.icon, px(ICON_ROW), spec.accent)),
                )
                .child(
                    div()
                        .font_family(MONO_FONT)
                        .text_xl()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(palette.fg)
                        .child(spec.value),
                )
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(palette.fg_subtle)
                        .truncate()
                        .child(spec.subtitle),
                ),
        )
        .into_any_element()
}

struct EmptyStateCardSpec<'a> {
    title: &'a str,
    subtitle: &'a str,
    detail: &'a str,
    badge: &'a str,
    badge_fg: Hsla,
    badge_bg: Hsla,
    badge_border: Hsla,
    action_id: &'static str,
    action_label: &'static str,
}

fn empty_state_card(
    spec: EmptyStateCardSpec<'_>,
    palette: GruvboxPalette,
    on_action: impl Fn(&mut Window, &mut App) + 'static,
) -> AnyElement {
    let action_id = spec.action_id;
    v_flex()
        .w_full()
        .max_w(px(760.))
        .p(px(20.))
        .rounded(px(8.))
        .bg(palette.surface)
        .border_1()
        .border_color(palette.border)
        .gap(px(12.))
        .child(
            h_flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_lg()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(palette.fg)
                        .child(spec.title.to_string()),
                )
                .child(
                    div()
                        .px(px(8.))
                        .py(px(2.))
                        .rounded(px(999.))
                        .bg(spec.badge_bg)
                        .border_1()
                        .border_color(spec.badge_border)
                        .text_xs()
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(spec.badge_fg)
                        .child(spec.badge.to_string()),
                ),
        )
        .child(
            div()
                .text_sm()
                .text_color(palette.fg_muted)
                .child(spec.subtitle.to_string()),
        )
        .child(
            div()
                .p(px(10.))
                .rounded(px(6.))
                .bg(palette.surface_2)
                .border_1()
                .border_color(palette.border_subtle)
                .font_family(MONO_FONT)
                .text_xs()
                .text_color(palette.fg)
                .child(spec.detail.to_string()),
        )
        .child(
            h_flex().child(
                Button::new(action_id)
                    .debug_selector(move || action_id.to_string())
                    .primary()
                    .small()
                    .label(spec.action_label)
                    .on_click(move |_, window, cx| on_action(window, cx)),
            ),
        )
        .into_any_element()
}

fn render_review_attention_row(
    summary: &ReviewSummary,
    now_epoch_secs: i64,
    palette: GruvboxPalette,
    on_navigate: NavigateHandler,
) -> AnyElement {
    let id = summary.review.id.clone();
    let title = if summary.review.title.trim().is_empty() {
        id.clone()
    } else {
        summary.review.title.clone()
    };
    struct ReviewStatusStyle {
        icon: IconName,
        color: Hsla,
        label: &'static str,
    }
    let status_style = match summary.review.status {
        pb::ReviewStatus::ChangesRequested => ReviewStatusStyle {
            icon: IconName::TriangleAlert,
            color: palette.warn,
            label: "changes requested",
        },
        pb::ReviewStatus::Draft => ReviewStatusStyle {
            icon: IconName::GitPullRequestDraft,
            color: palette.fg_subtle,
            label: "draft",
        },
        pb::ReviewStatus::Approved => ReviewStatusStyle {
            icon: IconName::CircleCheck,
            color: palette.ok,
            label: "approved",
        },
        pb::ReviewStatus::Archived => ReviewStatusStyle {
            icon: IconName::GitPullRequest,
            color: palette.fg_subtle,
            label: "archived",
        },
        pb::ReviewStatus::Open | pb::ReviewStatus::Unspecified => ReviewStatusStyle {
            icon: IconName::GitPullRequest,
            color: palette.info,
            label: "open",
        },
    };
    let unfixed_findings = summary
        .audit_summary
        .as_ref()
        .map(|a| (a.confirmed_count - a.fixed_count).max(0))
        .unwrap_or(0);
    let updated_label = relative_time_label(summary.review.updated_at, now_epoch_secs);
    let target_id = id.clone();

    div()
        .id(gpui::SharedString::from(format!("dashboard-review:{id}")))
        .p(px(10.))
        .rounded(px(6.))
        .bg(palette.surface_2)
        .border_1()
        .border_color(palette.border_subtle)
        .cursor_pointer()
        .hover(|s| {
            s.bg(palette.surface_elevated)
                .border_color(palette.border_strong)
        })
        .on_click(move |_, window, cx| {
            on_navigate(
                AppRoute::ReviewDetail {
                    id: target_id.clone(),
                },
                window,
                cx,
            )
        })
        .child(
            h_flex()
                .items_start()
                .justify_between()
                .gap(px(10.))
                .child(
                    h_flex()
                        .items_start()
                        .gap(px(9.))
                        .flex_1()
                        .min_w_0()
                        .child(div().pt(px(2.)).child(lucide_icon(
                            status_style.icon,
                            px(ICON_ROW),
                            status_style.color,
                        )))
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap(px(3.))
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(gpui::FontWeight::MEDIUM)
                                        .text_color(palette.fg)
                                        .truncate()
                                        .child(title),
                                )
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap(px(6.))
                                        .flex_wrap()
                                        .when(!summary.review.project.is_empty(), |el| {
                                            el.child(
                                                div()
                                                    .px(px(5.))
                                                    .py(px(1.))
                                                    .rounded(px(4.))
                                                    .bg(palette.surface_3)
                                                    .font_family(MONO_FONT)
                                                    .text_size(px(10.5))
                                                    .text_color(palette.fg_muted)
                                                    .child(summary.review.project.clone()),
                                            )
                                        })
                                        .when(!summary.review.branch.is_empty(), |el| {
                                            el.child(
                                                div()
                                                    .font_family(MONO_FONT)
                                                    .text_size(px(10.5))
                                                    .text_color(palette.fg_subtle)
                                                    .truncate()
                                                    .child(summary.review.branch.clone()),
                                            )
                                        })
                                        .child(
                                            div()
                                                .text_size(px(11.))
                                                .text_color(status_style.color)
                                                .child(status_style.label),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(11.))
                                                .text_color(palette.fg_subtle)
                                                .child(updated_label),
                                        ),
                                ),
                        ),
                )
                .child(
                    h_flex()
                        .items_center()
                        .gap(px(8.))
                        .flex_shrink_0()
                        .child(
                            h_flex()
                                .items_center()
                                .gap(px(4.))
                                .font_family(MONO_FONT)
                                .text_size(px(11.))
                                .child(
                                    div()
                                        .text_color(palette.ok)
                                        .child(format!("+{}", summary.added_lines)),
                                )
                                .child(
                                    div()
                                        .text_color(palette.danger)
                                        .child(format!("-{}", summary.deleted_lines)),
                                ),
                        )
                        .when(summary.open_comment_count > 0, |el| {
                            el.child(
                                h_flex()
                                    .items_center()
                                    .gap(px(3.))
                                    .px(px(5.))
                                    .py(px(1.))
                                    .rounded(px(4.))
                                    .bg(palette.warn_bg)
                                    .child(lucide_icon(
                                        IconName::MessageSquare,
                                        px(11.),
                                        palette.warn,
                                    ))
                                    .child(
                                        div()
                                            .font_family(MONO_FONT)
                                            .text_size(px(10.5))
                                            .text_color(palette.warn)
                                            .child(summary.open_comment_count.to_string()),
                                    ),
                            )
                        })
                        .when(unfixed_findings > 0, |el| {
                            el.child(
                                h_flex()
                                    .items_center()
                                    .gap(px(3.))
                                    .px(px(5.))
                                    .py(px(1.))
                                    .rounded(px(4.))
                                    .bg(palette.danger_bg)
                                    .child(lucide_icon(
                                        IconName::ShieldAlert,
                                        px(11.),
                                        palette.danger,
                                    ))
                                    .child(
                                        div()
                                            .font_family(MONO_FONT)
                                            .text_size(px(10.5))
                                            .text_color(palette.danger)
                                            .child(unfixed_findings.to_string()),
                                    ),
                            )
                        }),
                ),
        )
        .into_any_element()
}

struct ReconnectBanner {
    attempt: u32,
    last_error: String,
}

struct StreamBadge {
    dot: Hsla,
    label: String,
}

fn render_connection_gate(
    props: &DashboardProps<'_>,
    on_navigate: &NavigateHandler,
) -> Option<AnyElement> {
    let palette = props.palette;
    let on_nav = Rc::clone(on_navigate);
    let card = |spec: EmptyStateCardSpec<'_>| {
        let nav = Rc::clone(&on_nav);
        empty_state_card(spec, palette, move |window, cx| {
            nav(AppRoute::Settings, window, cx)
        })
    };

    match props.connection_state {
        ConnectionState::Disconnected => Some(card(EmptyStateCardSpec {
            title: "Connect to Krakozhia",
            subtitle: "Configure your gRPC endpoint and Bearer token to stream live workspace state.",
            detail: "Open Settings to import credentials from your CLI config or paste a token.",
            badge: "Setup Needed",
            badge_fg: palette.warn,
            badge_bg: palette.warn_bg,
            badge_border: palette.warn_border,
            action_id: "disconnected-open-settings",
            action_label: "Open Settings",
        })),
        ConnectionState::Failed(err) => Some(card(EmptyStateCardSpec {
            title: "Connection Failed",
            subtitle: props.grpc_url,
            detail: err,
            badge: "Error",
            badge_fg: palette.danger,
            badge_bg: palette.danger_bg,
            badge_border: palette.danger_border,
            action_id: "failed-open-settings",
            action_label: "Open Settings",
        })),
        ConnectionState::Reconnecting {
            attempt,
            last_error,
        } if !props.workspace.has_snapshot => Some(card(EmptyStateCardSpec {
            title: &format!("Reconnecting (attempt #{attempt})"),
            subtitle: props.grpc_url,
            detail: last_error,
            badge: "Backoff",
            badge_fg: palette.warn,
            badge_bg: palette.warn_bg,
            badge_border: palette.warn_border,
            action_id: "reconnect-open-settings",
            action_label: "Check Connection Settings",
        })),
        ConnectionState::Connecting if !props.workspace.has_snapshot => {
            Some(card(EmptyStateCardSpec {
                title: "Connecting to Krakozhia",
                subtitle: &format!("Dialing {}", props.grpc_url),
                detail: "Waiting for initial WorkspaceService.WatchWorkspace snapshot...",
                badge: "Connecting",
                badge_fg: palette.info,
                badge_bg: palette.info_bg,
                badge_border: palette.info_border,
                action_id: "connecting-open-settings",
                action_label: "Settings",
            }))
        }
        _ => None,
    }
}

fn stream_badge(status: &WorkspaceStreamStatus, palette: GruvboxPalette) -> StreamBadge {
    match status {
        WorkspaceStreamStatus::Live { last_seq } => StreamBadge {
            dot: palette.ok,
            label: format!("Streaming · seq #{last_seq}"),
        },
        WorkspaceStreamStatus::Reconnecting { attempt, .. } => StreamBadge {
            dot: palette.warn,
            label: format!("Reconnecting #{attempt}"),
        },
        WorkspaceStreamStatus::Connecting => StreamBadge {
            dot: palette.warn,
            label: "Syncing stream...".to_string(),
        },
        WorkspaceStreamStatus::Unavailable(_) => StreamBadge {
            dot: palette.info,
            label: "Stream unavailable".to_string(),
        },
        WorkspaceStreamStatus::Failed { .. } => StreamBadge {
            dot: palette.danger,
            label: "Stream degraded".to_string(),
        },
        WorkspaceStreamStatus::Disconnected => StreamBadge {
            dot: palette.fg_subtle,
            label: "Offline".to_string(),
        },
    }
}

fn render_dashboard_header(
    workspace: &WorkspaceState,
    palette: GruvboxPalette,
    on_open_search: ToggleHandler,
) -> AnyElement {
    let open_reviews = workspace.open_review_count();
    let cand_count = workspace.candidate_learning_count();
    let active_tutorials = workspace.active_tutorial_count();
    let active_jobs = workspace.active_job_count();
    let badge = stream_badge(&workspace.stream_status, palette);

    h_flex()
        .w_full()
        .items_center()
        .justify_between()
        .gap_3()
        .child(
            v_flex()
                .gap(px(4.))
                .child(
                    div()
                        .text_xl()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(palette.fg)
                        .child("Dashboard"),
                )
                .child(
                    div()
                        .font_family(MONO_FONT)
                        .text_xs()
                        .text_color(palette.fg_muted)
                        .child(format!(
                            "{open_reviews} open reviews · {cand_count} candidates · {active_tutorials} tutorials · {active_jobs} active jobs"
                        )),
                ),
        )
        .child(
            h_flex()
                .items_center()
                .gap(px(8.))
                .child(
                    h_flex()
                        .items_center()
                        .gap(px(6.))
                        .px(px(9.))
                        .py(px(4.))
                        .rounded(px(999.))
                        .bg(palette.surface)
                        .border_1()
                        .border_color(palette.border)
                        .child(div().w(px(6.)).h(px(6.)).rounded(px(999.)).bg(badge.dot))
                        .child(
                            div()
                                .font_family(MONO_FONT)
                                .text_size(px(11.))
                                .text_color(palette.fg_muted)
                                .child(badge.label),
                        ),
                )
                .child(
                    Button::new("dashboard-open-search")
                        .debug_selector(|| "dashboard-open-search".to_string())
                        .outline()
                        .small()
                        .icon(lucide_icon(IconName::Search, px(ICON_ROW), palette.fg_muted))
                        .label("Search ⌘K")
                        .on_click(move |_, window, cx| on_open_search(window, cx)),
                ),
        )
        .into_any_element()
}

fn render_kpi_strip(props: &DashboardProps<'_>, handlers: &DashboardHandlers) -> AnyElement {
    let palette = props.palette;
    let workspace = props.workspace;
    let open_reviews = workspace.open_review_count();
    let changes_requested = workspace
        .reviews
        .iter()
        .filter(|r| r.review.status == pb::ReviewStatus::ChangesRequested)
        .count();
    let cand_count = workspace.candidate_learning_count();
    let active_tutorials = workspace.active_tutorial_count();
    let active_jobs = workspace.active_job_count();
    let failed_jobs = workspace.failed_job_count();

    let stats = workspace.stats.as_ref().or(match props.connection_state {
        ConnectionState::Connected(meta) => meta.stats.as_ref(),
        _ => None,
    });
    let docs_count = stats.map(|s| s.documents).unwrap_or(0);
    let notes_count = stats.map(|s| s.notes).unwrap_or(0);
    let learnings_count = stats.map(|s| s.learnings).unwrap_or(0);
    let resources_count = stats.map(|s| s.resources).unwrap_or(0);
    let on_open_search_kpi = Rc::clone(&handlers.on_open_search);

    h_flex()
        .w_full()
        .gap(px(10.))
        .flex_wrap()
        .child(kpi_card(
            KpiCardSpec {
                id: "dashboard-kpi-reviews",
                icon: IconName::GitPullRequest,
                accent: palette.info,
                title: "Open Reviews",
                value: open_reviews.to_string(),
                subtitle: if changes_requested > 0 {
                    format!("{changes_requested} changes requested")
                } else {
                    "active code reviews".to_string()
                },
                palette,
            },
            {
                let nav = Rc::clone(&handlers.on_navigate);
                move |window, cx| nav(AppRoute::Reviews, window, cx)
            },
        ))
        .child(kpi_card(
            KpiCardSpec {
                id: "dashboard-kpi-learnings",
                icon: IconName::Sparkles,
                accent: palette.warn,
                title: "Candidate Learnings",
                value: cand_count.to_string(),
                subtitle: if cand_count > 0 {
                    "ready for inline triage".to_string()
                } else {
                    "triage queue clear".to_string()
                },
                palette,
            },
            {
                let nav = Rc::clone(&handlers.on_navigate);
                move |window, cx| nav(AppRoute::Learnings, window, cx)
            },
        ))
        .child(kpi_card(
            KpiCardSpec {
                id: "dashboard-kpi-tutorials",
                icon: IconName::BookOpen,
                accent: palette.aqua,
                title: "Active Tutorials",
                value: active_tutorials.to_string(),
                subtitle: "PR walkthroughs".to_string(),
                palette,
            },
            {
                let nav = Rc::clone(&handlers.on_navigate);
                move |window, cx| nav(AppRoute::Tutorials, window, cx)
            },
        ))
        .child(kpi_card(
            KpiCardSpec {
                id: "dashboard-kpi-jobs",
                icon: IconName::Activity,
                accent: if failed_jobs > 0 {
                    palette.danger
                } else {
                    palette.info
                },
                title: "Enrichment Queue",
                value: active_jobs.to_string(),
                subtitle: if failed_jobs > 0 {
                    format!("{failed_jobs} failed · {} done", workspace.jobs.done)
                } else {
                    format!("{} done", workspace.jobs.done)
                },
                palette,
            },
            {
                let nav = Rc::clone(&handlers.on_navigate);
                move |window, cx| nav(AppRoute::Jobs, window, cx)
            },
        ))
        .child(kpi_card(
            KpiCardSpec {
                id: "dashboard-kpi-kb",
                icon: IconName::Database,
                accent: palette.ok,
                title: "Knowledge Base",
                value: format!("{docs_count}d · {notes_count}n"),
                subtitle: format!("{learnings_count} active rules · {resources_count} refs"),
                palette,
            },
            move |window, cx| on_open_search_kpi(window, cx),
        ))
        .into_any_element()
}

fn render_needs_attention_card(
    props: &DashboardProps<'_>,
    on_navigate: &NavigateHandler,
) -> AnyElement {
    let palette = props.palette;
    let workspace = props.workspace;
    let failed_jobs = workspace.failed_job_count();
    let attention_reviews = workspace.attention_reviews();
    let attention_count =
        attention_reviews.len() + workspace.tutorials.len() + usize::from(failed_jobs > 0);
    let has_attention_items = attention_count > 0;

    let mut attention_list = v_flex().gap(px(8.));
    if failed_jobs > 0 {
        let on_jobs = Rc::clone(on_navigate);
        attention_list = attention_list.child(
            div()
                .id("dashboard-failed-jobs-alert")
                .p(px(10.))
                .rounded(px(6.))
                .bg(palette.danger_bg)
                .border_1()
                .border_color(palette.danger_border)
                .cursor_pointer()
                .on_click(move |_, window, cx| on_jobs(AppRoute::Jobs, window, cx))
                .child(
                    h_flex()
                        .items_center()
                        .justify_between()
                        .child(
                            h_flex()
                                .items_center()
                                .gap(px(8.))
                                .child(lucide_icon(
                                    IconName::TriangleAlert,
                                    px(ICON_ROW),
                                    palette.danger,
                                ))
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(gpui::FontWeight::MEDIUM)
                                        .text_color(palette.danger)
                                        .child(if failed_jobs == 1 {
                                            "1 enrichment job failed".to_string()
                                        } else {
                                            format!("{failed_jobs} enrichment jobs failed")
                                        }),
                                ),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(palette.danger)
                                .child("Inspect Jobs ->"),
                        ),
                ),
        );
    }

    for summary in attention_reviews.into_iter().take(8) {
        attention_list = attention_list.child(render_review_attention_row(
            summary,
            props.now_epoch_secs,
            palette,
            Rc::clone(on_navigate),
        ));
    }

    for tutorial in workspace.tutorials.iter().take(4) {
        let id = tutorial.id.clone();
        let title = if tutorial.title.trim().is_empty() {
            id.clone()
        } else {
            tutorial.title.clone()
        };
        let on_tut = Rc::clone(on_navigate);
        let tut_id = id.clone();
        attention_list = attention_list.child(
            div()
                .id(gpui::SharedString::from(format!("dashboard-tutorial:{id}")))
                .p(px(9.))
                .rounded(px(6.))
                .bg(palette.surface_2)
                .border_1()
                .border_color(palette.border_subtle)
                .cursor_pointer()
                .hover(|s| {
                    s.bg(palette.surface_elevated)
                        .border_color(palette.border_strong)
                })
                .on_click(move |_, window, cx| {
                    on_tut(AppRoute::TutorialDetail { id: tut_id.clone() }, window, cx)
                })
                .child(
                    h_flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .child(
                            h_flex()
                                .items_center()
                                .gap(px(8.))
                                .min_w_0()
                                .child(lucide_icon(IconName::BookOpen, px(ICON_ROW), palette.aqua))
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(gpui::FontWeight::MEDIUM)
                                        .text_color(palette.fg)
                                        .truncate()
                                        .child(title),
                                ),
                        )
                        .child(
                            div()
                                .font_family(MONO_FONT)
                                .text_size(px(11.))
                                .text_color(palette.fg_muted)
                                .child(format!(
                                    "{}/{} steps",
                                    tutorial.completed_step_count, tutorial.step_count
                                )),
                        ),
                ),
        );
    }

    if !has_attention_items {
        attention_list = attention_list.child(
            h_flex()
                .p(px(12.))
                .rounded(px(6.))
                .bg(palette.surface_2)
                .items_center()
                .gap(px(8.))
                .child(lucide_icon(IconName::CircleCheck, px(ICON_ROW), palette.ok))
                .child(
                    div()
                        .text_xs()
                        .text_color(palette.fg_muted)
                        .child("Nothing waiting for review."),
                ),
        );
    }

    v_flex()
        .id("dashboard-needs-attention")
        .w_full()
        .p(px(14.))
        .rounded(px(8.))
        .bg(palette.surface)
        .border_1()
        .border_color(palette.border)
        .gap(px(10.))
        .child(
            h_flex()
                .items_center()
                .justify_between()
                .child(
                    h_flex()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            div()
                                .text_sm()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(palette.fg)
                                .child("Needs Attention"),
                        )
                        .when(attention_count > 0, |el| {
                            el.child(
                                div()
                                    .px(px(6.))
                                    .py(px(1.))
                                    .rounded(px(999.))
                                    .bg(palette.info_bg)
                                    .font_family(MONO_FONT)
                                    .text_size(px(10.5))
                                    .text_color(palette.info)
                                    .child(attention_count.to_string()),
                            )
                        }),
                )
                .child(
                    Button::new("dashboard-view-all-reviews")
                        .ghost()
                        .xsmall()
                        .label("All Reviews")
                        .on_click({
                            let nav = Rc::clone(on_navigate);
                            move |_, window, cx| nav(AppRoute::Reviews, window, cx)
                        }),
                ),
        )
        .child(attention_list)
        .into_any_element()
}

fn render_candidate_learnings_card(
    props: &DashboardProps<'_>,
    handlers: &DashboardHandlers,
) -> AnyElement {
    let palette = props.palette;
    let workspace = props.workspace;
    let mut triage_list = v_flex().gap(px(8.));

    if workspace.candidate_learnings.is_empty() {
        triage_list = triage_list.child(
            h_flex()
                .p(px(12.))
                .rounded(px(6.))
                .bg(palette.surface_2)
                .items_center()
                .gap(px(8.))
                .child(lucide_icon(
                    IconName::Sparkles,
                    px(ICON_ROW),
                    palette.fg_subtle,
                ))
                .child(
                    div()
                        .text_xs()
                        .text_color(palette.fg_muted)
                        .child("No candidate learnings awaiting triage."),
                ),
        );
    } else {
        for learning in workspace.candidate_learnings.iter().take(5) {
            let id = learning.id.clone();
            let is_pending = props.pending_learning_ids.contains(&id);
            let primary_lang = learning.languages.first().cloned().unwrap_or_default();
            let category = learning_category_label(learning.category);

            let approve_handler = Rc::clone(&handlers.on_triage_learning);
            let approve_id = id.clone();
            let reject_handler = Rc::clone(&handlers.on_triage_learning);
            let reject_id = id.clone();

            triage_list = triage_list.child(
                v_flex()
                    .id(gpui::SharedString::from(format!(
                        "dashboard-candidate:{id}"
                    )))
                    .p(px(10.))
                    .rounded(px(6.))
                    .bg(palette.surface_2)
                    .border_1()
                    .border_color(palette.border_subtle)
                    .gap(px(6.))
                    .child(
                        h_flex()
                            .items_start()
                            .justify_between()
                            .gap(px(8.))
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap(px(3.))
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(gpui::FontWeight::MEDIUM)
                                            .text_color(palette.fg)
                                            .truncate()
                                            .child(learning.title.clone()),
                                    )
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .gap(px(6.))
                                            .flex_wrap()
                                            .when(!learning.project.is_empty(), |el| {
                                                el.child(
                                                    div()
                                                        .px(px(5.))
                                                        .py(px(1.))
                                                        .rounded(px(4.))
                                                        .bg(palette.surface_3)
                                                        .font_family(MONO_FONT)
                                                        .text_size(px(10.5))
                                                        .text_color(palette.fg_muted)
                                                        .child(learning.project.clone()),
                                                )
                                            })
                                            .child(
                                                div()
                                                    .px(px(5.))
                                                    .py(px(1.))
                                                    .rounded(px(4.))
                                                    .bg(palette.warn_bg)
                                                    .font_family(MONO_FONT)
                                                    .text_size(px(10.5))
                                                    .text_color(palette.warn)
                                                    .child(category),
                                            )
                                            .when(!primary_lang.is_empty(), |el| {
                                                el.child(
                                                    div()
                                                        .font_family(MONO_FONT)
                                                        .text_size(px(10.5))
                                                        .text_color(palette.aqua)
                                                        .child(primary_lang),
                                                )
                                            }),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap(px(4.))
                                    .flex_shrink_0()
                                    .child(
                                        Button::new(gpui::SharedString::from(format!(
                                            "dashboard-approve-learning:{id}"
                                        )))
                                        .debug_selector({
                                            let id = id.clone();
                                            move || format!("dashboard-approve-learning:{id}")
                                        })
                                        .outline()
                                        .xsmall()
                                        .disabled(is_pending)
                                        .icon(lucide_icon(IconName::Check, px(12.5), palette.ok))
                                        .label(if is_pending { "..." } else { "Approve" })
                                        .on_click(
                                            move |_, window, cx| {
                                                approve_handler(
                                                    approve_id.clone(),
                                                    pb::LearningStatus::Active,
                                                    window,
                                                    cx,
                                                );
                                            },
                                        ),
                                    )
                                    .child(
                                        Button::new(gpui::SharedString::from(format!(
                                            "dashboard-reject-learning:{id}"
                                        )))
                                        .debug_selector(move || {
                                            format!("dashboard-reject-learning:{id}")
                                        })
                                        .ghost()
                                        .xsmall()
                                        .disabled(is_pending)
                                        .icon(lucide_icon(IconName::X, px(12.5), palette.danger))
                                        .label("Reject")
                                        .on_click(
                                            move |_, window, cx| {
                                                reject_handler(
                                                    reject_id.clone(),
                                                    pb::LearningStatus::Rejected,
                                                    window,
                                                    cx,
                                                );
                                            },
                                        ),
                                    ),
                            ),
                    )
                    .when(!learning.content.trim().is_empty(), |el| {
                        el.child(
                            div()
                                .text_xs()
                                .text_color(palette.fg_muted)
                                .truncate()
                                .child(learning.content.trim().to_string()),
                        )
                    }),
            );
        }
    }

    let total_candidates = workspace.candidate_learning_count();

    v_flex()
        .id("dashboard-candidate-learnings")
        .w_full()
        .p(px(14.))
        .rounded(px(8.))
        .bg(palette.surface)
        .border_1()
        .border_color(palette.border)
        .gap(px(10.))
        .child(
            h_flex()
                .items_center()
                .justify_between()
                .child(
                    h_flex()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            div()
                                .text_sm()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(palette.fg)
                                .child("Candidate Learnings"),
                        )
                        .when(total_candidates > 0, |el| {
                            el.child(
                                div()
                                    .px(px(6.))
                                    .py(px(1.))
                                    .rounded(px(999.))
                                    .bg(palette.warn_bg)
                                    .font_family(MONO_FONT)
                                    .text_size(px(10.5))
                                    .text_color(palette.warn)
                                    .child(total_candidates.to_string()),
                            )
                        }),
                )
                .child(
                    Button::new("dashboard-view-all-learnings")
                        .ghost()
                        .xsmall()
                        .label("All Learnings")
                        .on_click({
                            let nav = Rc::clone(&handlers.on_navigate);
                            move |_, window, cx| nav(AppRoute::Learnings, window, cx)
                        }),
                ),
        )
        .child(triage_list)
        .into_any_element()
}

struct WorkersSummary<'a> {
    agents: i32,
    workers: i32,
    db_status: &'a str,
    inf_status: &'a str,
}

fn render_workers_pulse_card(
    workspace: &WorkspaceState,
    palette: GruvboxPalette,
    on_navigate: &NavigateHandler,
) -> AnyElement {
    let summary = match &workspace.health {
        Some(h) => WorkersSummary {
            agents: h.active_review_agents,
            workers: h.online_tutorial_workers,
            db_status: h.database_status.as_str(),
            inf_status: h.inference_status.as_str(),
        },
        None => WorkersSummary {
            agents: 0,
            workers: 0,
            db_status: "-",
            inf_status: "-",
        },
    };

    v_flex()
        .id("dashboard-workers-pulse")
        .w_full()
        .p(px(14.))
        .rounded(px(8.))
        .bg(palette.surface)
        .border_1()
        .border_color(palette.border)
        .gap(px(10.))
        .child(
            h_flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_sm()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(palette.fg)
                        .child("Live Workers & Health"),
                )
                .child(
                    Button::new("dashboard-open-jobs")
                        .ghost()
                        .xsmall()
                        .label("Jobs")
                        .on_click({
                            let nav = Rc::clone(on_navigate);
                            move |_, window, cx| nav(AppRoute::Jobs, window, cx)
                        }),
                ),
        )
        .child(
            h_flex()
                .gap(px(8.))
                .child(
                    v_flex()
                        .flex_1()
                        .p(px(8.))
                        .rounded(px(6.))
                        .bg(palette.surface_2)
                        .gap(px(2.))
                        .child(
                            div()
                                .text_size(px(10.5))
                                .text_color(palette.fg_subtle)
                                .child("Review Agents"),
                        )
                        .child(
                            div()
                                .font_family(MONO_FONT)
                                .text_sm()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(palette.fg)
                                .child(summary.agents.to_string()),
                        ),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .p(px(8.))
                        .rounded(px(6.))
                        .bg(palette.surface_2)
                        .gap(px(2.))
                        .child(
                            div()
                                .text_size(px(10.5))
                                .text_color(palette.fg_subtle)
                                .child("Tutorial Workers"),
                        )
                        .child(
                            div()
                                .font_family(MONO_FONT)
                                .text_sm()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(palette.fg)
                                .child(summary.workers.to_string()),
                        ),
                ),
        )
        .child(
            div()
                .font_family(MONO_FONT)
                .text_size(px(11.))
                .text_color(palette.fg_muted)
                .child(format!(
                    "DB: {} · Inference: {} · Run: {} · Pend: {}",
                    summary.db_status,
                    summary.inf_status,
                    workspace.jobs.running,
                    workspace.jobs.pending
                )),
        )
        .into_any_element()
}

fn render_activity_card(props: &DashboardProps<'_>, on_navigate: &NavigateHandler) -> AnyElement {
    let palette = props.palette;
    let workspace = props.workspace;
    let mut activity_rows = v_flex().gap(px(6.));

    if workspace.recent_activity.is_empty() {
        activity_rows = activity_rows.child(
            div()
                .p(px(10.))
                .rounded(px(6.))
                .bg(palette.surface_2)
                .text_xs()
                .text_color(palette.fg_muted)
                .child("No workspace events recorded yet."),
        );
    } else {
        for (idx, item) in workspace.recent_activity.iter().take(12).enumerate() {
            let route = route_for_activity(item);
            let nav = Rc::clone(on_navigate);
            let when = relative_time_label(item.occurred_at, props.now_epoch_secs);
            let subtitle = match (
                item.project.trim().is_empty(),
                item.detail.trim().is_empty(),
            ) {
                (false, false) => format!("{} · {}", item.project, item.detail),
                (false, true) => item.project.clone(),
                (true, false) => item.detail.clone(),
                (true, true) => item.action.clone(),
            };

            activity_rows = activity_rows.child(
                div()
                    .id(("dashboard-activity", idx))
                    .p(px(8.))
                    .rounded(px(6.))
                    .bg(palette.surface_2)
                    .cursor_pointer()
                    .hover(|s| s.bg(palette.surface_elevated))
                    .on_click(move |_, window, cx| nav(route.clone(), window, cx))
                    .child(
                        h_flex()
                            .items_start()
                            .justify_between()
                            .gap(px(8.))
                            .child(
                                h_flex()
                                    .items_start()
                                    .gap(px(8.))
                                    .flex_1()
                                    .min_w_0()
                                    .child(div().pt(px(2.)).child(lucide_icon(
                                        icon_for_activity(item.kind),
                                        px(13.5),
                                        palette.accent,
                                    )))
                                    .child(
                                        v_flex()
                                            .flex_1()
                                            .min_w_0()
                                            .gap(px(2.))
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_weight(gpui::FontWeight::MEDIUM)
                                                    .text_color(palette.fg)
                                                    .truncate()
                                                    .child(item.title.clone()),
                                            )
                                            .child(
                                                div()
                                                    .font_family(MONO_FONT)
                                                    .text_size(px(10.5))
                                                    .text_color(palette.fg_subtle)
                                                    .truncate()
                                                    .child(subtitle),
                                            ),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(palette.fg_subtle)
                                    .flex_shrink_0()
                                    .child(when),
                            ),
                    ),
            );
        }
    }

    v_flex()
        .id("dashboard-activity-feed")
        .w_full()
        .p(px(14.))
        .rounded(px(8.))
        .bg(palette.surface)
        .border_1()
        .border_color(palette.border)
        .gap(px(10.))
        .child(
            div()
                .text_sm()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(palette.fg)
                .child("Live Activity"),
        )
        .child(activity_rows)
        .into_any_element()
}

fn render_projects_section(
    workspace: &WorkspaceState,
    palette: GruvboxPalette,
    on_navigate: &NavigateHandler,
) -> AnyElement {
    let mut project_cards = h_flex().w_full().flex_wrap().gap(px(10.));
    for proj in workspace.projects.iter().take(12) {
        let project_name = proj.project.clone();
        let active_total = proj.open_reviews
            + proj.active_tutorials
            + proj.candidate_learnings
            + proj.active_jobs
            + proj.failed_jobs;
        let nav = Rc::clone(on_navigate);
        let click_name = project_name.clone();

        project_cards = project_cards.child(
            div()
                .id(gpui::SharedString::from(format!(
                    "dashboard-project:{project_name}"
                )))
                .min_w(px(250.))
                .flex_1()
                .p(px(12.))
                .rounded(px(8.))
                .bg(palette.surface)
                .border_1()
                .border_color(palette.border)
                .cursor_pointer()
                .hover(|s| {
                    s.bg(palette.surface_elevated)
                        .border_color(palette.border_strong)
                })
                .on_click(move |_, window, cx| {
                    nav(
                        AppRoute::Project {
                            name: click_name.clone(),
                        },
                        window,
                        cx,
                    )
                })
                .child(
                    v_flex()
                        .gap(px(8.))
                        .child(
                            h_flex()
                                .items_center()
                                .justify_between()
                                .gap(px(6.))
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap(px(7.))
                                        .min_w_0()
                                        .child(lucide_icon(
                                            IconName::FolderGit2,
                                            px(ICON_NAV),
                                            palette.accent,
                                        ))
                                        .child(
                                            div()
                                                .text_sm()
                                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                                .text_color(palette.fg)
                                                .truncate()
                                                .child(project_name),
                                        ),
                                )
                                .when(active_total > 0, |el| {
                                    el.child(
                                        div()
                                            .px(px(6.))
                                            .py(px(1.))
                                            .rounded(px(999.))
                                            .bg(palette.info_bg)
                                            .font_family(MONO_FONT)
                                            .text_size(px(10.5))
                                            .text_color(palette.info)
                                            .child(format!("{active_total} active")),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .font_family(MONO_FONT)
                                .text_size(px(11.))
                                .text_color(palette.fg_muted)
                                .child(format!(
                                    "{} rev · {} tut · {} jobs · {} fail",
                                    proj.open_reviews,
                                    proj.active_tutorials,
                                    proj.active_jobs,
                                    proj.failed_jobs
                                )),
                        )
                        .child(
                            div()
                                .font_family(MONO_FONT)
                                .text_size(px(11.))
                                .text_color(palette.fg_subtle)
                                .child(format!(
                                    "{} docs · {} notes · {} rules · {} bench",
                                    proj.documents,
                                    proj.notes,
                                    proj.active_learnings,
                                    proj.benchmarks
                                )),
                        ),
                ),
        );
    }

    v_flex()
        .id("dashboard-projects")
        .w_full()
        .gap(px(10.))
        .child(
            h_flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_sm()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(palette.fg)
                        .child("Projects"),
                )
                .child(
                    div()
                        .font_family(MONO_FONT)
                        .text_xs()
                        .text_color(palette.fg_subtle)
                        .child(format!("{} workspaces", workspace.projects.len())),
                ),
        )
        .when(workspace.projects.is_empty(), |el| {
            el.child(
                div()
                    .p(px(14.))
                    .rounded(px(8.))
                    .bg(palette.surface)
                    .border_1()
                    .border_color(palette.border)
                    .text_xs()
                    .text_color(palette.fg_muted)
                    .child("No projects synced yet."),
            )
        })
        .when(!workspace.projects.is_empty(), |el| el.child(project_cards))
        .into_any_element()
}

/// Renders the actionable, stream-driven Dashboard view with zero manual refresh controls.
pub fn render_dashboard(props: DashboardProps<'_>, handlers: DashboardHandlers) -> AnyElement {
    if let Some(gate) = render_connection_gate(&props, &handlers.on_navigate) {
        return gate;
    }

    let palette = props.palette;
    let workspace = props.workspace;
    let reconnect_banner = match (props.connection_state, &workspace.stream_status) {
        (
            ConnectionState::Reconnecting {
                attempt,
                last_error,
            },
            _,
        )
        | (
            _,
            WorkspaceStreamStatus::Reconnecting {
                attempt,
                last_error,
            },
        ) => Some(ReconnectBanner {
            attempt: *attempt,
            last_error: last_error.clone(),
        }),
        _ => None,
    };

    let header = render_dashboard_header(workspace, palette, Rc::clone(&handlers.on_open_search));
    let kpi_strip = render_kpi_strip(&props, &handlers);
    let left_col = v_flex()
        .flex_1()
        .min_w(px(360.))
        .gap(px(16.))
        .child(render_needs_attention_card(&props, &handlers.on_navigate))
        .child(render_candidate_learnings_card(&props, &handlers));
    let right_col = v_flex()
        .flex_1()
        .min_w(px(280.))
        .max_w(px(380.))
        .gap(px(16.))
        .child(render_workers_pulse_card(
            workspace,
            palette,
            &handlers.on_navigate,
        ))
        .child(render_activity_card(&props, &handlers.on_navigate));
    let projects_section = render_projects_section(workspace, palette, &handlers.on_navigate);
    let on_settings_banner = Rc::clone(&handlers.on_navigate);

    v_flex()
        .w_full()
        .max_w(px(1220.))
        .gap(px(16.))
        .when_some(reconnect_banner, |el, banner| {
            let on_settings = Rc::clone(&on_settings_banner);
            el.child(
                h_flex()
                    .p(px(10.))
                    .rounded(px(6.))
                    .bg(palette.warn_bg)
                    .border_1()
                    .border_color(palette.warn_border)
                    .items_center()
                    .justify_between()
                    .gap(px(10.))
                    .child(
                        div()
                            .text_xs()
                            .text_color(palette.warn)
                            .truncate()
                            .child(format!(
                                "Reconnecting (#{}): showing last live snapshot ({})",
                                banner.attempt, banner.last_error
                            )),
                    )
                    .child(
                        Button::new("dashboard-reconnect-settings")
                            .outline()
                            .xsmall()
                            .label("Settings")
                            .on_click(move |_, window, cx| {
                                on_settings(AppRoute::Settings, window, cx)
                            }),
                    ),
            )
        })
        .child(header)
        .child(kpi_strip)
        .child(
            h_flex()
                .w_full()
                .flex_wrap()
                .items_start()
                .gap(px(16.))
                .child(left_col)
                .child(right_col),
        )
        .child(projects_section)
        .into_any_element()
}

/// Renders a live project overview driven by `WorkspaceStore` data for `AppRoute::Project`.
pub fn render_project_overview(
    name: &str,
    workspace: &WorkspaceState,
    now_epoch_secs: i64,
    palette: GruvboxPalette,
    on_navigate: NavigateHandler,
) -> AnyElement {
    let summary = workspace
        .project_summary(name)
        .cloned()
        .unwrap_or(WorkspaceProjectItem {
            project: name.to_string(),
            ..Default::default()
        });
    let project_reviews: Vec<&ReviewSummary> = workspace
        .reviews
        .iter()
        .filter(|r| r.review.project == name)
        .collect();
    let project_tutorials_count = workspace
        .tutorials
        .iter()
        .filter(|t| t.project == name)
        .count();
    let project_candidates_count = workspace
        .candidate_learnings
        .iter()
        .filter(|l| l.project == name)
        .count();

    let back_nav = Rc::clone(&on_navigate);

    v_flex()
        .w_full()
        .max_w(px(1080.))
        .gap(px(16.))
        .child(
            h_flex()
                .items_center()
                .justify_between()
                .child(
                    h_flex()
                        .items_center()
                        .gap(px(10.))
                        .child(lucide_icon(IconName::FolderGit2, px(20.), palette.accent))
                        .child(
                            v_flex()
                                .gap(px(2.))
                                .child(
                                    div()
                                        .text_xl()
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(palette.fg)
                                        .child(name.to_string()),
                                )
                                .child(
                                    div()
                                        .font_family(MONO_FONT)
                                        .text_xs()
                                        .text_color(palette.fg_muted)
                                        .child(format!(
                                            "{} docs · {} notes · {} active rules · {} benchmarks",
                                            summary.documents,
                                            summary.notes,
                                            summary.active_learnings,
                                            summary.benchmarks
                                        )),
                                ),
                        ),
                )
                .child(
                    Button::new("project-back-dashboard")
                        .outline()
                        .small()
                        .icon(lucide_icon(
                            IconName::ArrowLeft,
                            px(ICON_TOOLBAR),
                            palette.fg_muted,
                        ))
                        .label("Dashboard")
                        .on_click(move |_, window, cx| back_nav(AppRoute::Home, window, cx)),
                ),
        )
        .child(
            h_flex()
                .gap(px(10.))
                .flex_wrap()
                .child(kpi_card(
                    KpiCardSpec {
                        id: "proj-kpi-reviews",
                        icon: IconName::GitPullRequest,
                        accent: palette.info,
                        title: "Open Reviews",
                        value: summary.open_reviews.to_string(),
                        subtitle: format!("{} in live cache", project_reviews.len()),
                        palette,
                    },
                    {
                        let nav = Rc::clone(&on_navigate);
                        move |window, cx| nav(AppRoute::Reviews, window, cx)
                    },
                ))
                .child(kpi_card(
                    KpiCardSpec {
                        id: "proj-kpi-tutorials",
                        icon: IconName::BookOpen,
                        accent: palette.aqua,
                        title: "Active Tutorials",
                        value: summary.active_tutorials.to_string(),
                        subtitle: format!("{project_tutorials_count} active"),
                        palette,
                    },
                    {
                        let nav = Rc::clone(&on_navigate);
                        move |window, cx| nav(AppRoute::Tutorials, window, cx)
                    },
                ))
                .child(kpi_card(
                    KpiCardSpec {
                        id: "proj-kpi-candidates",
                        icon: IconName::Sparkles,
                        accent: palette.warn,
                        title: "Candidate Rules",
                        value: summary.candidate_learnings.to_string(),
                        subtitle: format!("{project_candidates_count} queued"),
                        palette,
                    },
                    {
                        let nav = Rc::clone(&on_navigate);
                        move |window, cx| nav(AppRoute::Learnings, window, cx)
                    },
                ))
                .child(kpi_card(
                    KpiCardSpec {
                        id: "proj-kpi-jobs",
                        icon: IconName::Activity,
                        accent: if summary.failed_jobs > 0 {
                            palette.danger
                        } else {
                            palette.ok
                        },
                        title: "Jobs",
                        value: summary.active_jobs.to_string(),
                        subtitle: format!("{} failed", summary.failed_jobs),
                        palette,
                    },
                    {
                        let nav = Rc::clone(&on_navigate);
                        move |window, cx| nav(AppRoute::Jobs, window, cx)
                    },
                )),
        )
        .child(
            v_flex()
                .p(px(14.))
                .rounded(px(8.))
                .bg(palette.surface)
                .border_1()
                .border_color(palette.border)
                .gap(px(8.))
                .child(
                    div()
                        .text_sm()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(palette.fg)
                        .child("Project Reviews"),
                )
                .when(project_reviews.is_empty(), |el| {
                    el.child(
                        div()
                            .text_xs()
                            .text_color(palette.fg_muted)
                            .child("No active reviews for this project."),
                    )
                })
                .children(project_reviews.into_iter().map(|summary| {
                    render_review_attention_row(
                        summary,
                        now_epoch_secs,
                        palette,
                        Rc::clone(&on_navigate),
                    )
                })),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn activity(
        kind: pb::WorkspaceActivityKind,
        target_id: &str,
        project: &str,
    ) -> WorkspaceActivityEntry {
        WorkspaceActivityEntry {
            seq: 0,
            kind,
            action: String::new(),
            project: project.to_string(),
            title: String::new(),
            detail: String::new(),
            target_id: target_id.to_string(),
            occurred_at: Some(0),
        }
    }

    struct ActivityRouteCase {
        entry: WorkspaceActivityEntry,
        expected: AppRoute,
    }

    struct LearningCategoryCase {
        category: pb::LearningCategory,
        expected: &'static str,
    }

    #[test]
    fn route_for_activity_maps_all_kinds_and_fallbacks() {
        let cases = [
            ActivityRouteCase {
                entry: activity(pb::WorkspaceActivityKind::Review, "rev-1", "krakozhia"),
                expected: AppRoute::ReviewDetail {
                    id: "rev-1".to_string(),
                },
            },
            ActivityRouteCase {
                entry: activity(pb::WorkspaceActivityKind::Audit, "rev-2", "krakozhia"),
                expected: AppRoute::ReviewDetail {
                    id: "rev-2".to_string(),
                },
            },
            ActivityRouteCase {
                entry: activity(pb::WorkspaceActivityKind::Tutorial, "tut-1", "krakozhia"),
                expected: AppRoute::TutorialDetail {
                    id: "tut-1".to_string(),
                },
            },
            ActivityRouteCase {
                entry: activity(pb::WorkspaceActivityKind::Document, "doc-1", "krakozhia"),
                expected: AppRoute::Document {
                    id: "doc-1".to_string(),
                },
            },
            ActivityRouteCase {
                entry: activity(pb::WorkspaceActivityKind::Note, "note-1", "krakozhia"),
                expected: AppRoute::Note {
                    id: "note-1".to_string(),
                },
            },
            ActivityRouteCase {
                entry: activity(pb::WorkspaceActivityKind::Learning, "l-1", "krakozhia"),
                expected: AppRoute::Learnings,
            },
            ActivityRouteCase {
                entry: activity(pb::WorkspaceActivityKind::Resource, "r-1", "krakozhia"),
                expected: AppRoute::Resources,
            },
            ActivityRouteCase {
                entry: activity(pb::WorkspaceActivityKind::Job, "j-1", "krakozhia"),
                expected: AppRoute::Jobs,
            },
            ActivityRouteCase {
                entry: activity(pb::WorkspaceActivityKind::Review, "", "krakozhia"),
                expected: AppRoute::Project {
                    name: "krakozhia".to_string(),
                },
            },
            ActivityRouteCase {
                entry: activity(pb::WorkspaceActivityKind::Unspecified, "", " "),
                expected: AppRoute::Home,
            },
        ];

        for case in cases {
            assert_eq!(route_for_activity(&case.entry), case.expected);
        }
    }

    #[test]
    fn learning_category_label_maps_every_variant() {
        let cases = [
            LearningCategoryCase {
                category: pb::LearningCategory::Style,
                expected: "style",
            },
            LearningCategoryCase {
                category: pb::LearningCategory::Discussion,
                expected: "discussion",
            },
            LearningCategoryCase {
                category: pb::LearningCategory::Workflow,
                expected: "workflow",
            },
            LearningCategoryCase {
                category: pb::LearningCategory::Engineering,
                expected: "engineering",
            },
            LearningCategoryCase {
                category: pb::LearningCategory::Communication,
                expected: "communication",
            },
            LearningCategoryCase {
                category: pb::LearningCategory::Unspecified,
                expected: "general",
            },
        ];

        for case in cases {
            assert_eq!(learning_category_label(case.category), case.expected);
        }
    }
}
