use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, List, ListItem, Paragraph, Wrap};

use crate::api::ReviewFinding;
use crate::pb;
use crate::state::{
    AppState, ComposerTarget, DetailState, can_interact_with_fix_queue, is_actionable_finding,
};

use super::theme::{
    BG_PANEL, FG_ACCENT, FG_PURPLE, FG_SUCCESS, FG_TEXT, FG_WARNING, badge_span, border_style,
    decision_badge, focused_border_style, muted_style, selected_style, severity_badge,
    single_line_excerpt, triage_badge, truncate_chars,
};

/// Counts findings grouped by fix-queue decision.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct QueueCounts {
    pub approved: usize,
    pub rejected: usize,
    pub pending: usize,
    pub eligible: usize,
}

/// Returns findings visible under the active node filter and hidden toggle.
pub fn visible_findings(detail_state: &DetailState) -> Vec<&ReviewFinding> {
    let Some(findings) = detail_state
        .detail
        .as_ref()
        .and_then(|d| d.latest_audit.as_ref())
        .map(|a| a.findings.as_slice())
    else {
        return Vec::new();
    };
    let node_filter = detail_state.findings_node_filter.as_deref();
    findings
        .iter()
        .filter(|finding| detail_state.show_hidden_findings || is_actionable_finding(finding))
        .filter(|finding| node_filter.is_none_or(|key| finding.matches_node_filter(key)))
        .collect()
}

/// Computes fix-queue counts across actionable findings of the loaded audit.
pub fn queue_counts(detail_state: &DetailState) -> QueueCounts {
    let mut counts = QueueCounts::default();
    let Some(findings) = detail_state
        .detail
        .as_ref()
        .and_then(|d| d.latest_audit.as_ref())
        .map(|a| a.findings.as_slice())
    else {
        return counts;
    };
    for finding in findings {
        if !is_actionable_finding(finding) {
            continue;
        }
        counts.eligible += 1;
        match finding.human_decision {
            pb::FindingFixDecision::Approved => counts.approved += 1,
            pb::FindingFixDecision::Rejected => counts.rejected += 1,
            pb::FindingFixDecision::Pending | pb::FindingFixDecision::Unspecified => {
                counts.pending += 1;
            }
        }
    }
    counts
}

/// Renders the `2:Findings` view with summary strip, list, detail, composer, and queue bar.
pub fn render_findings(frame: &mut Frame<'_>, area: Rect, state: &AppState) {
    if area.width < 10 || area.height < 6 {
        return;
    }

    let Some(detail_state) = state.detail.as_ref() else {
        frame.render_widget(
            Paragraph::new("No review loaded.").style(muted_style()),
            area,
        );
        return;
    };
    let Some(detail) = detail_state.detail.as_ref() else {
        frame.render_widget(Paragraph::new("Loading review…").style(muted_style()), area);
        return;
    };
    let Some(audit) = detail.latest_audit.as_ref() else {
        frame.render_widget(
            Paragraph::new("No audit yet. Press u to run an audit.")
                .style(muted_style())
                .block(Block::default().borders(Borders::ALL).title(" Findings ")),
            area,
        );
        return;
    };

    let has_ask_composer = detail_state
        .composer
        .as_ref()
        .is_some_and(|c| matches!(c.target, ComposerTarget::AskFinding { .. }));
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(2),
            Constraint::Min(4),
            Constraint::Length(if has_ask_composer { 4 } else { 0 }),
            Constraint::Length(2),
        ])
        .split(area);

    render_summary_strip(
        frame,
        chunks[0],
        detail_state,
        &audit.audit.triage_summary_md,
    );

    let findings = visible_findings(detail_state);
    if area.width >= 110 {
        let split = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(42), Constraint::Percentage(58)])
            .split(chunks[1]);
        render_findings_list(
            frame,
            split[0],
            &findings,
            detail_state.selected_finding_index,
        );
        let selected = findings
            .get(
                detail_state
                    .selected_finding_index
                    .min(findings.len().saturating_sub(1)),
            )
            .copied();
        render_finding_detail(frame, split[1], selected);
    } else {
        let split = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Percentage(44), Constraint::Percentage(56)])
            .split(chunks[1]);
        render_findings_list(
            frame,
            split[0],
            &findings,
            detail_state.selected_finding_index,
        );
        let selected = findings
            .get(
                detail_state
                    .selected_finding_index
                    .min(findings.len().saturating_sub(1)),
            )
            .copied();
        render_finding_detail(frame, split[1], selected);
    }

    if has_ask_composer && let Some(composer) = detail_state.composer.as_ref() {
        let title = if composer.submitting {
            " Ask Reviewer [Sending…] "
        } else {
            " Ask Reviewer [Ctrl+S:Send | Esc:Cancel] "
        };
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(focused_border_style())
            .title(title);
        frame.render_widget(
            Paragraph::new(composer.body.as_str())
                .wrap(Wrap { trim: false })
                .block(block),
            chunks[2],
        );
    }

    let counts = queue_counts(detail_state);
    let interactive = can_interact_with_fix_queue(
        detail.review.status,
        audit.audit.status,
        counts.eligible,
        detail.agent_online,
    );
    render_queue_bar(frame, chunks[3], counts, interactive);
}

