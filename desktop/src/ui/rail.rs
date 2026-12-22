use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, Hsla, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, px, svg,
};
use gpui_component::tooltip::Tooltip;
use gpui_component::{h_flex, v_flex};
use gpui_kit_assets::IconName;

use crate::assets::{ICON_MICRO, ICON_NAV, KRAKOZHIA_MARK_PATH, lucide_icon};
use crate::pb;
use crate::state::{AppRoute, NavSection, WorkspaceState};
use crate::theme::{MONO_FONT, ThemePalette};

use super::kit::{Metrics, keycap};

const MAX_ACTIVE_REVIEWS_QUICK_JUMP: usize = 5;

#[derive(Clone, Copy)]
struct NavEntry {
    id: &'static str,
    section: NavSection,
    label: &'static str,
    icon: IconName,
}

#[derive(Clone, Copy)]
struct NavGroup {
    title: &'static str,
    entries: &'static [NavEntry],
}

const WORKSPACE_ENTRIES: [NavEntry; 4] = [
    NavEntry {
        id: "nav-home",
        section: NavSection::Home,
        label: "Dashboard",
        icon: IconName::LayoutDashboard,
    },
    NavEntry {
        id: "nav-reviews",
        section: NavSection::Reviews,
        label: "Reviews",
        icon: IconName::GitPullRequest,
    },
    NavEntry {
        id: "nav-tutorials",
        section: NavSection::Tutorials,
        label: "Tutorials",
        icon: IconName::BookOpen,
    },
    NavEntry {
        id: "nav-github",
        section: NavSection::GitHub,
        label: "GitHub",
        icon: IconName::FolderGit2,
    },
];

const KNOWLEDGE_ENTRIES: [NavEntry; 4] = [
    NavEntry {
        id: "nav-learnings",
        section: NavSection::Learnings,
        label: "Learnings",
        icon: IconName::Sparkles,
    },
    NavEntry {
        id: "nav-resources",
        section: NavSection::Resources,
        label: "Resources",
        icon: IconName::Bookmark,
    },
    NavEntry {
        id: "nav-instructions",
        section: NavSection::Instructions,
        label: "Instructions",
        icon: IconName::ScrollText,
    },
    NavEntry {
        id: "nav-prompts",
        section: NavSection::Prompts,
        label: "Prompts",
        icon: IconName::Terminal,
    },
];

const SYSTEM_ENTRIES: [NavEntry; 2] = [
    NavEntry {
        id: "nav-jobs",
        section: NavSection::Jobs,
        label: "Jobs",
        icon: IconName::Activity,
    },
    NavEntry {
        id: "nav-settings",
        section: NavSection::Settings,
        label: "Settings",
        icon: IconName::Settings,
    },
];

const NAV_GROUPS: [NavGroup; 3] = [
    NavGroup {
        title: "WORKSPACE",
        entries: &WORKSPACE_ENTRIES,
    },
    NavGroup {
        title: "KNOWLEDGE",
        entries: &KNOWLEDGE_ENTRIES,
    },
    NavGroup {
        title: "SYSTEM",
        entries: &SYSTEM_ENTRIES,
    },
];

fn route_for_section(section: NavSection) -> AppRoute {
    match section {
        NavSection::Home => AppRoute::Home,
        NavSection::Reviews => AppRoute::Reviews,
        NavSection::Tutorials => AppRoute::Tutorials,
        NavSection::GitHub => AppRoute::GitHub,
        NavSection::Learnings => AppRoute::Learnings,
        NavSection::Resources => AppRoute::Resources,
        NavSection::Instructions => AppRoute::Instructions,
        NavSection::Prompts => AppRoute::Prompts,
        NavSection::Jobs => AppRoute::Jobs,
        NavSection::Settings => AppRoute::Settings,
    }
}

struct NavBadge {
    text: String,
    fg: Hsla,
    bg: Hsla,
}

