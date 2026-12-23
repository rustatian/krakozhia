use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, List, ListItem, Paragraph, Row, Table, Wrap};

use crate::state::{AppState, ComposerTarget};

use super::theme::{
    BG_PANEL, FG_ACCENT, FG_ERROR, FG_MUTED, FG_PURPLE, FG_SUCCESS, FG_TEXT, FG_WARNING,
    border_style, comment_status_badge, focused_border_style, muted_style, sanitize_terminal_text,
    selected_style, single_line_excerpt, truncate_chars,
};

/// Renders the `4:Overview & Discussion` view with notes, tests, reading order, and threads.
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

    let has_composer = detail_state.composer.as_ref().is_some_and(|c| {
        matches!(
            c.target,
            ComposerTarget::GeneralComment | ComposerTarget::ThreadReply { .. }
        )
    });
    let composer_height = if has_composer {
        if area.height < 24 { 3 } else { 4 }
    } else {
        0
    };
    let outer = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Min(4),
            Constraint::Length(composer_height),
            Constraint::Length(1),
        ])
        .split(area);

    if area.width >= 110 {
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(52), Constraint::Percentage(48)])
            .split(outer[0]);
        render_notes_column(frame, cols[0], state);
        render_discussion_column(frame, cols[1], state);
    } else {
        let rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Percentage(56), Constraint::Percentage(44)])
            .split(outer[0]);
        render_notes_column(frame, rows[0], state);
        render_discussion_column(frame, rows[1], state);
    }

    if has_composer && let Some(composer) = detail_state.composer.as_ref() {
        let title = match composer.target {
            ComposerTarget::ThreadReply { parent_id } => {
                if composer.submitting {
                    format!(" Reply to #{parent_id} [Sending…] ")
                } else {
                    format!(" Reply to #{parent_id} [Ctrl+S:Send | Esc:Cancel] ")
                }
            }
            _ => {
                if composer.submitting {
                    " New Comment [Sending…] ".to_string()
                } else {
                    " New Comment [Ctrl+S:Send | Esc:Cancel] ".to_string()
                }
            }
        };
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(focused_border_style())
            .title(title);
        let body_lines: Vec<Line<'_>> = composer
            .body
            .lines()
            .map(|l| Line::from(sanitize_terminal_text(l)))
            .collect();
        frame.render_widget(
            Paragraph::new(body_lines)
                .wrap(Wrap { trim: false })
                .block(block),
            outer[1],
        );
    }

    frame.render_widget(
        Paragraph::new(truncate_chars(
            " d:Design Doc  n:New Comment  r:Reply  e:Resolve/Reopen  J/K:Reading Order  Enter:Open File",
            outer[2].width as usize,
        ))
        .style(Style::new().bg(BG_PANEL).fg(FG_MUTED)),
        outer[2],
    );
}

fn render_notes_column(frame: &mut Frame<'_>, area: Rect, state: &AppState) {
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
                Span::raw(single_line_excerpt(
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
            Span::raw(single_line_excerpt(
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
                        single_line_excerpt(&entry.summary, 20)
                    ),
                    muted_style(),
                ),
            ]));
        }
        let selected = detail_state
            .reading_order_index
            .min(rev.reading_order.len().saturating_sub(1));
        for (idx, path) in rev.reading_order.iter().enumerate() {
            let style = if idx == selected {
                selected_style()
            } else {
                Style::new().fg(FG_TEXT)
            };
            lines.push(Line::from(Span::styled(
                format!("{}. {}", idx + 1, sanitize_terminal_text(path)),
                style,
            )));
        }
        frame.render_widget(
            Paragraph::new(lines).wrap(Wrap { trim: false }).block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(border_style())
                    .title(" Overview / Tests / Reading Order "),
            ),
            area,
        );
        return;
    }

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Min(4),
            Constraint::Length((rev.tests.len() as u16 + 3).clamp(3, 8)),
            Constraint::Length((rev.reading_order.len() as u16 + 2).clamp(3, 7)),
        ])
        .split(area);

    let mut summary_lines = Vec::new();
    if !rev.step_summary_md.trim().is_empty() {
        summary_lines.push(Line::from(Span::styled(
            "Step Summary",
            Style::new().fg(FG_ACCENT).add_modifier(Modifier::BOLD),
        )));
        for line in rev.step_summary_md.lines() {
            summary_lines.push(Line::from(sanitize_terminal_text(line)));
        }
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
        for line in rev.summary_md.lines() {
            summary_lines.push(Line::from(sanitize_terminal_text(line)));
        }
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
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(border_style())
                    .title(" Overview "),
            ),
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
                    Span::raw(truncate_chars(&entry.command, 22)),
                    Span::styled(truncate_chars(&entry.scope, 10), muted_style()),
                    Span::styled(res_label, Style::new().fg(res_color)),
                    Span::styled(single_line_excerpt(&entry.summary, 20), muted_style()),
                ])
            })
            .collect()
    };
    let table = Table::new(
        test_rows,
        [
            Constraint::Min(14),
            Constraint::Length(10),
            Constraint::Length(5),
            Constraint::Length(16),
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
            .title(" Tests "),
    );
    frame.render_widget(table, chunks[1]);

    let reading_items: Vec<ListItem<'_>> = if rev.reading_order.is_empty() {
        vec![ListItem::new(Line::from(Span::styled(
            "No reading order listed.",
            muted_style(),
        )))]
    } else {
        let selected = detail_state
            .reading_order_index
            .min(rev.reading_order.len() - 1);
        rev.reading_order
            .iter()
            .enumerate()
            .map(|(idx, path)| {
                let style = if idx == selected {
                    selected_style()
                } else {
                    Style::new().fg(FG_TEXT)
                };
                ListItem::new(Line::from(format!(
                    "{}. {}",
                    idx + 1,
                    sanitize_terminal_text(path)
                )))
                .style(style)
            })
            .collect()
    };
    frame.render_widget(
        List::new(reading_items).block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(border_style())
                .title(" Reading Order "),
        ),
        chunks[2],
    );
}