fn render_summary_strip(
    frame: &mut Frame<'_>,
    area: Rect,
    detail_state: &DetailState,
    triage_summary_md: &str,
) {
    let summary = if triage_summary_md.trim().is_empty() {
        "No triage summary yet.".to_string()
    } else {
        single_line_excerpt(triage_summary_md, area.width.saturating_sub(4) as usize)
    };
    let mut pills = Vec::new();
    if let Some(node_key) = detail_state.findings_node_filter.as_deref() {
        pills.push(Span::styled(
            format!(" [node: {node_key} | c:clear] "),
            Style::new()
                .fg(BG_PANEL)
                .bg(FG_ACCENT)
                .add_modifier(Modifier::BOLD),
        ));
        pills.push(Span::raw(" "));
    }
    let hidden_label = if detail_state.show_hidden_findings {
        "[h: hiding none]"
    } else {
        "[h: show dismissed/dup]"
    };
    pills.push(Span::styled(hidden_label, Style::new().fg(FG_PURPLE)));

    let text = vec![
        Line::from(Span::styled(summary, Style::new().fg(FG_TEXT))),
        Line::from(pills),
    ];
    frame.render_widget(Paragraph::new(text).style(Style::new().bg(BG_PANEL)), area);
}

fn render_findings_list(
    frame: &mut Frame<'_>,
    area: Rect,
    findings: &[&ReviewFinding],
    raw_selected: usize,
) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(focused_border_style())
        .title(format!(" Findings ({}) ", findings.len()));
    if findings.is_empty() {
        frame.render_widget(
            Paragraph::new("No findings match the current filter.")
                .style(muted_style())
                .block(block),
            area,
        );
        return;
    }

    let selected = raw_selected.min(findings.len() - 1);
    let max_visible = area.height.saturating_sub(2) as usize;
    let scroll = if max_visible > 0 && selected >= max_visible {
        selected + 1 - max_visible
    } else {
        0
    };
    let title_w = area.width.saturating_sub(24) as usize;

    let items: Vec<ListItem<'_>> = findings
        .iter()
        .enumerate()
        .skip(scroll)
        .take(max_visible.max(1))
        .map(|(idx, finding)| {
            let (sev_label, sev_color) = severity_badge(finding.severity);
            let (tri_label, tri_color) = triage_badge(finding.triage_status);
            let (dec_label, dec_color) = decision_badge(finding.human_decision);
            let style = if idx == selected {
                selected_style()
            } else {
                Style::default()
            };
            let dup_tag = if finding.duplicate_of_id.is_some() {
                " [DUP]"
            } else {
                ""
            };
            let title = format!(
                "{}{dup_tag}",
                truncate_chars(&finding.title, title_w.max(8))
            );
            ListItem::new(Line::from(vec![
                badge_span(sev_label, sev_color),
                Span::raw(" "),
                Span::styled(tri_label, Style::new().fg(tri_color)),
                Span::raw(" "),
                Span::styled(format!("[{dec_label}] "), Style::new().fg(dec_color)),
                Span::raw(title),
            ]))
            .style(style)
        })
        .collect();
    frame.render_widget(List::new(items).block(block), area);
}

