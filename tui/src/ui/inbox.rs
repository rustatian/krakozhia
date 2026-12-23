use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, List, ListItem, Padding, Paragraph, Row, Table};

use crate::api::ReviewSummary;
use crate::state::{AppState, InboxStatusFilter, can_approve_summary, is_blocking_audit_status};

use super::theme::{
    BG_PANEL, FG_ACCENT, FG_ERROR, FG_MUTED, FG_SUCCESS, FG_TEXT, FG_WARNING, audit_status_badge,
    border_style, focused_border_style, muted_style, review_status_badge, sanitize_terminal_text,
    selected_style, single_line_excerpt, truncate_chars,
};

/// Renders the Reviews inbox with status tabs, filter bar, table, and optional sidebar.
pub fn render_inbox(frame: &mut Frame<'_>, area: Rect, state: &AppState) {
    if area.width < 10 || area.height < 5 {
        return;
    }

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(2),
            Constraint::Min(2),
        ])
        .split(area);

    render_top_bar(frame, chunks[0], state);
    render_status_tabs(frame, chunks[1], state);

    let body_area = super::inset_body(chunks[2]);
    if body_area.width >= 120 {
        let body = Layout::default()
            .direction(Direction::Horizontal)
            .spacing(1)
            .constraints([Constraint::Min(72), Constraint::Length(34)])
            .split(body_area);
        render_reviews_table(frame, body[0], state);
        render_sidebar(frame, body[1], state);
    } else {
        render_reviews_table(frame, body_area, state);
    }
}

fn render_top_bar(frame: &mut Frame<'_>, area: Rect, state: &AppState) {
    let pad = if area.width >= 90 { "  " } else { " " };
    let mut spans = vec![Span::styled(
        format!("{pad}Krakozhia Reviews "),
        Style::new().fg(FG_ACCENT).add_modifier(Modifier::BOLD),
    )];
    if let Some(stats) = state.inbox.stats.as_ref() {
        spans.push(Span::styled(
            format!("({} total) ", stats.reviews),
            muted_style(),
        ));
    }
    if let Some(project) = state.inbox.selected_project.as_deref() {
        spans.push(Span::styled(
            format!("[project:{}] ", sanitize_terminal_text(project)),
            Style::new().fg(FG_SUCCESS),
        ));
    }
    let filter_label = if state.inbox.search_query.is_empty() {
        "/:filter".to_string()
    } else {
        format!("/{}", truncate_chars(&state.inbox.search_query, 28))
    };
    spans.push(Span::styled(
        filter_label,
        if state.inbox.search_query.is_empty() {
            muted_style()
        } else {
            Style::new().fg(FG_WARNING).add_modifier(Modifier::BOLD)
        },
    ));
    frame.render_widget(
        Paragraph::new(Line::from(spans)).style(Style::new().bg(BG_PANEL).fg(FG_TEXT)),
        area,
    );
}

fn render_status_tabs(frame: &mut Frame<'_>, area: Rect, state: &AppState) {
    let pad = if area.width >= 90 { "  " } else { " " };
    let mut spans = vec![Span::raw(pad)];
    for filter in InboxStatusFilter::ALL {
        let active = state.inbox.status_filter == filter;
        let label = format!(" {} ", filter.label());
        let style = if active {
            Style::new()
                .fg(BG_PANEL)
                .bg(FG_ACCENT)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::new().fg(FG_MUTED)
        };
        spans.push(Span::styled(label, style));
        spans.push(Span::raw(" "));
    }
    let block = Block::default()
        .borders(Borders::BOTTOM)
        .border_style(border_style());
    frame.render_widget(Paragraph::new(Line::from(spans)).block(block), area);
}

fn audit_cell<'a>(summary: &ReviewSummary, state: &AppState) -> Span<'a> {
    let Some(audit) = summary.audit_summary.as_ref() else {
        return Span::styled("-", muted_style());
    };
    if is_blocking_audit_status(audit.status) {
        let progress = if audit.total_reviewers > 0 {
            format!(
                "{} {}/{}",
                state.anim.spinner_char(),
                audit.done_reviewers,
                audit.total_reviewers
            )
        } else {
            state.anim.spinner_char().to_string()
        };
        return Span::styled(progress, Style::new().fg(FG_ACCENT));
    }
    let (label, color) = audit_status_badge(audit.status);
    Span::styled(label, Style::new().fg(color))
}

