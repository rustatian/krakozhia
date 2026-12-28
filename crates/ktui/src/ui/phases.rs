use chrono::Utc;
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, List, ListItem, Padding, Paragraph};

use crate::state::{AppState, PhaseListLayout, PhaseNodeView, build_review_phase_list};
use krakozhia_protocol::audit::{ReviewAuditNodeKind, ReviewAuditRunStatus, ReviewAuditStatus};

use super::COMPACT_MAX_WIDTH;
use super::theme::{
    FG_ACCENT, FG_ERROR, FG_MUTED, FG_SUCCESS, FG_TEXT, FG_WARNING, audit_status_badge,
    border_style, focused_border_style, list_scroll_offset, muted_style, render_scrolled_lines,
    render_vertical_scrollbar, run_status_color, sanitize_terminal_text, selected_style,
    single_line_excerpt, truncate_display_width, wrap_styled_lines,
};

enum PhaseDisplayRow<'a> {
    Header {
        label: &'static str,
        done: usize,
        total: usize,
        running: usize,
        failed: usize,
        findings: i32,
    },
    Node {
        node_idx: usize,
        node: &'a PhaseNodeView,
    },
}

fn format_elapsed(
    started_at: Option<i64>,
    finished_at: Option<i64>,
    status: ReviewAuditRunStatus,
    now_secs: i64,
) -> Option<String> {
    let start = started_at?;
    let end = match (finished_at, status) {
        (Some(fin), _) => fin,
        (None, ReviewAuditRunStatus::Running) => now_secs,
        (None, _) => return None,
    };
    let secs = end.saturating_sub(start).max(0);
    Some(match secs {
        ..60 => format!("{secs}s"),
        60..3600 => format!("{}m{:02}s", secs / 60, secs % 60),
        _ => format!("{}h{:02}m", secs / 3600, (secs % 3600) / 60),
    })
}

fn node_status_glyph(status: ReviewAuditRunStatus, spinner: char) -> char {
    match status {
        ReviewAuditRunStatus::Running => spinner,
        ReviewAuditRunStatus::Completed => '✓',
        ReviewAuditRunStatus::Failed => '✗',
        ReviewAuditRunStatus::Skipped => '⊘',
        ReviewAuditRunStatus::Queued => '○',
        ReviewAuditRunStatus::Cancelled => '–',
    }
}

fn shows_finding_count(node: &PhaseNodeView) -> bool {
    node.raw_finding_count > 0
        || (node.status == ReviewAuditRunStatus::Completed
            && (node.node_kind.is_reviewer()
                || matches!(
                    node.node_kind,
                    ReviewAuditNodeKind::Deduplicator | ReviewAuditNodeKind::Verifier
                )))
}

fn format_finding_badge(count: i32, compact: bool) -> String {
    match (compact, count) {
        (true, _) => format!("{count}f"),
        (false, 1) => "1 finding".to_string(),
        (false, _) => format!("{count} findings"),
    }
}

