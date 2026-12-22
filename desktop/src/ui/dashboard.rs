use std::collections::HashSet;
use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, Hsla, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, px,
};
use gpui_component::{h_flex, v_flex};
use gpui_kit_assets::IconName;

use crate::api::{
    ConnectionState, KnowledgeRecordKind, ReviewSummary, is_blocking_audit_status,
    relative_time_label,
};
use crate::assets::{ICON_MICRO, ICON_NAV, ICON_ROW, lucide_icon};
use crate::pb;
use crate::state::{AppRoute, WorkspaceActivityEntry, WorkspaceState, WorkspaceStreamStatus};
use crate::theme::{MONO_FONT, ThemePalette, ToneStyle};

use super::kit::{
    ActionButtonSpec, ActionSize, ActionVariant, Metrics, StatTileSpec, action_button,
    grouped_card, neutral_badge, pane_header, section_header, stat_tile, status_pill, surface_card,
    tone_badge,
};
use super::knowledge::{job_status_style, learning_category_label, route_for_record_link};
use super::rail::{NavigateHandler, ToggleHandler};
use super::review::badges::audit_status_style;
use super::tutorial::tutorial_status_style;

pub(crate) const DASH_COL_DIFF_ADD_W: f32 = 56.0;
pub(crate) const DASH_COL_DIFF_DEL_W: f32 = 52.0;
pub(crate) const DASH_COL_COUNTER_PILL_W: f32 = 56.0;
pub(crate) const DASH_COL_STEPS_W: f32 = 104.0;

/// Callback invoked when triaging a candidate learning inline (`Active` or `Rejected`).
pub type LearningTriageHandler = Rc<dyn Fn(String, pb::LearningStatus, &mut Window, &mut App)>;

/// Input data required to render the real-time Dashboard view (`AppRoute::Home`).
pub struct DashboardProps<'a> {
    pub grpc_url: &'a str,
    pub connection_state: &'a ConnectionState,
    pub workspace: &'a WorkspaceState,
    pub pending_learning_ids: &'a HashSet<String>,
    pub now_epoch_secs: i64,
    pub palette: ThemePalette,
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
        pb::WorkspaceActivityKind::Document
            if entry.action == "instructions.saved" || target == "AGENTS.md" =>
        {
            AppRoute::Instructions
        }
        pb::WorkspaceActivityKind::Document if !target.is_empty() && entry.action != "deleted" => {
            AppRoute::Document {
                id: target.to_string(),
            }
        }
        pb::WorkspaceActivityKind::Note if !target.is_empty() => AppRoute::Note {
            id: target.to_string(),
        },
        pb::WorkspaceActivityKind::Learning => AppRoute::Learnings,
        pb::WorkspaceActivityKind::Resource => AppRoute::Resources,
        pb::WorkspaceActivityKind::Job => AppRoute::Jobs,
        pb::WorkspaceActivityKind::Github if !target.is_empty() && target.contains('#') => {
            AppRoute::GitHubItem {
                id: target.to_string(),
            }
        }
        pb::WorkspaceActivityKind::Github => AppRoute::GitHub,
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
        pb::WorkspaceActivityKind::Github => IconName::GitPullRequest,
        pb::WorkspaceActivityKind::Unspecified => IconName::Layers,
    }
}

struct EmptyStateCardSpec<'a> {
    title: &'a str,
    subtitle: &'a str,
    detail: &'a str,
    badge: &'a str,
    badge_tone: ToneStyle,
    action_id: &'static str,
    action_label: &'static str,
}

fn empty_state_card(
    spec: EmptyStateCardSpec<'_>,
    palette: ThemePalette,
    on_action: impl Fn(&mut Window, &mut App) + 'static,
) -> AnyElement {
    surface_card(palette)
        .p(px(20.))
        .child(
            v_flex()
                .w_full()
                .min_w_0()
                .gap(px(12.))
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .child(
                            div()
                                .min_w_0()
                                .text_size(px(Metrics::TYPE_DISPLAY))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(palette.fg)
                                .child(spec.title.to_string()),
                        )
                        .child(tone_badge(spec.badge.to_string(), spec.badge_tone)),
                )
                .child(
                    div()
                        .text_size(px(Metrics::TYPE_UI))
                        .text_color(palette.fg_muted)
                        .child(spec.subtitle.to_string()),
                )
                .child(
                    div()
                        .p(px(12.))
                        .rounded(px(Metrics::RADIUS_MD))
                        .bg(palette.surface_2)
                        .border_1()
                        .border_color(palette.border_subtle)
                        .font_family(MONO_FONT)
                        .text_size(px(Metrics::TYPE_DESC))
                        .text_color(palette.fg)
                        .child(spec.detail.to_string()),
                )
                .child(h_flex().child(action_button(
                    ActionButtonSpec {
                        id: spec.action_id.into(),
                        label: Some(spec.action_label.into()),
                        icon: Some(IconName::Settings),
                        variant: ActionVariant::Primary,
                        size: ActionSize::Standard,
                        disabled: false,
                        tooltip: None,
                        palette,
                    },
                    on_action,
                ))),
        )
        .into_any_element()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ReviewAttentionColumnLayout {
    show_open_comments: bool,
    show_unfixed_findings: bool,
}

impl ReviewAttentionColumnLayout {
    fn from_reviews(reviews: &[&ReviewSummary]) -> Self {
        Self {
            show_open_comments: reviews.iter().any(|r| r.open_comment_count > 0),
            show_unfixed_findings: reviews.iter().any(|r| {
                r.audit_summary
                    .as_ref()
                    .is_some_and(|a| (a.confirmed_count - a.fixed_count) > 0)
            }),
        }
    }
}

