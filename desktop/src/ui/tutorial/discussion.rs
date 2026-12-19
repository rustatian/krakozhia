use std::collections::HashSet;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, Context, IntoElement, ParentElement as _, SharedString, Styled as _, div, px,
};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::clipboard::Clipboard;
use gpui_component::input::Textarea;
use gpui_component::text::TextView;
use gpui_component::{Disableable as _, Sizable as _, h_flex, v_flex};
use gpui_kit_assets::IconName;

use crate::api::{CodeReference, TutorialCommentThread, TutorialNote, relative_time_label};
use crate::assets::{ICON_MICRO, lucide_icon};
use crate::pb;
use crate::theme::{GruvboxPalette, MONO_FONT};
use crate::ui::review::badges::{comment_status_style, now_unix_secs, status_pill, tone_pill};

use super::detail::TutorialDetailView;
use super::{comment_author_label, note_category_style};

pub(super) struct CommentCardOptions<'a> {
    pub id_prefix: &'a str,
    pub compact: bool,
    pub hide_code_snippet: bool,
    pub now: i64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CommentStatusFilter {
    #[default]
    All,
    Open,
    Addressed,
    Resolved,
}

impl CommentStatusFilter {
    pub const ALL: [Self; 4] = [Self::All, Self::Open, Self::Addressed, Self::Resolved];

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Open => "Open",
            Self::Addressed => "Addressed",
            Self::Resolved => "Resolved",
        }
    }

    pub fn matches(self, status: pb::CommentStatus) -> bool {
        match self {
            Self::All => true,
            Self::Open => matches!(
                status,
                pb::CommentStatus::Open | pb::CommentStatus::Unspecified
            ),
            Self::Addressed => status == pb::CommentStatus::Addressed,
            Self::Resolved => status == pb::CommentStatus::Resolved,
        }
    }
}

fn format_line_location(file_path: &str, start_line: i32, end_line: i32) -> String {
    if file_path.is_empty() {
        return String::new();
    }
    if start_line <= 0 {
        return file_path.to_string();
    }
    if end_line > start_line {
        format!("{file_path}:{start_line}-{end_line}")
    } else {
        format!("{file_path}:{start_line}")
    }
}

