use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Margin, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Scrollbar, ScrollbarOrientation, ScrollbarState};
use unicode_segmentation::UnicodeSegmentation;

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

/// Normalizes line endings and sanitizes terminal control sequences line by line.
pub(super) fn sanitize_lines(input: &str) -> String {
    input
        .replace("\r\n", "\n")
        .split(['\n', '\r'])
        .map(sanitize_terminal_text)
        .collect::<Vec<_>>()
        .join("\n")
}

/// Truncates already-sanitized text to fit within `max_width` display columns by grapheme cluster.
pub fn truncate_sanitized_display_width(clean: &str, max_width: usize) -> String {
    if max_width == 0 {
        return String::new();
    }
    if Span::raw(clean).width() <= max_width {
        return clean.to_string();
    }
    let limit = if max_width <= 3 {
        max_width
    } else {
        max_width - 3
    };
    let mut out = String::new();
    let mut used = 0usize;
    for grapheme in UnicodeSegmentation::graphemes(clean, true) {
        let gw = Span::raw(grapheme).width();
        if used + gw > limit {
            break;
        }
        out.push_str(grapheme);
        used += gw;
    }
    if max_width > 3 {
        out.push_str("...");
    }
    out
}

/// Sanitizes and truncates `input` to fit within `max_width` terminal display columns.
pub fn truncate_display_width(input: &str, max_width: usize) -> String {
    if max_width == 0 {
        return String::new();
    }
    let clean = sanitize_terminal_text(input);
    truncate_sanitized_display_width(&clean, max_width)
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

struct StyledGrapheme<'a> {
    text: &'a str,
    width: usize,
    style: Style,
}

fn flush_grapheme_run(
    spans: &mut Vec<Span<'static>>,
    text: &mut String,
    style: &mut Option<Style>,
) {
    if let Some(st) = style.take()
        && !text.is_empty()
    {
        spans.push(Span::styled(std::mem::take(text), st));
    }
}

