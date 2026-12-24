use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};

use crate::state::{AppState, ModalState};

use super::layout::{ModalLayout, ScrollRegion};
use super::markdown::render_markdown;
use super::theme::{
    BG_PANEL, FG_ACCENT, FG_ERROR, FG_SUCCESS, FG_TEXT, FG_WARNING, centered_rect,
    focused_border_style, muted_style, render_scrolled_lines, sanitize_terminal_text,
    truncate_chars, wrap_styled_lines,
};
use super::{CachedLines, DesignDocRenderKeyRef, RenderCache};

/// Renders the active modal dialog over the current screen.
pub fn render_modal(
    frame: &mut Frame<'_>,
    area: Rect,
    state: &AppState,
    layout: &mut ModalLayout,
    cache: &mut RenderCache,
) {
    let Some(modal) = state.modal.as_ref() else {
        return;
    };
    if area.width < 16 || area.height < 7 {
        return;
    }

    match modal {
        ModalState::Help => render_help(frame, area, layout),
        ModalState::ConfirmDelete { review_id, title } => {
            render_confirm_delete(frame, area, review_id, title, layout);
        }
        ModalState::Search { query } => render_search(frame, area, query, layout),
        ModalState::DesignDoc { scroll } => {
            render_design_doc(frame, area, state, *scroll, layout, cache);
        }
        ModalState::ConfirmSendConfirmed(payload) => render_confirm_send_confirmed(
            frame,
            area,
            payload.finding_ids.len(),
            payload.pending_count,
            layout,
        ),
    }
}

fn modal_frame(
    frame: &mut Frame<'_>,
    area: Rect,
    percent_x: u16,
    percent_y: u16,
    title: &str,
    layout: &mut ModalLayout,
) -> Rect {
    let popup = centered_rect(percent_x, percent_y, area);
    layout.popup = Some(popup);
    frame.render_widget(Clear, popup);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(focused_border_style())
        .style(Style::new().bg(BG_PANEL).fg(FG_TEXT))
        .title(format!(" {title} "));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);
    inner
}

fn render_help(frame: &mut Frame<'_>, area: Rect, layout: &mut ModalLayout) {
    let inner = modal_frame(frame, area, 96, 92, "Keybindings", layout);
    let left = vec![
        Line::from(Span::styled(
            "Global / Detail",
            Style::new().fg(FG_ACCENT).add_modifier(Modifier::BOLD),
        )),
        Line::from("  1-3: Tab   Esc: Inbox   q: Quit"),
        Line::from("  ?: Help"),
        Line::default(),
        Line::from(Span::styled(
            "Inbox",
            Style::new().fg(FG_ACCENT).add_modifier(Modifier::BOLD),
        )),
        Line::from("  Tab/h/l: Status   /: Filter"),
        Line::from("  j/k: Move   Enter: Open"),
        Line::from("  a: Approve   A: Archive"),
        Line::from("  x: Cancel   D: Del"),
    ];
    let right = vec![
        Line::from(Span::styled(
            "1:Graph",
            Style::new().fg(FG_ACCENT).add_modifier(Modifier::BOLD),
        )),
        Line::from("  hjkl/Arrows: Select node"),
        Line::from("  Enter: Filter Findings"),
        Line::default(),
        Line::from(Span::styled(
            "2:Findings",
            Style::new().fg(FG_ACCENT).add_modifier(Modifier::BOLD),
        )),
        Line::from("  Tab: Pane  S: Send Confirmed"),
        Line::from("  h: Hidden  c: Clear"),
        Line::default(),
        Line::from(Span::styled(
            "3:Overview",
            Style::new().fg(FG_ACCENT).add_modifier(Modifier::BOLD),
        )),
        Line::from("  j/k/Wheel: Scroll  d: Design doc"),
        Line::default(),
        Line::from(Span::styled(
            "Modals",
            Style::new().fg(FG_ACCENT).add_modifier(Modifier::BOLD),
        )),
        Line::from("  j/k: Move/Scroll   PgUp/PgDn: Page"),
        Line::from("  Esc: Close"),
    ];
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
        .split(inner);
    frame.render_widget(Paragraph::new(left).wrap(Wrap { trim: false }), cols[0]);
    frame.render_widget(Paragraph::new(right).wrap(Wrap { trim: false }), cols[1]);
}

