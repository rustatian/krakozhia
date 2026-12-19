use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, Context, InteractiveElement as _, IntoElement as _, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window, div, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::text::TextView;
use gpui_component::{Sizable as _, h_flex, v_flex};
use gpui_kit_assets::IconName;

use crate::api::{
    CodeReference, ReviewDetail, ReviewFinding, can_interact_with_fix_queue, is_actionable_finding,
    is_terminal_audit_status, relative_time_label,
};
use crate::pb;
use crate::theme::{MONO_FONT, ThemePalette};
use crate::ui::code_diff::DiffSide;
use crate::ui::kit::{
    ActionButtonSpec, ActionSize, ActionVariant, Metrics, action_button, disclosure_button,
    empty_state, neutral_badge, recessed_textarea, section_header, surface_card, tone_badge,
};

use super::badges::{
    finding_category_label, finding_severity_style, finding_stance_style, finding_triage_style,
    now_unix_secs,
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
    palette: ThemePalette,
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
        palette: ThemePalette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(audit_detail) = self.revision_audit(detail) else {
            return div()
                .id("review-findings-empty-scroll")
                .flex_1()
                .min_w_0()
                .min_h_0()
                .overflow_x_hidden()
                .overflow_y_scroll()
                .restrict_scroll_to_axis()
                .p(px(Metrics::PAGE_EDGE))
                .child(surface_card(palette).child(empty_state(
                    IconName::ShieldAlert,
                    "No audit results yet",
                    "Use Run full audit or Re-check delta in the header strip.",
                    None,
                    palette,
                )))
                .into_any_element();
        };

        let now = now_unix_secs();
        let view = cx.entity();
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

        let mut list = v_flex().w_full().min_w_0().gap(px(12.));
        if !audit.triage_summary_md.trim().is_empty() {
            list = list.child(
                surface_card(palette).child(
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .p(px(14.))
                        .gap(px(8.))
                        .child(section_header("Triage Summary", None, palette))
                        .child(
                            TextView::markdown(
                                SharedString::from(format!("triage-summary-{}", audit.id)),
                                audit.triage_summary_md.clone(),
                            )
                            .plugin(self.mermaid_plugin.clone())
                            .selectable(true),
                        ),
                ),
            );
        }

        if active.is_empty() {
            list = list.child(surface_card(palette).child(empty_state(
                IconName::Check,
                "No active findings",
                "No active findings were reported in this audit.",
                None,
                palette,
            )));
        } else {
            for finding in &active {
                list = list.child(self.render_finding_card(finding, card_ctx, window, cx));
            }
        }

        if !hidden.is_empty() {
            let hidden_count = hidden.len();
            let expanded = self.dismissed_expanded;
            let view = view.clone();
            let mut hidden_section =
                v_flex()
                    .w_full()
                    .min_w_0()
                    .gap(px(8.))
                    .child(disclosure_button(
                        "findings-toggle-hidden",
                        expanded,
                        format!("Dismissed & duplicate findings ({hidden_count})"),
                        palette,
                        move |_, cx| {
                            view.update(cx, |this, cx| {
                                this.dismissed_expanded = !this.dismissed_expanded;
                                cx.notify();
                            });
                        },
                    ));
            if expanded {
                for finding in &hidden {
                    hidden_section = hidden_section
                        .child(self.render_finding_card(finding, card_ctx, window, cx));
                }
            }
            list = list.child(hidden_section);
        }

        let scroll_area = div()
            .id("review-findings-scroll")
            .flex_1()
            .min_w_0()
            .min_h_0()
            .overflow_x_hidden()
            .overflow_y_scroll()
            .restrict_scroll_to_axis()
            .p(px(Metrics::PAGE_EDGE))
            .child(list);

        let ok_tone = palette.ok_tone();
        let sticky_bar = if audit.status == pb::AuditStatus::FixesApproved {
            Some(
                h_flex()
                    .flex_shrink_0()
                    .w_full()
                    .min_w_0()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(12.))
                    .px(px(Metrics::PAGE_EDGE))
                    .py(px(10.))
                    .bg(palette.surface)
                    .border_t_1()
                    .border_color(palette.ok_border)
                    .child(
                        h_flex()
                            .min_w_0()
                            .flex_wrap()
                            .items_center()
                            .gap(px(8.))
                            .child(tone_badge("Fix queue dispatched", ok_tone))
                            .child(
                                div()
                                    .text_size(px(Metrics::TYPE_DESC))
                                    .text_color(palette.fg_muted)
                                    .child(format!(
                                        "{approved_count} finding(s) approved for the main agent to fix."
                                    )),
                            ),
                    )
                    .into_any_element(),
            )
        } else if fix_queue_active {
            let aid_stage = audit_id.clone();
            let aid_none = audit_id.clone();
            let aid_approve = audit_id.clone();
            let view_stage = view.clone();
            let view_none = view.clone();
            let view_approve = view;
            Some(
                h_flex()
                    .flex_shrink_0()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .justify_between()
                    .flex_wrap()
                    .gap(px(12.))
                    .px(px(Metrics::PAGE_EDGE))
                    .py(px(10.))
                    .bg(palette.surface)
                    .border_t_1()
                    .border_color(palette.border_strong)
                    .child(
                        h_flex()
                            .min_w_0()
                            .flex_wrap()
                            .items_center()
                            .gap(px(8.))
                            .child(tone_badge(format!("{approved_count} queued"), ok_tone))
                            .child(
                                div()
                                    .text_size(px(Metrics::TYPE_DESC))
                                    .text_color(palette.fg_muted)
                                    .child(format!(
                                        "{confirmed_count} confirmed / {} actionable",
                                        active.len()
                                    )),
                            ),
                    )
                    .child(
                        h_flex()
                            .min_w_0()
                            .flex_wrap()
                            .items_center()
                            .gap(px(8.))
                            .child(action_button(
                                ActionButtonSpec {
                                    id: "fix-queue-stage-confirmed".into(),
                                    label: Some("Stage all confirmed".into()),
                                    icon: None,
                                    variant: ActionVariant::Secondary,
                                    size: ActionSize::Standard,
                                    disabled: self.busy || confirmed_count == 0,
                                    tooltip: None,
                                    palette,
                                },
                                move |window, cx| {
                                    view_stage.update(cx, |this, cx| {
                                        this.stage_confirmed(aid_stage.clone(), window, cx);
                                    });
                                },
                            ))
                            .child(action_button(
                                ActionButtonSpec {
                                    id: "fix-queue-none-needed".into(),
                                    label: Some("No fixes needed".into()),
                                    icon: None,
                                    variant: ActionVariant::Secondary,
                                    size: ActionSize::Standard,
                                    disabled: self.busy,
                                    tooltip: None,
                                    palette,
                                },
                                move |window, cx| {
                                    view_none.update(cx, |this, cx| {
                                        this.submit_fix_plan(aid_none.clone(), false, window, cx);
                                    });
                                },
                            ))
                            .child(action_button(
                                ActionButtonSpec {
                                    id: "fix-queue-approve".into(),
                                    label: Some(
                                        format!("Approve fix queue ({approved_count})").into(),
                                    ),
                                    icon: Some(IconName::Check),
                                    variant: ActionVariant::Primary,
                                    size: ActionSize::Standard,
                                    disabled: self.busy || approved_count == 0,
                                    tooltip: None,
                                    palette,
                                },
                                move |window, cx| {
                                    view_approve.update(cx, |this, cx| {
                                        this.submit_fix_plan(aid_approve.clone(), true, window, cx);
                                    });
                                },
                            )),
                    )
                    .into_any_element(),
            )
        } else {
            None
        };

        v_flex()
            .flex_1()
            .min_w_0()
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
        window: &Window,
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
        let view = cx.entity();
        let sev = finding_severity_style(finding.severity, palette);
        let triage = finding_triage_style(finding.triage_status, palette);
        let category = finding_category_label(finding.category);
        let can_mutate = !review_archived
            && finding.duplicate_of_id.is_none()
            && finding.fixed_in_revision == 0
            && !is_terminal_audit_status(audit_status);
        let ask_open = self.ask_composers.get(&fid).is_some_and(|e| e.open);
        let ok_tone = palette.ok_tone();
        let ai_tone = palette.ai_tone();

        let mut card = v_flex()
            .w_full()
            .min_w_0()
            .p(px(14.))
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
                            .child(tone_badge(sev.label, sev.into()))
                            .child(neutral_badge(category, palette))
                            .when(!finding.reviewer.is_empty(), |el| {
                                el.child(tone_badge(finding.reviewer.clone(), ai_tone))
                            })
                            .child(tone_badge(triage.label, triage.into()))
                            .when_some(finding.duplicate_of_id, |el, dup| {
                                el.child(neutral_badge(format!("duplicate of #{dup}"), palette))
                            })
                            .when(finding.fixed_in_revision > 0, |el| {
                                el.child(tone_badge(
                                    format!("fixed in r{}", finding.fixed_in_revision),
                                    ok_tone,
                                ))
                            })
                            .when(
                                finding.human_decision == pb::FindingFixDecision::Approved,
                                |el| el.child(tone_badge("queued for fix", ok_tone)),
                            )
                            .when(
                                finding.human_decision == pb::FindingFixDecision::Rejected,
                                |el| el.child(neutral_badge("skipped", palette)),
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
                                .small()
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
                    .text_size(px(Metrics::TYPE_BODY))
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
                    .w_full()
                    .min_w_0()
                    .p(px(10.))
                    .rounded(px(Metrics::RADIUS_MD))
                    .bg(palette.surface_2)
                    .gap(px(4.))
                    .child(
                        div()
                            .text_size(px(Metrics::TYPE_DESC))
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
                    .w_full()
                    .min_w_0()
                    .p(px(10.))
                    .rounded(px(Metrics::RADIUS_MD))
                    .bg(palette.surface_2)
                    .gap(px(4.))
                    .child(
                        div()
                            .text_size(px(Metrics::TYPE_DESC))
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
                    .w_full()
                    .min_w_0()
                    .p(px(10.))
                    .rounded(px(Metrics::RADIUS_MD))
                    .bg(palette.info_bg)
                    .border_1()
                    .border_color(palette.info_border)
                    .gap(px(4.))
                    .child(
                        div()
                            .text_size(px(Metrics::TYPE_DESC))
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
                .w_full()
                .min_w_0()
                .pl(px(10.))
                .border_l_2()
                .border_color(palette.border_strong)
                .gap(px(6.));
            for msg in &finding.messages {
                let stance = finding_stance_style(msg.stance, palette);
                let mid = msg.id;
                let mut row = v_flex()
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
                            .child(
                                div()
                                    .text_size(px(Metrics::TYPE_DESC))
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(palette.fg)
                                    .child(finding_author_label(msg.author, &msg.reviewer)),
                            )
                            .when(msg.stance != pb::FindingStance::Unspecified, |el| {
                                el.child(tone_badge(stance.label, stance.into()))
                            })
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .whitespace_nowrap()
                                    .text_size(px(Metrics::TYPE_META))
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
            let mut actions_row = h_flex()
                .w_full()
                .min_w_0()
                .items_center()
                .flex_wrap()
                .gap(px(6.));

            if fix_queue_active {
                let aid_app = audit_id.to_string();
                let aid_rej = audit_id.to_string();
                let view_app = view.clone();
                let view_rej = view.clone();
                actions_row = actions_row
                    .child(action_button(
                        ActionButtonSpec {
                            id: SharedString::from(format!("finding-queue-{fid}")),
                            label: Some("Queue fix".into()),
                            icon: None,
                            variant: ActionVariant::Secondary,
                            size: ActionSize::Row,
                            disabled: self.busy
                                || finding.human_decision == pb::FindingFixDecision::Approved,
                            tooltip: None,
                            palette,
                        },
                        move |window, cx| {
                            view_app.update(cx, |this, cx| {
                                this.set_finding_decision(
                                    aid_app.clone(),
                                    fid,
                                    pb::FindingFixDecision::Approved,
                                    window,
                                    cx,
                                );
                            });
                        },
                    ))
                    .child(action_button(
                        ActionButtonSpec {
                            id: SharedString::from(format!("finding-skip-{fid}")),
                            label: Some("Skip".into()),
                            icon: None,
                            variant: ActionVariant::Secondary,
                            size: ActionSize::Row,
                            disabled: self.busy
                                || finding.human_decision == pb::FindingFixDecision::Rejected,
                            tooltip: None,
                            palette,
                        },
                        move |window, cx| {
                            view_rej.update(cx, |this, cx| {
                                this.set_finding_decision(
                                    aid_rej.clone(),
                                    fid,
                                    pb::FindingFixDecision::Rejected,
                                    window,
                                    cx,
                                );
                            });
                        },
                    ))
                    .when(
                        finding.human_decision != pb::FindingFixDecision::Pending,
                        |el| {
                            let aid_rst = audit_id.to_string();
                            let view_rst = view.clone();
                            el.child(action_button(
                                ActionButtonSpec {
                                    id: SharedString::from(format!("finding-reset-{fid}")),
                                    label: Some("Reset".into()),
                                    icon: None,
                                    variant: ActionVariant::Ghost,
                                    size: ActionSize::Row,
                                    disabled: self.busy,
                                    tooltip: None,
                                    palette,
                                },
                                move |window, cx| {
                                    view_rst.update(cx, |this, cx| {
                                        this.set_finding_decision(
                                            aid_rst.clone(),
                                            fid,
                                            pb::FindingFixDecision::Pending,
                                            window,
                                            cx,
                                        );
                                    });
                                },
                            ))
                        },
                    );
            }

            let view_ask = view.clone();
            actions_row = actions_row.child(action_button(
                ActionButtonSpec {
                    id: SharedString::from(format!("finding-ask-toggle-{fid}")),
                    label: Some(
                        if ask_open {
                            "Cancel question".to_string()
                        } else {
                            format!("Ask {reviewer_label}")
                        }
                        .into(),
                    ),
                    icon: None,
                    variant: ActionVariant::Secondary,
                    size: ActionSize::Row,
                    disabled: false,
                    tooltip: None,
                    palette,
                },
                move |window, cx| {
                    view_ask.update(cx, |this, cx| {
                        this.toggle_ask_composer(fid, window, cx);
                    });
                },
            ));
            card = card.child(actions_row);
        }

        if ask_open && let Some(entry) = self.ask_composers.get(&fid) {
            let aid_send = audit_id.to_string();
            let view_send = view.clone();
            card = card.child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .pt(px(8.))
                    .border_t_1()
                    .border_color(palette.border_subtle)
                    .gap(px(8.))
                    .when(!can_mutate, |el| {
                        el.child(
                            div()
                                .text_size(px(Metrics::TYPE_DESC))
                                .text_color(palette.fg_muted)
                                .child("Audit is no longer active."),
                        )
                    })
                    .child(recessed_textarea(
                        &entry.input,
                        self.busy || !can_mutate,
                        palette,
                        window,
                        cx,
                    ))
                    .child(
                        h_flex()
                            .items_center()
                            .justify_end()
                            .gap(px(6.))
                            .when(!can_mutate, |el| {
                                let view_close = view.clone();
                                el.child(action_button(
                                    ActionButtonSpec {
                                        id: SharedString::from(format!("finding-ask-close-{fid}")),
                                        label: Some("Close".into()),
                                        icon: None,
                                        variant: ActionVariant::Ghost,
                                        size: ActionSize::Row,
                                        disabled: false,
                                        tooltip: None,
                                        palette,
                                    },
                                    move |window, cx| {
                                        view_close.update(cx, |this, cx| {
                                            this.close_ask_composer(fid, window, cx);
                                        });
                                    },
                                ))
                            })
                            .child(action_button(
                                ActionButtonSpec {
                                    id: SharedString::from(format!("finding-ask-send-{fid}")),
                                    label: Some("Send question".into()),
                                    icon: Some(IconName::Send),
                                    variant: ActionVariant::Secondary,
                                    size: ActionSize::Row,
                                    disabled: self.busy || !can_mutate,
                                    tooltip: None,
                                    palette,
                                },
                                move |window, cx| {
                                    view_send.update(cx, |this, cx| {
                                        this.submit_ask_finding(aid_send.clone(), fid, window, cx);
                                    });
                                },
                            )),
                    ),
            );
        }

        surface_card(palette).child(card).into_any_element()
    }

    pub(super) fn render_code_ref_chips(
        &self,
        id_prefix: &str,
        source_revision: Option<i32>,
        refs: &[CodeReference],
        palette: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let view = cx.entity();
        let mut row = h_flex().w_full().min_w_0().flex_wrap().gap(px(6.));
        let mut expanded_blocks = v_flex().w_full().min_w_0().gap(px(6.));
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
                let view_jump = view.clone();
                row = row.child(action_button(
                    ActionButtonSpec {
                        id: SharedString::from(ref_key.clone()),
                        label: Some(label.into()),
                        icon: None,
                        variant: ActionVariant::Secondary,
                        size: ActionSize::Row,
                        disabled: false,
                        tooltip: None,
                        palette,
                    },
                    move |window, cx| {
                        view_jump.update(cx, |this, cx| {
                            this.jump_to_file_line(
                                source_revision,
                                &jump_path,
                                DiffSide::Modified,
                                jump_line,
                                window,
                                cx,
                            );
                        });
                    },
                ));
                if has_snippet {
                    let toggle_key = ref_key.clone();
                    let view_snip = view.clone();
                    row = row.child(action_button(
                        ActionButtonSpec {
                            id: SharedString::from(format!("{ref_key}-snippet-toggle")),
                            label: Some(
                                if is_expanded {
                                    "Hide snippet"
                                } else {
                                    "Snippet"
                                }
                                .into(),
                            ),
                            icon: None,
                            variant: ActionVariant::Ghost,
                            size: ActionSize::Row,
                            disabled: false,
                            tooltip: None,
                            palette,
                        },
                        move |_, cx| {
                            view_snip.update(cx, |this, cx| {
                                this.toggle_code_ref(toggle_key.clone(), cx);
                            });
                        },
                    ));
                }
            } else if has_snippet {
                let toggle_key = ref_key.clone();
                let view_snip = view.clone();
                row = row.child(action_button(
                    ActionButtonSpec {
                        id: SharedString::from(ref_key.clone()),
                        label: Some(
                            if is_expanded {
                                format!("{label} (hide snippet)")
                            } else {
                                format!("{label} (snippet)")
                            }
                            .into(),
                        ),
                        icon: None,
                        variant: ActionVariant::Secondary,
                        size: ActionSize::Row,
                        disabled: false,
                        tooltip: None,
                        palette,
                    },
                    move |_, cx| {
                        view_snip.update(cx, |this, cx| {
                            this.toggle_code_ref(toggle_key.clone(), cx);
                        });
                    },
                ));
            } else {
                row = row.child(action_button(
                    ActionButtonSpec {
                        id: SharedString::from(ref_key.clone()),
                        label: Some(label.into()),
                        icon: None,
                        variant: ActionVariant::Secondary,
                        size: ActionSize::Row,
                        disabled: true,
                        tooltip: Some("File is outside the active diff".into()),
                        palette,
                    },
                    |_, _| {},
                ));
            }

            if has_snippet && is_expanded {
                has_expanded = true;
                expanded_blocks = expanded_blocks.child(
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .p(px(8.))
                        .rounded(px(Metrics::RADIUS_MD))
                        .bg(palette.bg)
                        .border_1()
                        .border_color(palette.border_subtle)
                        .gap(px(4.))
                        .child(
                            div()
                                .text_size(px(Metrics::TYPE_META))
                                .font_family(MONO_FONT)
                                .text_color(palette.fg_subtle)
                                .child(line_suffix),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("{ref_key}-snippet-scroll")))
                                .w_full()
                                .min_w_0()
                                .overflow_x_scroll()
                                .text_size(px(Metrics::TYPE_DESC))
                                .font_family(MONO_FONT)
                                .text_color(palette.fg_muted)
                                .child(r.snippet.clone()),
                        ),
                );
            }
        }

        v_flex()
            .w_full()
            .min_w_0()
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
