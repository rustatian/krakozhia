use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, List, ListItem, Padding, Paragraph, Row, Table};

use crate::state::{
    AppState, InboxStatusFilter, can_approve_summary, is_blocking_audit_status, is_review_closed,
};
use krakozhia_protocol::review::ReviewSummary;

use super::layout::{InboxLayout, ListRegion, ScrollRegion, StatusTabHit, clipped_row_rect};
use super::theme::{
    BG_PANEL, FG_ACCENT, FG_ERROR, FG_MUTED, FG_PURPLE, FG_SUCCESS, FG_TEXT, FG_WARNING,
    audit_status_badge, border_style, focused_border_style, muted_style, review_status_badge,
    sanitize_terminal_text, selected_style, single_line_excerpt, truncate_chars,
};

/// Renders the Reviews inbox with status tabs, filter bar, table, and optional sidebar.
pub fn render_inbox(frame: &mut Frame<'_>, area: Rect, state: &AppState, layout: &mut InboxLayout) {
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
    render_status_tabs(frame, chunks[1], state, layout);

    let body_area = super::inset_body(chunks[2]);
    if body_area.height >= 14 {
        let v_spacing = u16::from(body_area.height >= 20);
        let bands = Layout::default()
            .direction(Direction::Vertical)
            .spacing(v_spacing)
            .constraints([Constraint::Percentage(56), Constraint::Percentage(44)])
            .split(body_area);
        if bands[0].width >= 110 {
            let projects_w = (bands[0].width / 5).clamp(22, 32);
            let top = Layout::default()
                .direction(Direction::Horizontal)
                .spacing(1)
                .constraints([Constraint::Min(72), Constraint::Length(projects_w)])
                .split(bands[0]);
            render_reviews_table(frame, top[0], state, layout);
            render_projects(frame, top[1], state);
        } else {
            render_reviews_table(frame, bands[0], state, layout);
        }
        render_activity(frame, bands[1], state, layout);
    } else {
        render_reviews_table(frame, body_area, state, layout);
    }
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

fn render_status_tabs(
    frame: &mut Frame<'_>,
    area: Rect,
    state: &AppState,
    layout: &mut InboxLayout,
) {
    let pad = if area.width >= 90 { "  " } else { " " };
    let tabs_row = Rect::new(area.x, area.y, area.width, 1);
    let mut cursor_x = tabs_row.x.saturating_add(Span::raw(pad).width() as u16);
    let mut spans = vec![Span::raw(pad)];
    for filter in InboxStatusFilter::ALL {
        let active = state.inbox.status_filter == filter;
        let label = format!(" {} ", filter.label());
        let label_w = Span::raw(label.as_str()).width() as u16;
        if let Some(hit_area) = clipped_row_rect(tabs_row, cursor_x, tabs_row.y, label_w) {
            layout.status_tabs.push(StatusTabHit {
                area: hit_area,
                filter,
            });
        }
        cursor_x = cursor_x.saturating_add(label_w).saturating_add(1);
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

fn render_reviews_table(
    frame: &mut Frame<'_>,
    area: Rect,
    state: &AppState,
    layout: &mut InboxLayout,
) {
    let rows = state.inbox.filtered_reviews();
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(focused_border_style())
        .padding(Padding::horizontal(1))
        .title(format!(" Reviews ({}) ", rows.len()));
    let inner = block.inner(area);

    if rows.is_empty() {
        layout.reviews_list = Some(ListRegion {
            area,
            rows_area: Rect::default(),
            scroll_offset: 0,
            total_items: 0,
        });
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

    let rows_area = Rect::new(
        inner.x,
        inner.y.saturating_add(1),
        inner.width,
        inner.height.saturating_sub(1),
    );
    layout.reviews_list = Some(ListRegion {
        area,
        rows_area,
        scroll_offset: scroll,
        total_items: rows.len(),
    });
    let table = Table::new(table_rows, widths)
        .column_spacing(1)
        .header(header)
        .block(block);
    frame.render_widget(table, area);
}

fn activity_action_color(action: &str) -> ratatui::style::Color {
    let lower = action.to_ascii_lowercase();
    match lower.as_str() {
        "completed" | "approved" | "ready" => FG_SUCCESS,
        "failed" | "deleted" => FG_ERROR,
        "queued" | "changes_requested" => FG_WARNING,
        "fixes_approved" => FG_PURPLE,
        "reviewing" | "open" | "created" => FG_ACCENT,
        _ if lower.starts_with("awaiting_") => FG_WARNING,
        _ => FG_MUTED,
    }
}

fn render_projects(frame: &mut Frame<'_>, area: Rect, state: &AppState) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(border_style())
        .padding(Padding::horizontal(1))
        .title(" Projects ");
    let inner = block.inner(area);
    let name_w = inner.width.saturating_sub(6).max(8) as usize;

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
                    Span::styled(truncate_chars(&proj.project, name_w), style),
                    Span::styled(
                        format!("  {}", proj.open_reviews),
                        Style::new().fg(FG_ACCENT),
                    ),
                ]))
            })
            .collect()
    };
    frame.render_widget(List::new(project_items).block(block), area);
}

fn render_activity(frame: &mut Frame<'_>, area: Rect, state: &AppState, layout: &mut InboxLayout) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(border_style())
        .padding(Padding::horizontal(1))
        .title(" Activity ");
    let inner = block.inner(area);
    let inner_w = inner.width as usize;
    let max_visible = inner.height as usize;
    let total = state.inbox.recent_activity.len();
    let max_scroll = total.saturating_sub(max_visible);
    let scroll = state.inbox.activity_scroll.min(max_scroll);
    layout.activity = Some(ScrollRegion { area, max_scroll });

    let detail_cap = (inner_w / 3).clamp(16, 36);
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
            .skip(scroll)
            .take(max_visible.max(1))
            .map(|item| {
                let action = sanitize_terminal_text(item.action.trim());
                let action_color = activity_action_color(&action);
                let mut spans = vec![Span::styled("· ", Style::new().fg(action_color))];
                let mut used_w = 2usize;

                if !action.is_empty() {
                    let action_text = truncate_chars(&action, inner_w.saturating_sub(used_w));
                    used_w += action_text.chars().count();
                    spans.push(Span::styled(
                        action_text,
                        Style::new().fg(action_color).add_modifier(Modifier::BOLD),
                    ));
                }

                if !item.detail.trim().is_empty() && used_w + 2 < inner_w {
                    let avail = inner_w.saturating_sub(used_w + 2).min(detail_cap);
                    let detail_text = single_line_excerpt(&item.detail, avail);
                    if !detail_text.is_empty() {
                        spans.push(Span::raw("  "));
                        used_w += 2 + detail_text.chars().count();
                        spans.push(Span::styled(detail_text, Style::new().fg(FG_TEXT)));
                    }
                }

                let label = if item.title.trim().is_empty() {
                    item.project.as_str()
                } else {
                    item.title.as_str()
                };
                if !label.trim().is_empty() && used_w + 2 < inner_w {
                    let avail = inner_w.saturating_sub(used_w + 2);
                    let title_text = single_line_excerpt(label, avail);
                    if !title_text.is_empty() {
                        spans.push(Span::raw("  "));
                        spans.push(Span::styled(title_text, muted_style()));
                    }
                }
                ListItem::new(Line::from(spans))
            })
            .collect()
    };
    frame.render_widget(List::new(activity_items).block(block), area);
}
