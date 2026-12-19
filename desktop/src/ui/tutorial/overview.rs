use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, Context, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, div, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::text::TextView;
use gpui_component::{Sizable as _, h_flex, v_flex};
use gpui_kit_assets::IconName;

use crate::api::TutorialDetailData;
use crate::theme::{MONO_FONT, ThemePalette};
use crate::ui::kit::{
    ActionButtonSpec, ActionSize, ActionVariant, Metrics, action_button, copy_button,
    neutral_badge, section_header, surface_card,
};
use crate::ui::review::{ReviewDiagramProps, render_review_diagram, valid_http_url};

use super::TutorialDetailEvent;
use super::detail::TutorialDetailView;

impl TutorialDetailView {
    pub(super) fn render_overview_page(
        &self,
        detail: &TutorialDetailData,
        palette: ThemePalette,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let tut = &detail.tutorial;
        let view = cx.entity();
        let has_intro =
            !tut.subtitle.is_empty() || !tut.focus_prompt.is_empty() || !tut.language.is_empty();
        let has_diagram = !tut.diagram.nodes.is_empty() || !tut.diagram.edges.is_empty();
        let has_scope = !tut.scope.included.is_empty() || !tut.scope.omitted.is_empty();

        let mut content = v_flex().w_full().min_w_0().max_w(px(1120.)).gap(px(16.));

        if has_intro {
            content = content.child(
                surface_card(palette).child(
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .p(px(14.))
                        .gap(px(8.))
                        .when(!tut.subtitle.is_empty() || !tut.language.is_empty(), |el| {
                            el.child(
                                h_flex()
                                    .w_full()
                                    .min_w_0()
                                    .items_center()
                                    .justify_between()
                                    .flex_wrap()
                                    .gap(px(8.))
                                    .when(!tut.subtitle.is_empty(), |row| {
                                        row.child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .text_size(px(Metrics::TYPE_BODY))
                                                .text_color(palette.fg)
                                                .child(tut.subtitle.clone()),
                                        )
                                    })
                                    .when(!tut.language.is_empty(), |row| {
                                        row.child(
                                            neutral_badge(tut.language.clone(), palette)
                                                .font_family(MONO_FONT),
                                        )
                                    }),
                            )
                        })
                        .when(!tut.focus_prompt.is_empty(), |el| {
                            el.child(
                                h_flex()
                                    .w_full()
                                    .min_w_0()
                                    .items_start()
                                    .gap(px(8.))
                                    .p(px(10.))
                                    .rounded(px(Metrics::RADIUS_MD))
                                    .bg(palette.surface_2)
                                    .border_1()
                                    .border_color(palette.border_subtle)
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .text_size(px(Metrics::TYPE_DESC))
                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                            .text_color(palette.accent)
                                            .child("Focus:"),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .text_size(px(Metrics::TYPE_DESC))
                                            .text_color(palette.fg_muted)
                                            .child(tut.focus_prompt.clone()),
                                    ),
                            )
                        }),
                ),
            );
        }

        if !tut.overview_md.trim().is_empty() {
            content = content.child(
                surface_card(palette).child(
                    v_flex().w_full().min_w_0().p(px(16.)).child(
                        TextView::markdown("tut-overview-md", tut.overview_md.clone())
                            .plugin(self.mermaid_plugin.clone())
                            .selectable(true),
                    ),
                ),
            );
        }

        if has_diagram {
            let show_code = self.show_diagram_code.contains("overview");
            let entity_toggle = view.clone();
            let entity_jump = view.clone();
            content = content.child(render_review_diagram(ReviewDiagramProps {
                id_prefix: "tut-overview-diagram",
                diagram: &tut.diagram,
                fallback_mermaid: "",
                show_code,
                inherited_from_revision: None,
                palette,
                on_toggle_code: Rc::new(move |code, _, cx| {
                    entity_toggle.update(cx, |this, cx| {
                        this.set_diagram_code_visible("overview", code, cx);
                    });
                }),
                on_jump: Rc::new(move |path, line, window, cx| {
                    entity_jump.update(cx, |this, cx| {
                        this.jump_to_file_and_line(&path, line, None, None, window, cx);
                    });
                }),
            }));
        }

        if has_scope {
            let mut included_col = v_flex()
                .flex_1()
                .min_w(px(240.))
                .max_w_full()
                .gap(px(8.))
                .child(section_header("Included in tutorial", None, palette));

            for (idx, item) in tut.scope.included.iter().enumerate() {
                let mut file_chips = h_flex().w_full().min_w_0().flex_wrap().gap(px(6.));
                for (f_ix, path) in item.files.iter().enumerate() {
                    let jump_path = path.clone();
                    let view = view.clone();
                    file_chips = file_chips.child(action_button(
                        ActionButtonSpec {
                            id: SharedString::from(format!("tut-scope-inc-{idx}-{f_ix}")),
                            label: Some(path.clone().into()),
                            icon: None,
                            variant: ActionVariant::Secondary,
                            size: ActionSize::Row,
                            disabled: false,
                            tooltip: None,
                            palette,
                        },
                        move |window, cx| {
                            view.update(cx, |this, cx| {
                                this.jump_to_file_and_line(&jump_path, 1, None, None, window, cx);
                            });
                        },
                    ));
                }

                included_col = included_col.child(
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .p(px(12.))
                        .rounded(px(Metrics::RADIUS_MD))
                        .bg(palette.bg)
                        .border_1()
                        .border_color(palette.ok_border)
                        .gap(px(6.))
                        .child(
                            div()
                                .text_size(px(Metrics::TYPE_BODY))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(palette.fg)
                                .child(item.title.clone()),
                        )
                        .when(!item.summary.is_empty(), |el| {
                            el.child(
                                div()
                                    .text_size(px(Metrics::TYPE_DESC))
                                    .text_color(palette.fg_muted)
                                    .child(item.summary.clone()),
                            )
                        })
                        .when(!item.files.is_empty(), |el| el.child(file_chips)),
                );
            }

            let mut omitted_col = v_flex()
                .flex_1()
                .min_w(px(240.))
                .max_w_full()
                .gap(px(8.))
                .child(section_header("Omitted production concerns", None, palette));

            struct OmittedPrJump {
                review_id: String,
                file_path: String,
                line: Option<i32>,
            }
            for (idx, item) in tut.scope.omitted.iter().enumerate() {
                let pr_jump = tut
                    .review_id
                    .as_ref()
                    .filter(|_| !item.review_file_path.is_empty())
                    .map(|rev_id| OmittedPrJump {
                        review_id: rev_id.clone(),
                        file_path: item.review_file_path.clone(),
                        line: (item.review_start_line > 0).then_some(item.review_start_line),
                    });
                omitted_col = omitted_col.child(
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .p(px(12.))
                        .rounded(px(Metrics::RADIUS_MD))
                        .bg(palette.bg)
                        .border_1()
                        .border_color(palette.border_subtle)
                        .gap(px(6.))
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
                                        .flex_1()
                                        .min_w_0()
                                        .text_size(px(Metrics::TYPE_BODY))
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(palette.fg)
                                        .child(item.title.clone()),
                                )
                                .when_some(pr_jump, |el, jump| {
                                    let view = view.clone();
                                    el.child(action_button(
                                        ActionButtonSpec {
                                            id: SharedString::from(format!(
                                                "tut-scope-omitted-pr-{idx}"
                                            )),
                                            label: Some("View in PR".into()),
                                            icon: Some(IconName::ExternalLink),
                                            variant: ActionVariant::Secondary,
                                            size: ActionSize::Row,
                                            disabled: false,
                                            tooltip: None,
                                            palette,
                                        },
                                        move |_, cx| {
                                            view.update(cx, |_, cx| {
                                                cx.emit(TutorialDetailEvent::OpenReview {
                                                    id: jump.review_id.clone(),
                                                    file_path: Some(jump.file_path.clone()),
                                                    line: jump.line,
                                                });
                                            });
                                        },
                                    ))
                                }),
                        )
                        .when(!item.reason.is_empty(), |el| {
                            el.child(
                                div()
                                    .text_size(px(Metrics::TYPE_DESC))
                                    .text_color(palette.fg_muted)
                                    .child(item.reason.clone()),
                            )
                        })
                        .when(!item.snippet.trim().is_empty(), |el| {
                            el.child(
                                h_flex()
                                    .w_full()
                                    .min_w_0()
                                    .items_start()
                                    .justify_between()
                                    .gap(px(6.))
                                    .p(px(8.))
                                    .rounded(px(Metrics::RADIUS_SM))
                                    .bg(palette.surface)
                                    .border_1()
                                    .border_color(palette.border_subtle)
                                    .child(
                                        div()
                                            .id(SharedString::from(format!(
                                                "tut-omitted-snippet-scroll-{idx}"
                                            )))
                                            .flex_1()
                                            .min_w_0()
                                            .overflow_x_scroll()
                                            .text_size(px(Metrics::TYPE_DESC))
                                            .font_family(MONO_FONT)
                                            .text_color(palette.fg)
                                            .child(item.snippet.clone()),
                                    )
                                    .child(
                                        div().flex_shrink_0().child(
                                            copy_button(
                                                format!("copy-omitted-snippet-{idx}"),
                                                item.snippet.clone(),
                                                ActionSize::Row,
                                                palette,
                                            )
                                            .tooltip("Copy snippet"),
                                        ),
                                    ),
                            )
                        }),
                );
            }

            content = content.child(
                surface_card(palette).child(
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .p(px(14.))
                        .gap(px(10.))
                        .child(section_header("20-30% Scope Budget", None, palette))
                        .child(
                            h_flex()
                                .w_full()
                                .min_w_0()
                                .items_start()
                                .flex_wrap()
                                .gap(px(12.))
                                .child(included_col)
                                .child(omitted_col),
                        ),
                ),
            );
        }

        if !tut.sources.is_empty() {
            let mut groups = v_flex().w_full().min_w_0().gap(px(10.));
            for (g_ix, grp) in tut.sources.iter().enumerate() {
                let mut links = v_flex().w_full().min_w_0().gap(px(4.));
                for (l_ix, link) in grp.links.iter().enumerate() {
                    let safe_url = valid_http_url(&link.url);
                    let title = if link.title.is_empty() {
                        link.url.clone()
                    } else {
                        link.title.clone()
                    };
                    links = links.child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .items_center()
                            .flex_wrap()
                            .gap(px(6.))
                            .child(match safe_url {
                                Some(url) => Button::new(SharedString::from(format!(
                                    "tut-src-link-{g_ix}-{l_ix}"
                                )))
                                .link()
                                .small()
                                .icon(IconName::ExternalLink)
                                .label(title)
                                .on_click(move |_, _, cx| {
                                    cx.open_url(&url);
                                })
                                .into_any_element(),
                                None => div()
                                    .text_size(px(Metrics::TYPE_DESC))
                                    .text_color(palette.fg)
                                    .child(title)
                                    .into_any_element(),
                            })
                            .when(!link.note.is_empty(), |el| {
                                el.child(
                                    div()
                                        .text_size(px(Metrics::TYPE_DESC))
                                        .text_color(palette.fg_muted)
                                        .child(format!("- {}", link.note)),
                                )
                            }),
                    );
                }

                groups = groups.child(
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .gap(px(4.))
                        .when(!grp.group.is_empty(), |el| {
                            el.child(section_header(grp.group.clone(), None, palette))
                        })
                        .child(links),
                );
            }

            content = content.child(
                surface_card(palette).child(
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .p(px(14.))
                        .gap(px(10.))
                        .child(section_header("Primary Sources", None, palette))
                        .child(groups),
                ),
            );
        }

        content = content.child(self.render_qa_panel(0, true, palette, window, cx));

        div()
            .id("tut-overview-scroll")
            .flex_1()
            .min_w_0()
            .min_h_0()
            .h_full()
            .overflow_y_scroll()
            .overflow_x_hidden()
            .restrict_scroll_to_axis()
            .track_scroll(&self.overview_scroll_handle)
            .p(px(Metrics::PAGE_EDGE))
            .child(content)
            .into_any_element()
    }
}