fn render_review_attention_row(
    summary: &ReviewSummary,
    layout: ReviewAttentionColumnLayout,
    now_epoch_secs: i64,
    palette: ThemePalette,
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
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .px(px(14.))
        .py(px(10.))
        .cursor_pointer()
        .hover(move |s| s.bg(palette.hover))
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
                .w_full()
                .min_w_0()
                .flex_wrap()
                .items_start()
                .justify_between()
                .gap(px(10.))
                .child(
                    h_flex()
                        .items_start()
                        .gap(px(10.))
                        .flex_1()
                        .min_w(px(180.))
                        .max_w_full()
                        .child(div().pt(px(2.)).flex_shrink_0().child(lucide_icon(
                            status_style.icon,
                            px(ICON_ROW),
                            status_style.color,
                        )))
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap(px(4.))
                                .child(
                                    div()
                                        .text_size(px(Metrics::TYPE_UI))
                                        .font_weight(gpui::FontWeight::MEDIUM)
                                        .text_color(palette.fg)
                                        .truncate()
                                        .child(title),
                                )
                                .child(
                                    h_flex()
                                        .w_full()
                                        .min_w_0()
                                        .items_center()
                                        .gap(px(6.))
                                        .flex_wrap()
                                        .when(!summary.review.project.is_empty(), |el| {
                                            el.child(neutral_badge(
                                                summary.review.project.clone(),
                                                palette,
                                            ))
                                        })
                                        .when(!summary.review.branch.is_empty(), |el| {
                                            el.child(
                                                div()
                                                    .min_w_0()
                                                    .font_family(MONO_FONT)
                                                    .text_size(px(Metrics::TYPE_META))
                                                    .text_color(palette.fg_subtle)
                                                    .truncate()
                                                    .child(summary.review.branch.clone()),
                                            )
                                        })
                                        .child(
                                            div()
                                                .text_size(px(Metrics::TYPE_META))
                                                .text_color(status_style.color)
                                                .child(status_style.label),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(Metrics::TYPE_META))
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
                                .text_size(px(Metrics::TYPE_META))
                                .child(
                                    div()
                                        .min_w(px(DASH_COL_DIFF_ADD_W))
                                        .flex_shrink_0()
                                        .text_right()
                                        .whitespace_nowrap()
                                        .text_color(palette.ok)
                                        .child(format!("+{}", summary.added_lines)),
                                )
                                .child(
                                    div()
                                        .min_w(px(DASH_COL_DIFF_DEL_W))
                                        .flex_shrink_0()
                                        .text_right()
                                        .whitespace_nowrap()
                                        .text_color(palette.danger)
                                        .child(format!("-{}", summary.deleted_lines)),
                                ),
                        )
                        .when(layout.show_open_comments, |el| {
                            el.child(if summary.open_comment_count > 0 {
                                h_flex()
                                    .min_w(px(DASH_COL_COUNTER_PILL_W))
                                    .flex_shrink_0()
                                    .justify_center()
                                    .items_center()
                                    .gap(px(4.))
                                    .px(px(6.))
                                    .py(px(2.))
                                    .rounded(px(Metrics::RADIUS_SM))
                                    .bg(palette.warn_bg)
                                    .border_1()
                                    .border_color(palette.warn_border)
                                    .child(lucide_icon(
                                        IconName::MessageSquare,
                                        px(ICON_MICRO),
                                        palette.warn,
                                    ))
                                    .child(
                                        div()
                                            .text_size(px(Metrics::TYPE_META))
                                            .font_weight(gpui::FontWeight::MEDIUM)
                                            .text_color(palette.warn)
                                            .child(summary.open_comment_count.to_string()),
                                    )
                                    .into_any_element()
                            } else {
                                div()
                                    .w(px(DASH_COL_COUNTER_PILL_W))
                                    .flex_shrink_0()
                                    .into_any_element()
                            })
                        })
                        .when(layout.show_unfixed_findings, |el| {
                            el.child(if unfixed_findings > 0 {
                                h_flex()
                                    .min_w(px(DASH_COL_COUNTER_PILL_W))
                                    .flex_shrink_0()
                                    .justify_center()
                                    .items_center()
                                    .gap(px(4.))
                                    .px(px(6.))
                                    .py(px(2.))
                                    .rounded(px(Metrics::RADIUS_SM))
                                    .bg(palette.danger_bg)
                                    .border_1()
                                    .border_color(palette.danger_border)
                                    .child(lucide_icon(
                                        IconName::ShieldAlert,
                                        px(ICON_MICRO),
                                        palette.danger,
                                    ))
                                    .child(
                                        div()
                                            .text_size(px(Metrics::TYPE_META))
                                            .font_weight(gpui::FontWeight::MEDIUM)
                                            .text_color(palette.danger)
                                            .child(unfixed_findings.to_string()),
                                    )
                                    .into_any_element()
                            } else {
                                div()
                                    .w(px(DASH_COL_COUNTER_PILL_W))
                                    .flex_shrink_0()
                                    .into_any_element()
                            })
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
            badge: "Setup needed",
            badge_tone: ToneStyle {
                fg: palette.warn,
                bg: palette.warn_bg,
                border: palette.warn_border,
            },
            action_id: "disconnected-open-settings",
            action_label: "Open settings",
        })),
        ConnectionState::Failed(err) => Some(card(EmptyStateCardSpec {
            title: "Connection failed",
            subtitle: props.grpc_url,
            detail: err,
            badge: "Error",
            badge_tone: ToneStyle {
                fg: palette.danger,
                bg: palette.danger_bg,
                border: palette.danger_border,
            },
            action_id: "failed-open-settings",
            action_label: "Open settings",
        })),
        ConnectionState::Reconnecting {
            attempt,
            last_error,
        } if !props.workspace.has_snapshot => Some(card(EmptyStateCardSpec {
            title: &format!("Reconnecting (attempt #{attempt})"),
            subtitle: props.grpc_url,
            detail: last_error,
            badge: "Backoff",
            badge_tone: ToneStyle {
                fg: palette.warn,
                bg: palette.warn_bg,
                border: palette.warn_border,
            },
            action_id: "reconnect-open-settings",
            action_label: "Check connection settings",
        })),
        ConnectionState::Connecting if !props.workspace.has_snapshot => {
            Some(card(EmptyStateCardSpec {
                title: "Connecting to Krakozhia",
                subtitle: &format!("Dialing {}", props.grpc_url),
                detail: "Waiting for initial WorkspaceService.WatchWorkspace snapshot...",
                badge: "Connecting",
                badge_tone: ToneStyle {
                    fg: palette.info,
                    bg: palette.info_bg,
                    border: palette.info_border,
                },
                action_id: "connecting-open-settings",
                action_label: "Settings",
            }))
        }
        _ => None,
    }
}

