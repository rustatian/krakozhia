use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Padding, Paragraph, Row, Table, Wrap};

use crate::state::AppState;

use super::layout::ScrollRegion;
use super::markdown::render_markdown;
use super::theme::{
    BG_PANEL, FG_ACCENT, FG_ERROR, FG_MUTED, FG_PURPLE, FG_SUCCESS, border_style, muted_style,
    render_vertical_scrollbar, sanitize_terminal_text, scroll_title_suffix, single_line_excerpt,
    truncate_chars, wrapped_line_count,
};

use super::{CachedLines, ContentHash, OverviewRenderKeyRef, RenderCache, borrow_cached_lines};

/// Renders the full-width `3:Overview` view with scrollable summaries, tests, and design doc hint.
pub fn render_overview(
    frame: &mut Frame<'_>,
    area: Rect,
    state: &AppState,
    layout: &mut Option<ScrollRegion>,
    cache: &mut RenderCache,
) {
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

    render_notes(frame, outer[0], state, layout, cache);

    frame.render_widget(
        Paragraph::new(truncate_chars(
            " j/k/Wheel:Scroll  d:Design Doc",
            outer[1].width as usize,
        ))
        .style(Style::new().bg(BG_PANEL).fg(FG_MUTED)),
        outer[1],
    );
}

fn overview_content_hash(
    step_summary_md: &str,
    summary_md: &str,
    design_doc_empty: bool,
    compact_tests: Option<&[crate::api::ReviewTestEntry]>,
) -> u64 {
    let mut hasher = ContentHash::new();
    hasher.write_str(step_summary_md);
    hasher.write_str(summary_md);
    hasher.write_bool(design_doc_empty);
    if let Some(tests) = compact_tests {
        hasher.write_u64(tests.len() as u64);
        for entry in tests {
            hasher.write_bool(entry.passed);
            hasher.write_str(&entry.command);
            hasher.write_str(&entry.scope);
            hasher.write_str(&entry.summary);
        }
    }
    hasher.finish()
}

fn render_notes(
    frame: &mut Frame<'_>,
    area: Rect,
    state: &AppState,
    layout: &mut Option<ScrollRegion>,
    cache: &mut RenderCache,
) {
    let Some(detail_state) = state.detail.as_ref() else {
        return;
    };
    let Some(detail) = detail_state.detail.as_ref() else {
        return;
    };
    let rev = &detail.revision;
    let design_doc_empty = detail.review.design_doc_md.trim().is_empty();
    if area.height < 14 {
        let base_block = Block::default()
            .borders(Borders::ALL)
            .border_style(border_style())
            .padding(Padding::horizontal(1));
        let inner = base_block.inner(area);
        let key = OverviewRenderKeyRef {
            review_id: &detail.review.id,
            revision: rev.revision,
            width: inner.width,
            compact: true,
            content_hash: overview_content_hash(
                &rev.step_summary_md,
                &rev.summary_md,
                design_doc_empty,
                Some(&rev.tests),
            ),
        };
        let cached = cache.get_or_build_overview(key, || {
            let mut lines = Vec::new();
            if !rev.step_summary_md.trim().is_empty() {
                lines.push(Line::from(Span::styled(
                    "Step Summary",
                    Style::new().fg(FG_ACCENT).add_modifier(Modifier::BOLD),
                )));
                lines.extend(render_markdown(&rev.step_summary_md, inner.width));
                lines.push(Line::default());
            }
            lines.push(Line::from(Span::styled(
                "Revision Summary",
                Style::new().fg(FG_ACCENT).add_modifier(Modifier::BOLD),
            )));
            if rev.summary_md.trim().is_empty() {
                lines.push(Line::from(Span::styled(
                    "No summary provided.",
                    muted_style(),
                )));
            } else {
                lines.extend(render_markdown(&rev.summary_md, inner.width));
            }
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
            let total_lines = wrapped_line_count(&lines, inner.width);
            CachedLines { lines, total_lines }
        });
        let max_scroll = cached.total_lines.saturating_sub(inner.height as usize);
        let scroll = detail_state.overview_scroll.min(max_scroll);
        *layout = Some(ScrollRegion { area, max_scroll });
        let title = format!(
            " Overview / Tests{} ",
            scroll_title_suffix(scroll, max_scroll)
        );
        let block = base_block.title(title);
        frame.render_widget(
            Paragraph::new(borrow_cached_lines(&cached.lines))
                .wrap(Wrap { trim: false })
                .scroll((scroll.min(u16::MAX as usize) as u16, 0))
                .block(block),
            area,
        );
        render_vertical_scrollbar(frame, area, scroll, max_scroll);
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

    let base_block = Block::default()
        .borders(Borders::ALL)
        .border_style(border_style())
        .padding(Padding::new(2, 2, 1, 1));
    let overview_inner = base_block.inner(chunks[0]);

    let key = OverviewRenderKeyRef {
        review_id: &detail.review.id,
        revision: rev.revision,
        width: overview_inner.width,
        compact: false,
        content_hash: overview_content_hash(
            &rev.step_summary_md,
            &rev.summary_md,
            design_doc_empty,
            None,
        ),
    };
    let cached = cache.get_or_build_overview(key, || {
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
        let doc_hint = if design_doc_empty {
            "Design Doc: none (press d to view)"
        } else {
            "Design Doc: available (press d to open)"
        };
        summary_lines.push(Line::default());
        summary_lines.push(Line::from(Span::styled(
            doc_hint,
            Style::new().fg(FG_PURPLE),
        )));

        let total_lines = wrapped_line_count(&summary_lines, overview_inner.width);
        CachedLines {
            lines: summary_lines,
            total_lines,
        }
    });
    let max_scroll = cached
        .total_lines
        .saturating_sub(overview_inner.height as usize);
    let scroll = detail_state.overview_scroll.min(max_scroll);
    *layout = Some(ScrollRegion {
        area: chunks[0],
        max_scroll,
    });
    let title = format!(" Overview{} ", scroll_title_suffix(scroll, max_scroll));
    let overview_block = base_block.title(title);

    frame.render_widget(
        Paragraph::new(borrow_cached_lines(&cached.lines))
            .wrap(Wrap { trim: false })
            .scroll((scroll.min(u16::MAX as usize) as u16, 0))
            .block(overview_block),
        chunks[0],
    );
    render_vertical_scrollbar(frame, chunks[0], scroll, max_scroll);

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
