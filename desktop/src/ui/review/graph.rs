use std::collections::HashMap;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, Context, Hsla, InteractiveElement as _, IntoElement as _, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window, div, px,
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
    DiagramBoxSizing, build_diagram_canvas_shell, build_diagram_layout_with_sizes,
    diagram_scroll_viewport,
};

const GRAPH_NODE_WIDTH: f32 = 268.0;
const GRAPH_NODE_BASE_HEIGHT: f32 = 102.0;
const GRAPH_NODE_NOTE_HEIGHT: f32 = 22.0;
const GRAPH_NODE_RETRY_HEIGHT: f32 = 30.0;

struct NodeCardColors {
    bg: Hsla,
    border: Hsla,
}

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

fn graph_node_order_rank(run: &ReviewAuditRun) -> u8 {
    match run.node_kind.as_str() {
        "gate" => 0,
        "planner" => 1,
        "specialist" => 2,
        "reviewer" => 3,
        "synthesizer" => 4,
        _ => 5,
    }
}

fn ordered_graph_runs(runs: &[ReviewAuditRun]) -> Vec<&ReviewAuditRun> {
    let mut ordered: Vec<&ReviewAuditRun> = runs.iter().collect();
    ordered.sort_by_key(|run| graph_node_order_rank(run));
    ordered
}

fn effective_raw_finding_count(run: &ReviewAuditRun, audit_detail: &ReviewAuditDetail) -> i32 {
    if audit_detail.audit.graph_edges.is_empty() && run.raw_finding_count == 0 {
        let key = run.effective_node_key();
        return audit_detail
            .findings
            .iter()
            .filter(|finding| finding.effective_node_key() == key)
            .count() as i32;
    }
    run.raw_finding_count.max(0)
}

