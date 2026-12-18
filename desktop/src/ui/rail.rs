use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, InteractiveElement as _, IntoElement, ParentElement as _, Styled as _, Window,
    div, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::{Icon, IconName, Sizable as _, h_flex, v_flex};

use crate::state::{AppRoute, NavSection};
use crate::theme::GruvboxPalette;

const RAIL_WIDTH_EXPANDED: f32 = 224.0;
const RAIL_WIDTH_COLLAPSED: f32 = 52.0;

#[derive(Clone)]
struct NavEntry {
    id: &'static str,
    section: NavSection,
    label: &'static str,
    icon: IconName,
}

const NAV_ENTRIES: [NavEntry; 9] = [
    NavEntry {
        id: "nav-home",
        section: NavSection::Home,
        label: "Overview",
        icon: IconName::LayoutDashboard,
    },
    NavEntry {
        id: "nav-reviews",
        section: NavSection::Reviews,
        label: "Reviews",
        icon: IconName::Inbox,
    },
    NavEntry {
        id: "nav-tutorials",
        section: NavSection::Tutorials,
        label: "Tutorials",
        icon: IconName::BookOpen,
    },
    NavEntry {
        id: "nav-learnings",
        section: NavSection::Learnings,
        label: "Learnings",
        icon: IconName::Star,
    },
    NavEntry {
        id: "nav-resources",
        section: NavSection::Resources,
        label: "Resources",
        icon: IconName::Globe,
    },
    NavEntry {
        id: "nav-instructions",
        section: NavSection::Instructions,
        label: "Instructions",
        icon: IconName::FileText,
    },
    NavEntry {
        id: "nav-prompts",
        section: NavSection::Prompts,
        label: "Prompts",
        icon: IconName::Bot,
    },
    NavEntry {
        id: "nav-jobs",
        section: NavSection::Jobs,
        label: "Jobs",
        icon: IconName::Cpu,
    },
    NavEntry {
        id: "nav-settings",
        section: NavSection::Settings,
        label: "Settings",
        icon: IconName::Settings,
    },
];

fn route_for_section(section: NavSection) -> AppRoute {
    match section {
        NavSection::Home => AppRoute::Home,
        NavSection::Reviews => AppRoute::Reviews,
        NavSection::Tutorials => AppRoute::Tutorials,
        NavSection::Learnings => AppRoute::Learnings,
        NavSection::Resources => AppRoute::Resources,
        NavSection::Instructions => AppRoute::Instructions,
        NavSection::Prompts => AppRoute::Prompts,
        NavSection::Jobs => AppRoute::Jobs,
        NavSection::Settings => AppRoute::Settings,
    }
}

/// Callback invoked when the user activates a sidebar navigation route.
pub type NavigateHandler = Rc<dyn Fn(AppRoute, &mut Window, &mut App)>;
/// Callback invoked when the user toggles sidebar collapse state.
pub type ToggleHandler = Rc<dyn Fn(&mut Window, &mut App)>;

/// Renders the collapsible desktop navigation rail matching the `224px` / `52px` web layout.
pub fn render_rail(
    active_section: NavSection,
    collapsed: bool,
    palette: GruvboxPalette,
    on_navigate: NavigateHandler,
    on_toggle_collapse: ToggleHandler,
) -> AnyElement {
    let rail_width = if collapsed {
        px(RAIL_WIDTH_COLLAPSED)
    } else {
        px(RAIL_WIDTH_EXPANDED)
    };
    let toggle_icon = if collapsed {
        IconName::PanelLeftOpen
    } else {
        IconName::PanelLeftClose
    };

    let nav_buttons = NAV_ENTRIES.into_iter().map(|entry| {
        let is_active = entry.section == active_section;
        let on_navigate = Rc::clone(&on_navigate);
        let mut button = Button::new(entry.id)
            .small()
            .w_full()
            .icon(Icon::new(entry.icon))
            .tooltip(entry.label)
            .on_click(move |_, window, cx| {
                on_navigate(route_for_section(entry.section), window, cx)
            });
        if !collapsed {
            button = button.label(entry.label);
        }
        if is_active {
            button = button.secondary();
        } else {
            button = button.ghost();
        }
        div()
            .debug_selector(|| entry.id.to_string())
            .rounded(px(6.))
            .when(is_active, |el| {
                el.bg(palette.hover)
                    .border_l_2()
                    .border_color(palette.accent)
            })
            .child(button)
            .into_any_element()
    });

    v_flex()
        .w(rail_width)
        .h_full()
        .flex_shrink_0()
        .bg(palette.surface)
        .border_r_1()
        .border_color(palette.border)
        .justify_between()
        .p(px(8.))
        .gap(px(8.))
        .child(
            v_flex()
                .gap(px(10.))
                .child(
                    h_flex()
                        .h(px(36.))
                        .px(px(6.))
                        .items_center()
                        .justify_between()
                        .child(
                            h_flex()
                                .items_center()
                                .gap(px(8.))
                                .child(
                                    div()
                                        .w(px(22.))
                                        .h(px(22.))
                                        .rounded(px(5.))
                                        .bg(palette.accent)
                                        .text_color(palette.accent_fg)
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .text_xs()
                                        .font_weight(gpui::FontWeight::BOLD)
                                        .child("K"),
                                )
                                .when(!collapsed, |el| {
                                    el.child(
                                        div()
                                            .text_sm()
                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                            .text_color(palette.fg)
                                            .child("Krakozhia"),
                                    )
                                }),
                        ),
                )
                .child(v_flex().gap(px(2.)).children(nav_buttons)),
        )
        .child(
            h_flex()
                .pt(px(6.))
                .border_t_1()
                .border_color(palette.border)
                .justify_end()
                .child(
                    Button::new("rail-toggle-collapse")
                        .ghost()
                        .small()
                        .w_full()
                        .icon(Icon::new(toggle_icon))
                        .when(!collapsed, |btn| btn.label("Collapse  ["))
                        .tooltip("Toggle sidebar (Cmd+B or [)")
                        .on_click(move |_, window, cx| on_toggle_collapse(window, cx)),
                ),
        )
        .into_any_element()
}
