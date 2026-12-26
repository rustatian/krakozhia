use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Padding, Paragraph, Row, Table};

use crate::state::{
    AppState, InboxStatusFilter, can_approve_summary, is_blocking_audit_status, is_review_closed,
};
use krakozhia_protocol::review::ReviewSummary;

use super::theme::{
    BG_PANEL, FG_ACCENT, FG_MUTED, FG_TEXT, FG_WARNING, audit_status_badge, border_style,
    focused_border_style, muted_style, review_status_badge, sanitize_terminal_text, selected_style,
    truncate_chars,
};

/// Renders the full-height Reviews inbox with status tabs, search prompt, and table.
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
    render_reviews_table(frame, super::inset_body(chunks[2]), state);
}

fn render_top_bar(frame: &mut Frame<'_>, area: Rect, state: &AppState) {
    let pad = if area.width >= 90 { "  " } else { " " };
    let mut spans = vec![Span::styled(
        format!("{pad}Krakozhia Reviews "),
        Style::new().fg(FG_ACCENT).add_modifier(Modifier::BOLD),
    )];
    if state.inbox.has_snapshot {
        spans.push(Span::styled(
            format!("({} total) ", state.inbox.reviews.len()),
            muted_style(),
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
    if !is_review_closed(summary.review.status) && is_blocking_audit_status(audit.status) {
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
    let inner = block.inner(area);

    if rows.is_empty() {
        let message = if state.inbox.loading {
            "Loading reviews..."
        } else if !state.connected && !state.inbox.has_snapshot {
            "Disconnected from Temporal. Press r to retry."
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
    let fixed: u16 = if wide { 39 } else { 28 };
    let flex = inner.width.saturating_sub(fixed);
    let longest_branch = rows
        .iter()
        .map(|r| sanitize_terminal_text(&r.review.branch).chars().count())
        .max()
        .unwrap_or(6)
        .max(6);
    let branch_cap = ((usize::from(flex) * 42) / 100).max(16);
    let min_title = 14u16.min(flex);
    let max_branch_allowed = flex.saturating_sub(min_title);
    let branch_w = (longest_branch.min(branch_cap) as u16)
        .min(max_branch_allowed)
        .max(10u16.min(max_branch_allowed));
    let title_w = flex.saturating_sub(branch_w);
    let title_max = title_w.max(8) as usize;
    let branch_max = branch_w.max(6) as usize;

    let header_cells = if wide {
        vec!["St", "Title", "Branch", "Audit", "Diff", "Info"]
    } else {
        vec!["St", "Title", "Branch", "Audit", "Info"]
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
                truncate_chars(&summary.review.title, title_max)
            );
            let branch = truncate_chars(&summary.review.branch, branch_max);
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
                    Line::from(Span::styled(branch, muted_style())),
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
                    Line::from(Span::styled(branch, muted_style())),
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
            Constraint::Length(title_w),
            Constraint::Length(branch_w),
            Constraint::Length(9),
            Constraint::Length(12),
            Constraint::Length(8),
        ]
    } else {
        vec![
            Constraint::Length(5),
            Constraint::Length(title_w),
            Constraint::Length(branch_w),
            Constraint::Length(8),
            Constraint::Length(11),
        ]
    };

    let table = Table::new(table_rows, widths)
        .column_spacing(1)
        .header(header)
        .block(block);
    frame.render_widget(table, area);
}
