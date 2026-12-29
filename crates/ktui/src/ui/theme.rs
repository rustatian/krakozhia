use ratatui::Frame;
use ratatui::layout::{Margin, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Scrollbar, ScrollbarOrientation, ScrollbarState};
use unicode_segmentation::UnicodeSegmentation;

use krakozhia_protocol::audit::{ReviewAuditRunStatus, ReviewAuditStatus};
use krakozhia_protocol::finding::{
    FindingVerificationStatus, ReviewFindingHumanDecision, ReviewFindingSeverity,
};
use krakozhia_protocol::review::ReviewStatus;

// Tokyo Night (night) palette from folke/tokyonight.nvim.
const BG_SURFACE: Color = Color::Rgb(26, 27, 38); // bg #1a1b26
pub(super) const BG_PANEL: Color = Color::Rgb(22, 22, 30); // bg_dark #16161e
const BG_SELECTED: Color = Color::Rgb(40, 52, 87); // bg_visual #283457
pub(super) const FG_TEXT: Color = Color::Rgb(192, 202, 245); // fg #c0caf5
pub(super) const FG_MUTED: Color = Color::Rgb(115, 122, 162); // dark5 #737aa2
pub(super) const FG_ACCENT: Color = Color::Rgb(122, 162, 247); // blue #7aa2f7
pub(super) const FG_SUCCESS: Color = Color::Rgb(158, 206, 106); // green #9ece6a
pub(super) const FG_WARNING: Color = Color::Rgb(224, 175, 104); // yellow #e0af68
pub(super) const FG_ERROR: Color = Color::Rgb(247, 118, 142); // red #f7768e
pub(super) const FG_PURPLE: Color = Color::Rgb(187, 154, 247); // magenta #bb9af7
pub(super) const FG_BORDER: Color = Color::Rgb(65, 72, 104); // terminal_black #414868

#[derive(Clone, Copy)]
pub(super) struct Badge {
    pub(super) label: &'static str,
    pub(super) color: Color,
}

impl Badge {
    pub(super) const fn new(label: &'static str, color: Color) -> Self {
        Self { label, color }
    }

    pub(super) fn span(self) -> Span<'static> {
        Span::styled(self.label, Style::new().fg(self.color))
    }

    pub(super) fn bold_span(self) -> Span<'static> {
        Span::styled(
            self.label,
            Style::new().fg(self.color).add_modifier(Modifier::BOLD),
        )
    }
}

pub(super) const fn base_style() -> Style {
    Style::new().fg(FG_TEXT).bg(BG_SURFACE)
}

pub(super) const fn panel_style() -> Style {
    Style::new().bg(BG_PANEL).fg(FG_TEXT)
}

pub(super) const fn active_pill_style() -> Style {
    Style::new()
        .fg(BG_PANEL)
        .bg(FG_ACCENT)
        .add_modifier(Modifier::BOLD)
}

pub(super) const fn muted_style() -> Style {
    Style::new().fg(FG_MUTED)
}

pub(super) const fn border_style() -> Style {
    Style::new().fg(FG_BORDER)
}

pub(super) const fn focused_border_style() -> Style {
    Style::new().fg(FG_ACCENT).add_modifier(Modifier::BOLD)
}

pub(super) const fn selected_style() -> Style {
    Style::new()
        .fg(FG_TEXT)
        .bg(BG_SELECTED)
        .add_modifier(Modifier::BOLD)
}

pub(super) const fn bar_pad(width: u16) -> &'static str {
    if width >= 90 { "  " } else { " " }
}

pub(super) fn list_scroll_offset(selected: usize, max_visible: usize) -> usize {
    if max_visible > 0 && selected >= max_visible {
        selected + 1 - max_visible
    } else {
        0
    }
}

fn sanitize_terminal_text_into(out: &mut String, input: &str) {
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\x1b' => match chars.peek().copied() {
                Some(']' | 'P' | '^' | '_' | 'X') => {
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
                    let _ = chars.by_ref().find(|c| ('@'..='~').contains(c));
                }
                Some(next) if next != '\n' => {
                    let _ = chars.next();
                }
                _ => {}
            },
            '\u{9b}' => {
                let _ = chars.by_ref().find(|c| ('@'..='~').contains(c));
            }
            '\t' => out.push_str("    "),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
}

