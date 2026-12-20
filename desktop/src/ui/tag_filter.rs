use std::collections::BTreeSet;
use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    Anchor, AnyElement, App, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window, px,
};
use gpui_component::h_flex;
use gpui_kit_assets::IconName;

use crate::assets::{ICON_MICRO, lucide_icon};
use crate::theme::ThemePalette;

use super::kit::{
    ActionButtonSpec, ActionSize, ActionVariant, DropdownButtonSpec, Metrics, PopoverRowIdMode,
    PopoverWidth, SearchablePopoverSpec, SelectMenuOption, action_button, searchable_popover,
};

/// Returns sorted unique project slugs combining discovered projects and any custom selected slugs.
pub fn collect_sorted_project_options(
    known: &BTreeSet<String>,
    selected: &BTreeSet<String>,
) -> Vec<String> {
    let mut all = known.clone();
    for slug in selected {
        let trimmed = slug.trim();
        if !trimmed.is_empty() {
            all.insert(trimmed.to_string());
        }
    }
    all.into_iter().collect()
}

/// Callback invoked when the user toggles one project slug inside the filter popover.
pub type ToggleProjectHandler = Rc<dyn Fn(String, &mut Window, &mut App)>;
/// Callback invoked when the user adds a custom unlisted project slug from the search query.
pub type AddProjectHandler = Rc<dyn Fn(String, &mut Window, &mut App)>;
/// Callback invoked when the user removes one selected project tag pill.
pub type RemoveProjectHandler = Rc<dyn Fn(String, &mut Window, &mut App)>;
/// Callback invoked when the user clears all selected project tags.
pub type ClearProjectsHandler = Rc<dyn Fn(&mut Window, &mut App)>;

/// Display inputs for the searchable multi-select project filter popover.
pub struct ProjectFilterSpec<'a> {
    pub id_prefix: &'static str,
    pub options: Vec<String>,
    pub selected: &'a BTreeSet<String>,
    pub palette: ThemePalette,
}

/// Action callbacks for the searchable multi-select project filter popover.
pub struct ProjectFilterHandlers {
    pub on_toggle: ToggleProjectHandler,
    pub on_add_custom: AddProjectHandler,
    pub on_clear: ClearProjectsHandler,
}

fn project_filter_trigger_label(selected: &BTreeSet<String>) -> String {
    match selected.len() {
        0 => "Filter projects...".to_string(),
        1 => selected.iter().next().cloned().unwrap_or_default(),
        n => format!("{n} projects"),
    }
}

/// Renders a direct searchable multi-select project filter popover with custom-slug footer action.
pub fn render_project_filter(
    spec: ProjectFilterSpec<'_>,
    handlers: ProjectFilterHandlers,
) -> AnyElement {
    let id_prefix = spec.id_prefix;
    let palette = spec.palette;
    let has_selection = !spec.selected.is_empty();
    let trigger_label = project_filter_trigger_label(spec.selected);
    let trigger_id = SharedString::from(format!("{id_prefix}-trigger"));
    let clear_id = SharedString::from(format!("{id_prefix}-trigger-clear"));
    let on_clear_trigger = handlers.on_clear;
    let slugs = Rc::new(spec.options);
    let menu_options = slugs
        .iter()
        .map(|slug| SelectMenuOption::new(slug.clone(), spec.selected.contains(slug)))
        .collect();
    let on_toggle = handlers.on_toggle;

    let popover = searchable_popover(SearchablePopoverSpec {
        trigger: DropdownButtonSpec {
            id: trigger_id,
            label: trigger_label.into(),
            icon: Some(IconName::Tag),
            size: ActionSize::Standard,
            disabled: false,
            tooltip: None,
            palette,
        },
        state_prefix: "project-filter".into(),
        row_id_prefix: id_prefix.into(),
        options: menu_options,
        anchor: Anchor::TopRight,
        width: PopoverWidth::Fixed(260.),
        searchable: true,
        search_placeholder: "Search projects...".into(),
        empty_label: "No matching projects",
        initial_select_first_checked: false,
        dismiss_on_select: false,
        row_id_mode: PopoverRowIdMode::ByLabel,
        on_select: Rc::new(move |orig_idx, window, cx| {
            if let Some(slug) = slugs.get(orig_idx) {
                on_toggle(slug.clone(), window, cx);
            }
        }),
        on_submit_query: Some(handlers.on_add_custom),
    });

    h_flex()
        .items_center()
        .gap(px(4.))
        .child(popover)
        .when(has_selection, |el| {
            el.child(action_button(
                ActionButtonSpec {
                    id: clear_id,
                    label: None,
                    icon: Some(IconName::X),
                    variant: ActionVariant::Ghost,
                    size: ActionSize::Standard,
                    disabled: false,
                    tooltip: Some("Clear project filters".into()),
                    palette,
                },
                move |window, cx| on_clear_trigger(window, cx),
            ))
        })
        .into_any_element()
}

