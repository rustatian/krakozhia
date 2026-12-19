use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, Context, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, div, px,
};
use gpui_component::text::TextView;
use gpui_component::{h_flex, v_flex};
use gpui_kit_assets::IconName;

use crate::api::{TutorialComparisonCard, TutorialExplorer, TutorialVisual};
use crate::assets::{ICON_MICRO, lucide_icon};
use crate::pb;
use crate::theme::{MONO_FONT, ThemePalette};
use crate::ui::kit::{
    ActionButtonSpec, ActionSize, ActionVariant, Metrics, action_button, neutral_badge,
    surface_card, tone_badge,
};
use crate::ui::review::{ReviewDiagramProps, render_review_diagram};

use super::detail::{ExplorerKey, TutorialDetailView};
use super::semantic_tone_style;

struct ExplorerModeMeta {
    label: &'static str,
    icon: IconName,
}

fn explorer_mode_meta(mode: pb::TutorialExplorerMode) -> ExplorerModeMeta {
    match mode {
        pb::TutorialExplorerMode::Layout => ExplorerModeMeta {
            label: "Layout",
            icon: IconName::Layers,
        },
        pb::TutorialExplorerMode::Matrix => ExplorerModeMeta {
            label: "Matrix",
            icon: IconName::Grid2x2,
        },
        pb::TutorialExplorerMode::Presets | pb::TutorialExplorerMode::Unspecified => {
            ExplorerModeMeta {
                label: "Presets",
                icon: IconName::SlidersHorizontal,
            }
        }
    }
}

fn render_visual_header(title: &str, subtitle: &str, palette: ThemePalette) -> gpui::Div {
    v_flex()
        .min_w_0()
        .gap(px(2.))
        .when(!title.is_empty(), |el| {
            el.child(
                div()
                    .text_size(px(Metrics::TYPE_BODY))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(palette.fg)
                    .child(title.to_string()),
            )
        })
        .when(!subtitle.is_empty(), |el| {
            el.child(
                div()
                    .text_size(px(Metrics::TYPE_DESC))
                    .text_color(palette.fg_muted)
                    .child(subtitle.to_string()),
            )
        })
}

fn render_comparison_card(card: &TutorialComparisonCard, palette: ThemePalette) -> gpui::Div {
    let tone = semantic_tone_style(&card.tone, palette);
    let mut points = v_flex().gap(px(4.));
    for point in &card.points {
        points = points.child(
            h_flex()
                .items_start()
                .gap(px(6.))
                .child(
                    div()
                        .text_size(px(Metrics::TYPE_DESC))
                        .text_color(tone.fg)
                        .child("-"),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(Metrics::TYPE_DESC))
                        .text_color(palette.fg_muted)
                        .child(point.clone()),
                ),
        );
    }

    v_flex()
        .flex_1()
        .min_w(px(220.))
        .max_w_full()
        .overflow_hidden()
        .p(px(12.))
        .rounded(px(Metrics::RADIUS_LG))
        .bg(palette.surface_2)
        .border_1()
        .border_color(tone.border)
        .gap(px(8.))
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
                        .text_size(px(Metrics::TYPE_BODY))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(palette.fg)
                        .child(card.title.clone()),
                )
                .when(!card.tone.trim().is_empty(), |el| {
                    el.child(tone_badge(card.tone.clone(), tone))
                }),
        )
        .when(!card.summary.is_empty(), |el| {
            el.child(
                div()
                    .text_size(px(Metrics::TYPE_DESC))
                    .text_color(palette.fg)
                    .child(card.summary.clone()),
            )
        })
        .when(!card.points.is_empty(), |el| el.child(points))
}