fn render_discussion_column(frame: &mut Frame<'_>, area: Rect, state: &AppState) {
    let Some(detail_state) = state.detail.as_ref() else {
        return;
    };
    let Some(detail) = detail_state.detail.as_ref() else {
        return;
    };

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(focused_border_style())
        .title(format!(" Discussion ({}) ", detail.comments.len()));

    if detail.comments.is_empty() {
        frame.render_widget(
            Paragraph::new("No comment threads yet. Press n to start one.")
                .style(muted_style())
                .block(block),
            area,
        );
        return;
    }

    struct ThreadSpan {
        end: usize,
    }

    let selected = detail_state
        .selected_thread_index
        .min(detail.comments.len() - 1);
    let mut lines = Vec::new();
    let mut selected_span = ThreadSpan { end: 0 };
    for (idx, thread) in detail.comments.iter().enumerate() {
        let (st_label, st_color) = comment_status_badge(thread.root.status);
        let anchor = if thread.root.file_path.is_empty() {
            "general".to_string()
        } else if thread.root.start_line > 0 {
            format!(
                "{}:{}",
                sanitize_terminal_text(&thread.root.file_path),
                thread.root.start_line
            )
        } else {
            sanitize_terminal_text(&thread.root.file_path)
        };
        let replying_tag = if detail_state.replying_comment_id == thread.root.id
            && detail_state.replying_comment_id > 0
        {
            " [agent replying]"
        } else {
            ""
        };
        let header_style = if idx == selected {
            selected_style()
        } else {
            Style::new().fg(FG_TEXT)
        };
        lines.push(Line::from(vec![
            Span::styled(format!("[{st_label}] "), Style::new().fg(st_color)),
            Span::styled(
                format!("{:?} @ {anchor}{replying_tag}", thread.root.author),
                header_style,
            ),
        ]));
        let body_style = if idx == selected {
            Style::new().fg(FG_TEXT)
        } else {
            muted_style()
        };
        for line in thread.root.body.lines() {
            lines.push(Line::from(Span::styled(
                format!("  {}", sanitize_terminal_text(line)),
                body_style,
            )));
        }
        if thread.root.body.is_empty() {
            lines.push(Line::from(Span::styled("  ", body_style)));
        }
        for reply in &thread.replies {
            for (r_idx, line) in reply.body.lines().enumerate() {
                if r_idx == 0 {
                    lines.push(Line::from(vec![
                        Span::styled(
                            format!("  ↳ {:?}: ", reply.author),
                            Style::new().fg(FG_WARNING),
                        ),
                        Span::raw(sanitize_terminal_text(line)),
                    ]));
                } else {
                    lines.push(Line::from(format!("    {}", sanitize_terminal_text(line))));
                }
            }
        }
        lines.push(Line::default());
        if idx == selected {
            selected_span = ThreadSpan { end: lines.len() };
        }
    }

    let inner_height = area.height.saturating_sub(2) as usize;
    let scroll_y = if inner_height > 0 && selected_span.end > inner_height {
        selected_span
            .end
            .saturating_sub(inner_height)
            .min(lines.len().saturating_sub(1))
    } else {
        0
    };

    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .scroll((scroll_y.min(u16::MAX as usize) as u16, 0))
            .block(block),
        area,
    );
}