/// Removes terminal escape sequences (OSC, CSI, DCS, C1) and control characters from untrusted text.
pub fn sanitize_terminal_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    sanitize_terminal_text_into(&mut out, input);
    out
}

fn truncate_sanitized_chars(clean: &str, max_chars: usize) -> Option<String> {
    if max_chars == 0 {
        return Some(String::new());
    }
    if clean.chars().count() <= max_chars {
        return None;
    }
    if max_chars <= 3 {
        return Some(clean.chars().take(max_chars).collect());
    }
    let mut out: String = clean.chars().take(max_chars - 3).collect();
    out.push_str("...");
    Some(out)
}

pub(super) fn truncate_chars(input: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let clean = sanitize_terminal_text(input);
    truncate_sanitized_chars(&clean, max_chars).unwrap_or(clean)
}

/// Normalizes line endings and removes terminal control sequences line by line in one pass.
pub(super) fn sanitize_lines(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut wrote_line = false;
    let mut chunks = input.split('\n').peekable();
    while let Some(chunk) = chunks.next() {
        let trimmed = if chunks.peek().is_some() {
            chunk.strip_suffix('\r').unwrap_or(chunk)
        } else {
            chunk
        };
        for segment in trimmed.split('\r') {
            if wrote_line {
                out.push('\n');
            }
            sanitize_terminal_text_into(&mut out, segment);
            wrote_line = true;
        }
    }
    out
}

