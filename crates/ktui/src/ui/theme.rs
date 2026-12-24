use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Margin, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Span;
use ratatui::widgets::{Scrollbar, ScrollbarOrientation, ScrollbarState};

use crate::api::{
    ReviewAuditRunStatus, ReviewAuditStatus, ReviewFindingHumanDecision, ReviewFindingSeverity,
    ReviewFindingTriageStatus, ReviewStatus,
};

pub const BG_SURFACE: Color = Color::Rgb(20, 23, 29);
pub const BG_PANEL: Color = Color::Rgb(28, 32, 40);
pub const BG_SELECTED: Color = Color::Rgb(42, 54, 72);
pub const FG_TEXT: Color = Color::Rgb(226, 232, 240);
pub const FG_MUTED: Color = Color::Rgb(140, 152, 170);
pub const FG_ACCENT: Color = Color::Rgb(96, 175, 255);
pub const FG_SUCCESS: Color = Color::Rgb(86, 211, 128);
pub const FG_WARNING: Color = Color::Rgb(245, 194, 78);
pub const FG_ERROR: Color = Color::Rgb(248, 113, 113);
pub const FG_PURPLE: Color = Color::Rgb(192, 132, 252);
pub const FG_BORDER: Color = Color::Rgb(68, 76, 92);

/// Returns the default surface style.
pub const fn base_style() -> Style {
    Style::new().fg(FG_TEXT).bg(BG_SURFACE)
}

/// Returns the muted secondary text style.
pub const fn muted_style() -> Style {
    Style::new().fg(FG_MUTED)
}

/// Returns the default border style.
pub const fn border_style() -> Style {
    Style::new().fg(FG_BORDER)
}

/// Returns the focused border style.
pub const fn focused_border_style() -> Style {
    Style::new().fg(FG_ACCENT).add_modifier(Modifier::BOLD)
}

/// Returns the selected row highlight style.
pub const fn selected_style() -> Style {
    Style::new()
        .fg(FG_TEXT)
        .bg(BG_SELECTED)
        .add_modifier(Modifier::BOLD)
}

/// Formats a compact styled badge span.
pub fn badge_span<'a>(label: &'a str, fg: Color) -> Span<'a> {
    Span::styled(label, Style::new().fg(fg).add_modifier(Modifier::BOLD))
}

/// Removes terminal escape sequences (OSC, CSI, DCS, C1) and control characters from untrusted text.
pub fn sanitize_terminal_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\x1b' => match chars.peek().copied() {
                Some(']') | Some('P') | Some('^') | Some('_') | Some('X') => {
                    let _ = chars.next();
                    while let Some(esc_ch) = chars.next() {
                        if esc_ch == '\x07' {
                            break;
                        }
                        if esc_ch == '\x1b' {
                            if chars.peek() == Some(&'\\') {
                                let _ = chars.next();
                            }
                            break;
                        }
                    }
                }
                Some('[') => {
                    let _ = chars.next();
                    for csi_ch in chars.by_ref() {
                        if ('@'..='~').contains(&csi_ch) {
                            break;
                        }
                    }
                }
                Some(next) if next != '\n' => {
                    let _ = chars.next();
                }
                _ => {}
            },
            '\u{9b}' => {
                for csi_ch in chars.by_ref() {
                    if ('@'..='~').contains(&csi_ch) {
                        break;
                    }
                }
            }
            '\t' => out.push_str("    "),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// Sanitizes and truncates `input` to at most `max_chars` Unicode scalar values using ASCII ellipsis.
pub fn truncate_chars(input: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let clean = sanitize_terminal_text(input);
    let count = clean.chars().count();
    if count <= max_chars {
        return clean;
    }
    if max_chars <= 3 {
        return clean.chars().take(max_chars).collect();
    }
    let mut out: String = clean.chars().take(max_chars - 3).collect();
    out.push_str("...");
    out
}

/// Sanitizes and truncates `input` to fit within `max_width` terminal display columns.
pub fn truncate_display_width(input: &str, max_width: usize) -> String {
    if max_width == 0 {
        return String::new();
    }
    let clean = sanitize_terminal_text(input);
    if Span::raw(clean.as_str()).width() <= max_width {
        return clean;
    }
    let limit = if max_width <= 3 {
        max_width
    } else {
        max_width - 3
    };
    let mut out = String::new();
    let mut used = 0usize;
    let mut buf = [0u8; 4];
    for ch in clean.chars() {
        let text: &str = ch.encode_utf8(&mut buf);
        let cw = Span::raw(text).width();
        if used + cw > limit {
            break;
        }
        out.push(ch);
        used += cw;
    }
    if max_width > 3 {
        out.push_str("...");
    }
    out
}

/// Sanitizes, flattens whitespace to spaces, and truncates `input` for single-line labels.
pub fn single_line_excerpt(input: &str, max_chars: usize) -> String {
    let flat: String = input
        .chars()
        .map(|ch| {
            if ch == '\n' || ch == '\r' || ch == '\t' {
                ' '
            } else {
                ch
            }
        })
        .collect();
    let clean = sanitize_terminal_text(&flat);
    truncate_chars(clean.trim(), max_chars)
}

