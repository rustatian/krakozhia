use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, Context, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, div, px,
};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::{Disableable as _, Sizable as _, h_flex, v_flex};
use gpui_kit_assets::IconName;

use crate::api::TutorialDetailData;
use crate::assets::{ICON_MICRO, ICON_ROW, lucide_icon};
use crate::pb;
use crate::theme::{MONO_FONT, ThemePalette};
use crate::ui::review::badges::{status_pill, tone_pill};

use super::detail::TutorialDetailView;
use super::discussion::open_question_counts_for_step;
use super::{
    TutorialDetailEvent, TutorialSelection, format_short_sha, tutorial_status_style,
    worker_presence_style,
};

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

        let top_row = h_flex()
            .w_full()
            .min_w_0()
            .items_center()
            .justify_between()
            .flex_wrap()
            .gap(px(10.))
            .child(
                h_flex()
                    .items_center()
                    .gap(px(8.))
                    .flex_wrap()
                    .min_w_0()
                    .child(
                        Button::new("tut-toggle-curriculum")
                            .outline()
                            .xsmall()
                            .icon(if self.curriculum_rail_open {
                                IconName::PanelLeftClose
                            } else {
                                IconName::PanelLeftOpen
                            })
                            .tooltip(if self.curriculum_rail_open {
                                "Hide curriculum"
                            } else {
                                "Show curriculum"
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.toggle_curriculum_rail(cx);
                            })),
                    )
                    .child(lucide_icon(IconName::BookOpen, px(ICON_ROW), palette.aqua))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_base()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(palette.fg)
                            .child(title),
                    )
                    .child(status_pill(st_style.label, st_style))
                    .child(
                        tone_pill(
                            worker_style.label,
                            worker_style.bg,
                            worker_style.border,
                            worker_style.fg,
                        )
                        .child(lucide_icon(
                            worker_icon,
                            px(ICON_MICRO),
                            worker_style.fg,
                        )),
                    )
                    .when(!tut.project.is_empty(), |el| {
                        el.child(tone_pill(
                            tut.project.clone(),
                            palette.surface_2,
                            palette.border,
                            palette.fg_muted,
                        ))
                    }),
            )
            .child(
                h_flex()
                    .items_center()
                    .gap(px(6.))
                    .flex_wrap()
                    .when_some(review_id, |el, rev_id| {
                        el.child(
                            Button::new("tut-open-pr-review")
                                .outline()
                                .xsmall()
                                .icon(IconName::ExternalLink)
                                .label("Open PR Review")
                                .on_click(cx.listener(move |_, _, _, cx| {
                                    cx.emit(TutorialDetailEvent::OpenReview {
                                        id: rev_id.clone(),
                                        file_path: None,
                                        line: None,
                                    });
                                })),
                        )
                    })
                    .when(has_steps, |el| {
                        let export_tooltip = match self.selection {
                            TutorialSelection::Step(idx) => {
                                format!("Export Step {idx} snapshot (.tar.gz)")
                            }
                            TutorialSelection::Overview => {
                                "Export final tutorial snapshot (.tar.gz)".to_string()
                            }
                        };
                        el.child(
                            Button::new("tut-export-archive")
                                .outline()
                                .xsmall()
                                .icon(IconName::Download)
                                .label(if self.downloading_archive {
                                    "Exporting..."
                                } else {
                                    "Download .tar.gz"
                                })
                                .tooltip(export_tooltip)
                                .disabled(self.downloading_archive || self.busy)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.prompt_and_download_archive(window, cx);
                                })),
                        )
                    })
                    .when(on_step, |el| {
                        el.child(
                            Button::new("tut-build-mode")
                                .xsmall()
                                .icon(IconName::Hammer)
                                .label(if self.build_mode {
                                    "Build Mode: On"
                                } else {
                                    "Build Mode: Off"
                                })
                                .when(self.build_mode, ButtonVariants::primary)
                                .when(!self.build_mode, Button::outline)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.toggle_build_mode(cx);
                                })),
                        )
                    })
                    .when(can_retry, |el| {
                        el.child(
                            Button::new("tut-retry")
                                .outline()
                                .xsmall()
                                .icon(IconName::RotateCcw)
                                .label("Retry")
                                .disabled(self.busy)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.retry_tutorial(window, cx);
                                })),
                        )
                    })
                    .when(can_cancel, |el| {
                        el.child(
                            Button::new("tut-cancel")
                                .outline()
                                .xsmall()
                                .icon(IconName::CircleX)
                                .label("Cancel")
                                .disabled(self.busy)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.cancel_tutorial(window, cx);
                                })),
                        )
                    })
                    .child(
                        Button::new("tut-delete")
                            .ghost()
                            .xsmall()
                            .icon(IconName::Trash)
                            .tooltip("Delete tutorial")
                            .disabled(self.busy)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_delete_dialog(window, cx);
                            })),
                    ),
            );

        let status_strip = if !tut.error_message.is_empty() {
            Some(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .gap(px(6.))
                    .px(px(10.))
                    .py(px(6.))
                    .rounded(px(6.))
                    .bg(palette.danger_bg)
                    .border_1()
                    .border_color(palette.danger_border)
                    .child(div().flex_shrink_0().child(lucide_icon(
                        IconName::CircleAlert,
                        px(ICON_MICRO),
                        palette.danger,
                    )))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .text_color(palette.danger)
                            .child(tut.error_message.clone()),
                    ),
            )
        } else if tut.status != pb::TutorialStatus::Ready && !tut.status_message.is_empty() {
            Some(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .gap(px(6.))
                    .px(px(10.))
                    .py(px(6.))
                    .rounded(px(6.))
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
                            .text_xs()
                            .text_color(palette.info)
                            .child(tut.status_message.clone()),
                    ),
            )
        } else {
            None
        };

        v_flex()
            .w_full()
            .min_w_0()
            .flex_shrink_0()
            .px(px(18.))
            .py(px(12.))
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
        let overview_questions = open_question_counts_for_step(&detail.comments, 0, true);
        let overview_active = self.selection == TutorialSelection::Overview;

        let mut items = v_flex().gap(px(4.)).child(
            div()
                .id("tut-rail-overview")
                .cursor_pointer()
                .px(px(10.))
                .py(px(8.))
                .rounded(px(6.))
                .bg(if overview_active {
                    palette.surface_3
                } else {
                    palette.surface
                })
                .border_1()
                .border_color(if overview_active {
                    palette.accent
                } else {
                    palette.border_subtle
                })
                .on_click(cx.listener(|this, _, window, cx| {
                    this.select_overview(window, cx);
                }))
                .child(
                    h_flex()
                        .items_center()
                        .justify_between()
                        .gap(px(6.))
                        .child(
                            h_flex()
                                .items_center()
                                .gap(px(6.))
                                .min_w_0()
                                .child(lucide_icon(
                                    IconName::BookOpen,
                                    px(ICON_MICRO),
                                    if overview_active {
                                        palette.accent
                                    } else {
                                        palette.fg_muted
                                    },
                                ))
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(palette.fg)
                                        .truncate()
                                        .child("Overview & Scope"),
                                ),
                        )
                        .when(overview_questions > 0, |el| {
                            el.child(tone_pill(
                                format!("{overview_questions}"),
                                palette.warn_bg,
                                palette.warn_border,
                                palette.warn,
                            ))
                        }),
                )
                .child(
                    div()
                        .mt(px(2.))
                        .text_xs()
                        .text_color(palette.fg_subtle)
                        .child("Scope map and sources"),
                ),
        );

        for step in &detail.steps {
            let idx = step.step_index;
            let active = self.selection == TutorialSelection::Step(idx);
            let open_q = open_question_counts_for_step(&detail.comments, idx, false);
            let sha = format_short_sha(&step.commit_sha);

            items = items.child(
                div()
                    .id(SharedString::from(format!("tut-rail-step-{idx}")))
                    .cursor_pointer()
                    .px(px(10.))
                    .py(px(8.))
                    .rounded(px(6.))
                    .bg(if active {
                        palette.surface_3
                    } else {
                        palette.surface
                    })
                    .border_1()
                    .border_color(if active {
                        palette.accent
                    } else {
                        palette.border_subtle
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.select_step(idx, window, cx);
                    }))
                    .child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .gap(px(6.))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_xs()
                                    .font_weight(if active {
                                        gpui::FontWeight::SEMIBOLD
                                    } else {
                                        gpui::FontWeight::MEDIUM
                                    })
                                    .text_color(if active { palette.fg } else { palette.fg_muted })
                                    .truncate()
                                    .child(format!("{idx}. {}", step.title)),
                            )
                            .when(step.completed, |el| {
                                el.child(lucide_icon(IconName::CircleCheck, px(13.), palette.ok))
                            }),
                    )
                    .when(!sha.is_empty() || open_q > 0, |el| {
                        el.child(
                            h_flex()
                                .mt(px(4.))
                                .items_center()
                                .justify_between()
                                .gap(px(6.))
                                .child(
                                    div()
                                        .text_xs()
                                        .font_family(MONO_FONT)
                                        .text_color(palette.fg_subtle)
                                        .child(sha),
                                )
                                .when(open_q > 0, |row| {
                                    row.child(tone_pill(
                                        format!("{open_q}"),
                                        palette.warn_bg,
                                        palette.warn_border,
                                        palette.warn,
                                    ))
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
            .w(px(216.))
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
                    .child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(palette.fg_muted)
                                    .child("CURRICULUM"),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .font_family(MONO_FONT)
                                    .text_color(palette.fg_subtle)
                                    .child(format!("{completed_steps}/{total_steps} done")),
                            ),
                    )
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
                    .min_h_0()
                    .overflow_y_scroll()
                    .p(px(8.))
                    .child(items),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .p(px(8.))
                    .border_t_1()
                    .border_color(palette.border_subtle)
                    .gap(px(6.))
                    .child(
                        Button::new("tut-rail-prev")
                            .outline()
                            .xsmall()
                            .flex_1()
                            .icon(IconName::ChevronLeft)
                            .label("Prev")
                            .disabled(!can_prev)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.step_prev(window, cx);
                            })),
                    )
                    .child(
                        Button::new("tut-rail-next")
                            .outline()
                            .xsmall()
                            .flex_1()
                            .icon(IconName::ChevronRight)
                            .label("Next")
                            .disabled(!can_next)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.step_next(window, cx);
                            })),
                    ),
            )
            .into_any_element()
    }
}
