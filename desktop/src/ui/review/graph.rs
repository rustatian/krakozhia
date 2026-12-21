use std::collections::HashMap;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, Context, InteractiveElement as _, IntoElement as _, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window, canvas, div, px,
};
use gpui_component::scroll::Scrollbar;
use gpui_component::tooltip::Tooltip;
use gpui_component::{h_flex, v_flex};
use gpui_kit_assets::IconName;

use crate::api::{
    ReviewAuditDetail, ReviewAuditRun, ReviewDetail, ReviewDiagram, ReviewDiagramEdge,
    ReviewDiagramNode,
};
use crate::assets::lucide_icon;
use crate::pb;
use crate::theme::ThemePalette;
use crate::ui::kit::{
    ActionButtonSpec, ActionSize, ActionVariant, Metrics, action_button, empty_state,
    neutral_badge, surface_card, tone_badge,
};

use super::badges::{
    audit_run_status_style, audit_status_style, format_elapsed_duration, now_unix_secs,
    short_node_badge_label,
};
use super::detail::ReviewDetailView;
use super::diagram::{
    DiagramBoxSizing, DiagramScrollViewport, build_diagram_layout_with_sizes,
    compute_edge_label_rect, paint_diagram_edges,
};

const GRAPH_NODE_WIDTH: f32 = 268.0;
const GRAPH_NODE_BASE_HEIGHT: f32 = 102.0;
const GRAPH_NODE_NOTE_HEIGHT: f32 = 22.0;
const GRAPH_NODE_RETRY_HEIGHT: f32 = 30.0;

#[derive(Debug, Default, PartialEq, Eq)]
struct GraphStatusCounts {
    total: usize,
    completed: usize,
    running: usize,
    failed: usize,
    skipped: usize,
    queued: usize,
    raw_findings: i32,
}

fn summarize_graph_runs(runs: &[ReviewAuditRun]) -> GraphStatusCounts {
    let mut counts = GraphStatusCounts {
        total: runs.len(),
        ..Default::default()
    };
    for run in runs {
        match run.status {
            pb::AuditRunStatus::Completed => counts.completed += 1,
            pb::AuditRunStatus::Running => counts.running += 1,
            pb::AuditRunStatus::Failed => counts.failed += 1,
            pb::AuditRunStatus::Skipped => counts.skipped += 1,
            pb::AuditRunStatus::Queued => counts.queued += 1,
            pb::AuditRunStatus::Cancelled | pb::AuditRunStatus::Unspecified => {}
        }
        if matches!(run.node_kind.as_str(), "reviewer" | "specialist" | "") {
            counts.raw_findings += run.raw_finding_count.max(0);
        }
    }
    counts
}

pub(super) fn format_model_effort_badge(
    node_kind: &str,
    model: &str,
    effort: &str,
) -> Option<String> {
    let raw_model = model.trim();
    let short_model = raw_model
        .strip_prefix("gemini-4-")
        .or_else(|| raw_model.strip_prefix("gemini-"))
        .unwrap_or(raw_model);
    let effort = effort.trim();
    if short_model.is_empty() && effort.is_empty() {
        return (node_kind == "gate").then(|| "deterministic".to_string());
    }
    if short_model.is_empty() {
        return Some(effort.to_string());
    }
    if effort.is_empty() {
        return Some(short_model.to_string());
    }
    let lower_model = short_model.to_ascii_lowercase();
    let lower_effort = effort.to_ascii_lowercase();
    if lower_model.ends_with(&format!("-{lower_effort}"))
        || lower_model.ends_with(&format!(" {lower_effort}"))
        || lower_model == lower_effort
    {
        return Some(short_model.to_string());
    }
    Some(format!("{short_model} {effort}"))
}

fn node_role_icon(run: &ReviewAuditRun) -> IconName {
    match run.node_kind.as_str() {
        "gate" => IconName::Funnel,
        "planner" => IconName::Sparkles,
        "synthesizer" => IconName::Layers,
        "reviewer" => IconName::Terminal,
        "specialist" => match short_node_badge_label(run.effective_node_key()) {
            "correctness-security" => IconName::ShieldAlert,
            "standards-simplification" => IconName::WandSparkles,
            "tests-verification" => IconName::FlaskConical,
            "performance-systems" => IconName::Gauge,
            "infra-ops" => IconName::Wrench,
            _ => IconName::Bot,
        },
        _ => IconName::Bot,
    }
}

