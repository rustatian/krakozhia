use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, Context, InteractiveElement as _, IntoElement as _, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, div, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::Textarea;
use gpui_component::text::TextView;
use gpui_component::{Sizable as _, h_flex, v_flex};
use gpui_kit_assets::IconName;

use crate::api::{ReviewComment, ReviewCommentThread, ReviewDetail, relative_time_label};
use crate::pb;
use crate::theme::{MONO_FONT, ThemePalette};
use crate::ui::kit::{
    ActionButtonSpec, ActionSize, ActionVariant, Metrics, action_button, empty_state,
    neutral_badge, section_header, surface_card, tone_badge,
};

use super::badges::{comment_status_style, now_unix_secs};
use super::changes::comment_side_to_diff;
use super::detail::ReviewDetailView;

pub(super) fn comment_author_label(author: pb::CommentAuthor) -> &'static str {
    match author {
        pb::CommentAuthor::Human => "human",
        pb::CommentAuthor::Agent => "agent",
        pb::CommentAuthor::Unspecified => "user",
    }
}

fn render_comment_author_badge(author: pb::CommentAuthor, palette: ThemePalette) -> gpui::Div {
    let tone = if author == pb::CommentAuthor::Agent {
        palette.ai_tone()
    } else {
        palette.info_tone()
    };
    tone_badge(comment_author_label(author), tone)
}

