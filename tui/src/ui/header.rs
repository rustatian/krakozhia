use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::pb;
use crate::state::{AppState, DetailState, DetailTab, Route, ToastLevel, approve_disabled_reason};

use super::layout::{DetailHeaderLayout, DetailTabHit, clipped_row_rect};
use super::theme::{
    BG_PANEL, FG_ACCENT, FG_ERROR, FG_MUTED, FG_PURPLE, FG_SUCCESS, FG_TEXT, FG_WARNING,
    badge_span, muted_style, review_status_badge, sanitize_terminal_text, truncate_chars,
};

fn agent_presence_label(detail_state: &DetailState) -> (&'static str, ratatui::style::Color) {
    match detail_state.agent_status {
        pb::AgentPresenceStatus::Listening => ("agent:online", FG_SUCCESS),
        pb::AgentPresenceStatus::Replying => ("agent:replying", FG_PURPLE),
        pb::AgentPresenceStatus::Offline => ("agent:offline", FG_MUTED),
        pb::AgentPresenceStatus::Unspecified => {
            if detail_state.detail.as_ref().is_some_and(|d| d.agent_online) {
                ("agent:online", FG_SUCCESS)
            } else {
                ("agent:offline", FG_MUTED)
            }
        }
    }
}

/// Renders the two-line header and tab strip for the review detail screen.
pub fn render_detail_header(
    frame: &mut Frame<'_>,
    area: Rect,
    state: &AppState,
    layout: &mut DetailHeaderLayout,
) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Length(1)])
        .split(area);

    let Some(detail_state) = state.detail.as_ref() else {
        let line = Line::from(Span::styled("Loading review…", muted_style()));
        frame.render_widget(
            Paragraph::new(line).style(Style::new().bg(BG_PANEL)),
            rows[0],
        );
        return;
    };

    let pad = if area.width >= 90 { "  " } else { " " };
    let header_bg = Style::new().bg(BG_PANEL).fg(FG_TEXT);
    let max_title = area.width.saturating_sub(42) as usize;
    let title_spans = if let Some(detail) = detail_state.detail.as_ref() {
        let (status_label, status_color) = review_status_badge(detail.review.status);
        let (agent_label, agent_color) = agent_presence_label(detail_state);
        let back_label = format!("{pad}← ");
        let back_w = Span::raw(back_label.as_str()).width() as u16;
        layout.back_to_inbox = clipped_row_rect(rows[0], rows[0].x, rows[0].y, back_w);
        let mut spans = vec![
            Span::styled(back_label, muted_style()),
            Span::styled(
                truncate_chars(&detail.review.title, max_title.max(8)),
                Style::new().fg(FG_TEXT).add_modifier(Modifier::BOLD),
            ),
            Span::raw("  "),
            badge_span(status_label, status_color),
            Span::styled(format!("  r{}", detail.revision.revision), muted_style()),
        ];
        if let Some(notice) = detail_state.pending_revision_notice.as_ref() {
            spans.push(Span::styled(
                format!("  [new r{}]", notice.revision),
                Style::new().fg(FG_WARNING).add_modifier(Modifier::BOLD),
            ));
        }
        spans.push(Span::raw("  "));
        spans.push(Span::styled(agent_label, Style::new().fg(agent_color)));
        spans
    } else {
        vec![Span::styled(
            format!(
                "{pad}Review {} (loading…)",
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
    let mut cursor_x = rows[1].x.saturating_add(Span::raw(pad).width() as u16);
    for (idx, tab) in DetailTab::ALL.iter().enumerate() {
        let active = detail_state.active_tab == *tab;
        let label = format!(
            " {}:{}{} ",
            idx + 1,
            tab.label(),
            if *tab == DetailTab::Graph && state.has_active_audit() {
                format!(" {}", state.anim.spinner_char())
            } else {
                String::new()
            }
        );
        let label_w = Span::raw(label.as_str()).width() as u16;
        if let Some(hit_area) = clipped_row_rect(rows[1], cursor_x, rows[1].y, label_w) {
            layout.tabs.push(DetailTabHit {
                area: hit_area,
                tab: *tab,
            });
        }
        cursor_x = cursor_x.saturating_add(label_w).saturating_add(1);
        let style = if active {
            Style::new()
                .fg(BG_PANEL)
                .bg(FG_ACCENT)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::new().fg(FG_MUTED).bg(BG_PANEL)
        };
        tab_spans.push(Span::styled(label, style));
        tab_spans.push(Span::raw(" "));
    }

    if area.width >= 100 {
        let approve_hint = detail_state
            .detail
            .as_ref()
            .and_then(approve_disabled_reason)
            .map_or("a:Approve", |_| "a:Approve(blocked)");
        tab_spans.push(Span::styled(
            format!("  {approve_hint} v:Rev R:Reopen A:Archive D:Del u:Audit x:Cancel o:Temporal p:Prompts ?:Help"),
            muted_style(),
        ));
    } else {
        tab_spans.push(Span::styled("  v:Rev ?:Help q:Quit", muted_style()));
    }

    frame.render_widget(
        Paragraph::new(Line::from(tab_spans)).style(header_bg),
        rows[1],
    );
}

/// Renders the single-line footer with live status, toast, or key hints.
pub fn render_footer(frame: &mut Frame<'_>, area: Rect, state: &AppState) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let pad = if area.width >= 90 { "  " } else { " " };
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
                "Tab/hl:Status  j/k:Select  /:Filter  Enter:Open  a:Approve  A:Archive  R:Reopen  u:Audit  ?:Help  q:Quit"
            }
            Route::Detail { .. } => {
                "1-3:Tabs  Esc:Inbox  v:Rev  a:Approve  u:Audit  x:Cancel  o:Temporal  p:Prompts  ?:Help  q:Quit"
            }
        };
        Span::styled(truncate_chars(hints, msg_max), muted_style())
    };

    frame.render_widget(
        Paragraph::new(Line::from(vec![conn_span, msg_span]))
            .style(Style::new().bg(BG_PANEL).fg(FG_TEXT)),
        area,
    );
}
