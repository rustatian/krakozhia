use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, Context, InteractiveElement as _, IntoElement as _, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window, div, px,
};
use gpui_component::WindowExt as _;
use gpui_component::dialog::{DialogClose, DialogFooter};
use gpui_component::tooltip::Tooltip;
use gpui_component::{ActiveTheme as _, h_flex, v_flex};
use gpui_kit_assets::IconName;

use crate::api::{ReviewDesignDoc, ReviewDetail, ReviewRevision};
use crate::theme::{MONO_FONT, ThemePalette};
use crate::ui::code_diff::DiffSide;
use crate::ui::kit::{
    ActionButtonSpec, ActionSize, ActionVariant, Metrics, PaneResizeDrag, PaneResizeUpdate,
    ResizeHandleAnchor, action_button, empty_state, markdown_view, pane_resize_capture_layer,
    section_header, surface_card, tone_badge, update_pane_resize_drag, vertical_resize_handle,
};

use super::detail::{OVERVIEW_RAIL_DEFAULT_W, OVERVIEW_RAIL_MIN_W, ReviewDetailView};
use super::diagram::{
    DiagramJumpHandler, DiagramToggleCodeHandler, ReviewDiagramProps, render_review_diagram,
};

#[derive(Debug, Clone, PartialEq, Eq)]
struct OverviewHeading {
    level: u8,
    title: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct MarkdownSection {
    heading: Option<OverviewHeading>,
    markdown: String,
}

struct OverviewTocEntry {
    title: String,
    level: u8,
    item_index: usize,
}

struct InheritedHeader {
    title: &'static str,
    from_revision: i32,
}

struct MarkdownSectionsOpts<'a> {
    markdown: &'a str,
    id_prefix: &'a str,
    fallback_toc_title: &'static str,
    first_card_header: Option<InheritedHeader>,
    palette: ThemePalette,
}

#[derive(Clone, Copy)]
struct FenceMarker {
    ch: char,
    len: usize,
}

fn parse_fence_marker(trimmed: &str) -> Option<FenceMarker> {
    let first = trimmed.chars().next()?;
    if first != '`' && first != '~' {
        return None;
    }
    let count = trimmed.chars().take_while(|c| *c == first).count();
    (count >= 3).then_some(FenceMarker {
        ch: first,
        len: count,
    })
}

fn parse_atx_heading(line: &str) -> Option<OverviewHeading> {
    let leading_spaces = line.bytes().take_while(|b| *b == b' ').count();
    if leading_spaces > 3 {
        return None;
    }
    let trimmed = line[leading_spaces..].trim_end();
    let (level, rest) = if let Some(r) = trimmed.strip_prefix("### ") {
        (3u8, r)
    } else if let Some(r) = trimmed.strip_prefix("## ") {
        (2u8, r)
    } else {
        (1u8, trimmed.strip_prefix("# ")?)
    };
    let trimmed_hashes = rest.trim_end_matches('#');
    let title = if trimmed_hashes.len() < rest.len()
        && (trimmed_hashes.is_empty() || trimmed_hashes.ends_with(char::is_whitespace))
    {
        trimmed_hashes.trim()
    } else {
        rest.trim()
    };
    if title.is_empty() {
        return None;
    }
    Some(OverviewHeading {
        level,
        title: title.to_string(),
    })
}

