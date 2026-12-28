use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::state::{AppState, DetailTab, FindingsPane, Route, ToastLevel};

use super::theme::{
    BG_PANEL, FG_ACCENT, FG_ERROR, FG_MUTED, FG_SUCCESS, FG_TEXT, FG_WARNING, active_pill_style,
    bar_pad, join_fitting_hints, muted_style, panel_style, review_status_badge,
    sanitize_terminal_text, truncate_display_width,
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
    let max_w = usize::from(area.width);
    let header_bg = panel_style();
    let title_spans = if let Some(detail) = detail_state.detail.as_ref() {
        let badge = review_status_badge(detail.review.status);
        let rev_text = format!("  r{}", detail.revision.revision);
        let prefix = format!("{pad}← ");
        let reserved = Span::raw(prefix.as_str()).width()
            + 2
            + Span::raw(badge.label).width()
            + Span::raw(rev_text.as_str()).width();
        let title_budget = max_w.saturating_sub(reserved);
        vec![
            Span::styled(prefix, muted_style()),
            Span::styled(
                truncate_display_width(&detail.review.title, title_budget),
                Style::new().fg(FG_TEXT).add_modifier(Modifier::BOLD),
            ),
            Span::raw("  "),
            badge.bold_span(),
            Span::styled(rev_text, muted_style()),
        ]
    } else {
        let raw = format!(
            "{pad}Review {} (loading...)",
            sanitize_terminal_text(&detail_state.review_id)
        );
        vec![Span::styled(
            truncate_display_width(&raw, max_w),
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

    let compact_tabs = area.width < 44;
    let mut tab_spans = if area.width >= 24 {
        vec![Span::raw(pad)]
    } else {
        Vec::new()
    };
    for (idx, tab) in DetailTab::ALL.iter().enumerate() {
        let tab_label = if compact_tabs {
            tab.compact_label()
        } else {
            tab.label()
        };
        let label = format!(
            " {}:{tab_label}{} ",
            idx + 1,
            if *tab == DetailTab::Phases && state.has_active_audit_for_current_review() {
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
        if idx + 1 < DetailTab::ALL.len() {
            tab_spans.push(Span::raw(" "));
        }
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

pub(super) fn render_footer(
    frame: &mut Frame<'_>,
    area: Rect,
    state: &AppState,
    findings_single_pane: bool,
) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let pad = bar_pad(area.width);
    let conn_span = match (state.connected, area.width < 44) {
        (true, true) => Span::styled("● ", Style::new().fg(FG_SUCCESS)),
        (false, true) => Span::styled("○ ", Style::new().fg(FG_ERROR)),
        (true, false) => Span::styled(format!("{pad}● live  "), Style::new().fg(FG_SUCCESS)),
        (false, false) => Span::styled(format!("{pad}○ offline  "), Style::new().fg(FG_ERROR)),
    };
    let msg_max = usize::from(area.width).saturating_sub(conn_span.width());

    let msg_span = if let Some(toast) = state.toast.as_ref() {
        let color = match toast.level {
            ToastLevel::Info => FG_ACCENT,
            ToastLevel::Success => FG_SUCCESS,
            ToastLevel::Warning => FG_WARNING,
            ToastLevel::Error => FG_ERROR,
        };
        Span::styled(
            truncate_display_width(&toast.message, msg_max),
            Style::new().fg(color).add_modifier(Modifier::BOLD),
        )
    } else if let Some(err) = state.last_error.as_deref() {
        Span::styled(
            truncate_display_width(err, msg_max),
            Style::new().fg(FG_ERROR),
        )
    } else {
        let on_single_pane_detail = findings_single_pane
            && state.detail.as_ref().is_some_and(|d| {
                d.active_tab == DetailTab::Findings && d.findings_pane == FindingsPane::Detail
            });
        let hints: &[&str] = match (&state.route, area.width < 60, on_single_pane_detail) {
            (Route::Inbox, false, _) => &[
                "Tab/hl:Status",
                "j/k:Select",
                "/:Filter",
                "r:Refresh",
                "Enter:Open",
                "a:Approve",
                "x:Cancel",
                "?:Help",
                "q:Quit",
            ],
            (Route::Inbox, true, _) => &[
                "Enter:Open",
                "j/k:Move",
                "/:Find",
                "Tab:Tab",
                "a:Appr",
                "?:Help",
                "q:Quit",
            ],
            (Route::Detail { .. }, _, true) => {
                &["Esc:List", "j/k:Scroll", "1-3:Tabs", "?:Help", "q:Quit"]
            }
            (Route::Detail { .. }, false, false) => {
                &["1-3:Tabs", "r:Refresh", "Esc:Inbox", "?:Help", "q:Quit"]
            }
            (Route::Detail { .. }, true, false) => {
                &["1-3:Tabs", "Esc:Back", "r:Ref", "?:Help", "q:Quit"]
            }
        };
        Span::styled(join_fitting_hints(hints, "  ", msg_max), muted_style())
    };

    frame.render_widget(
        Paragraph::new(Line::from(vec![conn_span, msg_span])).style(panel_style()),
        area,
    );
}
