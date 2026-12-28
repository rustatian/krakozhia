use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Padding, Paragraph};

use crate::state::AppState;

use super::markdown::render_markdown;
use super::theme::{
    BG_PANEL, FG_ACCENT, FG_MUTED, FG_WARNING, border_style, muted_style, render_scrolled_lines,
    render_vertical_scrollbar, sanitize_terminal_text, scroll_title_suffix, truncate_chars,
    wrap_styled_lines,
};
use super::{COMPACT_MAX_WIDTH, RenderCache};

pub(super) fn render_overview(
    frame: &mut Frame<'_>,
    area: Rect,
    state: &AppState,
    overview_max_scroll: &mut Option<usize>,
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
    let Some(detail) = detail_state.detail.as_ref() else {
        frame.render_widget(
            Paragraph::new("Loading review...").style(muted_style()),
            area,
        );
        return;
    };

    let outer = Layout::default()
        .direction(Direction::Vertical)
        .spacing(u16::from(area.height >= 16))
        .constraints([Constraint::Min(4), Constraint::Length(1)])
        .split(area);

    let notes_area = outer[0];
    let rev = &detail.revision;
    let padding = if notes_area.width < COMPACT_MAX_WIDTH {
        Padding::ZERO
    } else if notes_area.height < 14 {
        Padding::horizontal(1)
    } else {
        Padding::new(2, 2, 1, 1)
    };
    let base_block = Block::default()
        .borders(Borders::ALL)
        .border_style(border_style())
        .padding(padding);
    let inner = base_block.inner(notes_area);

    let mut hasher = DefaultHasher::new();
    detail_state.warnings.hash(&mut hasher);
    rev.step_summary_md.hash(&mut hasher);
    rev.summary_md.hash(&mut hasher);
    let content_hash = hasher.finish();

    let cached = cache.get_or_build_overview(
        &detail.review.id,
        rev.revision,
        inner.width,
        content_hash,
        || {
            let mut lines = Vec::new();
            if !detail_state.warnings.is_empty() {
                lines.push(Line::from(Span::styled(
                    "Warnings",
                    Style::new().fg(FG_WARNING).add_modifier(Modifier::BOLD),
                )));
                for warning in &detail_state.warnings {
                    let single_line = warning
                        .lines()
                        .map(str::trim)
                        .filter(|line| !line.is_empty())
                        .collect::<Vec<_>>()
                        .join(" ");
                    let clean = sanitize_terminal_text(&single_line);
                    lines.push(Line::from(Span::styled(
                        format!("- {clean}"),
                        Style::new().fg(FG_WARNING),
                    )));
                }
                lines.push(Line::default());
            }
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
            wrap_styled_lines(lines, inner.width)
        },
    );
    let max_scroll = cached.len().saturating_sub(usize::from(inner.height));
    let scroll = detail_state.overview_scroll.min(max_scroll);
    *overview_max_scroll = Some(max_scroll);
    let title = format!(" Overview{} ", scroll_title_suffix(scroll, max_scroll));
    frame.render_widget(base_block.title(title), notes_area);
    render_scrolled_lines(frame, inner, cached, scroll);
    render_vertical_scrollbar(frame, notes_area, scroll, max_scroll);

    frame.render_widget(
        Paragraph::new(truncate_chars(
            " j/k/PgUp/PgDn:Scroll",
            outer[1].width as usize,
        ))
        .style(Style::new().bg(BG_PANEL).fg(FG_MUTED)),
        outer[1],
    );
}