pub(super) fn render_phases(frame: &mut Frame<'_>, area: Rect, state: &AppState) {
    if area.width < 8 || area.height < 5 {
        return;
    }

    let selected_height = match area.height {
        18.. => 4,
        12..18 => 3,
        _ => 2,
    };
    let spacing = u16::from(area.height >= 16);
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .spacing(spacing)
        .constraints([
            Constraint::Length(1),
            Constraint::Min(3),
            Constraint::Length(selected_height),
        ])
        .split(area);

    let Some(detail_state) = state.detail.as_ref() else {
        frame.render_widget(
            Paragraph::new("No review loaded.").style(muted_style()),
            chunks[1],
        );
        return;
    };
    let Some(audit) = detail_state
        .detail
        .as_ref()
        .and_then(|d| d.latest_audit.as_ref())
    else {
        frame.render_widget(
            Paragraph::new("No audit yet.").style(muted_style()).block(
                Block::default()
                    .borders(Borders::ALL)
                    .title(" Review Phases "),
            ),
            chunks[1],
        );
        return;
    };

    let layout = build_review_phase_list(audit);
    let audit_error = audit.audit.error_message.trim();
    render_summary_line(
        frame,
        chunks[0],
        audit.audit.status,
        audit_error,
        &layout,
        state,
    );

    let compact = area.width < COMPACT_MAX_WIDTH;
    let list_block = Block::default()
        .borders(Borders::ALL)
        .border_style(focused_border_style())
        .padding(if compact {
            Padding::ZERO
        } else {
            Padding::horizontal(1)
        })
        .title(" Review Phases ");
    let inner = list_block.inner(chunks[1]);

    let now_secs = Utc::now().timestamp();
    let nodes = layout.flattened_nodes();
    if nodes.is_empty() || inner.width < 4 || inner.height == 0 {
        frame.render_widget(list_block, chunks[1]);
        render_selected_bar(frame, chunks[2], None, audit_error, now_secs, compact);
        return;
    }

    let selected_idx = detail_state.selected_phase_node_index.min(nodes.len() - 1);
    let selected_node = nodes[selected_idx];

    let mut display_rows = Vec::with_capacity(layout.phases.len() + layout.total_runs);
    let mut selected_display_idx = 0usize;
    let mut node_idx = 0usize;
    for phase in &layout.phases {
        let mut done = 0usize;
        let mut running = 0usize;
        let mut failed = 0usize;
        let mut findings = 0i32;
        for node in &phase.nodes {
            match node.status {
                ReviewAuditRunStatus::Completed => done += 1,
                ReviewAuditRunStatus::Running => running += 1,
                ReviewAuditRunStatus::Failed => failed += 1,
                ReviewAuditRunStatus::Skipped
                | ReviewAuditRunStatus::Queued
                | ReviewAuditRunStatus::Cancelled => {}
            }
            findings = findings.saturating_add(node.raw_finding_count);
        }
        display_rows.push(PhaseDisplayRow::Header {
            label: phase.label,
            done,
            total: phase.nodes.len(),
            running,
            failed,
            findings,
        });
        for node in &phase.nodes {
            if node_idx == selected_idx {
                selected_display_idx = display_rows.len();
            }
            display_rows.push(PhaseDisplayRow::Node { node_idx, node });
            node_idx += 1;
        }
    }

    let visible_h = usize::from(inner.height);
    let mut scroll = list_scroll_offset(selected_display_idx, visible_h);
    if scroll == selected_display_idx
        && selected_display_idx > 0
        && matches!(
            display_rows[selected_display_idx - 1],
            PhaseDisplayRow::Header { .. }
        )
    {
        scroll -= 1;
    }
    let max_scroll = display_rows.len().saturating_sub(visible_h);
    let spinner = state.anim.spinner_char();
    let items: Vec<ListItem<'_>> = display_rows
        .iter()
        .skip(scroll)
        .take(visible_h)
        .map(|row| match row {
            PhaseDisplayRow::Header {
                label,
                done,
                total,
                running,
                failed,
                findings,
            } => ListItem::new(render_phase_header(
                label,
                *done,
                *total,
                *running,
                *failed,
                *findings,
                inner.width,
            )),
            PhaseDisplayRow::Node { node_idx, node } => {
                let is_selected = *node_idx == selected_idx;
                let line = render_phase_node_row(node, inner.width, spinner, now_secs);
                let style = if is_selected {
                    selected_style()
                } else {
                    Style::default()
                };
                ListItem::new(line).style(style)
            }
        })
        .collect();

    frame.render_widget(List::new(items).block(list_block), chunks[1]);
    render_vertical_scrollbar(frame, chunks[1], scroll, max_scroll);
    render_selected_bar(
        frame,
        chunks[2],
        Some(selected_node),
        audit_error,
        now_secs,
        compact,
    );
}

fn push_bounded_span(
    out: &mut Vec<Span<'static>>,
    used_w: &mut usize,
    max_w: usize,
    span: Span<'static>,
) {
    let w = span.width();
    if *used_w + w <= max_w {
        *used_w += w;
        out.push(span);
    }
}

