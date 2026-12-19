use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, Context, InteractiveElement as _, IntoElement as _, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, div, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::diff::DiffSide;
use gpui_component::input::Textarea;
use gpui_component::text::TextView;
use gpui_component::{Disableable as _, Sizable as _, h_flex, v_flex};

use crate::api::{
    CodeReference, ReviewDetail, ReviewFinding, can_interact_with_fix_queue, is_actionable_finding,
    is_terminal_audit_status, relative_time_label,
};
use crate::pb;
use crate::theme::{GruvboxPalette, MONO_FONT};

use super::badges::{
    finding_category_label, finding_severity_style, finding_stance_style, finding_triage_style,
    now_unix_secs, status_pill, tone_pill,
};
use super::changes::comment_side_to_diff;
use super::detail::ReviewDetailView;

#[derive(Clone, Copy)]
struct FindingCardContext<'a> {
    audit_id: &'a str,
    audit_status: pb::AuditStatus,
    review_archived: bool,
    fix_queue_active: bool,
    now: i64,
    palette: GruvboxPalette,
}

fn finding_author_label(author: pb::FindingMessageAuthor, reviewer: &str) -> String {
    match author {
        pb::FindingMessageAuthor::MainAgent => "main agent".to_string(),
        pb::FindingMessageAuthor::Human => "human".to_string(),
        pb::FindingMessageAuthor::Reviewer => {
            if reviewer.is_empty() {
                "reviewer".to_string()
            } else {
                reviewer.to_string()
            }
        }
        pb::FindingMessageAuthor::Unspecified => "note".to_string(),
    }
}

