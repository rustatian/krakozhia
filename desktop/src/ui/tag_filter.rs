use std::collections::BTreeSet;
use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    Anchor, AnyElement, App, Entity, FocusHandle, Focusable as _, FontWeight,
    InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, ScrollHandle,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Window, div, point,
    px,
};
use gpui_component::h_flex;
use gpui_component::input::InputState;
use gpui_component::popover::Popover;
use gpui_component::scroll::Scrollbar;
use gpui_component::v_flex;
use gpui_kit_assets::IconName;

use crate::assets::{ICON_MICRO, lucide_icon};
use crate::theme::ThemePalette;

use super::kit::{
    ActionButtonSpec, ActionSize, ActionVariant, DropdownButtonSpec, Metrics, action_button,
    compact_search_box, dismiss_select_menu, dropdown_button, scroll_select_menu_row_into_view,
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
    pub options: &'a [String],
    pub selected: &'a BTreeSet<String>,
    pub palette: ThemePalette,
}

/// Action callbacks for the searchable multi-select project filter popover.
pub struct ProjectFilterHandlers {
    pub on_toggle: ToggleProjectHandler,
    pub on_add_custom: AddProjectHandler,
    pub on_clear: ClearProjectsHandler,
}

struct ProjectFilterRuntimeState {
    needs_focus: bool,
    active_ix: Option<usize>,
    active_key: Option<String>,
    pending_scroll_ix: Option<usize>,
    last_query: String,
    search: Entity<InputState>,
    focus_handle: FocusHandle,
    _open_sub: Subscription,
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
    let options: Rc<Vec<String>> = Rc::new(spec.options.to_vec());
    let selected = spec.selected.clone();
    let palette = spec.palette;
    let has_selection = !selected.is_empty();
    let trigger_label = project_filter_trigger_label(&selected);
    let trigger_id = SharedString::from(format!("{id_prefix}-trigger"));
    let clear_id = SharedString::from(format!("{id_prefix}-trigger-clear"));
    let popover_id = SharedString::from(format!("{id_prefix}-popover"));
    let on_clear_trigger = Rc::clone(&handlers.on_clear);

    let trigger = dropdown_button(DropdownButtonSpec {
        id: trigger_id,
        label: trigger_label.into(),
        icon: Some(IconName::Tag),
        size: ActionSize::Standard,
        disabled: false,
        tooltip: None,
        palette,
    });

