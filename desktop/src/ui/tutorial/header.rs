use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, Context, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, div, px,
};
use gpui_component::tooltip::Tooltip;
use gpui_component::{h_flex, v_flex};
use gpui_kit_assets::IconName;

use crate::api::TutorialDetailData;
use crate::assets::{ICON_MICRO, lucide_icon};
use crate::pb;
use crate::theme::{MONO_FONT, ThemePalette};
use crate::ui::kit::{
    ActionButtonSpec, ActionSize, ActionVariant, Metrics, action_button, error_panel,
    neutral_badge, section_header, tone_badge,
};

use super::detail::{TutorialDetailView, min_required_pane_budget};
use super::discussion::open_question_counts_for_step;
use super::{
    TutorialDetailEvent, TutorialSelection, format_short_sha, tutorial_status_style,
    worker_presence_style,
};

pub(super) fn format_step_rail_title(step_index: i32, title: &str) -> String {
    let trimmed = title.trim();
    let lower = trimmed.to_ascii_lowercase();
    let step_colon = format!("step {step_index}:");
    let step_space = format!("step {step_index} ");
    let num_dot = format!("{step_index}.");
    if lower.starts_with(&step_colon)
        || lower.starts_with(&step_space)
        || lower.starts_with(&num_dot)
    {
        trimmed.to_string()
    } else {
        format!("{step_index}. {trimmed}")
    }
}

fn effective_worker_status(
    raw_status: pb::WorkerPresenceStatus,
    workers: i32,
    fallback_online: bool,
) -> pb::WorkerPresenceStatus {
    match raw_status {
        pb::WorkerPresenceStatus::Online | pb::WorkerPresenceStatus::Replying => raw_status,
        pb::WorkerPresenceStatus::Offline => {
            if workers > 0 {
                pb::WorkerPresenceStatus::Online
            } else {
                pb::WorkerPresenceStatus::Offline
            }
        }
        pb::WorkerPresenceStatus::Unspecified => {
            if fallback_online || workers > 0 {
                pb::WorkerPresenceStatus::Online
            } else {
                pb::WorkerPresenceStatus::Offline
            }
        }
    }
}

