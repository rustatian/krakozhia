use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, Context, InteractiveElement as _, IntoElement as _, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, div, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::diff::DiffSide;
use gpui_component::text::TextView;
use gpui_component::{Sizable as _, h_flex, v_flex};

use crate::api::ReviewDetail;
use crate::state::AppRoute;
use crate::theme::GruvboxPalette;

use super::badges::tone_pill;
use super::detail::{ReviewDetailEvent, ReviewDetailView};
use super::diagram::{DiagramJumpHandler, DiagramToggleCodeHandler, render_review_diagram};

impl ReviewDetailView {
    pub(super) fn render_overview_tab(
        &self,
        detail: &ReviewDetail,
        palette: GruvboxPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.compare_revision > 0 {
            return self.render_compare_overview(detail, palette);
        }

        let rev = &detail.revision;
        let short_sha: String = rev.head_sha.chars().take(12).collect();
        let mut left_col = v_flex().flex_1().min_w_0().gap(px(14.));

        if let Some(doc) = &detail.design_doc {
            let doc_id = doc.id.clone();
            let doc_meta = if doc.revision > 0 && doc.revision != doc.current_revision {
                format!(
                    "{} · r{} (latest r{})",
                    doc.title, doc.revision, doc.current_revision
                )
            } else {
                doc.title.clone()
            };
            left_col = left_col.child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .p(px(12.))
                    .rounded(px(8.))
                    .bg(palette.surface)
                    .border_1()
                    .border_color(palette.border)
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .child(tone_pill(
                                "Design doc",
                                palette.info_bg,
                                palette.info_border,
                                palette.info,
                            ))
                            .child(div().text_sm().text_color(palette.fg).child(doc_meta)),
                    )
                    .child(
                        Button::new("overview-open-design-doc")
                            .outline()
                            .xsmall()
                            .label("Open document")
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.emit(ReviewDetailEvent::Navigate(AppRoute::Document {
                                    id: doc_id.clone(),
                                }));
                            })),
                    ),
            );
        }

        if !rev.step_summary_md.trim().is_empty() {
            let band_title = if short_sha.is_empty() {
                format!("What changed in revision r{}", rev.revision)
            } else {
                format!("What changed in revision r{} ({})", rev.revision, short_sha)
            };
            left_col = left_col.child(
                v_flex()
                    .p(px(14.))
                    .rounded(px(8.))
                    .bg(palette.surface)
                    .border_1()
                    .border_color(palette.border)
                    .gap(px(8.))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(palette.accent)
                            .child(band_title),
                    )
                    .child(
                        TextView::markdown(
                            SharedString::from(format!("overview-step-r{}", rev.revision)),
                            rev.step_summary_md.clone(),
                        )
                        .plugin(self.mermaid_plugin.clone())
                        .selectable(true),
                    ),
            );
        }

        let has_design_content = detail
            .design_doc
            .as_ref()
            .is_some_and(|doc| !doc.content_md.trim().is_empty());

        if has_design_content {
            if !rev.summary_md.trim().is_empty() {
                let expanded = self.overview_branch_summary_expanded;
                left_col = left_col.child(
                    v_flex()
                        .p(px(14.))
                        .rounded(px(8.))
                        .bg(palette.surface)
                        .border_1()
                        .border_color(palette.border)
                        .gap(px(8.))
                        .child(
                            h_flex()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(palette.fg)
                                        .child("Branch implementation summary"),
                                )
                                .child(
                                    Button::new("overview-toggle-branch-summary")
                                        .ghost()
                                        .xsmall()
                                        .label(if expanded { "Collapse" } else { "Expand" })
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.overview_branch_summary_expanded =
                                                !this.overview_branch_summary_expanded;
                                            cx.notify();
                                        })),
                                ),
                        )
                        .when(expanded, |el| {
                            el.child(
                                TextView::markdown(
                                    SharedString::from(format!(
                                        "overview-branch-r{}",
                                        rev.revision
                                    )),
                                    rev.summary_md.clone(),
                                )
                                .plugin(self.mermaid_plugin.clone())
                                .selectable(true),
                            )
                        }),
                );
            }
            if let Some(doc) = &detail.design_doc {
                left_col = left_col.child(
                    v_flex()
                        .p(px(14.))
                        .rounded(px(8.))
                        .bg(palette.surface)
                        .border_1()
                        .border_color(palette.border)
                        .child(
                            TextView::markdown(
                                SharedString::from(format!("overview-doc-{}", doc.id)),
                                doc.content_md.clone(),
                            )
                            .plugin(self.mermaid_plugin.clone())
                            .selectable(true),
                        ),
                );
            }
        } else if !rev.summary_md.trim().is_empty() {
            left_col = left_col.child(
                v_flex()
                    .p(px(14.))
                    .rounded(px(8.))
                    .bg(palette.surface)
                    .border_1()
                    .border_color(palette.border)
                    .child(
                        TextView::markdown(
                            SharedString::from(format!("overview-summary-r{}", rev.revision)),
                            rev.summary_md.clone(),
                        )
                        .plugin(self.mermaid_plugin.clone())
                        .selectable(true),
                    ),
            );
        } else {
            left_col = left_col.child(
                div()
                    .p(px(16.))
                    .rounded(px(8.))
                    .bg(palette.surface)
                    .border_1()
                    .border_color(palette.border)
                    .text_sm()
                    .text_color(palette.fg_muted)
                    .child("No overview notes for this revision."),
            );
        }

        if !rev.tests.is_empty() {
            let passed = rev.tests.iter().filter(|t| t.passed).count();
            let mut tests_card = v_flex()
                .p(px(14.))
                .rounded(px(8.))
                .bg(palette.surface)
                .border_1()
                .border_color(palette.border)
                .gap(px(8.))
                .child(
                    h_flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(palette.fg)
                                .child("Reported Tests"),
                        )
                        .child(tone_pill(
                            format!("{passed}/{} passed", rev.tests.len()),
                            if passed == rev.tests.len() {
                                palette.ok_bg
                            } else {
                                palette.danger_bg
                            },
                            if passed == rev.tests.len() {
                                palette.ok_border
                            } else {
                                palette.danger_border
                            },
                            if passed == rev.tests.len() {
                                palette.ok
                            } else {
                                palette.danger
                            },
                        )),
                );
            for test in &rev.tests {
                tests_card = tests_card.child(
                    v_flex()
                        .p(px(8.))
                        .rounded(px(6.))
                        .bg(palette.surface_2)
                        .border_1()
                        .border_color(palette.border)
                        .gap(px(4.))
                        .child(
                            h_flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_family("OpenMono")
                                        .text_color(palette.fg)
                                        .child(test.command.clone()),
                                )
                                .child(tone_pill(
                                    if test.passed { "pass" } else { "fail" },
                                    if test.passed {
                                        palette.ok_bg
                                    } else {
                                        palette.danger_bg
                                    },
                                    if test.passed {
                                        palette.ok_border
                                    } else {
                                        palette.danger_border
                                    },
                                    if test.passed {
                                        palette.ok
                                    } else {
                                        palette.danger
                                    },
                                )),
                        )
                        .when(!test.summary.trim().is_empty(), |el| {
                            el.child(
                                div()
                                    .text_xs()
                                    .text_color(palette.fg_muted)
                                    .child(test.summary.clone()),
                            )
                        }),
                );
            }
            left_col = left_col.child(tests_card);
        }

        if let Some(diag) = &rev.diagram {
            let entity = cx.entity();
            let on_toggle_code: DiagramToggleCodeHandler = {
                let entity = entity.clone();
                Rc::new(move |show_code, _, cx| {
                    entity.update(cx, |this, cx| this.toggle_diagram_code(show_code, cx));
                })
            };
            let on_jump: DiagramJumpHandler = Rc::new(move |file_path, line, window, cx| {
                entity.update(cx, |this, cx| {
                    this.jump_to_file_line(None, &file_path, DiffSide::Modified, line, window, cx);
                });
            });
            left_col = left_col.child(render_review_diagram(
                "review-overview-diagram",
                diag,
                &rev.diagram_mermaid,
                self.show_diagram_code,
                palette,
                on_toggle_code,
                on_jump,
            ));
        } else if !rev.diagram_mermaid.trim().is_empty() {
            let fenced = format!("```mermaid\n{}\n```", rev.diagram_mermaid.trim());
            left_col = left_col.child(
                v_flex()
                    .p(px(14.))
                    .rounded(px(8.))
                    .bg(palette.surface)
                    .border_1()
                    .border_color(palette.border)
                    .gap(px(8.))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(palette.fg)
                            .child("Architecture Diagram"),
                    )
                    .child(
                        TextView::markdown(
                            SharedString::from(format!("overview-mermaid-r{}", rev.revision)),
                            fenced,
                        )
                        .plugin(self.mermaid_plugin.clone())
                        .selectable(true),
                    ),
            );
        }

        let content_row = if rev.reading_order.is_empty() {
            h_flex().w_full().child(left_col)
        } else {
            let mut order_list = v_flex().gap(px(4.));
            for (idx, path) in rev.reading_order.iter().enumerate() {
                let target = path.clone();
                order_list = order_list.child(
                    Button::new(SharedString::from(format!("reading-order-{idx}")))
                        .ghost()
                        .xsmall()
                        .label(format!("{}. {}", idx + 1, path))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.jump_to_file_line(
                                None,
                                &target,
                                DiffSide::Modified,
                                1,
                                window,
                                cx,
                            );
                        })),
                );
            }
            let rail_card = v_flex()
                .w(px(260.))
                .flex_shrink_0()
                .p(px(12.))
                .rounded(px(8.))
                .bg(palette.surface)
                .border_1()
                .border_color(palette.border)
                .gap(px(8.))
                .child(
                    div()
                        .text_xs()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(palette.fg_muted)
                        .child("Recommended reading order"),
                )
                .child(order_list);
            h_flex()
                .w_full()
                .items_start()
                .gap(px(16.))
                .child(left_col)
                .child(rail_card)
        };

        div()
            .id("review-overview-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p(px(20.))
            .child(content_row)
            .into_any_element()
    }

    fn render_compare_overview(
        &self,
        detail: &ReviewDetail,
        palette: GruvboxPalette,
    ) -> AnyElement {
        let mut container = v_flex().gap(px(12.)).child(
            div()
                .p(px(12.))
                .rounded(px(8.))
                .bg(palette.info_bg)
                .border_1()
                .border_color(palette.info_border)
                .text_sm()
                .text_color(palette.info)
                .child(format!(
                    "Comparing r{} -> r{}. Revision delta notes appear below.",
                    self.compare_revision, detail.revision.revision
                )),
        );

        let mut delta_count = 0usize;
        for rev in &detail.revisions {
            if rev.revision <= self.compare_revision || rev.revision > detail.revision.revision {
                continue;
            }
            delta_count += 1;
            let short_sha: String = rev.head_sha.chars().take(12).collect();
            let heading = if short_sha.is_empty() {
                format!("Revision r{}", rev.revision)
            } else {
                format!("Revision r{} ({})", rev.revision, short_sha)
            };
            container = container.child(
                v_flex()
                    .p(px(14.))
                    .rounded(px(8.))
                    .bg(palette.surface)
                    .border_1()
                    .border_color(palette.border)
                    .gap(px(8.))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(palette.fg)
                            .child(heading),
                    )
                    .child(if rev.step_summary_md.trim().is_empty() {
                        div()
                            .text_xs()
                            .text_color(palette.fg_muted)
                            .child("No step summary recorded for this revision.")
                            .into_any_element()
                    } else {
                        TextView::markdown(
                            SharedString::from(format!("compare-delta-r{}", rev.revision)),
                            rev.step_summary_md.clone(),
                        )
                        .plugin(self.mermaid_plugin.clone())
                        .selectable(true)
                        .into_any_element()
                    }),
            );
        }

        if delta_count == 0 {
            container = container.child(
                div()
                    .p(px(14.))
                    .rounded(px(8.))
                    .bg(palette.surface)
                    .border_1()
                    .border_color(palette.border)
                    .text_sm()
                    .text_color(palette.fg_muted)
                    .child("No revisions found in this compare range."),
            );
        }

        div()
            .id("review-compare-overview-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p(px(20.))
            .child(container)
            .into_any_element()
    }
}
