use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};

use crate::state::{AppState, ModalState};

use super::theme::{
    FG_ACCENT, FG_ERROR, FG_SUCCESS, FG_WARNING, focused_border_style, muted_style, panel_style,
    render_scrolled_lines, sanitize_terminal_text, wrap_styled_lines,
};

pub(super) fn render_modal(frame: &mut Frame<'_>, area: Rect, state: &AppState) {
    let Some(modal) = state.modal.as_ref() else {
        return;
    };
    if area.width < 16 || area.height < 7 {
        return;
    }

    match modal {
        ModalState::Help => render_help(frame, area),
        ModalState::Search { query } => render_search(frame, area, query),
        ModalState::ConfirmSendQueue(payload) => render_confirm_send_queue(
            frame,
            area,
            payload.finding_ids.len(),
            payload.unverified_count,
            payload.disputed_count,
        ),
        ModalState::ConfirmDismissFinding(payload) => {
            render_confirm_dismiss_finding(frame, area, payload.finding_id, &payload.finding_title)
        }
    }
}

fn centered_rect(percent_x: u16, percent_y: u16, area: Rect) -> Rect {
    let clamped_x = percent_x.clamp(20, 100);
    let clamped_y = percent_y.clamp(20, 100);
    let vertical = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - clamped_y) / 2),
            Constraint::Percentage(clamped_y),
            Constraint::Percentage(100 - clamped_y - (100 - clamped_y) / 2),
        ])
        .split(area);
    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - clamped_x) / 2),
            Constraint::Percentage(clamped_x),
            Constraint::Percentage(100 - clamped_x - (100 - clamped_x) / 2),
        ])
        .split(vertical[1])[1]
}

fn render_popup_block(frame: &mut Frame<'_>, popup: Rect, title: &str) -> Rect {
    frame.render_widget(Clear, popup);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(focused_border_style())
        .style(panel_style())
        .title(format!(" {title} "));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);
    inner
}

fn modal_frame(
    frame: &mut Frame<'_>,
    area: Rect,
    percent_x: u16,
    percent_y: u16,
    title: &str,
) -> Rect {
    let popup = centered_rect(percent_x, percent_y, area);
    render_popup_block(frame, popup, title)
}

fn render_help(frame: &mut Frame<'_>, area: Rect) {
    let inner = modal_frame(frame, area, 96, 92, "Keybindings");
    let heading = |title| {
        Line::from(Span::styled(
            title,
            Style::new().fg(FG_ACCENT).add_modifier(Modifier::BOLD),
        ))
    };
    let left = vec![
        heading("Global / Detail"),
        Line::from("  1-3: Tab   Esc: Inbox   q: Quit"),
        Line::from("  r: Refresh   ?: Help"),
        Line::default(),
        heading("Inbox"),
        Line::from("  Tab/h/l: Status   /: Filter"),
        Line::from("  j/k: Move   Enter: Open"),
        Line::from("  a: Approve   x: Cancel"),
    ];
    let right = vec![
        heading("1:Graph"),
        Line::from("  hjkl/Arrows: Select node"),
        Line::from("  Enter: Filter Findings"),
        Line::default(),
        heading("2:Findings"),
        Line::from("  Tab: Pane  S: Send Queue"),
        Line::from("  d: Dismiss  h: Hidden  c: Clear"),
        Line::default(),
        heading("3:Overview"),
        Line::from("  j/k/PgUp/PgDn: Scroll"),
        Line::default(),
        heading("Modals"),
        Line::from("  Esc: Close"),
    ];
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
        .split(inner);
    frame.render_widget(Paragraph::new(left).wrap(Wrap { trim: false }), cols[0]);
    frame.render_widget(Paragraph::new(right).wrap(Wrap { trim: false }), cols[1]);
}

fn render_search(frame: &mut Frame<'_>, area: Rect, query: &str) {
    let inner = modal_frame(frame, area, 56, 26, "Filter Reviews");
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

fn render_confirm_send_queue(
    frame: &mut Frame<'_>,
    area: Rect,
    actionable_count: usize,
    unverified_count: usize,
    disputed_count: usize,
) {
    let prompt_line = Line::from(Span::styled(
        format!("Send {actionable_count} finding(s) to the agent?"),
        Style::new().fg(FG_SUCCESS).add_modifier(Modifier::BOLD),
    ));
    let controls_line = Line::from(Span::styled(
        "[y / Enter: Send]   [n / Esc: Cancel]",
        muted_style(),
    ));

    let popup_w = (area.width.saturating_mul(64) / 100)
        .max(52)
        .min(area.width);
    let inner_w = popup_w.saturating_sub(2).max(1);
    let mut lines = vec![prompt_line, Line::default()];
    if unverified_count > 0 {
        lines.push(Line::from(Span::styled(
            format!("Note: {unverified_count} unverified finding(s) included."),
            Style::new().fg(FG_WARNING),
        )));
    }
    if disputed_count > 0 {
        lines.push(Line::from(Span::styled(
            format!("Note: {disputed_count} disputed finding(s) will be re-approved."),
            Style::new().fg(FG_ERROR),
        )));
    }
    if unverified_count > 0 || disputed_count > 0 {
        lines.push(Line::default());
    }
    lines.push(controls_line);
    let mut lines = wrap_styled_lines(lines, inner_w);
    let max_inner_h = area.height.saturating_sub(2);
    if lines.len() > usize::from(max_inner_h) {
        lines.retain(|line| !line.spans.is_empty());
    }
    let popup_h = (lines.len() as u16).saturating_add(2).min(area.height);
    let x = area
        .x
        .saturating_add(area.width.saturating_sub(popup_w) / 2);
    let y = area
        .y
        .saturating_add(area.height.saturating_sub(popup_h) / 2);
    let inner = render_popup_block(frame, Rect::new(x, y, popup_w, popup_h), "Send Fix Queue");
    render_scrolled_lines(frame, inner, &lines, 0);
}

fn render_confirm_dismiss_finding(
    frame: &mut Frame<'_>,
    area: Rect,
    finding_id: i64,
    finding_title: &str,
) {
    let prompt_line = Line::from(Span::styled(
        format!("Dismiss finding #{finding_id}?"),
        Style::new().fg(FG_WARNING).add_modifier(Modifier::BOLD),
    ));
    let title_line = Line::from(sanitize_terminal_text(finding_title));
    let controls_line = Line::from(Span::styled(
        "[y / Enter: Dismiss]   [n / Esc: Cancel]",
        muted_style(),
    ));

    let popup_w = (area.width.saturating_mul(64) / 100)
        .max(48)
        .min(area.width);
    let inner_w = popup_w.saturating_sub(2).max(1);
    let mut lines = vec![prompt_line, title_line, Line::default(), controls_line];
    lines = wrap_styled_lines(lines, inner_w);
    let max_inner_h = area.height.saturating_sub(2);
    if lines.len() > usize::from(max_inner_h) {
        lines.retain(|line| !line.spans.is_empty());
    }
    let popup_h = (lines.len() as u16).saturating_add(2).min(area.height);
    let x = area
        .x
        .saturating_add(area.width.saturating_sub(popup_w) / 2);
    let y = area
        .y
        .saturating_add(area.height.saturating_sub(popup_h) / 2);
    let inner = render_popup_block(frame, Rect::new(x, y, popup_w, popup_h), "Dismiss Finding");
    render_scrolled_lines(frame, inner, &lines, 0);
}
