use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Padding, Paragraph, Row, Table, Wrap};

use crate::state::AppState;

use super::markdown::{markdown_plain_excerpt, render_markdown};
use super::theme::{
    BG_PANEL, FG_ACCENT, FG_ERROR, FG_MUTED, FG_PURPLE, FG_SUCCESS, border_style, muted_style,
    sanitize_terminal_text, single_line_excerpt, truncate_chars,
};

/// Renders the full-width `3:Overview` view with summaries, tests, and design doc hint.
pub fn render_overview(frame: &mut Frame<'_>, area: Rect, state: &AppState) {
    if area.width < 12 || area.height < 6 {
        return;
    }

    let Some(detail_state) = state.detail.as_ref() else {
        frame.render_widget(
            Paragraph::new("No review loaded.").style(muted_style()),
            area,
        );
        return;
    };
    if detail_state.detail.is_none() {
        frame.render_widget(Paragraph::new("Loading review…").style(muted_style()), area);
        return;
    }

    let outer = Layout::default()
        .direction(Direction::Vertical)
        .spacing(u16::from(area.height >= 16))
        .constraints([Constraint::Min(4), Constraint::Length(1)])
        .split(area);

    render_notes(frame, outer[0], state);

    frame.render_widget(
        Paragraph::new(truncate_chars(" d:Design Doc", outer[1].width as usize))
            .style(Style::new().bg(BG_PANEL).fg(FG_MUTED)),
        outer[1],
    );
}

fn render_notes(frame: &mut Frame<'_>, area: Rect, state: &AppState) {
    let Some(detail_state) = state.detail.as_ref() else {
        return;
    };
    let Some(detail) = detail_state.detail.as_ref() else {
        return;
    };
    let rev = &detail.revision;
    if area.height < 14 {
        let mut lines = Vec::new();
        if !rev.step_summary_md.trim().is_empty() {
            lines.push(Line::from(vec![
                Span::styled(
                    "Step: ",
                    Style::new().fg(FG_ACCENT).add_modifier(Modifier::BOLD),
                ),
                Span::raw(markdown_plain_excerpt(
                    &rev.step_summary_md,
                    area.width.saturating_sub(10) as usize,
                )),
            ]));
        }
        let summary_text = if rev.summary_md.trim().is_empty() {
            "No summary provided."
        } else {
            rev.summary_md.as_str()
        };
        lines.push(Line::from(vec![
            Span::styled(
                "Summary: ",
                Style::new().fg(FG_ACCENT).add_modifier(Modifier::BOLD),
            ),
            Span::raw(markdown_plain_excerpt(
                summary_text,
                area.width.saturating_sub(13) as usize,
            )),
        ]));
        for entry in &rev.tests {
            let (res_label, res_color) = if entry.passed {
                ("PASS", FG_SUCCESS)
            } else {
                ("FAIL", FG_ERROR)
            };
            lines.push(Line::from(vec![
                Span::styled(format!("[{res_label}] "), Style::new().fg(res_color)),
                Span::raw(truncate_chars(&entry.command, 24)),
                Span::styled(
                    format!(
                        " ({}) {}",
                        sanitize_terminal_text(&entry.scope),
                        single_line_excerpt(&entry.summary, 28)
                    ),
                    muted_style(),
                ),
            ]));
        }
        frame.render_widget(
            Paragraph::new(lines).wrap(Wrap { trim: false }).block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(border_style())
                    .padding(Padding::horizontal(1))
                    .title(" Overview / Tests "),
            ),
            area,
        );
        return;
    }

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .spacing(u16::from(area.height >= 16))
        .constraints([
            Constraint::Min(4),
            Constraint::Length((rev.tests.len() as u16 + 3).clamp(3, 10)),
        ])
        .split(area);

    let overview_block = Block::default()
        .borders(Borders::ALL)
        .border_style(border_style())
        .padding(Padding::new(2, 2, 1, 1))
        .title(" Overview ");
    let overview_inner = overview_block.inner(chunks[0]);

    let mut summary_lines = Vec::new();
    if !rev.step_summary_md.trim().is_empty() {
        summary_lines.push(Line::from(Span::styled(
            "Step Summary",
            Style::new().fg(FG_ACCENT).add_modifier(Modifier::BOLD),
        )));
        summary_lines.extend(render_markdown(&rev.step_summary_md, overview_inner.width));
        summary_lines.push(Line::default());
    }
    summary_lines.push(Line::from(Span::styled(
        "Revision Summary",
        Style::new().fg(FG_ACCENT).add_modifier(Modifier::BOLD),
    )));
    if rev.summary_md.trim().is_empty() {
        summary_lines.push(Line::from(Span::styled(
            "No summary provided.",
            muted_style(),
        )));
    } else {
        summary_lines.extend(render_markdown(&rev.summary_md, overview_inner.width));
    }
    let doc_hint = if detail.review.design_doc_md.trim().is_empty() {
        "Design Doc: none (press d to view)"
    } else {
        "Design Doc: available (press d to open)"
    };
    summary_lines.push(Line::default());
    summary_lines.push(Line::from(Span::styled(
        doc_hint,
        Style::new().fg(FG_PURPLE),
    )));

    frame.render_widget(
        Paragraph::new(summary_lines)
            .wrap(Wrap { trim: false })
            .block(overview_block),
        chunks[0],
    );

    let test_rows: Vec<Row<'_>> = if rev.tests.is_empty() {
        vec![Row::new(vec!["-", "-", "-", "No test entries"])]
    } else {
        rev.tests
            .iter()
            .map(|entry| {
                let (res_label, res_color) = if entry.passed {
                    ("PASS", FG_SUCCESS)
                } else {
                    ("FAIL", FG_ERROR)
                };
                Row::new(vec![
                    Span::raw(truncate_chars(&entry.command, 36)),
                    Span::styled(truncate_chars(&entry.scope, 14), muted_style()),
                    Span::styled(res_label, Style::new().fg(res_color)),
                    Span::styled(single_line_excerpt(&entry.summary, 40), muted_style()),
                ])
            })
            .collect()
    };
    let table = Table::new(
        test_rows,
        [
            Constraint::Percentage(40),
            Constraint::Length(14),
            Constraint::Length(5),
            Constraint::Min(16),
        ],
    )
    .header(
        Row::new(["Command", "Scope", "Stat", "Summary"])
            .style(Style::new().fg(FG_MUTED).add_modifier(Modifier::BOLD)),
    )
    .block(
        Block::default()
            .borders(Borders::ALL)
            .border_style(border_style())
            .padding(Padding::horizontal(1))
            .title(" Tests "),
    );
    frame.render_widget(table, chunks[1]);
}