    let popover = Popover::new(popover_id)
        .anchor(Anchor::TopRight)
        .offset(px(6.))
        .p(px(5.))
        .rounded(px(Metrics::RADIUS_XL))
        .bg(palette.surface_elevated)
        .border_1()
        .border_color(palette.border_strong)
        .w(px(260.))
        .trigger(trigger)
        .content(move |_state, window, cx| {
            let popover_entity = cx.entity();
            let search_state = window.use_keyed_state(
                SharedString::from(format!("project-filter-search:{id_prefix}")),
                cx,
                |window, cx| InputState::new(window, cx).placeholder("Search projects..."),
            );
            let scroll_state = window.use_keyed_state(
                SharedString::from(format!("project-filter-scroll:{id_prefix}")),
                cx,
                |_, _| ScrollHandle::new(),
            );
            let runtime_state = window.use_keyed_state(
                SharedString::from(format!("project-filter-runtime:{id_prefix}")),
                cx,
                {
                    let popover_obs = popover_entity.clone();
                    let scroll_obs = scroll_state.clone();
                    let search_obs = search_state.clone();
                    move |window, cx| {
                        let focus_handle = cx.focus_handle();
                        let sub = cx.observe_in(
                            &popover_obs,
                            window,
                            move |this: &mut ProjectFilterRuntimeState, pop, window, cx| {
                                if !pop.read(cx).is_open() {
                                    this.needs_focus = true;
                                    this.active_ix = None;
                                    this.active_key = None;
                                    this.pending_scroll_ix = None;
                                    this.last_query.clear();
                                    scroll_obs.read(cx).set_offset(point(px(0.), px(0.)));
                                    this.search.update(cx, |state, cx| {
                                        if !state.value().is_empty() {
                                            state.set_value("", window, cx);
                                        }
                                    });
                                }
                            },
                        );
                        ProjectFilterRuntimeState {
                            needs_focus: true,
                            active_ix: None,
                            active_key: None,
                            pending_scroll_ix: None,
                            last_query: String::new(),
                            search: search_obs,
                            focus_handle,
                            _open_sub: sub,
                        }
                    }
                },
            );

            let scroll_handle = scroll_state.read(cx).clone();
            let raw_trimmed = search_state.read(cx).value().trim().to_string();
            let query_lower = raw_trimmed.to_lowercase();
            let filtered_indices: Rc<Vec<usize>> = Rc::new(
                options
                    .iter()
                    .enumerate()
                    .filter(|(_, slug)| {
                        query_lower.is_empty() || slug.to_lowercase().contains(&query_lower)
                    })
                    .map(|(ix, _)| ix)
                    .collect(),
            );
            let slug_at = |row_pos: usize| {
                filtered_indices
                    .get(row_pos)
                    .and_then(|&orig_idx| options.get(orig_idx))
                    .cloned()
            };

            let focus_handle = runtime_state.read(cx).focus_handle.clone();
            let mut active_ix = runtime_state.read(cx).active_ix;
            let active_key = runtime_state.read(cx).active_key.clone();
            let needs_focus = runtime_state.read(cx).needs_focus;
            let query_changed = runtime_state.read(cx).last_query != query_lower;

            if needs_focus {
                let initial_ix = (!filtered_indices.is_empty()).then_some(0);
                let initial_key = initial_ix.and_then(slug_at);
                runtime_state.update(cx, |state, _| {
                    state.needs_focus = false;
                    state.active_ix = initial_ix;
                    state.active_key = initial_key;
                    state.pending_scroll_ix = initial_ix;
                    state.last_query = query_lower.clone();
                });
                active_ix = initial_ix;
                let focus_target = search_state.focus_handle(cx);
                window.defer(cx, move |window, cx| {
                    focus_target.focus(window, cx);
                });
            } else if query_changed {
                let next_ix = (!filtered_indices.is_empty()).then_some(0);
                let next_key = next_ix.and_then(slug_at);
                runtime_state.update(cx, |state, _| {
                    state.active_ix = next_ix;
                    state.active_key = next_key;
                    state.pending_scroll_ix = None;
                    state.last_query = query_lower.clone();
                });
                active_ix = next_ix;
                scroll_handle.set_offset(point(px(0.), px(0.)));
            } else {
                let matched_by_key = active_key
                    .as_ref()
                    .and_then(|key| filtered_indices.iter().position(|&ix| &options[ix] == key));
                let resolved_ix = matched_by_key
                    .or_else(|| {
                        active_ix.and_then(|ix| {
                            filtered_indices
                                .len()
                                .checked_sub(1)
                                .map(|last| ix.min(last))
                        })
                    })
                    .or_else(|| (!filtered_indices.is_empty()).then_some(0));
                let resolved_key = resolved_ix.and_then(slug_at);
                if resolved_ix != active_ix || resolved_key != active_key {
                    let reveal_ix = (resolved_ix != active_ix).then_some(resolved_ix).flatten();
                    runtime_state.update(cx, |state, _| {
                        state.active_ix = resolved_ix;
                        state.active_key = resolved_key;
                        state.pending_scroll_ix = reveal_ix;
                    });
                    active_ix = resolved_ix;
                }
            }
            let pending_scroll_ix = runtime_state.read(cx).pending_scroll_ix;
            let needs_scroll = filtered_indices.len() > 8;

            let mut list_rows = v_flex()
                .w_full()
                .min_w_0()
                .gap(px(2.))
                .when(needs_scroll, |el| el.pr(px(10.)));
            if filtered_indices.is_empty() {
                list_rows = list_rows.child(
                    div()
                        .h(px(32.))
                        .px(px(10.))
                        .flex()
                        .items_center()
                        .text_size(px(Metrics::TYPE_DESC))
                        .text_color(palette.fg_subtle)
                        .child("No matching projects"),
                );
            } else {
                for (row_pos, &orig_idx) in filtered_indices.iter().enumerate() {
                    let slug = &options[orig_idx];
                    let is_selected = selected.contains(slug);
                    let is_active = active_ix == Some(row_pos);
                    let row_id = SharedString::from(format!("{id_prefix}-opt-{slug}"));
                    let row_dbg = row_id.clone();
                    let row_slug = slug.clone();
                    let on_toggle = Rc::clone(&handlers.on_toggle);
                    list_rows = list_rows.child(
                        div()
                            .id(row_id)
                            .debug_selector(move || row_dbg.to_string())
                            .w_full()
                            .min_w_0()
                            .h(px(32.))
                            .px(px(10.))
                            .rounded(px(Metrics::RADIUS_MD))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.))
                            .cursor_pointer()
                            .when(is_active, |el| el.bg(palette.surface_3))
                            .when(!is_active && is_selected, |el| el.bg(palette.hover))
                            .hover(move |s| s.bg(palette.surface_3))
                            .on_click(move |_, window, cx| {
                                on_toggle(row_slug.clone(), window, cx);
                            })
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(Metrics::TYPE_UI))
                                    .font_weight(if is_selected {
                                        FontWeight::MEDIUM
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .text_color(palette.fg)
                                    .child(slug.clone()),
                            )
                            .child(
                                div()
                                    .w(px(14.))
                                    .flex_shrink_0()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .when(is_selected, |slot| {
                                        slot.child(lucide_icon(
                                            IconName::Check,
                                            px(13.),
                                            palette.fg,
                                        ))
                                    }),
                            ),
                    );
                }
            }

