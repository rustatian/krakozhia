use std::collections::HashSet;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription,
    Task, Window, div, px,
};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};
use gpui_kit_assets::IconName;

use crate::api::{BuiltinSkillItem, GrpcClient, PromptTemplateItem, PromptsCatalog};
use crate::assets::{ICON_MICRO, lucide_icon};
use crate::theme::{MONO_FONT, ThemePalette, ToneStyle};
use crate::ui::kit::{
    ActionButtonSpec, ActionSize, ActionVariant, Metrics, action_button, copy_button, empty_state,
    error_panel, grouped_card, neutral_badge, pane_header, section_header, surface_card,
    tone_badge,
};

/// Events emitted from `PromptsView` to `AppShell`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptsViewEvent {
    OpenInstructions,
}

impl EventEmitter<PromptsViewEvent> for PromptsView {}

/// Read-only inspector for base reviewer prompt templates and bundled agent skills.
pub struct PromptsView {
    pub(crate) catalog: Option<PromptsCatalog>,
    pub(crate) filter_input: Entity<InputState>,
    pub(crate) filter_query: String,
    expanded_templates: HashSet<String>,
    expanded_skills: HashSet<String>,
    pub(crate) loading: bool,
    pub(crate) error: Option<String>,
    connected: bool,
    is_active: bool,
    load_generation: u64,
    connection_generation: u64,
    load_task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl PromptsView {
    /// Initializes the prompts inspector with local live search and collapsible sections.
    pub fn new(connected: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Filter prompt templates and skills...")
                .clean_on_escape()
        });
        let filter_sub = cx.subscribe(&filter_input, |this, input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change | InputEvent::PressEnter { .. }) {
                this.filter_query = input.read(cx).value().trim().to_ascii_lowercase();
                cx.notify();
            }
        });
        Self {
            catalog: None,
            filter_input,
            filter_query: String::new(),
            expanded_templates: HashSet::new(),
            expanded_skills: HashSet::new(),
            loading: false,
            error: None,
            connected,
            is_active: false,
            load_generation: 0,
            connection_generation: 0,
            load_task: None,
            _subscriptions: vec![filter_sub],
        }
    }

    /// Tracks active route state and loads `OpsService.GetPrompts` when entering `/prompts`.
    pub fn set_active(&mut self, active: bool, cx: &mut Context<Self>) {
        if self.is_active == active {
            return;
        }
        self.is_active = active;
        if active
            && self.connected
            && (self.catalog.is_none() || self.error.is_some())
            && self.load_task.is_none()
        {
            self.reload(cx);
        }
    }

    /// Resets loaded catalog across endpoint changes and clears active tasks.
    pub fn reset_for_connection(&mut self, connected: bool, cx: &mut Context<Self>) {
        self.load_generation = self.load_generation.wrapping_add(1);
        self.connection_generation = self.connection_generation.wrapping_add(1);
        self.load_task = None;
        self.catalog = None;
        self.expanded_templates.clear();
        self.expanded_skills.clear();
        self.loading = false;
        self.error = None;
        self.connected = connected;
        if connected && self.is_active {
            self.reload(cx);
        } else {
            cx.notify();
        }
    }

    /// Drops active RPC tasks when gRPC disconnects or fails authentication.
    pub fn disconnect_for_connection(&mut self, cx: &mut Context<Self>) {
        self.load_generation = self.load_generation.wrapping_add(1);
        self.connection_generation = self.connection_generation.wrapping_add(1);
        self.load_task = None;
        self.loading = false;
        self.connected = false;
        cx.notify();
    }

    /// Triggers reload on connection recovery when currently active and missing or errored.
    pub fn reload_if_needed_on_recovery(&mut self, cx: &mut Context<Self>) {
        self.connected = true;
        if self.is_active
            && (self.catalog.is_none() || self.error.is_some())
            && self.load_task.is_none()
        {
            self.reload(cx);
        }
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        if !self.connected {
            return;
        }
        self.load_generation = self.load_generation.wrapping_add(1);
        let load_gen = self.load_generation;
        let conn_gen = self.connection_generation;
        if self.catalog.is_none() {
            self.loading = true;
        }
        self.error = None;

        let call = cx.read_global::<GrpcClient, _>(|client, _| client.get_prompts());
        self.load_task = Some(cx.spawn(async move |view, cx| {
            let result = call.recv().await;
            let _ = view.update(cx, |this, cx| {
                if this.connection_generation != conn_gen || this.load_generation != load_gen {
                    return;
                }
                this.loading = false;
                this.load_task = None;
                match result {
                    Ok(catalog) => {
                        if this.expanded_templates.is_empty()
                            && let Some(first) = catalog.templates.first()
                        {
                            this.expanded_templates.insert(first.id.clone());
                        }
                        this.catalog = Some(catalog);
                        this.error = None;
                    }
                    Err(err) => {
                        this.error = Some(err.to_string());
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn toggle_template(&mut self, id: String, cx: &mut Context<Self>) {
        if !self.expanded_templates.remove(&id) {
            self.expanded_templates.insert(id);
        }
        cx.notify();
    }

    fn toggle_skill(&mut self, name: String, cx: &mut Context<Self>) {
        if !self.expanded_skills.remove(&name) {
            self.expanded_skills.insert(name);
        }
        cx.notify();
    }

    fn expand_all(&mut self, cx: &mut Context<Self>) {
        if let Some(cat) = &self.catalog {
            self.expanded_templates = cat.templates.iter().map(|t| t.id.clone()).collect();
            self.expanded_skills = cat.skills.iter().map(|s| s.name.clone()).collect();
        }
        cx.notify();
    }

    fn collapse_all(&mut self, cx: &mut Context<Self>) {
        self.expanded_templates.clear();
        self.expanded_skills.clear();
        cx.notify();
    }

    pub(crate) fn matches_template(&self, tpl: &PromptTemplateItem) -> bool {
        if self.filter_query.is_empty() {
            return true;
        }
        let q = &self.filter_query;
        tpl.id.to_ascii_lowercase().contains(q)
            || tpl.title.to_ascii_lowercase().contains(q)
            || tpl.description.to_ascii_lowercase().contains(q)
            || tpl.body_md.to_ascii_lowercase().contains(q)
    }

    pub(crate) fn matches_skill(&self, skill: &BuiltinSkillItem) -> bool {
        if self.filter_query.is_empty() {
            return true;
        }
        let q = &self.filter_query;
        skill.name.to_ascii_lowercase().contains(q)
            || skill.description.to_ascii_lowercase().contains(q)
            || skill.content_md.to_ascii_lowercase().contains(q)
    }
}

impl gpui::Render for PromptsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = ThemePalette::for_mode(cx.theme().mode);
        let has_catalog = self.catalog.is_some();

        let view_expand = cx.entity();
        let view_collapse = cx.entity();
        let view_agents = cx.entity();

        let right_actions = h_flex()
            .min_w_0()
            .flex_wrap()
            .items_center()
            .gap(px(8.))
            .child(
                div().w(px(220.)).min_w_0().child(
                    Input::new(&self.filter_input)
                        .small()
                        .h(px(Metrics::BTN_H))
                        .rounded(px(Metrics::RADIUS_MD)),
                ),
            )
            .child(action_button(
                ActionButtonSpec {
                    id: "prompts-expand-all".into(),
                    label: Some("Expand all".into()),
                    icon: None,
                    variant: ActionVariant::Secondary,
                    size: ActionSize::Standard,
                    disabled: !has_catalog,
                    tooltip: None,
                    palette,
                },
                move |_window, cx| {
                    view_expand.update(cx, |this, cx| this.expand_all(cx));
                },
            ))
            .child(action_button(
                ActionButtonSpec {
                    id: "prompts-collapse-all".into(),
                    label: Some("Collapse all".into()),
                    icon: None,
                    variant: ActionVariant::Secondary,
                    size: ActionSize::Standard,
                    disabled: !has_catalog,
                    tooltip: None,
                    palette,
                },
                move |_window, cx| {
                    view_collapse.update(cx, |this, cx| this.collapse_all(cx));
                },
            ))
            .child(action_button(
                ActionButtonSpec {
                    id: "prompts-edit-agents".into(),
                    label: Some("Edit AGENTS.md".into()),
                    icon: Some(IconName::ScrollText),
                    variant: ActionVariant::Primary,
                    size: ActionSize::Standard,
                    disabled: false,
                    tooltip: None,
                    palette,
                },
                move |_window, cx| {
                    view_agents.update(cx, |_, cx| cx.emit(PromptsViewEvent::OpenInstructions));
                },
            ))
            .into_any_element();

        let header = div()
            .flex_shrink_0()
            .w_full()
            .min_w_0()
            .px(px(Metrics::PAGE_EDGE))
            .py(px(8.))
            .bg(palette.surface)
            .border_b_1()
            .border_color(palette.border)
            .child(pane_header(
                "Agent prompts & skills",
                Some(
                    "Base reviewer prompt templates and bundled Krakozhia skills served over gRPC."
                        .into(),
                ),
                None,
                Some(right_actions),
                palette,
            ));

        let mut body = v_flex()
            .w_full()
            .min_w_0()
            .max_w(px(1100.))
            .gap(px(Metrics::SECTION_GAP));

        if let Some(err) = &self.error {
            body = body.child(error_panel(
                "prompts-view-error",
                err.clone(),
                palette,
                None,
            ));
        } else if !self.connected {
            body = body.child(surface_card(palette).child(empty_state(
                IconName::Unplug,
                "Connection required",
                "Connect to Krakozhia in Settings to inspect prompt templates and skills.",
                None,
                palette,
            )));
        } else if self.loading && self.catalog.is_none() {
            body = body.child(surface_card(palette).child(empty_state(
                IconName::FileCode,
                "Loading prompts",
                "Fetching OpsService.GetPrompts...",
                None,
                palette,
            )));
        }

        if let Some(cat) = &self.catalog {
            let filtered_templates: Vec<&PromptTemplateItem> = cat
                .templates
                .iter()
                .filter(|tpl| self.matches_template(tpl))
                .collect();
            let templates_card = if filtered_templates.is_empty() {
                surface_card(palette)
                    .child(empty_state(
                        IconName::FileCode,
                        "No matching templates",
                        "No prompt templates match the active filter.",
                        None,
                        palette,
                    ))
                    .into_any_element()
            } else {
                let rows = filtered_templates
                    .iter()
                    .enumerate()
                    .map(|(idx, tpl)| {
                        let expanded = self.expanded_templates.contains(&tpl.id);
                        let toggle_id = tpl.id.clone();
                        v_flex()
                            .w_full()
                            .min_w_0()
                            .child(
                                h_flex()
                                    .w_full()
                                    .min_w_0()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(8.))
                                    .px(px(14.))
                                    .py(px(6.))
                                    .child(
                                        h_flex()
                                            .id(SharedString::from(format!("prompt-tpl-{idx}")))
                                            .flex_1()
                                            .min_w_0()
                                            .px(px(6.))
                                            .py(px(4.))
                                            .ml(px(-6.))
                                            .rounded(px(Metrics::RADIUS_SM))
                                            .items_center()
                                            .gap(px(8.))
                                            .cursor_pointer()
                                            .hover(move |s| s.bg(palette.hover))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.toggle_template(toggle_id.clone(), cx);
                                            }))
                                            .child(div().flex_shrink_0().child(lucide_icon(
                                                if expanded {
                                                    IconName::ChevronDown
                                                } else {
                                                    IconName::ChevronRight
                                                },
                                                px(ICON_MICRO),
                                                palette.fg_muted,
                                            )))
                                            .child(
                                                div()
                                                    .min_w_0()
                                                    .text_size(px(Metrics::TYPE_UI))
                                                    .font_weight(gpui::FontWeight::MEDIUM)
                                                    .text_color(palette.fg)
                                                    .truncate()
                                                    .child(tpl.title.clone()),
                                            )
                                            .child(
                                                neutral_badge(tpl.id.clone(), palette)
                                                    .font_family(MONO_FONT),
                                            ),
                                    )
                                    .child(
                                        div().flex_shrink_0().child(
                                            copy_button(
                                                format!("copy-tpl-{idx}"),
                                                tpl.body_md.clone(),
                                                ActionSize::Row,
                                                palette,
                                            )
                                            .tooltip("Copy prompt template"),
                                        ),
                                    ),
                            )
                            .when(expanded, |el| {
                                el.child(
                                    v_flex()
                                        .w_full()
                                        .min_w_0()
                                        .px(px(14.))
                                        .pb(px(14.))
                                        .pt(px(8.))
                                        .border_t_1()
                                        .border_color(palette.border_subtle)
                                        .gap(px(8.))
                                        .when(!tpl.description.trim().is_empty(), |col| {
                                            col.child(
                                                div()
                                                    .text_size(px(Metrics::TYPE_DESC))
                                                    .text_color(palette.fg_muted)
                                                    .child(tpl.description.clone()),
                                            )
                                        })
                                        .child(
                                            div()
                                                .p(px(12.))
                                                .rounded(px(Metrics::RADIUS_MD))
                                                .bg(palette.bg)
                                                .border_1()
                                                .border_color(palette.border)
                                                .font_family(MONO_FONT)
                                                .text_size(px(Metrics::TYPE_DESC))
                                                .text_color(palette.fg)
                                                .child(tpl.body_md.clone()),
                                        ),
                                )
                            })
                            .into_any_element()
                    })
                    .collect();
                grouped_card(rows, palette)
            };

            let filtered_skills: Vec<&BuiltinSkillItem> = cat
                .skills
                .iter()
                .filter(|skill| self.matches_skill(skill))
                .collect();
            let skills_card = if filtered_skills.is_empty() {
                surface_card(palette)
                    .child(empty_state(
                        IconName::Sparkles,
                        "No matching skills",
                        "No bundled skills match the active filter.",
                        None,
                        palette,
                    ))
                    .into_any_element()
            } else {
                let rows = filtered_skills
                    .iter()
                    .enumerate()
                    .map(|(idx, skill)| {
                        let expanded = self.expanded_skills.contains(&skill.name);
                        let toggle_name = skill.name.clone();
                        v_flex()
                            .w_full()
                            .min_w_0()
                            .child(
                                h_flex()
                                    .w_full()
                                    .min_w_0()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(8.))
                                    .px(px(14.))
                                    .py(px(6.))
                                    .child(
                                        h_flex()
                                            .id(SharedString::from(format!("prompt-skill-{idx}")))
                                            .flex_1()
                                            .min_w_0()
                                            .px(px(6.))
                                            .py(px(4.))
                                            .ml(px(-6.))
                                            .rounded(px(Metrics::RADIUS_SM))
                                            .items_center()
                                            .gap(px(8.))
                                            .cursor_pointer()
                                            .hover(move |s| s.bg(palette.hover))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.toggle_skill(toggle_name.clone(), cx);
                                            }))
                                            .child(div().flex_shrink_0().child(lucide_icon(
                                                if expanded {
                                                    IconName::ChevronDown
                                                } else {
                                                    IconName::ChevronRight
                                                },
                                                px(ICON_MICRO),
                                                palette.fg_muted,
                                            )))
                                            .child(tone_badge(
                                                "skill",
                                                ToneStyle {
                                                    bg: palette.ai_bg,
                                                    border: palette.ai_border,
                                                    fg: palette.ai,
                                                },
                                            ))
                                            .child(
                                                div()
                                                    .flex_shrink_0()
                                                    .font_family(MONO_FONT)
                                                    .text_size(px(Metrics::TYPE_DESC))
                                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                                    .text_color(palette.fg)
                                                    .child(skill.name.clone()),
                                            )
                                            .when(!skill.description.trim().is_empty(), |row| {
                                                row.child(
                                                    div()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .text_size(px(Metrics::TYPE_DESC))
                                                        .text_color(palette.fg_muted)
                                                        .truncate()
                                                        .child(skill.description.clone()),
                                                )
                                            }),
                                    )
                                    .child(
                                        div().flex_shrink_0().child(
                                            copy_button(
                                                format!("copy-skill-{idx}"),
                                                skill.content_md.clone(),
                                                ActionSize::Row,
                                                palette,
                                            )
                                            .tooltip("Copy injected skill"),
                                        ),
                                    ),
                            )
                            .when(expanded, |el| {
                                el.child(
                                    v_flex()
                                        .w_full()
                                        .min_w_0()
                                        .px(px(14.))
                                        .pb(px(14.))
                                        .pt(px(8.))
                                        .border_t_1()
                                        .border_color(palette.border_subtle)
                                        .child(
                                            div()
                                                .p(px(12.))
                                                .rounded(px(Metrics::RADIUS_MD))
                                                .bg(palette.bg)
                                                .border_1()
                                                .border_color(palette.border)
                                                .font_family(MONO_FONT)
                                                .text_size(px(Metrics::TYPE_DESC))
                                                .text_color(palette.fg)
                                                .child(skill.content_md.clone()),
                                        ),
                                )
                            })
                            .into_any_element()
                    })
                    .collect();
                grouped_card(rows, palette)
            };

            body = body
                .child(
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .gap(px(Metrics::LABEL_GAP))
                        .child(section_header(
                            format!(
                                "Base reviewer prompt templates ({})",
                                filtered_templates.len()
                            ),
                            None,
                            palette,
                        ))
                        .child(templates_card),
                )
                .child(
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .gap(px(Metrics::LABEL_GAP))
                        .child(section_header(
                            format!("Injected skills ({})", filtered_skills.len()),
                            None,
                            palette,
                        ))
                        .child(skills_card),
                );
        }

        v_flex()
            .id("prompts-view")
            .size_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .child(header)
            .child(
                div()
                    .id("prompts-view-scroll")
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .overflow_x_hidden()
                    .overflow_y_scroll()
                    .restrict_scroll_to_axis()
                    .p(px(Metrics::PAGE_EDGE))
                    .child(body),
            )
    }
}