/// Renders removable pills for active project selections, or `None` when no project is selected.
pub fn render_selected_project_pills(
    id_prefix: &'static str,
    selected: &BTreeSet<String>,
    palette: ThemePalette,
    on_remove: RemoveProjectHandler,
    on_clear: ClearProjectsHandler,
) -> Option<AnyElement> {
    if selected.is_empty() {
        return None;
    }

    let mut row = h_flex()
        .w_full()
        .min_w_0()
        .flex_wrap()
        .items_center()
        .gap(px(6.));
    for proj in selected {
        let remove_proj = proj.clone();
        let dbg_proj = proj.clone();
        let on_remove = Rc::clone(&on_remove);
        let pill_id = SharedString::from(format!("{id_prefix}-selected-{proj}"));
        row = row.child(
            h_flex()
                .id(pill_id)
                .debug_selector(move || format!("{id_prefix}-selected-{dbg_proj}"))
                .h(px(Metrics::ROW_BTN_H))
                .flex_shrink_0()
                .items_center()
                .gap(px(5.))
                .pl(px(8.))
                .pr(px(5.))
                .rounded(px(Metrics::RADIUS_SM))
                .bg(palette.surface_2)
                .border_1()
                .border_color(palette.border)
                .text_size(px(Metrics::TYPE_DESC))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette.fg)
                .cursor_pointer()
                .hover(move |s| s.bg(palette.surface_3).border_color(palette.border_strong))
                .on_click(move |_, window, cx| {
                    on_remove(remove_proj.clone(), window, cx);
                })
                .child(proj.clone())
                .child(lucide_icon(IconName::X, px(ICON_MICRO), palette.fg_muted)),
        );
    }

    if selected.len() > 1 {
        let clear_id = SharedString::from(format!("{id_prefix}-clear-all"));
        row = row.child(action_button(
            ActionButtonSpec {
                id: clear_id,
                label: Some("Clear".into()),
                icon: Some(IconName::X),
                variant: ActionVariant::Ghost,
                size: ActionSize::Row,
                disabled: false,
                tooltip: None,
                palette,
            },
            move |window, cx| on_clear(window, cx),
        ));
    }

    Some(row.into_any_element())
}

#[cfg(test)]
mod tests {
    use gpui::{AppContext as _, Context, Entity, Modifiers, Render, TestAppContext, div};
    use gpui_component::{Root, ThemeMode};

    use super::*;
    use crate::test_support::draw_frames;

    struct FilterHarness {
        options: Vec<String>,
        selected: BTreeSet<String>,
        added: Vec<String>,
    }

