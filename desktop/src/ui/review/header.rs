use std::cell::Cell;
use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, AppContext as _, Context, InteractiveElement as _, IntoElement as _,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    px,
};
use gpui_component::WindowExt as _;
use gpui_component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_component::dialog::{AlertDialog, DialogClose, DialogFooter};
use gpui_component::input::{Textarea, TextareaState};
use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_component::tab::{Tab, TabBar};
use gpui_component::text::TextView;
use gpui_component::tooltip::Tooltip;
use gpui_component::{ActiveTheme as _, Disableable as _, Sizable as _, h_flex, v_flex};
use gpui_kit_assets::IconName;

use crate::api::{
    GrpcClient, ReviewAuditDetail, ReviewAuditRunPrompt, ReviewDetail, is_actionable_finding,
    is_terminal_audit_status,
};
use crate::pb;
use crate::state::AppRoute;
use crate::theme::{GruvboxPalette, MONO_FONT};
use crate::ui::push_toast;

use super::badges::{
    approve_disabled_reason, audit_run_status_style, audit_status_style, open_comment_count,
    review_status_style, status_pill, tone_pill,
};
use super::detail::{ReviewDetailEvent, ReviewDetailView, ReviewTab, WatchStreamState};

fn displayed_revision(detail: &ReviewDetail) -> i32 {
    if detail.revision.revision > 0 {
        detail.revision.revision
    } else {
        detail.review.current_revision
    }
}

pub(super) fn valid_http_url(raw: &str) -> Option<String> {
    let parsed = url::Url::parse(raw.trim()).ok()?;
    if matches!(parsed.scheme(), "http" | "https") && parsed.has_host() {
        Some(parsed.into())
    } else {
        None
    }
}

pub(super) fn revision_workflow_url(
    detail: &ReviewDetail,
    revision_audit: Option<&ReviewAuditDetail>,
) -> Option<String> {
    revision_audit.and_then(|audit| {
        valid_http_url(&audit.workflow_url).or_else(|| valid_http_url(&detail.audit_workflow_url))
    })
}

