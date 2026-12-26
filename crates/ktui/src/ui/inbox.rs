use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Padding, Paragraph, Row, Table};

use crate::state::{AppState, InboxStatusFilter, can_approve_summary, is_blocking_audit_status};
use krakozhia_protocol::review::{ReviewStatus, ReviewSummary};

use super::theme::{
    FG_ACCENT, FG_MUTED, FG_SUCCESS, FG_WARNING, active_pill_style, audit_status_badge, bar_pad,
    border_style, focused_border_style, list_scroll_offset, muted_style, panel_style,
    review_status_badge, sanitize_terminal_text, selected_style, truncate_chars,
};

pub(super) fn render_inbox(frame: &mut Frame<'_>, area: Rect, state: &AppState) {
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
    let pad = bar_pad(area.width);
    let mut spans = vec![Span::styled(
        format!("{pad}Krakozhia Reviews "),
        Style::new().fg(FG_ACCENT).add_modifier(Modifier::BOLD),
    )];
    if state.inbox.has_snapshot {
        let in_work_count = state
            .inbox
            .reviews
            .iter()
            .filter(|r| !r.review.status.is_closed())
            .count();
        let approved_count = state.inbox.reviews.len().saturating_sub(in_work_count);
        spans.push(Span::styled(
            format!("({in_work_count} in work, {approved_count} approved) "),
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
    frame.render_widget(Paragraph::new(Line::from(spans)).style(panel_style()), area);
}

fn render_status_tabs(frame: &mut Frame<'_>, area: Rect, state: &AppState) {
    let mut spans = vec![Span::raw(bar_pad(area.width))];
    for filter in InboxStatusFilter::ALL {
        let style = if state.inbox.status_filter == filter {
            active_pill_style()
        } else {
            Style::new().fg(FG_MUTED)
        };
        spans.push(Span::styled(format!(" {} ", filter.label()), style));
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
    if !summary.review.status.is_closed() && is_blocking_audit_status(audit.status) {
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
    audit_status_badge(audit.status).span()
}

const STATUS_W: u16 = 5;
const WIDE_AUDIT_W: u16 = 9;
const NARROW_AUDIT_W: u16 = 8;
const WIDE_DIFF_W: u16 = 12;
const WIDE_INFO_W: u16 = 8;
const NARROW_INFO_W: u16 = 11;
const COL_SPACING: u16 = 1;
const RULE_12: &str = "────────────";

fn fixed_rule(width: u16) -> &'static str {
    let bytes = usize::from(width).min(12) * '─'.len_utf8();
    &RULE_12[..bytes]
}

struct ColumnConstraints {
    items: [Constraint; 6],
    len: usize,
}

impl ColumnConstraints {
    fn as_slice(&self) -> &[Constraint] {
        &self.items[..self.len]
    }
}

#[derive(Clone, Copy)]
struct InboxTableColumns {
    wide: bool,
    title_w: u16,
    branch_w: u16,
}

impl InboxTableColumns {
    const fn audit_w(self) -> u16 {
        if self.wide {
            WIDE_AUDIT_W
        } else {
            NARROW_AUDIT_W
        }
    }

    const fn info_w(self) -> u16 {
        if self.wide {
            WIDE_INFO_W
        } else {
            NARROW_INFO_W
        }
    }

    const fn fixed_width(wide: bool) -> u16 {
        if wide {
            STATUS_W + WIDE_AUDIT_W + WIDE_DIFF_W + WIDE_INFO_W + COL_SPACING * 5
        } else {
            STATUS_W + NARROW_AUDIT_W + NARROW_INFO_W + COL_SPACING * 4
        }
    }

    const fn constraints(self) -> ColumnConstraints {
        if self.wide {
            ColumnConstraints {
                items: [
                    Constraint::Length(STATUS_W),
                    Constraint::Length(self.title_w),
                    Constraint::Length(self.branch_w),
                    Constraint::Length(WIDE_AUDIT_W),
                    Constraint::Length(WIDE_DIFF_W),
                    Constraint::Length(WIDE_INFO_W),
                ],
                len: 6,
            }
        } else {
            ColumnConstraints {
                items: [
                    Constraint::Length(STATUS_W),
                    Constraint::Length(self.title_w),
                    Constraint::Length(self.branch_w),
                    Constraint::Length(NARROW_AUDIT_W),
                    Constraint::Length(NARROW_INFO_W),
                    Constraint::Length(0),
                ],
                len: 5,
            }
        }
    }
}

enum InboxDisplayRow<'a> {
    Section {
        label: String,
        approved: bool,
    },
    Review {
        review_idx: usize,
        summary: &'a ReviewSummary,
    },
}

fn build_display_rows<'a>(
    status_filter: InboxStatusFilter,
    rows: &[&'a ReviewSummary],
) -> Vec<InboxDisplayRow<'a>> {
    if status_filter != InboxStatusFilter::All {
        return rows
            .iter()
            .enumerate()
            .map(|(review_idx, summary)| InboxDisplayRow::Review {
                review_idx,
                summary,
            })
            .collect();
    }

    let in_work_count = rows
        .iter()
        .filter(|summary| !summary.review.status.is_closed())
        .count();
    let approved_count = rows.len().saturating_sub(in_work_count);
    let mut display_rows = Vec::with_capacity(
        rows.len() + usize::from(in_work_count > 0) + usize::from(approved_count > 0),
    );
    if in_work_count > 0 {
        display_rows.push(InboxDisplayRow::Section {
            label: format!("In Work ({in_work_count})"),
            approved: false,
        });
        display_rows.extend(
            rows.iter()
                .enumerate()
                .filter(|(_, summary)| !summary.review.status.is_closed())
                .map(|(review_idx, summary)| InboxDisplayRow::Review {
                    review_idx,
                    summary,
                }),
        );
    }
    if approved_count > 0 {
        display_rows.push(InboxDisplayRow::Section {
            label: format!("Approved ({approved_count})"),
            approved: true,
        });
        display_rows.extend(
            rows.iter()
                .enumerate()
                .filter(|(_, summary)| summary.review.status.is_closed())
                .map(|(review_idx, summary)| InboxDisplayRow::Review {
                    review_idx,
                    summary,
                }),
        );
    }
    display_rows
}

fn render_section_row(label: &str, approved: bool, cols: InboxTableColumns) -> Row<'static> {
    let rule_style = border_style();
    let label_style = if approved {
        Style::new().fg(FG_SUCCESS).add_modifier(Modifier::DIM)
    } else {
        Style::new().fg(FG_ACCENT).add_modifier(Modifier::BOLD)
    };
    let title_max = usize::from(cols.title_w.max(1));
    let shown_label = truncate_chars(label, title_max);
    let label_chars = shown_label.chars().count();
    let mut title_spans = vec![Span::styled(shown_label, label_style)];
    if title_max > label_chars + 1 {
        title_spans.push(Span::raw(" "));
        title_spans.push(Span::styled(
            "─".repeat(title_max - label_chars - 1),
            rule_style,
        ));
    }

    let mut cells = Vec::with_capacity(if cols.wide { 6 } else { 5 });
    cells.push(Line::from(Span::styled(fixed_rule(STATUS_W), rule_style)));
    cells.push(Line::from(title_spans));
    cells.push(Line::from(Span::styled(
        "─".repeat(usize::from(cols.branch_w)),
        rule_style,
    )));
    cells.push(Line::from(Span::styled(
        fixed_rule(cols.audit_w()),
        rule_style,
    )));
    if cols.wide {
        cells.push(Line::from(Span::styled(
            fixed_rule(WIDE_DIFF_W),
            rule_style,
        )));
    }
    cells.push(Line::from(Span::styled(
        fixed_rule(cols.info_w()),
        rule_style,
    )));
    Row::new(cells)
}

fn render_review_row<'a>(
    summary: &ReviewSummary,
    is_selected: bool,
    cols: InboxTableColumns,
    state: &AppState,
) -> Row<'a> {
    let title_max = cols.title_w.max(8) as usize;
    let branch_max = cols.branch_w.max(6) as usize;
    let is_approved = summary.review.status == ReviewStatus::Approved;
    let dim_approved = is_approved && !is_selected;
    let dim_style = muted_style().add_modifier(Modifier::DIM);
    let secondary_style = if dim_approved {
        dim_style
    } else {
        muted_style()
    };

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
        let count_style = if dim_approved {
            dim_style
        } else {
            Style::new().fg(FG_ACCENT).add_modifier(Modifier::BOLD)
        };
        info_parts.push(Span::styled(format!("f:{confirmed_count}"), count_style));
    }
    if !cols.wide && (summary.added_lines > 0 || summary.deleted_lines > 0) {
        if !info_parts.is_empty() {
            info_parts.push(Span::raw(" "));
        }
        info_parts.push(Span::styled(
            format!("+{}", summary.added_lines),
            secondary_style,
        ));
    }

    let status_badge = review_status_badge(summary.review.status);
    let status_span = if dim_approved {
        Span::styled(
            status_badge.label,
            Style::new()
                .fg(status_badge.color)
                .add_modifier(Modifier::DIM),
        )
    } else {
        status_badge.span()
    };
    let title_span = if dim_approved {
        Span::styled(title, dim_style)
    } else {
        Span::raw(title)
    };
    let audit_span = if dim_approved {
        Span::styled(audit_cell(summary, state).content, dim_style)
    } else {
        audit_cell(summary, state)
    };

    let mut cells = Vec::with_capacity(if cols.wide { 6 } else { 5 });
    cells.push(Line::from(status_span));
    cells.push(Line::from(title_span));
    cells.push(Line::from(Span::styled(branch, secondary_style)));
    cells.push(Line::from(audit_span));
    if cols.wide {
        cells.push(Line::from(Span::styled(
            format!("+{}/-{}", summary.added_lines, summary.deleted_lines),
            secondary_style,
        )));
    }
    cells.push(Line::from(info_parts));

    let style = if is_selected {
        selected_style()
    } else if is_approved {
        dim_style
    } else {
        Style::default()
    };
    Row::new(cells).style(style)
}