impl ReviewDetailView {
    pub(super) fn render_findings_tab(
        &self,
        detail: &ReviewDetail,
        palette: GruvboxPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(audit_detail) = self.revision_audit(detail) else {
            return div()
                .id("review-findings-empty-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .p(px(20.))
                .child(
                    v_flex()
                        .p(px(16.))
                        .rounded(px(8.))
                        .bg(palette.surface)
                        .border_1()
                        .border_color(palette.border)
                        .gap(px(6.))
                        .child(
                            div()
                                .text_sm()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(palette.fg)
                                .child("No audit results for this revision yet."),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(palette.fg_muted)
                                .child("Use Run full audit or Re-check delta in the header strip."),
                        ),
                )
                .into_any_element();
        };

        let now = now_unix_secs();
        let audit = &audit_detail.audit;
        let audit_id = audit.id.clone();

        let mut active: Vec<&ReviewFinding> = Vec::new();
        let mut hidden: Vec<&ReviewFinding> = Vec::new();
        let mut confirmed_count = 0usize;
        let mut approved_count = 0usize;
        let mut eligible_count = 0usize;

        for finding in &audit_detail.findings {
            if finding.duplicate_of_id.is_none() && finding.fixed_in_revision == 0 {
                eligible_count += 1;
                if finding.triage_status == pb::FindingTriageStatus::Confirmed {
                    confirmed_count += 1;
                }
                if finding.human_decision == pb::FindingFixDecision::Approved {
                    approved_count += 1;
                }
            }
            if is_actionable_finding(finding) {
                active.push(finding);
            } else {
                hidden.push(finding);
            }
        }

        let fix_queue_active = can_interact_with_fix_queue(
            detail.review.status,
            audit.status,
            eligible_count,
            self.is_agent_online(),
        );
        let card_ctx = FindingCardContext {
            audit_id: &audit_id,
            audit_status: audit.status,
            review_archived: detail.review.status == pb::ReviewStatus::Archived,
            fix_queue_active,
            now,
            palette,
        };

        let mut list = v_flex().gap(px(12.));
        if !audit.triage_summary_md.trim().is_empty() {
            list = list.child(
                v_flex()
                    .p(px(14.))
                    .rounded(px(8.))
                    .bg(palette.surface)
                    .border_1()
                    .border_color(palette.border)
                    .gap(px(6.))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(palette.fg_muted)
                            .child("Triage Summary"),
                    )
                    .child(
                        TextView::markdown(
                            SharedString::from(format!("triage-summary-{}", audit.id)),
                            audit.triage_summary_md.clone(),
                        )
                        .plugin(self.mermaid_plugin.clone())
                        .selectable(true),
                    ),
            );
        }

        if active.is_empty() {
            list = list.child(
                div()
                    .p(px(14.))
                    .rounded(px(8.))
                    .bg(palette.surface)
                    .border_1()
                    .border_color(palette.border)
                    .text_sm()
                    .text_color(palette.fg_muted)
                    .child("No active findings in this audit."),
            );
        } else {
            for finding in &active {
                list = list.child(self.render_finding_card(finding, card_ctx, cx));
            }
        }

        if !hidden.is_empty() {
            let hidden_count = hidden.len();
            let expanded = self.dismissed_expanded;
            let mut hidden_section = v_flex().gap(px(8.)).child(
                h_flex().child(
                    Button::new("findings-toggle-hidden")
                        .outline()
                        .small()
                        .label(format!(
                            "{} Dismissed & duplicate findings ({hidden_count})",
                            if expanded { "Hide" } else { "Show" }
                        ))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.dismissed_expanded = !this.dismissed_expanded;
                            cx.notify();
                        })),
                ),
            );
            if expanded {
                for finding in &hidden {
                    hidden_section =
                        hidden_section.child(self.render_finding_card(finding, card_ctx, cx));
                }
            }
            list = list.child(hidden_section);
        }

        let scroll_area = div()
            .id("review-findings-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p(px(20.))
            .child(list);

        let sticky_bar = if audit.status == pb::AuditStatus::FixesApproved {
            Some(
                h_flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .px(px(20.))
                    .py(px(10.))
                    .bg(palette.surface)
                    .border_t_1()
                    .border_color(palette.ok_border)
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .child(tone_pill(
                                "Fix queue dispatched",
                                palette.ok_bg,
                                palette.ok_border,
                                palette.ok,
                            ))
                            .child(div().text_xs().text_color(palette.fg_muted).child(format!(
                                "{approved_count} finding(s) approved for the main agent to fix."
                            ))),
                    )
                    .into_any_element(),
            )
        } else if fix_queue_active {
            let aid_stage = audit_id.clone();
            let aid_none = audit_id.clone();
            let aid_approve = audit_id.clone();
            Some(
                h_flex()
                    .items_center()
                    .justify_between()
                    .flex_wrap()
                    .gap_3()
                    .px(px(20.))
                    .py(px(10.))
                    .bg(palette.surface)
                    .border_t_1()
                    .border_color(palette.border_strong)
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .child(tone_pill(
                                format!("{approved_count} queued"),
                                palette.ok_bg,
                                palette.ok_border,
                                palette.ok,
                            ))
                            .child(div().text_xs().text_color(palette.fg_muted).child(format!(
                                "{confirmed_count} confirmed / {} actionable",
                                active.len()
                            ))),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .child(
                                Button::new("fix-queue-stage-confirmed")
                                    .outline()
                                    .small()
                                    .label("Stage all confirmed")
                                    .disabled(self.busy || confirmed_count == 0)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.stage_confirmed(aid_stage.clone(), window, cx);
                                    })),
                            )
                            .child(
                                Button::new("fix-queue-none-needed")
                                    .outline()
                                    .small()
                                    .label("No fixes needed")
                                    .disabled(self.busy)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.submit_fix_plan(aid_none.clone(), false, window, cx);
                                    })),
                            )
                            .child(
                                Button::new("fix-queue-approve")
                                    .primary()
                                    .small()
                                    .label(format!("Approve fix queue ({approved_count})"))
                                    .disabled(self.busy || approved_count == 0)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.submit_fix_plan(aid_approve.clone(), true, window, cx);
                                    })),
                            ),
                    )
                    .into_any_element(),
            )
        } else {
            None
        };

        v_flex()
            .flex_1()
            .min_h_0()
            .size_full()
            .child(scroll_area)
            .when_some(sticky_bar, |el, bar| el.child(bar))
            .into_any_element()
    }

    fn render_finding_card(
        &self,
        finding: &ReviewFinding,
        ctx: FindingCardContext<'_>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let FindingCardContext {
            audit_id,
            audit_status,
            review_archived,
            fix_queue_active,
            now,
            palette,
        } = ctx;
        let fid = finding.id;
        let sev = finding_severity_style(finding.severity, palette);
        let triage = finding_triage_style(finding.triage_status, palette);
        let category = finding_category_label(finding.category);
        let can_mutate = !review_archived
            && finding.duplicate_of_id.is_none()
            && finding.fixed_in_revision == 0
            && !is_terminal_audit_status(audit_status);
        let ask_open = self.ask_composers.get(&fid).is_some_and(|e| e.open);

        let mut card = v_flex()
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
                    .flex_wrap()
                    .gap_2()
                    .child(
                        h_flex()
                            .items_center()
                            .flex_wrap()
                            .gap(px(6.))
                            .child(status_pill(sev.label, sev))
                            .child(tone_pill(
                                category,
                                palette.surface_2,
                                palette.border,
                                palette.fg_muted,
                            ))
                            .when(!finding.reviewer.is_empty(), |el| {
                                el.child(tone_pill(
                                    finding.reviewer.clone(),
                                    palette.ai_bg,
                                    palette.ai_border,
                                    palette.ai,
                                ))
                            })
                            .child(status_pill(triage.label, triage))
                            .when_some(finding.duplicate_of_id, |el, dup| {
                                el.child(tone_pill(
                                    format!("duplicate of #{dup}"),
                                    palette.surface_2,
                                    palette.border,
                                    palette.fg_muted,
                                ))
                            })
                            .when(finding.fixed_in_revision > 0, |el| {
                                el.child(tone_pill(
                                    format!("fixed in r{}", finding.fixed_in_revision),
                                    palette.ok_bg,
                                    palette.ok_border,
                                    palette.ok,
                                ))
                            })
                            .when(
                                finding.human_decision == pb::FindingFixDecision::Approved,
                                |el| {
                                    el.child(tone_pill(
                                        "queued for fix",
                                        palette.ok_bg,
                                        palette.ok_border,
                                        palette.ok,
                                    ))
                                },
                            )
                            .when(
                                finding.human_decision == pb::FindingFixDecision::Rejected,
                                |el| {
                                    el.child(tone_pill(
                                        "skipped",
                                        palette.surface_2,
                                        palette.border_strong,
                                        palette.fg_muted,
                                    ))
                                },
                            ),
                    )
                    .when(!finding.file_path.is_empty(), |el| {
                        let jump_path = finding.file_path.clone();
                        let jump_rev = finding.revision;
                        let jump_side = comment_side_to_diff(finding.side);
                        let jump_line = finding.start_line.max(1);
                        let loc_label = if finding.start_line > 0 {
                            format!("{}:{}", finding.file_path, finding.start_line)
                        } else {
                            finding.file_path.clone()
                        };
                        el.child(
                            Button::new(SharedString::from(format!("finding-jump-{fid}")))
                                .link()
                                .xsmall()
                                .label(loc_label)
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
                    }),
            )
            .child(
                div()
                    .text_sm()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(palette.fg)
                    .child(finding.title.clone()),
            );

        if !finding.body_md.trim().is_empty() {
            card = card.child(
                TextView::markdown(
                    SharedString::from(format!("finding-body-{fid}")),
                    finding.body_md.clone(),
                )
                .plugin(self.mermaid_plugin.clone())
                .selectable(true),
            );
        }

        if !finding.trigger_md.trim().is_empty() {
            card = card.child(
                v_flex()
                    .p(px(8.))
                    .rounded(px(6.))
                    .bg(palette.surface_2)
                    .gap(px(4.))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(palette.fg_muted)
                            .child("Trigger"),
                    )
                    .child(
                        TextView::markdown(
                            SharedString::from(format!("finding-trigger-{fid}")),
                            finding.trigger_md.clone(),
                        )
                        .plugin(self.mermaid_plugin.clone())
                        .selectable(true),
                    ),
            );
        }

        if !finding.suggested_fix_md.trim().is_empty() {
            card = card.child(
                v_flex()
                    .p(px(8.))
                    .rounded(px(6.))
                    .bg(palette.surface_2)
                    .gap(px(4.))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(palette.fg_muted)
                            .child("Suggested fix"),
                    )
                    .child(
                        TextView::markdown(
                            SharedString::from(format!("finding-fix-{fid}")),
                            finding.suggested_fix_md.clone(),
                        )
                        .plugin(self.mermaid_plugin.clone())
                        .selectable(true),
                    ),
            );
        }

        if !finding.main_agent_note.trim().is_empty() {
            card = card.child(
                v_flex()
                    .p(px(8.))
                    .rounded(px(6.))
                    .bg(palette.info_bg)
                    .border_1()
                    .border_color(palette.info_border)
                    .gap(px(4.))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(palette.info)
                            .child("Main agent triage note"),
                    )
                    .child(
                        TextView::markdown(
                            SharedString::from(format!("finding-triage-note-{fid}")),
                            finding.main_agent_note.clone(),
                        )
                        .plugin(self.mermaid_plugin.clone())
                        .selectable(true),
                    ),
            );
        }

        let ref_rev = (finding.revision > 0).then_some(finding.revision);
        if !finding.references.is_empty() {
            card = card.child(self.render_code_ref_chips(
                &format!("finding-{fid}"),
                ref_rev,
                &finding.references,
                palette,
                cx,
            ));
        }

        if !finding.messages.is_empty() {
            let mut thread_box = v_flex()
                .pl(px(10.))
                .border_l_2()
                .border_color(palette.border_strong)
                .gap(px(6.));
            for msg in &finding.messages {
                let stance = finding_stance_style(msg.stance, palette);
                let mid = msg.id;
                let mut row = v_flex()
                    .p(px(8.))
                    .rounded(px(6.))
                    .bg(palette.surface_2)
                    .gap(px(4.))
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(palette.fg)
                                    .child(finding_author_label(msg.author, &msg.reviewer)),
                            )
                            .when(msg.stance != pb::FindingStance::Unspecified, |el| {
                                el.child(status_pill(stance.label, stance))
                            })
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(palette.fg_subtle)
                                    .child(relative_time_label(msg.created_at, now)),
                            ),
                    )
                    .child(
                        TextView::markdown(
                            SharedString::from(format!("finding-msg-{fid}-{mid}")),
                            msg.body_md.clone(),
                        )
                        .plugin(self.mermaid_plugin.clone())
                        .selectable(true),
                    );
                if !msg.references.is_empty() {
                    row = row.child(self.render_code_ref_chips(
                        &format!("finding-{fid}-msg-{mid}"),
                        ref_rev,
                        &msg.references,
                        palette,
                        cx,
                    ));
                }
                thread_box = thread_box.child(row);
            }
            card = card.child(thread_box);
        }

        if can_mutate {
            let reviewer_label = if finding.reviewer.is_empty() {
                "reviewer"
            } else {
                finding.reviewer.as_str()
            };
            let aid_app = audit_id.to_string();
            let aid_rej = audit_id.to_string();
            let aid_rst = audit_id.to_string();
            let mut actions_row = h_flex().items_center().flex_wrap().gap_2();

            if fix_queue_active {
                actions_row = actions_row
                    .child(
                        Button::new(SharedString::from(format!("finding-queue-{fid}")))
                            .outline()
                            .xsmall()
                            .label("Queue fix")
                            .disabled(
                                self.busy
                                    || finding.human_decision == pb::FindingFixDecision::Approved,
                            )
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.set_finding_decision(
                                    aid_app.clone(),
                                    fid,
                                    pb::FindingFixDecision::Approved,
                                    window,
                                    cx,
                                );
                            })),
                    )
                    .child(
                        Button::new(SharedString::from(format!("finding-skip-{fid}")))
                            .outline()
                            .xsmall()
                            .label("Skip")
                            .disabled(
                                self.busy
                                    || finding.human_decision == pb::FindingFixDecision::Rejected,
                            )
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.set_finding_decision(
                                    aid_rej.clone(),
                                    fid,
                                    pb::FindingFixDecision::Rejected,
                                    window,
                                    cx,
                                );
                            })),
                    )
                    .when(
                        finding.human_decision != pb::FindingFixDecision::Pending,
                        |el| {
                            el.child(
                                Button::new(SharedString::from(format!("finding-reset-{fid}")))
                                    .ghost()
                                    .xsmall()
                                    .label("Reset")
                                    .disabled(self.busy)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.set_finding_decision(
                                            aid_rst.clone(),
                                            fid,
                                            pb::FindingFixDecision::Pending,
                                            window,
                                            cx,
                                        );
                                    })),
                            )
                        },
                    );
            }

            actions_row = actions_row.child(
                Button::new(SharedString::from(format!("finding-ask-toggle-{fid}")))
                    .outline()
                    .xsmall()
                    .label(if ask_open {
                        "Cancel question".to_string()
                    } else {
                        format!("Ask {reviewer_label}")
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.toggle_ask_composer(fid, window, cx);
                    })),
            );
            card = card.child(actions_row);
        }

        if ask_open && let Some(entry) = self.ask_composers.get(&fid) {
            let aid_send = audit_id.to_string();
            card = card.child(
                v_flex()
                    .p(px(10.))
                    .rounded(px(6.))
                    .bg(palette.surface_2)
                    .border_1()
                    .border_color(palette.border_strong)
                    .gap(px(8.))
                    .when(!can_mutate, |el| {
                        el.child(
                            div()
                                .text_xs()
                                .text_color(palette.fg_muted)
                                .child("Audit is no longer active."),
                        )
                    })
                    .child(Textarea::new(&entry.input).disabled(self.busy || !can_mutate))
                    .child(
                        h_flex()
                            .items_center()
                            .justify_end()
                            .gap_2()
                            .when(!can_mutate, |el| {
                                el.child(
                                    Button::new(SharedString::from(format!(
                                        "finding-ask-close-{fid}"
                                    )))
                                    .ghost()
                                    .xsmall()
                                    .label("Close")
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.close_ask_composer(fid, window, cx);
                                    })),
                                )
                            })
                            .child(
                                Button::new(SharedString::from(format!("finding-ask-send-{fid}")))
                                    .primary()
                                    .xsmall()
                                    .label("Send question")
                                    .disabled(self.busy || !can_mutate)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.submit_ask_finding(aid_send.clone(), fid, window, cx);
                                    })),
                            ),
                    ),
            );
        }

        card.into_any_element()
    }

    pub(super) fn render_code_ref_chips(
        &self,
        id_prefix: &str,
        source_revision: Option<i32>,
        refs: &[CodeReference],
        palette: GruvboxPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut row = h_flex().flex_wrap().gap(px(6.));
        let mut expanded_blocks = v_flex().gap(px(6.));
        let mut has_expanded = false;

        for (idx, r) in refs.iter().enumerate() {
            if r.file_path.is_empty() {
                continue;
            }
            let in_diff = self
                .detail
                .as_ref()
                .is_some_and(|d| code_ref_can_jump(d, source_revision, &r.file_path));
            let line_suffix = if r.start_line > 0 && r.end_line > r.start_line {
                format!("{}:{}-{}", r.file_path, r.start_line, r.end_line)
            } else if r.start_line > 0 {
                format!("{}:{}", r.file_path, r.start_line)
            } else {
                r.file_path.clone()
            };
            let label = if r.symbol.is_empty() {
                line_suffix.clone()
            } else {
                format!("{} ({})", r.symbol, line_suffix)
            };
            let has_snippet = !r.snippet.trim().is_empty();
            let ref_key = format!("{id_prefix}-ref-{idx}");
            let is_expanded = self.expanded_code_refs.contains(&ref_key);

            if in_diff {
                let jump_path = r.file_path.clone();
                let jump_line = r.start_line.max(1);
                row = row.child(
                    Button::new(SharedString::from(ref_key.clone()))
                        .outline()
                        .xsmall()
                        .label(label)
                        .bg(palette.surface_2)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.jump_to_file_line(
                                source_revision,
                                &jump_path,
                                DiffSide::Modified,
                                jump_line,
                                window,
                                cx,
                            );
                        })),
                );
                if has_snippet {
                    let toggle_key = ref_key.clone();
                    row = row.child(
                        Button::new(SharedString::from(format!("{ref_key}-snippet-toggle")))
                            .ghost()
                            .xsmall()
                            .label(if is_expanded {
                                "Hide snippet"
                            } else {
                                "Snippet"
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.toggle_code_ref(toggle_key.clone(), cx);
                            })),
                    );
                }
            } else if has_snippet {
                let toggle_key = ref_key.clone();
                row = row.child(
                    Button::new(SharedString::from(ref_key))
                        .outline()
                        .xsmall()
                        .label(if is_expanded {
                            format!("{label} (hide snippet)")
                        } else {
                            format!("{label} (snippet)")
                        })
                        .bg(palette.surface_2)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.toggle_code_ref(toggle_key.clone(), cx);
                        })),
                );
            } else {
                row = row.child(
                    Button::new(SharedString::from(ref_key))
                        .outline()
                        .xsmall()
                        .label(label)
                        .bg(palette.surface_2)
                        .disabled(true)
                        .tooltip("File is outside the active diff"),
                );
            }

            if has_snippet && is_expanded {
                has_expanded = true;
                expanded_blocks = expanded_blocks.child(
                    v_flex()
                        .p(px(8.))
                        .rounded(px(6.))
                        .bg(palette.surface_2)
                        .border_1()
                        .border_color(palette.border)
                        .gap(px(4.))
                        .child(
                            div()
                                .text_xs()
                                .font_family(MONO_FONT)
                                .text_color(palette.fg_subtle)
                                .child(line_suffix),
                        )
                        .child(
                            div()
                                .text_xs()
                                .font_family(MONO_FONT)
                                .text_color(palette.fg_muted)
                                .child(r.snippet.clone()),
                        ),
                );
            }
        }

        v_flex()
            .gap(px(6.))
            .child(row)
            .when(has_expanded, |el| el.child(expanded_blocks))
            .into_any_element()
    }
}

pub(super) fn code_ref_can_jump(
    detail: &ReviewDetail,
    source_revision: Option<i32>,
    file_path: &str,
) -> bool {
    match source_revision {
        Some(rev) if rev > 0 && rev != detail.revision.revision => true,
        _ => detail.files_meta.iter().any(|f| f.path == file_path),
    }
}