fn extract_markdown_sections(md: &str) -> Vec<MarkdownSection> {
    if md.trim().is_empty() {
        return Vec::new();
    }

    let mut sections: Vec<MarkdownSection> = Vec::new();
    let mut current_heading: Option<OverviewHeading> = None;
    let mut current_lines: Vec<&str> = Vec::new();
    let mut active_fence: Option<FenceMarker> = None;

    for line in md.lines() {
        let trimmed = line.trim();
        if let Some(fence) = active_fence {
            if let Some(marker) = parse_fence_marker(trimmed)
                && marker.ch == fence.ch
                && marker.len >= fence.len
                && trimmed.chars().skip(marker.len).all(char::is_whitespace)
            {
                active_fence = None;
            }
            current_lines.push(line);
            continue;
        }

        if let Some(marker) = parse_fence_marker(trimmed) {
            // Backtick info strings cannot contain other backticks per CommonMark.
            if marker.ch != '`' || !trimmed.chars().skip(marker.len).any(|c| c == '`') {
                active_fence = Some(marker);
                current_lines.push(line);
                continue;
            }
        }

        if let Some(heading) = parse_atx_heading(line) {
            let body = current_lines.join("\n").trim().to_string();
            if !body.is_empty() || current_heading.is_some() {
                sections.push(MarkdownSection {
                    heading: current_heading.take(),
                    markdown: body,
                });
            }
            current_lines.clear();
            current_heading = Some(heading);
            current_lines.push(line);
        } else {
            current_lines.push(line);
        }
    }

    let tail = current_lines.join("\n").trim().to_string();
    if !tail.is_empty() || current_heading.is_some() {
        sections.push(MarkdownSection {
            heading: current_heading,
            markdown: tail,
        });
    }

    sections
}

pub(super) fn inherited_guidance_revision(rev: &ReviewRevision) -> Option<i32> {
    (rev.guidance_from_revision > 0 && rev.guidance_from_revision != rev.revision)
        .then_some(rev.guidance_from_revision)
}

