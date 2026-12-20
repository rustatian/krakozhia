use std::collections::BTreeSet;
use std::rc::Rc;

use gpui::{
    AnyElement, App, AppContext as _, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    px,
};
use gpui_component::combobox::{Combobox, ComboboxState};
use gpui_component::searchable_list::SearchableVec;
use gpui_component::{Sizable as _, h_flex};
use gpui_kit_assets::IconName;

use crate::assets::{ICON_MICRO, lucide_icon};
use crate::theme::ThemePalette;

use super::kit::{ActionButtonSpec, ActionSize, ActionVariant, Metrics, action_button};

/// Shared searchable multi-select combobox state holding project slug strings.
pub type ProjectComboboxState = ComboboxState<SearchableVec<SharedString>>;

/// Creates an empty searchable multi-select project combobox.
pub fn new_project_combobox(window: &mut Window, cx: &mut App) -> Entity<ProjectComboboxState> {
    cx.new(|cx| {
        ComboboxState::new(
            SearchableVec::new(Vec::<SharedString>::new()),
            Vec::new(),
            window,
            cx,
        )
        .multiple(true)
        .searchable(true)
    })
}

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

/// Synchronizes combobox items and selected values without emitting `ComboboxEvent::Change`.
pub fn sync_project_combobox(
    combobox: &Entity<ProjectComboboxState>,
    options: &[String],
    selected: &BTreeSet<String>,
    window: &mut Window,
    cx: &mut App,
) {
    let items: Vec<SharedString> = options.iter().cloned().map(SharedString::from).collect();
    let values: Vec<SharedString> = selected.iter().cloned().map(SharedString::from).collect();
    combobox.update(cx, |state, cx| {
        state.set_items(SearchableVec::new(items), window, cx);
        state.set_selected_values(&values, window, cx);
    });
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProjectComboboxSyncKind {
    Clean,
    Items,
    Full,
}

/// Tracks which portions of a project combobox need synchronization before render.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProjectComboboxSync {
    pending: ProjectComboboxSyncKind,
    last_synced_options: Vec<String>,
}

impl ProjectComboboxSync {
    pub(crate) fn new_items() -> Self {
        Self {
            pending: ProjectComboboxSyncKind::Items,
            last_synced_options: Vec::new(),
        }
    }

    pub(crate) fn is_clean(&self) -> bool {
        self.pending == ProjectComboboxSyncKind::Clean
    }

    pub(crate) fn mark_items(&mut self) {
        if self.pending == ProjectComboboxSyncKind::Clean {
            self.pending = ProjectComboboxSyncKind::Items;
        }
    }

    pub(crate) fn mark_full(&mut self) {
        self.pending = ProjectComboboxSyncKind::Full;
    }
}

fn options_matching_query<'a>(options: &'a [String], query_lower: &str) -> Vec<&'a str> {
    options
        .iter()
        .map(String::as_str)
        .filter(|item| item.to_lowercase().contains(query_lower))
        .collect()
}

/// Synchronizes combobox items and selected values according to `sync`.
/// Defers unrelated `Items` updates while a search query is active so keyboard highlight stays put.
pub(crate) fn sync_project_combobox_if_dirty(
    combobox: &Entity<ProjectComboboxState>,
    options: &[String],
    selected: &BTreeSet<String>,
    sync: &mut ProjectComboboxSync,
    window: &mut Window,
    cx: &mut App,
) {
    let mode = sync.pending;
    match mode {
        ProjectComboboxSyncKind::Clean => {}
        ProjectComboboxSyncKind::Full => {
            sync_project_combobox(combobox, options, selected, window, cx);
            sync.last_synced_options = options.to_vec();
            sync.pending = ProjectComboboxSyncKind::Clean;
        }
        ProjectComboboxSyncKind::Items => {
            let active_query = combobox.read(cx).query(cx);
            if !active_query.trim().is_empty() {
                let query_lower = active_query.to_lowercase();
                if options_matching_query(&sync.last_synced_options, &query_lower)
                    == options_matching_query(options, &query_lower)
                {
                    return;
                }
            }
            let items: Vec<SharedString> =
                options.iter().cloned().map(SharedString::from).collect();
            combobox.update(cx, |state, cx| {
                state.set_items(SearchableVec::new(items), window, cx);
                if !active_query.trim().is_empty() {
                    state.set_query(active_query, window, cx);
                }
            });
            sync.last_synced_options = options.to_vec();
            sync.pending = ProjectComboboxSyncKind::Clean;
        }
    }
}