impl TutorialDetailView {
    fn render_explorer_visual(
        &self,
        step_index: i32,
        visual_index: usize,
        visual: &TutorialVisual,
        explorer: &TutorialExplorer,
        palette: ThemePalette,
        cx: &Context<Self>,
    ) -> AnyElement {
        let key = ExplorerKey {
            step_index,
            visual_index,
        };
        let view = cx.entity();
        let ExplorerModeMeta {
            label: mode_label,
            icon: mode_icon,
        } = explorer_mode_meta(explorer.mode);
        let selected_idx = self
            .explorer_selection
            .get(&key)
            .copied()
            .unwrap_or(0)
            .min(explorer.items.len().saturating_sub(1));

        let mut selector = match explorer.mode {
            pb::TutorialExplorerMode::Layout => h_flex()
                .w_full()
                .min_w_0()
                .items_stretch()
                .flex_wrap()
                .gap(px(6.)),
            pb::TutorialExplorerMode::Matrix => h_flex()
                .w_full()
                .min_w_0()
                .items_stretch()
                .flex_wrap()
                .gap(px(8.)),
            pb::TutorialExplorerMode::Presets | pb::TutorialExplorerMode::Unspecified => h_flex()
                .items_center()
                .flex_wrap()
                .gap(px(2.))
                .p(px(2.))
                .rounded(px(Metrics::RADIUS_MD))
                .bg(palette.surface_2)
                .border_1()
                .border_color(palette.border),
        };

        for (idx, item) in explorer.items.iter().enumerate() {
            let active = idx == selected_idx;
            let tone = semantic_tone_style(&item.tone, palette);
            let btn_id =
                SharedString::from(format!("tut-explorer-{step_index}-{visual_index}-{idx}"));
            let elem = match explorer.mode {
                pb::TutorialExplorerMode::Layout => div()
                    .id(btn_id)
                    .cursor_pointer()
                    .flex_1()
                    .min_w(px(140.))
                    .max_w_full()
                    .overflow_hidden()
                    .px(px(10.))
                    .py(px(8.))
                    .rounded(px(Metrics::RADIUS_MD))
                    .bg(if active { tone.bg } else { palette.bg })
                    .border_1()
                    .border_color(if active { tone.fg } else { palette.border })
                    .when(!active, |el| {
                        el.hover(move |s| {
                            s.bg(palette.surface_2).border_color(palette.border_strong)
                        })
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.select_explorer_item(key, idx, cx);
                    }))
                    .child(
                        v_flex()
                            .min_w_0()
                            .gap(px(2.))
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(Metrics::TYPE_DESC))
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(if active { tone.fg } else { palette.fg })
                                    .child(item.label.clone()),
                            )
                            .when(!item.meta.is_empty(), |el| {
                                el.child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(Metrics::TYPE_META))
                                        .font_family(MONO_FONT)
                                        .text_color(palette.fg_muted)
                                        .child(item.meta.clone()),
                                )
                            }),
                    )
                    .into_any_element(),
                pb::TutorialExplorerMode::Matrix => div()
                    .id(btn_id)
                    .cursor_pointer()
                    .min_w(px(160.))
                    .max_w_full()
                    .overflow_hidden()
                    .px(px(10.))
                    .py(px(8.))
                    .rounded(px(Metrics::RADIUS_MD))
                    .bg(if active { tone.bg } else { palette.bg })
                    .border_1()
                    .border_color(if active { tone.fg } else { palette.border })
                    .when(!active, |el| {
                        el.hover(move |s| {
                            s.bg(palette.surface_2).border_color(palette.border_strong)
                        })
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.select_explorer_item(key, idx, cx);
                    }))
                    .child(
                        h_flex()
                            .min_w_0()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap(px(6.))
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(Metrics::TYPE_DESC))
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .text_color(if active { tone.fg } else { palette.fg })
                                    .child(item.label.clone()),
                            )
                            .when(!item.meta.is_empty(), |el| {
                                el.child(neutral_badge(item.meta.clone(), palette))
                            }),
                    )
                    .into_any_element(),
                pb::TutorialExplorerMode::Presets | pb::TutorialExplorerMode::Unspecified => {
                    let view = view.clone();
                    action_button(
                        ActionButtonSpec {
                            id: btn_id,
                            label: Some(item.label.clone().into()),
                            icon: active.then_some(IconName::Check),
                            variant: if active {
                                ActionVariant::Secondary
                            } else {
                                ActionVariant::Ghost
                            },
                            size: ActionSize::Row,
                            disabled: false,
                            tooltip: None,
                            palette,
                        },
                        move |_, cx| {
                            view.update(cx, |this, cx| {
                                this.select_explorer_item(key, idx, cx);
                            });
                        },
                    )
                }
            };
            selector = selector.child(elem);
        }

        let detail_panel = explorer.items.get(selected_idx).map(|item| {
            let tone = semantic_tone_style(&item.tone, palette);
            let mut steps_list = v_flex().w_full().min_w_0().gap(px(4.));
            for (s_ix, trace) in item.steps.iter().enumerate() {
                steps_list = steps_list.child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .items_start()
                        .gap(px(8.))
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(Metrics::TYPE_DESC))
                                .font_family(MONO_FONT)
                                .text_color(tone.fg)
                                .child(format!("{}.", s_ix + 1)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(Metrics::TYPE_DESC))
                                .text_color(palette.fg)
                                .child(trace.clone()),
                        ),
                );
            }

            v_flex()
                .w_full()
                .min_w_0()
                .p(px(12.))
                .rounded(px(Metrics::RADIUS_MD))
                .bg(palette.surface_2)
                .border_1()
                .border_color(tone.border)
                .gap(px(8.))
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .items_center()
                        .gap(px(8.))
                        .flex_wrap()
                        .child(
                            div()
                                .min_w_0()
                                .text_size(px(Metrics::TYPE_BODY))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(palette.fg)
                                .child(item.label.clone()),
                        )
                        .when(!item.meta.is_empty(), |el| {
                            el.child(tone_badge(item.meta.clone(), tone))
                        }),
                )
                .when(!item.detail_md.trim().is_empty(), |el| {
                    el.child(
                        TextView::markdown(
                            SharedString::from(format!(
                                "tut-explorer-md-{step_index}-{visual_index}-{selected_idx}"
                            )),
                            item.detail_md.clone(),
                        )
                        .plugin(self.mermaid_plugin.clone())
                        .selectable(true),
                    )
                })
                .when(!item.steps.is_empty(), |el| el.child(steps_list))
        });

        surface_card(palette)
            .child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .p(px(14.))
                    .gap(px(10.))
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap(px(8.))
                            .child(render_visual_header(
                                &visual.title,
                                &visual.subtitle,
                                palette,
                            ))
                            .child(neutral_badge(mode_label, palette).child(lucide_icon(
                                mode_icon,
                                px(ICON_MICRO),
                                palette.aqua,
                            ))),
                    )
                    .when(!explorer.prompt.is_empty(), |el| {
                        el.child(
                            div()
                                .text_size(px(Metrics::TYPE_DESC))
                                .text_color(palette.fg_muted)
                                .child(explorer.prompt.clone()),
                        )
                    })
                    .when(!explorer.items.is_empty(), |el| {
                        let selector_el = if matches!(
                            explorer.mode,
                            pb::TutorialExplorerMode::Presets
                                | pb::TutorialExplorerMode::Unspecified
                        ) {
                            h_flex().w_full().min_w_0().child(selector)
                        } else {
                            selector
                        };
                        el.child(selector_el)
                    })
                    .when_some(detail_panel, |el, panel| el.child(panel)),
            )
            .into_any_element()
    }

    pub(super) fn render_step_visuals(
        &self,
        step_index: i32,
        visuals: &[TutorialVisual],
        palette: ThemePalette,
        cx: &Context<Self>,
    ) -> Option<gpui::Div> {
        if visuals.is_empty() {
            return None;
        }
        let mut container = v_flex().w_full().min_w_0().gap(px(12.));
        for (visual_index, visual) in visuals.iter().enumerate() {
            match visual.kind {
                pb::TutorialVisualKind::Diagram => {
                    if let Some(diagram) = &visual.diagram
                        && (!diagram.nodes.is_empty() || !diagram.edges.is_empty())
                    {
                        let diagram_key = format!("step-{step_index}-vis-{visual_index}");
                        let show_code = self.show_diagram_code.contains(&diagram_key);
                        let entity_toggle = cx.entity();
                        let entity_jump = cx.entity();
                        let toggle_key = diagram_key.clone();
                        container = container.child(
                            v_flex()
                                .w_full()
                                .min_w_0()
                                .gap(px(6.))
                                .when(
                                    !visual.title.is_empty() || !visual.subtitle.is_empty(),
                                    |el| {
                                        el.child(render_visual_header(
                                            &visual.title,
                                            &visual.subtitle,
                                            palette,
                                        ))
                                    },
                                )
                                .child(render_review_diagram(ReviewDiagramProps {
                                    id_prefix: &diagram_key,
                                    diagram,
                                    fallback_mermaid: "",
                                    show_code,
                                    inherited_from_revision: None,
                                    palette,
                                    on_toggle_code: Rc::new(move |code, _, cx| {
                                        let key = toggle_key.clone();
                                        entity_toggle.update(cx, |this, cx| {
                                            this.set_diagram_code_visible(&key, code, cx);
                                        });
                                    }),
                                    on_jump: Rc::new(move |path, line, window, cx| {
                                        entity_jump.update(cx, |this, cx| {
                                            this.jump_to_file_and_line(
                                                &path,
                                                line,
                                                Some(step_index),
                                                None,
                                                window,
                                                cx,
                                            );
                                        });
                                    }),
                                })),
                        );
                    }
                }
                pb::TutorialVisualKind::Comparison => {
                    if !visual.cards.is_empty() {
                        let mut grid = h_flex()
                            .w_full()
                            .min_w_0()
                            .items_stretch()
                            .flex_wrap()
                            .gap(px(10.));
                        for card in &visual.cards {
                            grid = grid.child(render_comparison_card(card, palette));
                        }
                        container = container.child(
                            surface_card(palette).child(
                                v_flex()
                                    .w_full()
                                    .min_w_0()
                                    .p(px(14.))
                                    .gap(px(10.))
                                    .child(render_visual_header(
                                        &visual.title,
                                        &visual.subtitle,
                                        palette,
                                    ))
                                    .child(grid),
                            ),
                        );
                    }
                }
                pb::TutorialVisualKind::Explorer => {
                    if let Some(explorer) = &visual.explorer {
                        container = container.child(self.render_explorer_visual(
                            step_index,
                            visual_index,
                            visual,
                            explorer,
                            palette,
                            cx,
                        ));
                    }
                }
                pb::TutorialVisualKind::Unspecified => {}
            }
        }
        Some(container)
    }
}