fn stream_badge(status: &WorkspaceStreamStatus, palette: ThemePalette) -> StreamBadge {
    match status {
        WorkspaceStreamStatus::Live { last_seq } => StreamBadge {
            dot: palette.ok,
            label: format!("Live · seq #{last_seq}"),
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
    palette: ThemePalette,
    on_open_search: ToggleHandler,
) -> AnyElement {
    let open_reviews = workspace.open_review_count();
    let cand_count = workspace.candidate_learning_count();
    let active_tutorials = workspace.active_tutorial_count();
    let active_jobs = workspace.active_job_count();
    let badge = stream_badge(&workspace.stream_status, palette);

    let right_actions = h_flex()
        .items_center()
        .gap(px(8.))
        .child(status_pill(badge.dot, badge.label, palette))
        .child(action_button(
            ActionButtonSpec {
                id: "dashboard-open-search".into(),
                label: Some("Search".into()),
                icon: Some(IconName::Search),
                variant: ActionVariant::Secondary,
                size: ActionSize::Standard,
                disabled: false,
                tooltip: Some("Open command search (⌘K)".into()),
                palette,
            },
            move |window, cx| on_open_search(window, cx),
        ))
        .into_any_element();

    pane_header(
        "Dashboard",
        Some(
            format!(
                "{open_reviews} open reviews · {cand_count} candidates · {active_tutorials} tutorials · {active_jobs} active jobs"
            )
            .into(),
        ),
        None,
        Some(right_actions),
        palette,
    )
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
        .min_w_0()
        .gap(px(12.))
        .flex_wrap()
        .child(stat_tile(
            StatTileSpec {
                id: "dashboard-kpi-reviews",
                icon: IconName::GitPullRequest,
                accent: palette.info,
                title: "Open reviews".into(),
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
        .child(stat_tile(
            StatTileSpec {
                id: "dashboard-kpi-learnings",
                icon: IconName::Sparkles,
                accent: palette.warn,
                title: "Candidate learnings".into(),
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
        .child(stat_tile(
            StatTileSpec {
                id: "dashboard-kpi-tutorials",
                icon: IconName::BookOpen,
                accent: palette.aqua,
                title: "Active tutorials".into(),
                value: active_tutorials.to_string(),
                subtitle: "PR walkthroughs".to_string(),
                palette,
            },
            {
                let nav = Rc::clone(&handlers.on_navigate);
                move |window, cx| nav(AppRoute::Tutorials, window, cx)
            },
        ))
        .child(stat_tile(
            StatTileSpec {
                id: "dashboard-kpi-jobs",
                icon: IconName::Activity,
                accent: if failed_jobs > 0 {
                    palette.danger
                } else {
                    palette.info
                },
                title: "Enrichment queue".into(),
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
        .child(stat_tile(
            StatTileSpec {
                id: "dashboard-kpi-kb",
                icon: IconName::Database,
                accent: palette.ok,
                title: "Knowledge base".into(),
                value: format!("{docs_count}d · {notes_count}n"),
                subtitle: format!("{learnings_count} active rules · {resources_count} refs"),
                palette,
            },
            move |window, cx| on_open_search_kpi(window, cx),
        ))
        .into_any_element()
}

fn render_failed_jobs_banner(
    workspace: &WorkspaceState,
    palette: ThemePalette,
    on_navigate: &NavigateHandler,
) -> Option<AnyElement> {
    let failed_jobs = workspace.failed_job_count();
    if failed_jobs == 0 {
        return None;
    }
    let on_jobs = Rc::clone(on_navigate);
    Some(
        div()
            .id("dashboard-failed-jobs-alert")
            .w_full()
            .min_w_0()
            .overflow_hidden()
            .px(px(14.))
            .py(px(10.))
            .rounded(px(Metrics::RADIUS_LG))
            .bg(palette.danger_bg)
            .border_1()
            .border_color(palette.danger_border)
            .cursor_pointer()
            .hover(move |s| s.bg(palette.danger_bg.opacity(0.85)))
            .on_click(move |_, window, cx| on_jobs(AppRoute::Jobs, window, cx))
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
                            .min_w_0()
                            .items_center()
                            .gap(px(8.))
                            .child(div().flex_shrink_0().child(lucide_icon(
                                IconName::TriangleAlert,
                                px(ICON_ROW),
                                palette.danger,
                            )))
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(Metrics::TYPE_DESC))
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
                            .flex_shrink_0()
                            .whitespace_nowrap()
                            .text_size(px(Metrics::TYPE_DESC))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(palette.danger)
                            .child("Inspect jobs"),
                    ),
            )
            .into_any_element(),
    )
}

fn render_needs_attention_card(
    props: &DashboardProps<'_>,
    on_navigate: &NavigateHandler,
) -> AnyElement {
    let palette = props.palette;
    let attention_reviews = props.workspace.attention_reviews();
    let review_count = attention_reviews.len();

    let visible_reviews: Vec<&ReviewSummary> = attention_reviews.into_iter().take(8).collect();
    let review_layout = ReviewAttentionColumnLayout::from_reviews(&visible_reviews);
    let rows: Vec<AnyElement> = visible_reviews
        .into_iter()
        .map(|summary| {
            render_review_attention_row(
                summary,
                review_layout,
                props.now_epoch_secs,
                palette,
                Rc::clone(on_navigate),
            )
        })
        .collect();

    let body = if rows.is_empty() {
        surface_card(palette)
            .px(px(14.))
            .py(px(12.))
            .child(
                h_flex()
                    .items_center()
                    .gap(px(8.))
                    .child(lucide_icon(IconName::CircleCheck, px(ICON_ROW), palette.ok))
                    .child(
                        div()
                            .text_size(px(Metrics::TYPE_DESC))
                            .text_color(palette.fg_muted)
                            .child("No reviews waiting for attention."),
                    ),
            )
            .into_any_element()
    } else {
        grouped_card(rows, palette)
    };

    let trailing = h_flex()
        .items_center()
        .gap(px(8.))
        .when(review_count > 0, |el| {
            el.child(tone_badge(
                review_count.to_string(),
                ToneStyle {
                    bg: palette.info_bg,
                    border: palette.info_border,
                    fg: palette.info,
                },
            ))
        })
        .child(action_button(
            ActionButtonSpec {
                id: "dashboard-view-all-reviews".into(),
                label: Some("All reviews".into()),
                icon: None,
                variant: ActionVariant::Ghost,
                size: ActionSize::Row,
                disabled: false,
                tooltip: None,
                palette,
            },
            {
                let nav = Rc::clone(on_navigate);
                move |window, cx| nav(AppRoute::Reviews, window, cx)
            },
        ))
        .into_any_element();

    v_flex()
        .id("dashboard-needs-attention")
        .w_full()
        .min_w_0()
        .gap(px(Metrics::LABEL_GAP))
        .child(section_header(
            "Reviews needing attention",
            Some(trailing),
            palette,
        ))
        .child(body)
        .into_any_element()
}

fn render_active_tutorials_card(
    props: &DashboardProps<'_>,
    on_navigate: &NavigateHandler,
) -> AnyElement {
    let palette = props.palette;
    let tutorials = &props.workspace.tutorials;
    let total_tutorials = tutorials.len();

    let rows: Vec<AnyElement> = tutorials
        .iter()
        .take(6)
        .map(|tutorial| {
            let id = tutorial.id.clone();
            let title = if tutorial.title.trim().is_empty() {
                id.clone()
            } else {
                tutorial.title.clone()
            };
            let on_tut = Rc::clone(on_navigate);
            let tut_id = id.clone();
            let show_meta = !tutorial.project.trim().is_empty()
                || tutorial.status != pb::TutorialStatus::Ready
                || tutorial.updated_at.is_some();
            let st_style = tutorial_status_style(tutorial.status, palette);
            let updated_label = relative_time_label(tutorial.updated_at, props.now_epoch_secs);

            div()
                .id(gpui::SharedString::from(format!("dashboard-tutorial:{id}")))
                .w_full()
                .min_w_0()
                .overflow_hidden()
                .px(px(14.))
                .py(px(10.))
                .cursor_pointer()
                .hover(move |s| s.bg(palette.hover))
                .on_click(move |_, window, cx| {
                    on_tut(AppRoute::TutorialDetail { id: tut_id.clone() }, window, cx)
                })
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
                                .items_start()
                                .gap(px(10.))
                                .min_w_0()
                                .child(div().pt(px(2.)).flex_shrink_0().child(lucide_icon(
                                    IconName::BookOpen,
                                    px(ICON_ROW),
                                    palette.aqua,
                                )))
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .gap(px(4.))
                                        .child(
                                            div()
                                                .min_w_0()
                                                .text_size(px(Metrics::TYPE_UI))
                                                .font_weight(gpui::FontWeight::MEDIUM)
                                                .text_color(palette.fg)
                                                .truncate()
                                                .child(title),
                                        )
                                        .when(show_meta, |el| {
                                            el.child(
                                                h_flex()
                                                    .w_full()
                                                    .min_w_0()
                                                    .items_center()
                                                    .gap(px(6.))
                                                    .flex_wrap()
                                                    .when(
                                                        !tutorial.project.trim().is_empty(),
                                                        |meta| {
                                                            meta.child(neutral_badge(
                                                                tutorial.project.clone(),
                                                                palette,
                                                            ))
                                                        },
                                                    )
                                                    .when(
                                                        tutorial.status
                                                            != pb::TutorialStatus::Ready,
                                                        |meta| {
                                                            meta.child(
                                                                div()
                                                                    .text_size(px(
                                                                        Metrics::TYPE_META,
                                                                    ))
                                                                    .text_color(st_style.fg)
                                                                    .child(st_style.label),
                                                            )
                                                        },
                                                    )
                                                    .when(tutorial.updated_at.is_some(), |meta| {
                                                        meta.child(
                                                            div()
                                                                .text_size(px(Metrics::TYPE_META))
                                                                .text_color(palette.fg_subtle)
                                                                .child(updated_label),
                                                        )
                                                    }),
                                            )
                                        }),
                                ),
                        )
                        .child(
                            neutral_badge(
                                format!(
                                    "{}/{} steps",
                                    tutorial.completed_step_count, tutorial.step_count
                                ),
                                palette,
                            )
                            .w(px(DASH_COL_STEPS_W))
                            .justify_center()
                            .font_family(MONO_FONT),
                        ),
                )
                .into_any_element()
        })
        .collect();

    let body = if rows.is_empty() {
        surface_card(palette)
            .px(px(14.))
            .py(px(12.))
            .child(
                h_flex()
                    .items_center()
                    .gap(px(8.))
                    .child(lucide_icon(
                        IconName::BookOpen,
                        px(ICON_ROW),
                        palette.fg_subtle,
                    ))
                    .child(
                        div()
                            .text_size(px(Metrics::TYPE_DESC))
                            .text_color(palette.fg_muted)
                            .child("No active tutorials."),
                    ),
            )
            .into_any_element()
    } else {
        grouped_card(rows, palette)
    };

    let trailing = h_flex()
        .items_center()
        .gap(px(8.))
        .when(total_tutorials > 0, |el| {
            el.child(tone_badge(
                total_tutorials.to_string(),
                ToneStyle {
                    bg: palette.info_bg,
                    border: palette.info_border,
                    fg: palette.info,
                },
            ))
        })
        .child(action_button(
            ActionButtonSpec {
                id: "dashboard-view-all-tutorials".into(),
                label: Some("All tutorials".into()),
                icon: None,
                variant: ActionVariant::Ghost,
                size: ActionSize::Row,
                disabled: false,
                tooltip: None,
                palette,
            },
            {
                let nav = Rc::clone(on_navigate);
                move |window, cx| nav(AppRoute::Tutorials, window, cx)
            },
        ))
        .into_any_element();

    v_flex()
        .id("dashboard-active-tutorials")
        .w_full()
        .min_w_0()
        .gap(px(Metrics::LABEL_GAP))
        .child(section_header("Active tutorials", Some(trailing), palette))
        .child(body)
        .into_any_element()
}

fn render_candidate_learnings_card(
    props: &DashboardProps<'_>,
    handlers: &DashboardHandlers,
) -> AnyElement {
    let palette = props.palette;
    let workspace = props.workspace;
    let mut rows: Vec<AnyElement> = Vec::new();

    for learning in workspace.candidate_learnings.iter().take(5) {
        let id = learning.id.clone();
        let is_pending = props.pending_learning_ids.contains(&id);
        let primary_lang = learning.languages.first().cloned().unwrap_or_default();
        let category = learning_category_label(learning.category);

        let approve_handler = Rc::clone(&handlers.on_triage_learning);
        let approve_id = id.clone();
        let reject_handler = Rc::clone(&handlers.on_triage_learning);
        let reject_id = id.clone();

        rows.push(
            v_flex()
                .id(gpui::SharedString::from(format!(
                    "dashboard-candidate:{id}"
                )))
                .w_full()
                .min_w_0()
                .overflow_hidden()
                .px(px(14.))
                .py(px(12.))
                .gap(px(6.))
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .flex_wrap()
                        .items_start()
                        .justify_between()
                        .gap(px(8.))
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap(px(4.))
                                .child(
                                    div()
                                        .text_size(px(Metrics::TYPE_UI))
                                        .font_weight(gpui::FontWeight::MEDIUM)
                                        .text_color(palette.fg)
                                        .truncate()
                                        .child(learning.title.clone()),
                                )
                                .child(
                                    h_flex()
                                        .w_full()
                                        .min_w_0()
                                        .items_center()
                                        .gap(px(6.))
                                        .flex_wrap()
                                        .when(!learning.project.is_empty(), |el| {
                                            el.child(neutral_badge(
                                                learning.project.clone(),
                                                palette,
                                            ))
                                        })
                                        .child(tone_badge(
                                            category,
                                            ToneStyle {
                                                bg: palette.warn_bg,
                                                border: palette.warn_border,
                                                fg: palette.warn,
                                            },
                                        ))
                                        .when(!primary_lang.is_empty(), |el| {
                                            el.child(neutral_badge(primary_lang, palette))
                                        }),
                                ),
                        )
                        .child(
                            h_flex()
                                .items_center()
                                .gap(px(6.))
                                .flex_shrink_0()
                                .child(action_button(
                                    ActionButtonSpec {
                                        id: format!("dashboard-approve-learning:{id}").into(),
                                        label: Some(
                                            if is_pending { "..." } else { "Approve" }.into(),
                                        ),
                                        icon: Some(IconName::Check),
                                        variant: ActionVariant::Secondary,
                                        size: ActionSize::Row,
                                        disabled: is_pending,
                                        tooltip: None,
                                        palette,
                                    },
                                    move |window, cx| {
                                        approve_handler(
                                            approve_id.clone(),
                                            pb::LearningStatus::Active,
                                            window,
                                            cx,
                                        );
                                    },
                                ))
                                .child(action_button(
                                    ActionButtonSpec {
                                        id: format!("dashboard-reject-learning:{id}").into(),
                                        label: Some("Reject".into()),
                                        icon: Some(IconName::X),
                                        variant: ActionVariant::Ghost,
                                        size: ActionSize::Row,
                                        disabled: is_pending,
                                        tooltip: None,
                                        palette,
                                    },
                                    move |window, cx| {
                                        reject_handler(
                                            reject_id.clone(),
                                            pb::LearningStatus::Rejected,
                                            window,
                                            cx,
                                        );
                                    },
                                )),
                        ),
                )
                .when(!learning.content.trim().is_empty(), |el| {
                    el.child(
                        div()
                            .w_full()
                            .min_w_0()
                            .text_size(px(Metrics::TYPE_DESC))
                            .text_color(palette.fg_muted)
                            .truncate()
                            .child(learning.content.trim().to_string()),
                    )
                })
                .into_any_element(),
        );
    }

    let body = if rows.is_empty() {
        surface_card(palette)
            .px(px(14.))
            .py(px(12.))
            .child(
                h_flex()
                    .items_center()
                    .gap(px(8.))
                    .child(lucide_icon(
                        IconName::Sparkles,
                        px(ICON_ROW),
                        palette.fg_subtle,
                    ))
                    .child(
                        div()
                            .text_size(px(Metrics::TYPE_DESC))
                            .text_color(palette.fg_muted)
                            .child("No candidate learnings awaiting triage."),
                    ),
            )
            .into_any_element()
    } else {
        grouped_card(rows, palette)
    };

    let total_candidates = workspace.candidate_learning_count();
    let trailing = h_flex()
        .items_center()
        .gap(px(8.))
        .when(total_candidates > 0, |el| {
            el.child(tone_badge(
                total_candidates.to_string(),
                ToneStyle {
                    bg: palette.warn_bg,
                    border: palette.warn_border,
                    fg: palette.warn,
                },
            ))
        })
        .child(action_button(
            ActionButtonSpec {
                id: "dashboard-view-all-learnings".into(),
                label: Some("All learnings".into()),
                icon: None,
                variant: ActionVariant::Ghost,
                size: ActionSize::Row,
                disabled: false,
                tooltip: None,
                palette,
            },
            {
                let nav = Rc::clone(&handlers.on_navigate);
                move |window, cx| nav(AppRoute::Learnings, window, cx)
            },
        ))
        .into_any_element();

    v_flex()
        .id("dashboard-candidate-learnings")
        .w_full()
        .min_w_0()
        .gap(px(Metrics::LABEL_GAP))
        .child(section_header(
            "Candidate learnings",
            Some(trailing),
            palette,
        ))
        .child(body)
        .into_any_element()
}

struct WorkersSummary<'a> {
    agents: i32,
    workers: i32,
    db_status: &'a str,
    inf_status: &'a str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ActiveWorkerTaskKind {
    ReviewAudit {
        review_id: String,
        status: pb::AuditStatus,
        done_reviewers: i32,
        total_reviewers: i32,
    },
    TutorialBuild {
        tutorial_id: String,
        status: pb::TutorialStatus,
    },
    EnrichmentJob {
        route: AppRoute,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ActiveWorkerTask {
    title: String,
    detail: String,
    kind: ActiveWorkerTaskKind,
}

struct WorkerTaskPresentation {
    icon: IconName,
    icon_color: Hsla,
    badge_label: &'static str,
    badge_tone: ToneStyle,
    progress: Option<String>,
    route: AppRoute,
}

fn join_non_empty(parts: Vec<String>) -> String {
    parts
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" · ")
}

fn collect_active_worker_tasks(workspace: &WorkspaceState) -> Vec<ActiveWorkerTask> {
    let mut tasks = Vec::new();

    for summary in &workspace.reviews {
        let Some(audit) = &summary.audit_summary else {
            continue;
        };
        if !is_blocking_audit_status(audit.status) {
            continue;
        }
        let title = if summary.review.title.trim().is_empty() {
            summary.review.id.clone()
        } else {
            summary.review.title.clone()
        };
        let rev_label = if audit.revision > 0 {
            format!("r{}", audit.revision)
        } else {
            String::new()
        };
        let detail = join_non_empty(vec![
            summary.review.project.clone(),
            rev_label,
            summary.review.branch.clone(),
        ]);
        tasks.push(ActiveWorkerTask {
            title,
            detail,
            kind: ActiveWorkerTaskKind::ReviewAudit {
                review_id: summary.review.id.clone(),
                status: audit.status,
                done_reviewers: audit.done_reviewers,
                total_reviewers: audit.total_reviewers,
            },
        });
    }

    for tutorial in &workspace.tutorials {
        if !matches!(
            tutorial.status,
            pb::TutorialStatus::Generating | pb::TutorialStatus::Requested
        ) {
            continue;
        }
        let title = if tutorial.title.trim().is_empty() {
            tutorial.id.clone()
        } else {
            tutorial.title.clone()
        };
        let detail = join_non_empty(vec![
            tutorial.project.clone(),
            tutorial.worker_id.clone(),
            tutorial.status_message.clone(),
        ]);
        tasks.push(ActiveWorkerTask {
            title,
            detail,
            kind: ActiveWorkerTaskKind::TutorialBuild {
                tutorial_id: tutorial.id.clone(),
                status: tutorial.status,
            },
        });
    }

    for job in workspace
        .jobs
        .jobs
        .iter()
        .filter(|j| j.status == pb::JobStatus::Running)
        .take(4)
    {
        let title = if job.target_kind.trim().is_empty() {
            job.target_id.clone()
        } else {
            format!("{}:{}", job.target_kind, job.target_id)
        };
        let target_kind = KnowledgeRecordKind::from_proto_str(&job.target_kind);
        let route = route_for_record_link(&target_kind, &job.target_id).unwrap_or(AppRoute::Jobs);
        let detail = join_non_empty(vec![
            job.job_type.clone(),
            job.project.clone(),
            job.lease_owner.clone(),
        ]);
        tasks.push(ActiveWorkerTask {
            title,
            detail,
            kind: ActiveWorkerTaskKind::EnrichmentJob { route },
        });
    }

    tasks
}

fn render_worker_task_row(
    idx: usize,
    task: ActiveWorkerTask,
    palette: ThemePalette,
    on_navigate: NavigateHandler,
) -> AnyElement {
    let presentation = match task.kind {
        ActiveWorkerTaskKind::ReviewAudit {
            review_id,
            status,
            done_reviewers,
            total_reviewers,
        } => {
            let st = audit_status_style(status, palette);
            let progress =
                (total_reviewers > 0).then(|| format!("{done_reviewers}/{total_reviewers}"));
            WorkerTaskPresentation {
                icon: IconName::ShieldCheck,
                icon_color: palette.ai,
                badge_label: st.label,
                badge_tone: st.into(),
                progress,
                route: AppRoute::ReviewDetail { id: review_id },
            }
        }
        ActiveWorkerTaskKind::TutorialBuild {
            tutorial_id,
            status,
        } => {
            let st = tutorial_status_style(status, palette);
            WorkerTaskPresentation {
                icon: IconName::BookOpen,
                icon_color: palette.aqua,
                badge_label: st.label,
                badge_tone: st.into(),
                progress: None,
                route: AppRoute::TutorialDetail { id: tutorial_id },
            }
        }
        ActiveWorkerTaskKind::EnrichmentJob { route } => {
            let st = job_status_style(pb::JobStatus::Running, palette);
            WorkerTaskPresentation {
                icon: IconName::Activity,
                icon_color: palette.info,
                badge_label: st.label,
                badge_tone: st.into(),
                progress: None,
                route,
            }
        }
    };

    div()
        .id(gpui::SharedString::from(format!(
            "dashboard-worker-task-{idx}"
        )))
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .px(px(12.))
        .py(px(9.))
        .cursor_pointer()
        .hover(move |s| s.bg(palette.hover))
        .on_click(move |_, window, cx| on_navigate(presentation.route.clone(), window, cx))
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
                        .min_w_0()
                        .items_start()
                        .gap(px(8.))
                        .child(div().pt(px(2.)).flex_shrink_0().child(lucide_icon(
                            presentation.icon,
                            px(ICON_ROW),
                            presentation.icon_color,
                        )))
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap(px(2.))
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(Metrics::TYPE_DESC))
                                        .font_weight(gpui::FontWeight::MEDIUM)
                                        .text_color(palette.fg)
                                        .child(task.title),
                                )
                                .when(!task.detail.is_empty(), |el| {
                                    el.child(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(px(Metrics::TYPE_META))
                                            .text_color(palette.fg_subtle)
                                            .child(task.detail),
                                    )
                                }),
                        ),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap(px(6.))
                        .when_some(presentation.progress, |el, prog| {
                            el.child(
                                div()
                                    .flex_shrink_0()
                                    .whitespace_nowrap()
                                    .font_family(MONO_FONT)
                                    .text_size(px(Metrics::TYPE_META))
                                    .text_color(palette.ai)
                                    .child(prog),
                            )
                        })
                        .child(tone_badge(
                            presentation.badge_label,
                            presentation.badge_tone,
                        )),
                ),
        )
        .into_any_element()
}

