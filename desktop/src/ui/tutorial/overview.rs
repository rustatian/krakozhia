use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, Context, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, div, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::clipboard::Clipboard;
use gpui_component::text::TextView;
use gpui_component::{Sizable as _, h_flex, v_flex};
use gpui_kit_assets::IconName;

use crate::api::TutorialDetailData;
use crate::assets::{ICON_MICRO, lucide_icon};
use crate::theme::{MONO_FONT, ThemePalette};
use crate::ui::review::badges::tone_pill;
use crate::ui::review::{ReviewDiagramProps, render_review_diagram, valid_http_url};

use super::TutorialDetailEvent;
use super::detail::TutorialDetailView;

impl TutorialDetailView {
    pub(super) fn render_overview_page(
        &self,
        detail: &TutorialDetailData,
        palette: ThemePalette,
        cx: &Context<Self>,
    ) -> AnyElement {
        let tut = &detail.tutorial;
        let has_intro =
            !tut.subtitle.is_empty() || !tut.focus_prompt.is_empty() || !tut.language.is_empty();
        let has_diagram = !tut.diagram.nodes.is_empty() || !tut.diagram.edges.is_empty();
        let has_scope = !tut.scope.included.is_empty() || !tut.scope.omitted.is_empty();

        let mut content = v_flex().w_full().min_w_0().max_w(px(1120.)).gap(px(16.));

        if has_intro {
            content = content.child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .overflow_hidden()
                    .p(px(14.))
                    .rounded(px(8.))
                    .bg(palette.surface)
                    .border_1()
                    .border_color(palette.border)
                    .gap(px(8.))
                    .when(!tut.subtitle.is_empty() || !tut.language.is_empty(), |el| {
                        el.child(
                            h_flex()
                                .items_center()
                                .justify_between()
                                .flex_wrap()
                                .gap(px(8.))
                                .when(!tut.subtitle.is_empty(), |row| {
                                    row.child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .text_sm()
                                            .text_color(palette.fg)
                                            .child(tut.subtitle.clone()),
                                    )
                                })
                                .when(!tut.language.is_empty(), |row| {
                                    row.child(
                                        tone_pill(
                                            tut.language.clone(),
                                            palette.surface_2,
                                            palette.border,
                                            palette.aqua,
                                        )
                                        .font_family(MONO_FONT),
                                    )
                                }),
                        )
                    })
                    .when(!tut.focus_prompt.is_empty(), |el| {
                        el.child(
                            h_flex()
                                .items_start()
                                .gap(px(8.))
                                .p(px(10.))
                                .rounded(px(6.))
                                .bg(palette.surface_2)
                                .border_1()
                                .border_color(palette.border_subtle)
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(palette.accent)
                                        .child("Focus:"),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_xs()
                                        .text_color(palette.fg_muted)
                                        .child(tut.focus_prompt.clone()),
                                ),
                        )
                    }),
            );
        }

        if !tut.overview_md.trim().is_empty() {
            content = content.child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .overflow_hidden()
                    .p(px(16.))
                    .rounded(px(8.))
                    .bg(palette.surface)
                    .border_1()
                    .border_color(palette.border)
                    .child(
                        TextView::markdown("tut-overview-md", tut.overview_md.clone())
                            .plugin(self.mermaid_plugin.clone())
                            .selectable(true),
                    ),
            );
        }

        if has_diagram {
            let show_code = self.show_diagram_code.contains("overview");
            let entity_toggle = cx.entity();
            let entity_jump = cx.entity();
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
            let mut included_col = v_flex().flex_1().min_w(px(260.)).gap(px(8.)).child(
                div()
                    .text_xs()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(palette.ok)
                    .child("INCLUDED IN TUTORIAL"),
            );

            for (idx, item) in tut.scope.included.iter().enumerate() {
                let mut file_chips = h_flex().flex_wrap().gap(px(6.));
                for (f_ix, path) in item.files.iter().enumerate() {
                    let jump_path = path.clone();
                    file_chips = file_chips.child(
                        Button::new(SharedString::from(format!("tut-scope-inc-{idx}-{f_ix}")))
                            .outline()
                            .xsmall()
                            .label(path.clone())
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.jump_to_file_and_line(&jump_path, 1, None, None, window, cx);
                            })),
                    );
                }

                included_col = included_col.child(
                    v_flex()
                        .p(px(12.))
                        .rounded(px(6.))
                        .bg(palette.surface_2)
                        .border_1()
                        .border_color(palette.ok_border)
                        .gap(px(6.))
                        .child(
                            div()
                                .text_sm()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(palette.fg)
                                .child(item.title.clone()),
                        )
                        .when(!item.summary.is_empty(), |el| {
                            el.child(
                                div()
                                    .text_xs()
                                    .text_color(palette.fg_muted)
                                    .child(item.summary.clone()),
                            )
                        })
                        .when(!item.files.is_empty(), |el| el.child(file_chips)),
                );
            }

            let mut omitted_col = v_flex().flex_1().min_w(px(260.)).gap(px(8.)).child(
                div()
                    .text_xs()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(palette.warn)
                    .child("OMITTED PRODUCTION CONCERNS"),
            );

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
                omitted_col =
                    omitted_col.child(
                        v_flex()
                            .p(px(12.))
                            .rounded(px(6.))
                            .bg(palette.surface_2)
                            .border_1()
                            .border_color(palette.border)
                            .gap(px(6.))
                            .child(
                                h_flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(8.))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .text_sm()
                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                            .text_color(palette.fg)
                                            .child(item.title.clone()),
                                    )
                                    .when_some(pr_jump, |el, jump| {
                                        el.child(
                                            Button::new(SharedString::from(format!(
                                                "tut-scope-omitted-pr-{idx}"
                                            )))
                                            .outline()
                                            .xsmall()
                                            .icon(IconName::ExternalLink)
                                            .label("View in PR")
                                            .on_click(cx.listener(move |_, _, _, cx| {
                                                cx.emit(TutorialDetailEvent::OpenReview {
                                                    id: jump.review_id.clone(),
                                                    file_path: Some(jump.file_path.clone()),
                                                    line: jump.line,
                                                });
                                            })),
                                        )
                                    }),
                            )
                            .when(!item.reason.is_empty(), |el| {
                                el.child(
                                    div()
                                        .text_xs()
                                        .text_color(palette.fg_muted)
                                        .child(item.reason.clone()),
                                )
                            })
                            .when(!item.snippet.trim().is_empty(), |el| {
                                el.child(
                                    h_flex()
                                        .items_start()
                                        .justify_between()
                                        .gap(px(6.))
                                        .p(px(8.))
                                        .rounded(px(4.))
                                        .bg(palette.bg)
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .text_xs()
                                                .font_family(MONO_FONT)
                                                .text_color(palette.fg)
                                                .child(item.snippet.clone()),
                                        )
                                        .child(
                                            Clipboard::new(SharedString::from(format!(
                                                "copy-omitted-snippet-{idx}"
                                            )))
                                            .value(item.snippet.clone())
                                            .tooltip("Copy snippet"),
                                        ),
                                )
                            }),
                    );
            }

            content = content.child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .overflow_hidden()
                    .p(px(14.))
                    .rounded(px(8.))
                    .bg(palette.surface)
                    .border_1()
                    .border_color(palette.border)
                    .gap(px(10.))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(palette.fg)
                            .child("20-30% Scope Budget"),
                    )
                    .child(
                        h_flex()
                            .items_start()
                            .flex_wrap()
                            .gap(px(12.))
                            .child(included_col)
                            .child(omitted_col),
                    ),
            );
        }

        if !tut.sources.is_empty() {
            let mut groups = v_flex().gap(px(10.));
            for (g_ix, grp) in tut.sources.iter().enumerate() {
                let mut links = v_flex().gap(px(4.));
                for (l_ix, link) in grp.links.iter().enumerate() {
                    let safe_url = valid_http_url(&link.url);
                    let title = if link.title.is_empty() {
                        link.url.clone()
                    } else {
                        link.title.clone()
                    };
                    links = links.child(
                        h_flex()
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
                                    .text_xs()
                                    .text_color(palette.fg)
                                    .child(title)
                                    .into_any_element(),
                            })
                            .when(!link.note.is_empty(), |el| {
                                el.child(
                                    div()
                                        .text_xs()
                                        .text_color(palette.fg_muted)
                                        .child(format!("- {}", link.note)),
                                )
                            }),
                    );
                }

                groups = groups.child(
                    v_flex()
                        .gap(px(4.))
                        .when(!grp.group.is_empty(), |el| {
                            el.child(
                                div()
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(palette.fg_subtle)
                                    .child(grp.group.to_ascii_uppercase()),
                            )
                        })
                        .child(links),
                );
            }

            content = content.child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .overflow_hidden()
                    .p(px(14.))
                    .rounded(px(8.))
                    .bg(palette.surface)
                    .border_1()
                    .border_color(palette.border)
                    .gap(px(10.))
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(6.))
                            .child(lucide_icon(
                                IconName::GraduationCap,
                                px(ICON_MICRO),
                                palette.aqua,
                            ))
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(palette.fg)
                                    .child("Primary Sources"),
                            ),
                    )
                    .child(groups),
            );
        }

        content = content.child(self.render_qa_panel(0, true, palette, cx));

        div()
            .id("tut-overview-scroll")
            .flex_1()
            .min_w_0()
            .min_h_0()
            .h_full()
            .overflow_y_scroll()
            .overflow_x_hidden()
            .track_scroll(&self.overview_scroll_handle)
            .p(px(24.))
            .child(content)
            .into_any_element()
    }
}