fn render_reviews_table(frame: &mut Frame<'_>, area: Rect, state: &AppState) {
    let rows = state.inbox.filtered_reviews();
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(focused_border_style())
        .padding(Padding::horizontal(1))
        .title(format!(" Reviews ({}) ", rows.len()));

    if rows.is_empty() {
        let message = if state.inbox.loading {
            "Loading reviews…"
        } else {
            "No reviews match the current filter."
        };
        frame.render_widget(
            Paragraph::new(message).style(muted_style()).block(block),
            area,
        );
        return;
    }

    let wide = area.width >= 96;
    let title_width = area.width.saturating_sub(if wide { 51 } else { 37 }) as usize;
    let header_cells = if wide {
        vec!["St", "Title", "Branch", "Audit", "Diff", "Info"]
    } else {
        vec!["St", "Title", "Audit", "Info"]
    };
    let header = Row::new(header_cells)
        .style(Style::new().fg(FG_MUTED).add_modifier(Modifier::BOLD))
        .bottom_margin(0);

    let max_visible = area.height.saturating_sub(3) as usize;
    let selected = state.inbox.selected_index.min(rows.len().saturating_sub(1));
    let scroll = if max_visible > 0 && selected >= max_visible {
        selected + 1 - max_visible
    } else {
        0
    };

    let table_rows: Vec<Row<'_>> = rows
        .iter()
        .enumerate()
        .skip(scroll)
        .take(max_visible.max(1))
        .map(|(idx, summary)| {
            let (st_label, st_color) = review_status_badge(summary.review.status);
            let title_prefix = if can_approve_summary(summary) {
                "✓ "
            } else {
                ""
            };
            let title = format!(
                "{title_prefix}{}",
                truncate_chars(&summary.review.title, title_width.max(10))
            );
            let confirmed_count = summary
                .audit_summary
                .as_ref()
                .map_or(0, |a| a.confirmed_count.max(0));
            let mut info_parts = Vec::new();
            if confirmed_count > 0 {
                info_parts.push(Span::styled(
                    format!("f:{confirmed_count}"),
                    Style::new().fg(FG_ACCENT).add_modifier(Modifier::BOLD),
                ));
            }
            if !wide && (summary.added_lines > 0 || summary.deleted_lines > 0) {
                if !info_parts.is_empty() {
                    info_parts.push(Span::raw(" "));
                }
                info_parts.push(Span::styled(
                    format!("+{}", summary.added_lines),
                    muted_style(),
                ));
            }
            let info_line = Line::from(info_parts);

            let style = if idx == selected {
                selected_style()
            } else {
                Style::default()
            };

            if wide {
                Row::new(vec![
                    Line::from(Span::styled(st_label, Style::new().fg(st_color))),
                    Line::from(Span::raw(title)),
                    Line::from(Span::styled(
                        truncate_chars(&summary.review.branch, 16),
                        muted_style(),
                    )),
                    Line::from(audit_cell(summary, state)),
                    Line::from(Span::styled(
                        format!("+{}/-{}", summary.added_lines, summary.deleted_lines),
                        muted_style(),
                    )),
                    info_line,
                ])
                .style(style)
            } else {
                Row::new(vec![
                    Line::from(Span::styled(st_label, Style::new().fg(st_color))),
                    Line::from(Span::raw(title)),
                    Line::from(audit_cell(summary, state)),
                    info_line,
                ])
                .style(style)
            }
        })
        .collect();

    let widths: Vec<Constraint> = if wide {
        vec![
            Constraint::Length(5),
            Constraint::Min(18),
            Constraint::Length(17),
            Constraint::Length(8),
            Constraint::Length(11),
            Constraint::Length(12),
        ]
    } else {
        vec![
            Constraint::Length(5),
            Constraint::Min(16),
            Constraint::Length(8),
            Constraint::Length(13),
        ]
    };

    let table = Table::new(table_rows, widths).header(header).block(block);
    frame.render_widget(table, area);
}

fn render_sidebar(frame: &mut Frame<'_>, area: Rect, state: &AppState) {
    let splits = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Percentage(42), Constraint::Percentage(58)])
        .split(area);

    let project_items: Vec<ListItem<'_>> = if state.inbox.projects.is_empty() {
        vec![ListItem::new(Line::from(Span::styled(
            "No projects",
            muted_style(),
        )))]
    } else {
        state
            .inbox
            .projects
            .iter()
            .map(|proj| {
                let selected =
                    state.inbox.selected_project.as_deref() == Some(proj.project.as_str());
                let style = if selected {
                    selected_style()
                } else {
                    Style::new().fg(FG_TEXT)
                };
                ListItem::new(Line::from(vec![
                    Span::styled(truncate_chars(&proj.project, 22), style),
                    Span::styled(
                        format!("  {}", proj.open_reviews),
                        Style::new().fg(FG_ACCENT),
                    ),
                ]))
            })
            .collect()
    };
    frame.render_widget(
        List::new(project_items).block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(border_style())
                .padding(Padding::horizontal(1))
                .title(" Projects "),
        ),
        splits[0],
    );

    let activity_items: Vec<ListItem<'_>> = if state.inbox.recent_activity.is_empty() {
        vec![ListItem::new(Line::from(Span::styled(
            "No recent activity",
            muted_style(),
        )))]
    } else {
        state
            .inbox
            .recent_activity
            .iter()
            .take(splits[1].height.saturating_sub(2) as usize)
            .map(|item| {
                let text = if item.title.is_empty() {
                    &item.action
                } else {
                    &item.title
                };
                ListItem::new(Line::from(vec![
                    Span::styled("· ", Style::new().fg(FG_ERROR)),
                    Span::styled(single_line_excerpt(text, 28), muted_style()),
                ]))
            })
            .collect()
    };
    frame.render_widget(
        List::new(activity_items).block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(border_style())
                .padding(Padding::horizontal(1))
                .title(" Activity "),
        ),
        splits[1],
    );
}