fn render_workers_pulse_card(
    workspace: &WorkspaceState,
    palette: ThemePalette,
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
    let active_tasks = collect_active_worker_tasks(workspace);

    let trailing = action_button(
        ActionButtonSpec {
            id: "dashboard-open-jobs".into(),
            label: Some("Jobs".into()),
            icon: None,
            variant: ActionVariant::Ghost,
            size: ActionSize::Row,
            disabled: false,
            tooltip: None,
            palette,
        },
        {
            let nav = Rc::clone(on_navigate);
            move |window, cx| nav(AppRoute::Jobs, window, cx)
        },
    );

    let mut card_rows: Vec<AnyElement> = vec![
        h_flex()
            .w_full()
            .min_w_0()
            .p(px(12.))
            .gap(px(8.))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .p(px(10.))
                    .rounded(px(Metrics::RADIUS_MD))
                    .bg(palette.surface_2)
                    .gap(px(2.))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(px(Metrics::TYPE_META))
                            .text_color(palette.fg_subtle)
                            .child("Review agents"),
                    )
                    .child(
                        div()
                            .text_size(px(Metrics::TYPE_DISPLAY))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(palette.fg)
                            .child(summary.agents.to_string()),
                    ),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .p(px(10.))
                    .rounded(px(Metrics::RADIUS_MD))
                    .bg(palette.surface_2)
                    .gap(px(2.))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(px(Metrics::TYPE_META))
                            .text_color(palette.fg_subtle)
                            .child("Tutorial workers"),
                    )
                    .child(
                        div()
                            .text_size(px(Metrics::TYPE_DISPLAY))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(palette.fg)
                            .child(summary.workers.to_string()),
                    ),
            )
            .into_any_element(),
    ];

    if active_tasks.is_empty() {
        let idle_msg = idle_worker_status_message(
            summary.agents,
            summary.workers,
            workspace.jobs.running,
            workspace.reviews_snapshot_capped || workspace.tutorials_snapshot_capped,
        );
        card_rows.push(
            div()
                .w_full()
                .min_w_0()
                .px(px(12.))
                .py(px(9.))
                .text_size(px(Metrics::TYPE_DESC))
                .text_color(palette.fg_subtle)
                .child(idle_msg)
                .into_any_element(),
        );
    } else {
        for (idx, task) in active_tasks.into_iter().enumerate() {
            card_rows.push(render_worker_task_row(
                idx,
                task,
                palette,
                Rc::clone(on_navigate),
            ));
        }
    }

    card_rows.push(
        h_flex()
            .w_full()
            .min_w_0()
            .px(px(12.))
            .py(px(10.))
            .flex_wrap()
            .gap_x(px(12.))
            .gap_y(px(4.))
            .text_size(px(Metrics::TYPE_META))
            .text_color(palette.fg_muted)
            .child(format!("DB: {}", summary.db_status))
            .child(format!("Inference: {}", summary.inf_status))
            .child(format!("Running: {}", workspace.jobs.running))
            .child(format!("Pending: {}", workspace.jobs.pending))
            .into_any_element(),
    );

    let card = grouped_card(card_rows, palette);

    v_flex()
        .id("dashboard-workers-pulse")
        .w_full()
        .min_w_0()
        .gap(px(Metrics::LABEL_GAP))
        .child(section_header(
            "Live workers & health",
            Some(trailing),
            palette,
        ))
        .child(card)
        .into_any_element()
}