fn nav_badge(
    section: NavSection,
    workspace: &WorkspaceState,
    palette: ThemePalette,
) -> Option<NavBadge> {
    match section {
        NavSection::Reviews => {
            let count = workspace.open_review_count();
            (count > 0).then(|| NavBadge {
                text: count.to_string(),
                fg: palette.info,
                bg: palette.info_bg,
            })
        }
        NavSection::Tutorials => {
            let count = workspace.active_tutorial_count();
            (count > 0).then(|| NavBadge {
                text: count.to_string(),
                fg: palette.aqua,
                bg: palette.surface_3,
            })
        }
        NavSection::GitHub => {
            let count = workspace.open_github_pr_count();
            (count > 0).then(|| NavBadge {
                text: count.to_string(),
                fg: palette.info,
                bg: palette.info_bg,
            })
        }
        NavSection::Learnings => {
            let count = workspace.candidate_learning_count();
            (count > 0).then(|| NavBadge {
                text: count.to_string(),
                fg: palette.warn,
                bg: palette.warn_bg,
            })
        }
        NavSection::Resources => {
            let count = workspace.stats.as_ref().map(|s| s.resources).unwrap_or(0);
            (count > 0).then(|| NavBadge {
                text: count.to_string(),
                fg: palette.fg_muted,
                bg: palette.surface_3,
            })
        }
        NavSection::Jobs => {
            let failed = workspace.failed_job_count();
            if failed > 0 {
                return Some(NavBadge {
                    text: format!("{failed}!"),
                    fg: palette.danger,
                    bg: palette.danger_bg,
                });
            }
            let active = workspace.active_job_count();
            (active > 0).then(|| NavBadge {
                text: active.to_string(),
                fg: palette.info,
                bg: palette.info_bg,
            })
        }
        _ => None,
    }
}

/// Callback invoked when the user activates a sidebar navigation route.
pub type NavigateHandler = Rc<dyn Fn(AppRoute, &mut Window, &mut App)>;
/// Callback invoked when the user toggles a sidebar state flag.
pub type ToggleHandler = Rc<dyn Fn(&mut Window, &mut App)>;

/// Input state for rendering the Hex / OpenCode collapsible sidebar.
pub struct RailProps<'a> {
    pub active_section: NavSection,
    pub active_route: &'a AppRoute,
    pub collapsed: bool,
    pub active_reviews_expanded: bool,
    pub workspace: &'a WorkspaceState,
    pub health_footer: AnyElement,
    pub palette: ThemePalette,
}

/// Interactive callbacks owned by `render_rail`.
pub struct RailHandlers {
    pub on_navigate: NavigateHandler,
    pub on_toggle_collapse: ToggleHandler,
    pub on_toggle_active_reviews: ToggleHandler,
}

