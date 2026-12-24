use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};

use crate::state::{AppState, ModalState};

use super::layout::{ModalLayout, ScrollRegion};
use super::markdown::render_markdown;
use super::theme::{
    BG_PANEL, FG_ACCENT, FG_ERROR, FG_TEXT, centered_rect, focused_border_style, muted_style,
    sanitize_terminal_text, selected_style, truncate_chars, wrapped_line_count,
};

/// Renders the active modal dialog over the current screen.
pub fn render_modal(frame: &mut Frame<'_>, area: Rect, state: &AppState, layout: &mut ModalLayout) {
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
        ModalState::DesignDoc { scroll } => render_design_doc(frame, area, state, *scroll, layout),
        ModalState::SubmitFixPlan {
            queued_count,
            use_queued,
        } => render_submit_fix_plan(frame, area, *queued_count, *use_queued, layout),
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
        Line::from("  Tab: Pane  f: Queue  s: Skip"),
        Line::from("  0: Reset  S: Stage  F: Plan"),
        Line::from("  h: Hidden  c: Clear"),
        Line::default(),
        Line::from(Span::styled(
            "3:Overview",
            Style::new().fg(FG_ACCENT).add_modifier(Modifier::BOLD),
        )),
        Line::from("  d: Design doc"),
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
) {
    let inner = modal_frame(frame, area, 84, 80, "Design Doc", layout);
    let content = state
        .detail
        .as_ref()
        .and_then(|d| d.detail.as_ref())
        .map(|d| d.review.design_doc_md.as_str())
        .unwrap_or("");
    let body = if content.trim().is_empty() {
        "No design doc attached to this review."
    } else {
        content
    };
    let lines = render_markdown(body, inner.width);
    let total_lines = wrapped_line_count(&lines, inner.width);
    let max_scroll = total_lines.saturating_sub(inner.height as usize);
    layout.design_doc = Some(ScrollRegion {
        area: inner,
        max_scroll,
    });
    let scroll_y = scroll.min(max_scroll).min(u16::MAX as usize) as u16;
    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .scroll((scroll_y, 0)),
        inner,
    );
}

fn render_submit_fix_plan(
    frame: &mut Frame<'_>,
    area: Rect,
    queued_count: usize,
    use_queued: bool,
    layout: &mut ModalLayout,
) {
    let inner = modal_frame(frame, area, 62, 36, "Submit Fix Plan", layout);
    if inner.height >= 2 {
        layout.submit_use_queued = Some(Rect::new(inner.x, inner.y, inner.width, 1));
        layout.submit_no_fixes = Some(Rect::new(
            inner.x,
            inner.y.saturating_add(1),
            inner.width,
            1,
        ));
    }
    let queued_marker = if use_queued { "●" } else { "○" };
    let none_marker = if use_queued { "○" } else { "●" };
    let lines = vec![
        Line::from(Span::styled(
            format!("{queued_marker} Use queued fixes ({queued_count})"),
            if use_queued {
                selected_style()
            } else {
                Style::default()
            },
        )),
        Line::from(Span::styled(
            format!("{none_marker} No fixes needed"),
            if use_queued {
                Style::default()
            } else {
                selected_style()
            },
        )),
        Line::default(),
        Line::from(Span::styled(
            "[Tab/j/k: Choose]   [Enter: Submit]   [Esc: Cancel]",
            muted_style(),
        )),
    ];
    frame.render_widget(Paragraph::new(lines), inner);
}