fn summarize_graph_runs(audit_detail: &ReviewAuditDetail) -> GraphStatusCounts {
    let mut counts = GraphStatusCounts {
        total: audit_detail.runs.len(),
        ..Default::default()
    };
    for run in &audit_detail.runs {
        match run.status {
            pb::AuditRunStatus::Completed => counts.completed += 1,
            pb::AuditRunStatus::Running => counts.running += 1,
            pb::AuditRunStatus::Failed => counts.failed += 1,
            pb::AuditRunStatus::Skipped => counts.skipped += 1,
            pb::AuditRunStatus::Queued => counts.queued += 1,
            pb::AuditRunStatus::Cancelled | pb::AuditRunStatus::Unspecified => {}
        }
        if matches!(run.node_kind.as_str(), "reviewer" | "specialist" | "") {
            counts.raw_findings += effective_raw_finding_count(run, audit_detail);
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

fn build_review_graph_diagram(
    ordered_runs: &[&ReviewAuditRun],
    audit_detail: &ReviewAuditDetail,
) -> ReviewDiagram {
    let nodes = ordered_runs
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
        let counts = summarize_graph_runs(audit_detail);
        let audit_st = audit_status_style(audit.status, palette);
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

        let ordered_runs = ordered_graph_runs(&audit_detail.runs);
        let diagram = build_review_graph_diagram(&ordered_runs, audit_detail);
        let sizes: Vec<DiagramBoxSizing> = ordered_runs
            .iter()
            .map(|run| measure_graph_node_size(run, run.can_retry_in_audit(audit.status)))
            .collect();
        let layout = build_diagram_layout_with_sizes(&diagram, &sizes);

        let runs_by_key: HashMap<&str, &ReviewAuditRun> = ordered_runs
            .iter()
            .map(|run| (run.effective_node_key(), *run))
            .collect();

        let view = cx.entity();
        let node_cards: Vec<AnyElement> = layout
            .nodes
            .iter()
            .filter_map(|node_box| {
                let run = *runs_by_key.get(node_box.id.as_str())?;
                let run_key = run.effective_node_key().to_string();
                let node_selector = format!("graph-node-{run_key}");
                let retry_selector = format!("graph-retry-run-{run_key}");
                let run_label = run.display_label().to_string();
                let run_st = audit_run_status_style(run.status, palette);
                let show_retry = run.can_retry_in_audit(audit.status);
                let can_filter = run.can_filter_findings();
                let model_badge =
                    format_model_effort_badge(&run.node_kind, &run.model, &run.reasoning_effort);
                let elapsed =
                    format_elapsed_duration(run.started_at, run.finished_at, run.status, now);
                let note = node_status_note(run).map(str::to_string);
                let raw_count = effective_raw_finding_count(run, audit_detail);
                let show_raw_count =
                    matches!(run.node_kind.as_str(), "reviewer" | "specialist" | "")
                        || raw_count > 0;
                let skill_count = run.assigned_skills.len();
                let skills_tooltip = if skill_count > 0 {
                    Some(run.assigned_skills.join(", "))
                } else {
                    None
                };

                let is_running = run.status == pb::AuditRunStatus::Running;
                let is_skipped = run.status == pb::AuditRunStatus::Skipped;
                let colors = match run.status {
                    pb::AuditRunStatus::Running => NodeCardColors {
                        bg: palette.ai_bg,
                        border: palette.ai,
                    },
                    pb::AuditRunStatus::Failed => NodeCardColors {
                        bg: palette.danger_bg,
                        border: palette.danger_border,
                    },
                    pb::AuditRunStatus::Skipped => NodeCardColors {
                        bg: palette.surface_2,
                        border: palette.border,
                    },
                    pb::AuditRunStatus::Completed => NodeCardColors {
                        bg: palette.surface,
                        border: palette.ok_border,
                    },
                    pb::AuditRunStatus::Queued
                    | pb::AuditRunStatus::Cancelled
                    | pb::AuditRunStatus::Unspecified => NodeCardColors {
                        bg: palette.surface,
                        border: palette.border,
                    },
                };

                let icon_color = match run.status {
                    pb::AuditRunStatus::Running => palette.ai,
                    pb::AuditRunStatus::Failed => palette.danger,
                    pb::AuditRunStatus::Completed => palette.ok,
                    _ => palette.fg_muted,
                };

                let status_pill = if is_running {
                    h_flex()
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
                        )
                } else {
                    tone_badge(run_st.label, run_st.into())
                };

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
                    metrics = metrics.child(format!("{raw_count} raw"));
                }

                let mut card = div()
                    .id(SharedString::from(node_selector.clone()))
                    .debug_selector(move || node_selector)
                    .absolute()
                    .left(px(node_box.x))
                    .top(px(node_box.y))
                    .w(px(node_box.w))
                    .h(px(node_box.h))
                    .px(px(12.))
                    .py(px(10.))
                    .rounded(px(Metrics::RADIUS_LG))
                    .bg(colors.bg)
                    .when(is_running, |el| el.border_2().border_color(colors.border))
                    .when(!is_running, |el| el.border_1().border_color(colors.border))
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
                                .tooltip(move |window, cx| {
                                    Tooltip::new(tip.clone()).build(window, cx)
                                }),
                        )
                    });

                if show_retry {
                    let aid = audit.id.clone();
                    let retry_key = run_key.clone();
                    let retry_reviewer = run.reviewer.clone();
                    let retry_id = SharedString::from(retry_selector.clone());
                    let view = view.clone();
                    card = card.child(
                        h_flex().w_full().justify_end().child(
                            div()
                                .debug_selector(move || retry_selector)
                                .child(action_button(
                                    ActionButtonSpec {
                                        id: retry_id,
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
                                )),
                        ),
                    );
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

                Some(card.into_any_element())
            })
            .collect();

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
            let canvas_shell = build_diagram_canvas_shell(
                &layout,
                &format!("graph-{}", audit.id),
                palette,
                node_cards,
            );
            diagram_scroll_viewport(
                SharedString::from(format!("review-graph-canvas-{}", audit.id)),
                canvas_shell,
                self.graph_canvas_scroll_handle.clone(),
                palette,
                0.0,
            )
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
    use crate::api::{ReviewAudit, ReviewFinding, ReviewGraphEdge};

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
                name: "gemini helium xhigh strips prefix without duplicating effort",
                node_kind: "specialist",
                model: "gemini-helium-xhigh",
                effort: "xhigh",
                expected: Some("helium-xhigh"),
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
                name: "model only trims whitespace",
                node_kind: "specialist",
                model: " gemini-helium-high ",
                effort: "  ",
                expected: Some("helium-high"),
            },
            Case {
                name: "effort only returns trimmed effort",
                node_kind: "reviewer",
                model: "   ",
                effort: " ultra ",
                expected: Some("ultra"),
            },
            Case {
                name: "case insensitive effort suffix is not duplicated",
                node_kind: "planner",
                model: "gemini-4-neon-HIGH",
                effort: "high",
                expected: Some("neon-HIGH"),
            },
            Case {
                name: "gate with empty or whitespace model shows deterministic",
                node_kind: "gate",
                model: "  ",
                effort: "",
                expected: Some("deterministic"),
            },
            Case {
                name: "non-gate with whitespace model returns none",
                node_kind: "reviewer",
                model: " ",
                effort: " ",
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
    fn summarize_graph_runs_and_legacy_raw_counts_table() {
        struct Case {
            name: &'static str,
            audit: ReviewAuditDetail,
            expected: GraphStatusCounts,
        }

        let cases = [
            Case {
                name: "standard graph counts all statuses and ignores gate and negative raw counts",
                audit: ReviewAuditDetail {
                    audit: ReviewAudit {
                        graph_edges: vec![ReviewGraphEdge {
                            from_node: "gate".to_string(),
                            to_node: "planner".to_string(),
                            ..Default::default()
                        }],
                        ..Default::default()
                    },
                    runs: vec![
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
                            raw_finding_count: -4,
                            ..Default::default()
                        },
                        ReviewAuditRun {
                            node_kind: "specialist".to_string(),
                            status: pb::AuditRunStatus::Skipped,
                            ..Default::default()
                        },
                        ReviewAuditRun {
                            node_kind: "synthesizer".to_string(),
                            status: pb::AuditRunStatus::Failed,
                            ..Default::default()
                        },
                        ReviewAuditRun {
                            node_kind: "specialist".to_string(),
                            status: pb::AuditRunStatus::Queued,
                            ..Default::default()
                        },
                        ReviewAuditRun {
                            node_kind: "".to_string(),
                            status: pb::AuditRunStatus::Cancelled,
                            raw_finding_count: 1,
                            ..Default::default()
                        },
                        ReviewAuditRun {
                            node_kind: "specialist".to_string(),
                            status: pb::AuditRunStatus::Unspecified,
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                },
                expected: GraphStatusCounts {
                    total: 8,
                    completed: 2,
                    running: 1,
                    failed: 1,
                    skipped: 1,
                    queued: 1,
                    raw_findings: 3,
                },
            },
            Case {
                name: "legacy empty-edge audit derives raw count from stored findings including dismissed and duplicates",
                audit: ReviewAuditDetail {
                    runs: vec![ReviewAuditRun {
                        reviewer: "codex".to_string(),
                        node_kind: "".to_string(),
                        status: pb::AuditRunStatus::Completed,
                        raw_finding_count: 0,
                        ..Default::default()
                    }],
                    findings: vec![
                        ReviewFinding {
                            id: 1,
                            reviewer: "codex".to_string(),
                            triage_status: pb::FindingTriageStatus::Confirmed,
                            ..Default::default()
                        },
                        ReviewFinding {
                            id: 2,
                            reviewer: "codex".to_string(),
                            triage_status: pb::FindingTriageStatus::Dismissed,
                            duplicate_of_id: Some(1),
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                },
                expected: GraphStatusCounts {
                    total: 1,
                    completed: 1,
                    raw_findings: 2,
                    ..Default::default()
                },
            },
        ];

        for case in cases {
            assert_eq!(
                summarize_graph_runs(&case.audit),
                case.expected,
                "{}",
                case.name
            );
        }
    }

    #[test]
    fn node_status_note_and_measure_size_table() {
        struct Case {
            name: &'static str,
            status: pb::AuditRunStatus,
            skip_reason: &'static str,
            error_message: &'static str,
            stage_message: &'static str,
            show_retry: bool,
            expected_note: Option<&'static str>,
            expected_height: f32,
        }

        let cases = [
            Case {
                name: "completed ignores stale messages",
                status: pb::AuditRunStatus::Completed,
                skip_reason: "old skip",
                error_message: "old error",
                stage_message: "old stage",
                show_retry: false,
                expected_note: None,
                expected_height: GRAPH_NODE_BASE_HEIGHT,
            },
            Case {
                name: "skipped trims skip_reason",
                status: pb::AuditRunStatus::Skipped,
                skip_reason: " no infra files ",
                error_message: "",
                stage_message: "",
                show_retry: false,
                expected_note: Some("no infra files"),
                expected_height: GRAPH_NODE_BASE_HEIGHT + GRAPH_NODE_NOTE_HEIGHT,
            },
            Case {
                name: "whitespace skip_reason yields none",
                status: pb::AuditRunStatus::Skipped,
                skip_reason: "   ",
                error_message: "",
                stage_message: "",
                show_retry: false,
                expected_note: None,
                expected_height: GRAPH_NODE_BASE_HEIGHT,
            },
            Case {
                name: "running shows stage_message",
                status: pb::AuditRunStatus::Running,
                skip_reason: "",
                error_message: "",
                stage_message: "Checking lock order",
                show_retry: false,
                expected_note: Some("Checking lock order"),
                expected_height: GRAPH_NODE_BASE_HEIGHT + GRAPH_NODE_NOTE_HEIGHT,
            },
            Case {
                name: "failed with error and retry expands height",
                status: pb::AuditRunStatus::Failed,
                skip_reason: "",
                error_message: "timeout",
                stage_message: "",
                show_retry: true,
                expected_note: Some("timeout"),
                expected_height: GRAPH_NODE_BASE_HEIGHT
                    + GRAPH_NODE_NOTE_HEIGHT
                    + GRAPH_NODE_RETRY_HEIGHT,
            },
        ];

        for case in cases {
            let run = ReviewAuditRun {
                status: case.status,
                skip_reason: case.skip_reason.to_string(),
                error_message: case.error_message.to_string(),
                stage_message: case.stage_message.to_string(),
                ..Default::default()
            };
            assert_eq!(node_status_note(&run), case.expected_note, "{}", case.name);
            assert_eq!(
                measure_graph_node_size(&run, case.show_retry).height,
                case.expected_height,
                "{}",
                case.name
            );
        }
    }

    #[test]
    fn ordered_graph_runs_places_planner_above_codex_so_edge_clears_planner() {
        let audit_detail = ReviewAuditDetail {
            audit: ReviewAudit {
                graph_edges: vec![
                    ReviewGraphEdge {
                        from_node: "gate".to_string(),
                        to_node: "planner".to_string(),
                        label: "plan".to_string(),
                        ..Default::default()
                    },
                    ReviewGraphEdge {
                        from_node: "gate".to_string(),
                        to_node: "codex:full".to_string(),
                        label: "full".to_string(),
                        ..Default::default()
                    },
                    ReviewGraphEdge {
                        from_node: "planner".to_string(),
                        to_node: "agy:correctness-security".to_string(),
                        label: "lens".to_string(),
                        ..Default::default()
                    },
                    ReviewGraphEdge {
                        from_node: "planner".to_string(),
                        to_node: "agy:standards-simplification".to_string(),
                        label: "lens".to_string(),
                        ..Default::default()
                    },
                    ReviewGraphEdge {
                        from_node: "planner".to_string(),
                        to_node: "agy:tests-verification".to_string(),
                        label: "lens".to_string(),
                        ..Default::default()
                    },
                    ReviewGraphEdge {
                        from_node: "planner".to_string(),
                        to_node: "agy:performance-systems".to_string(),
                        label: "skipped".to_string(),
                        style: "dashed".to_string(),
                    },
                    ReviewGraphEdge {
                        from_node: "planner".to_string(),
                        to_node: "agy:infra-ops".to_string(),
                        label: "skipped".to_string(),
                        style: "dashed".to_string(),
                    },
                    ReviewGraphEdge {
                        from_node: "agy:correctness-security".to_string(),
                        to_node: "synthesizer".to_string(),
                        label: "raw".to_string(),
                        ..Default::default()
                    },
                    ReviewGraphEdge {
                        from_node: "agy:standards-simplification".to_string(),
                        to_node: "synthesizer".to_string(),
                        label: "raw".to_string(),
                        ..Default::default()
                    },
                    ReviewGraphEdge {
                        from_node: "agy:tests-verification".to_string(),
                        to_node: "synthesizer".to_string(),
                        label: "raw".to_string(),
                        ..Default::default()
                    },
                    ReviewGraphEdge {
                        from_node: "codex:full".to_string(),
                        to_node: "synthesizer".to_string(),
                        label: "raw".to_string(),
                        ..Default::default()
                    },
                ],
                ..Default::default()
            },
            // Server creates Codex before Planner in review_audit_runs ordered by id ASC.
            runs: vec![
                ReviewAuditRun {
                    node_key: "gate".to_string(),
                    node_kind: "gate".to_string(),
                    status: pb::AuditRunStatus::Completed,
                    ..Default::default()
                },
                ReviewAuditRun {
                    node_key: "codex:full".to_string(),
                    node_kind: "reviewer".to_string(),
                    status: pb::AuditRunStatus::Completed,
                    ..Default::default()
                },
                ReviewAuditRun {
                    node_key: "planner".to_string(),
                    node_kind: "planner".to_string(),
                    status: pb::AuditRunStatus::Completed,
                    ..Default::default()
                },
                ReviewAuditRun {
                    node_key: "synthesizer".to_string(),
                    node_kind: "synthesizer".to_string(),
                    status: pb::AuditRunStatus::Completed,
                    ..Default::default()
                },
                ReviewAuditRun {
                    node_key: "agy:correctness-security".to_string(),
                    node_kind: "specialist".to_string(),
                    status: pb::AuditRunStatus::Completed,
                    ..Default::default()
                },
                ReviewAuditRun {
                    node_key: "agy:standards-simplification".to_string(),
                    node_kind: "specialist".to_string(),
                    status: pb::AuditRunStatus::Completed,
                    ..Default::default()
                },
                ReviewAuditRun {
                    node_key: "agy:tests-verification".to_string(),
                    node_kind: "specialist".to_string(),
                    status: pb::AuditRunStatus::Completed,
                    ..Default::default()
                },
                ReviewAuditRun {
                    node_key: "agy:performance-systems".to_string(),
                    node_kind: "specialist".to_string(),
                    status: pb::AuditRunStatus::Skipped,
                    skip_reason: "no perf code".to_string(),
                    ..Default::default()
                },
                ReviewAuditRun {
                    node_key: "agy:infra-ops".to_string(),
                    node_kind: "specialist".to_string(),
                    status: pb::AuditRunStatus::Skipped,
                    skip_reason: "no infra code".to_string(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };

        let ordered = ordered_graph_runs(&audit_detail.runs);
        let diagram = build_review_graph_diagram(&ordered, &audit_detail);
        let sizes: Vec<DiagramBoxSizing> = ordered
            .iter()
            .map(|run| measure_graph_node_size(run, false))
            .collect();
        let layout = build_diagram_layout_with_sizes(&diagram, &sizes);
        let planner = layout
            .nodes
            .iter()
            .find(|n| n.id == "planner")
            .expect("planner");
        let codex = layout
            .nodes
            .iter()
            .find(|n| n.id == "codex:full")
            .expect("codex");
        assert!(
            planner.y < codex.y,
            "planner ({}) must render above codex ({})",
            planner.y,
            codex.y
        );
        let codex_edge = layout
            .edges
            .iter()
            .find(|e| {
                (e.x1 - (codex.x + codex.w / 2.0)).abs() < 1.0
                    && (e.y1 - (codex.y + codex.h)).abs() < 1.0
            })
            .expect("codex->synthesizer bottom arc");
        assert!(
            codex_edge.y1 >= planner.y + planner.h,
            "codex->synthesizer edge must leave below planner"
        );
    }
}
