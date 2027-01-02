use std::borrow::Cow;
use std::sync::OnceLock;

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use two_face::re_exports::syntect::easy::HighlightLines;
use two_face::re_exports::syntect::highlighting::{Color as SyntectColor, FontStyle, Theme};
use two_face::re_exports::syntect::parsing::{SyntaxReference, SyntaxSet};
use two_face::re_exports::syntect::util::LinesWithEndings;
use two_face::theme::EmbeddedThemeName;
use unicode_segmentation::UnicodeSegmentation;

use super::style::{
    FG_ACCENT, border_style, muted_style, sanitize_lines, sanitize_terminal_text,
    truncate_sanitized_display_width,
};

const MAX_HIGHLIGHT_LINE_BYTES: usize = 4096;
const MAX_HIGHLIGHT_BLOCK_BYTES: usize = 64 * 1024;
const MAX_HIGHLIGHT_LINES: usize = 500;

pub(super) struct CodeCardSpec<'a> {
    pub(super) header: &'a str,
    pub(super) code: &'a str,
    pub(super) lang_hint: Option<&'a str>,
    pub(super) file_path: Option<&'a str>,
    pub(super) start_line: Option<usize>,
    pub(super) width: u16,
}

struct HighlightEngine {
    syntaxes: SyntaxSet,
    theme: Theme,
}

struct StyledFragment {
    text: String,
    style: Style,
}

/// Pre-warms the syntax-highlighting engine off the UI render loop.
pub fn warm_engine() {
    let _ = engine();
}

fn engine() -> &'static HighlightEngine {
    static ENGINE: OnceLock<HighlightEngine> = OnceLock::new();
    ENGINE.get_or_init(|| {
        let syntaxes = two_face::syntax::extra_newlines();
        let theme = two_face::theme::extra()
            .get(EmbeddedThemeName::Ansi)
            .clone();
        HighlightEngine { syntaxes, theme }
    })
}

/// Maps `bat`/`syntect` ANSI theme colors (`a == 0x00` palette index, `a == 0x01` default fg).
const fn syntect_ansi_color(color: SyntectColor) -> Option<Color> {
    match color.a {
        0x00 => Some(match color.r {
            0x00 => Color::Black,
            0x01 => Color::Red,
            0x02 => Color::Green,
            0x03 => Color::Yellow,
            0x04 => Color::Blue,
            0x05 => Color::Magenta,
            0x06 => Color::Cyan,
            0x07 => Color::Gray,
            0x08 => Color::DarkGray,
            0x09 => Color::LightRed,
            0x0a => Color::LightGreen,
            0x0b => Color::LightYellow,
            0x0c => Color::LightBlue,
            0x0d => Color::LightMagenta,
            0x0e => Color::LightCyan,
            0x0f => Color::White,
            idx => Color::Indexed(idx),
        }),
        _ => None,
    }
}

fn lowercase_cow(input: &str) -> Cow<'_, str> {
    if input.bytes().any(|b| b.is_ascii_uppercase()) {
        Cow::Owned(input.to_ascii_lowercase())
    } else {
        Cow::Borrowed(input)
    }
}

fn alias_for_lowercase(lower: &str) -> Option<&'static str> {
    match lower {
        "rs" | "rust" => Some("rs"),
        "go" | "golang" => Some("go"),
        "ts" | "typescript" => Some("ts"),
        "js" | "javascript" => Some("js"),
        "py" | "python" => Some("py"),
        "sh" | "bash" | "zsh" => Some("sh"),
        "yml" | "yaml" => Some("yaml"),
        "htm" | "html" => Some("html"),
        "cpp" | "cc" | "cxx" | "hpp" => Some("cpp"),
        "dockerfile" | "docker" => Some("Dockerfile"),
        "md" | "markdown" => Some("md"),
        "diff" | "patch" => Some("diff"),
        "proto" | "protobuf" => Some("proto"),
        _ => None,
    }
}

fn normalize_lang_alias(raw: &str) -> Cow<'_, str> {
    let trimmed = raw.trim();
    let lower = lowercase_cow(trimmed);
    match alias_for_lowercase(lower.as_ref()) {
        Some(mapped) => Cow::Borrowed(mapped),
        None => lower,
    }
}