pub(super) fn truncate_sanitized_display_width(clean: &str, max_width: usize) -> String {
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

pub(super) fn truncate_display_width(input: &str, max_width: usize) -> String {
    if max_width == 0 {
        return String::new();
    }
    let clean = sanitize_terminal_text(input);
    truncate_sanitized_display_width(&clean, max_width)
}

pub(super) fn single_line_excerpt(input: &str, max_chars: usize) -> String {
    let flat: String = input
        .chars()
        .map(|ch| match ch {
            '\n' | '\r' | '\t' => ' ',
            _ => ch,
        })
        .collect();
    let clean = sanitize_terminal_text(&flat);
    let trimmed = clean.trim();
    truncate_sanitized_chars(trimmed, max_chars).unwrap_or_else(|| trimmed.to_string())
}

pub(super) const fn review_status_badge(status: ReviewStatus) -> Badge {
    match status {
        ReviewStatus::Open => Badge::new("OPEN", FG_ACCENT),
        ReviewStatus::Approved => Badge::new("APPR", FG_SUCCESS),
    }
}

pub(super) const fn audit_status_badge(status: ReviewAuditStatus) -> Badge {
    match status {
        ReviewAuditStatus::Reviewing => Badge::new("REVIEW", FG_ACCENT),
        ReviewAuditStatus::AwaitingHuman => Badge::new("HUMAN", FG_WARNING),
        ReviewAuditStatus::FixesApproved => Badge::new("FIXING", FG_PURPLE),
        ReviewAuditStatus::Completed => Badge::new("DONE", FG_SUCCESS),
        ReviewAuditStatus::Failed => Badge::new("FAILED", FG_ERROR),
        ReviewAuditStatus::Cancelled => Badge::new("CANCEL", FG_MUTED),
    }
}

pub(super) const fn run_status_color(status: ReviewAuditRunStatus) -> Color {
    match status {
        ReviewAuditRunStatus::Running => FG_ACCENT,
        ReviewAuditRunStatus::Completed => FG_SUCCESS,
        ReviewAuditRunStatus::Failed => FG_ERROR,
        ReviewAuditRunStatus::Skipped | ReviewAuditRunStatus::Cancelled => FG_MUTED,
        ReviewAuditRunStatus::Queued => FG_WARNING,
    }
}

pub(super) const fn severity_badge(severity: ReviewFindingSeverity) -> Badge {
    match severity {
        ReviewFindingSeverity::Critical => Badge::new("CRIT", FG_ERROR),
        ReviewFindingSeverity::High => Badge::new("HIGH", FG_WARNING),
        ReviewFindingSeverity::Medium => Badge::new("MED", FG_ACCENT),
        ReviewFindingSeverity::Low => Badge::new("LOW", FG_MUTED),
    }
}

pub(super) const fn verification_badge(status: FindingVerificationStatus) -> Badge {
    match status {
        FindingVerificationStatus::Verified => Badge::new("VER", FG_SUCCESS),
        FindingVerificationStatus::Unverified => Badge::new("UNVER", FG_WARNING),
        FindingVerificationStatus::VerifierDismissed
        | FindingVerificationStatus::HumanDismissed => Badge::new("DISM", FG_MUTED),
        FindingVerificationStatus::Pending => Badge::new("PEND", FG_ACCENT),
    }
}

pub(super) const fn decision_badge(decision: ReviewFindingHumanDecision) -> Badge {
    match decision {
        ReviewFindingHumanDecision::Approved => Badge::new("FIX", FG_SUCCESS),
        ReviewFindingHumanDecision::Rejected => Badge::new("SKIP", FG_MUTED),
        ReviewFindingHumanDecision::Pending => Badge::new("PEND", FG_WARNING),
    }
}

pub(super) const fn compact_severity_badge(severity: ReviewFindingSeverity) -> Badge {
    let color = severity_badge(severity).color;
    let label = match severity {
        ReviewFindingSeverity::Critical => "C",
        ReviewFindingSeverity::High => "H",
        ReviewFindingSeverity::Medium => "M",
        ReviewFindingSeverity::Low => "L",
    };
    Badge::new(label, color)
}

pub(super) const fn compact_verification_badge(status: FindingVerificationStatus) -> Badge {
    let color = verification_badge(status).color;
    let label = match status {
        FindingVerificationStatus::Verified => "V",
        FindingVerificationStatus::Unverified => "U",
        FindingVerificationStatus::VerifierDismissed
        | FindingVerificationStatus::HumanDismissed => "×",
        FindingVerificationStatus::Pending => "·",
    };
    Badge::new(label, color)
}

pub(super) const fn compact_decision_badge(decision: ReviewFindingHumanDecision) -> Badge {
    let color = decision_badge(decision).color;
    let label = match decision {
        ReviewFindingHumanDecision::Approved => "F",
        ReviewFindingHumanDecision::Rejected => "S",
        ReviewFindingHumanDecision::Pending => "P",
    };
    Badge::new(label, color)
}

/// Joins complete hint tokens that fit in `max_width`, truncating only if the first hint overflows.
pub(super) fn join_fitting_hints(hints: &[&str], sep: &str, max_width: usize) -> String {
    let Some((first, rest)) = hints.split_first() else {
        return String::new();
    };
    if max_width == 0 {
        return String::new();
    }
    let first_w = Span::raw(*first).width();
    if first_w > max_width {
        return truncate_display_width(first, max_width);
    }
    let sep_w = Span::raw(sep).width();
    let mut out = String::from(*first);
    let mut used_w = first_w;
    for hint in rest {
        let hint_w = Span::raw(*hint).width();
        if used_w + sep_w + hint_w > max_width {
            break;
        }
        out.push_str(sep);
        out.push_str(hint);
        used_w += sep_w + hint_w;
    }
    out
}

struct SpanSlice {
    span_idx: usize,
    start: usize,
    end: usize,
    width: usize,
}

#[derive(Default)]
struct GraphemeBuffer {
    items: Vec<SpanSlice>,
    width: usize,
    zw_items: usize,
}

impl GraphemeBuffer {
    fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    fn clear(&mut self) {
        self.items.clear();
        self.width = 0;
        self.zw_items = 0;
    }

    fn push(&mut self, entry: SpanSlice, max_zw_items: usize) {
        if entry.width == 0 {
            if self.zw_items >= max_zw_items {
                return;
            }
            self.zw_items += 1;
        }
        self.width += entry.width;
        self.items.push(entry);
    }
}

struct WrapCursor {
    row_spans: Vec<Span<'static>>,
    run_text: String,
    run_style: Option<Style>,
    cur_w: usize,
    max_width: usize,
    row_zw_items: usize,
}

impl WrapCursor {
    fn new(max_width: usize) -> Self {
        Self {
            row_spans: Vec::new(),
            run_text: String::new(),
            run_style: None,
            cur_w: 0,
            max_width,
            row_zw_items: 0,
        }
    }

    fn flush_run(&mut self) {
        if let Some(st) = self.run_style.take()
            && !self.run_text.is_empty()
        {
            self.row_spans
                .push(Span::styled(std::mem::take(&mut self.run_text), st));
        }
    }

    fn push_grapheme(&mut self, text: &str, width: usize, style: Style) {
        if width == 0 {
            if self.row_zw_items >= self.max_width {
                return;
            }
            self.row_zw_items += 1;
        }
        if self.run_style != Some(style) {
            self.flush_run();
            self.run_style = Some(style);
        }
        self.run_text.push_str(text);
        self.cur_w += width;
    }

    fn push_grapheme_wrapped(
        &mut self,
        out: &mut Vec<Line<'static>>,
        text: &str,
        width: usize,
        style: Style,
    ) {
        if width > 0 && self.cur_w > 0 && self.cur_w + width > self.max_width {
            self.break_line(out);
        }
        self.push_grapheme(text, width, style);
    }

    fn push_graphemes(&mut self, spans: &[Span<'static>], items: &[SpanSlice]) {
        for g in items {
            let span = &spans[g.span_idx];
            self.push_grapheme(&span.content[g.start..g.end], g.width, span.style);
        }
    }

    fn break_line(&mut self, out: &mut Vec<Line<'static>>) {
        self.flush_run();
        out.push(Line::from(std::mem::take(&mut self.row_spans)));
        self.cur_w = 0;
        self.row_zw_items = 0;
    }

    fn place_word(
        &mut self,
        out: &mut Vec<Line<'static>>,
        spans: &[Span<'static>],
        pending_ws: &mut GraphemeBuffer,
        ws_overflowed: &mut bool,
        word_buf: &mut GraphemeBuffer,
    ) {
        if self.cur_w > 0
            && !*ws_overflowed
            && self.cur_w + pending_ws.width + word_buf.width <= self.max_width
        {
            self.push_graphemes(spans, &pending_ws.items);
        } else if self.cur_w > 0 {
            self.break_line(out);
        }
        pending_ws.clear();
        *ws_overflowed = false;
        self.push_graphemes(spans, &word_buf.items);
        word_buf.clear();
    }
}

struct WrapScratch {
    cursor: WrapCursor,
    pending_ws: GraphemeBuffer,
    word_buf: GraphemeBuffer,
}

impl WrapScratch {
    fn new(max_width: usize) -> Self {
        Self {
            cursor: WrapCursor::new(max_width),
            pending_ws: GraphemeBuffer::default(),
            word_buf: GraphemeBuffer::default(),
        }
    }
}

fn fits_within_bounds(line: &Line<'_>, max_width: usize) -> bool {
    if line.spans.len() > max_width.saturating_mul(2) {
        return false;
    }
    let mut width = 0usize;
    let mut zw_items = 0usize;
    for span in &line.spans {
        let content = span.content.as_ref();
        let bytes = content.as_bytes();
        if width.saturating_add(bytes.len()) <= max_width
            && bytes.iter().all(|b| (0x20..=0x7e).contains(b))
        {
            width += bytes.len();
            continue;
        }
        for g in UnicodeSegmentation::graphemes(content, true) {
            let gw = Span::raw(g).width();
            if gw == 0 {
                zw_items += 1;
                if zw_items > max_width {
                    return false;
                }
                continue;
            }
            width = width.saturating_add(gw);
            if width > max_width {
                return false;
            }
        }
    }
    true
}

fn wrap_single_styled_line(
    line: Line<'static>,
    out: &mut Vec<Line<'static>>,
    scratch: &mut WrapScratch,
) {
    let max_width = scratch.cursor.max_width;
    if fits_within_bounds(&line, max_width) {
        out.push(line);
        return;
    }

    let WrapScratch {
        cursor,
        pending_ws,
        word_buf,
    } = scratch;
    let mut ws_overflowed = false;
    let mut in_overflow_word = false;
    let mut seen_non_ws = false;

    for (span_idx, span) in line.spans.iter().enumerate() {
        let style = span.style;
        for (start, g) in UnicodeSegmentation::grapheme_indices(span.content.as_ref(), true) {
            let end = start + g.len();
            if g.chars().all(char::is_whitespace) {
                if in_overflow_word {
                    in_overflow_word = false;
                } else if !word_buf.is_empty() {
                    cursor.place_word(out, &line.spans, pending_ws, &mut ws_overflowed, word_buf);
                }
                if ws_overflowed {
                    continue;
                }
                let gw = Span::raw(g).width();
                if !seen_non_ws {
                    if cursor.cur_w + gw <= max_width {
                        cursor.push_grapheme(g, gw, style);
                    } else {
                        ws_overflowed = true;
                    }
                } else if pending_ws.width + gw <= max_width {
                    pending_ws.push(
                        SpanSlice {
                            span_idx,
                            start,
                            end,
                            width: gw,
                        },
                        max_width,
                    );
                } else {
                    ws_overflowed = true;
                }
                continue;
            }

            seen_non_ws = true;
            let gw = Span::raw(g).width();
            if in_overflow_word {
                cursor.push_grapheme_wrapped(out, g, gw, style);
            } else if word_buf.width + gw > max_width {
                if cursor.cur_w > 0 {
                    cursor.break_line(out);
                }
                pending_ws.clear();
                ws_overflowed = false;
                cursor.push_graphemes(&line.spans, &word_buf.items);
                word_buf.clear();
                cursor.push_grapheme_wrapped(out, g, gw, style);
                in_overflow_word = true;
            } else {
                word_buf.push(
                    SpanSlice {
                        span_idx,
                        start,
                        end,
                        width: gw,
                    },
                    max_width,
                );
            }
        }
    }

    if !word_buf.is_empty() {
        cursor.place_word(out, &line.spans, pending_ws, &mut ws_overflowed, word_buf);
    } else {
        pending_ws.clear();
    }
    cursor.break_line(out);
}

/// Pre-wraps styled lines at word boundaries using grapheme display widths.
pub(super) fn wrap_styled_lines(lines: Vec<Line<'static>>, width: u16) -> Vec<Line<'static>> {
    if width == 0 {
        return Vec::new();
    }
    let mut wrapped = Vec::with_capacity(lines.len());
    let mut scratch = WrapScratch::new(usize::from(width));
    for line in lines {
        wrap_single_styled_line(line, &mut wrapped, &mut scratch);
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

pub(super) fn scroll_title_suffix(scroll: usize, max_scroll: usize) -> String {
    if max_scroll == 0 {
        return String::new();
    }
    let pct = (scroll.min(max_scroll).saturating_mul(100) / max_scroll).min(100);
    format!(" [{pct}%]")
}

pub(super) fn render_vertical_scrollbar(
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
    fn sanitize_lines_normalizes_endings_and_stops_osc_at_newline() {
        let input = "a\x1b]7501;unterminated\r\nb\rc\x1b[31md";
        assert_eq!(sanitize_lines(input), "a\nb\ncd");
        assert_eq!(sanitize_lines("x\r\r"), "x\n\n");
        assert_eq!(sanitize_lines("x\r"), "x\n");
        assert_eq!(sanitize_lines("a\r\nb\rc\r"), "a\nb\nc\n");
    }

    #[test]
    fn truncate_display_width_edge_cases_table() {
        let cases = [
            ("zero width", "abcdef", 0, ""),
            ("width one", "abcdef", 1, "a"),
            ("width two", "abcdef", 2, "ab"),
            ("width three", "abcdef", 3, "abc"),
            ("ansi stripped", "ok\x1b[31mred\x1b[0m", 10, "okred"),
            ("vs16 bounded", "a\u{26a0}\u{fe0f}bcd", 5, "a..."),
            (
                "vs16 fits",
                "a\u{26a0}\u{fe0f}bcde",
                6,
                "a\u{26a0}\u{fe0f}...",
            ),
            ("cjk odd width", "日本語テスト", 7, "日本..."),
        ];
        for (name, input, max_w, expected) in cases {
            let out = truncate_display_width(input, max_w);
            assert!(
                Span::raw(out.as_str()).width() <= max_w,
                "{name}: '{out}' exceeded width {max_w}"
            );
            assert_eq!(out, expected, "{name}");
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

    #[test]
    fn wrap_styled_lines_streams_overflowing_multispan_word_preserving_styles() {
        let red = Style::new().fg(FG_ERROR);
        let blue = Style::new().fg(FG_ACCENT);
        let line = Line::from(vec![
            Span::styled("hi ", red),
            Span::styled("ABCDE", red),
            Span::styled("FGHIJ", blue),
        ]);
        let wrapped = wrap_styled_lines(vec![line], 4);
        assert_eq!(
            wrapped,
            vec![
                Line::from(vec![Span::styled("hi", red)]),
                Line::from(vec![Span::styled("ABCD", red)]),
                Line::from(vec![Span::styled("E", red), Span::styled("FGH", blue)]),
                Line::from(vec![Span::styled("IJ", blue)]),
            ]
        );

        let placed = wrap_styled_lines(
            vec![Line::from(vec![
                Span::styled("ab", red),
                Span::styled("cd", blue),
                Span::styled(" e", red),
            ])],
            4,
        );
        assert_eq!(
            placed,
            vec![
                Line::from(vec![Span::styled("ab", red), Span::styled("cd", blue)]),
                Line::from(vec![Span::styled("e", red)]),
            ]
        );

        let overflow_flush = wrap_styled_lines(
            vec![Line::from(vec![
                Span::styled("ab", red),
                Span::styled("cd", blue),
                Span::styled("ef", red),
            ])],
            4,
        );
        assert_eq!(
            overflow_flush,
            vec![
                Line::from(vec![Span::styled("ab", red), Span::styled("cd", blue)]),
                Line::from(vec![Span::styled("ef", red)]),
            ]
        );
    }

    #[test]
    fn grapheme_buffer_caps_zero_width_and_resets_on_clear() {
        let mut buf = GraphemeBuffer::default();
        for _ in 0..40 {
            buf.push(
                SpanSlice {
                    span_idx: 0,
                    start: 0,
                    end: 3,
                    width: 0,
                },
                4,
            );
        }
        assert_eq!(buf.items.len(), 4);
        assert_eq!(buf.zw_items, 4);
        assert_eq!(buf.width, 0);

        buf.push(
            SpanSlice {
                span_idx: 0,
                start: 3,
                end: 4,
                width: 1,
            },
            4,
        );
        assert_eq!(buf.items.len(), 5);
        assert_eq!(buf.width, 1);

        buf.clear();
        assert!(buf.is_empty());
        assert_eq!(buf.zw_items, 0);
        assert_eq!(buf.width, 0);

        buf.push(
            SpanSlice {
                span_idx: 0,
                start: 0,
                end: 3,
                width: 0,
            },
            4,
        );
        assert_eq!(buf.items.len(), 1);
        assert_eq!(buf.zw_items, 1);
    }

    #[test]
    fn fits_within_bounds_handles_empty_boundaries_and_fitted_unicode() {
        assert!(fits_within_bounds(&Line::default(), 4));
        assert!(fits_within_bounds(&Line::from(""), 4));
        assert!(fits_within_bounds(&Line::from("abcd"), 4));
        assert!(fits_within_bounds(
            &Line::from(vec![Span::raw("ab"), Span::raw("cd")]),
            4
        ));
        assert!(fits_within_bounds(&Line::from("ab  "), 4));
        assert!(!fits_within_bounds(&Line::from("abcde"), 4));
        assert!(!fits_within_bounds(&Line::from("ab   "), 4));
        assert!(fits_within_bounds(&Line::from("│ let x = 1; │"), 20));

        let zw_table_row = Line::from(" \u{200b}   │ ok ");
        assert!(fits_within_bounds(&zw_table_row, 20));
        let preserved = wrap_styled_lines(vec![zw_table_row.clone()], 20);
        assert_eq!(preserved, vec![zw_table_row]);

        let short_zw = Line::from(format!("ok{}", "\u{200b}".repeat(5)));
        assert!(!fits_within_bounds(&short_zw, 4));

        let many_empty_spans = Line::from(vec![Span::raw(""); 9]);
        assert!(!fits_within_bounds(&many_empty_spans, 4));
        assert_eq!(
            wrap_styled_lines(vec![many_empty_spans], 4),
            vec![Line::from(Vec::<Span<'static>>::new())]
        );

        assert!(fits_within_bounds(&Line::from(vec![Span::raw(""); 8]), 4));
        assert!(fits_within_bounds(
            &Line::from(format!("ok{}", "\u{200b}".repeat(4))),
            4
        ));
        assert!(fits_within_bounds(&Line::from("日本"), 4));
        assert!(!fits_within_bounds(&Line::from("日本a"), 4));
        assert!(!fits_within_bounds(
            &Line::from(vec![Span::raw("ab"), Span::raw("cde")]),
            4
        ));
    }

    #[test]
    fn wrap_styled_lines_resets_scratch_between_lines() {
        let zw_reset = wrap_styled_lines(
            vec![
                Line::from(format!("ab{}", "\u{200b}".repeat(5))),
                Line::from("cd\u{200b}efg"),
            ],
            4,
        );
        assert_eq!(
            zw_reset.iter().map(ToString::to_string).collect::<Vec<_>>(),
            vec![
                format!("ab{}", "\u{200b}".repeat(4)),
                "cd\u{200b}ef".to_string(),
                "g".to_string(),
            ]
        );

        let cur_w_reset = wrap_styled_lines(vec![Line::from("1234 ab"), Line::from("cde fg")], 4);
        assert_eq!(
            cur_w_reset
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            vec!["1234", "ab", "cde", "fg"]
        );

        let pending_ws_reset = wrap_styled_lines(
            vec![
                Line::from(vec![Span::raw("1234"), Span::raw(" ab ")]),
                Line::from(" cd ef"),
            ],
            4,
        );
        assert_eq!(
            pending_ws_reset
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            vec!["1234", "ab", " cd", "ef"]
        );
    }

    #[test]
    fn wrap_styled_lines_handles_overflowing_whitespace_and_zero_width_chars() {
        assert_eq!(Span::raw("\u{2028}").width(), 1);
        assert_eq!(Span::raw("\u{200b}").width(), 0);

        let leading = wrap_styled_lines(vec![Line::from("      ab")], 4);
        assert_eq!(
            leading.iter().map(ToString::to_string).collect::<Vec<_>>(),
            vec!["    ", "ab"]
        );

        for input in ["   \u{3000} ab", "   \u{3000}a", "   \u{3000} a"] {
            let wide_leading = wrap_styled_lines(vec![Line::from(input)], 4);
            let expected_word = if input.ends_with("ab") { "ab" } else { "a" };
            assert_eq!(
                wide_leading
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>(),
                vec!["   ", expected_word],
                "input: {input:?}"
            );
        }

        let gap = wrap_styled_lines(vec![Line::from("ab       cd")], 4);
        assert_eq!(
            gap.iter().map(ToString::to_string).collect::<Vec<_>>(),
            vec!["ab", "cd"]
        );

        let wide_ws_zw = wrap_styled_lines(vec![Line::from("a   \u{3000}\u{200b}")], 4);
        assert_eq!(
            wide_ws_zw
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            vec!["a", "\u{200b}"]
        );

        let line_sep_ws = format!("a {}{}x yy", "\u{2028}".repeat(40), " ");
        let line_sep_ws_rows = wrap_styled_lines(vec![Line::from(line_sep_ws)], 4);
        assert_eq!(
            line_sep_ws_rows
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            vec!["a", "x yy"]
        );

        let short_zw = format!("ok{}", "\u{200b}".repeat(40));
        let short_zw_rows = wrap_styled_lines(vec![Line::from(short_zw)], 4);
        assert_eq!(
            short_zw_rows
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            vec![format!("ok{}", "\u{200b}".repeat(4))]
        );

        let red = Style::new().fg(FG_ERROR);
        let blue = Style::new().fg(FG_ACCENT);
        let short_zw_spans: Vec<Span<'static>> = (0..40)
            .map(|i| Span::styled("\u{200b}", if i % 2 == 0 { red } else { blue }))
            .collect();
        let short_zw_span_rows = wrap_styled_lines(vec![Line::from(short_zw_spans)], 4);
        assert_eq!(
            short_zw_span_rows,
            vec![Line::from(vec![
                Span::styled("\u{200b}", red),
                Span::styled("\u{200b}", blue),
                Span::styled("\u{200b}", red),
                Span::styled("\u{200b}", blue),
            ])]
        );

        let reset_zw = format!("ab{} cd\u{200b}e", "\u{200b}".repeat(4));
        let reset_zw_rows = wrap_styled_lines(vec![Line::from(reset_zw)], 4);
        assert_eq!(
            reset_zw_rows
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            vec![
                format!("ab{}", "\u{200b}".repeat(4)),
                "cd\u{200b}e".to_string()
            ]
        );

        let zw_word = format!("h a{}x yy", "\u{200b}".repeat(40));
        let zw_word_rows = wrap_styled_lines(vec![Line::from(zw_word)], 4);
        assert_eq!(
            zw_word_rows
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            vec![format!("h a{}x", "\u{200b}".repeat(4)), "yy".to_string()]
        );

        let mut overflow_zw_spans = vec![Span::styled("abcdef", red)];
        overflow_zw_spans
            .extend((0..40).map(|i| Span::styled("\u{200b}", if i % 2 == 0 { red } else { blue })));
        overflow_zw_spans.push(Span::styled("gh", red));
        let overflow_zw_rows = wrap_styled_lines(vec![Line::from(overflow_zw_spans)], 4);
        assert_eq!(overflow_zw_rows.len(), 2);
        assert_eq!(overflow_zw_rows[0].to_string(), "abcd");
        assert_eq!(
            overflow_zw_rows[1].to_string(),
            format!("ef{}gh", "\u{200b}".repeat(4))
        );
        assert!(overflow_zw_rows[1].spans.len() <= 6);

        let mut repeated_zw_spans: Vec<Span<'static>> = (0..40)
            .map(|i| Span::styled("\u{200b} ", if i % 2 == 0 { red } else { blue }))
            .collect();
        repeated_zw_spans.push(Span::styled("abcdef", red));
        let repeated_zw_rows = wrap_styled_lines(vec![Line::from(repeated_zw_spans)], 4);
        assert_eq!(repeated_zw_rows.len(), 2);
        assert_eq!(
            repeated_zw_rows[0].to_string(),
            format!("{}abcd", "\u{200b}".repeat(4))
        );
        assert!(repeated_zw_rows[0].spans.len() <= 5);
        assert_eq!(repeated_zw_rows[1].to_string(), "ef");

        let wide_zw = wrap_styled_lines(vec![Line::from("日\u{200b}x")], 1);
        assert_eq!(
            wide_zw.iter().map(ToString::to_string).collect::<Vec<_>>(),
            vec!["日\u{200b}", "x"]
        );
    }

    #[test]
    fn join_fitting_hints_handles_empty_partial_exact_and_ultra_narrow() {
        assert_eq!(join_fitting_hints(&[], "  ", 20), "");
        assert_eq!(join_fitting_hints(&["j/k:Move", "q:Quit"], "  ", 0), "");
        assert_eq!(
            join_fitting_hints(&["j/k:Move", "Enter:Open", "q:Quit"], "  ", 20),
            "j/k:Move  Enter:Open"
        );
        assert_eq!(
            join_fitting_hints(&["j/k:Move", "q:Quit"], "  ", 16),
            "j/k:Move  q:Quit"
        );
        assert_eq!(
            join_fitting_hints(&["j/k:Move", "q:Quit"], "  ", 12),
            "j/k:Move"
        );
        assert_eq!(
            join_fitting_hints(&["Enter:Open", "q:Quit"], "  ", 6),
            "Ent..."
        );
    }

    #[test]
    fn tokyo_night_palette_matches_upstream_night_values() {
        assert_eq!(BG_SURFACE, Color::Rgb(26, 27, 38));
        assert_eq!(BG_PANEL, Color::Rgb(22, 22, 30));
        assert_eq!(BG_SELECTED, Color::Rgb(40, 52, 87));
        assert_eq!(FG_TEXT, Color::Rgb(192, 202, 245));
        assert_eq!(FG_MUTED, Color::Rgb(115, 122, 162));
        assert_eq!(FG_ACCENT, Color::Rgb(122, 162, 247));
        assert_eq!(FG_SUCCESS, Color::Rgb(158, 206, 106));
        assert_eq!(FG_WARNING, Color::Rgb(224, 175, 104));
        assert_eq!(FG_ERROR, Color::Rgb(247, 118, 142));
        assert_eq!(FG_PURPLE, Color::Rgb(187, 154, 247));
        assert_eq!(FG_BORDER, Color::Rgb(65, 72, 104));
    }
}