impl TutorialDetailView {
    pub(super) fn render_code_ref_chips(
        &self,
        id_prefix: &str,
        refs: &[CodeReference],
        step_hint: Option<i32>,
        palette: GruvboxPalette,
        cx: &Context<Self>,
    ) -> Option<gpui::Div> {
        if refs.is_empty() {
            return None;
        }
        let mut chips = h_flex().flex_wrap().gap(px(6.));
        let mut expanded_cards = v_flex().gap(px(6.));
        let mut any_expanded = false;

        for (idx, code_ref) in refs.iter().enumerate() {
            let ref_key = format!("{id_prefix}-ref-{idx}");
            let expanded = self.expanded_code_refs.contains(&ref_key);
            let loc =
                format_line_location(&code_ref.file_path, code_ref.start_line, code_ref.end_line);
            let label = if code_ref.symbol.is_empty() {
                loc
            } else if loc.is_empty() {
                code_ref.symbol.clone()
            } else {
                format!("{} ({loc})", code_ref.symbol)
            };
            let label = if label.is_empty() {
                format!("ref {}", idx + 1)
            } else {
                label
            };

            let toggle_key = ref_key.clone();
            chips = chips.child(
                Button::new(SharedString::from(format!("btn-{ref_key}")))
                    .outline()
                    .xsmall()
                    .icon(IconName::FileText)
                    .label(label.clone())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.toggle_code_ref(toggle_key.clone(), cx);
                    })),
            );

            if expanded {
                any_expanded = true;
                let jump_ref = code_ref.clone();
                let snippet = code_ref.snippet.clone();
                expanded_cards = expanded_cards.child(
                    v_flex()
                        .p(px(8.))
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
                                        .text_xs()
                                        .font_family(MONO_FONT)
                                        .text_color(palette.fg_muted)
                                        .child(label),
                                )
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap(px(4.))
                                        .when(!snippet.trim().is_empty(), |el| {
                                            el.child(
                                                Clipboard::new(SharedString::from(format!(
                                                    "copy-{ref_key}"
                                                )))
                                                .value(snippet.clone())
                                                .tooltip("Copy snippet"),
                                            )
                                        })
                                        .when(!jump_ref.file_path.is_empty(), |el| {
                                            el.child(
                                                Button::new(SharedString::from(format!(
                                                    "jump-{ref_key}"
                                                )))
                                                .ghost()
                                                .xsmall()
                                                .icon(IconName::ExternalLink)
                                                .label("Jump")
                                                .on_click(cx.listener(
                                                    move |this, _, window, cx| {
                                                        this.jump_to_file_and_line(
                                                            &jump_ref.file_path,
                                                            jump_ref.start_line.max(1),
                                                            step_hint,
                                                            None,
                                                            window,
                                                            cx,
                                                        );
                                                    },
                                                )),
                                            )
                                        }),
                                ),
                        )
                        .when(!snippet.trim().is_empty(), |el| {
                            el.child(
                                div()
                                    .p(px(6.))
                                    .rounded(px(4.))
                                    .bg(palette.bg)
                                    .text_xs()
                                    .font_family(MONO_FONT)
                                    .text_color(palette.fg)
                                    .child(snippet),
                            )
                        }),
                );
            }
        }

        let mut wrapper = v_flex().gap(px(6.)).child(chips);
        if any_expanded {
            wrapper = wrapper.child(expanded_cards);
        }
        Some(wrapper)
    }

    pub(super) fn render_note_card(
        &self,
        id_prefix: &str,
        note: &TutorialNote,
        palette: GruvboxPalette,
        cx: &Context<Self>,
    ) -> gpui::Div {
        let style = note_category_style(note.category, palette);
        let line_label = if note.end_line > note.start_line {
            format!("L{}-{}", note.start_line, note.end_line)
        } else if note.start_line > 0 {
            format!("L{}", note.start_line)
        } else {
            String::new()
        };
        let refs_el = self.render_code_ref_chips(
            &format!("{id_prefix}-note-{}", note.id),
            &note.references,
            Some(note.step_index),
            palette,
            cx,
        );

        v_flex()
            .p(px(10.))
            .rounded(px(6.))
            .bg(palette.surface)
            .border_1()
            .border_color(style.border)
            .border_l_2()
            .gap(px(6.))
            .child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(6.))
                            .child(status_pill(style.label, style))
                            .when(!line_label.is_empty(), |el| {
                                el.child(
                                    div()
                                        .text_xs()
                                        .font_family(MONO_FONT)
                                        .text_color(palette.fg_subtle)
                                        .child(line_label),
                                )
                            }),
                    )
                    .when(!note.file_path.is_empty(), |el| {
                        el.child(
                            div()
                                .text_xs()
                                .font_family(MONO_FONT)
                                .text_color(palette.fg_subtle)
                                .child(note.file_path.clone()),
                        )
                    }),
            )
            .child(
                TextView::markdown(
                    SharedString::from(format!("{id_prefix}-note-md-{}", note.id)),
                    note.body_md.clone(),
                )
                .plugin(self.mermaid_plugin.clone())
                .selectable(true),
            )
            .when_some(refs_el, |el, r| el.child(r))
    }

    pub(super) fn render_comment_thread_card(
        &self,
        thread: &TutorialCommentThread,
        opts: CommentCardOptions<'_>,
        palette: GruvboxPalette,
        cx: &Context<Self>,
    ) -> AnyElement {
        let root = &thread.root;
        let st_style = comment_status_style(root.status, palette);
        let author_label = comment_author_label(root.author);
        let is_agent = root.author == pb::CommentAuthor::Agent;
        let loc_label = format_line_location(&root.file_path, root.start_line, root.end_line);
        let next_status = if root.status == pb::CommentStatus::Resolved {
            pb::CommentStatus::Open
        } else {
            pb::CommentStatus::Resolved
        };
        let status_action_label = if root.status == pb::CommentStatus::Resolved {
            "Reopen"
        } else {
            "Resolve"
        };
        let cid = root.id;
        let id_prefix = opts.id_prefix;
        let now = opts.now;
        let jump_comment = root.clone();
        let reply_entry = self.reply_composers.get(&cid);
        let reply_open = reply_entry.is_some_and(|e| e.open_slot.as_deref() == Some(id_prefix));
        let root_refs = self.render_code_ref_chips(
            &format!("{id_prefix}-comment-{cid}"),
            &root.references,
            Some(root.step_index),
            palette,
            cx,
        );

        let mut card = v_flex()
            .p(px(if opts.compact { 10. } else { 12. }))
            .rounded(px(8.))
            .bg(palette.surface)
            .border_1()
            .border_color(palette.border)
            .gap(px(8.))
            .child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .flex_wrap()
                    .gap(px(8.))
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(6.))
                            .flex_wrap()
                            .child(tone_pill(
                                author_label,
                                if is_agent {
                                    palette.ai_bg
                                } else {
                                    palette.surface_2
                                },
                                if is_agent {
                                    palette.ai_border
                                } else {
                                    palette.border
                                },
                                if is_agent { palette.ai } else { palette.fg },
                            ))
                            .child(status_pill(st_style.label, st_style))
                            .when(!loc_label.is_empty(), |el| {
                                el.child(
                                    Button::new(SharedString::from(format!(
                                        "{id_prefix}-comment-jump-{cid}"
                                    )))
                                    .outline()
                                    .xsmall()
                                    .label(loc_label.clone())
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.jump_to_comment_target(&jump_comment, window, cx);
                                    })),
                                )
                            })
                            .when(root.side == pb::CommentSide::Before, |el| {
                                el.child(
                                    tone_pill(
                                        "before",
                                        palette.danger_bg,
                                        palette.danger_border,
                                        palette.danger,
                                    )
                                    .font_family(MONO_FONT),
                                )
                            }),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                div()
                                    .text_xs()
                                    .font_family(MONO_FONT)
                                    .text_color(palette.fg_subtle)
                                    .child(relative_time_label(root.created_at, now)),
                            )
                            .child(
                                Button::new(SharedString::from(format!(
                                    "{id_prefix}-comment-status-{cid}"
                                )))
                                .ghost()
                                .xsmall()
                                .label(status_action_label)
                                .disabled(self.busy)
                                .on_click(cx.listener(
                                    move |this, _, window, cx| {
                                        this.update_comment_status(cid, next_status, window, cx);
                                    },
                                )),
                            ),
                    ),
            )
            .when(
                !opts.hide_code_snippet && !root.code_snippet.trim().is_empty(),
                |el| {
                    el.child(
                        h_flex()
                            .items_start()
                            .justify_between()
                            .gap(px(6.))
                            .p(px(8.))
                            .rounded(px(6.))
                            .bg(palette.surface_2)
                            .border_1()
                            .border_color(palette.border_subtle)
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_xs()
                                    .font_family(MONO_FONT)
                                    .text_color(palette.fg_muted)
                                    .child(root.code_snippet.clone()),
                            )
                            .child(
                                Clipboard::new(SharedString::from(format!(
                                    "{id_prefix}-copy-snippet-{cid}"
                                )))
                                .value(root.code_snippet.clone())
                                .tooltip("Copy snippet"),
                            ),
                    )
                },
            )
            .child(
                TextView::markdown(
                    SharedString::from(format!("{id_prefix}-comment-body-{cid}")),
                    root.body.clone(),
                )
                .plugin(self.mermaid_plugin.clone())
                .selectable(true),
            )
            .when_some(root_refs, |el, r| el.child(r));

        if !thread.replies.is_empty() {
            let mut replies_box = v_flex()
                .pl(px(12.))
                .border_l_2()
                .border_color(palette.border)
                .gap(px(8.));
            for reply in &thread.replies {
                let rep_is_agent = reply.author == pb::CommentAuthor::Agent;
                let rep_refs = self.render_code_ref_chips(
                    &format!("{id_prefix}-reply-{}", reply.id),
                    &reply.references,
                    Some(reply.step_index),
                    palette,
                    cx,
                );
                replies_box = replies_box.child(
                    v_flex()
                        .p(px(8.))
                        .rounded(px(6.))
                        .bg(palette.surface_2)
                        .gap(px(4.))
                        .child(
                            h_flex()
                                .items_center()
                                .justify_between()
                                .child(tone_pill(
                                    comment_author_label(reply.author),
                                    if rep_is_agent {
                                        palette.ai_bg
                                    } else {
                                        palette.surface
                                    },
                                    if rep_is_agent {
                                        palette.ai_border
                                    } else {
                                        palette.border
                                    },
                                    if rep_is_agent { palette.ai } else { palette.fg },
                                ))
                                .child(
                                    div()
                                        .text_xs()
                                        .font_family(MONO_FONT)
                                        .text_color(palette.fg_subtle)
                                        .child(relative_time_label(reply.created_at, now)),
                                ),
                        )
                        .child(
                            TextView::markdown(
                                SharedString::from(format!("{id_prefix}-reply-body-{}", reply.id)),
                                reply.body.clone(),
                            )
                            .plugin(self.mermaid_plugin.clone())
                            .selectable(true),
                        )
                        .when_some(rep_refs, |el, r| el.child(r)),
                );
            }
            card = card.child(replies_box);
        }

        if reply_open && let Some(entry) = reply_entry {
            card =
                card.child(
                    v_flex()
                        .gap(px(6.))
                        .child(Textarea::new(&entry.input).disabled(self.busy))
                        .child(
                            h_flex()
                                .items_center()
                                .justify_end()
                                .gap(px(6.))
                                .child(
                                    Button::new(SharedString::from(format!(
                                        "{id_prefix}-reply-cancel-{cid}"
                                    )))
                                    .ghost()
                                    .xsmall()
                                    .label("Cancel")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.close_reply_composer(cid, cx);
                                    })),
                                )
                                .child(
                                    Button::new(SharedString::from(format!(
                                        "{id_prefix}-reply-submit-{cid}"
                                    )))
                                    .primary()
                                    .xsmall()
                                    .label("Reply")
                                    .disabled(self.busy)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.submit_reply(cid, window, cx);
                                    })),
                                ),
                        ),
                );
        } else {
            let open_slot = id_prefix.to_string();
            card = card.child(
                h_flex().child(
                    Button::new(SharedString::from(format!("{id_prefix}-reply-open-{cid}")))
                        .ghost()
                        .xsmall()
                        .icon(IconName::MessageSquare)
                        .label("Reply")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_reply_composer(cid, open_slot.clone(), window, cx);
                        })),
                ),
            );
        }

        card.into_any_element()
    }

    pub(super) fn render_qa_panel(
        &self,
        step_index: i32,
        is_overview: bool,
        palette: GruvboxPalette,
        cx: &Context<Self>,
    ) -> gpui::Div {
        let now = now_unix_secs();
        let all_for_scope: Vec<&TutorialCommentThread> = self
            .detail
            .as_ref()
            .map(|d| {
                d.comments
                    .iter()
                    .filter(|t| {
                        if is_overview {
                            t.root.step_index == 0 && t.root.side == pb::CommentSide::General
                        } else {
                            t.root.step_index == step_index
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();

        let visible_threads: Vec<&&TutorialCommentThread> = all_for_scope
            .iter()
            .filter(|t| self.qa_status_filter.matches(t.root.status))
            .collect();

        let mut filters = h_flex().items_center().gap(px(4.)).flex_wrap();
        for opt in CommentStatusFilter::ALL {
            let count = all_for_scope
                .iter()
                .filter(|t| opt.matches(t.root.status))
                .count();
            let active = self.qa_status_filter == opt;
            filters = filters.child(
                Button::new(SharedString::from(format!("tut-qa-filter-{}", opt.label())))
                    .xsmall()
                    .label(format!("{} ({count})", opt.label()))
                    .when(active, ButtonVariants::primary)
                    .when(!active, ButtonVariants::ghost)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.qa_status_filter = opt;
                        cx.notify();
                    })),
            );
        }

        let composer_entity = if is_overview {
            &self.overview_composer
        } else {
            &self.step_composer
        };
        let heading = if is_overview {
            "General Questions"
        } else {
            "Step Questions & Replies"
        };

        let mut panel = v_flex()
            .p(px(14.))
            .rounded(px(8.))
            .bg(palette.surface)
            .border_1()
            .border_color(palette.border)
            .gap(px(10.))
            .child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .flex_wrap()
                    .gap(px(8.))
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(6.))
                            .child(lucide_icon(
                                IconName::MessageSquare,
                                px(ICON_MICRO),
                                palette.aqua,
                            ))
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(palette.fg)
                                    .child(heading),
                            ),
                    )
                    .child(filters),
            );

        if visible_threads.is_empty() {
            panel =
                panel.child(div().text_xs().text_color(palette.fg_subtle).child(
                    "No questions in this view yet. Ask below or click a code gutter line.",
                ));
        } else {
            let id_prefix = if is_overview {
                "tut-qa-overview"
            } else {
                "tut-qa-step"
            };
            let hide_code_snippet = !is_overview && !self.is_step_revealed(step_index);
            let mut threads = v_flex().gap(px(8.));
            for thread in visible_threads {
                threads = threads.child(self.render_comment_thread_card(
                    thread,
                    CommentCardOptions {
                        id_prefix,
                        compact: false,
                        hide_code_snippet,
                        now,
                    },
                    palette,
                    cx,
                ));
            }
            panel = panel.child(threads);
        }

        let composer_box = v_flex()
            .pt(px(8.))
            .border_t_1()
            .border_color(palette.border_subtle)
            .gap(px(6.))
            .child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(palette.fg_muted)
                            .child("Ask a question"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(palette.fg_subtle)
                            .child("Cmd/Ctrl+Enter to send"),
                    ),
            )
            .child(Textarea::new(composer_entity).disabled(self.busy))
            .child(
                h_flex().justify_end().child(
                    Button::new(SharedString::from(if is_overview {
                        "tut-qa-submit-overview"
                    } else {
                        "tut-qa-submit-step"
                    }))
                    .primary()
                    .small()
                    .icon(IconName::MessageSquare)
                    .label("Ask")
                    .disabled(self.busy)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.submit_general_question(step_index, is_overview, window, cx);
                    })),
                ),
            );

        panel.child(composer_box)
    }

    pub fn toggle_code_ref(&mut self, key: String, cx: &mut Context<Self>) {
        if !self.expanded_code_refs.remove(&key) {
            self.expanded_code_refs.insert(key);
        }
        cx.notify();
    }
}