            let show_add =
                !raw_trimmed.is_empty() && !options.iter().any(|opt| opt == &raw_trimmed);
            let footer_id = SharedString::from(format!("{id_prefix}-add-custom"));
            let search_debug_id = format!("{id_prefix}-search");
            let list_debug_id = format!("{id_prefix}-list");
            let key_options = Rc::clone(&options);
            let key_filtered = Rc::clone(&filtered_indices);
            let key_runtime = runtime_state.clone();
            let key_scroll = scroll_handle.clone();
            let key_search = search_state.clone();
            let key_popover = popover_entity;
            let key_on_toggle = Rc::clone(&handlers.on_toggle);
            let footer_search = search_state.clone();
            let on_add_custom = Rc::clone(&handlers.on_add_custom);

            v_flex()
                .w_full()
                .min_w_0()
                .track_focus(&focus_handle)
                .capture_key_down(move |ev: &KeyDownEvent, window, cx| {
                    let mods = ev.keystroke.modifiers;
                    if mods.control || mods.alt || mods.platform || mods.function || mods.shift {
                        return;
                    }
                    match ev.keystroke.key.as_str() {
                        "down" => {
                            if !key_filtered.is_empty() {
                                let len = key_filtered.len();
                                let next_ix = key_runtime
                                    .read(cx)
                                    .active_ix
                                    .map_or(0, |ix| (ix + 1) % len);
                                let next_key = key_options[key_filtered[next_ix]].clone();
                                key_runtime.update(cx, |state, _| {
                                    state.active_ix = Some(next_ix);
                                    state.active_key = Some(next_key);
                                    state.pending_scroll_ix = None;
                                });
                                scroll_select_menu_row_into_view(&key_scroll, next_ix);
                                window.refresh();
                            }
                            cx.stop_propagation();
                        }
                        "up" => {
                            if !key_filtered.is_empty() {
                                let len = key_filtered.len();
                                let next_ix = key_runtime
                                    .read(cx)
                                    .active_ix
                                    .map_or(len - 1, |ix| if ix == 0 { len - 1 } else { ix - 1 });
                                let next_key = key_options[key_filtered[next_ix]].clone();
                                key_runtime.update(cx, |state, _| {
                                    state.active_ix = Some(next_ix);
                                    state.active_key = Some(next_key);
                                    state.pending_scroll_ix = None;
                                });
                                scroll_select_menu_row_into_view(&key_scroll, next_ix);
                                window.refresh();
                            }
                            cx.stop_propagation();
                        }
                        "enter" => {
                            let target = key_runtime
                                .read(cx)
                                .active_ix
                                .and_then(|ix| key_filtered.get(ix))
                                .and_then(|&orig_idx| key_options.get(orig_idx).cloned());
                            if let Some(slug) = target {
                                key_on_toggle(slug, window, cx);
                            }
                            cx.stop_propagation();
                        }
                        "escape" => {
                            dismiss_select_menu(&key_popover, Some(&key_search), window, cx);
                            cx.stop_propagation();
                        }
                        _ => {}
                    }
                })
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .mb(px(4.))
                        .pb(px(5.))
                        .border_b_1()
                        .border_color(palette.border_subtle)
                        .child(compact_search_box(
                            &search_state,
                            12.0,
                            None,
                            Some(search_debug_id),
                            palette,
                        )),
                )
                .child(
                    div()
                        .relative()
                        .w_full()
                        .min_w_0()
                        .child(
                            div()
                                .when_some(pending_scroll_ix, |el, ix| {
                                    let scroll_for_prepaint = scroll_handle.clone();
                                    let runtime_for_prepaint = runtime_state.clone();
                                    el.on_children_prepainted(move |_, window, cx| {
                                        if scroll_for_prepaint.bounds().size.height <= px(0.) {
                                            return;
                                        }
                                        let before = scroll_for_prepaint.offset().y;
                                        scroll_select_menu_row_into_view(&scroll_for_prepaint, ix);
                                        runtime_for_prepaint.update(cx, |state, _| {
                                            state.pending_scroll_ix = None;
                                        });
                                        if scroll_for_prepaint.offset().y != before {
                                            window.request_animation_frame();
                                        }
                                    })
                                })
                                .id(SharedString::from(list_debug_id.clone()))
                                .debug_selector(move || list_debug_id)
                                .w_full()
                                .min_w_0()
                                .max_h(px(300.))
                                .overflow_y_scroll()
                                .overflow_x_hidden()
                                .restrict_scroll_to_axis()
                                .track_scroll(&scroll_handle)
                                .child(list_rows),
                        )
                        .when(needs_scroll, |el| {
                            el.child(Scrollbar::vertical(&scroll_handle))
                        }),
                )
                .when(show_add, |el| {
                    let query_for_click = raw_trimmed.clone();
                    let label = format!("Add \"{raw_trimmed}\"");
                    el.child(
                        div()
                            .id(footer_id.clone())
                            .debug_selector(move || footer_id.to_string())
                            .w_full()
                            .mt(px(4.))
                            .px(px(8.))
                            .py(px(6.))
                            .border_t_1()
                            .border_color(palette.border_subtle)
                            .rounded(px(Metrics::RADIUS_SM))
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .cursor_pointer()
                            .text_size(px(Metrics::TYPE_DESC))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette.accent)
                            .hover(move |s| s.bg(palette.hover))
                            .on_click(move |_, window, cx| {
                                footer_search.update(cx, |state, cx| {
                                    state.set_value("", window, cx);
                                });
                                on_add_custom(query_for_click.clone(), window, cx);
                            })
                            .child(lucide_icon(IconName::Plus, px(ICON_MICRO), palette.accent))
                            .child(div().min_w_0().truncate().child(label)),
                    )
                })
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
        let on_remove = Rc::clone(&on_remove);
        let pill_id = SharedString::from(format!("{id_prefix}-selected-{proj}"));
        row = row.child(
            h_flex()
                .id(pill_id)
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
    use gpui::{AppContext as _, Context, Modifiers, Render, TestAppContext};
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
                .justify_end()
                .child(render_project_filter(
                    ProjectFilterSpec {
                        id_prefix: "proj-filter",
                        options: &self.options,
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
                            let e = entity;
                            move |_, cx| {
                                e.update(cx, |this, cx| {
                                    this.selected.clear();
                                    cx.notify();
                                });
                            }
                        }),
                    },
                ))
        }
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

        // #889: Leading and trailing whitespace is trimmed when matching options.
        visual_cx.simulate_keystrokes("  gam  ");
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
    }

    #[gpui::test]
    async fn project_filter_recovers_zero_match_and_adds_custom_slug(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let slot: std::rc::Rc<std::cell::RefCell<Option<Entity<FilterHarness>>>> =
            std::rc::Rc::new(std::cell::RefCell::new(None));
        let slot_copy = std::rc::Rc::clone(&slot);
        let handle = cx.add_window(|window, cx| {
            let v = cx.new(|_| FilterHarness {
                options: vec!["alpha".to_string()],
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

        visual_cx.simulate_keystrokes("zzz");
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

        // Clicking Add custom adds the trimmed slug and clears the search input.
        let add_btn = visual_cx
            .debug_bounds("proj-filter-add-custom")
            .expect("add custom bounds");
        visual_cx.simulate_click(add_btn.center(), Modifiers::none());
        visual_cx.run_until_parked();
        draw_frames(&mut visual_cx, 2);
        visual_cx.read_entity(&view, |h, _| {
            assert_eq!(h.added, vec!["zzz"]);
            assert!(h.selected.contains("zzz"));
        });
        assert!(visual_cx.debug_bounds("proj-filter-opt-alpha").is_some());
    }
}
