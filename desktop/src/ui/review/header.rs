use std::cell::Cell;
use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    Anchor, AnyElement, AppContext as _, Context, InteractiveElement as _, IntoElement as _,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    px,
};
use gpui_component::WindowExt as _;
use gpui_component::button::ButtonVariant;
use gpui_component::dialog::{AlertDialog, DialogClose, DialogFooter};
use gpui_component::input::{Textarea, TextareaState};
use gpui_component::tooltip::Tooltip;
use gpui_component::{ActiveTheme as _, h_flex, v_flex};
use gpui_kit_assets::IconName;

use crate::api::{
    GrpcClient, ReviewAuditDetail, ReviewAuditRun, ReviewAuditRunPrompt, ReviewDetail,
    can_interact_with_fix_queue, is_actionable_finding, is_terminal_audit_status,
};
use crate::pb;
use crate::state::AppRoute;
use crate::theme::{MONO_FONT, ThemePalette};
use crate::ui::kit::{
    ActionButtonSpec, ActionSize, ActionVariant, DropdownButtonSpec, Metrics, SegmentOption,
    SelectMenuOption, SelectMenuSpec, action_button, empty_state, markdown_view, neutral_badge,
    segmented_control, select_menu, surface_card, tone_badge,
};
use crate::ui::push_toast;

use super::badges::{
    approve_disabled_reason, audit_run_status_style, audit_status_style, open_comment_count,
    review_status_style,
};
use super::detail::{ReviewDetailEvent, ReviewDetailView, ReviewTab, WatchStreamState};

fn displayed_revision(detail: &ReviewDetail) -> i32 {
    if detail.revision.revision > 0 {
        detail.revision.revision
    } else {
        detail.review.current_revision
    }
}