/// Converts a combobox value slice into a trimmed non-empty sorted set.
pub fn selected_set_from_values(values: &[SharedString]) -> BTreeSet<String> {
    values
        .iter()
        .map(|v| v.as_ref().trim())
        .filter(|v| !v.is_empty())
        .map(str::to_string)
        .collect()
}

/// Callback invoked when the user adds a custom unlisted project slug from the search query.
pub type AddProjectHandler = Rc<dyn Fn(String, &mut Window, &mut App)>;
/// Callback invoked when the user removes one selected project tag pill.
pub type RemoveProjectHandler = Rc<dyn Fn(String, &mut Window, &mut App)>;
/// Callback invoked when the user clears all selected project tags.
pub type ClearProjectsHandler = Rc<dyn Fn(&mut Window, &mut App)>;

/// Renders a compact searchable multi-select project filter combobox with custom-slug footer action.
pub fn render_project_combobox(
    id_prefix: &'static str,
    combobox: &Entity<ProjectComboboxState>,
    options: &[String],
    palette: ThemePalette,
    cx: &App,
    on_add_custom: AddProjectHandler,
) -> AnyElement {
    let query = combobox.read(cx).query(cx).trim().to_string();
    let show_add = !query.is_empty() && !options.iter().any(|opt| opt == &query);
    let footer_id = SharedString::from(format!("{id_prefix}-add-custom"));

    let mut combobox_el = Combobox::new(combobox)
        .small()
        .h(px(Metrics::BTN_H))
        .rounded(px(Metrics::RADIUS_MD))
        .bg(palette.surface_2)
        .border_color(palette.border)
        .icon(IconName::Tag)
        .placeholder("Filter projects...")
        .search_placeholder("Search projects...")
        .cleanable(true)
        .highlight_matches(true)
        .menu_width(px(260.))
        .menu_max_h(px(300.))
        .empty(move |_, _| {
            div()
                .px(px(10.))
                .py(px(8.))
                .text_size(px(Metrics::TYPE_DESC))
                .text_color(palette.fg_muted)
                .child("No matching projects")
        });
    if show_add {
        combobox_el = combobox_el.footer(move |_, _| {
            let on_add = Rc::clone(&on_add_custom);
            let query_for_click = query.clone();
            let label = format!("Add \"{query}\"");
            div()
                .id(footer_id.clone())
                .w_full()
                .px(px(8.))
                .py(px(6.))
                .rounded(px(Metrics::RADIUS_SM))
                .flex()
                .items_center()
                .gap(px(6.))
                .cursor_pointer()
                .text_size(px(Metrics::TYPE_DESC))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(palette.accent)
                .hover(move |s| s.bg(palette.hover))
                .on_click(move |_, window, cx| {
                    on_add(query_for_click.clone(), window, cx);
                })
                .child(lucide_icon(IconName::Plus, px(ICON_MICRO), palette.accent))
                .child(div().min_w_0().truncate().child(label))
                .into_any_element()
        });
    }

    div()
        .w(px(230.))
        .min_w_0()
        .child(combobox_el)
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
                .font_weight(gpui::FontWeight::MEDIUM)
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
    use gpui::{Context, Modifiers, Render, TestAppContext, point};
    use gpui_component::Root;
    use gpui_component::searchable_list::SearchableVec;

    use super::*;
    use crate::test_support::draw_frames;

    struct ComboboxHarness {
        combobox: Entity<ProjectComboboxState>,
    }

    impl Render for ComboboxHarness {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .child(div().w(px(220.)).child(Combobox::new(&self.combobox)))
        }
    }

    #[gpui::test]
    async fn items_sync_preserves_active_project_search_query(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let combobox_slot: std::rc::Rc<std::cell::RefCell<Option<Entity<ProjectComboboxState>>>> =
            std::rc::Rc::new(std::cell::RefCell::new(None));
        let slot_copy = std::rc::Rc::clone(&combobox_slot);
        let handle = cx.add_window(|window, cx| {
            let combobox = new_project_combobox(window, cx);
            combobox.update(cx, |state, cx| {
                state.set_items(
                    SearchableVec::new(vec![
                        SharedString::from("other"),
                        SharedString::from("alpha"),
                        SharedString::from("beta"),
                    ]),
                    window,
                    cx,
                );
                state.set_selected_values(&[SharedString::from("other")], window, cx);
            });
            *slot_copy.borrow_mut() = Some(combobox.clone());
            let view = cx.new(|_| ComboboxHarness { combobox });
            Root::new(view, window, cx)
        });
        let combobox = combobox_slot.borrow().clone().expect("combobox created");
        let mut visual_cx = gpui::VisualTestContext::from_window(handle.into(), cx);
        draw_frames(&mut visual_cx, 2);

        visual_cx.simulate_click(point(px(80.), px(16.)), Modifiers::none());
        visual_cx.run_until_parked();
        draw_frames(&mut visual_cx, 2);

        // #868: Query 'gam' has zero matches before sync, so Enter selects 'gamma' only if set_query ran.
        visual_cx.update(|window, cx| {
            combobox.update(cx, |state, cx| {
                state.set_query("gam", window, cx);
            });
        });
        visual_cx.run_until_parked();
        draw_frames(&mut visual_cx, 2);

        let mut selected = BTreeSet::new();
        selected.insert("other".to_string());
        let mut sync = ProjectComboboxSync::new_items();
        let updated_options = vec![
            "other".to_string(),
            "alpha".to_string(),
            "beta".to_string(),
            "gamma".to_string(),
        ];
        visual_cx.update(|window, cx| {
            sync_project_combobox_if_dirty(
                &combobox,
                &updated_options,
                &selected,
                &mut sync,
                window,
                cx,
            );
        });
        visual_cx.run_until_parked();
        draw_frames(&mut visual_cx, 2);

        visual_cx.simulate_keystrokes("enter");
        visual_cx.run_until_parked();
        draw_frames(&mut visual_cx, 2);

        visual_cx.update(|_, cx| {
            let state = combobox.read(cx);
            assert_eq!(state.query(cx).as_ref(), "gam");
            assert_eq!(
                state.selected_values(),
                vec![SharedString::from("other"), SharedString::from("gamma")],
                "items sync must preserve non-matching selection and re-apply query so Enter picks gamma"
            );
        });
    }

    #[gpui::test]
    async fn items_sync_defers_unrelated_insertion_while_query_is_active(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let combobox_slot: std::rc::Rc<std::cell::RefCell<Option<Entity<ProjectComboboxState>>>> =
            std::rc::Rc::new(std::cell::RefCell::new(None));
        let slot_copy = std::rc::Rc::clone(&combobox_slot);
        let handle = cx.add_window(|window, cx| {
            let combobox = new_project_combobox(window, cx);
            *slot_copy.borrow_mut() = Some(combobox.clone());
            let view = cx.new(|_| ComboboxHarness { combobox });
            Root::new(view, window, cx)
        });
        let combobox = combobox_slot.borrow().clone().expect("combobox created");
        let mut visual_cx = gpui::VisualTestContext::from_window(handle.into(), cx);
        let initial_options = vec!["api-a".to_string(), "api-b".to_string()];
        let selected = BTreeSet::new();
        let mut sync = ProjectComboboxSync::new_items();
        visual_cx.update(|window, cx| {
            sync_project_combobox_if_dirty(
                &combobox,
                &initial_options,
                &selected,
                &mut sync,
                window,
                cx,
            );
        });
        draw_frames(&mut visual_cx, 2);

        visual_cx.simulate_click(point(px(80.), px(16.)), Modifiers::none());
        visual_cx.run_until_parked();
        draw_frames(&mut visual_cx, 2);
        visual_cx.update(|window, cx| {
            combobox.update(cx, |state, cx| {
                state.set_query("api", window, cx);
            });
        });
        visual_cx.run_until_parked();
        draw_frames(&mut visual_cx, 2);
        visual_cx.simulate_keystrokes("down");
        visual_cx.run_until_parked();
        draw_frames(&mut visual_cx, 2);

        // #857: Unrelated project insertion defers sync so highlighted 'api-b' stays active.
        let with_unrelated = vec![
            "api-a".to_string(),
            "api-b".to_string(),
            "unrelated".to_string(),
        ];
        sync.mark_items();
        visual_cx.update(|window, cx| {
            sync_project_combobox_if_dirty(
                &combobox,
                &with_unrelated,
                &selected,
                &mut sync,
                window,
                cx,
            );
        });
        assert!(
            !sync.is_clean(),
            "unrelated items update must stay deferred while query matches are unchanged"
        );
        visual_cx.simulate_keystrokes("enter");
        visual_cx.run_until_parked();
        draw_frames(&mut visual_cx, 2);
        visual_cx.update(|_, cx| {
            assert_eq!(
                combobox.read(cx).selected_values(),
                vec![SharedString::from("api-b")]
            );
        });

        // Clearing the query flushes the deferred update.
        visual_cx.update(|window, cx| {
            combobox.update(cx, |state, cx| state.set_query("", window, cx));
            sync_project_combobox_if_dirty(
                &combobox,
                &with_unrelated,
                &selected,
                &mut sync,
                window,
                cx,
            );
        });
        assert!(sync.is_clean());
    }
}
