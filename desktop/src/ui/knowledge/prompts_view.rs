use std::collections::HashSet;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription,
    Task, Window, div, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::clipboard::Clipboard;
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::{ActiveTheme as _, Disableable as _, Sizable as _, h_flex, v_flex};
use gpui_kit_assets::IconName;

use crate::api::{BuiltinSkillItem, GrpcClient, PromptTemplateItem, PromptsCatalog};
use crate::assets::{ICON_MICRO, lucide_icon};
use crate::theme::{GruvboxPalette, MONO_FONT};
use crate::ui::review::badges::tone_pill;

use super::{render_empty_section, render_error_banner, render_section_card};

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
        let palette = GruvboxPalette::for_mode(cx.theme().mode);
        let has_catalog = self.catalog.is_some();

        let header = h_flex()
            .w_full()
            .px(px(20.))
            .py(px(12.))
            .bg(palette.surface)
            .border_b_1()
            .border_color(palette.border)
            .items_center()
            .justify_between()
            .flex_wrap()
            .gap(px(10.))
            .child(
                h_flex()
                    .items_center()
                    .gap(px(10.))
                    .child(lucide_icon(IconName::FileCode, px(18.), palette.accent))
                    .child(
                        v_flex()
                            .gap(px(2.))
                            .child(
                                div()
                                    .text_lg()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(palette.fg)
                                    .child("Agent Prompts & Injected Skills"),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(palette.fg_muted)
                                    .child("Base reviewer prompt templates and bundled Krakozhia skills served over gRPC."),
                            ),
                    ),
            )
            .child(
                h_flex()
                    .items_center()
                    .flex_wrap()
                    .gap(px(6.))
                    .child(div().w(px(240.)).child(Input::new(&self.filter_input).small()))
                    .child(
                        Button::new("prompts-expand-all")
                            .outline()
                            .small()
                            .disabled(!has_catalog)
                            .label("Expand all")
                            .on_click(cx.listener(|this, _, _, cx| this.expand_all(cx))),
                    )
                    .child(
                        Button::new("prompts-collapse-all")
                            .outline()
                            .small()
                            .disabled(!has_catalog)
                            .label("Collapse all")
                            .on_click(cx.listener(|this, _, _, cx| this.collapse_all(cx))),
                    )
                    .child(
                        Button::new("prompts-edit-agents")
                            .debug_selector(|| "prompts-edit-agents".to_string())
                            .primary()
                            .small()
                            .icon(lucide_icon(
                                IconName::ScrollText,
                                px(ICON_MICRO),
                                palette.fg,
                            ))
                            .label("Edit AGENTS.md")
                            .on_click(cx.listener(|_, _, _, cx| {
                                cx.emit(PromptsViewEvent::OpenInstructions);
                            })),
                    ),
            );

        let mut body = v_flex().w_full().max_w(px(1100.)).gap(px(14.));

        if let Some(err) = &self.error {
            body = body.child(render_error_banner("prompts-view-error", err, palette));
        } else if !self.connected {
            body = body.child(render_section_card(
                "Connection Required",
                None,
                None,
                palette,
                render_empty_section(
                    "Connect to Krakozhia in Settings to inspect prompt templates and skills.",
                    palette,
                ),
            ));
        } else if self.loading && self.catalog.is_none() {
            body = body.child(render_section_card(
                "Loading Prompts",
                None,
                None,
                palette,
                render_empty_section("Fetching OpsService.GetPrompts...", palette),
            ));
        }

        if let Some(cat) = &self.catalog {
            let filtered_templates: Vec<&PromptTemplateItem> = cat
                .templates
                .iter()
                .filter(|tpl| self.matches_template(tpl))
                .collect();
            let templates_body = if filtered_templates.is_empty() {
                render_empty_section("No prompt templates match the active filter.", palette)
            } else {
                v_flex()
                    .gap(px(8.))
                    .children(filtered_templates.iter().enumerate().map(|(idx, tpl)| {
                        let expanded = self.expanded_templates.contains(&tpl.id);
                        let toggle_id = tpl.id.clone();
                        v_flex()
                            .rounded(px(6.))
                            .bg(palette.surface_2)
                            .border_1()
                            .border_color(palette.border_subtle)
                            .child(
                                h_flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(8.))
                                    .px(px(10.))
                                    .py(px(8.))
                                    .child(
                                        h_flex()
                                            .id(SharedString::from(format!("prompt-tpl-{idx}")))
                                            .flex_1()
                                            .min_w_0()
                                            .items_center()
                                            .gap(px(8.))
                                            .cursor_pointer()
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.toggle_template(toggle_id.clone(), cx);
                                            }))
                                            .child(lucide_icon(
                                                if expanded {
                                                    IconName::ChevronDown
                                                } else {
                                                    IconName::ChevronRight
                                                },
                                                px(ICON_MICRO),
                                                palette.fg_muted,
                                            ))
                                            .child(
                                                div()
                                                    .text_sm()
                                                    .font_weight(gpui::FontWeight::MEDIUM)
                                                    .text_color(palette.fg)
                                                    .truncate()
                                                    .child(tpl.title.clone()),
                                            )
                                            .child(
                                                tone_pill(
                                                    tpl.id.clone(),
                                                    palette.bg,
                                                    palette.border,
                                                    palette.fg_muted,
                                                )
                                                .font_family(MONO_FONT),
                                            ),
                                    )
                                    .child(
                                        Clipboard::new(SharedString::from(format!(
                                            "copy-tpl-{idx}"
                                        )))
                                        .value(tpl.body_md.clone())
                                        .tooltip("Copy prompt template"),
                                    ),
                            )
                            .when(expanded, |el| {
                                el.child(
                                    v_flex()
                                        .px(px(12.))
                                        .pb(px(12.))
                                        .pt(px(4.))
                                        .border_t_1()
                                        .border_color(palette.border_subtle)
                                        .gap(px(8.))
                                        .when(!tpl.description.trim().is_empty(), |col| {
                                            col.child(
                                                div()
                                                    .text_xs()
                                                    .text_color(palette.fg_muted)
                                                    .child(tpl.description.clone()),
                                            )
                                        })
                                        .child(
                                            div()
                                                .p(px(10.))
                                                .rounded(px(6.))
                                                .bg(palette.bg)
                                                .border_1()
                                                .border_color(palette.border)
                                                .font_family(MONO_FONT)
                                                .text_xs()
                                                .text_color(palette.fg)
                                                .child(tpl.body_md.clone()),
                                        ),
                                )
                            })
                    }))
                    .into_any_element()
            };

            let filtered_skills: Vec<&BuiltinSkillItem> = cat
                .skills
                .iter()
                .filter(|skill| self.matches_skill(skill))
                .collect();
            let skills_body = if filtered_skills.is_empty() {
                render_empty_section("No bundled skills match the active filter.", palette)
            } else {
                v_flex()
                    .gap(px(8.))
                    .children(filtered_skills.iter().enumerate().map(|(idx, skill)| {
                        let expanded = self.expanded_skills.contains(&skill.name);
                        let toggle_name = skill.name.clone();
                        v_flex()
                            .rounded(px(6.))
                            .bg(palette.surface_2)
                            .border_1()
                            .border_color(palette.border_subtle)
                            .child(
                                h_flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(8.))
                                    .px(px(10.))
                                    .py(px(8.))
                                    .child(
                                        h_flex()
                                            .id(SharedString::from(format!("prompt-skill-{idx}")))
                                            .flex_1()
                                            .min_w_0()
                                            .items_center()
                                            .gap(px(8.))
                                            .cursor_pointer()
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.toggle_skill(toggle_name.clone(), cx);
                                            }))
                                            .child(lucide_icon(
                                                if expanded {
                                                    IconName::ChevronDown
                                                } else {
                                                    IconName::ChevronRight
                                                },
                                                px(ICON_MICRO),
                                                palette.fg_muted,
                                            ))
                                            .child(tone_pill(
                                                "skill",
                                                palette.ai_bg,
                                                palette.ai_border,
                                                palette.ai,
                                            ))
                                            .child(
                                                div()
                                                    .font_family(MONO_FONT)
                                                    .text_xs()
                                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                                    .text_color(palette.fg)
                                                    .child(skill.name.clone()),
                                            )
                                            .when(!skill.description.trim().is_empty(), |row| {
                                                row.child(
                                                    div()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .text_xs()
                                                        .text_color(palette.fg_muted)
                                                        .truncate()
                                                        .child(skill.description.clone()),
                                                )
                                            }),
                                    )
                                    .child(
                                        Clipboard::new(SharedString::from(format!(
                                            "copy-skill-{idx}"
                                        )))
                                        .value(skill.content_md.clone())
                                        .tooltip("Copy injected skill"),
                                    ),
                            )
                            .when(expanded, |el| {
                                el.child(
                                    v_flex()
                                        .px(px(12.))
                                        .pb(px(12.))
                                        .pt(px(8.))
                                        .border_t_1()
                                        .border_color(palette.border_subtle)
                                        .child(
                                            div()
                                                .p(px(10.))
                                                .rounded(px(6.))
                                                .bg(palette.bg)
                                                .border_1()
                                                .border_color(palette.border)
                                                .font_family(MONO_FONT)
                                                .text_xs()
                                                .text_color(palette.fg)
                                                .child(skill.content_md.clone()),
                                        ),
                                )
                            })
                    }))
                    .into_any_element()
            };

            body = body
                .child(render_section_card(
                    "Base Reviewer Prompt Templates",
                    Some(filtered_templates.len()),
                    None,
                    palette,
                    templates_body,
                ))
                .child(render_section_card(
                    "Injected Skills (Bundled in Krakozhia)",
                    Some(filtered_skills.len()),
                    None,
                    palette,
                    skills_body,
                ));
        }

        v_flex()
            .id("prompts-view")
            .size_full()
            .min_h_0()
            .overflow_hidden()
            .child(header)
            .child(
                div()
                    .id("prompts-view-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p(px(20.))
                    .child(body),
            )
    }
}
