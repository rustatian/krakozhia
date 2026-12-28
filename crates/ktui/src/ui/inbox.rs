use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Padding, Paragraph, Row, Table, Wrap};

use crate::state::{AppState, InboxStatusFilter, can_approve_summary, is_blocking_audit_status};
use krakozhia_protocol::review::{ReviewStatus, ReviewSummary};

use super::LayoutTier;
use super::theme::{
    FG_ACCENT, FG_ERROR, FG_MUTED, FG_SUCCESS, FG_WARNING, active_pill_style, audit_status_badge,
    bar_pad, border_style, focused_border_style, list_scroll_offset, muted_style, panel_style,
    render_vertical_scrollbar, review_status_badge, sanitize_terminal_text, selected_style,
    truncate_display_width, truncate_sanitized_display_width,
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
    let body = super::inset_body(chunks[2]);
    if LayoutTier::from_width(area.width) == LayoutTier::Compact {
        render_reviews_compact_list(frame, body, state);
    } else {
        render_reviews_table(frame, body, state);
    }
}

fn render_top_bar(frame: &mut Frame<'_>, area: Rect, state: &AppState) {
    let pad = bar_pad(area.width);
    let max_w = usize::from(area.width);
    let mut used_w = 0usize;
    let mut spans = Vec::new();
    let title_text = if area.width >= 60 {
        format!("{pad}Krakozhia Reviews ")
    } else {
        format!("{pad}Krakozhia ")
    };
    let title_span = Span::styled(
        truncate_display_width(&title_text, max_w),
        Style::new().fg(FG_ACCENT).add_modifier(Modifier::BOLD),
    );
    used_w += title_span.width();
    spans.push(title_span);

    if state.inbox.has_snapshot {
        let in_work_count = state
            .inbox
            .reviews
            .iter()
            .filter(|r| !r.review.status.is_closed())
            .count();
        let approved_count = state.inbox.reviews.len().saturating_sub(in_work_count);
        let counts_text = if area.width >= 60 {
            format!("({in_work_count} in work, {approved_count} approved) ")
        } else {
            format!("({in_work_count}/{approved_count}) ")
        };
        let counts_span = Span::styled(counts_text, muted_style());
        if used_w + counts_span.width() <= max_w {
            used_w += counts_span.width();
            spans.push(counts_span);
        }
    }
    let avail = max_w.saturating_sub(used_w);
    if avail >= 3 {
        let filter_raw = if state.inbox.search_query.is_empty() {
            "/:filter".to_string()
        } else {
            format!("/{}", truncate_display_width(&state.inbox.search_query, 28))
        };
        let filter_label = truncate_display_width(&filter_raw, avail);
        spans.push(Span::styled(
            filter_label,
            if state.inbox.search_query.is_empty() {
                muted_style()
            } else {
                Style::new().fg(FG_WARNING).add_modifier(Modifier::BOLD)
            },
        ));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)).style(panel_style()), area);
}

