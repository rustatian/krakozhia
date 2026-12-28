use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::state::{AppState, DetailTab, Route, ToastLevel};

use super::theme::{
    BG_PANEL, FG_ACCENT, FG_ERROR, FG_MUTED, FG_SUCCESS, FG_TEXT, FG_WARNING, active_pill_style,
    bar_pad, muted_style, panel_style, review_status_badge, sanitize_terminal_text, truncate_chars,
    truncate_display_width,
};

pub(super) fn render_detail_header(frame: &mut Frame<'_>, area: Rect, state: &AppState) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Length(1)])
        .split(area);

    let Some(detail_state) = state.detail.as_ref() else {
        let line = Line::from(Span::styled("Loading review...", muted_style()));
        frame.render_widget(
            Paragraph::new(line).style(Style::new().bg(BG_PANEL)),
            rows[0],
        );
        return;
    };

    let pad = bar_pad(area.width);
    let header_bg = panel_style();
    let max_title = area.width.saturating_sub(32) as usize;
    let title_spans = if let Some(detail) = detail_state.detail.as_ref() {
        vec![
            Span::styled(format!("{pad}← "), muted_style()),
            Span::styled(
                truncate_chars(&detail.review.title, max_title.max(8)),
                Style::new().fg(FG_TEXT).add_modifier(Modifier::BOLD),
            ),
            Span::raw("  "),
            review_status_badge(detail.review.status).bold_span(),
            Span::styled(format!("  r{}", detail.revision.revision), muted_style()),
        ]
    } else {
        vec![Span::styled(
            format!(
                "{pad}Review {} (loading...)",
                sanitize_terminal_text(&detail_state.review_id)
            ),
            muted_style(),
        )]
    };
    frame.render_widget(
        Paragraph::new(Line::from(title_spans)).style(header_bg),
        rows[0],
    );

    if rows.len() < 2 || rows[1].height == 0 {
        return;
    }

    let mut tab_spans = vec![Span::raw(pad)];
    for (idx, tab) in DetailTab::ALL.iter().enumerate() {
        let label = format!(
            " {}:{}{} ",
            idx + 1,
            tab.label(),
            if *tab == DetailTab::Graph && state.has_active_audit_for_current_review() {
                format!(" {}", state.anim.spinner_char())
            } else {
                String::new()
            }
        );
        let style = if detail_state.active_tab == *tab {
            active_pill_style()
        } else {
            Style::new().fg(FG_MUTED).bg(BG_PANEL)
        };
        tab_spans.push(Span::styled(label, style));
        tab_spans.push(Span::raw(" "));
    }

    frame.render_widget(
        Paragraph::new(Line::from(tab_spans)).style(header_bg),
        rows[1],
    );
}

pub(super) fn render_warning_banner(frame: &mut Frame<'_>, area: Rect, warnings: &[String]) {
    if area.width == 0 || area.height == 0 || warnings.is_empty() {
        return;
    }
    let pad = bar_pad(area.width);
    let prefix = format!("{pad}WARN: ");
    let extra = warnings.len().saturating_sub(1);
    let suffix = match (extra, area.width) {
        (0, _) | (_, ..32) => String::new(),
        (n, 32..56) => format!(" (+{n})"),
        (n, 56..) => format!(" (+{n} more in 3:Overview)"),
    };
    let reserved = prefix.len().saturating_add(suffix.len());
    let first_budget = usize::from(area.width).saturating_sub(reserved);
    let first = truncate_display_width(&warnings[0], first_budget);
    let line = Line::from(vec![
        Span::styled(
            prefix,
            Style::new().fg(FG_WARNING).add_modifier(Modifier::BOLD),
        ),
        Span::styled(first, Style::new().fg(FG_WARNING)),
        Span::styled(
            suffix,
            Style::new().fg(FG_WARNING).add_modifier(Modifier::BOLD),
        ),
    ]);
    frame.render_widget(Paragraph::new(line).style(panel_style()), area);
}

pub(super) fn render_footer(frame: &mut Frame<'_>, area: Rect, state: &AppState) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let pad = bar_pad(area.width);
    let msg_max = area.width.saturating_sub(12 + pad.len() as u16) as usize;
    let conn_span = if state.connected {
        Span::styled(format!("{pad}● live  "), Style::new().fg(FG_SUCCESS))
    } else {
        Span::styled(format!("{pad}○ offline  "), Style::new().fg(FG_ERROR))
    };

    let msg_span = if let Some(toast) = state.toast.as_ref() {
        let color = match toast.level {
            ToastLevel::Info => FG_ACCENT,
            ToastLevel::Success => FG_SUCCESS,
            ToastLevel::Warning => FG_WARNING,
            ToastLevel::Error => FG_ERROR,
        };
        Span::styled(
            truncate_chars(&toast.message, msg_max),
            Style::new().fg(color).add_modifier(Modifier::BOLD),
        )
    } else if let Some(err) = state.last_error.as_deref() {
        Span::styled(truncate_chars(err, msg_max), Style::new().fg(FG_ERROR))
    } else {
        let hints = match &state.route {
            Route::Inbox => {
                "Tab/hl:Status  j/k:Select  /:Filter  r:Refresh  Enter:Open  a:Approve  x:Cancel  ?:Help  q:Quit"
            }
            Route::Detail { .. } => "1-3:Tabs  r:Refresh  Esc:Inbox  ?:Help  q:Quit",
        };
        Span::styled(truncate_chars(hints, msg_max), muted_style())
    };

    frame.render_widget(
        Paragraph::new(Line::from(vec![conn_span, msg_span])).style(panel_style()),
        area,
    );
}