/// Derives a short display language label from a file path when no fence tag is given.
pub(super) fn infer_lang_label(file_path: &str) -> Option<String> {
    let clean = file_path.trim();
    if clean.is_empty() {
        return None;
    }
    let file_name = clean.rsplit(['/', '\\']).next().unwrap_or(clean);
    if file_name.eq_ignore_ascii_case("dockerfile") {
        return Some("dockerfile".to_string());
    }
    if file_name.eq_ignore_ascii_case("makefile") {
        return Some("makefile".to_string());
    }
    let (_, ext) = file_name.rsplit_once('.')?;
    let trimmed = ext.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(normalize_lang_alias(trimmed).into_owned())
}

fn find_syntax_by_filename<'a>(
    syntaxes: &'a SyntaxSet,
    file_name: &str,
) -> Option<&'a SyntaxReference> {
    syntaxes.syntaxes().iter().find(|syntax| {
        syntax
            .file_extensions
            .iter()
            .any(|ext| ext.eq_ignore_ascii_case(file_name))
    })
}

fn resolve_syntax<'a>(
    syntaxes: &'a SyntaxSet,
    lang_hint: Option<&str>,
    file_path: Option<&str>,
) -> &'a SyntaxReference {
    if let Some(hint) = lang_hint.map(str::trim).filter(|s| !s.is_empty()) {
        let lower = lowercase_cow(hint);
        let mapped = alias_for_lowercase(lower.as_ref()).unwrap_or(lower.as_ref());
        return syntaxes
            .find_syntax_by_token(mapped)
            .or_else(|| syntaxes.find_syntax_by_extension(mapped))
            .or_else(|| syntaxes.find_syntax_by_token(lower.as_ref()))
            .or_else(|| syntaxes.find_syntax_by_extension(lower.as_ref()))
            .unwrap_or_else(|| syntaxes.find_syntax_plain_text());
    }
    if let Some(path) = file_path.map(str::trim).filter(|s| !s.is_empty()) {
        let file_name = path.rsplit(['/', '\\']).next().unwrap_or(path);
        if let Some(syn) = find_syntax_by_filename(syntaxes, file_name) {
            return syn;
        }
        if let Some((_, ext)) = file_name.rsplit_once('.') {
            let mapped = normalize_lang_alias(ext);
            if let Some(syn) = syntaxes
                .find_syntax_by_extension(mapped.as_ref())
                .or_else(|| syntaxes.find_syntax_by_extension(ext))
                .or_else(|| syntaxes.find_syntax_by_token(mapped.as_ref()))
            {
                return syn;
            }
        }
    }
    syntaxes.find_syntax_plain_text()
}

/// Removes common leading indentation across non-empty lines of already-sanitized text.
fn dedent_code(sanitized: &str) -> String {
    let min_indent = sanitized
        .split('\n')
        .filter(|line| !line.trim().is_empty())
        .map(|line| line.bytes().take_while(|&b| b == b' ').count())
        .min()
        .unwrap_or(0);
    let mut out = String::with_capacity(sanitized.len());
    for (idx, line) in sanitized.split('\n').enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        if !line.trim().is_empty() {
            out.push_str(&line[min_indent.min(line.len())..]);
        }
    }
    out
}