fn node_status_note(run: &ReviewAuditRun) -> Option<&str> {
    match run.status {
        pb::AuditRunStatus::Skipped => {
            let note = run.skip_reason.trim();
            (!note.is_empty()).then_some(note)
        }
        pb::AuditRunStatus::Failed => {
            let note = run.error_message.trim();
            (!note.is_empty()).then_some(note)
        }
        pb::AuditRunStatus::Running => {
            let note = run.stage_message.trim();
            (!note.is_empty()).then_some(note)
        }
        _ => None,
    }
}

fn measure_graph_node_size(run: &ReviewAuditRun, show_retry: bool) -> DiagramBoxSizing {
    let mut height = GRAPH_NODE_BASE_HEIGHT;
    if node_status_note(run).is_some() {
        height += GRAPH_NODE_NOTE_HEIGHT;
    }
    if show_retry {
        height += GRAPH_NODE_RETRY_HEIGHT;
    }
    DiagramBoxSizing {
        width: GRAPH_NODE_WIDTH,
        height,
    }
}

fn build_review_graph_diagram(audit_detail: &ReviewAuditDetail) -> ReviewDiagram {
    let nodes = audit_detail
        .runs
        .iter()
        .map(|run| ReviewDiagramNode {
            id: run.effective_node_key().to_string(),
            group: String::new(),
            label: run.display_label().to_string(),
            detail: String::new(),
            role: run.node_kind.clone(),
            references: Vec::new(),
        })
        .collect();
    let edges = audit_detail
        .audit
        .graph_edges
        .iter()
        .map(|edge| ReviewDiagramEdge {
            from: edge.from_node.clone(),
            to: edge.to_node.clone(),
            label: edge.label.clone(),
            style: edge.style.clone(),
        })
        .collect();
    ReviewDiagram {
        title: String::new(),
        subtitle: String::new(),
        direction: "lr".to_string(),
        groups: Vec::new(),
        nodes,
        edges,
    }
}

fn audit_mode_label(audit_detail: &ReviewAuditDetail) -> String {
    match audit_detail.audit.mode {
        pb::AuditMode::Delta if audit_detail.audit.base_revision > 0 => {
            format!("Delta from r{}", audit_detail.audit.base_revision)
        }
        pb::AuditMode::Delta => "Delta audit".to_string(),
        pb::AuditMode::Full | pb::AuditMode::Unspecified => "Full audit".to_string(),
    }
}