fn render_status_tabs(frame: &mut Frame<'_>, area: Rect, state: &AppState) {
    let mut spans = if area.width >= 24 {
        vec![Span::raw(bar_pad(area.width))]
    } else {
        Vec::new()
    };
    let use_full = area.width >= 48;
    let padded_pills = area.width >= 34;
    for (idx, filter) in InboxStatusFilter::ALL.iter().enumerate() {
        let style = if state.inbox.status_filter == *filter {
            active_pill_style()
        } else {
            Style::new().fg(FG_MUTED)
        };
        let raw_label = if use_full {
            filter.label()
        } else {
            filter.compact_label()
        };
        let text = if padded_pills {
            format!(" {raw_label} ")
        } else {
            raw_label.to_string()
        };
        spans.push(Span::styled(text, style));
        if idx + 1 < InboxStatusFilter::ALL.len() {
            spans.push(Span::raw(" "));
        }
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

const STATUS_W: u16 = 4;
const WIDE_AUDIT_W: u16 = 9;
const NARROW_AUDIT_W: u16 = 7;
const WIDE_DIFF_W: u16 = 12;
const WIDE_INFO_W: u16 = 8;
const NARROW_INFO_W: u16 = 10;
const COL_SPACING: u16 = 1;
const PROJECT_HEADER_W: usize = 7;
const BRANCH_HEADER_W: usize = 6;
const MIN_TITLE_W: u16 = 14;
const MIN_PROJECT_CAP: usize = 10;
const MAX_PROJECT_CAP: usize = 24;
const MIN_BRANCH_CAP: usize = 14;
const RULE_12: &str = "────────────";

fn fixed_rule(width: u16) -> &'static str {
    let bytes = usize::from(width).min(12) * '─'.len_utf8();
    &RULE_12[..bytes]
}

fn sanitized_project_text(raw: &str) -> String {
    let clean = sanitize_terminal_text(raw);
    let trimmed = clean.trim();
    if trimmed.is_empty() {
        "-".to_string()
    } else {
        trimmed.to_string()
    }
}

struct ColumnConstraints {
    items: [Constraint; 7],
    len: usize,
}

impl ColumnConstraints {
    fn as_slice(&self) -> &[Constraint] {
        &self.items[..self.len]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct InboxTableColumns {
    wide: bool,
    project_w: u16,
    title_w: u16,
    branch_w: u16,
}

impl InboxTableColumns {
    const fn col_count(self) -> usize {
        if self.wide { 7 } else { 6 }
    }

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
            STATUS_W + WIDE_AUDIT_W + WIDE_DIFF_W + WIDE_INFO_W + COL_SPACING * 6
        } else {
            STATUS_W + NARROW_AUDIT_W + NARROW_INFO_W + COL_SPACING * 5
        }
    }

    const fn header_cells(self) -> &'static [&'static str] {
        if self.wide {
            &["St", "Project", "Title", "Branch", "Audit", "Diff", "Info"]
        } else {
            &["St", "Project", "Title", "Branch", "Audit", "Info"]
        }
    }

    fn compute(
        wide: bool,
        inner_width: u16,
        longest_project: usize,
        longest_branch: usize,
    ) -> Self {
        let fixed = Self::fixed_width(wide);
        let flex = inner_width.saturating_sub(fixed);
        let min_title = MIN_TITLE_W.min(flex);
        let meta_budget = flex.saturating_sub(min_title);

        let longest_project = longest_project.max(PROJECT_HEADER_W);
        let longest_branch = longest_branch.max(BRANCH_HEADER_W);

        // Keep room for Branch so a long Project name does not collapse Branch in narrow viewports.
        let min_branch = (BRANCH_HEADER_W as u16).min(meta_budget / 2);
        let max_project_allowed = meta_budget.saturating_sub(min_branch);
        let project_cap = ((usize::from(flex) * 24) / 100).clamp(MIN_PROJECT_CAP, MAX_PROJECT_CAP);
        let project_w = (longest_project.min(project_cap) as u16).min(max_project_allowed);

        let max_branch_allowed = meta_budget.saturating_sub(project_w);
        let title_and_branch = flex.saturating_sub(project_w);
        let branch_cap = ((usize::from(title_and_branch) * 40) / 100).max(MIN_BRANCH_CAP);
        let branch_w = (longest_branch.min(branch_cap) as u16).min(max_branch_allowed);

        let title_w = flex.saturating_sub(project_w).saturating_sub(branch_w);
        Self {
            wide,
            project_w,
            title_w,
            branch_w,
        }
    }

    const fn constraints(self) -> ColumnConstraints {
        if self.wide {
            ColumnConstraints {
                items: [
                    Constraint::Length(STATUS_W),
                    Constraint::Length(self.project_w),
                    Constraint::Length(self.title_w),
                    Constraint::Length(self.branch_w),
                    Constraint::Length(WIDE_AUDIT_W),
                    Constraint::Length(WIDE_DIFF_W),
                    Constraint::Length(WIDE_INFO_W),
                ],
                len: 7,
            }
        } else {
            ColumnConstraints {
                items: [
                    Constraint::Length(STATUS_W),
                    Constraint::Length(self.project_w),
                    Constraint::Length(self.title_w),
                    Constraint::Length(self.branch_w),
                    Constraint::Length(NARROW_AUDIT_W),
                    Constraint::Length(NARROW_INFO_W),
                    Constraint::Length(0),
                ],
                len: 6,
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
    let title_max = usize::from(cols.title_w);
    let shown_label = truncate_display_width(label, title_max);
    let label_width = Span::raw(shown_label.as_str()).width();
    let mut title_spans = vec![Span::styled(shown_label, label_style)];
    if title_max > label_width + 1 {
        title_spans.push(Span::raw(" "));
        title_spans.push(Span::styled(
            "─".repeat(title_max - label_width - 1),
            rule_style,
        ));
    }

    let mut cells = Vec::with_capacity(cols.col_count());
    cells.push(Line::from(Span::styled(fixed_rule(STATUS_W), rule_style)));
    cells.push(Line::from(Span::styled(
        "─".repeat(usize::from(cols.project_w)),
        rule_style,
    )));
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
    let is_approved = summary.review.status == ReviewStatus::Approved;
    let dim_approved = is_approved && !is_selected;
    let dim_style = muted_style().add_modifier(Modifier::DIM);
    let secondary_style = if dim_approved {
        dim_style
    } else {
        muted_style()
    };

    let project = truncate_sanitized_display_width(
        &sanitized_project_text(&summary.review.project),
        usize::from(cols.project_w),
    );
    let title_prefix = if can_approve_summary(summary) {
        "✓ "
    } else {
        ""
    };
    let title = if title_prefix.is_empty() {
        truncate_display_width(&summary.review.title, usize::from(cols.title_w))
    } else {
        let mut raw = String::with_capacity(title_prefix.len() + summary.review.title.len());
        raw.push_str(title_prefix);
        raw.push_str(&summary.review.title);
        truncate_display_width(&raw, usize::from(cols.title_w))
    };
    let branch = truncate_display_width(&summary.review.branch, usize::from(cols.branch_w));
    let actionable_count = summary.audit_summary.as_ref().map_or(0, |a| {
        a.confirmed_count
            .max(0)
            .saturating_add(a.unverified_count.max(0))
            .saturating_add(a.disputed_count.max(0))
    });
    let disputed_count = summary
        .audit_summary
        .as_ref()
        .map_or(0, |a| a.disputed_count.max(0));
    let info_budget = usize::from(cols.info_w());
    let mut info_parts = Vec::new();
    let mut info_used = 0usize;
    if actionable_count > 0 {
        let count_style = if dim_approved {
            dim_style
        } else {
            Style::new().fg(FG_ACCENT).add_modifier(Modifier::BOLD)
        };
        let label = format!("f:{actionable_count}");
        info_used += label.len();
        info_parts.push(Span::styled(label, count_style));
    }
    if disputed_count > 0 && !dim_approved {
        let disp_label = format!("!{disputed_count}");
        let sep = usize::from(!info_parts.is_empty());
        if info_used + sep + disp_label.len() <= info_budget {
            if sep > 0 {
                info_parts.push(Span::raw(" "));
            }
            info_used += sep + disp_label.len();
            info_parts.push(Span::styled(
                disp_label,
                Style::new().fg(FG_ERROR).add_modifier(Modifier::BOLD),
            ));
        }
    }
    if summary.has_warnings {
        let sep = usize::from(!info_parts.is_empty());
        let warn_label = if info_used + sep + 4 <= info_budget {
            Some("WARN")
        } else if info_used + sep + 2 <= info_budget {
            Some("!W")
        } else {
            None
        };
        if let Some(label) = warn_label {
            if sep > 0 {
                info_parts.push(Span::raw(" "));
            }
            info_used += sep + label.len();
            info_parts.push(Span::styled(
                label,
                Style::new().fg(FG_WARNING).add_modifier(Modifier::BOLD),
            ));
        }
    }
    if !cols.wide && (summary.added_lines > 0 || summary.deleted_lines > 0) {
        let diff_label = format!("+{}", summary.added_lines);
        let sep = usize::from(!info_parts.is_empty());
        if info_used + sep + diff_label.len() <= info_budget {
            if sep > 0 {
                info_parts.push(Span::raw(" "));
            }
            info_parts.push(Span::styled(diff_label, secondary_style));
        }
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

    let mut cells = Vec::with_capacity(cols.col_count());
    cells.push(Line::from(status_span));
    cells.push(Line::from(Span::styled(project, secondary_style)));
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

fn inbox_section_title(status_filter: InboxStatusFilter, count: usize) -> String {
    match status_filter {
        InboxStatusFilter::Active => format!(" In Work ({count}) "),
        InboxStatusFilter::Open => format!(" Open ({count}) "),
        InboxStatusFilter::Changes => format!(" Changes ({count}) "),
        InboxStatusFilter::Approved => format!(" Approved ({count}) "),
        InboxStatusFilter::All => format!(" All Reviews ({count}) "),
    }
}

fn inbox_empty_message(state: &AppState) -> &'static str {
    if state.inbox.loading {
        "Loading reviews..."
    } else if !state.connected && !state.inbox.has_snapshot {
        "Disconnected from Temporal. Press r to retry."
    } else {
        "No reviews match the current filter."
    }
}

fn compact_row_height(row: &InboxDisplayRow<'_>) -> usize {
    match row {
        InboxDisplayRow::Section { .. } => 1,
        InboxDisplayRow::Review { .. } => 2,
    }
}

struct CompactScroll {
    start_row: usize,
    scroll_lines: usize,
    total_lines: usize,
}

fn compute_compact_scroll(
    display_rows: &[InboxDisplayRow<'_>],
    selected_display_idx: usize,
    visible_h: usize,
) -> CompactScroll {
    let mut tops = Vec::with_capacity(display_rows.len());
    let mut total_lines = 0usize;
    for row in display_rows {
        tops.push(total_lines);
        total_lines += compact_row_height(row);
    }
    if total_lines <= visible_h || display_rows.is_empty() || visible_h == 0 {
        return CompactScroll {
            start_row: 0,
            scroll_lines: 0,
            total_lines,
        };
    }

    let sel_idx = selected_display_idx.min(display_rows.len() - 1);
    let sel_top = tops[sel_idx];
    let sel_bottom = sel_top + compact_row_height(&display_rows[sel_idx]);
    let mut target_top = sel_bottom.saturating_sub(visible_h);
    if sel_idx > 0
        && matches!(display_rows[sel_idx - 1], InboxDisplayRow::Section { .. })
        && tops[sel_idx - 1] < sel_top
        && sel_bottom.saturating_sub(tops[sel_idx - 1]) <= visible_h
        && target_top > tops[sel_idx - 1]
    {
        target_top = tops[sel_idx - 1];
    }

    let start_row = tops
        .iter()
        .position(|&top| top >= target_top)
        .unwrap_or(sel_idx);
    CompactScroll {
        start_row,
        scroll_lines: tops[start_row],
        total_lines,
    }
}

fn push_meta_span(
    spans: &mut Vec<Span<'static>>,
    used_w: &mut usize,
    max_w: usize,
    text: String,
    style: Style,
) {
    let sep = usize::from(!spans.is_empty());
    let w = Span::raw(text.as_str()).width();
    if *used_w + sep + w <= max_w {
        if sep > 0 {
            spans.push(Span::raw(" "));
        }
        *used_w += sep + w;
        spans.push(Span::styled(text, style));
    }
}

fn render_reviews_compact_list(frame: &mut Frame<'_>, area: Rect, state: &AppState) {
    let rows = state.inbox.filtered_reviews();
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(focused_border_style())
        .padding(Padding::ZERO)
        .title(inbox_section_title(state.inbox.status_filter, rows.len()));
    let inner = block.inner(area);
    if rows.is_empty() {
        frame.render_widget(
            Paragraph::new(inbox_empty_message(state))
                .style(muted_style())
                .wrap(Wrap { trim: false })
                .block(block),
            area,
        );
        return;
    }

    let display_rows = build_display_rows(state.inbox.status_filter, &rows);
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
    let visible_h = usize::from(inner.height);
    let scroll = compute_compact_scroll(&display_rows, selected_display_idx, visible_h);
    let max_scroll_lines = scroll.total_lines.saturating_sub(visible_h);
    let max_w = usize::from(inner.width);

    frame.render_widget(block, area);
    let mut y = inner.y;
    let y_end = inner.y.saturating_add(inner.height);
    for row in display_rows.iter().skip(scroll.start_row) {
        if y >= y_end {
            break;
        }
        match row {
            InboxDisplayRow::Section { label, approved } => {
                let label_style = if *approved {
                    Style::new().fg(FG_SUCCESS).add_modifier(Modifier::DIM)
                } else {
                    Style::new().fg(FG_ACCENT).add_modifier(Modifier::BOLD)
                };
                let shown = truncate_display_width(label, max_w.saturating_sub(3));
                let used = 3 + Span::raw(shown.as_str()).width();
                let fill = max_w.saturating_sub(used + 1);
                let mut spans = vec![
                    Span::styled("── ", border_style()),
                    Span::styled(shown, label_style),
                ];
                if fill > 0 {
                    spans.push(Span::raw(" "));
                    spans.push(Span::styled("─".repeat(fill), border_style()));
                }
                frame.render_widget(Line::from(spans), Rect::new(inner.x, y, inner.width, 1));
                y = y.saturating_add(1);
            }
            InboxDisplayRow::Review {
                review_idx,
                summary,
            } => {
                let is_selected = *review_idx == selected;
                let is_approved = summary.review.status == ReviewStatus::Approved;
                let dim_approved = is_approved && !is_selected;
                let dim_style = muted_style().add_modifier(Modifier::DIM);
                let secondary_style = if dim_approved {
                    dim_style
                } else {
                    muted_style()
                };
                let row_style = if is_selected {
                    selected_style()
                } else if is_approved {
                    dim_style
                } else {
                    Style::default()
                };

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
                let title_raw = if can_approve_summary(summary) {
                    format!("✓ {}", summary.review.title)
                } else {
                    summary.review.title.clone()
                };
                let prefix_w = status_span.width() + 1;
                let title_text = truncate_display_width(&title_raw, max_w.saturating_sub(prefix_w));
                let title_span = if dim_approved {
                    Span::styled(title_text, dim_style)
                } else {
                    Span::raw(title_text)
                };
                let line1 = Line::from(vec![status_span, Span::raw(" "), title_span]);
                frame.render_widget(
                    Paragraph::new(line1).style(row_style),
                    Rect::new(inner.x, y, inner.width, 1),
                );
                y = y.saturating_add(1);
                if y >= y_end {
                    break;
                }

                let mut line2_spans = vec![Span::raw("  ")];
                let mut used_w = 2usize;
                let project_text = sanitized_project_text(&summary.review.project);
                let proj_cap = max_w.saturating_sub(14).max(6);
                let proj_shown = truncate_display_width(&project_text, proj_cap);
                used_w += Span::raw(proj_shown.as_str()).width();
                line2_spans.push(Span::styled(proj_shown, secondary_style));

                let audit_span = audit_cell(summary, state);
                let audit_text = audit_span.content.to_string();
                let audit_style = if dim_approved {
                    dim_style
                } else {
                    audit_span.style
                };
                if audit_text != "-" {
                    push_meta_span(
                        &mut line2_spans,
                        &mut used_w,
                        max_w,
                        audit_text,
                        audit_style,
                    );
                }

                let actionable_count = summary.audit_summary.as_ref().map_or(0, |a| {
                    a.confirmed_count
                        .max(0)
                        .saturating_add(a.unverified_count.max(0))
                        .saturating_add(a.disputed_count.max(0))
                });
                if actionable_count > 0 {
                    let count_style = if dim_approved {
                        dim_style
                    } else {
                        Style::new().fg(FG_ACCENT).add_modifier(Modifier::BOLD)
                    };
                    push_meta_span(
                        &mut line2_spans,
                        &mut used_w,
                        max_w,
                        format!("f:{actionable_count}"),
                        count_style,
                    );
                }
                let disputed_count = summary
                    .audit_summary
                    .as_ref()
                    .map_or(0, |a| a.disputed_count.max(0));
                if disputed_count > 0 && !dim_approved {
                    push_meta_span(
                        &mut line2_spans,
                        &mut used_w,
                        max_w,
                        format!("!{disputed_count}"),
                        Style::new().fg(FG_ERROR).add_modifier(Modifier::BOLD),
                    );
                }
                if summary.has_warnings {
                    push_meta_span(
                        &mut line2_spans,
                        &mut used_w,
                        max_w,
                        "WARN".to_string(),
                        Style::new().fg(FG_WARNING).add_modifier(Modifier::BOLD),
                    );
                }
                let rem = max_w.saturating_sub(used_w + 1);
                if rem >= 5 {
                    let branch = truncate_display_width(&summary.review.branch, rem);
                    if !branch.is_empty() {
                        line2_spans.push(Span::raw(" "));
                        line2_spans.push(Span::styled(branch, secondary_style));
                    }
                }
                frame.render_widget(
                    Paragraph::new(Line::from(line2_spans)).style(row_style),
                    Rect::new(inner.x, y, inner.width, 1),
                );
                y = y.saturating_add(1);
            }
        }
    }
    render_vertical_scrollbar(frame, area, scroll.scroll_lines, max_scroll_lines);
}

fn render_reviews_table(frame: &mut Frame<'_>, area: Rect, state: &AppState) {
    let rows = state.inbox.filtered_reviews();
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(focused_border_style())
        .padding(Padding::horizontal(1))
        .title(inbox_section_title(state.inbox.status_filter, rows.len()));
    let inner = block.inner(area);

    if rows.is_empty() {
        frame.render_widget(
            Paragraph::new(inbox_empty_message(state))
                .style(muted_style())
                .block(block),
            area,
        );
        return;
    }

    let wide = area.width >= 96;
    let longest_project = rows
        .iter()
        .map(|r| {
            let clean = sanitized_project_text(&r.review.project);
            Span::raw(clean.as_str()).width()
        })
        .max()
        .unwrap_or(PROJECT_HEADER_W);
    let longest_branch = rows
        .iter()
        .map(|r| {
            let clean = sanitize_terminal_text(&r.review.branch);
            Span::raw(clean.as_str()).width()
        })
        .max()
        .unwrap_or(BRANCH_HEADER_W);
    let cols = InboxTableColumns::compute(wide, inner.width, longest_project, longest_branch);

    let header = Row::new(cols.header_cells().iter().copied())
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inbox_table_columns_fit_and_protect_title_and_branch() {
        struct Case {
            name: &'static str,
            wide: bool,
            inner_width: u16,
            longest_project: usize,
            longest_branch: usize,
            expected_project: u16,
            expected_title: u16,
            expected_branch: u16,
        }

        let cases = [
            Case {
                name: "zero inner width",
                wide: false,
                inner_width: 0,
                longest_project: 9,
                longest_branch: 12,
                expected_project: 0,
                expected_title: 0,
                expected_branch: 0,
            },
            Case {
                name: "ultra narrow reserves title first",
                wide: false,
                inner_width: 36,
                longest_project: 15,
                longest_branch: 20,
                expected_project: 0,
                expected_title: 10,
                expected_branch: 0,
            },
            Case {
                name: "narrow meta_budget/2 branch reservation",
                wide: false,
                inner_width: 50,
                longest_project: 20,
                longest_branch: 20,
                expected_project: 5,
                expected_title: 14,
                expected_branch: 5,
            },
            Case {
                name: "narrow BRANCH_HEADER_W reservation",
                wide: false,
                inner_width: 54,
                longest_project: 20,
                longest_branch: 20,
                expected_project: 8,
                expected_title: 14,
                expected_branch: 6,
            },
            Case {
                name: "tight narrow splits meta between project and branch",
                wide: false,
                inner_width: 56,
                longest_project: 20,
                longest_branch: 20,
                expected_project: 10,
                expected_title: 14,
                expected_branch: 6,
            },
            Case {
                name: "standard 80-col narrow",
                wide: false,
                inner_width: 76,
                longest_project: 9,
                longest_branch: 14,
                expected_project: 9,
                expected_title: 27,
                expected_branch: 14,
            },
            Case {
                name: "standard 80-col caps long project and branch",
                wide: false,
                inner_width: 76,
                longest_project: 30,
                longest_branch: 35,
                expected_project: 12,
                expected_title: 23,
                expected_branch: 15,
            },
            Case {
                name: "wide 120-col short metadata uses header widths",
                wide: true,
                inner_width: 112,
                longest_project: 1,
                longest_branch: 4,
                expected_project: 7,
                expected_title: 60,
                expected_branch: 6,
            },
            Case {
                name: "wide 160-col caps huge project",
                wide: true,
                inner_width: 152,
                longest_project: 40,
                longest_branch: 31,
                expected_project: 24,
                expected_title: 58,
                expected_branch: 31,
            },
        ];

        for case in cases {
            let cols = InboxTableColumns::compute(
                case.wide,
                case.inner_width,
                case.longest_project,
                case.longest_branch,
            );
            assert_eq!(
                cols,
                InboxTableColumns {
                    wide: case.wide,
                    project_w: case.expected_project,
                    title_w: case.expected_title,
                    branch_w: case.expected_branch,
                },
                "{}",
                case.name
            );
            assert_eq!(
                cols.project_w + cols.title_w + cols.branch_w,
                case.inner_width
                    .saturating_sub(InboxTableColumns::fixed_width(case.wide)),
                "{} flex sum",
                case.name
            );
            assert_eq!(
                cols.constraints().as_slice().len(),
                cols.header_cells().len(),
                "{} header count",
                case.name
            );
            assert_eq!(
                cols.constraints().as_slice().len(),
                cols.col_count(),
                "{} col count",
                case.name
            );
        }
    }
}