fn render_finding_detail(frame: &mut Frame<'_>, area: Rect, finding: Option<&ReviewFinding>) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(border_style())
        .title(" Finding Detail ");
    let Some(finding) = finding else {
        frame.render_widget(
            Paragraph::new("Select a finding to inspect details.")
                .style(muted_style())
                .block(block),
            area,
        );
        return;
    };

    let (sev_label, sev_color) = severity_badge(finding.severity);
    let (tri_label, tri_color) = triage_badge(finding.triage_status);
    let (dec_label, dec_color) = decision_badge(finding.human_decision);
    let mut lines = vec![
        Line::from(Span::styled(
            finding.title.as_str(),
            Style::new().fg(FG_TEXT).add_modifier(Modifier::BOLD),
        )),
        Line::from(vec![
            badge_span(sev_label, sev_color),
            Span::raw("  "),
            Span::styled(format!("triage:{tri_label}"), Style::new().fg(tri_color)),
            Span::raw("  "),
            Span::styled(format!("fix:{dec_label}"), Style::new().fg(dec_color)),
            Span::styled(
                format!("  node:{}", finding.effective_node_key()),
                muted_style(),
            ),
        ]),
        Line::from(Span::styled(
            if finding.end_line > finding.start_line {
                format!(
                    "{}:{}-{}",
                    finding.file_path, finding.start_line, finding.end_line
                )
            } else {
                format!("{}:{}", finding.file_path, finding.start_line)
            },
            Style::new().fg(FG_ACCENT),
        )),
    ];

    if !finding.body_md.trim().is_empty() {
        lines.push(Line::default());
        for line in finding.body_md.lines() {
            lines.push(Line::from(line.to_string()));
        }
    }
    if !finding.trigger_md.trim().is_empty() {
        lines.push(Line::default());
        lines.push(Line::from(Span::styled(
            "Trigger:",
            Style::new().fg(FG_WARNING).add_modifier(Modifier::BOLD),
        )));
        for line in finding.trigger_md.lines() {
            lines.push(Line::from(line.to_string()));
        }
    }
    if !finding.suggested_fix_md.trim().is_empty() {
        lines.push(Line::default());
        lines.push(Line::from(Span::styled(
            "Suggested Fix:",
            Style::new().fg(FG_SUCCESS).add_modifier(Modifier::BOLD),
        )));
        for line in finding.suggested_fix_md.lines() {
            lines.push(Line::from(line.to_string()));
        }
    }
    if !finding.main_agent_note.trim().is_empty() {
        lines.push(Line::default());
        lines.push(Line::from(Span::styled(
            format!(
                "Triage Note: {}",
                single_line_excerpt(&finding.main_agent_note, 160)
            ),
            muted_style(),
        )));
    }
    if !finding.messages.is_empty() {
        lines.push(Line::default());
        lines.push(Line::from(Span::styled(
            format!("Discussion ({}):", finding.messages.len()),
            Style::new().fg(FG_PURPLE).add_modifier(Modifier::BOLD),
        )));
        for msg in &finding.messages {
            lines.push(Line::from(vec![
                Span::styled(
                    format!("[{:?}/{:?}] ", msg.author, msg.stance),
                    Style::new().fg(FG_ACCENT),
                ),
                Span::raw(single_line_excerpt(&msg.body_md, 160)),
            ]));
        }
    }

    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .block(block),
        area,
    );
}

fn render_queue_bar(frame: &mut Frame<'_>, area: Rect, counts: QueueCounts, interactive: bool) {
    let mode_note = if interactive { "ready" } else { "read-only" };
    let line1 = Line::from(vec![
        Span::styled(
            " Fix Queue: ",
            Style::new().fg(FG_TEXT).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("queued:{} ", counts.approved),
            Style::new().fg(FG_SUCCESS),
        ),
        Span::styled(format!("skip:{} ", counts.rejected), muted_style()),
        Span::styled(
            format!("pending:{} ", counts.pending),
            Style::new().fg(FG_WARNING),
        ),
        Span::styled(format!("({mode_note})"), muted_style()),
    ]);
    let line2 = Line::from(Span::styled(
        truncate_chars(
            " f:Queue  s:Skip  0:Reset  S:Stage Confirmed  F:Submit Plan  m:Ask  g:Jump  h:Hidden",
            area.width as usize,
        ),
        muted_style(),
    ));
    frame.render_widget(
        Paragraph::new(vec![line1, line2]).style(Style::new().bg(BG_PANEL)),
        area,
    );
}