fn render_confirm_delete(
    frame: &mut Frame<'_>,
    area: Rect,
    review_id: &str,
    title: &str,
    layout: &mut ModalLayout,
) {
    let inner = modal_frame(frame, area, 60, 32, "Delete Review", layout);
    let lines = vec![
        Line::from(Span::styled(
            "Delete this review permanently?",
            Style::new().fg(FG_ERROR).add_modifier(Modifier::BOLD),
        )),
        Line::default(),
        Line::from(format!(
            "{} ({})",
            truncate_chars(title, 48),
            sanitize_terminal_text(review_id)
        )),
        Line::default(),
        Line::from(Span::styled(
            "[y / Enter: Delete]   [n / Esc: Cancel]",
            muted_style(),
        )),
    ];
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
}

fn render_search(frame: &mut Frame<'_>, area: Rect, query: &str, layout: &mut ModalLayout) {
    let inner = modal_frame(frame, area, 56, 26, "Filter Reviews", layout);
    let lines = vec![
        Line::from(format!("/{}_", sanitize_terminal_text(query))),
        Line::default(),
        Line::from(Span::styled(
            "[Enter: Apply]   [Esc: Clear/Close]",
            muted_style(),
        )),
    ];
    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_design_doc(
    frame: &mut Frame<'_>,
    area: Rect,
    state: &AppState,
    scroll: usize,
    layout: &mut ModalLayout,
    cache: &mut RenderCache,
) {
    let inner = modal_frame(frame, area, 84, 80, "Design Doc", layout);
    let (review_id, content) = state
        .detail
        .as_ref()
        .and_then(|d| d.detail.as_ref())
        .map(|d| (d.review.id.as_str(), d.review.design_doc_md.as_str()))
        .unwrap_or(("", ""));
    let body = if content.trim().is_empty() {
        "No design doc attached to this review."
    } else {
        content
    };
    let mut hasher = DefaultHasher::new();
    body.hash(&mut hasher);
    let key = DesignDocRenderKeyRef {
        review_id,
        width: inner.width,
        content_hash: hasher.finish(),
    };
    let cached = cache.get_or_build_design_doc(key, || CachedLines {
        lines: wrap_styled_lines(render_markdown(body, inner.width), inner.width),
    });
    let max_scroll = cached.lines.len().saturating_sub(usize::from(inner.height));
    layout.design_doc = Some(ScrollRegion {
        area: inner,
        max_scroll,
    });
    render_scrolled_lines(frame, inner, &cached.lines, scroll.min(max_scroll));
}

fn render_confirm_send_confirmed(
    frame: &mut Frame<'_>,
    area: Rect,
    confirmed_count: usize,
    pending_count: usize,
    layout: &mut ModalLayout,
) {
    let prompt_line = Line::from(Span::styled(
        format!("Send {confirmed_count} confirmed finding(s) to the agent?"),
        Style::new().fg(FG_SUCCESS).add_modifier(Modifier::BOLD),
    ));
    let warning_line = (pending_count > 0).then(|| {
        Line::from(Span::styled(
            format!("Note: {pending_count} untriaged finding(s) will be skipped."),
            Style::new().fg(FG_WARNING),
        ))
    });
    let controls_line = Line::from(Span::styled(
        "[y / Enter: Send]   [n / Esc: Cancel]",
        muted_style(),
    ));

    let popup_w = (area.width.saturating_mul(64) / 100)
        .max(52)
        .min(area.width);
    let inner_w = popup_w.saturating_sub(2).max(1);
    let mut spaced_lines = vec![prompt_line.clone(), Line::default()];
    if let Some(warning) = warning_line.as_ref() {
        spaced_lines.push(warning.clone());
        spaced_lines.push(Line::default());
    }
    spaced_lines.push(controls_line.clone());
    let spaced_wrapped = wrap_styled_lines(spaced_lines, inner_w);
    let max_inner_h = area.height.saturating_sub(2);
    let lines = if spaced_wrapped.len() <= usize::from(max_inner_h) {
        spaced_wrapped
    } else {
        let mut compact = vec![prompt_line];
        if let Some(warning) = warning_line {
            compact.push(warning);
        }
        compact.push(controls_line);
        wrap_styled_lines(compact, inner_w)
    };
    let popup_h = (lines.len() as u16).saturating_add(2).min(area.height);
    let x = area
        .x
        .saturating_add(area.width.saturating_sub(popup_w) / 2);
    let y = area
        .y
        .saturating_add(area.height.saturating_sub(popup_h) / 2);
    let popup = Rect::new(x, y, popup_w, popup_h);
    layout.popup = Some(popup);
    frame.render_widget(Clear, popup);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(focused_border_style())
        .style(Style::new().bg(BG_PANEL).fg(FG_TEXT))
        .title(" Send Confirmed Findings ");
    let inner = block.inner(popup);
    frame.render_widget(block, popup);
    render_scrolled_lines(frame, inner, &lines, 0);
}