fn render_summary_line(
    frame: &mut Frame<'_>,
    area: Rect,
    status: ReviewAuditStatus,
    audit_error: &str,
    layout: &PhaseListLayout,
    state: &AppState,
) {
    let badge = audit_status_badge(status);
    let max_w = usize::from(area.width);
    let mut spans = Vec::new();
    let mut used_w = 0usize;

    if area.width >= 72 {
        push_bounded_span(
            &mut spans,
            &mut used_w,
            max_w,
            Span::styled(
                format!(" Audit: {} ", badge.label),
                Style::new().fg(badge.color).add_modifier(Modifier::BOLD),
            ),
        );
        push_bounded_span(
            &mut spans,
            &mut used_w,
            max_w,
            Span::styled(
                format!("done:{} ", layout.completed_runs),
                Style::new().fg(FG_SUCCESS),
            ),
        );
        push_bounded_span(
            &mut spans,
            &mut used_w,
            max_w,
            Span::styled(
                format!(
                    "run:{}{} ",
                    layout.running_runs,
                    if layout.running_runs > 0 {
                        format!(" {}", state.anim.spinner_char())
                    } else {
                        String::new()
                    }
                ),
                Style::new().fg(FG_ACCENT),
            ),
        );
        push_bounded_span(
            &mut spans,
            &mut used_w,
            max_w,
            Span::styled(
                format!("fail:{} ", layout.failed_runs),
                Style::new().fg(FG_ERROR),
            ),
        );
        push_bounded_span(
            &mut spans,
            &mut used_w,
            max_w,
            Span::styled(format!("skip:{} ", layout.skipped_runs), muted_style()),
        );
        push_bounded_span(
            &mut spans,
            &mut used_w,
            max_w,
            Span::styled(
                format!("queue:{} ", layout.queued_runs),
                Style::new().fg(FG_WARNING),
            ),
        );
        if layout.cancelled_runs > 0 {
            push_bounded_span(
                &mut spans,
                &mut used_w,
                max_w,
                Span::styled(format!("cancel:{} ", layout.cancelled_runs), muted_style()),
            );
        }
        push_bounded_span(
            &mut spans,
            &mut used_w,
            max_w,
            Span::styled(
                format!("findings:{} ", layout.raw_findings),
                Style::new().fg(FG_TEXT),
            ),
        );
    } else {
        let head = Span::styled(
            format!("{} ", badge.label),
            Style::new().fg(badge.color).add_modifier(Modifier::BOLD),
        );
        if head.width() <= max_w {
            used_w = head.width();
            spans.push(head);
        } else {
            spans.push(Span::styled(
                truncate_display_width(badge.label, max_w),
                Style::new().fg(badge.color).add_modifier(Modifier::BOLD),
            ));
            used_w = max_w;
        }
        if layout.completed_runs > 0 {
            push_bounded_span(
                &mut spans,
                &mut used_w,
                max_w,
                Span::styled(
                    format!("done:{} ", layout.completed_runs),
                    Style::new().fg(FG_SUCCESS),
                ),
            );
        }
        if layout.running_runs > 0 {
            push_bounded_span(
                &mut spans,
                &mut used_w,
                max_w,
                Span::styled(
                    format!("run:{}{} ", layout.running_runs, state.anim.spinner_char()),
                    Style::new().fg(FG_ACCENT),
                ),
            );
        }
        if layout.failed_runs > 0 {
            push_bounded_span(
                &mut spans,
                &mut used_w,
                max_w,
                Span::styled(
                    format!("fail:{} ", layout.failed_runs),
                    Style::new().fg(FG_ERROR),
                ),
            );
        }
        if layout.skipped_runs > 0 {
            push_bounded_span(
                &mut spans,
                &mut used_w,
                max_w,
                Span::styled(format!("skip:{} ", layout.skipped_runs), muted_style()),
            );
        }
        if layout.queued_runs > 0 {
            push_bounded_span(
                &mut spans,
                &mut used_w,
                max_w,
                Span::styled(
                    format!("q:{} ", layout.queued_runs),
                    Style::new().fg(FG_WARNING),
                ),
            );
        }
        if layout.cancelled_runs > 0 {
            push_bounded_span(
                &mut spans,
                &mut used_w,
                max_w,
                Span::styled(format!("c:{} ", layout.cancelled_runs), muted_style()),
            );
        }
        if layout.raw_findings > 0 {
            push_bounded_span(
                &mut spans,
                &mut used_w,
                max_w,
                Span::styled(
                    format!("f:{} ", layout.raw_findings),
                    Style::new().fg(FG_TEXT),
                ),
            );
        }
    }

    if !audit_error.is_empty() {
        let avail = max_w.saturating_sub(used_w + 2);
        if avail >= 8 {
            spans.push(Span::styled(
                format!("| {}", single_line_excerpt(audit_error, avail)),
                Style::new().fg(FG_ERROR).add_modifier(Modifier::BOLD),
            ));
        }
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn render_phase_header(
    label: &'static str,
    done: usize,
    total: usize,
    running: usize,
    failed: usize,
    findings: i32,
    width: u16,
) -> Line<'static> {
    let color = if failed > 0 {
        FG_ERROR
    } else if done == total && total > 0 {
        FG_SUCCESS
    } else if running > 0 {
        FG_ACCENT
    } else {
        FG_MUTED
    };

    let mut counts = vec![format!("{done}/{total}")];
    if running > 0 {
        counts.push(format!("{running} run"));
    }
    if failed > 0 {
        counts.push(format!("{failed} fail"));
    }
    if findings > 0 {
        counts.push(format!("{findings}f"));
    }

    let max_w = usize::from(width);
    let prefix = "── ";
    let title = format!("{label} ({})", counts.join(", "));
    let title_budget = max_w.saturating_sub(prefix.len() + 1);
    let shown_title = truncate_display_width(&title, title_budget);
    let used_w = Span::raw(prefix).width() + Span::raw(shown_title.as_str()).width();
    let rule_w = max_w.saturating_sub(used_w + 1);

    let mut spans = vec![
        Span::styled(prefix, border_style()),
        Span::styled(
            shown_title,
            Style::new().fg(color).add_modifier(Modifier::BOLD),
        ),
    ];
    if rule_w > 0 {
        spans.push(Span::raw(" "));
        spans.push(Span::styled("─".repeat(rule_w), border_style()));
    }
    Line::from(spans)
}

fn render_phase_node_row(
    node: &PhaseNodeView,
    width: u16,
    spinner: char,
    now_secs: i64,
) -> Line<'static> {
    let max_w = usize::from(width);
    let status_color = run_status_color(node.status);
    let glyph = node_status_glyph(node.status, spinner);
    let lead = format!(" {glyph} ");
    let lead_w = Span::raw(lead.as_str()).width();
    let content_budget = max_w.saturating_sub(lead_w);
    let show_findings = shows_finding_count(node);
    let elapsed = format_elapsed(node.started_at, node.finished_at, node.status, now_secs);

    let mut spans = vec![Span::styled(
        lead,
        Style::new().fg(status_color).add_modifier(Modifier::BOLD),
    )];

    if width >= 96 {
        let mut right_parts = Vec::new();
        if !node.assigned_skills.is_empty() {
            right_parts.push(format!("sk:{}", node.assigned_skills.len()));
        }
        if !node.model.is_empty() {
            right_parts.push(sanitize_terminal_text(&node.model));
        }
        if let Some(el) = elapsed {
            right_parts.push(el);
        }
        let mut badge_text = String::new();
        if show_findings {
            badge_text = format_finding_badge(node.raw_finding_count, false);
        }
        let right_text = right_parts.join("  ");
        let label_cap = content_budget.min(28);
        let label = truncate_display_width(&node.label, label_cap);
        let label_w = Span::raw(label.as_str()).width();
        spans.push(Span::styled(
            label,
            Style::new().fg(status_color).add_modifier(Modifier::BOLD),
        ));
        let mut used = label_w;
        if !badge_text.is_empty() {
            let badge_w = Span::raw(badge_text.as_str()).width();
            if used + 2 + badge_w <= content_budget {
                let badge_color = if node.raw_finding_count > 0 {
                    FG_WARNING
                } else {
                    FG_SUCCESS
                };
                spans.push(Span::raw("  "));
                spans.push(Span::styled(
                    badge_text,
                    Style::new().fg(badge_color).add_modifier(Modifier::BOLD),
                ));
                used += 2 + badge_w;
            }
        }
        if !right_text.is_empty() {
            let right_w = Span::raw(right_text.as_str()).width();
            if used + 2 + right_w <= content_budget {
                spans.push(Span::raw("  "));
                spans.push(Span::styled(right_text, muted_style()));
                used += 2 + right_w;
            }
        }
        if let Some(note) = node.note.as_deref() {
            let avail = content_budget.saturating_sub(used + 3);
            if avail >= 8 {
                spans.push(Span::styled(
                    format!(" · {}", single_line_excerpt(note, avail)),
                    muted_style(),
                ));
            }
        }
    } else if width >= 52 {
        let mut tail_parts = Vec::new();
        if show_findings {
            tail_parts.push(format_finding_badge(node.raw_finding_count, true));
        }
        if let Some(el) = elapsed {
            tail_parts.push(el);
        }
        let tail = tail_parts.join(" ");
        let tail_w = if tail.is_empty() {
            0
        } else {
            Span::raw(tail.as_str()).width() + 2
        };
        let label_budget = content_budget.saturating_sub(tail_w).min(24);
        let label = truncate_display_width(&node.label, label_budget);
        let label_w = Span::raw(label.as_str()).width();
        spans.push(Span::styled(
            label,
            Style::new().fg(status_color).add_modifier(Modifier::BOLD),
        ));
        let mut used = label_w;
        if !tail.is_empty() {
            spans.push(Span::raw("  "));
            let badge_color = if show_findings && node.raw_finding_count > 0 {
                FG_WARNING
            } else {
                FG_MUTED
            };
            spans.push(Span::styled(tail, Style::new().fg(badge_color)));
            used += tail_w;
        }
        let extra = node
            .note
            .as_deref()
            .or_else(|| (!node.model.is_empty()).then_some(node.model.as_str()));
        if let Some(text) = extra {
            let avail = content_budget.saturating_sub(used + 2);
            if avail >= 12 {
                spans.push(Span::raw("  "));
                spans.push(Span::styled(
                    single_line_excerpt(text, avail),
                    muted_style(),
                ));
            }
        }
    } else {
        let mut suffix_parts = Vec::new();
        if show_findings {
            suffix_parts.push(format_finding_badge(node.raw_finding_count, true));
        }
        if let Some(el) = elapsed {
            suffix_parts.push(el);
        }
        let suffix = suffix_parts.join(" ");
        let suffix_w = if suffix.is_empty() {
            0
        } else {
            Span::raw(suffix.as_str()).width() + 1
        };
        let label_budget = if suffix_w + 6 <= content_budget {
            content_budget - suffix_w
        } else {
            content_budget
        };
        let label = truncate_display_width(&node.label, label_budget);
        let label_w = Span::raw(label.as_str()).width();
        spans.push(Span::styled(
            label,
            Style::new().fg(status_color).add_modifier(Modifier::BOLD),
        ));
        if !suffix.is_empty() && label_w + suffix_w <= content_budget {
            let badge_color = if show_findings && node.raw_finding_count > 0 {
                FG_WARNING
            } else {
                FG_MUTED
            };
            spans.push(Span::raw(" "));
            spans.push(Span::styled(suffix, Style::new().fg(badge_color)));
        }
    }

    Line::from(spans)
}