fn highlight_code_lines(
    code: &str,
    lang_hint: Option<&str>,
    file_path: Option<&str>,
) -> Vec<Vec<StyledFragment>> {
    let eng = engine();
    let syntax = resolve_syntax(&eng.syntaxes, lang_hint, file_path);
    let plain_style = Style::default();
    let is_plain = syntax.name.eq_ignore_ascii_case("plain text");
    let line_count = code.split('\n').count();
    let exceeds_block_limit =
        code.len() > MAX_HIGHLIGHT_BLOCK_BYTES || line_count > MAX_HIGHLIGHT_LINES;

    if is_plain || exceeds_block_limit {
        return code
            .split('\n')
            .map(|line| {
                vec![StyledFragment {
                    text: line.to_string(),
                    style: plain_style,
                }]
            })
            .collect();
    }

    let mut highlighter = HighlightLines::new(syntax, &eng.theme);
    let mut out = Vec::new();
    let mut highlight_aborted = false;
    for line in LinesWithEndings::from(code) {
        let trimmed_line = line.strip_suffix('\n').unwrap_or(line);
        if highlight_aborted || line.len() > MAX_HIGHLIGHT_LINE_BYTES {
            highlight_aborted = true;
            out.push(vec![StyledFragment {
                text: trimmed_line.to_string(),
                style: plain_style,
            }]);
            continue;
        }
        let fragments = match highlighter.highlight_line(line, &eng.syntaxes) {
            Ok(ranges) => {
                let mut parts = Vec::with_capacity(ranges.len());
                for (syn_style, text) in ranges {
                    let clean = text.trim_end_matches(['\n', '\r']);
                    if clean.is_empty() {
                        continue;
                    }
                    let mut style = Style::default();
                    if let Some(fg) = syntect_ansi_color(syn_style.foreground) {
                        style = style.fg(fg);
                    }
                    if syn_style.font_style.contains(FontStyle::BOLD) {
                        style = style.add_modifier(Modifier::BOLD);
                    }
                    if syn_style.font_style.contains(FontStyle::ITALIC) {
                        style = style.add_modifier(Modifier::ITALIC);
                    }
                    parts.push(StyledFragment {
                        text: clean.to_string(),
                        style,
                    });
                }
                parts
            }
            Err(_) => {
                highlight_aborted = true;
                vec![StyledFragment {
                    text: trimmed_line.to_string(),
                    style: plain_style,
                }]
            }
        };
        out.push(fragments);
    }
    if code.ends_with('\n') {
        out.push(Vec::new());
    }
    if out.is_empty() {
        out.push(Vec::new());
    }
    out
}

fn wrap_styled_line(fragments: &[StyledFragment], max_width: usize) -> Vec<Vec<Span<'static>>> {
    let mut rows = Vec::new();
    let mut row_spans: Vec<Span<'static>> = Vec::new();
    let mut run_text = String::new();
    let mut run_style: Option<Style> = None;
    let mut col = 0usize;

    let flush_run =
        |spans: &mut Vec<Span<'static>>, text: &mut String, style: &mut Option<Style>| {
            if let Some(st) = style.take()
                && !text.is_empty()
            {
                spans.push(Span::styled(std::mem::take(text), st));
            }
        };

    for frag in fragments {
        for grapheme in UnicodeSegmentation::graphemes(frag.text.as_str(), true) {
            let gw = Span::raw(grapheme).width();
            if col > 0 && col + gw > max_width {
                flush_run(&mut row_spans, &mut run_text, &mut run_style);
                rows.push(std::mem::take(&mut row_spans));
                col = 0;
            }
            if run_style != Some(frag.style) {
                flush_run(&mut row_spans, &mut run_text, &mut run_style);
                run_style = Some(frag.style);
            }
            run_text.push_str(grapheme);
            col += gw;
        }
    }
    flush_run(&mut row_spans, &mut run_text, &mut run_style);
    if !row_spans.is_empty() || rows.is_empty() {
        rows.push(row_spans);
    }
    rows
}

fn build_top_border(header: &str, card_w: usize) -> Line<'static> {
    let card_border = border_style();
    let clean_header = sanitize_terminal_text(header);
    let trimmed = clean_header.trim();
    if trimmed.is_empty() || card_w < 6 {
        return Line::from(Span::styled(
            format!("╭{}╮", "─".repeat(card_w.saturating_sub(2))),
            card_border,
        ));
    }
    let label = truncate_sanitized_display_width(trimmed, card_w - 6);
    let label_w = Span::raw(label.as_str()).width();
    let fill_w = card_w.saturating_sub(5 + label_w);
    Line::from(vec![
        Span::styled("╭─ ", card_border),
        Span::styled(
            label,
            Style::new().fg(FG_ACCENT).add_modifier(Modifier::BOLD),
        ),
        Span::styled(format!(" {}╮", "─".repeat(fill_w)), card_border),
    ])
}

fn plain_code_lines(dedented: &str) -> Vec<Line<'static>> {
    dedented
        .split('\n')
        .map(|line| Line::from(line.to_string()))
        .collect()
}