/// Renders the borderless deep-canvas collapsible sidebar with live counts, quick-jump reviews, and health footer.
pub fn render_rail(props: RailProps<'_>, handlers: RailHandlers) -> AnyElement {
    let palette = props.palette;
    let collapsed = props.collapsed;
    let rail_width = if collapsed {
        px(Metrics::SIDEBAR_COLLAPSED_W)
    } else {
        px(Metrics::SIDEBAR_W)
    };
    let toggle_icon = if collapsed {
        IconName::PanelLeftOpen
    } else {
        IconName::PanelLeftClose
    };

    let attention_reviews = if collapsed {
        Vec::new()
    } else {
        props.workspace.attention_reviews()
    };
    let quick_jump_count = attention_reviews.len();
    let show_quick_jump = !collapsed && quick_jump_count > 0;
    let visible_quick_jumps: Vec<_> = if show_quick_jump && props.active_reviews_expanded {
        attention_reviews
            .into_iter()
            .take(MAX_ACTIVE_REVIEWS_QUICK_JUMP)
            .collect()
    } else {
        Vec::new()
    };
    let quick_jump_owns_active_route = matches!(
        props.active_route,
        AppRoute::ReviewDetail { id }
            if visible_quick_jumps.iter().any(|s| &s.review.id == id)
    );

    let mut groups_el = v_flex().gap(px(14.));
    for group in NAV_GROUPS {
        let mut group_box = v_flex().gap(px(2.)).when(!collapsed, |el| {
            el.child(
                div()
                    .px(px(8.))
                    .pb(px(2.))
                    .text_size(px(Metrics::TYPE_META))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(palette.fg_subtle)
                    .child(group.title),
            )
        });

        for &entry in group.entries {
            let is_active = entry.section == props.active_section && !quick_jump_owns_active_route;
            let badge = nav_badge(entry.section, props.workspace, palette);
            let on_navigate = Rc::clone(&handlers.on_navigate);
            let icon_color = if is_active {
                palette.fg
            } else {
                palette.fg_muted
            };

            let row = div()
                .id(entry.id)
                .debug_selector(|| entry.id.to_string())
                .h(px(Metrics::NAV_H))
                .w_full()
                .px(px(8.))
                .rounded(px(Metrics::RADIUS_MD))
                .cursor_pointer()
                .bg(if is_active {
                    palette.surface_2
                } else {
                    gpui::transparent_black()
                })
                .hover(|s| {
                    if is_active {
                        s.bg(palette.surface_2)
                    } else {
                        s.bg(palette.hover)
                    }
                })
                .tooltip(move |window, cx| Tooltip::new(entry.label).build(window, cx))
                .on_click(move |_, window, cx| {
                    on_navigate(route_for_section(entry.section), window, cx)
                })
                .child(
                    h_flex()
                        .size_full()
                        .items_center()
                        .when(collapsed, |el| el.justify_center())
                        .when(!collapsed, |el| el.justify_between().gap(px(8.)))
                        .child(
                            h_flex()
                                .items_center()
                                .gap(px(9.))
                                .min_w_0()
                                .child(lucide_icon(entry.icon, px(ICON_NAV), icon_color))
                                .when(!collapsed, |el| {
                                    el.child(
                                        div()
                                            .text_size(px(Metrics::TYPE_UI))
                                            .font_weight(if is_active {
                                                gpui::FontWeight::MEDIUM
                                            } else {
                                                gpui::FontWeight::NORMAL
                                            })
                                            .text_color(if is_active {
                                                palette.fg
                                            } else {
                                                palette.fg_muted
                                            })
                                            .truncate()
                                            .child(entry.label),
                                    )
                                }),
                        )
                        .when(!collapsed, |el| {
                            el.when_some(badge, |el, badge| {
                                el.child(
                                    div()
                                        .flex_shrink_0()
                                        .px(px(5.))
                                        .py(px(1.))
                                        .rounded(px(Metrics::RADIUS_SM))
                                        .bg(badge.bg)
                                        .font_family(MONO_FONT)
                                        .text_size(px(Metrics::TYPE_META))
                                        .font_weight(gpui::FontWeight::MEDIUM)
                                        .text_color(badge.fg)
                                        .child(badge.text),
                                )
                            })
                        }),
                );

            group_box = group_box.child(row);
        }

        groups_el = groups_el.child(group_box);
    }

    let mut quick_jump_el = v_flex().gap(px(2.));
    if show_quick_jump {
        let on_toggle_reviews = Rc::clone(&handlers.on_toggle_active_reviews);
        let chevron = if props.active_reviews_expanded {
            IconName::ChevronDown
        } else {
            IconName::ChevronRight
        };
        quick_jump_el = quick_jump_el.child(
            div()
                .id("rail-active-reviews-toggle")
                .h(px(24.))
                .px(px(8.))
                .rounded(px(Metrics::RADIUS_SM))
                .cursor_pointer()
                .hover(|s| s.bg(palette.hover))
                .on_click(move |_, window, cx| on_toggle_reviews(window, cx))
                .child(
                    h_flex()
                        .size_full()
                        .items_center()
                        .justify_between()
                        .child(
                            h_flex()
                                .items_center()
                                .gap(px(4.))
                                .child(lucide_icon(chevron, px(ICON_MICRO), palette.fg_subtle))
                                .child(
                                    div()
                                        .text_size(px(Metrics::TYPE_META))
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(palette.fg_subtle)
                                        .child("ACTIVE REVIEWS"),
                                ),
                        )
                        .child(
                            div()
                                .font_family(MONO_FONT)
                                .text_size(px(Metrics::TYPE_META))
                                .text_color(palette.fg_subtle)
                                .child(quick_jump_count.to_string()),
                        ),
                ),
        );

        for summary in visible_quick_jumps {
            let id = summary.review.id.clone();
            let is_current = matches!(
                props.active_route,
                AppRoute::ReviewDetail { id: current_id } if current_id == &id
            );
            let title = if summary.review.title.trim().is_empty() {
                id.clone()
            } else {
                summary.review.title.clone()
            };
            let status_dot = match summary.review.status {
                pb::ReviewStatus::ChangesRequested => palette.warn,
                pb::ReviewStatus::Open => palette.info,
                _ => palette.fg_subtle,
            };
            let on_navigate = Rc::clone(&handlers.on_navigate);
            let target_id = id.clone();

            quick_jump_el = quick_jump_el.child(
                div()
                    .id(gpui::SharedString::from(format!("rail-quick-review:{id}")))
                    .h(px(26.))
                    .px(px(8.))
                    .rounded(px(Metrics::RADIUS_MD))
                    .cursor_pointer()
                    .bg(if is_current {
                        palette.surface_2
                    } else {
                        gpui::transparent_black()
                    })
                    .hover(|s| {
                        if is_current {
                            s.bg(palette.surface_2)
                        } else {
                            s.bg(palette.hover)
                        }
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
                            .size_full()
                            .items_center()
                            .justify_between()
                            .gap(px(6.))
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap(px(7.))
                                    .min_w_0()
                                    .child(
                                        div()
                                            .w(px(6.))
                                            .h(px(6.))
                                            .flex_shrink_0()
                                            .rounded(px(999.))
                                            .bg(status_dot),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(Metrics::TYPE_DESC))
                                            .text_color(if is_current {
                                                palette.fg
                                            } else {
                                                palette.fg_muted
                                            })
                                            .truncate()
                                            .child(title),
                                    ),
                            )
                            .when(summary.open_comment_count > 0, |el| {
                                el.child(
                                    div()
                                        .flex_shrink_0()
                                        .font_family(MONO_FONT)
                                        .text_size(px(Metrics::TYPE_META))
                                        .text_color(palette.warn)
                                        .child(format!("{}c", summary.open_comment_count)),
                                )
                            }),
                    ),
            );
        }
    }

    let on_toggle_collapse = handlers.on_toggle_collapse;

    v_flex()
        .w(rail_width)
        .h_full()
        .flex_shrink_0()
        .bg(palette.bg_deep)
        .justify_between()
        .px(px(8.))
        .pt(px(4.))
        .pb(px(8.))
        .gap(px(8.))
        .child(
            v_flex()
                .flex_1()
                .min_h_0()
                .gap(px(12.))
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .h(px(30.))
                        .px(px(8.))
                        .items_center()
                        .justify_between()
                        .child(
                            h_flex()
                                .items_center()
                                .gap(px(8.))
                                .when(collapsed, |el| el.w_full().justify_center())
                                .child(
                                    svg()
                                        .path(KRAKOZHIA_MARK_PATH)
                                        .size(px(18.))
                                        .text_color(palette.fg)
                                        .flex_shrink_0(),
                                )
                                .when(!collapsed, |el| {
                                    el.child(
                                        div()
                                            .text_size(px(Metrics::TYPE_UI))
                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                            .text_color(palette.fg)
                                            .child("Krakozhia"),
                                    )
                                }),
                        ),
                )
                .child(
                    crate::ui::kit::VerticalScrollViewport::new(
                        "rail-scroll-area",
                        v_flex()
                            .w_full()
                            .min_w_0()
                            .gap(px(14.))
                            .child(groups_el)
                            .when(show_quick_jump, |el| {
                                el.child(
                                    div()
                                        .pt(px(8.))
                                        .border_t_1()
                                        .border_color(palette.border_subtle)
                                        .child(quick_jump_el),
                                )
                            }),
                    )
                    .flex_1()
                    .w_full()
                    .when(!collapsed, |el| {
                        el.content_pr(crate::ui::kit::SCROLLBAR_CLEARANCE)
                    }),
                ),
        )
        .child(
            v_flex()
                .flex_shrink_0()
                .pt(px(6.))
                .border_t_1()
                .border_color(palette.border_subtle)
                .gap(px(2.))
                .child(props.health_footer)
                .child(
                    div()
                        .id("rail-toggle-collapse")
                        .h(px(Metrics::BTN_H))
                        .w_full()
                        .px(px(8.))
                        .rounded(px(Metrics::RADIUS_MD))
                        .cursor_pointer()
                        .hover(|s| s.bg(palette.hover))
                        .tooltip(|window, cx| {
                            Tooltip::new("Toggle sidebar (Cmd+B or [)").build(window, cx)
                        })
                        .on_click(move |_, window, cx| on_toggle_collapse(window, cx))
                        .child(
                            h_flex()
                                .size_full()
                                .items_center()
                                .when(collapsed, |el| el.justify_center())
                                .when(!collapsed, |el| el.justify_between())
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap(px(8.))
                                        .child(lucide_icon(
                                            toggle_icon,
                                            px(ICON_NAV),
                                            palette.fg_muted,
                                        ))
                                        .when(!collapsed, |el| {
                                            el.child(
                                                div()
                                                    .text_size(px(Metrics::TYPE_DESC))
                                                    .text_color(palette.fg_muted)
                                                    .child("Collapse"),
                                            )
                                        }),
                                )
                                .when(!collapsed, |el| el.child(keycap("[", palette))),
                        ),
                ),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Context, Render};

    #[gpui::test]
    fn collapsed_sidebar_keeps_full_nav_row_width(cx: &mut gpui::TestAppContext) {
        struct RailHarness {
            collapsed: bool,
            workspace: WorkspaceState,
        }

        impl Render for RailHarness {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> impl IntoElement {
                let palette = ThemePalette::for_mode(gpui_component::ThemeMode::Dark);
                let active_route = AppRoute::Home;
                render_rail(
                    RailProps {
                        active_section: NavSection::Home,
                        active_route: &active_route,
                        collapsed: self.collapsed,
                        active_reviews_expanded: false,
                        workspace: &self.workspace,
                        health_footer: div().into_any_element(),
                        palette,
                    },
                    RailHandlers {
                        on_navigate: Rc::new(|_, _, _| {}),
                        on_toggle_collapse: Rc::new(|_, _| {}),
                        on_toggle_active_reviews: Rc::new(|_, _| {}),
                    },
                )
            }
        }

        cx.update(|cx| {
            gpui_component::init(cx);
        });
        let (view, visual_cx) = cx.add_window_view(|_, _| RailHarness {
            collapsed: true,
            workspace: WorkspaceState::default(),
        });
        visual_cx.run_until_parked();
        visual_cx.update(|window, cx| window.draw(cx).clear(cx));

        let collapsed_w = visual_cx
            .debug_bounds("nav-home")
            .expect("collapsed nav-home bounds")
            .size
            .width;
        assert!(
            collapsed_w >= px(34.),
            "collapsed sidebar nav row must keep full inner width, got {collapsed_w:?}"
        );

        visual_cx.update(|_, cx| {
            view.update(cx, |h, cx| {
                h.collapsed = false;
                cx.notify();
            });
        });
        visual_cx.run_until_parked();
        visual_cx.update(|window, cx| window.draw(cx).clear(cx));

        let expanded_w = visual_cx
            .debug_bounds("nav-home")
            .expect("expanded nav-home bounds")
            .size
            .width;
        assert!(
            expanded_w > collapsed_w,
            "expanded sidebar nav row must be wider than collapsed row (expanded={expanded_w:?}, collapsed={collapsed_w:?})"
        );
    }

    #[test]
    fn rail_github_open_pr_badge() {
        let palette = ThemePalette::for_mode(gpui_component::ThemeMode::Dark);
        let mut workspace = WorkspaceState::default();
        assert!(nav_badge(NavSection::GitHub, &workspace, palette).is_none());

        workspace.stats = Some(crate::api::StoreSummary {
            open_github_prs: 0,
            ..Default::default()
        });
        assert!(nav_badge(NavSection::GitHub, &workspace, palette).is_none());

        workspace.stats = Some(crate::api::StoreSummary {
            open_github_prs: 7,
            ..Default::default()
        });
        let badge = nav_badge(NavSection::GitHub, &workspace, palette)
            .expect("open_github_prs > 0 must show GitHub rail badge");
        assert_eq!(badge.text, "7");
    }
}