pub(super) fn filter_visible_notes<'a>(
    notes: &[&'a TutorialNote],
    build_hidden: bool,
) -> Vec<&'a TutorialNote> {
    notes
        .iter()
        .copied()
        .filter(|n| !build_hidden || n.category == pb::TutorialNoteCategory::SkipRisk)
        .collect()
}

pub(super) fn open_question_counts_for_step(
    comments: &[TutorialCommentThread],
    step_index: i32,
    overview_only: bool,
) -> usize {
    comments
        .iter()
        .filter(|t| {
            let matches_scope = if overview_only {
                t.root.step_index == 0 && t.root.side == pb::CommentSide::General
            } else {
                t.root.step_index == step_index
            };
            matches_scope && t.root.status == pb::CommentStatus::Open
        })
        .count()
}

pub(super) fn note_ids_rendered_in_sections(
    sections: &[&crate::api::TutorialSection],
    notes: &[&TutorialNote],
) -> HashSet<i64> {
    let mut covered = HashSet::new();
    for note in notes {
        let in_section = sections.iter().any(|sec| {
            !sec.file_path.is_empty()
                && sec.file_path == note.file_path
                && lines_overlap(sec.start_line, sec.end_line, note.start_line, note.end_line)
        });
        if in_section {
            covered.insert(note.id);
        }
    }
    covered
}

pub(super) fn lines_overlap(a_start: i32, a_end: i32, b_start: i32, b_end: i32) -> bool {
    if a_start <= 0 || b_start <= 0 {
        return true;
    }
    let a_lo = a_start;
    let a_hi = a_end.max(a_start);
    let b_lo = b_start;
    let b_hi = b_end.max(b_start);
    a_lo <= b_hi && b_lo <= a_hi
}