pub fn valid_http_url(raw: &str) -> Option<String> {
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

fn header_strip_runs(runs: &[ReviewAuditRun]) -> Vec<&ReviewAuditRun> {
    let active_or_failed: Vec<&ReviewAuditRun> = runs
        .iter()
        .filter(|run| {
            matches!(
                run.status,
                pb::AuditRunStatus::Running | pb::AuditRunStatus::Failed
            )
        })
        .collect();
    if !active_or_failed.is_empty() {
        return active_or_failed;
    }
    runs.iter()
        .find(|run| run.status == pb::AuditRunStatus::Queued)
        .into_iter()
        .collect()
}

fn review_tab_has_primary_cta(
    active_tab: ReviewTab,
    inline_composer_visible: bool,
    fix_queue_primary_active: bool,
) -> bool {
    match active_tab {
        ReviewTab::Changes => inline_composer_visible,
        ReviewTab::Findings => fix_queue_primary_active,
        ReviewTab::Graph => false,
        ReviewTab::Overview => false,
        ReviewTab::Discussion => false,
    }
}

impl ReviewDetailView {
    fn tab_has_primary_cta(&self, detail: &ReviewDetail, cx: &Context<Self>) -> bool {
        let inline_composer_visible = self.inline_composer.as_ref().is_some_and(|composer| {
            let filtered = self.filtered_files(detail, cx);
            if self.focused_mode {
                let active_path = self
                    .selected_file_path
                    .as_deref()
                    .and_then(|sel| filtered.iter().find(|f| f.path == sel))
                    .or_else(|| filtered.first())
                    .map(|f| f.path.as_str());
                active_path == Some(composer.file_path.as_str())
            } else {
                filtered
                    .iter()
                    .take(super::detail::MAX_STREAM_MODE_FILES)
                    .any(|f| f.path == composer.file_path)
            }
        });
        let fix_queue_primary_active = self.revision_audit(detail).is_some_and(|audit_detail| {
            let eligible_count = audit_detail
                .findings
                .iter()
                .filter(|f| f.duplicate_of_id.is_none() && f.fixed_in_revision == 0)
                .count();
            audit_detail.audit.status != pb::AuditStatus::FixesApproved
                && can_interact_with_fix_queue(
                    detail.review.status,
                    audit_detail.audit.status,
                    eligible_count,
                    self.is_agent_online(),
                )
        });
        review_tab_has_primary_cta(
            self.active_tab,
            inline_composer_visible,
            fix_queue_primary_active,
        )
    }

    pub(super) fn render_header_area(
        &self,
        detail: &ReviewDetail,
        palette: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let rev_style = review_status_style(detail.review.status, palette);
        let open_comments = open_comment_count(&detail.comments);
        let approve_reason = approve_disabled_reason(detail);
        let approve_is_primary = approve_reason.is_none() && !self.tab_has_primary_cta(detail, cx);
        let is_approved_or_archived = matches!(
            detail.review.status,
            pb::ReviewStatus::Approved | pb::ReviewStatus::Archived
        );
        let is_archived = detail.review.status == pb::ReviewStatus::Archived;
        let current_rev = displayed_revision(detail);
        let view = cx.entity();
        let warn_tone = palette.warn_tone();

        let revision_picker = (detail.revisions.len() > 1).then(|| {
            let active_rev = current_rev;
            let rev_numbers: Vec<i32> = detail.revisions.iter().rev().map(|r| r.revision).collect();
            let options: Vec<SelectMenuOption> = detail
                .revisions
                .iter()
                .rev()
                .map(|rev| {
                    let short: String = rev.head_sha.chars().take(7).collect();
                    let opt = SelectMenuOption::new(
                        format!("r{}", rev.revision),
                        rev.revision == active_rev,
                    );
                    if short.is_empty() {
                        opt
                    } else {
                        opt.with_mono_detail(short)
                    }
                })
                .collect();
            let entity = view.clone();
            select_menu(
                SelectMenuSpec::new(
                    DropdownButtonSpec {
                        id: "review-revision-select".into(),
                        label: format!("r{active_rev}").into(),
                        icon: None,
                        size: ActionSize::Standard,
                        disabled: false,
                        tooltip: Some("Switch review revision".into()),
                        palette,
                    },
                    options,
                )
                .anchor(Anchor::TopRight)
                .min_width(180.0),
                move |idx, window, cx| {
                    if let Some(&rev_num) = rev_numbers.get(idx) {
                        entity.update(cx, |this, cx| {
                            this.select_revision(rev_num, window, cx);
                        });
                    }
                },
            )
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
                let entity = view.clone();
                let label = if cmp_rev > 0 {
                    format!("vs r{cmp_rev}")
                } else {
                    "Base diff".to_string()
                };
                let mut target_revs = Vec::with_capacity(compare_candidates.len() + 1);
                let mut options = Vec::with_capacity(compare_candidates.len() + 1);
                target_revs.push(0);
                options.push(SelectMenuOption::new("Base diff", cmp_rev == 0));
                for rev in compare_candidates.iter().rev() {
                    let short: String = rev.head_sha.chars().take(7).collect();
                    let opt = SelectMenuOption::new(
                        format!("vs r{}", rev.revision),
                        cmp_rev == rev.revision,
                    );
                    options.push(if short.is_empty() {
                        opt
                    } else {
                        opt.with_mono_detail(short)
                    });
                    target_revs.push(rev.revision);
                }
                select_menu(
                    SelectMenuSpec::new(
                        DropdownButtonSpec {
                            id: "review-compare-select".into(),
                            label: label.into(),
                            icon: None,
                            size: ActionSize::Standard,
                            disabled: false,
                            tooltip: Some("Compare against another revision".into()),
                            palette,
                        },
                        options,
                    )
                    .anchor(Anchor::TopRight)
                    .min_width(180.0),
                    move |idx, window, cx| {
                        if let Some(&rnum) = target_revs.get(idx) {
                            entity.update(cx, |this, cx| {
                                this.select_compare_revision(rnum, window, cx);
                            });
                        }
                    },
                )
            });

        let top_bar = h_flex()
            .w_full()
            .min_w_0()
            .items_center()
            .justify_between()
            .flex_wrap()
            .gap(px(10.))
            .child(
                h_flex()
                    .flex_1()
                    .min_w(px(220.))
                    .items_center()
                    .flex_wrap()
                    .gap(px(8.))
                    .child(action_button(
                        ActionButtonSpec {
                            id: "review-back-inbox".into(),
                            label: Some("Reviews".into()),
                            icon: Some(IconName::ChevronLeft),
                            variant: ActionVariant::Secondary,
                            size: ActionSize::Row,
                            disabled: false,
                            tooltip: None,
                            palette,
                        },
                        {
                            let view = view.clone();
                            move |_, cx| {
                                view.update(cx, |_, cx| {
                                    cx.emit(ReviewDetailEvent::Navigate(AppRoute::Reviews));
                                });
                            }
                        },
                    ))
                    .child(
                        div()
                            .min_w_0()
                            .text_size(px(Metrics::TYPE_BODY))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(palette.fg)
                            .truncate()
                            .child(detail.review.title.clone()),
                    )
                    .child(tone_badge(rev_style.label, rev_style.into()))
                    .when(
                        detail.revision.status == pb::RevisionStatus::Draft
                            && detail.review.status != pb::ReviewStatus::Draft,
                        |el| el.child(tone_badge("draft", warn_tone)),
                    )
                    .child(neutral_badge(detail.review.project.clone(), palette))
                    .child(
                        div()
                            .min_w_0()
                            .text_size(px(Metrics::TYPE_UI))
                            .font_family(MONO_FONT)
                            .text_color(palette.fg_muted)
                            .truncate()
                            .child(format!(
                                "{} <- {}",
                                detail.review.branch, detail.review.base_ref
                            )),
                    )
                    .when(open_comments > 0, |el| {
                        el.child(tone_badge(format!("{open_comments} open"), warn_tone))
                    }),
            )
            .child(
                h_flex()
                    .min_w_0()
                    .max_w_full()
                    .items_center()
                    .flex_wrap()
                    .gap(px(6.))
                    .when_some(revision_picker, |el, btn| el.child(btn))
                    .when_some(compare_picker, |el, btn| el.child(btn))
                    .child(action_button(
                        ActionButtonSpec {
                            id: "review-sync-branch".into(),
                            label: Some("Sync branch".into()),
                            icon: Some(IconName::RefreshCw),
                            variant: ActionVariant::Secondary,
                            size: ActionSize::Standard,
                            disabled: self.busy || is_archived,
                            tooltip: is_archived.then_some(
                                "Reopen this archived review to sync the branch.".into(),
                            ),
                            palette,
                        },
                        {
                            let view = view.clone();
                            move |window, cx| {
                                view.update(cx, |this, cx| this.sync_branch(window, cx));
                            }
                        },
                    ))
                    .child(action_button(
                        ActionButtonSpec {
                            id: "review-learn-pr".into(),
                            label: Some("Learn PR".into()),
                            icon: Some(IconName::BookOpen),
                            variant: ActionVariant::Secondary,
                            size: ActionSize::Standard,
                            disabled: self.busy,
                            tooltip: None,
                            palette,
                        },
                        {
                            let view = view.clone();
                            move |window, cx| {
                                view.update(cx, |this, cx| this.open_learn_pr_modal(window, cx));
                            }
                        },
                    ))
                    .when(is_approved_or_archived, |el| {
                        let view = view.clone();
                        el.child(action_button(
                            ActionButtonSpec {
                                id: "review-reopen".into(),
                                label: Some("Reopen".into()),
                                icon: Some(IconName::RotateCcw),
                                variant: ActionVariant::Secondary,
                                size: ActionSize::Standard,
                                disabled: self.busy,
                                tooltip: None,
                                palette,
                            },
                            move |window, cx| {
                                view.update(cx, |this, cx| {
                                    this.update_status(pb::ReviewStatus::Open, window, cx);
                                });
                            },
                        ))
                    })
                    .when(!is_approved_or_archived, |el| {
                        let view = view.clone();
                        el.child(action_button(
                            ActionButtonSpec {
                                id: "review-approve".into(),
                                label: Some("Approve".into()),
                                icon: Some(IconName::Check),
                                variant: if approve_is_primary {
                                    ActionVariant::Primary
                                } else {
                                    ActionVariant::Secondary
                                },
                                size: ActionSize::Standard,
                                disabled: self.busy || approve_reason.is_some(),
                                tooltip: approve_reason.map(SharedString::from),
                                palette,
                            },
                            move |window, cx| {
                                view.update(cx, |this, cx| {
                                    this.update_status(pb::ReviewStatus::Approved, window, cx);
                                });
                            },
                        ))
                    })
                    .when(!is_archived, |el| {
                        let view = view.clone();
                        el.child(action_button(
                            ActionButtonSpec {
                                id: "review-archive".into(),
                                label: Some("Archive".into()),
                                icon: Some(IconName::Archive),
                                variant: ActionVariant::Secondary,
                                size: ActionSize::Standard,
                                disabled: self.busy,
                                tooltip: None,
                                palette,
                            },
                            move |window, cx| {
                                view.update(cx, |this, cx| {
                                    this.update_status(pb::ReviewStatus::Archived, window, cx);
                                });
                            },
                        ))
                    })
                    .child(action_button(
                        ActionButtonSpec {
                            id: "review-delete".into(),
                            label: Some("Delete".into()),
                            icon: Some(IconName::Trash),
                            variant: ActionVariant::Danger,
                            size: ActionSize::Standard,
                            disabled: self.busy,
                            tooltip: None,
                            palette,
                        },
                        {
                            let view = view.clone();
                            move |window, cx| {
                                view.update(cx, |this, cx| this.open_delete_dialog(window, cx));
                            }
                        },
                    )),
            );

        let audit_strip = self.render_audit_strip(detail, palette, cx);

        let actionable_count = self.revision_audit(detail).map_or(0, |a| {
            a.findings
                .iter()
                .filter(|f| is_actionable_finding(f))
                .count()
        });

        let graph_running = self.revision_audit(detail).is_some_and(|a| {
            a.runs
                .iter()
                .any(|run| run.status == pb::AuditRunStatus::Running)
        });

        let tab_bar = segmented_control(
            "review-detail-tabs",
            vec![
                SegmentOption::new("Changes").with_count(self.active_files_meta(detail).len()),
                SegmentOption::new("Findings").with_count(actionable_count),
                SegmentOption::new("Graph").with_indicator_if(graph_running, palette.ai),
                SegmentOption::new("Overview"),
                SegmentOption::new("Discussion").with_count(detail.comments.len()),
            ],
            self.active_tab.index(),
            palette,
            {
                let view = view.clone();
                move |idx, window, cx| {
                    view.update(cx, |this, cx| {
                        this.set_tab(ReviewTab::from_index(idx), window, cx);
                    });
                }
            },
        );

        v_flex()
            .flex_shrink_0()
            .w_full()
            .min_w_0()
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
                        .w_full()
                        .min_w_0()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .px(px(10.))
                        .py(px(6.))
                        .rounded(px(Metrics::RADIUS_MD))
                        .bg(palette.info_bg)
                        .border_1()
                        .border_color(palette.info_border)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(Metrics::TYPE_DESC))
                                .text_color(palette.info)
                                .child(notice.message.clone()),
                        )
                        .child(
                            h_flex()
                                .min_w_0()
                                .flex_wrap()
                                .items_center()
                                .gap(px(6.))
                                .when(from_rev > 0 && target_rev > from_rev, |row| {
                                    let view = view.clone();
                                    row.child(action_button(
                                        ActionButtonSpec {
                                            id: "notice-compare-new-rev".into(),
                                            label: Some(
                                                format!("Compare r{from_rev} -> r{target_rev}")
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
                                            view.update(cx, |this, cx| {
                                                this.compare_revisions(
                                                    target_rev, from_rev, window, cx,
                                                );
                                            });
                                        },
                                    ))
                                })
                                .child(action_button(
                                    ActionButtonSpec {
                                        id: "notice-open-new-rev".into(),
                                        label: Some(format!("Open r{target_rev}").into()),
                                        icon: None,
                                        variant: ActionVariant::Secondary,
                                        size: ActionSize::Row,
                                        disabled: false,
                                        tooltip: None,
                                        palette,
                                    },
                                    {
                                        let view = view.clone();
                                        move |window, cx| {
                                            view.update(cx, |this, cx| {
                                                this.select_revision(target_rev, window, cx);
                                            });
                                        }
                                    },
                                ))
                                .child(action_button(
                                    ActionButtonSpec {
                                        id: "notice-dismiss".into(),
                                        label: None,
                                        icon: Some(IconName::X),
                                        variant: ActionVariant::Ghost,
                                        size: ActionSize::Row,
                                        disabled: false,
                                        tooltip: Some("Dismiss notice".into()),
                                        palette,
                                    },
                                    {
                                        let view = view.clone();
                                        move |_, cx| {
                                            view.update(cx, |this, cx| {
                                                this.pending_revision_notice = None;
                                                cx.notify();
                                            });
                                        }
                                    },
                                )),
                        ),
                )
            })
            .child(top_bar)
            .child(audit_strip)
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .child(tab_bar),
            )
            .into_any_element()
    }

    fn render_audit_strip(
        &self,
        detail: &ReviewDetail,
        palette: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let view = cx.entity();
        let agent_online = self.is_agent_online();
        let agent_replying =
            self.agent_status == pb::AgentPresenceStatus::Replying || self.replying_comment_id > 0;

        let presence_badge = if agent_replying {
            tone_badge("Agent replying", palette.ai_tone())
        } else if agent_online {
            tone_badge("Agent online", palette.ok_tone())
        } else {
            tone_badge("Agent offline", palette.warn_tone())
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

        let mut left = h_flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .flex_wrap()
            .gap(px(6.));
        left = match &self.watch_stream_state {
            WatchStreamState::Reconnecting(err) => {
                let err_tip = err.clone();
                left.child(
                    tone_badge("Reconnecting...", palette.warn_tone())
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
                    tone_badge("Live updates offline", palette.danger_tone())
                        .id("watch-stream-failed")
                        .when(!err_tip.trim().is_empty(), |el| {
                            el.tooltip(move |window, cx| {
                                Tooltip::new(err_tip.clone()).build(window, cx)
                            })
                        }),
                )
                .when(self.connected, |el| {
                    let view = view.clone();
                    el.child(action_button(
                        ActionButtonSpec {
                            id: "watch-stream-reconnect".into(),
                            label: Some("Reconnect".into()),
                            icon: Some(IconName::RotateCcw),
                            variant: ActionVariant::Secondary,
                            size: ActionSize::Row,
                            disabled: false,
                            tooltip: None,
                            palette,
                        },
                        move |window, cx| {
                            view.update(cx, |this, cx| this.reconnect_watch_stream(window, cx));
                        },
                    ))
                })
            }
            WatchStreamState::Connecting | WatchStreamState::Connected => {
                left.child(presence_badge).when(self.watchers > 0, |el| {
                    el.child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(Metrics::TYPE_DESC))
                            .text_color(palette.fg_subtle)
                            .child(format!("{} watching", self.watchers)),
                    )
                })
            }
        };

        if let Some(audit_detail) = revision_audit {
            let audit = &audit_detail.audit;
            let st = audit_status_style(audit.status, palette);
            left = left.child(tone_badge(
                format!("Audit (r{}): {}", audit.revision, st.label),
                st.into(),
            ));

            let can_retry = matches!(
                audit.status,
                pb::AuditStatus::AwaitingTriage
                    | pb::AuditStatus::AwaitingHuman
                    | pb::AuditStatus::Failed
            );

            for run in header_strip_runs(&audit_detail.runs) {
                let run_st = audit_run_status_style(run.status, palette);
                let run_key = run.effective_node_key();
                let run_label = run.display_label();
                let mut badge = tone_badge(format!("{run_label}: {}", run_st.label), run_st.into())
                    .id(SharedString::from(format!("audit-run-pill-{run_key}")));
                let tip = if !run.error_message.trim().is_empty() {
                    Some(run.error_message.clone())
                } else if !run.stage_message.trim().is_empty() {
                    Some(run.stage_message.clone())
                } else {
                    None
                };
                if let Some(tip) = tip {
                    let tip_for_tooltip = tip.clone();
                    badge = badge
                        .child(
                            div()
                                .text_size(px(Metrics::TYPE_META))
                                .text_color(palette.fg_subtle)
                                .truncate()
                                .max_w(px(180.))
                                .child(format!("· {tip}")),
                        )
                        .tooltip(move |window, cx| {
                            Tooltip::new(tip_for_tooltip.clone()).build(window, cx)
                        });
                }
                left = left.child(badge);

                if can_retry && run.status == pb::AuditRunStatus::Failed && run.is_retryable_node()
                {
                    let aid = audit.id.clone();
                    let node_key = run_key.to_string();
                    let reviewer = run.reviewer.clone();
                    let view = view.clone();
                    left = left.child(action_button(
                        ActionButtonSpec {
                            id: SharedString::from(format!("retry-run-{run_key}")),
                            label: Some(format!("Retry {run_label}").into()),
                            icon: Some(IconName::RotateCcw),
                            variant: ActionVariant::Secondary,
                            size: ActionSize::Row,
                            disabled: self.busy || is_archived,
                            tooltip: None,
                            palette,
                        },
                        move |window, cx| {
                            view.update(cx, |this, cx| {
                                this.retry_audit_run(
                                    aid.clone(),
                                    node_key.clone(),
                                    reviewer.clone(),
                                    window,
                                    cx,
                                );
                            });
                        },
                    ));
                }
            }

            if !audit.error_message.trim().is_empty() {
                left = left.child(
                    div()
                        .min_w_0()
                        .text_size(px(Metrics::TYPE_DESC))
                        .text_color(palette.danger)
                        .child(audit.error_message.clone()),
                );
            }
        } else {
            left = left.child(
                div()
                    .text_size(px(Metrics::TYPE_DESC))
                    .text_color(palette.fg_muted)
                    .child(format!("No multi-agent audit run for r{current_rev}.")),
            );
        }

        let mut right = h_flex().min_w_0().items_center().flex_wrap().gap(px(6.));
        if let Some(url) = workflow_url {
            right = right.child(action_button(
                ActionButtonSpec {
                    id: "audit-temporal-ui".into(),
                    label: Some("Temporal UI".into()),
                    icon: Some(IconName::ExternalLink),
                    variant: ActionVariant::Secondary,
                    size: ActionSize::Row,
                    disabled: false,
                    tooltip: None,
                    palette,
                },
                move |_, cx| {
                    cx.open_url(&url);
                },
            ));
        }
        if let Some(audit_detail) = revision_audit {
            let aid = audit_detail.audit.id.clone();
            let view_prompts = view.clone();
            right = right.child(action_button(
                ActionButtonSpec {
                    id: "audit-prompts".into(),
                    label: Some("Prompts".into()),
                    icon: None,
                    variant: ActionVariant::Secondary,
                    size: ActionSize::Row,
                    disabled: self.busy,
                    tooltip: None,
                    palette,
                },
                move |window, cx| {
                    view_prompts.update(cx, |this, cx| {
                        this.open_prompts_modal(aid.clone(), window, cx);
                    });
                },
            ));
            if !is_terminal_audit_status(audit_detail.audit.status) {
                let aid = audit_detail.audit.id.clone();
                let view_cancel = view.clone();
                right = right.child(action_button(
                    ActionButtonSpec {
                        id: "audit-cancel".into(),
                        label: Some("Cancel audit".into()),
                        icon: Some(IconName::Square),
                        variant: ActionVariant::Danger,
                        size: ActionSize::Row,
                        disabled: self.busy || is_archived,
                        tooltip: None,
                        palette,
                    },
                    move |window, cx| {
                        view_cancel.update(cx, |this, cx| {
                            this.cancel_audit(aid.clone(), window, cx);
                        });
                    },
                ));
            }
        }

        let other_active = self.active_other_revision_audit();
        let audit_start_tip: Option<SharedString> = if is_archived {
            Some("Reopen this archived review to start an audit.".into())
        } else {
            other_active.map(|other| {
                format!(
                    "Starting this audit cancels the active r{} audit.",
                    other.revision
                )
                .into()
            })
        };
        if can_start_audit {
            let view_full = view.clone();
            right = right.child(action_button(
                ActionButtonSpec {
                    id: "audit-run-full".into(),
                    label: Some("Run full audit".into()),
                    icon: Some(IconName::Play),
                    variant: ActionVariant::Secondary,
                    size: ActionSize::Row,
                    disabled: self.busy || is_draft || is_archived,
                    tooltip: audit_start_tip.clone(),
                    palette,
                },
                move |window, cx| {
                    view_full.update(cx, |this, cx| {
                        this.start_audit(pb::AuditMode::Full, window, cx);
                    });
                },
            ));
            if current_rev > 1 {
                let view_delta = view;
                right = right.child(action_button(
                    ActionButtonSpec {
                        id: "audit-run-delta".into(),
                        label: Some("Re-check delta".into()),
                        icon: Some(IconName::Play),
                        variant: ActionVariant::Secondary,
                        size: ActionSize::Row,
                        disabled: self.busy || is_draft || is_archived,
                        tooltip: audit_start_tip,
                        palette,
                    },
                    move |window, cx| {
                        view_delta.update(cx, |this, cx| {
                            this.start_audit(pb::AuditMode::Delta, window, cx);
                        });
                    },
                ));
            }
        }

        h_flex()
            .w_full()
            .min_w_0()
            .items_center()
            .justify_between()
            .flex_wrap()
            .gap(px(8.))
            .px(px(10.))
            .py(px(6.))
            .rounded(px(Metrics::RADIUS_MD))
            .bg(palette.bg)
            .border_1()
            .border_color(palette.border_subtle)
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
            let palette = ThemePalette::for_mode(cx.theme().mode);
            dialog
                .title("Generate Learn the PR Tutorial")
                .width(px(520.))
                .child(
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .gap(px(10.))
                        .child(
                            div()
                                .text_size(px(Metrics::TYPE_DESC))
                                .text_color(palette.fg_muted)
                                .child(
                                    "Provide an optional focus prompt to guide the walkthrough generation.",
                                ),
                        )
                        .child(Textarea::new(&focus_input)),
                )
                .footer(
                    DialogFooter::new()
                        .child(DialogClose::new().trigger(|b| b.label("Cancel")))
                        .child(action_button(
                            ActionButtonSpec {
                                id: "learn-pr-generate".into(),
                                label: Some("Generate".into()),
                                icon: None,
                                variant: ActionVariant::Primary,
                                size: ActionSize::Standard,
                                disabled: false,
                                tooltip: None,
                                palette,
                            },
                            move |window, cx| {
                                let focus_prompt =
                                    input_for_submit.read(cx).value().to_string();
                                window.close_dialog(cx);
                                let _ = weak_for_submit.update(cx, |this, cx| {
                                    this.submit_learn_pr(focus_prompt, window, cx);
                                });
                            },
                        )),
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
            let palette = ThemePalette::for_mode(cx.theme().mode);
            let mut body = v_flex().w_full().min_w_0().gap(px(12.));
            if prompts.is_empty() {
                body = body.child(surface_card(palette).child(empty_state(
                    IconName::Terminal,
                    "No stored prompts",
                    "No stored prompts were recorded for this audit.",
                    None,
                    palette,
                )));
            } else {
                for (idx, run) in prompts.iter().enumerate() {
                    let run_style = audit_run_status_style(run.status, palette);
                    let mut card_body = v_flex()
                        .w_full()
                        .min_w_0()
                        .p(px(12.))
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
                                        .child(format!("Reviewer: {}", run.reviewer)),
                                )
                                .child(tone_badge(run_style.label, run_style.into())),
                        )
                        .child(markdown_view(
                            SharedString::from(format!("audit-prompt-md-{idx}")),
                            run.prompt_md.clone(),
                            mermaid_plugin.clone(),
                            palette,
                        ));

                    if !run.injected_context.is_empty() {
                        let mut ctx_box = v_flex().w_full().min_w_0().gap(px(6.)).child(
                            div()
                                .text_size(px(Metrics::TYPE_DESC))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(palette.fg_muted)
                                .child("Injected context"),
                        );
                        for (ctx_idx, item) in run.injected_context.iter().enumerate() {
                            ctx_box = ctx_box.child(
                                v_flex()
                                    .w_full()
                                    .min_w_0()
                                    .p(px(8.))
                                    .rounded(px(Metrics::RADIUS_MD))
                                    .bg(palette.surface_2)
                                    .border_1()
                                    .border_color(palette.border_subtle)
                                    .gap(px(4.))
                                    .child(
                                        div()
                                            .text_size(px(Metrics::TYPE_DESC))
                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                            .text_color(palette.info)
                                            .child(format!("[{}] {}", item.kind, item.name)),
                                    )
                                    .when(!item.description.trim().is_empty(), |el| {
                                        el.child(
                                            div()
                                                .text_size(px(Metrics::TYPE_DESC))
                                                .text_color(palette.fg_muted)
                                                .child(item.description.clone()),
                                        )
                                    })
                                    .when(!item.content_md.trim().is_empty(), |el| {
                                        el.child(markdown_view(
                                            SharedString::from(format!(
                                                "audit-prompt-ctx-{idx}-{ctx_idx}"
                                            )),
                                            item.content_md.clone(),
                                            mermaid_plugin.clone(),
                                            palette,
                                        ))
                                    }),
                            );
                        }
                        card_body = card_body.child(ctx_box);
                    }
                    body = body.child(surface_card(palette).child(card_body));
                }
            }

            dialog
                .title("Reviewer Audit Prompts")
                .width(px(760.))
                .child(
                    div()
                        .id("audit-prompts-dialog-scroll")
                        .max_h(px(540.))
                        .overflow_x_hidden()
                        .overflow_y_scroll()
                        .restrict_scroll_to_axis()
                        .child(body),
                )
                .footer(DialogFooter::new().child(DialogClose::new().trigger(|b| b.label("Close"))))
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn review_tab_primary_cta_budget_table() {
        struct Case {
            name: &'static str,
            tab: ReviewTab,
            composer_visible: bool,
            fix_queue_active: bool,
            expected: bool,
        }

        let cases = [
            Case {
                name: "graph tab has no body primary cta",
                tab: ReviewTab::Graph,
                composer_visible: true,
                fix_queue_active: true,
                expected: false,
            },
            Case {
                name: "overview tab has no body primary cta",
                tab: ReviewTab::Overview,
                composer_visible: true,
                fix_queue_active: true,
                expected: false,
            },
            Case {
                name: "discussion tab has no header-competing primary cta",
                tab: ReviewTab::Discussion,
                composer_visible: false,
                fix_queue_active: false,
                expected: false,
            },
            Case {
                name: "changes tab claims primary only when inline composer is visible",
                tab: ReviewTab::Changes,
                composer_visible: true,
                fix_queue_active: false,
                expected: true,
            },
            Case {
                name: "changes tab yields primary to header approve when composer is hidden",
                tab: ReviewTab::Changes,
                composer_visible: false,
                fix_queue_active: true,
                expected: false,
            },
            Case {
                name: "findings tab claims primary when fix queue bar is active",
                tab: ReviewTab::Findings,
                composer_visible: false,
                fix_queue_active: true,
                expected: true,
            },
            Case {
                name: "findings tab yields primary when fix queue bar is inactive",
                tab: ReviewTab::Findings,
                composer_visible: true,
                fix_queue_active: false,
                expected: false,
            },
        ];

        for case in cases {
            assert_eq!(
                review_tab_has_primary_cta(case.tab, case.composer_visible, case.fix_queue_active),
                case.expected,
                "case '{}' mismatch",
                case.name
            );
        }
    }

    #[test]
    fn header_strip_runs_selects_active_failed_or_first_queued_table() {
        struct RunSpec {
            node_key: &'static str,
            status: pb::AuditRunStatus,
        }
        struct Case {
            name: &'static str,
            runs: Vec<RunSpec>,
            expected: Vec<&'static str>,
        }

        let cases = [
            Case {
                name: "active graph shows only running nodes",
                runs: vec![
                    RunSpec {
                        node_key: "gate",
                        status: pb::AuditRunStatus::Completed,
                    },
                    RunSpec {
                        node_key: "planner",
                        status: pb::AuditRunStatus::Completed,
                    },
                    RunSpec {
                        node_key: "codex:full",
                        status: pb::AuditRunStatus::Running,
                    },
                    RunSpec {
                        node_key: "synthesizer",
                        status: pb::AuditRunStatus::Queued,
                    },
                    RunSpec {
                        node_key: "agy:infra-ops",
                        status: pb::AuditRunStatus::Skipped,
                    },
                ],
                expected: vec!["codex:full"],
            },
            Case {
                name: "running and failed nodes both stay visible",
                runs: vec![
                    RunSpec {
                        node_key: "codex:full",
                        status: pb::AuditRunStatus::Failed,
                    },
                    RunSpec {
                        node_key: "agy:correctness-security",
                        status: pb::AuditRunStatus::Running,
                    },
                    RunSpec {
                        node_key: "synthesizer",
                        status: pb::AuditRunStatus::Queued,
                    },
                ],
                expected: vec!["codex:full", "agy:correctness-security"],
            },
            Case {
                name: "only first queued node shown when none run or fail",
                runs: vec![
                    RunSpec {
                        node_key: "gate",
                        status: pb::AuditRunStatus::Completed,
                    },
                    RunSpec {
                        node_key: "planner",
                        status: pb::AuditRunStatus::Queued,
                    },
                    RunSpec {
                        node_key: "codex:full",
                        status: pb::AuditRunStatus::Queued,
                    },
                ],
                expected: vec!["planner"],
            },
            Case {
                name: "completed skipped and cancelled runs are omitted",
                runs: vec![
                    RunSpec {
                        node_key: "gate",
                        status: pb::AuditRunStatus::Completed,
                    },
                    RunSpec {
                        node_key: "agy:infra-ops",
                        status: pb::AuditRunStatus::Skipped,
                    },
                    RunSpec {
                        node_key: "synthesizer",
                        status: pb::AuditRunStatus::Cancelled,
                    },
                ],
                expected: Vec::new(),
            },
        ];

        for case in cases {
            let runs: Vec<ReviewAuditRun> = case
                .runs
                .into_iter()
                .map(|r| ReviewAuditRun {
                    node_key: r.node_key.to_string(),
                    status: r.status,
                    ..Default::default()
                })
                .collect();
            let got: Vec<&str> = header_strip_runs(&runs)
                .into_iter()
                .map(ReviewAuditRun::effective_node_key)
                .collect();
            assert_eq!(got, case.expected, "case '{}' mismatch", case.name);
        }
    }
}