fn render_activity_card(props: &DashboardProps<'_>, on_navigate: &NavigateHandler) -> AnyElement {
    let palette = props.palette;
    let workspace = props.workspace;
    let mut rows: Vec<AnyElement> = Vec::new();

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

        rows.push(
            div()
                .id(("dashboard-activity", idx))
                .w_full()
                .min_w_0()
                .overflow_hidden()
                .px(px(12.))
                .py(px(9.))
                .cursor_pointer()
                .hover(move |s| s.bg(palette.hover))
                .on_click(move |_, window, cx| nav(route.clone(), window, cx))
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .items_start()
                        .justify_between()
                        .gap(px(8.))
                        .child(
                            h_flex()
                                .items_start()
                                .gap(px(8.))
                                .flex_1()
                                .min_w_0()
                                .child(div().pt(px(2.)).flex_shrink_0().child(lucide_icon(
                                    icon_for_activity(item.kind),
                                    px(ICON_ROW),
                                    palette.accent,
                                )))
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .gap(px(2.))
                                        .child(
                                            div()
                                                .text_size(px(Metrics::TYPE_DESC))
                                                .font_weight(gpui::FontWeight::MEDIUM)
                                                .text_color(palette.fg)
                                                .truncate()
                                                .child(item.title.clone()),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(Metrics::TYPE_META))
                                                .text_color(palette.fg_subtle)
                                                .truncate()
                                                .child(subtitle),
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(Metrics::TYPE_META))
                                .text_color(palette.fg_subtle)
                                .flex_shrink_0()
                                .whitespace_nowrap()
                                .child(when),
                        ),
                )
                .into_any_element(),
        );
    }

    let body = if rows.is_empty() {
        surface_card(palette)
            .px(px(14.))
            .py(px(12.))
            .child(
                div()
                    .text_size(px(Metrics::TYPE_DESC))
                    .text_color(palette.fg_muted)
                    .child("No workspace events recorded yet."),
            )
            .into_any_element()
    } else {
        grouped_card(rows, palette)
    };

    v_flex()
        .id("dashboard-activity-feed")
        .w_full()
        .min_w_0()
        .gap(px(Metrics::LABEL_GAP))
        .child(section_header("Live activity", None, palette))
        .child(body)
        .into_any_element()
}