fn render_selected_bar(
    frame: &mut Frame<'_>,
    area: Rect,
    selected: Option<&PhaseNodeView>,
    audit_error: &str,
    now_secs: i64,
    compact: bool,
) {
    let padding = if compact {
        Padding::ZERO
    } else if area.height >= 4 {
        Padding::new(1, 1, 1, 0)
    } else {
        Padding::horizontal(1)
    };
    let block = Block::default()
        .borders(Borders::TOP)
        .border_style(border_style())
        .padding(padding);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let Some(node) = selected else {
        let lines = if !audit_error.is_empty() {
            wrap_styled_lines(
                vec![Line::from(Span::styled(
                    format!("Error: {}", sanitize_terminal_text(audit_error)),
                    Style::new().fg(FG_ERROR).add_modifier(Modifier::BOLD),
                ))],
                inner.width,
            )
        } else {
            vec![Line::from(Span::styled(
                "No audit runs to display.",
                Style::new().fg(FG_TEXT),
            ))]
        };
        render_scrolled_lines(frame, inner, &lines, 0);
        return;
    };

    let mut line1_parts = vec![format!(
        "{} ({})",
        sanitize_terminal_text(&node.node_key),
        node.node_kind.as_str()
    )];
    if !node.model.is_empty() {
        line1_parts.push(format!("model:{}", sanitize_terminal_text(&node.model)));
    }
    if let Some(elapsed) = format_elapsed(node.started_at, node.finished_at, node.status, now_secs)
    {
        line1_parts.push(format!("elapsed:{elapsed}"));
    }
    if shows_finding_count(node) {
        line1_parts.push(format!("findings:{}", node.raw_finding_count));
    }

    let mut line2_parts = Vec::new();
    if !node.assigned_skills.is_empty() {
        let skills: Vec<String> = node
            .assigned_skills
            .iter()
            .map(|s| sanitize_terminal_text(s))
            .collect();
        line2_parts.push(format!("skills:{}", skills.join(",")));
    }
    if let Some(note) = node.note.as_deref() {
        line2_parts.push(sanitize_terminal_text(note));
    } else if !audit_error.is_empty() {
        line2_parts.push(format!("error:{}", sanitize_terminal_text(audit_error)));
    }
    if node.can_filter_findings {
        line2_parts.push("Enter:Filter".to_string());
    }
    line2_parts.push("j/k:Move".to_string());

    let line1 = line1_parts.join(" | ");
    let line2 = line2_parts.join(" | ");
    let wrapped_all = wrap_styled_lines(
        vec![
            Line::from(Span::styled(line1.clone(), Style::new().fg(FG_TEXT))),
            Line::from(Span::styled(line2.clone(), muted_style())),
        ],
        inner.width,
    );
    let inner_h = usize::from(inner.height);
    let lines = if wrapped_all.len() <= inner_h || inner_h < 2 {
        wrapped_all
    } else {
        let mut split_lines = Vec::with_capacity(inner_h);
        split_lines.push(Line::from(Span::styled(
            truncate_display_width(&line1, usize::from(inner.width)),
            Style::new().fg(FG_TEXT),
        )));
        split_lines.extend(wrap_styled_lines(
            vec![Line::from(Span::styled(line2, muted_style()))],
            inner.width,
        ));
        split_lines
    };
    render_scrolled_lines(frame, inner, &lines, 0);
}