    impl Render for FilterHarness {
        fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let palette = ThemePalette::for_mode(ThemeMode::Dark);
            let entity = cx.entity();
            div()
                .size_full()
                .flex()
                .justify_between()
                .child(
                    div()
                        .id("outside")
                        .debug_selector(|| "proj-filter-outside".to_string())
                        .w(px(40.))
                        .h(px(20.)),
                )
                .child(
                    gpui_component::v_flex()
                        .items_end()
                        .gap(px(8.))
                        .child(render_project_filter(
                            ProjectFilterSpec {
                                id_prefix: "proj-filter",
                                options: self.options.clone(),
                                selected: &self.selected,
                                palette,
                            },
                            ProjectFilterHandlers {
                                on_toggle: Rc::new({
                                    let e = entity.clone();
                                    move |slug, _, cx| {
                                        e.update(cx, |this, cx| {
                                            if !this.selected.insert(slug.clone()) {
                                                this.selected.remove(&slug);
                                            }
                                            cx.notify();
                                        });
                                    }
                                }),
                                on_add_custom: Rc::new({
                                    let e = entity.clone();
                                    move |slug, _, cx| {
                                        e.update(cx, |this, cx| {
                                            this.options.push(slug.clone());
                                            this.selected.insert(slug.clone());
                                            this.added.push(slug);
                                            cx.notify();
                                        });
                                    }
                                }),
                                on_clear: Rc::new({
                                    let e = entity.clone();
                                    move |_, cx| {
                                        e.update(cx, |this, cx| {
                                            this.selected.clear();
                                            cx.notify();
                                        });
                                    }
                                }),
                            },
                        ))
                        .when_some(
                            render_selected_project_pills(
                                "proj-filter",
                                &self.selected,
                                palette,
                                Rc::new({
                                    let e = entity.clone();
                                    move |slug, _, cx| {
                                        e.update(cx, |this, cx| {
                                            this.selected.remove(&slug);
                                            cx.notify();
                                        });
                                    }
                                }),
                                Rc::new({
                                    let e = entity;
                                    move |_, cx| {
                                        e.update(cx, |this, cx| {
                                            this.selected.clear();
                                            cx.notify();
                                        });
                                    }
                                }),
                            ),
                            |el, pills| el.child(pills),
                        ),
                )
        }
    }

    #[test]
    fn collect_sorted_project_options_deduplicates_and_trims() {
        let known = BTreeSet::from(["beta".to_string(), "alpha".to_string()]);
        let selected = BTreeSet::from([
            " alpha ".to_string(),
            "gamma".to_string(),
            "   ".to_string(),
        ]);
        assert_eq!(
            collect_sorted_project_options(&known, &selected),
            vec!["alpha", "beta", "gamma"]
        );
    }

    #[gpui::test]
    async fn project_filter_trims_query_preserves_highlight_and_flushes_live_items(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_component::init);
        let slot: std::rc::Rc<std::cell::RefCell<Option<Entity<FilterHarness>>>> =
            std::rc::Rc::new(std::cell::RefCell::new(None));
        let slot_copy = std::rc::Rc::clone(&slot);
        let handle = cx.add_window(|window, cx| {
            let v = cx.new(|_| FilterHarness {
                options: vec![
                    "other".to_string(),
                    "gamma-0".to_string(),
                    "gamma-2".to_string(),
                ],
                selected: BTreeSet::from(["other".to_string()]),
                added: Vec::new(),
            });
            *slot_copy.borrow_mut() = Some(v.clone());
            Root::new(v, window, cx)
        });
        let view = slot.borrow().clone().expect("filter harness");
        let mut visual_cx = gpui::VisualTestContext::from_window(handle.into(), cx);
        draw_frames(&mut visual_cx, 2);

        let trigger = visual_cx
            .debug_bounds("proj-filter-trigger")
            .expect("trigger bounds");
        visual_cx.simulate_click(trigger.center(), Modifiers::none());
        visual_cx.run_until_parked();
        draw_frames(&mut visual_cx, 2);

        // #889 / #938: Send real leading and trailing spaces via simulate_input.
        visual_cx.simulate_input("  gam  ");
        visual_cx.run_until_parked();
        draw_frames(&mut visual_cx, 2);
        assert!(visual_cx.debug_bounds("proj-filter-opt-gamma-0").is_some());
        assert!(visual_cx.debug_bounds("proj-filter-opt-gamma-2").is_some());
        assert!(visual_cx.debug_bounds("proj-filter-opt-other").is_none());

        // Move highlight to gamma-2, then insert both matching gamma-1 and unrelated aardvark (#886).
        visual_cx.simulate_keystrokes("down");
        visual_cx.run_until_parked();
        draw_frames(&mut visual_cx, 2);
        visual_cx.update(|_, cx| {
            view.update(cx, |h, cx| {
                h.options = vec![
                    "aardvark".to_string(),
                    "other".to_string(),
                    "gamma-0".to_string(),
                    "gamma-1".to_string(),
                    "gamma-2".to_string(),
                ];
                cx.notify();
            });
        });
        visual_cx.run_until_parked();
        draw_frames(&mut visual_cx, 2);
        visual_cx.simulate_keystrokes("enter");
        visual_cx.run_until_parked();
        draw_frames(&mut visual_cx, 2);
        visual_cx.read_entity(&view, |h, _| {
            assert_eq!(
                h.selected,
                BTreeSet::from(["other".to_string(), "gamma-2".to_string()])
            );
        });

        // #871: Clearing the query immediately shows aardvark without stale deferral.
        for _ in 0..7 {
            visual_cx.simulate_keystrokes("backspace");
        }
        visual_cx.run_until_parked();
        draw_frames(&mut visual_cx, 2);
        assert!(visual_cx.debug_bounds("proj-filter-opt-aardvark").is_some());

        // #917: Clicking a selected row toggles it off while keeping the popover open.
        let other_row = visual_cx
            .debug_bounds("proj-filter-opt-other")
            .expect("other row bounds");
        visual_cx.simulate_click(other_row.center(), Modifiers::none());
        visual_cx.run_until_parked();
        draw_frames(&mut visual_cx, 2);
        visual_cx.read_entity(&view, |h, _| {
            assert_eq!(h.selected, BTreeSet::from(["gamma-2".to_string()]));
        });
        assert!(visual_cx.debug_bounds("proj-filter-list").is_some());

        // #923: Typing right after a mouse click still filters the search input.
        visual_cx.simulate_keystrokes("a a r");
        visual_cx.run_until_parked();
        draw_frames(&mut visual_cx, 2);
        assert!(visual_cx.debug_bounds("proj-filter-opt-aardvark").is_some());
        assert!(visual_cx.debug_bounds("proj-filter-opt-other").is_none());

        // #917: Escape dismisses and resets the query on reopen.
        visual_cx.simulate_keystrokes("escape");
        visual_cx.run_until_parked();
        draw_frames(&mut visual_cx, 2);
        assert!(visual_cx.debug_bounds("proj-filter-list").is_none());
        let trigger = visual_cx
            .debug_bounds("proj-filter-trigger")
            .expect("trigger bounds after escape");
        visual_cx.simulate_click(trigger.center(), Modifiers::none());
        visual_cx.run_until_parked();
        draw_frames(&mut visual_cx, 2);
        assert!(visual_cx.debug_bounds("proj-filter-opt-other").is_some());

        // #917: Up from row 0 wraps to last option (gamma-2).
        visual_cx.simulate_keystrokes("up enter");
        visual_cx.run_until_parked();
        draw_frames(&mut visual_cx, 2);
        visual_cx.read_entity(&view, |h, _| {
            assert!(h.selected.is_empty());
        });

        // #917: Outside click dismisses the popover and resets active query.
        visual_cx.simulate_keystrokes("g a m");
        visual_cx.run_until_parked();
        draw_frames(&mut visual_cx, 2);
        let outside = visual_cx
            .debug_bounds("proj-filter-outside")
            .expect("outside bounds");
        visual_cx.simulate_click(outside.center(), Modifiers::none());
        visual_cx.run_until_parked();
        draw_frames(&mut visual_cx, 2);
        assert!(visual_cx.debug_bounds("proj-filter-list").is_none());
    }

    #[gpui::test]
    async fn project_filter_recovers_zero_match_and_adds_custom_slug(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let slot: std::rc::Rc<std::cell::RefCell<Option<Entity<FilterHarness>>>> =
            std::rc::Rc::new(std::cell::RefCell::new(None));
        let slot_copy = std::rc::Rc::clone(&slot);
        let handle = cx.add_window(|window, cx| {
            let v = cx.new(|_| FilterHarness {
                options: vec!["alpha".to_string(), "beta".to_string()],
                selected: BTreeSet::new(),
                added: Vec::new(),
            });
            *slot_copy.borrow_mut() = Some(v.clone());
            Root::new(v, window, cx)
        });
        let view = slot.borrow().clone().expect("filter harness");
        let mut visual_cx = gpui::VisualTestContext::from_window(handle.into(), cx);
        draw_frames(&mut visual_cx, 2);

        let trigger = visual_cx
            .debug_bounds("proj-filter-trigger")
            .expect("trigger bounds");
        visual_cx.simulate_click(trigger.center(), Modifiers::none());
        visual_cx.run_until_parked();
        draw_frames(&mut visual_cx, 2);

        // #911 / #926: Pressing Enter when zero options match adds the custom slug and keeps focus.
        visual_cx.simulate_keystrokes("n e w s l u g enter");
        visual_cx.run_until_parked();
        draw_frames(&mut visual_cx, 2);
        visual_cx.read_entity(&view, |h, _| {
            assert_eq!(h.added, vec!["newslug"]);
            assert!(h.selected.contains("newslug"));
        });
        assert!(visual_cx.debug_bounds("proj-filter-opt-alpha").is_some());

        visual_cx.simulate_keystrokes("z z z");
        visual_cx.run_until_parked();
        draw_frames(&mut visual_cx, 2);
        assert!(visual_cx.debug_bounds("proj-filter-add-custom").is_some());

        // #891: Live match arriving while filtered list is empty highlights row 0 so Enter toggles it.
        visual_cx.update(|_, cx| {
            view.update(cx, |h, cx| {
                h.options.push("zzz-live".to_string());
                cx.notify();
            });
        });
        visual_cx.run_until_parked();
        draw_frames(&mut visual_cx, 2);
        visual_cx.simulate_keystrokes("enter");
        visual_cx.run_until_parked();
        visual_cx.read_entity(&view, |h, _| {
            assert!(h.selected.contains("zzz-live"));
        });

        // #923: Clicking Add custom clears input and restores focus so immediate typing selects beta.
        let add_btn = visual_cx
            .debug_bounds("proj-filter-add-custom")
            .expect("add custom bounds");
        visual_cx.simulate_click(add_btn.center(), Modifiers::none());
        visual_cx.run_until_parked();
        draw_frames(&mut visual_cx, 2);
        visual_cx.read_entity(&view, |h, _| {
            assert_eq!(h.added, vec!["newslug", "zzz"]);
            assert!(h.selected.contains("zzz"));
        });
        visual_cx.simulate_keystrokes("b e t a enter");
        visual_cx.run_until_parked();
        draw_frames(&mut visual_cx, 2);
        visual_cx.read_entity(&view, |h, _| {
            assert!(h.selected.contains("beta"));
        });

        // #917: Dismiss the popover so pills below are clickable, then remove one pill and clear all.
        visual_cx.simulate_keystrokes("escape");
        visual_cx.run_until_parked();
        draw_frames(&mut visual_cx, 2);
        let newslug_pill = visual_cx
            .debug_bounds("proj-filter-selected-newslug")
            .expect("newslug pill bounds");
        visual_cx.simulate_click(newslug_pill.center(), Modifiers::none());
        visual_cx.run_until_parked();
        draw_frames(&mut visual_cx, 2);
        visual_cx.read_entity(&view, |h, _| {
            assert!(!h.selected.contains("newslug"));
            assert!(h.selected.len() >= 2);
        });
        let clear_all = visual_cx
            .debug_bounds("proj-filter-clear-all")
            .expect("clear-all pill button bounds");
        visual_cx.simulate_click(clear_all.center(), Modifiers::none());
        visual_cx.run_until_parked();
        draw_frames(&mut visual_cx, 2);
        visual_cx.read_entity(&view, |h, _| {
            assert!(h.selected.is_empty());
        });

        // #966: With a partial match present, Enter selects the match and arrow nav reaches Add.
        visual_cx.update(|_, cx| {
            view.update(cx, |h, cx| {
                h.options.push("qqq-live".to_string());
                h.selected.clear();
                h.added.clear();
                cx.notify();
            });
        });
        let trigger = visual_cx
            .debug_bounds("proj-filter-trigger")
            .expect("trigger bounds for #966");
        visual_cx.simulate_click(trigger.center(), Modifiers::none());
        visual_cx.run_until_parked();
        draw_frames(&mut visual_cx, 2);
        visual_cx.simulate_keystrokes("q q q enter");
        visual_cx.run_until_parked();
        draw_frames(&mut visual_cx, 2);
        visual_cx.read_entity(&view, |h, _| {
            assert!(h.selected.contains("qqq-live"));
            assert!(h.added.is_empty());
        });
        visual_cx.simulate_keystrokes("down enter");
        visual_cx.run_until_parked();
        draw_frames(&mut visual_cx, 2);
        visual_cx.read_entity(&view, |h, _| {
            assert_eq!(h.added, vec!["qqq"]);
            assert!(h.selected.contains("qqq"));
        });
        visual_cx.simulate_keystrokes("escape");
        visual_cx.run_until_parked();
        draw_frames(&mut visual_cx, 2);

        // #991: When Add custom is highlighted and a live update inserts the exact match,
        // Enter selects the exact match instead of falling through to the first partial match.
        visual_cx.update(|_, cx| {
            view.update(cx, |h, cx| {
                h.options = vec!["alpha-api".to_string()];
                h.selected.clear();
                h.added.clear();
                cx.notify();
            });
        });
        let trigger = visual_cx
            .debug_bounds("proj-filter-trigger")
            .expect("trigger bounds for #991");
        visual_cx.simulate_click(trigger.center(), Modifiers::none());
        visual_cx.run_until_parked();
        draw_frames(&mut visual_cx, 2);
        visual_cx.simulate_keystrokes("a p i down");
        visual_cx.run_until_parked();
        draw_frames(&mut visual_cx, 2);
        visual_cx.update(|_, cx| {
            view.update(cx, |h, cx| {
                h.options.push("api".to_string());
                cx.notify();
            });
        });
        visual_cx.run_until_parked();
        draw_frames(&mut visual_cx, 2);
        visual_cx.simulate_keystrokes("enter");
        visual_cx.run_until_parked();
        draw_frames(&mut visual_cx, 2);
        visual_cx.read_entity(&view, |h, _| {
            assert!(
                h.selected.contains("api"),
                "exact match inserted while Add is active must be selected, got {:?}",
                h.selected
            );
            assert!(
                !h.selected.contains("alpha-api"),
                "partial match must not steal selection from exact match, got {:?}",
                h.selected
            );
            assert!(
                h.added.is_empty(),
                "exact match selection must not invoke on_add_custom, got {:?}",
                h.added
            );
        });
    }
}