fn render_projects_section(
    workspace: &WorkspaceState,
    palette: ThemePalette,
    on_navigate: &NavigateHandler,
) -> AnyElement {
    let mut project_cards = h_flex().w_full().min_w_0().flex_wrap().gap(px(12.));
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
                .min_w(px(220.))
                .flex_1()
                .overflow_hidden()
                .p(px(12.))
                .rounded(px(Metrics::RADIUS_LG))
                .bg(palette.surface)
                .border_1()
                .border_color(palette.border)
                .cursor_pointer()
                .hover(move |s| s.bg(palette.surface_2).border_color(palette.border_strong))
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
                        .w_full()
                        .min_w_0()
                        .gap(px(6.))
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
                                            IconName::FolderGit2,
                                            px(ICON_NAV),
                                            palette.accent,
                                        )))
                                        .child(
                                            div()
                                                .min_w_0()
                                                .text_size(px(Metrics::TYPE_UI))
                                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                                .text_color(palette.fg)
                                                .truncate()
                                                .child(project_name),
                                        ),
                                )
                                .when(active_total > 0, |el| {
                                    el.child(tone_badge(
                                        format!("{active_total} active"),
                                        ToneStyle {
                                            bg: palette.info_bg,
                                            border: palette.info_border,
                                            fg: palette.info,
                                        },
                                    ))
                                }),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(Metrics::TYPE_META))
                                .text_color(palette.fg_muted)
                                .child(format!(
                                    "{} PRs · {} issues · {} rev · {} tut · {} jobs · {} fail",
                                    proj.open_prs,
                                    proj.open_issues,
                                    proj.open_reviews,
                                    proj.active_tutorials,
                                    proj.active_jobs,
                                    proj.failed_jobs
                                )),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(Metrics::TYPE_META))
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

    let trailing = div()
        .text_size(px(Metrics::TYPE_META))
        .text_color(palette.fg_subtle)
        .child(format!("{} workspaces", workspace.projects.len()))
        .into_any_element();

    v_flex()
        .id("dashboard-projects")
        .w_full()
        .min_w_0()
        .gap(px(Metrics::LABEL_GAP))
        .child(section_header("Projects", Some(trailing), palette))
        .when(workspace.projects.is_empty(), |el| {
            el.child(
                surface_card(palette).px(px(14.)).py(px(12.)).child(
                    div()
                        .text_size(px(Metrics::TYPE_DESC))
                        .text_color(palette.fg_muted)
                        .child("No projects synced yet."),
                ),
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
        .min_w(px(340.))
        .overflow_hidden()
        .gap(px(Metrics::SECTION_GAP))
        .when_some(
            render_failed_jobs_banner(workspace, palette, &handlers.on_navigate),
            |el, banner| el.child(banner),
        )
        .child(render_needs_attention_card(&props, &handlers.on_navigate))
        .child(render_active_tutorials_card(&props, &handlers.on_navigate))
        .child(render_candidate_learnings_card(&props, &handlers));
    let right_col = v_flex()
        .flex_1()
        .min_w(px(300.))
        .overflow_hidden()
        .gap(px(Metrics::SECTION_GAP))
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
        .min_w_0()
        .gap(px(Metrics::SECTION_GAP))
        .when_some(reconnect_banner, |el, banner| {
            let on_settings = Rc::clone(&on_settings_banner);
            el.child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .flex_wrap()
                    .px(px(12.))
                    .py(px(10.))
                    .rounded(px(Metrics::RADIUS_MD))
                    .bg(palette.warn_bg)
                    .border_1()
                    .border_color(palette.warn_border)
                    .items_center()
                    .justify_between()
                    .gap(px(10.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(Metrics::TYPE_DESC))
                            .text_color(palette.warn)
                            .truncate()
                            .child(format!(
                                "Reconnecting (#{}): showing last live snapshot ({})",
                                banner.attempt, banner.last_error
                            )),
                    )
                    .child(action_button(
                        ActionButtonSpec {
                            id: "dashboard-reconnect-settings".into(),
                            label: Some("Settings".into()),
                            icon: None,
                            variant: ActionVariant::Secondary,
                            size: ActionSize::Row,
                            disabled: false,
                            tooltip: None,
                            palette,
                        },
                        move |window, cx| on_settings(AppRoute::Settings, window, cx),
                    )),
            )
        })
        .child(header)
        .child(kpi_strip)
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .flex_wrap()
                .items_start()
                .gap(px(Metrics::SECTION_GAP))
                .child(left_col)
                .child(right_col),
        )
        .child(projects_section)
        .into_any_element()
}