fn render_reviews_table(frame: &mut Frame<'_>, area: Rect, state: &AppState) {
    let rows = state.inbox.filtered_reviews();
    let table_title = match state.inbox.status_filter {
        InboxStatusFilter::Active => format!(" In Work ({}) ", rows.len()),
        InboxStatusFilter::Open => format!(" Open ({}) ", rows.len()),
        InboxStatusFilter::Changes => format!(" Changes ({}) ", rows.len()),
        InboxStatusFilter::Approved => format!(" Approved ({}) ", rows.len()),
        InboxStatusFilter::All => format!(" All Reviews ({}) ", rows.len()),
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(focused_border_style())
        .padding(Padding::horizontal(1))
        .title(table_title);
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
    let fixed = InboxTableColumns::fixed_width(wide);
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
    let cols = InboxTableColumns {
        wide,
        title_w,
        branch_w,
    };

    let header_cells: &[&str] = if wide {
        &["St", "Title", "Branch", "Audit", "Diff", "Info"]
    } else {
        &["St", "Title", "Branch", "Audit", "Info"]
    };
    let header = Row::new(header_cells.iter().copied())
        .style(Style::new().fg(FG_MUTED).add_modifier(Modifier::BOLD))
        .bottom_margin(0);

    let display_rows = build_display_rows(state.inbox.status_filter, &rows);
    let max_visible = area.height.saturating_sub(3) as usize;
    let selected = state.inbox.selected_index.min(rows.len().saturating_sub(1));
    let selected_display_idx = display_rows
        .iter()
        .position(|row| {
            matches!(
                row,
                InboxDisplayRow::Review { review_idx, .. } if *review_idx == selected
            )
        })
        .unwrap_or(0);
    let scroll = list_scroll_offset(selected_display_idx, max_visible);

    let table_rows: Vec<Row<'_>> = display_rows
        .iter()
        .skip(scroll)
        .take(max_visible.max(1))
        .map(|row| match row {
            InboxDisplayRow::Section { label, approved } => {
                render_section_row(label, *approved, cols)
            }
            InboxDisplayRow::Review {
                review_idx,
                summary,
            } => render_review_row(summary, *review_idx == selected, cols, state),
        })
        .collect();

    let constraints = cols.constraints();
    let table = Table::new(table_rows, constraints.as_slice().iter().copied())
        .column_spacing(COL_SPACING)
        .header(header)
        .block(block);
    frame.render_widget(table, area);
}