pub(super) fn render_code_card(spec: &CodeCardSpec<'_>) -> Vec<Line<'static>> {
    let sanitized_full = sanitize_lines(spec.code);
    render_code_card_sanitized(&CodeCardSpec {
        code: &sanitized_full,
        ..*spec
    })
}

/// Renders already line-sanitized code inside a framed card without re-running `sanitize_lines`.
pub(super) fn render_code_card_sanitized(spec: &CodeCardSpec<'_>) -> Vec<Line<'static>> {
    let sanitized = spec.code.strip_suffix('\n').unwrap_or(spec.code);
    if sanitized.is_empty() {
        return Vec::new();
    }
    let dedented = dedent_code(sanitized);
    let card_w = usize::from(spec.width);

    if card_w < 12 {
        return plain_code_lines(&dedented);
    }

    let estimated_lines = dedented.split('\n').count();
    let gutter_w = spec.start_line.map_or(0, |start| {
        start
            .saturating_add(estimated_lines.saturating_sub(1))
            .to_string()
            .len()
            .max(2)
    });
    let chrome_w = 2 + if gutter_w > 0 { gutter_w + 3 } else { 0 } + 2;
    if card_w <= chrome_w + 1 {
        return plain_code_lines(&dedented);
    }

    let source_lines = highlight_code_lines(&dedented, spec.lang_hint, spec.file_path);
    let code_col_w = card_w - chrome_w;

    let mut out = Vec::with_capacity(source_lines.len() + 2);
    out.push(build_top_border(spec.header, card_w));

    let card_border = border_style();
    let gutter_style = muted_style();

    for (idx, fragments) in source_lines.iter().enumerate() {
        let wrapped = wrap_styled_line(fragments, code_col_w);
        for (wrap_idx, content_spans) in wrapped.into_iter().enumerate() {
            let mut spans = Vec::with_capacity(content_spans.len() + 5);
            spans.push(Span::styled("│ ", card_border));
            if gutter_w > 0 {
                let gutter_text = if wrap_idx == 0
                    && let Some(start) = spec.start_line
                {
                    let line_no = start.saturating_add(idx);
                    format!("{line_no:>width$}", width = gutter_w)
                } else {
                    " ".repeat(gutter_w)
                };
                spans.push(Span::styled(gutter_text, gutter_style));
                spans.push(Span::styled(" │ ", card_border));
            }
            let used_w: usize = content_spans.iter().map(Span::width).sum();
            spans.extend(content_spans);
            if used_w < code_col_w {
                spans.push(Span::raw(" ".repeat(code_col_w - used_w)));
            }
            spans.push(Span::styled(" │", card_border));
            out.push(Line::from(spans));
        }
    }

    out.push(Line::from(Span::styled(
        format!("╰{}╯", "─".repeat(card_w.saturating_sub(2))),
        card_border,
    )));
    out
}

#[cfg(test)]
mod tests {
    use ratatui::style::Color;

    use super::*;

    fn assert_no_rgb_or_bg(lines: &[Line<'_>], label: &str) {
        for line in lines {
            for span in &line.spans {
                assert_eq!(span.style.bg, None, "{label}: unexpected bg on {span:?}");
                assert!(
                    !matches!(span.style.fg, Some(Color::Rgb(..))),
                    "{label}: unexpected RGB fg on {span:?}"
                );
            }
        }
    }

    fn lines_text(lines: &[Line<'_>]) -> String {
        lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn dedent_code_strips_common_indent_and_preserves_relative_indent() {
        let input = sanitize_lines("\t\tif a {\n\n\t\t    return b\n\t\t}");
        assert_eq!(dedent_code(&input), "if a {\n\n    return b\n}");
    }

    #[test]
    fn render_code_card_highlights_go_rust_ts_css_and_falls_back_for_unknown() {
        let cases = [
            ("go", "func main() { return 1 }"),
            ("rs", "pub fn f() -> usize { 1 }"),
            ("ts", "const x: number = 1;"),
            ("css", ".pin-row { display: grid; }"),
        ];
        for (lang, code) in cases {
            let lines = render_code_card(&CodeCardSpec {
                header: lang,
                code,
                lang_hint: Some(lang),
                file_path: None,
                start_line: None,
                width: 60,
            });
            assert_no_rgb_or_bg(&lines, lang);
            let mut ansi_colors = Vec::new();
            for line in lines.iter().skip(1).take(lines.len().saturating_sub(2)) {
                for span in &line.spans {
                    if let Some(c) = span.style.fg
                        && !span.content.trim().is_empty()
                        && span.content.trim() != "│"
                        && !ansi_colors.contains(&c)
                    {
                        ansi_colors.push(c);
                    }
                }
            }
            assert!(
                ansi_colors.len() >= 2,
                "expected multiple ANSI colors for {lang}, got {ansi_colors:?}"
            );
        }

        let plain = render_code_card(&CodeCardSpec {
            header: "unknown",
            code: "plain text line",
            lang_hint: Some("nonexistentlang"),
            file_path: None,
            start_line: None,
            width: 40,
        });
        assert_no_rgb_or_bg(&plain, "unknown");
        let text_span = plain[1]
            .spans
            .iter()
            .find(|s| s.content.contains("plain text line"))
            .expect("plain span");
        assert_eq!(text_span.style.fg, None);
        assert_eq!(text_span.style.bg, None);
    }

    #[test]
    fn render_code_card_adds_line_numbers_only_when_start_line_is_some() {
        let with_nums = lines_text(&render_code_card(&CodeCardSpec {
            header: "Code · parse.go:82-83",
            code: "if ok {\n    return nil\n}",
            lang_hint: None,
            file_path: Some("handler/parse.go"),
            start_line: Some(82),
            width: 48,
        }));
        assert!(with_nums.contains("82 │ if ok {"), "{with_nums}");
        assert!(with_nums.contains("83 │     return nil"), "{with_nums}");

        let without_nums = lines_text(&render_code_card(&CodeCardSpec {
            header: "go",
            code: "if ok {\n    return nil\n}",
            lang_hint: Some("go"),
            file_path: None,
            start_line: None,
            width: 48,
        }));
        assert!(!without_nums.contains("82 │"), "{without_nums}");
        assert!(without_nums.contains("│ if ok {"), "{without_nums}");
    }

    #[test]
    fn render_code_card_wraps_long_and_unicode_lines_uniformly_inside_frame() {
        let lines = render_code_card(&CodeCardSpec {
            header: "Code · unicode.go:9-10",
            code: "if a ≠ b && header == \"very_long_identifier_value\" {\n    // проверка → ок\n}",
            lang_hint: None,
            file_path: Some("unicode.go"),
            start_line: Some(9),
            width: 36,
        });
        assert!(lines.len() >= 5, "expected wrapped rows: {lines:?}");
        for (idx, line) in lines.iter().enumerate() {
            assert_eq!(line.width(), 36, "row {idx} width mismatch: {line:?}");
        }
        let text = lines_text(&lines);
        assert!(text.starts_with("╭─ "), "{text}");
        assert!(text.contains("╮\n"), "{text}");
        assert!(text.contains("╰"), "{text}");
        assert!(text.ends_with('╯'), "{text}");
        assert!(
            text.contains("≠") && text.contains("проверка → ок"),
            "{text}"
        );
        assert_no_rgb_or_bg(&lines, "unicode");
    }

    #[test]
    fn render_code_card_sanitizes_terminal_escape_sequences() {
        let lines = render_code_card(&CodeCardSpec {
            header: "go\x1b]7501;state=error\x1b\\",
            code: "x := \"hi\x1b[31m\x07\"",
            lang_hint: Some("go"),
            file_path: None,
            start_line: None,
            width: 40,
        });
        let text = lines_text(&lines);
        assert!(!text.contains('\x1b'), "{text}");
        assert!(!text.contains('\x07'), "{text}");
        assert!(text.contains("hi"), "{text}");
    }

    #[test]
    fn render_code_card_strips_single_posix_trailing_newline() {
        let lines = render_code_card(&CodeCardSpec {
            header: "Code · main.rs:10",
            code: "fn main() {}\n",
            lang_hint: Some("rs"),
            file_path: Some("main.rs"),
            start_line: Some(10),
            width: 40,
        });
        let text = lines_text(&lines);
        assert_eq!(lines.len(), 3, "expected top, 1 code row, bottom:\n{text}");
        assert!(text.contains("10 │ fn main() {}"), "{text}");
        assert!(!text.contains("11 │"), "{text}");
    }

    #[test]
    fn render_code_card_highlights_rust_expression_snippets_with_multiple_colors() {
        let code = "state.modal = Some(ModalState::ConfirmSendConfirmed {\n    confirmed_count: counts.confirmed,\n    pending_count: counts.pending,\n});";
        let lines = render_code_card(&CodeCardSpec {
            header: "Code · crates/ktui/src/runtime/keys.rs:469-472",
            code,
            lang_hint: None,
            file_path: Some("crates/ktui/src/runtime/keys.rs"),
            start_line: Some(469),
            width: 80,
        });
        assert_no_rgb_or_bg(&lines, "rust expression");
        let mut colors = std::collections::HashSet::new();
        let fg_for = |token: &str| -> Option<Color> {
            lines
                .iter()
                .skip(1)
                .take(lines.len().saturating_sub(2))
                .flat_map(|line| line.spans.iter())
                .skip_while(|span| span.content.trim() != "│")
                .find(|span| span.content.trim() == token)
                .unwrap_or_else(|| panic!("missing span for token {token:?}"))
                .style
                .fg
        };
        for line in lines.iter().skip(1).take(lines.len().saturating_sub(2)) {
            let mut after_gutter = false;
            let mut sep_seen = 0usize;
            for span in &line.spans {
                if span.content.trim() == "│" {
                    sep_seen += 1;
                    if sep_seen == 2 {
                        after_gutter = true;
                    }
                    continue;
                }
                if after_gutter && !span.content.trim().is_empty() {
                    colors.insert(span.style.fg);
                }
            }
        }
        assert!(
            colors.len() >= 2,
            "expected at least 2 code-body foreground styles, got {colors:?}"
        );
        let some_fg = fg_for("Some(ModalState::ConfirmSendConfirmed {");
        let eq_fg = fg_for("=");
        let state_fg = fg_for("state.modal");
        assert_eq!(eq_fg, Some(Color::Magenta), "eq={eq_fg:?}");
        assert_eq!(some_fg, None, "some={some_fg:?}");
        assert_eq!(state_fg, None, "state={state_fg:?}");
    }

    #[test]
    fn render_code_card_highlights_go_tokens_distinct_from_variables() {
        let code = "func parseHeader(raw string) bool {\n    header := strings.TrimSpace(raw)\n    if len(header) == 0 || header == \"@media\" {\n        return true\n    }\n    return false\n}";
        let lines = render_code_card(&CodeCardSpec {
            header: "go",
            code,
            lang_hint: Some("go"),
            file_path: None,
            start_line: None,
            width: 80,
        });
        assert_no_rgb_or_bg(&lines, "go tokens");
        let fg_for = |token: &str| -> Option<Color> {
            lines
                .iter()
                .skip(1)
                .take(lines.len().saturating_sub(2))
                .flat_map(|line| line.spans.iter())
                .find(|span| span.content.trim() == token)
                .unwrap_or_else(|| panic!("missing span for token {token:?}"))
                .style
                .fg
        };
        let fn_fg = fg_for("parseHeader");
        let kw_fg = fg_for("if");
        let num_fg = fg_for("0");
        let var_fg = fg_for("header");
        let str_fg = lines
            .iter()
            .skip(1)
            .take(lines.len().saturating_sub(2))
            .flat_map(|line| line.spans.iter())
            .find(|span| span.content.contains("@media"))
            .and_then(|span| span.style.fg);
        assert_eq!(fn_fg, Some(Color::Blue), "fn={fn_fg:?}");
        assert_eq!(kw_fg, Some(Color::Magenta), "kw={kw_fg:?}");
        assert_eq!(num_fg, Some(Color::Yellow), "num={num_fg:?}");
        assert_eq!(str_fg, Some(Color::Green), "str={str_fg:?}");
        assert_eq!(var_fg, None, "var={var_fg:?}");
    }

    #[test]
    fn render_code_card_keeps_unknown_fence_tag_plain_even_with_file_path() {
        let lines = render_code_card(&CodeCardSpec {
            header: "nonexistentlang",
            code: "pub fn f() -> usize { 1 }",
            lang_hint: Some("nonexistentlang"),
            file_path: Some("src/main.rs"),
            start_line: None,
            width: 50,
        });
        let text_span = lines[1]
            .spans
            .iter()
            .find(|s| s.content.contains("pub fn f()"))
            .expect("plain span");
        assert_eq!(text_span.style.fg, None);
    }

    #[test]
    fn render_code_card_falls_back_to_plain_on_oversized_line_and_block() {
        let long_line = format!("let x = \"{}\";", "a".repeat(MAX_HIGHLIGHT_LINE_BYTES + 16));
        let lines = render_code_card(&CodeCardSpec {
            header: "rs",
            code: &long_line,
            lang_hint: Some("rs"),
            file_path: None,
            start_line: None,
            width: 80,
        });
        let code_span = lines[1]
            .spans
            .iter()
            .find(|s| s.content.contains("let x"))
            .expect("oversized line span");
        assert_eq!(code_span.style.fg, None);

        let many_lines = vec!["pub fn f() {}"; MAX_HIGHLIGHT_LINES + 1].join("\n");
        let block_lines = render_code_card(&CodeCardSpec {
            header: "rs",
            code: &many_lines,
            lang_hint: Some("rs"),
            file_path: None,
            start_line: None,
            width: 40,
        });
        let block_span = block_lines[1]
            .spans
            .iter()
            .find(|s| s.content.contains("pub fn f()"))
            .expect("oversized block span");
        assert_eq!(block_span.style.fg, None);
    }

    #[test]
    fn wrap_styled_line_preserves_zwj_emoji_at_boundary() {
        let rows = wrap_styled_line(
            &[StyledFragment {
                text: "ab👩‍💻z".to_string(),
                style: Style::default(),
            }],
            3,
        );
        assert_eq!(rows.len(), 2, "expected 2 rows: {rows:?}");
        let row0: String = rows[0].iter().map(|s| s.content.as_ref()).collect();
        let row1: String = rows[1].iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(row0, "ab");
        assert_eq!(row1, "👩‍💻z");
    }

    #[test]
    fn syntect_ansi_color_maps_palette_default_and_rejects_rgb() {
        let cases = [
            (0x00, 0x00, Some(Color::Black)),
            (0x01, 0x00, Some(Color::Red)),
            (0x02, 0x00, Some(Color::Green)),
            (0x03, 0x00, Some(Color::Yellow)),
            (0x04, 0x00, Some(Color::Blue)),
            (0x05, 0x00, Some(Color::Magenta)),
            (0x06, 0x00, Some(Color::Cyan)),
            (0x07, 0x00, Some(Color::Gray)),
            (0x08, 0x00, Some(Color::DarkGray)),
            (0x09, 0x00, Some(Color::LightRed)),
            (0x0a, 0x00, Some(Color::LightGreen)),
            (0x0b, 0x00, Some(Color::LightYellow)),
            (0x0c, 0x00, Some(Color::LightBlue)),
            (0x0d, 0x00, Some(Color::LightMagenta)),
            (0x0e, 0x00, Some(Color::LightCyan)),
            (0x0f, 0x00, Some(Color::White)),
            (0x10, 0x00, Some(Color::Indexed(16))),
            (0x00, 0x01, None),
            (0x9e, 0xff, None),
        ];
        for (r, a, expected) in cases {
            let color = SyntectColor { r, g: 0, b: 0, a };
            assert_eq!(syntect_ansi_color(color), expected, "r={r:#x} a={a:#x}");
        }
    }

    #[test]
    fn highlight_engine_uses_ansi_theme_without_rgb_or_background_fills() {
        let theme = &engine().theme;
        assert_eq!(theme.name.as_deref(), Some("ANSI"));

        let lines = render_code_card(&CodeCardSpec {
            header: "go",
            code: "const s = \"hello\"",
            lang_hint: Some("go"),
            file_path: None,
            start_line: None,
            width: 40,
        });
        assert_no_rgb_or_bg(&lines, "go ansi");
        let str_span = lines
            .iter()
            .flat_map(|line| line.spans.iter())
            .find(|span| span.content.contains("hello"))
            .expect("string literal span");
        assert_eq!(str_span.style.fg, Some(Color::Green));
        assert_eq!(str_span.style.bg, None);
    }
}