impl ReviewDetailView {
    pub(super) fn render_header_area(
        &self,
        detail: &ReviewDetail,
        palette: GruvboxPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let rev_style = review_status_style(detail.review.status, palette);
        let open_comments = open_comment_count(&detail.comments);
        let approve_reason = approve_disabled_reason(detail);
        let is_approved_or_archived = matches!(
            detail.review.status,
            pb::ReviewStatus::Approved | pb::ReviewStatus::Archived
        );
        let is_archived = detail.review.status == pb::ReviewStatus::Archived;
        let current_rev = displayed_revision(detail);
        let entity = cx.entity();

        let revision_picker = (detail.revisions.len() > 1).then(|| {
            let active_rev = current_rev;
            let revisions = detail.revisions.clone();
            let entity = entity.clone();
            Button::new("review-revision-select")
                .outline()
                .xsmall()
                .label(format!("r{active_rev}"))
                .dropdown_menu(move |mut menu, _, _| {
                    for rev in revisions.iter().rev() {
                        let rev_num = rev.revision;
                        let short: String = rev.head_sha.chars().take(7).collect();
                        let label = if short.is_empty() {
                            format!("r{rev_num}")
                        } else {
                            format!("r{rev_num} ({short})")
                        };
                        let entity = entity.clone();
                        menu = menu.item(
                            PopupMenuItem::new(label)
                                .checked(rev_num == active_rev)
                                .on_click(move |_, window, cx| {
                                    entity.update(cx, |this, cx| {
                                        this.select_revision(rev_num, window, cx);
                                    });
                                }),
                        );
                    }
                    menu
                })
        });

        let compare_candidates: Vec<_> = detail
            .revisions
            .iter()
            .filter(|r| r.revision > 0 && r.revision < current_rev)
            .cloned()
            .collect();
        let compare_picker =
            (detail.revisions.len() > 1 && !compare_candidates.is_empty()).then(|| {
                let cmp_rev = self.compare_revision;
                let entity = entity.clone();
                let label = if cmp_rev > 0 {
                    format!("vs r{cmp_rev}")
                } else {
                    "Base diff".to_string()
                };
                Button::new("review-compare-select")
                    .outline()
                    .xsmall()
                    .label(label)
                    .dropdown_menu(move |mut menu, _, _| {
                        let entity_base = entity.clone();
                        menu = menu.item(
                            PopupMenuItem::new("Base diff")
                                .checked(cmp_rev == 0)
                                .on_click(move |_, window, cx| {
                                    entity_base.update(cx, |this, cx| {
                                        this.select_compare_revision(0, window, cx);
                                    });
                                }),
                        );
                        for rev in compare_candidates.iter().rev() {
                            let rnum = rev.revision;
                            let entity_cmp = entity.clone();
                            menu = menu.item(
                                PopupMenuItem::new(format!("vs r{rnum}"))
                                    .checked(cmp_rev == rnum)
                                    .on_click(move |_, window, cx| {
                                        entity_cmp.update(cx, |this, cx| {
                                            this.select_compare_revision(rnum, window, cx);
                                        });
                                    }),
                            );
                        }
                        menu
                    })
            });

        let top_bar = h_flex()
            .items_center()
            .justify_between()
            .flex_wrap()
            .gap(px(10.))
            .child(
                h_flex()
                    .items_center()
                    .flex_wrap()
                    .gap(px(8.))
                    .child(
                        Button::new("review-back-inbox")
                            .ghost()
                            .xsmall()
                            .icon(IconName::ChevronLeft)
                            .label("Reviews")
                            .on_click(cx.listener(|_, _, _, cx| {
                                cx.emit(ReviewDetailEvent::Navigate(AppRoute::Reviews));
                            })),
                    )
                    .child(
                        div()
                            .text_base()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(palette.fg)
                            .child(detail.review.title.clone()),
                    )
                    .child(status_pill(rev_style.label, rev_style))
                    .when(detail.revision.status == pb::RevisionStatus::Draft, |el| {
                        el.child(tone_pill(
                            "draft",
                            palette.warn_bg,
                            palette.warn_border,
                            palette.warn,
                        ))
                    })
                    .child(tone_pill(
                        detail.review.project.clone(),
                        palette.surface_2,
                        palette.border,
                        palette.fg_muted,
                    ))
                    .child(
                        div()
                            .text_xs()
                            .font_family(MONO_FONT)
                            .text_color(palette.fg_muted)
                            .child(format!(
                                "{} <- {}",
                                detail.review.branch, detail.review.base_ref
                            )),
                    )
                    .when(open_comments > 0, |el| {
                        el.child(tone_pill(
                            format!("{open_comments} open"),
                            palette.warn_bg,
                            palette.warn_border,
                            palette.warn,
                        ))
                    }),
            )
            .child(
                h_flex()
                    .items_center()
                    .flex_wrap()
                    .gap(px(6.))
                    .when_some(revision_picker, |el, btn| el.child(btn))
                    .when_some(compare_picker, |el, btn| el.child(btn))
                    .child(
                        Button::new("review-sync-branch")
                            .outline()
                            .xsmall()
                            .icon(IconName::RefreshCw)
                            .label("Sync branch")
                            .disabled(self.busy || is_archived)
                            .when(is_archived, |b| {
                                b.tooltip("Reopen this archived review to sync the branch.")
                            })
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.sync_branch(window, cx);
                            })),
                    )
                    .child(
                        Button::new("review-learn-pr")
                            .outline()
                            .xsmall()
                            .icon(IconName::BookOpen)
                            .label("Learn PR")
                            .disabled(self.busy)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_learn_pr_modal(window, cx);
                            })),
                    )
                    .when(is_approved_or_archived, |el| {
                        el.child(
                            Button::new("review-reopen")
                                .outline()
                                .xsmall()
                                .icon(IconName::RotateCcw)
                                .label("Reopen")
                                .disabled(self.busy)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.update_status(pb::ReviewStatus::Open, window, cx);
                                })),
                        )
                    })
                    .when(!is_approved_or_archived, |el| {
                        el.child(
                            Button::new("review-approve")
                                .success()
                                .xsmall()
                                .icon(IconName::Check)
                                .label("Approve")
                                .disabled(self.busy || approve_reason.is_some())
                                .when_some(approve_reason, |btn, reason| btn.tooltip(reason))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.update_status(pb::ReviewStatus::Approved, window, cx);
                                })),
                        )
                    })
                    .when(!is_archived, |el| {
                        el.child(
                            Button::new("review-archive")
                                .outline()
                                .xsmall()
                                .icon(IconName::Archive)
                                .label("Archive")
                                .disabled(self.busy)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.update_status(pb::ReviewStatus::Archived, window, cx);
                                })),
                        )
                    })
                    .child(
                        Button::new("review-delete")
                            .danger()
                            .xsmall()
                            .icon(IconName::Trash)
                            .label("Delete")
                            .disabled(self.busy)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_delete_dialog(window, cx);
                            })),
                    ),
            );

        let audit_strip = self.render_audit_strip(detail, palette, cx);

        let actionable_count = self.revision_audit(detail).map_or(0, |a| {
            a.findings
                .iter()
                .filter(|f| is_actionable_finding(f))
                .count()
        });

        let tab_bar = TabBar::new("review-detail-tabs")
            .segmented()
            .selected_index(self.active_tab.index())
            .child(Tab::new().label(format!(
                "Changes ({})",
                self.active_files_meta(detail).len()
            )))
            .child(Tab::new().label(format!("Findings ({actionable_count})")))
            .child(Tab::new().label("Overview"))
            .child(Tab::new().label(format!("Discussion ({})", detail.comments.len())))
            .on_click(cx.listener(|this, &idx, window, cx| {
                this.set_tab(ReviewTab::from_index(idx), window, cx);
            }));

        v_flex()
            .w_full()
            .bg(palette.surface)
            .border_b_1()
            .border_color(palette.border)
            .px(px(16.))
            .py(px(10.))
            .gap(px(8.))
            .when_some(self.pending_revision_notice.as_ref(), |el, notice| {
                let target_rev = notice.revision;
                let from_rev = current_rev;
                el.child(
                    h_flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .px(px(10.))
                        .py(px(6.))
                        .rounded(px(6.))
                        .bg(palette.info_bg)
                        .border_1()
                        .border_color(palette.info_border)
                        .child(
                            div()
                                .text_xs()
                                .text_color(palette.info)
                                .child(notice.message.clone()),
                        )
                        .child(
                            h_flex()
                                .items_center()
                                .gap_2()
                                .when(from_rev > 0 && target_rev > from_rev, |row| {
                                    row.child(
                                        Button::new("notice-compare-new-rev")
                                            .outline()
                                            .xsmall()
                                            .label(format!("Compare r{from_rev} -> r{target_rev}"))
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.compare_revisions(
                                                    target_rev, from_rev, window, cx,
                                                );
                                            })),
                                    )
                                })
                                .child(
                                    Button::new("notice-open-new-rev")
                                        .primary()
                                        .xsmall()
                                        .label(format!("Open r{target_rev}"))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.select_revision(target_rev, window, cx);
                                        })),
                                )
                                .child(
                                    Button::new("notice-dismiss")
                                        .ghost()
                                        .xsmall()
                                        .icon(IconName::X)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.pending_revision_notice = None;
                                            cx.notify();
                                        })),
                                ),
                        ),
                )
            })
            .child(top_bar)
            .child(audit_strip)
            .child(h_flex().items_center().justify_between().child(tab_bar))
            .into_any_element()
    }

    fn render_audit_strip(
        &self,
        detail: &ReviewDetail,
        palette: GruvboxPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let agent_online = self.is_agent_online();
        let agent_replying =
            self.agent_status == pb::AgentPresenceStatus::Replying || self.replying_comment_id > 0;

        let presence_badge = if agent_replying {
            tone_pill(
                "Agent replying",
                palette.ai_bg,
                palette.ai_border,
                palette.ai,
            )
        } else if agent_online {
            tone_pill("Agent online", palette.ok_bg, palette.ok_border, palette.ok)
        } else {
            tone_pill(
                "Agent offline",
                palette.warn_bg,
                palette.warn_border,
                palette.warn,
            )
        };

        let is_draft = detail.revision.status == pb::RevisionStatus::Draft;
        let is_archived = detail.review.status == pb::ReviewStatus::Archived;
        let current_rev = displayed_revision(detail);
        let revision_audit = self.revision_audit(detail);
        let workflow_url = revision_workflow_url(detail, revision_audit);
        let can_start_audit = revision_audit.is_none_or(|a| {
            is_terminal_audit_status(a.audit.status)
                || a.audit.status == pb::AuditStatus::AwaitingHuman
        });

        let mut left = h_flex().items_center().flex_wrap().gap(px(6.));
        left = match &self.watch_stream_state {
            WatchStreamState::Reconnecting(err) => {
                let err_tip = err.clone();
                left.child(
                    tone_pill(
                        "Reconnecting...",
                        palette.warn_bg,
                        palette.warn_border,
                        palette.warn,
                    )
                    .id("watch-stream-reconnecting")
                    .when(!err_tip.trim().is_empty(), |el| {
                        el.tooltip(move |window, cx| {
                            Tooltip::new(err_tip.clone()).build(window, cx)
                        })
                    }),
                )
            }
            WatchStreamState::Failed(err) => {
                let err_tip = err.clone();
                left.child(
                    tone_pill(
                        "Live updates offline",
                        palette.danger_bg,
                        palette.danger_border,
                        palette.danger,
                    )
                    .id("watch-stream-failed")
                    .when(!err_tip.trim().is_empty(), |el| {
                        el.tooltip(move |window, cx| {
                            Tooltip::new(err_tip.clone()).build(window, cx)
                        })
                    }),
                )
                .when(self.connected, |el| {
                    el.child(
                        Button::new("watch-stream-reconnect")
                            .outline()
                            .xsmall()
                            .label("Reconnect")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.reconnect_watch_stream(window, cx);
                            })),
                    )
                })
            }
            WatchStreamState::Connecting | WatchStreamState::Connected => {
                left.child(presence_badge).when(self.watchers > 0, |el| {
                    el.child(
                        div()
                            .text_xs()
                            .text_color(palette.fg_subtle)
                            .child(format!("{} watching", self.watchers)),
                    )
                })
            }
        };

        if let Some(audit_detail) = revision_audit {
            let audit = &audit_detail.audit;
            let st = audit_status_style(audit.status, palette);
            left = left.child(status_pill(
                format!("Audit (r{}): {}", audit.revision, st.label),
                st,
            ));

            let can_retry = matches!(
                audit.status,
                pb::AuditStatus::AwaitingTriage
                    | pb::AuditStatus::AwaitingHuman
                    | pb::AuditStatus::Failed
            );

            for run in &audit_detail.runs {
                let run_st = audit_run_status_style(run.status, palette);
                let mut pill =
                    status_pill(format!("{}: {}", run.reviewer, run_st.label), run_st).id(
                        SharedString::from(format!("audit-run-pill-{}", run.reviewer)),
                    );
                let tip = if !run.error_message.trim().is_empty() {
                    Some(run.error_message.clone())
                } else if !run.stage_message.trim().is_empty() {
                    Some(run.stage_message.clone())
                } else {
                    None
                };
                if let Some(tip) = tip {
                    let tip_for_tooltip = tip.clone();
                    pill = pill
                        .child(
                            div()
                                .text_xs()
                                .text_color(palette.fg_subtle)
                                .truncate()
                                .max_w(px(180.))
                                .child(format!("· {tip}")),
                        )
                        .tooltip(move |window, cx| {
                            Tooltip::new(tip_for_tooltip.clone()).build(window, cx)
                        });
                }
                left = left.child(pill);

                if can_retry && run.status == pb::AuditRunStatus::Failed {
                    let aid = audit.id.clone();
                    let reviewer = run.reviewer.clone();
                    left = left.child(
                        Button::new(SharedString::from(format!("retry-run-{}", run.reviewer)))
                            .outline()
                            .xsmall()
                            .label(format!("Retry {}", run.reviewer))
                            .disabled(self.busy || is_archived)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.retry_audit_run(aid.clone(), reviewer.clone(), window, cx);
                            })),
                    );
                }
            }

            if !audit.error_message.trim().is_empty() {
                left = left.child(
                    div()
                        .text_xs()
                        .text_color(palette.danger)
                        .child(audit.error_message.clone()),
                );
            }
        } else {
            left = left.child(
                div()
                    .text_xs()
                    .text_color(palette.fg_muted)
                    .child(format!("No multi-agent audit run for r{current_rev}.")),
            );
        }

        let mut right = h_flex().items_center().flex_wrap().gap(px(6.));
        if let Some(url) = workflow_url {
            right = right.child(
                Button::new("audit-temporal-ui")
                    .outline()
                    .xsmall()
                    .icon(IconName::ExternalLink)
                    .label("Temporal UI")
                    .on_click(move |_, _, cx| {
                        cx.open_url(&url);
                    }),
            );
        }
        if let Some(audit_detail) = revision_audit {
            let aid = audit_detail.audit.id.clone();
            right = right.child(
                Button::new("audit-prompts")
                    .outline()
                    .xsmall()
                    .label("Prompts")
                    .disabled(self.busy)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_prompts_modal(aid.clone(), window, cx);
                    })),
            );
            if !is_terminal_audit_status(audit_detail.audit.status) {
                let aid = audit_detail.audit.id.clone();
                right = right.child(
                    Button::new("audit-cancel")
                        .danger()
                        .xsmall()
                        .icon(IconName::Square)
                        .label("Cancel audit")
                        .disabled(self.busy || is_archived)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.cancel_audit(aid.clone(), window, cx);
                        })),
                );
            }
        }

        let other_active = self.active_other_revision_audit();
        if can_start_audit {
            right = right.child(
                Button::new("audit-run-full")
                    .outline()
                    .xsmall()
                    .icon(IconName::Play)
                    .label("Run full audit")
                    .disabled(self.busy || is_draft || is_archived)
                    .when(is_archived, |b| {
                        b.tooltip("Reopen this archived review to start an audit.")
                    })
                    .when_some(other_active.filter(|_| !is_archived), |b, other| {
                        b.tooltip(format!(
                            "Starting this audit cancels the active r{} audit.",
                            other.revision
                        ))
                    })
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.start_audit(pb::AuditMode::Full, window, cx);
                    })),
            );
            if current_rev > 1 {
                right = right.child(
                    Button::new("audit-run-delta")
                        .outline()
                        .xsmall()
                        .icon(IconName::Play)
                        .label("Re-check delta")
                        .disabled(self.busy || is_draft || is_archived)
                        .when(is_archived, |b| {
                            b.tooltip("Reopen this archived review to start an audit.")
                        })
                        .when_some(other_active.filter(|_| !is_archived), |b, other| {
                            b.tooltip(format!(
                                "Starting this audit cancels the active r{} audit.",
                                other.revision
                            ))
                        })
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.start_audit(pb::AuditMode::Delta, window, cx);
                        })),
                );
            }
        }

        h_flex()
            .items_center()
            .justify_between()
            .flex_wrap()
            .gap_2()
            .px(px(10.))
            .py(px(6.))
            .rounded(px(6.))
            .bg(palette.surface_2)
            .border_1()
            .border_color(palette.border)
            .child(left)
            .child(right)
            .into_any_element()
    }

    pub fn open_delete_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let weak = cx.entity().downgrade();
        let title = self
            .detail
            .as_ref()
            .map(|d| d.review.title.clone())
            .unwrap_or_else(|| self.review_id.clone());
        window.open_alert_dialog(cx, move |alert: AlertDialog, _, _| {
            let weak = weak.clone();
            alert
                .confirm()
                .title("Delete code review?")
                .description(format!(
                    "Delete '{title}' and all revisions, comments, and audit records? This action cannot be undone."
                ))
                .ok_text("Delete")
                .ok_variant(ButtonVariant::Danger)
                .cancel_text("Cancel")
                .on_ok(move |_, window, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.delete_review_confirmed(window, cx);
                    });
                    true
                })
        });
    }

    pub fn open_learn_pr_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let weak = cx.entity().downgrade();
        let initial_draft = self.learn_pr_draft.clone();
        let focus_input = cx.new(|cx| {
            let mut state = TextareaState::new(window, cx)
                .placeholder("Optional focus prompt (e.g., trace auth middleware or locking)...")
                .auto_grow(3, 6);
            if !initial_draft.is_empty() {
                state.set_value(initial_draft, window, cx);
            }
            state
        });
        let did_focus = Rc::new(Cell::new(false));
        window.open_dialog(cx, move |dialog, window, cx| {
            if !did_focus.get() {
                did_focus.set(true);
                focus_input.update(cx, |s, cx| s.focus(window, cx));
            }
            let input_for_submit = focus_input.clone();
            let weak_for_submit = weak.clone();
            dialog
                .title("Generate Learn the PR Tutorial")
                .width(px(520.))
                .child(
                    v_flex()
                        .gap(px(10.))
                        .child(div().text_xs().child(
                            "Provide an optional focus prompt to guide the walkthrough generation.",
                        ))
                        .child(Textarea::new(&focus_input)),
                )
                .footer(
                    DialogFooter::new()
                        .child(DialogClose::new().trigger(|b| b.label("Cancel")))
                        .child(
                            Button::new("learn-pr-generate")
                                .primary()
                                .label("Generate")
                                .on_click(move |_, window, cx| {
                                    let focus_prompt =
                                        input_for_submit.read(cx).value().to_string();
                                    window.close_dialog(cx);
                                    let _ = weak_for_submit.update(cx, |this, cx| {
                                        this.submit_learn_pr(focus_prompt, window, cx);
                                    });
                                }),
                        ),
                )
        });
    }

    pub fn submit_learn_pr(
        &mut self,
        focus_prompt: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        self.learn_pr_draft = focus_prompt.clone();
        let review_id = self.review_id.clone();
        let call = cx
            .global::<GrpcClient>()
            .request_tutorial_from_review(review_id, focus_prompt);
        self.run_action(
            call,
            "Learn PR failed",
            window,
            cx,
            |this, created, window, cx| {
                this.learn_pr_draft.clear();
                push_toast(
                    window,
                    gpui_component::notification::NotificationType::Success,
                    format!("Created tutorial {}", created.title),
                    cx,
                );
                cx.emit(ReviewDetailEvent::Navigate(AppRoute::TutorialDetail {
                    id: created.id,
                }));
            },
        );
    }

    pub fn open_prompts_modal(
        &mut self,
        audit_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        let call = cx
            .global::<GrpcClient>()
            .get_review_audit_prompts(self.review_id.clone(), audit_id);
        self.run_action(
            call,
            "Failed to load audit prompts",
            window,
            cx,
            |this, prompts, window, cx| {
                this.show_prompts_dialog(prompts, window, cx);
            },
        );
    }

    fn show_prompts_dialog(
        &self,
        prompts: Vec<ReviewAuditRunPrompt>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mermaid_plugin = self.mermaid_plugin.clone();
        window.open_dialog(cx, move |dialog, _, cx| {
            let palette = GruvboxPalette::for_mode(cx.theme().mode);
            let mut body = v_flex().gap(px(12.));
            if prompts.is_empty() {
                body = body.child(
                    div()
                        .text_sm()
                        .text_color(palette.fg_muted)
                        .child("No stored prompts recorded for this audit."),
                );
            } else {
                for (idx, run) in prompts.iter().enumerate() {
                    let mut card = v_flex()
                        .p(px(12.))
                        .rounded(px(8.))
                        .bg(palette.surface_2)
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
                                        .child(format!("Reviewer: {}", run.reviewer)),
                                )
                                .child(status_pill(
                                    audit_run_status_style(run.status, palette).label,
                                    audit_run_status_style(run.status, palette),
                                )),
                        )
                        .child(
                            TextView::markdown(
                                SharedString::from(format!("audit-prompt-md-{idx}")),
                                run.prompt_md.clone(),
                            )
                            .plugin(mermaid_plugin.clone())
                            .selectable(true),
                        );

                    if !run.injected_context.is_empty() {
                        let mut ctx_box = v_flex().gap(px(6.)).child(
                            div()
                                .text_xs()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(palette.fg_muted)
                                .child("Injected context"),
                        );
                        for (ctx_idx, item) in run.injected_context.iter().enumerate() {
                            ctx_box = ctx_box.child(
                                v_flex()
                                    .p(px(8.))
                                    .rounded(px(6.))
                                    .bg(palette.bg)
                                    .border_1()
                                    .border_color(palette.border)
                                    .gap(px(4.))
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                            .text_color(palette.info)
                                            .child(format!("[{}] {}", item.kind, item.name)),
                                    )
                                    .when(!item.description.trim().is_empty(), |el| {
                                        el.child(
                                            div()
                                                .text_xs()
                                                .text_color(palette.fg_muted)
                                                .child(item.description.clone()),
                                        )
                                    })
                                    .when(!item.content_md.trim().is_empty(), |el| {
                                        el.child(
                                            TextView::markdown(
                                                SharedString::from(format!(
                                                    "audit-prompt-ctx-{idx}-{ctx_idx}"
                                                )),
                                                item.content_md.clone(),
                                            )
                                            .plugin(mermaid_plugin.clone())
                                            .selectable(true),
                                        )
                                    }),
                            );
                        }
                        card = card.child(ctx_box);
                    }
                    body = body.child(card);
                }
            }

            dialog
                .title("Reviewer Audit Prompts")
                .width(px(760.))
                .child(
                    div()
                        .id("audit-prompts-dialog-scroll")
                        .max_h(px(540.))
                        .overflow_y_scroll()
                        .child(body),
                )
                .footer(DialogFooter::new().child(DialogClose::new().trigger(|b| b.label("Close"))))
        });
    }
}