fn push_graphemes_to_row(
    row_spans: &mut Vec<Span<'static>>,
    run_text: &mut String,
    run_style: &mut Option<Style>,
    cur_w: &mut usize,
    items: &[StyledGrapheme<'_>],
) {
    for g in items {
        if *run_style != Some(g.style) {
            flush_grapheme_run(row_spans, run_text, run_style);
            *run_style = Some(g.style);
        }
        run_text.push_str(g.text);
        *cur_w += g.width;
    }
}

fn wrap_single_styled_line(line: Line<'static>, max_width: usize) -> Vec<Line<'static>> {
    if line.spans.is_empty() || line.width() <= max_width {
        return vec![line];
    }

    let mut graphemes: Vec<StyledGrapheme<'_>> = Vec::new();
    for span in &line.spans {
        let style = span.style;
        for g in UnicodeSegmentation::graphemes(span.content.as_ref(), true) {
            graphemes.push(StyledGrapheme {
                text: g,
                width: Span::raw(g).width(),
                style,
            });
        }
    }

    let mut out = Vec::new();
    let mut row_spans = Vec::new();
    let mut run_text = String::new();
    let mut run_style = None;
    let mut cur_w = 0usize;
    let mut pending_ws: Vec<StyledGrapheme<'_>> = Vec::new();
    let mut idx = 0usize;

    while idx < graphemes.len() {
        let is_ws = graphemes[idx].text.chars().all(char::is_whitespace);
        let start = idx;
        while idx < graphemes.len() && graphemes[idx].text.chars().all(char::is_whitespace) == is_ws
        {
            idx += 1;
        }
        let token = &graphemes[start..idx];
        if is_ws {
            if out.is_empty() && cur_w == 0 {
                for g in token {
                    if cur_w > 0 && cur_w + g.width > max_width {
                        break;
                    }
                    push_graphemes_to_row(
                        &mut row_spans,
                        &mut run_text,
                        &mut run_style,
                        &mut cur_w,
                        std::slice::from_ref(g),
                    );
                }
            } else {
                for g in token {
                    pending_ws.push(StyledGrapheme {
                        text: g.text,
                        width: g.width,
                        style: g.style,
                    });
                }
            }
            continue;
        }

        let word_w: usize = token.iter().map(|g| g.width).sum();
        let ws_w: usize = pending_ws.iter().map(|g| g.width).sum();
        if cur_w > 0 && cur_w + ws_w + word_w <= max_width {
            push_graphemes_to_row(
                &mut row_spans,
                &mut run_text,
                &mut run_style,
                &mut cur_w,
                &pending_ws,
            );
            pending_ws.clear();
            push_graphemes_to_row(
                &mut row_spans,
                &mut run_text,
                &mut run_style,
                &mut cur_w,
                token,
            );
            continue;
        }

        if cur_w > 0 {
            flush_grapheme_run(&mut row_spans, &mut run_text, &mut run_style);
            out.push(Line::from(std::mem::take(&mut row_spans)));
            cur_w = 0;
        }
        pending_ws.clear();

        if word_w <= max_width {
            push_graphemes_to_row(
                &mut row_spans,
                &mut run_text,
                &mut run_style,
                &mut cur_w,
                token,
            );
        } else {
            for g in token {
                if cur_w > 0 && cur_w + g.width > max_width {
                    flush_grapheme_run(&mut row_spans, &mut run_text, &mut run_style);
                    out.push(Line::from(std::mem::take(&mut row_spans)));
                    cur_w = 0;
                }
                push_graphemes_to_row(
                    &mut row_spans,
                    &mut run_text,
                    &mut run_style,
                    &mut cur_w,
                    std::slice::from_ref(g),
                );
            }
        }
    }

    flush_grapheme_run(&mut row_spans, &mut run_text, &mut run_style);
    if !row_spans.is_empty() || out.is_empty() {
        out.push(Line::from(row_spans));
    }
    out
}

/// Pre-wraps styled lines at word boundaries using grapheme display widths.
pub(super) fn wrap_styled_lines(lines: Vec<Line<'static>>, width: u16) -> Vec<Line<'static>> {
    if width == 0 {
        return Vec::new();
    }
    let max_width = usize::from(width);
    let mut wrapped = Vec::with_capacity(lines.len());
    for line in lines {
        wrapped.extend(wrap_single_styled_line(line, max_width));
    }
    wrapped
}

/// Renders only the visible pre-wrapped rows of `lines` without per-frame allocation or wrapping.
pub(super) fn render_scrolled_lines(
    frame: &mut Frame<'_>,
    inner: Rect,
    lines: &[Line<'static>],
    scroll: usize,
) {
    if inner.width == 0 || inner.height == 0 || scroll >= lines.len() {
        return;
    }
    let end = scroll
        .saturating_add(usize::from(inner.height))
        .min(lines.len());
    for (row_idx, line) in lines[scroll..end].iter().enumerate() {
        let y = inner.y.saturating_add(row_idx as u16);
        frame.render_widget(line, Rect::new(inner.x, y, inner.width, 1));
    }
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

    #[test]
    fn truncate_display_width_preserves_grapheme_clusters() {
        let with_emoji = "a👩‍💻z";
        assert_eq!(truncate_display_width(with_emoji, 6), "a👩‍💻z");
        let combined = "cafe\u{0301}wxyz";
        assert_eq!(truncate_display_width(combined, 6), "caf...");
        assert_eq!(truncate_display_width(combined, 7), "cafe\u{0301}...");
        assert_eq!(truncate_display_width("ab👩‍💻cdef", 6), "ab...");
        assert_eq!(truncate_display_width("ab👩‍💻cdef", 7), "ab👩‍💻...");
    }

    #[test]
    fn truncate_display_width_edge_cases_table() {
        let cases = [
            ("zero width", "abcdef", 0, Some("")),
            ("width one", "abcdef", 1, Some("a")),
            ("width two", "abcdef", 2, Some("ab")),
            ("width three", "abcdef", 3, Some("abc")),
            ("ansi stripped", "ok\x1b[31mred\x1b[0m", 10, Some("okred")),
            ("vs16 bounded", "a\u{26a0}\u{fe0f}bcd", 5, None),
            ("cjk odd width", "日本語テスト", 7, None),
        ];
        for (name, input, max_w, exact) in cases {
            let out = truncate_display_width(input, max_w);
            assert!(
                Span::raw(out.as_str()).width() <= max_w,
                "{name}: '{out}' exceeded width {max_w}"
            );
            if let Some(expected) = exact {
                assert_eq!(out, expected, "{name}");
            } else if name == "cjk odd width" {
                assert!(out.ends_with("..."), "{name}: expected ellipsis in '{out}'");
            }
        }
    }

    #[test]
    fn wrap_styled_lines_matches_word_boundaries_for_long_identifiers() {
        let a = "a".repeat(40);
        let b = "b".repeat(40);
        let c = "c".repeat(40);
        let line = Line::from(format!("{a} {b} {c}"));
        let wrapped = wrap_styled_lines(vec![line], 74);
        assert_eq!(
            wrapped.len(),
            3,
            "expected 3 word-wrapped rows: {wrapped:?}"
        );
        assert_eq!(wrapped[0].to_string(), a);
        assert_eq!(wrapped[1].to_string(), b);
        assert_eq!(wrapped[2].to_string(), c);
    }
}