fn idle_worker_status_message(
    agents: i32,
    workers: i32,
    running_jobs: i64,
    snapshot_capped: bool,
) -> &'static str {
    let online = agents > 0 || workers > 0;
    if running_jobs > 0 {
        if online {
            "Workers online. Background jobs are running; see Jobs for live details."
        } else {
            "Background jobs are running; see Jobs for live details."
        }
    } else if snapshot_capped {
        if online {
            "Workers online. Active work may exist outside the loaded snapshot."
        } else {
            "No active work in the loaded snapshot; active work may exist outside it."
        }
    } else if online {
        "Workers online. No review audits, tutorial builds, or enrichment jobs running."
    } else {
        "No active review audits, tutorial builds, or enrichment jobs."
    }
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
                entry: WorkspaceActivityEntry {
                    action: "instructions.saved".to_string(),
                    ..activity(pb::WorkspaceActivityKind::Document, "AGENTS.md", "")
                },
                expected: AppRoute::Instructions,
            },
            ActivityRouteCase {
                entry: WorkspaceActivityEntry {
                    action: "deleted".to_string(),
                    ..activity(pb::WorkspaceActivityKind::Document, "doc-1", "krakozhia")
                },
                expected: AppRoute::Project {
                    name: "krakozhia".to_string(),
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
                entry: activity(
                    pb::WorkspaceActivityKind::Github,
                    "rustatian/krakozhia#pr:7",
                    "krakozhia",
                ),
                expected: AppRoute::GitHubItem {
                    id: "rustatian/krakozhia#pr:7".to_string(),
                },
            },
            ActivityRouteCase {
                entry: activity(
                    pb::WorkspaceActivityKind::Github,
                    "rustatian/krakozhia",
                    "krakozhia",
                ),
                expected: AppRoute::GitHub,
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

    #[test]
    fn collect_active_worker_tasks_filters_active_work() {
        use crate::api::{ReviewAuditSummary, ReviewInfo};
        use crate::state::{WorkspaceJobItem, WorkspaceJobsState, WorkspaceTutorialItem};

        let make_review = |id: &str, audit_status: Option<pb::AuditStatus>| ReviewSummary {
            review: ReviewInfo {
                id: id.to_string(),
                project: "krakozhia".to_string(),
                title: format!("Review {id}"),
                branch: format!("feat/{id}"),
                ..Default::default()
            },
            audit_summary: audit_status.map(|status| ReviewAuditSummary {
                revision: 2,
                status,
                done_reviewers: 1,
                total_reviewers: 2,
                ..Default::default()
            }),
            ..Default::default()
        };

        let make_tutorial = |id: &str, status: pb::TutorialStatus| WorkspaceTutorialItem {
            id: id.to_string(),
            project: "krakozhia".to_string(),
            title: format!("Tutorial {id}"),
            status,
            worker_id: "worker-1".to_string(),
            status_message: "building".to_string(),
            ..Default::default()
        };

        let make_job = |id: i64, status: pb::JobStatus| WorkspaceJobItem {
            id,
            job_type: "enrich_doc".to_string(),
            target_kind: "doc".to_string(),
            target_id: format!("doc-{id}"),
            project: "krakozhia".to_string(),
            status,
            lease_owner: "lease-1".to_string(),
            ..Default::default()
        };

        struct WorkerTaskCase {
            name: &'static str,
            workspace: WorkspaceState,
            expected_titles: Vec<&'static str>,
        }

        let cases = [
            WorkerTaskCase {
                name: "review audits include only blocking statuses",
                workspace: WorkspaceState {
                    reviews: vec![
                        make_review("r_queued", Some(pb::AuditStatus::Queued)),
                        make_review("r_reviewing", Some(pb::AuditStatus::Reviewing)),
                        make_review("r_triage", Some(pb::AuditStatus::AwaitingTriage)),
                        make_review("r_rebuttal", Some(pb::AuditStatus::RebuttalRunning)),
                        make_review("r_completed", Some(pb::AuditStatus::Completed)),
                        make_review("r_human", Some(pb::AuditStatus::AwaitingHuman)),
                        make_review("r_failed", Some(pb::AuditStatus::Failed)),
                        make_review("r_cancelled", Some(pb::AuditStatus::Cancelled)),
                        make_review("r_none", None),
                    ],
                    ..Default::default()
                },
                expected_titles: vec![
                    "Review r_queued",
                    "Review r_reviewing",
                    "Review r_triage",
                    "Review r_rebuttal",
                ],
            },
            WorkerTaskCase {
                name: "tutorials include generating and requested only",
                workspace: WorkspaceState {
                    tutorials: vec![
                        make_tutorial("t_gen", pb::TutorialStatus::Generating),
                        make_tutorial("t_req", pb::TutorialStatus::Requested),
                        make_tutorial("t_ready", pb::TutorialStatus::Ready),
                    ],
                    ..Default::default()
                },
                expected_titles: vec!["Tutorial t_gen", "Tutorial t_req"],
            },
            WorkerTaskCase {
                name: "enrichment jobs include running only",
                workspace: WorkspaceState {
                    jobs: WorkspaceJobsState {
                        jobs: vec![
                            make_job(1, pb::JobStatus::Running),
                            make_job(2, pb::JobStatus::Pending),
                            make_job(3, pb::JobStatus::Done),
                            make_job(4, pb::JobStatus::Failed),
                        ],
                        ..Default::default()
                    },
                    ..Default::default()
                },
                expected_titles: vec!["doc:doc-1"],
            },
        ];

        for case in cases {
            let tasks = collect_active_worker_tasks(&case.workspace);
            let actual_titles: Vec<&str> = tasks.iter().map(|t| t.title.as_str()).collect();
            assert_eq!(actual_titles, case.expected_titles, "case: {}", case.name);
        }
    }

    #[test]
    fn idle_worker_status_message_covers_jobs_cap_and_presence_table() {
        struct StatusCase {
            name: &'static str,
            agents: i32,
            workers: i32,
            running_jobs: i64,
            snapshot_capped: bool,
            expected: &'static str,
        }

        let cases = [
            StatusCase {
                name: "online with running jobs",
                agents: 1,
                workers: 0,
                running_jobs: 2,
                snapshot_capped: true,
                expected: "Workers online. Background jobs are running; see Jobs for live details.",
            },
            StatusCase {
                name: "offline with running jobs",
                agents: 0,
                workers: 0,
                running_jobs: 1,
                snapshot_capped: true,
                expected: "Background jobs are running; see Jobs for live details.",
            },
            StatusCase {
                name: "online with capped snapshot",
                agents: 0,
                workers: 1,
                running_jobs: 0,
                snapshot_capped: true,
                expected: "Workers online. Active work may exist outside the loaded snapshot.",
            },
            StatusCase {
                name: "offline with capped snapshot",
                agents: 0,
                workers: 0,
                running_jobs: 0,
                snapshot_capped: true,
                expected: "No active work in the loaded snapshot; active work may exist outside it.",
            },
            StatusCase {
                name: "online idle",
                agents: 1,
                workers: 1,
                running_jobs: 0,
                snapshot_capped: false,
                expected: "Workers online. No review audits, tutorial builds, or enrichment jobs running.",
            },
            StatusCase {
                name: "offline idle",
                agents: 0,
                workers: 0,
                running_jobs: 0,
                snapshot_capped: false,
                expected: "No active review audits, tutorial builds, or enrichment jobs.",
            },
        ];

        for case in cases {
            assert_eq!(
                idle_worker_status_message(
                    case.agents,
                    case.workers,
                    case.running_jobs,
                    case.snapshot_capped,
                ),
                case.expected,
                "case: {}",
                case.name
            );
        }
    }
}