impl ReviewDetailView {
    fn append_markdown_sections(
        &self,
        opts: MarkdownSectionsOpts<'_>,
        sections: &mut Vec<AnyElement>,
        toc_entries: &mut Vec<OverviewTocEntry>,
    ) {
        let parsed = extract_markdown_sections(opts.markdown);
        let has_headings = parsed.iter().any(|s| s.heading.is_some());
        let mut first_header = opts.first_card_header;
        for (sec_idx, sec) in parsed.into_iter().enumerate() {
            let item_index = sections.len();
            if let Some(heading) = sec.heading {
                toc_entries.push(OverviewTocEntry {
                    title: heading.title,
                    level: heading.level,
                    item_index,
                });
            } else if !has_headings && sec_idx == 0 {
                toc_entries.push(OverviewTocEntry {
                    title: opts.fallback_toc_title.to_string(),
                    level: 1,
                    item_index,
                });
            }
            let mut card_body = v_flex().w_full().min_w_0().p(px(14.)).gap(px(8.));
            if sec_idx == 0
                && let Some(header) = first_header.take()
            {
                card_body = card_body.child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .flex_wrap()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            div()
                                .text_size(px(Metrics::TYPE_BODY))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(opts.palette.fg)
                                .child(header.title),
                        )
                        .child(tone_badge(
                            format!("Inherited from r{}", header.from_revision),
                            opts.palette.info_tone(),
                        )),
                );
            }
            card_body = card_body.child(markdown_view(
                SharedString::from(format!("{}-{sec_idx}", opts.id_prefix)),
                sec.markdown,
                self.mermaid_plugin.clone(),
                opts.palette,
            ));
            sections.push(
                surface_card(opts.palette)
                    .child(card_body)
                    .into_any_element(),
            );
        }
    }

    fn open_design_doc_modal(
        &mut self,
        doc: ReviewDesignDoc,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mermaid_plugin = self.mermaid_plugin.clone();
        let title = if doc.title.trim().is_empty() {
            doc.id.clone()
        } else {
            doc.title.clone()
        };
        let subtitle = if doc.revision > 0 && doc.revision != doc.current_revision {
            format!("r{} (latest r{})", doc.revision, doc.current_revision)
        } else if doc.revision > 0 {
            format!("r{}", doc.revision)
        } else {
            String::new()
        };
        window.open_dialog(cx, move |dialog, _, cx| {
            let palette = ThemePalette::for_mode(cx.theme().mode);
            let mut body = v_flex().w_full().min_w_0().gap(px(10.));
            if !subtitle.is_empty() {
                body = body.child(
                    div()
                        .text_size(px(Metrics::TYPE_DESC))
                        .text_color(palette.fg_muted)
                        .child(format!("{} · {subtitle}", doc.id)),
                );
            }
            if doc.content_md.trim().is_empty() {
                body = body.child(
                    div()
                        .text_size(px(Metrics::TYPE_BODY))
                        .text_color(palette.fg_muted)
                        .child("No design document content recorded for this revision."),
                );
            } else {
                body = body.child(markdown_view(
                    SharedString::from(format!("design-doc-modal-{}", doc.id)),
                    doc.content_md.clone(),
                    mermaid_plugin.clone(),
                    palette,
                ));
            }
            dialog
                .title(title.clone())
                .width(px(760.))
                .child(
                    div()
                        .id("overview-design-doc-modal-scroll")
                        .w_full()
                        .min_w_0()
                        .max_h(px(620.))
                        .overflow_x_hidden()
                        .overflow_y_scroll()
                        .restrict_scroll_to_axis()
                        .child(body),
                )
                .footer(DialogFooter::new().child(DialogClose::new().trigger(|b| b.label("Close"))))
        });
    }

    pub(super) fn render_overview_tab(
        &self,
        detail: &ReviewDetail,
        palette: ThemePalette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.compare_revision > 0 {
            return self.render_compare_overview(detail, palette);
        }
        let overview_rail_w = self.effective_overview_rail_width(window);

        let rev = &detail.revision;
        let view = cx.entity();
        let short_sha: String = rev.head_sha.chars().take(12).collect();
        let inherited_rev = inherited_guidance_revision(rev);
        let info_tone = palette.info_tone();
        let ok_tone = palette.ok_tone();
        let danger_tone = palette.danger_tone();
        let mut sections: Vec<AnyElement> = Vec::new();
        let mut toc_entries: Vec<OverviewTocEntry> = Vec::new();

        if let Some(doc) = &detail.design_doc {
            let doc_empty = doc.content_md.trim().is_empty();
            let doc_meta = if doc.revision > 0 && doc.revision != doc.current_revision {
                format!(
                    "{} · r{} (latest r{})",
                    doc.title, doc.revision, doc.current_revision
                )
            } else {
                doc.title.clone()
            };
            let view = view.clone();
            sections.push(
                surface_card(palette)
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap(px(12.))
                            .p(px(12.))
                            .child(
                                h_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .flex_wrap()
                                    .items_center()
                                    .gap(px(8.))
                                    .child(tone_badge("Design doc", info_tone))
                                    .child(
                                        div()
                                            .min_w_0()
                                            .text_size(px(Metrics::TYPE_BODY))
                                            .text_color(palette.fg)
                                            .child(doc_meta),
                                    ),
                            )
                            .child(action_button(
                                ActionButtonSpec {
                                    id: "overview-open-design-doc".into(),
                                    label: Some("Open document".into()),
                                    icon: Some(IconName::FileText),
                                    variant: ActionVariant::Secondary,
                                    size: ActionSize::Row,
                                    disabled: doc_empty,
                                    tooltip: doc_empty.then_some(
                                        "No design document content recorded for this revision."
                                            .into(),
                                    ),
                                    palette,
                                },
                                move |window, cx| {
                                    view.update(cx, |this, cx| {
                                        if let Some(doc) =
                                            this.detail.as_ref().and_then(|d| d.design_doc.clone())
                                        {
                                            this.open_design_doc_modal(doc, window, cx);
                                        }
                                    });
                                },
                            )),
                    )
                    .into_any_element(),
            );
        }

        if !rev.step_summary_md.trim().is_empty() {
            let band_title = if short_sha.is_empty() {
                format!("What changed in revision r{}", rev.revision)
            } else {
                format!("What changed in revision r{} ({})", rev.revision, short_sha)
            };
            let item_index = sections.len();
            sections.push(
                surface_card(palette)
                    .child(
                        v_flex()
                            .w_full()
                            .min_w_0()
                            .p(px(14.))
                            .gap(px(8.))
                            .child(
                                div()
                                    .text_size(px(Metrics::TYPE_BODY))
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(palette.accent)
                                    .child(band_title),
                            )
                            .child(markdown_view(
                                SharedString::from(format!("overview-step-r{}", rev.revision)),
                                rev.step_summary_md.clone(),
                                self.mermaid_plugin.clone(),
                                palette,
                            )),
                    )
                    .into_any_element(),
            );
            toc_entries.push(OverviewTocEntry {
                title: format!("Step summary (r{})", rev.revision),
                level: 1,
                item_index,
            });
        }

        let has_design_content = detail
            .design_doc
            .as_ref()
            .is_some_and(|doc| !doc.content_md.trim().is_empty());

        if has_design_content {
            if !rev.summary_md.trim().is_empty() {
                let expanded = self.overview_branch_summary_expanded;
                let item_index = sections.len();
                let view = view.clone();
                sections.push(
                    surface_card(palette)
                        .child(
                            v_flex()
                                .w_full()
                                .min_w_0()
                                .p(px(14.))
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
                                            h_flex()
                                                .min_w_0()
                                                .flex_wrap()
                                                .items_center()
                                                .gap(px(8.))
                                                .child(
                                                    div()
                                                        .text_size(px(Metrics::TYPE_BODY))
                                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                                        .text_color(palette.fg)
                                                        .child("Branch implementation summary"),
                                                )
                                                .when_some(inherited_rev, |el, from_rev| {
                                                    el.child(tone_badge(
                                                        format!("Inherited from r{from_rev}"),
                                                        info_tone,
                                                    ))
                                                }),
                                        )
                                        .child(action_button(
                                            ActionButtonSpec {
                                                id: "overview-toggle-branch-summary".into(),
                                                label: Some(
                                                    if expanded { "Collapse" } else { "Expand" }
                                                        .into(),
                                                ),
                                                icon: Some(if expanded {
                                                    IconName::ChevronDown
                                                } else {
                                                    IconName::ChevronRight
                                                }),
                                                variant: ActionVariant::Ghost,
                                                size: ActionSize::Row,
                                                disabled: false,
                                                tooltip: None,
                                                palette,
                                            },
                                            move |_, cx| {
                                                view.update(cx, |this, cx| {
                                                    this.overview_branch_summary_expanded =
                                                        !this.overview_branch_summary_expanded;
                                                    cx.notify();
                                                });
                                            },
                                        )),
                                )
                                .when(expanded, |el| {
                                    el.child(markdown_view(
                                        SharedString::from(format!(
                                            "overview-branch-r{}",
                                            rev.revision
                                        )),
                                        rev.summary_md.clone(),
                                        self.mermaid_plugin.clone(),
                                        palette,
                                    ))
                                }),
                        )
                        .into_any_element(),
                );
                toc_entries.push(OverviewTocEntry {
                    title: "Branch summary".to_string(),
                    level: 1,
                    item_index,
                });
            }
            if let Some(doc) = &detail.design_doc {
                let doc_id_prefix = format!("overview-doc-{}", doc.id);
                self.append_markdown_sections(
                    MarkdownSectionsOpts {
                        markdown: &doc.content_md,
                        id_prefix: &doc_id_prefix,
                        fallback_toc_title: "Design document",
                        first_card_header: None,
                        palette,
                    },
                    &mut sections,
                    &mut toc_entries,
                );
            }
        } else if !rev.summary_md.trim().is_empty() {
            let summary_id_prefix = format!("overview-summary-r{}", rev.revision);
            self.append_markdown_sections(
                MarkdownSectionsOpts {
                    markdown: &rev.summary_md,
                    id_prefix: &summary_id_prefix,
                    fallback_toc_title: "Branch summary",
                    first_card_header: inherited_rev.map(|from_revision| InheritedHeader {
                        title: "Branch summary",
                        from_revision,
                    }),
                    palette,
                },
                &mut sections,
                &mut toc_entries,
            );
        }

        if !rev.tests.is_empty() {
            let passed = rev.tests.iter().filter(|t| t.passed).count();
            let mut tests_body =
                v_flex()
                    .w_full()
                    .min_w_0()
                    .p(px(14.))
                    .gap(px(8.))
                    .child(section_header(
                        "Reported Tests",
                        Some(
                            tone_badge(
                                format!("{passed}/{} passed", rev.tests.len()),
                                if passed == rev.tests.len() {
                                    ok_tone
                                } else {
                                    danger_tone
                                },
                            )
                            .into_any_element(),
                        ),
                        palette,
                    ));
            for test in &rev.tests {
                tests_body = tests_body.child(
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .p(px(10.))
                        .rounded(px(Metrics::RADIUS_MD))
                        .bg(palette.surface_2)
                        .border_1()
                        .border_color(palette.border_subtle)
                        .gap(px(4.))
                        .child(
                            h_flex()
                                .w_full()
                                .min_w_0()
                                .items_center()
                                .justify_between()
                                .gap(px(8.))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_size(px(Metrics::TYPE_DESC))
                                        .font_family(MONO_FONT)
                                        .text_color(palette.fg)
                                        .child(test.command.clone()),
                                )
                                .child(tone_badge(
                                    if test.passed { "pass" } else { "fail" },
                                    if test.passed { ok_tone } else { danger_tone },
                                )),
                        )
                        .when(!test.summary.trim().is_empty(), |el| {
                            el.child(
                                div()
                                    .text_size(px(Metrics::TYPE_DESC))
                                    .text_color(palette.fg_muted)
                                    .child(test.summary.clone()),
                            )
                        }),
                );
            }
            let item_index = sections.len();
            sections.push(surface_card(palette).child(tests_body).into_any_element());
            toc_entries.push(OverviewTocEntry {
                title: "Reported tests".to_string(),
                level: 1,
                item_index,
            });
        }

        if let Some(diag) = &rev.diagram {
            let entity = view;
            let on_toggle_code: DiagramToggleCodeHandler = {
                let entity = entity.clone();
                Rc::new(move |show_code, _, cx| {
                    entity.update(cx, |this, cx| this.toggle_diagram_code(show_code, cx));
                })
            };
            let diagram_target_rev = inherited_rev;
            let on_jump: DiagramJumpHandler = Rc::new(move |file_path, line, window, cx| {
                entity.update(cx, |this, cx| {
                    this.jump_to_file_line(
                        diagram_target_rev,
                        &file_path,
                        DiffSide::Modified,
                        line,
                        window,
                        cx,
                    );
                });
            });
            let item_index = sections.len();
            sections.push(render_review_diagram(ReviewDiagramProps {
                id_prefix: "review-overview-diagram",
                diagram: diag,
                fallback_mermaid: &rev.diagram_mermaid,
                show_code: self.show_diagram_code,
                inherited_from_revision: inherited_rev,
                palette,
                on_toggle_code,
                on_jump,
            }));
            toc_entries.push(OverviewTocEntry {
                title: "Architecture diagram".to_string(),
                level: 1,
                item_index,
            });
        } else if !rev.diagram_mermaid.trim().is_empty() {
            let fenced = format!("```mermaid\n{}\n```", rev.diagram_mermaid.trim());
            let item_index = sections.len();
            sections.push(
                surface_card(palette)
                    .child(
                        v_flex()
                            .w_full()
                            .min_w_0()
                            .p(px(14.))
                            .gap(px(8.))
                            .child(
                                h_flex()
                                    .w_full()
                                    .min_w_0()
                                    .flex_wrap()
                                    .items_center()
                                    .gap(px(8.))
                                    .child(
                                        div()
                                            .text_size(px(Metrics::TYPE_BODY))
                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                            .text_color(palette.fg)
                                            .child("Architecture Diagram"),
                                    )
                                    .when_some(inherited_rev, |el, from_rev| {
                                        el.child(tone_badge(
                                            format!("Inherited from r{from_rev}"),
                                            info_tone,
                                        ))
                                    }),
                            )
                            .child(markdown_view(
                                SharedString::from(format!("overview-mermaid-r{}", rev.revision)),
                                fenced,
                                self.mermaid_plugin.clone(),
                                palette,
                            )),
                    )
                    .into_any_element(),
            );
            toc_entries.push(OverviewTocEntry {
                title: "Architecture diagram".to_string(),
                level: 1,
                item_index,
            });
        }

        if !has_design_content
            && rev.summary_md.trim().is_empty()
            && rev.step_summary_md.trim().is_empty()
            && rev.tests.is_empty()
            && rev.diagram.is_none()
            && rev.diagram_mermaid.trim().is_empty()
        {
            sections.push(
                surface_card(palette)
                    .child(empty_state(
                        IconName::FileText,
                        "No overview notes",
                        "No overview notes were recorded for this revision.",
                        None,
                        palette,
                    ))
                    .into_any_element(),
            );
        }

        let scroll_pane = div()
            .id("review-overview-scroll")
            .track_scroll(&self.overview_scroll_handle)
            .flex_1()
            .min_w_0()
            .min_h_0()
            .h_full()
            .overflow_x_hidden()
            .overflow_y_scroll()
            .restrict_scroll_to_axis()
            .pr(px(4.))
            .flex()
            .flex_col()
            .gap(px(14.))
            .children(sections);

        let view_drag_move = cx.entity();
        let view_drag_up = cx.entity();
        let view_drag_start = cx.entity();
        let view_drag_reset = cx.entity();
        let show_rail = !toc_entries.is_empty() || !rev.reading_order.is_empty();
        let rail_dragging = show_rail && self.resizing_overview_rail.is_some();

        let mut outer = h_flex()
            .id("review-overview-outer")
            .relative()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .size_full()
            .items_start()
            .gap(px(16.))
            .p(px(Metrics::PAGE_EDGE))
            .child(pane_resize_capture_layer(
                rail_dragging,
                move |ev, window, cx| {
                    if view_drag_move.read(cx).resizing_overview_rail.is_none() {
                        return false;
                    }
                    view_drag_move.update(cx, |this, cx| {
                        if !show_rail {
                            this.resizing_overview_rail = None;
                            cx.notify();
                            return false;
                        }
                        let max_w = this.effective_overview_rail_max_w(window);
                        let mut width = this.effective_overview_rail_width(window);
                        match update_pane_resize_drag(
                            &mut this.resizing_overview_rail,
                            &mut width,
                            ev,
                            OVERVIEW_RAIL_MIN_W,
                            max_w,
                            true,
                        ) {
                            PaneResizeUpdate::Resized => {
                                this.overview_rail_width = width;
                                cx.notify();
                            }
                            PaneResizeUpdate::Ended => {
                                cx.notify();
                            }
                            PaneResizeUpdate::Unchanged => {}
                        }
                        true
                    })
                },
                move |_, cx| {
                    if view_drag_up.read(cx).resizing_overview_rail.is_none() {
                        return false;
                    }
                    view_drag_up.update(cx, |this, cx| {
                        if this.resizing_overview_rail.take().is_some() {
                            cx.notify();
                            show_rail
                        } else {
                            false
                        }
                    })
                },
            ))
            .child(scroll_pane);

        if show_rail {
            let mut rail = div()
                .id("review-overview-rail")
                .track_scroll(&self.overview_rail_scroll_handle)
                .w(px(overview_rail_w))
                .h_full()
                .min_h_0()
                .flex_shrink_0()
                .overflow_x_hidden()
                .overflow_y_scroll()
                .restrict_scroll_to_axis()
                .flex()
                .flex_col()
                .gap(px(12.));

            if !toc_entries.is_empty() {
                let mut toc_list = v_flex().w_full().min_w_0().gap(px(2.));
                for (idx, entry) in toc_entries.into_iter().enumerate() {
                    let item_ix = entry.item_index;
                    let tip_title = SharedString::from(entry.title.clone());
                    let indent = px(6. + 10. * f32::from(entry.level.saturating_sub(1)));
                    toc_list = toc_list.child(
                        div()
                            .id(SharedString::from(format!("overview-toc-{idx}")))
                            .debug_selector(move || format!("overview-toc-{idx}"))
                            .w_full()
                            .min_w_0()
                            .pl(indent)
                            .pr(px(6.))
                            .py(px(4.))
                            .rounded(px(Metrics::RADIUS_SM))
                            .cursor_pointer()
                            .text_size(px(Metrics::TYPE_DESC))
                            .text_color(palette.fg_muted)
                            .tooltip(move |window, cx| {
                                Tooltip::new(tip_title.clone()).build(window, cx)
                            })
                            .hover(move |s| s.bg(palette.hover).text_color(palette.fg))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.overview_scroll_handle.scroll_to_top_of_item(item_ix);
                                cx.notify();
                            }))
                            .child(div().min_w_0().truncate().child(entry.title)),
                    );
                }
                rail = rail.child(
                    surface_card(palette).child(
                        v_flex()
                            .w_full()
                            .min_w_0()
                            .p(px(12.))
                            .gap(px(8.))
                            .child(section_header("On this page", None, palette))
                            .child(toc_list),
                    ),
                );
            }

            if !rev.reading_order.is_empty() {
                let mut order_list = v_flex().w_full().min_w_0().gap(px(2.));
                for (idx, path) in rev.reading_order.iter().enumerate() {
                    let target = path.clone();
                    let tip_path = SharedString::from(path.clone());
                    let (dir_part, file_name) = match path.rsplit_once('/') {
                        Some((dir, name)) if !dir.is_empty() && !name.is_empty() => {
                            (Some(dir), name)
                        }
                        _ => (None, path.as_str()),
                    };
                    let num_label = format!("{}.", idx + 1);
                    let file_label = file_name.to_string();
                    let dir_label = dir_part.map(str::to_string);
                    order_list = order_list.child(
                        div()
                            .id(SharedString::from(format!("reading-order-{idx}")))
                            .w_full()
                            .min_w_0()
                            .px(px(6.))
                            .py(px(5.))
                            .rounded(px(Metrics::RADIUS_SM))
                            .cursor_pointer()
                            .tooltip(move |window, cx| {
                                Tooltip::new(tip_path.clone()).build(window, cx)
                            })
                            .hover(move |s| s.bg(palette.hover))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.jump_to_file_header(&target, window, cx);
                            }))
                            .child(
                                v_flex()
                                    .w_full()
                                    .min_w_0()
                                    .gap(px(1.))
                                    .child(
                                        h_flex()
                                            .w_full()
                                            .min_w_0()
                                            .items_center()
                                            .gap(px(6.))
                                            .child(
                                                div()
                                                    .w(px(22.))
                                                    .flex_shrink_0()
                                                    .text_size(px(Metrics::TYPE_META))
                                                    .font_family(MONO_FONT)
                                                    .text_color(palette.fg_subtle)
                                                    .child(num_label),
                                            )
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .truncate()
                                                    .text_size(px(Metrics::TYPE_DESC))
                                                    .font_family(MONO_FONT)
                                                    .font_weight(gpui::FontWeight::MEDIUM)
                                                    .text_color(palette.fg)
                                                    .child(file_label),
                                            ),
                                    )
                                    .when_some(dir_label, |el, dir| {
                                        el.child(
                                            div()
                                                .pl(px(28.))
                                                .min_w_0()
                                                .truncate()
                                                .text_size(px(Metrics::TYPE_META))
                                                .font_family(MONO_FONT)
                                                .text_color(palette.fg_subtle)
                                                .child(dir),
                                        )
                                    }),
                            ),
                    );
                }
                rail = rail.child(
                    surface_card(palette).child(
                        v_flex()
                            .w_full()
                            .min_w_0()
                            .p(px(12.))
                            .gap(px(8.))
                            .child(section_header("Recommended reading order", None, palette))
                            .child(order_list),
                    ),
                );
            }

            outer = outer.child(rail).child(vertical_resize_handle(
                "review-overview-rail-resize-handle",
                ResizeHandleAnchor::Right(Metrics::PAGE_EDGE + overview_rail_w + 8.0),
                rail_dragging,
                palette,
                move |start_x, window, cx| {
                    view_drag_start.update(cx, |this, cx| {
                        this.resizing_overview_rail = Some(PaneResizeDrag {
                            start_x,
                            start_width: this.effective_overview_rail_width(window),
                        });
                        cx.notify();
                    });
                },
                move |_, cx| {
                    view_drag_reset.update(cx, |this, cx| {
                        this.overview_rail_width = OVERVIEW_RAIL_DEFAULT_W;
                        cx.notify();
                    });
                },
            ));
        }

        outer.into_any_element()
    }

    fn render_compare_overview(&self, detail: &ReviewDetail, palette: ThemePalette) -> AnyElement {
        let mut container = v_flex().w_full().min_w_0().gap(px(12.)).child(
            div()
                .w_full()
                .min_w_0()
                .p(px(12.))
                .rounded(px(Metrics::RADIUS_MD))
                .bg(palette.info_bg)
                .border_1()
                .border_color(palette.info_border)
                .text_size(px(Metrics::TYPE_DESC))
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
                surface_card(palette).child(
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .p(px(14.))
                        .gap(px(8.))
                        .child(
                            div()
                                .text_size(px(Metrics::TYPE_BODY))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(palette.fg)
                                .child(heading),
                        )
                        .child(if rev.step_summary_md.trim().is_empty() {
                            div()
                                .text_size(px(Metrics::TYPE_DESC))
                                .text_color(palette.fg_muted)
                                .child("No step summary recorded for this revision.")
                                .into_any_element()
                        } else {
                            markdown_view(
                                SharedString::from(format!("compare-delta-r{}", rev.revision)),
                                rev.step_summary_md.clone(),
                                self.mermaid_plugin.clone(),
                                palette,
                            )
                            .into_any_element()
                        }),
                ),
            );
        }

        if delta_count == 0 {
            container = container.child(surface_card(palette).child(empty_state(
                IconName::FileText,
                "No delta revisions",
                "No revisions found in this compare range.",
                None,
                palette,
            )));
        }

        div()
            .id("review-compare-overview-scroll")
            .flex_1()
            .h_full()
            .min_w_0()
            .min_h_0()
            .overflow_x_hidden()
            .overflow_y_scroll()
            .restrict_scroll_to_axis()
            .track_scroll(&self.overview_scroll_handle)
            .p(px(Metrics::PAGE_EDGE))
            .child(container)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_markdown_sections_handles_headings_fences_and_preamble() {
        #[derive(Debug, Clone, PartialEq, Eq)]
        struct ExpectedSection {
            heading: Option<OverviewHeading>,
            markdown: String,
        }

        struct Case {
            name: &'static str,
            input: &'static str,
            expected: Vec<ExpectedSection>,
        }

        let sec = |heading: Option<OverviewHeading>, markdown: &str| ExpectedSection {
            heading,
            markdown: markdown.to_string(),
        };
        let heading = |level: u8, title: &str| {
            Some(OverviewHeading {
                level,
                title: title.to_string(),
            })
        };

        let cases = [
            Case {
                name: "empty_string",
                input: "   \n  ",
                expected: vec![],
            },
            Case {
                name: "plain_text_without_headings",
                input: "Line one\nLine two",
                expected: vec![sec(None, "Line one\nLine two")],
            },
            Case {
                name: "preamble_plus_h1_h2_h3_and_trailing_hashes",
                input: "Preamble line\n\n# Top Title ###\nBody 1\n## Sub Section\n### Detail\nTail",
                expected: vec![
                    sec(None, "Preamble line"),
                    sec(heading(1, "Top Title"), "# Top Title ###\nBody 1"),
                    sec(heading(2, "Sub Section"), "## Sub Section"),
                    sec(heading(3, "Detail"), "### Detail\nTail"),
                ],
            },
            Case {
                name: "ignores_hash_comments_inside_fenced_blocks",
                input: "# Real Heading\n```bash\n# shell comment\n## not a heading\n```\n~~~sh\n# another comment\n~~~\n## Next Heading",
                expected: vec![
                    sec(
                        heading(1, "Real Heading"),
                        "# Real Heading\n```bash\n# shell comment\n## not a heading\n```\n~~~sh\n# another comment\n~~~",
                    ),
                    sec(heading(2, "Next Heading"), "## Next Heading"),
                ],
            },
            Case {
                name: "preserves_trailing_hash_when_not_closing_marker",
                input: "## Support C#\nDetails here",
                expected: vec![sec(heading(2, "Support C#"), "## Support C#\nDetails here")],
            },
        ];

        for case in cases {
            let actual: Vec<ExpectedSection> = extract_markdown_sections(case.input)
                .into_iter()
                .map(|s| ExpectedSection {
                    heading: s.heading,
                    markdown: s.markdown,
                })
                .collect();
            assert_eq!(actual, case.expected, "case {}", case.name);
        }
    }
}