impl TutorialDetailView {
    pub(super) fn render_workbench_header(
        &self,
        detail: &TutorialDetailData,
        palette: ThemePalette,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let tut = &detail.tutorial;
        let st_style = tutorial_status_style(tut.status, palette);
        let worker_status =
            effective_worker_status(self.worker_status, self.workers, detail.worker_online);
        let worker_style = worker_presence_style(worker_status, palette);
        let worker_icon = match worker_status {
            pb::WorkerPresenceStatus::Replying => IconName::Sparkles,
            pb::WorkerPresenceStatus::Online => IconName::Wifi,
            pb::WorkerPresenceStatus::Offline | pb::WorkerPresenceStatus::Unspecified => {
                IconName::WifiOff
            }
        };
        let on_step = matches!(self.selection, TutorialSelection::Step(_));
        let can_retry = matches!(
            tut.status,
            pb::TutorialStatus::Failed | pb::TutorialStatus::Cancelled
        );
        let can_cancel = matches!(
            tut.status,
            pb::TutorialStatus::Requested | pb::TutorialStatus::Generating
        );
        let has_steps = !detail.steps.is_empty();
        let review_id = tut.review_id.clone();
        let title = if tut.title.is_empty() {
            tut.id.clone()
        } else {
            tut.title.clone()
        };

        let pane_layout = self.effective_pane_layout(window);
        let rail_visible = pane_layout.curriculum_rail.is_some();
        let can_open_rail =
            min_required_pane_budget(true, false, false) <= self.content_pane_budget(window);
        let view = cx.entity();
        let top_row = h_flex()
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
                    .gap(px(8.))
                    .flex_wrap()
                    .child(action_button(
                        ActionButtonSpec {
                            id: "tut-toggle-curriculum".into(),
                            label: None,
                            icon: Some(if rail_visible {
                                IconName::PanelLeftClose
                            } else {
                                IconName::PanelLeftOpen
                            }),
                            variant: if rail_visible {
                                ActionVariant::Secondary
                            } else {
                                ActionVariant::Ghost
                            },
                            size: ActionSize::Row,
                            disabled: !rail_visible && !can_open_rail,
                            tooltip: Some(
                                if rail_visible {
                                    "Hide curriculum"
                                } else if !can_open_rail {
                                    "Window too narrow to show curriculum rail"
                                } else {
                                    "Show curriculum"
                                }
                                .into(),
                            ),
                            palette,
                        },
                        {
                            let view = view.clone();
                            move |window, cx| {
                                view.update(cx, |this, cx| {
                                    this.toggle_curriculum_rail(window, cx);
                                });
                            }
                        },
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(120.))
                            .truncate()
                            .text_size(px(Metrics::TYPE_BODY))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(palette.fg)
                            .child(title),
                    )
                    .child(tone_badge(st_style.label, st_style.into()))
                    .child(
                        tone_badge(worker_style.label, worker_style.into()).child(lucide_icon(
                            worker_icon,
                            px(ICON_MICRO),
                            worker_style.fg,
                        )),
                    )
                    .when(!tut.project.is_empty(), |el| {
                        el.child(neutral_badge(tut.project.clone(), palette))
                    }),
            )
            .child(
                h_flex()
                    .min_w_0()
                    .max_w_full()
                    .items_center()
                    .gap(px(6.))
                    .flex_wrap()
                    .when_some(review_id, |el, rev_id| {
                        let view = view.clone();
                        el.child(action_button(
                            ActionButtonSpec {
                                id: "tut-open-pr-review".into(),
                                label: Some("Open PR Review".into()),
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
                                        id: rev_id.clone(),
                                        file_path: None,
                                        line: None,
                                    });
                                });
                            },
                        ))
                    })
                    .when(has_steps, |el| {
                        let export_tooltip: SharedString = match self.selection {
                            TutorialSelection::Step(idx) => {
                                format!("Export Step {idx} snapshot (.tar.gz)").into()
                            }
                            TutorialSelection::Overview => {
                                "Export final tutorial snapshot (.tar.gz)".into()
                            }
                        };
                        let view = view.clone();
                        el.child(action_button(
                            ActionButtonSpec {
                                id: "tut-export-archive".into(),
                                label: Some(
                                    if self.downloading_archive {
                                        "Exporting..."
                                    } else {
                                        "Download .tar.gz"
                                    }
                                    .into(),
                                ),
                                icon: Some(IconName::Download),
                                variant: ActionVariant::Secondary,
                                size: ActionSize::Row,
                                disabled: self.downloading_archive || self.busy,
                                tooltip: Some(export_tooltip),
                                palette,
                            },
                            move |window, cx| {
                                view.update(cx, |this, cx| {
                                    this.prompt_and_download_archive(window, cx);
                                });
                            },
                        ))
                    })
                    .when(on_step, |el| {
                        let view = view.clone();
                        el.child(action_button(
                            ActionButtonSpec {
                                id: "tut-build-mode".into(),
                                label: Some(
                                    if self.build_mode {
                                        "Build Mode: On"
                                    } else {
                                        "Build Mode: Off"
                                    }
                                    .into(),
                                ),
                                icon: Some(if self.build_mode {
                                    IconName::Check
                                } else {
                                    IconName::Hammer
                                }),
                                variant: if self.build_mode {
                                    ActionVariant::Secondary
                                } else {
                                    ActionVariant::Ghost
                                },
                                size: ActionSize::Row,
                                disabled: false,
                                tooltip: None,
                                palette,
                            },
                            move |_, cx| {
                                view.update(cx, |this, cx| this.toggle_build_mode(cx));
                            },
                        ))
                    })
                    .when(can_retry, |el| {
                        let view = view.clone();
                        el.child(action_button(
                            ActionButtonSpec {
                                id: "tut-retry".into(),
                                label: Some("Retry".into()),
                                icon: Some(IconName::RotateCcw),
                                variant: ActionVariant::Secondary,
                                size: ActionSize::Row,
                                disabled: self.busy,
                                tooltip: None,
                                palette,
                            },
                            move |window, cx| {
                                view.update(cx, |this, cx| this.retry_tutorial(window, cx));
                            },
                        ))
                    })
                    .when(can_cancel, |el| {
                        let view = view.clone();
                        el.child(action_button(
                            ActionButtonSpec {
                                id: "tut-cancel".into(),
                                label: Some("Cancel".into()),
                                icon: Some(IconName::CircleX),
                                variant: ActionVariant::Danger,
                                size: ActionSize::Row,
                                disabled: self.busy,
                                tooltip: None,
                                palette,
                            },
                            move |window, cx| {
                                view.update(cx, |this, cx| this.cancel_tutorial(window, cx));
                            },
                        ))
                    })
                    .child(action_button(
                        ActionButtonSpec {
                            id: "tut-delete".into(),
                            label: None,
                            icon: Some(IconName::Trash),
                            variant: ActionVariant::Ghost,
                            size: ActionSize::Row,
                            disabled: self.busy,
                            tooltip: Some("Delete tutorial".into()),
                            palette,
                        },
                        move |window, cx| {
                            view.update(cx, |this, cx| this.open_delete_dialog(window, cx));
                        },
                    )),
            );

        let status_strip = if !tut.error_message.is_empty() {
            Some(error_panel(
                "tut-header-error",
                tut.error_message.clone(),
                palette,
                None,
            ))
        } else if tut.status != pb::TutorialStatus::Ready && !tut.status_message.is_empty() {
            Some(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .gap(px(6.))
                    .px(px(10.))
                    .py(px(6.))
                    .rounded(px(Metrics::RADIUS_MD))
                    .bg(palette.info_bg)
                    .border_1()
                    .border_color(palette.info_border)
                    .child(div().flex_shrink_0().child(lucide_icon(
                        IconName::Loader,
                        px(ICON_MICRO),
                        palette.info,
                    )))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(Metrics::TYPE_DESC))
                            .text_color(palette.info)
                            .child(tut.status_message.clone()),
                    )
                    .into_any_element(),
            )
        } else {
            None
        };

        v_flex()
            .w_full()
            .min_w_0()
            .flex_shrink_0()
            .px(px(16.))
            .py(px(10.))
            .bg(palette.surface)
            .border_b_1()
            .border_color(palette.border)
            .gap(px(8.))
            .child(top_row)
            .when_some(status_strip, |el, strip| el.child(strip))
            .into_any_element()
    }

    pub(super) fn render_step_rail(
        &self,
        detail: &TutorialDetailData,
        curriculum_rail_w: f32,
        palette: ThemePalette,
        cx: &Context<Self>,
    ) -> AnyElement {
        let total_steps = detail.steps.len();
        let completed_steps = detail.steps.iter().filter(|s| s.completed).count();
        let pct = if total_steps > 0 {
            (completed_steps as f32 / total_steps as f32).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let view = cx.entity();
        let overview_questions = open_question_counts_for_step(&detail.comments, 0, true);
        let overview_active = self.selection == TutorialSelection::Overview;
        let warn_tone = palette.warn_tone();

        let mut items = v_flex().w_full().min_w_0().gap(px(4.)).child(
            div()
                .id("tut-rail-overview")
                .w_full()
                .min_w_0()
                .cursor_pointer()
                .px(px(10.))
                .py(px(8.))
                .rounded(px(Metrics::RADIUS_MD))
                .bg(if overview_active {
                    palette.surface_3
                } else {
                    gpui::transparent_black()
                })
                .border_1()
                .border_color(if overview_active {
                    palette.border_strong
                } else {
                    gpui::transparent_black()
                })
                .when(!overview_active, |el| {
                    el.hover(move |s| s.bg(palette.hover).border_color(palette.border_subtle))
                })
                .on_click(cx.listener(|this, _, window, cx| {
                    this.select_overview(window, cx);
                }))
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .items_center()
                        .justify_between()
                        .gap(px(6.))
                        .child(
                            h_flex()
                                .flex_1()
                                .items_center()
                                .gap(px(6.))
                                .min_w_0()
                                .child(lucide_icon(
                                    IconName::BookOpen,
                                    px(ICON_MICRO),
                                    if overview_active {
                                        palette.fg
                                    } else {
                                        palette.fg_muted
                                    },
                                ))
                                .child(
                                    div()
                                        .min_w_0()
                                        .text_size(px(Metrics::TYPE_DESC))
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(palette.fg)
                                        .truncate()
                                        .child("Overview & Scope"),
                                ),
                        )
                        .when(overview_questions > 0, |el| {
                            el.child(tone_badge(format!("{overview_questions}"), warn_tone))
                        }),
                )
                .child(
                    div()
                        .mt(px(2.))
                        .min_w_0()
                        .truncate()
                        .text_size(px(Metrics::TYPE_META))
                        .text_color(palette.fg_subtle)
                        .child("Scope map and sources"),
                ),
        );

        for step in &detail.steps {
            let idx = step.step_index;
            let active = self.selection == TutorialSelection::Step(idx);
            let open_q = open_question_counts_for_step(&detail.comments, idx, false);
            let sha = format_short_sha(&step.commit_sha);
            let display_title = format_step_rail_title(idx, &step.title);
            let full_title = SharedString::from(display_title.clone());

            items = items.child(
                div()
                    .id(SharedString::from(format!("tut-rail-step-{idx}")))
                    .w_full()
                    .min_w_0()
                    .cursor_pointer()
                    .px(px(10.))
                    .py(px(8.))
                    .rounded(px(Metrics::RADIUS_MD))
                    .bg(if active {
                        palette.surface_3
                    } else {
                        gpui::transparent_black()
                    })
                    .border_1()
                    .border_color(if active {
                        palette.border_strong
                    } else {
                        gpui::transparent_black()
                    })
                    .tooltip(move |window, cx| Tooltip::new(full_title.clone()).build(window, cx))
                    .when(!active, |el| {
                        el.hover(move |s| s.bg(palette.hover).border_color(palette.border_subtle))
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.select_step(idx, window, cx);
                    }))
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .items_start()
                            .justify_between()
                            .gap(px(6.))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(Metrics::TYPE_DESC))
                                    .line_height(px(17.))
                                    .font_weight(if active {
                                        gpui::FontWeight::SEMIBOLD
                                    } else {
                                        gpui::FontWeight::MEDIUM
                                    })
                                    .text_color(if active { palette.fg } else { palette.fg_muted })
                                    .child(display_title),
                            )
                            .when(step.completed, |el| {
                                el.child(div().flex_shrink_0().pt(px(2.)).child(lucide_icon(
                                    IconName::CircleCheck,
                                    px(ICON_MICRO),
                                    palette.ok,
                                )))
                            }),
                    )
                    .when(!sha.is_empty() || open_q > 0, |el| {
                        el.child(
                            h_flex()
                                .mt(px(4.))
                                .w_full()
                                .min_w_0()
                                .items_center()
                                .justify_between()
                                .gap(px(6.))
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(Metrics::TYPE_META))
                                        .font_family(MONO_FONT)
                                        .text_color(palette.fg_subtle)
                                        .child(sha),
                                )
                                .when(open_q > 0, |row| {
                                    row.child(tone_badge(format!("{open_q}"), warn_tone))
                                }),
                        )
                    }),
            );
        }

        let can_prev = !detail.steps.is_empty() && !overview_active;
        let can_next = match self.selection {
            TutorialSelection::Overview => !detail.steps.is_empty(),
            TutorialSelection::Step(cur) => detail.steps.iter().any(|s| s.step_index > cur),
        };

        v_flex()
            .w(px(curriculum_rail_w))
            .flex_shrink_0()
            .h_full()
            .min_h_0()
            .bg(palette.surface)
            .border_r_1()
            .border_color(palette.border)
            .child(
                v_flex()
                    .flex_shrink_0()
                    .p(px(12.))
                    .border_b_1()
                    .border_color(palette.border_subtle)
                    .gap(px(6.))
                    .child(section_header(
                        "Curriculum",
                        Some(
                            div()
                                .text_size(px(Metrics::TYPE_META))
                                .font_family(MONO_FONT)
                                .text_color(palette.fg_subtle)
                                .child(format!("{completed_steps}/{total_steps} done"))
                                .into_any_element(),
                        ),
                        palette,
                    ))
                    .child(
                        div()
                            .w_full()
                            .h(px(4.))
                            .rounded(px(999.))
                            .bg(palette.surface_3)
                            .overflow_hidden()
                            .child(div().h_full().w(gpui::relative(pct)).rounded(px(999.)).bg(
                                if total_steps > 0 && completed_steps >= total_steps {
                                    palette.ok
                                } else {
                                    palette.aqua
                                },
                            )),
                    ),
            )
            .child(
                div()
                    .id("tut-rail-scroll")
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .overflow_x_hidden()
                    .overflow_y_scroll()
                    .restrict_scroll_to_axis()
                    .p(px(8.))
                    .child(items),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .justify_between()
                    .p(px(8.))
                    .border_t_1()
                    .border_color(palette.border_subtle)
                    .gap(px(6.))
                    .child(action_button(
                        ActionButtonSpec {
                            id: "tut-rail-prev".into(),
                            label: Some("Prev".into()),
                            icon: Some(IconName::ChevronLeft),
                            variant: ActionVariant::Secondary,
                            size: ActionSize::Row,
                            disabled: !can_prev,
                            tooltip: None,
                            palette,
                        },
                        {
                            let view = view.clone();
                            move |window, cx| {
                                view.update(cx, |this, cx| this.step_prev(window, cx));
                            }
                        },
                    ))
                    .child(action_button(
                        ActionButtonSpec {
                            id: "tut-rail-next".into(),
                            label: Some("Next".into()),
                            icon: Some(IconName::ChevronRight),
                            variant: ActionVariant::Secondary,
                            size: ActionSize::Row,
                            disabled: !can_next,
                            tooltip: None,
                            palette,
                        },
                        move |window, cx| {
                            view.update(cx, |this, cx| this.step_next(window, cx));
                        },
                    )),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::format_step_rail_title;

    #[test]
    fn format_step_rail_title_deduplicates_existing_prefixes() {
        struct TitleCase {
            name: &'static str,
            step_index: i32,
            raw: &'static str,
            expected: &'static str,
        }

        let cases = [
            TitleCase {
                name: "deduplicates Step N colon prefix",
                step_index: 0,
                raw: "Step 0: Workspace and CLI",
                expected: "Step 0: Workspace and CLI",
            },
            TitleCase {
                name: "deduplicates lowercase step N space prefix",
                step_index: 1,
                raw: "step 1 building cache",
                expected: "step 1 building cache",
            },
            TitleCase {
                name: "deduplicates N dot prefix",
                step_index: 2,
                raw: "2. Already numbered",
                expected: "2. Already numbered",
            },
            TitleCase {
                name: "adds index prefix to plain title",
                step_index: 3,
                raw: "Wire Live Stream",
                expected: "3. Wire Live Stream",
            },
            TitleCase {
                name: "trims surrounding whitespace before checking prefix",
                step_index: 4,
                raw: "  Step 4: Verification  ",
                expected: "Step 4: Verification",
            },
        ];

        for case in cases {
            assert_eq!(
                format_step_rail_title(case.step_index, case.raw),
                case.expected,
                "case '{}' mismatch",
                case.name
            );
        }
    }
}