/// Returns a short display label and color for a review status.
pub const fn review_status_badge(status: ReviewStatus) -> (&'static str, Color) {
    match status {
        ReviewStatus::Open => ("OPEN", FG_ACCENT),
        ReviewStatus::ChangesRequested => ("CHNG", FG_WARNING),
        ReviewStatus::Approved => ("APPR", FG_SUCCESS),
        ReviewStatus::Archived => ("ARCH", FG_MUTED),
        ReviewStatus::Draft => ("DRFT", FG_PURPLE),
    }
}

/// Returns a short display label and color for an audit status.
pub const fn audit_status_badge(status: ReviewAuditStatus) -> (&'static str, Color) {
    match status {
        ReviewAuditStatus::Queued => ("QUEUED", FG_WARNING),
        ReviewAuditStatus::Reviewing => ("REVIEW", FG_ACCENT),
        ReviewAuditStatus::AwaitingTriage => ("TRIAGE", FG_ACCENT),
        ReviewAuditStatus::AwaitingHuman => ("HUMAN", FG_WARNING),
        ReviewAuditStatus::FixesApproved => ("FIXING", FG_PURPLE),
        ReviewAuditStatus::Completed => ("DONE", FG_SUCCESS),
        ReviewAuditStatus::Failed => ("FAILED", FG_ERROR),
        ReviewAuditStatus::Cancelled => ("CANCEL", FG_MUTED),
    }
}

/// Returns a color for an audit run status.
pub const fn run_status_color(status: ReviewAuditRunStatus) -> Color {
    match status {
        ReviewAuditRunStatus::Running => FG_ACCENT,
        ReviewAuditRunStatus::Completed => FG_SUCCESS,
        ReviewAuditRunStatus::Failed => FG_ERROR,
        ReviewAuditRunStatus::Skipped => FG_MUTED,
        ReviewAuditRunStatus::Queued => FG_WARNING,
        ReviewAuditRunStatus::Cancelled => FG_MUTED,
    }
}

/// Returns a short display label and color for a finding severity.
pub const fn severity_badge(severity: ReviewFindingSeverity) -> (&'static str, Color) {
    match severity {
        ReviewFindingSeverity::Critical => ("CRIT", FG_ERROR),
        ReviewFindingSeverity::High => ("HIGH", FG_WARNING),
        ReviewFindingSeverity::Medium => ("MED", FG_ACCENT),
        ReviewFindingSeverity::Low => ("LOW", FG_MUTED),
    }
}

/// Returns a short display label and color for a finding triage status.
pub const fn triage_badge(status: ReviewFindingTriageStatus) -> (&'static str, Color) {
    match status {
        ReviewFindingTriageStatus::Confirmed => ("CONF", FG_SUCCESS),
        ReviewFindingTriageStatus::Dismissed => ("DISM", FG_MUTED),
        ReviewFindingTriageStatus::Pending => ("PEND", FG_ACCENT),
    }
}

/// Returns a short display label and color for a human fix-queue decision.
pub const fn decision_badge(decision: ReviewFindingHumanDecision) -> (&'static str, Color) {
    match decision {
        ReviewFindingHumanDecision::Approved => ("FIX", FG_SUCCESS),
        ReviewFindingHumanDecision::Rejected => ("SKIP", FG_MUTED),
        ReviewFindingHumanDecision::Pending => ("PEND", FG_WARNING),
    }
}

/// Returns the wrapped row count for `lines` inside a viewport of `width` columns.
pub fn wrapped_line_count(lines: &[ratatui::text::Line<'_>], width: u16) -> usize {
    let w = width.max(1) as usize;
    lines
        .iter()
        .map(|line| line.width().div_ceil(w).max(1))
        .sum()
}

/// Formats a percentage title suffix when content overflows vertically.
pub fn scroll_title_suffix(scroll: usize, max_scroll: usize) -> String {
    if max_scroll == 0 {
        return String::new();
    }
    let pct = (scroll.min(max_scroll).saturating_mul(100) / max_scroll).min(100);
    format!(" [{pct}%]")
}

/// Renders a vertical scrollbar on the right border of `area` when `max_scroll > 0`.
pub fn render_vertical_scrollbar(
    frame: &mut Frame<'_>,
    area: Rect,
    scroll: usize,
    max_scroll: usize,
) {
    if max_scroll == 0 || area.height <= 2 || area.width == 0 {
        return;
    }
    let scrollbar_area = area.inner(Margin {
        vertical: 1,
        horizontal: 0,
    });
    let mut state =
        ScrollbarState::new(max_scroll.saturating_add(1)).position(scroll.min(max_scroll));
    let scrollbar = Scrollbar::new(ScrollbarOrientation::VerticalRight)
        .begin_symbol(None)
        .end_symbol(None)
        .track_symbol(Some("│"))
        .track_style(border_style())
        .thumb_symbol("█")
        .thumb_style(Style::new().fg(FG_ACCENT));
    frame.render_stateful_widget(scrollbar, scrollbar_area, &mut state);
}

/// Returns a centered sub-rectangle clamped safely inside `area`.
pub fn centered_rect(percent_x: u16, percent_y: u16, area: Rect) -> Rect {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_terminal_text_strips_escape_sequences_and_controls() {
        assert_eq!(
            sanitize_terminal_text("ok\x1b]7501;state=error\x1b\\done\x07"),
            "okdone"
        );
        assert_eq!(
            sanitize_terminal_text("a\x1b[31mred\x1b[0m\u{9b}1mb\t\rc"),
            "aredb    c"
        );
        assert_eq!(
            single_line_excerpt("hi\n\x1b]0;title\x07there\x08", 20),
            "hi there"
        );
    }
}