impl ReviewDetailView {
    pub(super) fn render_discussion_tab(
        &self,
        detail: &ReviewDetail,
        palette: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let now = now_unix_secs();
        let view = cx.entity();
        let mut content = v_flex().w_full().min_w_0().gap(px(14.)).child(
            surface_card(palette).child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .p(px(14.))
                    .gap(px(8.))
                    .child(section_header("Add a general comment", None, palette))
                    .child(Textarea::new(&self.general_composer).disabled(self.busy))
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
                                    .text_size(px(Metrics::TYPE_META))
                                    .text_color(palette.fg_subtle)
                                    .child("Cmd/Ctrl+Enter to post"),
                            )
                            .child(action_button(
                                ActionButtonSpec {
                                    id: "discussion-post-general".into(),
                                    label: Some("Post comment".into()),
                                    icon: Some(IconName::Send),
                                    variant: ActionVariant::Primary,
                                    size: ActionSize::Standard,
                                    disabled: self.busy,
                                    tooltip: None,
                                    palette,
                                },
                                move |window, cx| {
                                    view.update(cx, |this, cx| {
                                        this.submit_general_comment(window, cx);
                                    });
                                },
                            )),
                    ),
            ),
        );

        if detail.comments.is_empty() {
            content = content.child(surface_card(palette).child(empty_state(
                IconName::MessageSquare,
                "No comments yet",
                "Post a general comment above or click a diff line to start a thread.",
                None,
                palette,
            )));
        } else {
            for thread in &detail.comments {
                content =
                    content.child(self.render_comment_thread_card(thread, false, now, palette, cx));
            }
        }

        div()
            .id("review-discussion-scroll")
            .flex_1()
            .min_w_0()
            .min_h_0()
            .overflow_y_scroll()
            .p(px(Metrics::PAGE_EDGE))
            .child(content)
            .into_any_element()
    }

    pub(super) fn render_comment_thread_card(
        &self,
        thread: &ReviewCommentThread,
        compact_inline: bool,
        now: i64,
        palette: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let root = &thread.root;
        let root_id = root.id;
        let view = cx.entity();
        let status_style = comment_status_style(root.status, palette);
        let next_status = if root.status == pb::CommentStatus::Resolved {
            pb::CommentStatus::Open
        } else {
            pb::CommentStatus::Resolved
        };
        let resolve_label = if root.status == pb::CommentStatus::Resolved {
            "Reopen"
        } else {
            "Resolve"
        };
        let reply_open = self.reply_composers.get(&root_id).is_some_and(|e| e.open);
        let id_scope = if compact_inline { "inline" } else { "disc" };

        let mut card = v_flex()
            .w_full()
            .min_w_0()
            .p(px(if compact_inline { 10. } else { 14. }))
            .gap(px(8.))
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .justify_between()
                    .flex_wrap()
                    .gap(px(8.))
                    .child(
                        h_flex()
                            .min_w_0()
                            .items_center()
                            .flex_wrap()
                            .gap(px(6.))
                            .child(render_comment_author_badge(root.author, palette))
                            .child(tone_badge(status_style.label, status_style.into()))
                            .when(root.revision > 0, |el| {
                                el.child(neutral_badge(format!("r{}", root.revision), palette))
                            })
                            .when(!compact_inline && !root.file_path.is_empty(), |el| {
                                let jump_rev = root.revision;
                                let jump_path = root.file_path.clone();
                                let jump_side = comment_side_to_diff(root.side);
                                let jump_line = root.start_line.max(1);
                                let loc = if root.start_line > 0 {
                                    format!("{}:{}", root.file_path, root.start_line)
                                } else {
                                    root.file_path.clone()
                                };
                                el.child(
                                    Button::new(SharedString::from(format!(
                                        "{id_scope}-comment-jump-{root_id}"
                                    )))
                                    .link()
                                    .xsmall()
                                    .label(loc)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.jump_to_file_line(
                                            Some(jump_rev),
                                            &jump_path,
                                            jump_side,
                                            jump_line,
                                            window,
                                            cx,
                                        );
                                    })),
                                )
                            })
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .whitespace_nowrap()
                                    .text_size(px(Metrics::TYPE_META))
                                    .text_color(palette.fg_subtle)
                                    .child(relative_time_label(root.created_at, now)),
                            ),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .items_center()
                            .gap(px(6.))
                            .child(action_button(
                                ActionButtonSpec {
                                    id: SharedString::from(format!(
                                        "{id_scope}-comment-resolve-{root_id}"
                                    )),
                                    label: Some(resolve_label.into()),
                                    icon: None,
                                    variant: ActionVariant::Secondary,
                                    size: ActionSize::Row,
                                    disabled: self.busy,
                                    tooltip: None,
                                    palette,
                                },
                                {
                                    let view = view.clone();
                                    move |window, cx| {
                                        view.update(cx, |this, cx| {
                                            this.toggle_comment_status(
                                                root_id,
                                                next_status,
                                                window,
                                                cx,
                                            );
                                        });
                                    }
                                },
                            ))
                            .child(action_button(
                                ActionButtonSpec {
                                    id: SharedString::from(format!(
                                        "{id_scope}-comment-reply-toggle-{root_id}"
                                    )),
                                    label: Some(
                                        if reply_open { "Cancel reply" } else { "Reply" }.into(),
                                    ),
                                    icon: None,
                                    variant: ActionVariant::Ghost,
                                    size: ActionSize::Row,
                                    disabled: false,
                                    tooltip: None,
                                    palette,
                                },
                                {
                                    let view = view.clone();
                                    move |window, cx| {
                                        view.update(cx, |this, cx| {
                                            this.toggle_reply_composer(root_id, window, cx);
                                        });
                                    }
                                },
                            )),
                    ),
            );

        if !compact_inline && !root.code_snippet.trim().is_empty() {
            card = card.child(
                div()
                    .id(SharedString::from(format!(
                        "{id_scope}-comment-snippet-{root_id}"
                    )))
                    .w_full()
                    .min_w_0()
                    .overflow_x_scroll()
                    .p(px(8.))
                    .rounded(px(Metrics::RADIUS_MD))
                    .bg(palette.surface_2)
                    .border_1()
                    .border_color(palette.border_subtle)
                    .font_family(MONO_FONT)
                    .text_size(px(Metrics::TYPE_DESC))
                    .text_color(palette.fg_muted)
                    .child(root.code_snippet.clone()),
            );
        }

        card = card.child(self.render_comment_body(
            &format!("{id_scope}-root-{root_id}"),
            (root.revision > 0).then_some(root.revision),
            root,
            palette,
            cx,
        ));

        if !thread.replies.is_empty() {
            let mut replies_box = v_flex()
                .w_full()
                .min_w_0()
                .pl(px(10.))
                .border_l_2()
                .border_color(palette.border_strong)
                .gap(px(6.));
            for reply in &thread.replies {
                let rid = reply.id;
                let reply_rev = if reply.revision > 0 {
                    Some(reply.revision)
                } else if root.revision > 0 {
                    Some(root.revision)
                } else {
                    None
                };
                replies_box = replies_box.child(
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .p(px(8.))
                        .rounded(px(Metrics::RADIUS_MD))
                        .bg(palette.surface_2)
                        .gap(px(4.))
                        .child(
                            h_flex()
                                .w_full()
                                .min_w_0()
                                .flex_wrap()
                                .items_center()
                                .gap(px(6.))
                                .child(render_comment_author_badge(reply.author, palette))
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .whitespace_nowrap()
                                        .text_size(px(Metrics::TYPE_META))
                                        .text_color(palette.fg_subtle)
                                        .child(relative_time_label(reply.created_at, now)),
                                ),
                        )
                        .child(self.render_comment_body(
                            &format!("{id_scope}-reply-{rid}"),
                            reply_rev,
                            reply,
                            palette,
                            cx,
                        )),
                );
            }
            card = card.child(replies_box);
        }

        if reply_open && let Some(entry) = self.reply_composers.get(&root_id) {
            card =
                card.child(
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .p(px(8.))
                        .rounded(px(Metrics::RADIUS_MD))
                        .bg(palette.bg)
                        .border_1()
                        .border_color(palette.border_strong)
                        .gap(px(6.))
                        .child(Textarea::new(&entry.input).disabled(self.busy))
                        .child(h_flex().items_center().justify_end().gap(px(6.)).child(
                            action_button(
                                ActionButtonSpec {
                                    id: SharedString::from(format!(
                                        "{id_scope}-reply-send-{root_id}"
                                    )),
                                    label: Some("Send reply".into()),
                                    icon: Some(IconName::Send),
                                    variant: ActionVariant::Secondary,
                                    size: ActionSize::Row,
                                    disabled: self.busy,
                                    tooltip: None,
                                    palette,
                                },
                                move |window, cx| {
                                    view.update(cx, |this, cx| {
                                        this.submit_reply_comment(root_id, window, cx);
                                    });
                                },
                            ),
                        )),
                );
        }

        surface_card(palette).child(card).into_any_element()
    }

    fn render_comment_body(
        &self,
        id_prefix: &str,
        source_revision: Option<i32>,
        comment: &ReviewComment,
        palette: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut box_el = v_flex().gap(px(6.)).child(
            TextView::markdown(
                SharedString::from(id_prefix.to_string()),
                comment.body.clone(),
            )
            .plugin(self.mermaid_plugin.clone())
            .selectable(true),
        );
        if !comment.references.is_empty() {
            box_el = box_el.child(self.render_code_ref_chips(
                id_prefix,
                source_revision,
                &comment.references,
                palette,
                cx,
            ));
        }
        box_el.into_any_element()
    }
}