impl ReviewDetailView {
    pub(super) fn render_graph_tab(
        &self,
        detail: &ReviewDetail,
        palette: ThemePalette,
        _window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(audit_detail) = self.revision_audit(detail) else {
            return div()
                .id("review-graph-empty-scroll")
                .flex_1()
                .min_w_0()
                .min_h_0()
                .overflow_x_hidden()
                .overflow_y_scroll()
                .restrict_scroll_to_axis()
                .p(px(Metrics::PAGE_EDGE))
                .child(surface_card(palette).child(empty_state(
                    IconName::GitGraph,
                    "No review graph yet",
                    "Use Run full audit or Re-check delta in the header strip.",
                    None,
                    palette,
                )))
                .into_any_element();
        };

        let audit = &audit_detail.audit;
        let counts = summarize_graph_runs(&audit_detail.runs);
        let audit_st = audit_status_style(audit.status, palette);
        let can_retry = matches!(
            audit.status,
            pb::AuditStatus::AwaitingTriage
                | pb::AuditStatus::AwaitingHuman
                | pb::AuditStatus::Failed
        );
        let is_archived = detail.review.status == pb::ReviewStatus::Archived;
        let now = now_unix_secs();

        let mut summary_badges = h_flex()
            .w_full()
            .min_w_0()
            .flex_wrap()
            .items_center()
            .gap(px(8.))
            .child(neutral_badge(audit_mode_label(audit_detail), palette))
            .child(tone_badge(
                format!("Audit (r{}): {}", audit.revision, audit_st.label),
                audit_st.into(),
            ))
            .child(neutral_badge(
                format!("{}/{} completed", counts.completed, counts.total),
                palette,
            ));
        if counts.running > 0 {
            summary_badges = summary_badges.child(tone_badge(
                format!("{} running", counts.running),
                palette.ai_tone(),
            ));
        }
        if counts.queued > 0 {
            summary_badges = summary_badges.child(tone_badge(
                format!("{} queued", counts.queued),
                palette.info_tone(),
            ));
        }
        if counts.failed > 0 {
            summary_badges = summary_badges.child(tone_badge(
                format!("{} failed", counts.failed),
                palette.danger_tone(),
            ));
        }
        if counts.skipped > 0 {
            summary_badges = summary_badges.child(neutral_badge(
                format!("{} skipped", counts.skipped),
                palette,
            ));
        }
        if counts.raw_findings > 0 {
            summary_badges = summary_badges.child(neutral_badge(
                format!("{} raw findings", counts.raw_findings),
                palette,
            ));
        }

        let mut summary_body = v_flex()
            .w_full()
            .min_w_0()
            .p(px(14.))
            .gap(px(8.))
            .child(summary_badges);
        if audit.graph_edges.is_empty() {
            summary_body = summary_body.child(
                div()
                    .text_size(px(Metrics::TYPE_DESC))
                    .text_color(palette.fg_muted)
                    .child("Legacy audit without graph edges. Showing recorded reviewer runs."),
            );
        }

        let diagram = build_review_graph_diagram(audit_detail);
        let sizes: Vec<DiagramBoxSizing> = audit_detail
            .runs
            .iter()
            .map(|run| {
                let show_retry = can_retry
                    && run.status == pb::AuditRunStatus::Failed
                    && run.is_retryable_node();
                measure_graph_node_size(run, show_retry)
            })
            .collect();
        let layout = build_diagram_layout_with_sizes(&diagram, &sizes);

        let runs_by_key: HashMap<&str, &ReviewAuditRun> = audit_detail
            .runs
            .iter()
            .map(|run| (run.effective_node_key(), run))
            .collect();

        let view = cx.entity();
        let layout_for_paint = layout.clone();
        let edge_canvas = canvas(
            |_, _, _| (),
            move |bounds, (), window, _| {
                paint_diagram_edges(bounds, &layout_for_paint, palette, window)
            },
        )
        .absolute()
        .inset_0()
        .w(px(layout.width))
        .h(px(layout.height));

        let edge_label_prefix: SharedString = format!("graph-edge-label-{}", audit.id).into();
        let max_label_top = (layout.height - 24.0).max(2.0);
        let edge_labels = layout.edges.iter().enumerate().filter_map(|(idx, edge)| {
            let text = edge.label_rows.first()?.clone();
            let rect = compute_edge_label_rect(&layout, edge);
            Some(
                div()
                    .id((edge_label_prefix.clone(), idx))
                    .absolute()
                    .left(px(rect.left))
                    .top(px((edge.label_y - 10.0).clamp(2.0, max_label_top)))
                    .w(px(rect.width))
                    .flex()
                    .justify_center()
                    .child(
                        div()
                            .px(px(5.))
                            .py(px(1.))
                            .rounded(px(Metrics::RADIUS_SM))
                            .bg(palette.surface)
                            .border_1()
                            .border_color(palette.border)
                            .text_size(px(Metrics::TYPE_META))
                            .text_color(palette.fg_muted)
                            .truncate()
                            .child(text),
                    ),
            )
        });

        let node_cards = layout.nodes.iter().filter_map(|node_box| {
            let run = *runs_by_key.get(node_box.id.as_str())?;
            let run_key = run.effective_node_key().to_string();
            let run_label = run.display_label().to_string();
            let run_st = audit_run_status_style(run.status, palette);
            let show_retry =
                can_retry && run.status == pb::AuditRunStatus::Failed && run.is_retryable_node();
            let can_filter = run.can_filter_findings();
            let model_badge =
                format_model_effort_badge(&run.node_kind, &run.model, &run.reasoning_effort);
            let elapsed = format_elapsed_duration(run.started_at, run.finished_at, run.status, now);
            let note = node_status_note(run).map(str::to_string);
            let show_raw_count = matches!(run.node_kind.as_str(), "reviewer" | "specialist" | "")
                || run.raw_finding_count > 0;
            let skill_count = run.assigned_skills.len();
            let skills_tooltip = if skill_count > 0 {
                Some(run.assigned_skills.join(", "))
            } else {
                None
            };

            let (bg, border, is_running, is_skipped) = match run.status {
                pb::AuditRunStatus::Running => (palette.ai_bg, palette.ai, true, false),
                pb::AuditRunStatus::Failed => {
                    (palette.danger_bg, palette.danger_border, false, false)
                }
                pb::AuditRunStatus::Skipped => (palette.surface_2, palette.border, false, true),
                pb::AuditRunStatus::Completed => (palette.surface, palette.ok_border, false, false),
                pb::AuditRunStatus::Queued
                | pb::AuditRunStatus::Cancelled
                | pb::AuditRunStatus::Unspecified => {
                    (palette.surface, palette.border, false, false)
                }
            };

            let icon_color = match run.status {
                pb::AuditRunStatus::Running => palette.ai,
                pb::AuditRunStatus::Failed => palette.danger,
                pb::AuditRunStatus::Completed => palette.ok,
                _ => palette.fg_muted,
            };

            let mut status_pill = tone_badge(run_st.label, run_st.into());
            if is_running {
                status_pill = h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap(px(4.))
                    .px(px(6.))
                    .py(px(1.))
                    .rounded(px(Metrics::RADIUS_SM))
                    .bg(palette.ai_bg)
                    .border_1()
                    .border_color(palette.ai_border)
                    .child(
                        div()
                            .w(px(6.))
                            .h(px(6.))
                            .rounded_full()
                            .bg(palette.ai)
                            .flex_shrink_0(),
                    )
                    .child(
                        div()
                            .text_size(px(Metrics::TYPE_META))
                            .text_color(palette.ai)
                            .child(run_st.label),
                    );
            }

            let mut metrics = h_flex()
                .w_full()
                .min_w_0()
                .items_center()
                .flex_wrap()
                .gap(px(8.))
                .text_size(px(Metrics::TYPE_META))
                .text_color(palette.fg_muted);
            if let Some(dur) = elapsed {
                metrics = metrics.child(
                    h_flex()
                        .items_center()
                        .gap(px(3.))
                        .child(lucide_icon(IconName::Clock, px(11.), palette.fg_subtle))
                        .child(dur),
                );
            }
            if let Some(tip) = skills_tooltip {
                let label = if skill_count == 1 {
                    "1 skill".to_string()
                } else {
                    format!("{skill_count} skills")
                };
                metrics = metrics.child(
                    div()
                        .id(SharedString::from(format!("graph-node-skills-{run_key}")))
                        .child(label)
                        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx)),
                );
            }
            if show_raw_count {
                metrics = metrics.child(format!("{} raw", run.raw_finding_count.max(0)));
            }

            let mut card = div()
                .id(SharedString::from(format!("graph-node-{run_key}")))
                .absolute()
                .left(px(node_box.x))
                .top(px(node_box.y))
                .w(px(node_box.w))
                .h(px(node_box.h))
                .px(px(12.))
                .py(px(10.))
                .rounded(px(Metrics::RADIUS_LG))
                .bg(bg)
                .when(is_running, |el| el.border_2().border_color(border))
                .when(!is_running, |el| el.border_1().border_color(border))
                .when(is_skipped, |el| el.opacity(0.75))
                .flex()
                .flex_col()
                .justify_between()
                .gap(px(6.))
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
                                .min_w_0()
                                .items_center()
                                .gap(px(6.))
                                .child(lucide_icon(node_role_icon(run), px(14.), icon_color))
                                .child(
                                    div()
                                        .min_w_0()
                                        .text_size(px(Metrics::TYPE_DESC))
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(palette.fg)
                                        .truncate()
                                        .child(run_label.clone()),
                                ),
                        )
                        .child(status_pill),
                )
                .when_some(model_badge, |el, text| {
                    el.child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .child(neutral_badge(text, palette)),
                    )
                })
                .child(metrics)
                .when_some(note, |el, text| {
                    let color = if run.status == pb::AuditRunStatus::Failed {
                        palette.danger
                    } else {
                        palette.fg_muted
                    };
                    let tip = text.clone();
                    el.child(
                        div()
                            .id(SharedString::from(format!("graph-node-note-{run_key}")))
                            .w_full()
                            .min_w_0()
                            .text_size(px(Metrics::TYPE_META))
                            .text_color(color)
                            .truncate()
                            .child(text)
                            .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx)),
                    )
                });

            if show_retry {
                let aid = audit.id.clone();
                let retry_key = run_key.clone();
                let retry_reviewer = run.reviewer.clone();
                let view = view.clone();
                card = card.child(h_flex().w_full().justify_end().child(action_button(
                    ActionButtonSpec {
                        id: SharedString::from(format!("graph-retry-run-{run_key}")),
                        label: Some("Retry".into()),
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
                                retry_key.clone(),
                                retry_reviewer.clone(),
                                window,
                                cx,
                            );
                        });
                    },
                )));
            }

            if can_filter {
                let filter_key = run_key;
                let tip = format!("View findings from {run_label}");
                let view = view.clone();
                card = card
                    .cursor_pointer()
                    .hover(move |s| s.border_color(palette.border_strong))
                    .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                    .on_click(move |_, window, cx| {
                        view.update(cx, |this, cx| {
                            this.open_findings_for_node(filter_key.clone(), window, cx);
                        });
                    });
            }

            Some(card)
        });

        let graph_canvas = if audit_detail.runs.is_empty() {
            empty_state(
                IconName::GitGraph,
                "No graph nodes recorded",
                "This audit has not scheduled any nodes yet.",
                None,
                palette,
            )
            .into_any_element()
        } else {
            DiagramScrollViewport {
                id: SharedString::from(format!("review-graph-canvas-{}", audit.id)),
                content: div()
                    .relative()
                    .flex_shrink_0()
                    .w(px(layout.width))
                    .min_w(px(layout.width))
                    .h(px(layout.height))
                    .child(edge_canvas)
                    .children(node_cards)
                    .children(edge_labels)
                    .into_any_element(),
                palette,
                inner_pad: 0.0,
            }
            .into_any_element()
        };

        let content = v_flex()
            .w_full()
            .min_w_0()
            .gap(px(12.))
            .child(surface_card(palette).child(summary_body))
            .child(
                surface_card(palette).child(
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .p(px(14.))
                        .gap(px(10.))
                        .child(graph_canvas),
                ),
            );

        div()
            .relative()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .child(
                div()
                    .id("review-graph-scroll")
                    .track_scroll(&self.graph_scroll_handle)
                    .size_full()
                    .overflow_x_hidden()
                    .overflow_y_scroll()
                    .restrict_scroll_to_axis()
                    .p(px(Metrics::PAGE_EDGE))
                    .child(content),
            )
            .child(Scrollbar::vertical(&self.graph_scroll_handle))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_effort_badge_formatting_table() {
        struct Case {
            name: &'static str,
            node_kind: &'static str,
            model: &'static str,
            effort: &'static str,
            expected: Option<&'static str>,
        }

        let cases = [
            Case {
                name: "gemini 4 neon high strips prefix without duplicating effort",
                node_kind: "planner",
                model: "gemini-4-neon-high",
                effort: "high",
                expected: Some("neon-high"),
            },
            Case {
                name: "gemini helium medium strips prefix",
                node_kind: "specialist",
                model: "gemini-helium-medium",
                effort: "medium",
                expected: Some("helium-medium"),
            },
            Case {
                name: "codex model appends ultra effort",
                node_kind: "reviewer",
                model: "gpt-6.3-astra",
                effort: "ultra",
                expected: Some("gpt-6.3-astra ultra"),
            },
            Case {
                name: "gate with empty model shows deterministic",
                node_kind: "gate",
                model: "",
                effort: "",
                expected: Some("deterministic"),
            },
            Case {
                name: "non-gate with empty model returns none",
                node_kind: "reviewer",
                model: "",
                effort: "",
                expected: None,
            },
        ];

        for case in cases {
            assert_eq!(
                format_model_effort_badge(case.node_kind, case.model, case.effort).as_deref(),
                case.expected,
                "{}",
                case.name
            );
        }
    }

    #[test]
    fn summarize_runs_and_measure_node_size_table() {
        let runs = vec![
            ReviewAuditRun {
                node_kind: "gate".to_string(),
                status: pb::AuditRunStatus::Completed,
                raw_finding_count: 99,
                ..Default::default()
            },
            ReviewAuditRun {
                node_kind: "reviewer".to_string(),
                status: pb::AuditRunStatus::Completed,
                raw_finding_count: 2,
                ..Default::default()
            },
            ReviewAuditRun {
                node_kind: "specialist".to_string(),
                status: pb::AuditRunStatus::Running,
                raw_finding_count: 1,
                ..Default::default()
            },
            ReviewAuditRun {
                node_kind: "specialist".to_string(),
                status: pb::AuditRunStatus::Skipped,
                skip_reason: "no infra files".to_string(),
                ..Default::default()
            },
            ReviewAuditRun {
                node_kind: "synthesizer".to_string(),
                status: pb::AuditRunStatus::Failed,
                error_message: "timeout".to_string(),
                ..Default::default()
            },
        ];

        let summary = summarize_graph_runs(&runs);
        assert_eq!(
            summary,
            GraphStatusCounts {
                total: 5,
                completed: 2,
                running: 1,
                failed: 1,
                skipped: 1,
                queued: 0,
                raw_findings: 3,
            }
        );

        assert_eq!(
            measure_graph_node_size(&runs[0], false).height,
            GRAPH_NODE_BASE_HEIGHT
        );
        assert_eq!(
            measure_graph_node_size(&runs[3], false).height,
            GRAPH_NODE_BASE_HEIGHT + GRAPH_NODE_NOTE_HEIGHT
        );
        assert_eq!(
            measure_graph_node_size(&runs[4], true).height,
            GRAPH_NODE_BASE_HEIGHT + GRAPH_NODE_NOTE_HEIGHT + GRAPH_NODE_RETRY_HEIGHT
        );
    }

    #[test]
    fn shared_badge_label_and_duration_helpers_table() {
        assert_eq!(short_node_badge_label("codex:full"), "codex");
        assert_eq!(short_node_badge_label("agy:general"), "agy");
        assert_eq!(
            short_node_badge_label("agy:correctness-security"),
            "correctness-security"
        );
        assert_eq!(short_node_badge_label("planner"), "planner");

        assert_eq!(
            format_elapsed_duration(None, None, pb::AuditRunStatus::Queued, 100),
            None
        );
        assert_eq!(
            format_elapsed_duration(Some(100), Some(100), pb::AuditRunStatus::Completed, 200)
                .as_deref(),
            Some("<1s")
        );
        assert_eq!(
            format_elapsed_duration(Some(100), None, pb::AuditRunStatus::Running, 100).as_deref(),
            Some("0s")
        );
        assert_eq!(
            format_elapsed_duration(Some(100), Some(142), pb::AuditRunStatus::Completed, 200)
                .as_deref(),
            Some("42s")
        );
        assert_eq!(
            format_elapsed_duration(Some(100), Some(225), pb::AuditRunStatus::Completed, 300)
                .as_deref(),
            Some("2m 05s")
        );
        assert_eq!(
            format_elapsed_duration(Some(0), Some(3720), pb::AuditRunStatus::Completed, 4000)
                .as_deref(),
            Some("1h 02m")
        );
        assert_eq!(
            format_elapsed_duration(Some(200), Some(100), pb::AuditRunStatus::Failed, 250)
                .as_deref(),
            Some("<1s")
        );
    }
}
