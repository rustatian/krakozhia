use std::borrow::Cow;
use std::io::Cursor;
use std::sync::OnceLock;

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use two_face::re_exports::syntect::easy::HighlightLines;
use two_face::re_exports::syntect::highlighting::{FontStyle, Theme, ThemeSet};
use two_face::re_exports::syntect::parsing::{SyntaxReference, SyntaxSet};
use two_face::re_exports::syntect::util::LinesWithEndings;
use unicode_segmentation::UnicodeSegmentation;

use super::theme::{
    BG_PANEL, FG_ACCENT, FG_BORDER, FG_MUTED, FG_TEXT, border_style, sanitize_lines,
    sanitize_terminal_text, truncate_sanitized_display_width,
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

// Upstream extras/sublime/tokyonight_night.tmTheme from folke/tokyonight.nvim@5909510.
const TOKYO_NIGHT_TM_THEME: &str = include_str!("../../assets/tokyonight_night.tmTheme");

fn engine() -> &'static HighlightEngine {
    static ENGINE: OnceLock<HighlightEngine> = OnceLock::new();
    ENGINE.get_or_init(|| {
        let syntaxes = two_face::syntax::extra_newlines();
        let theme = ThemeSet::load_from_reader(&mut Cursor::new(TOKYO_NIGHT_TM_THEME.as_bytes()))
            .expect("embedded Tokyo Night .tmTheme must parse");
        HighlightEngine { syntaxes, theme }
    })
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
    let plain_style = Style::new().fg(FG_TEXT).bg(BG_PANEL);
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
                    let fg = syn_style.foreground;
                    let mut style = Style::new().fg(Color::Rgb(fg.r, fg.g, fg.b)).bg(BG_PANEL);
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
    let card_border = border_style().bg(BG_PANEL);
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
            Style::new()
                .fg(FG_ACCENT)
                .bg(BG_PANEL)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(format!(" {}╮", "─".repeat(fill_w)), card_border),
    ])
}

fn plain_code_lines(dedented: &str) -> Vec<Line<'static>> {
    let style = Style::new().fg(FG_TEXT).bg(BG_PANEL);
    dedented
        .split('\n')
        .map(|line| Line::from(Span::styled(line.to_string(), style)))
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

    let card_border = border_style().bg(BG_PANEL);
    let pad_bg = Style::new().bg(BG_PANEL);
    let gutter_style = Style::new().fg(FG_MUTED).bg(BG_PANEL);
    let inner_sep_style = Style::new().fg(FG_BORDER).bg(BG_PANEL);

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
                spans.push(Span::styled(" │ ", inner_sep_style));
            }
            let used_w: usize = content_spans.iter().map(Span::width).sum();
            spans.extend(content_spans);
            if used_w < code_col_w {
                spans.push(Span::styled(" ".repeat(code_col_w - used_w), pad_bg));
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
    use crate::ui::theme::{BG_PANEL, FG_TEXT};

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
            let mut rgb_colors = Vec::new();
            for line in lines.iter().skip(1).take(lines.len().saturating_sub(2)) {
                for span in &line.spans {
                    if let Some(Color::Rgb(r, g, b)) = span.style.fg
                        && !span.content.trim().is_empty()
                        && span.content.trim() != "│"
                    {
                        assert_eq!(span.style.bg, Some(BG_PANEL), "lang={lang} span={span:?}");
                        let c = (r, g, b);
                        if !rgb_colors.contains(&c) {
                            rgb_colors.push(c);
                        }
                    }
                }
            }
            assert!(
                rgb_colors.len() >= 2,
                "expected multiple RGB colors for {lang}, got {rgb_colors:?}"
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
        let text_span = plain[1]
            .spans
            .iter()
            .find(|s| s.content.contains("plain text line"))
            .expect("plain span");
        assert_eq!(text_span.style.fg, Some(FG_TEXT));
        assert_eq!(text_span.style.bg, Some(BG_PANEL));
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
        assert!(lines[2].spans.iter().any(|s| s.style.bg == Some(BG_PANEL)));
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
        let mut colors = std::collections::BTreeSet::new();
        let fg_for = |token: &str| -> Option<Color> {
            lines
                .iter()
                .skip(1)
                .take(lines.len().saturating_sub(2))
                .flat_map(|line| line.spans.iter())
                .skip_while(|span| span.content.trim() != "│")
                .find(|span| span.content.trim() == token)
                .and_then(|span| span.style.fg)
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
                if after_gutter
                    && let Some(Color::Rgb(r, g, b)) = span.style.fg
                    && !span.content.trim().is_empty()
                {
                    colors.insert((r, g, b));
                }
            }
        }
        assert!(
            colors.len() >= 3,
            "expected at least 3 code-body RGB colors, got {colors:?}"
        );
        let some_fg = fg_for("Some");
        let eq_fg = fg_for("=");
        let state_fg = fg_for("state");
        assert!(
            some_fg.is_some() && eq_fg.is_some() && state_fg.is_some(),
            "missing token colors: Some={some_fg:?} eq={eq_fg:?} state={state_fg:?}"
        );
        assert!(
            !(some_fg == eq_fg && eq_fg == state_fg),
            "expected distinct colors across Some={some_fg:?}, eq={eq_fg:?}, state={state_fg:?}"
        );
    }

    #[test]
    fn render_code_card_highlights_go_function_calls_distinct_from_variables() {
        let code = "header := strings.TrimSpace(cleaned[i : i+openIdx])\nif depth == 0 && header == \"@media\" {\n    inMobileMedia = true\n}";
        let lines = render_code_card(&CodeCardSpec {
            header: "go",
            code,
            lang_hint: Some("go"),
            file_path: None,
            start_line: None,
            width: 80,
        });
        let fg_for = |token: &str| -> Option<Color> {
            lines
                .iter()
                .skip(1)
                .take(lines.len().saturating_sub(2))
                .flat_map(|line| line.spans.iter())
                .find(|span| span.content.trim() == token)
                .and_then(|span| span.style.fg)
        };
        let fn_fg = fg_for("TrimSpace").expect("TrimSpace fg");
        let pkg_fg = fg_for("strings").expect("strings fg");
        let var_fg = fg_for("header").expect("header fg");
        let str_fg = lines
            .iter()
            .skip(1)
            .take(lines.len().saturating_sub(2))
            .flat_map(|line| line.spans.iter())
            .find(|span| span.content.contains("@media"))
            .and_then(|span| span.style.fg)
            .expect("@media fg");
        assert_ne!(fn_fg, pkg_fg, "fn={fn_fg:?} pkg={pkg_fg:?}");
        assert_ne!(fn_fg, var_fg, "fn={fn_fg:?} var={var_fg:?}");
        assert_ne!(str_fg, var_fg, "str={str_fg:?} var={var_fg:?}");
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
        assert_eq!(text_span.style.fg, Some(FG_TEXT));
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
        assert_eq!(code_span.style.fg, Some(FG_TEXT));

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
        assert_eq!(block_span.style.fg, Some(FG_TEXT));
    }

    #[test]
    fn wrap_styled_line_preserves_zwj_emoji_at_boundary() {
        let style = Style::new().fg(FG_TEXT).bg(BG_PANEL);
        let rows = wrap_styled_line(
            &[StyledFragment {
                text: "ab👩‍💻z".to_string(),
                style,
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
    fn highlight_engine_uses_tokyo_night_theme() {
        let theme = &engine().theme;
        assert_eq!(theme.name.as_deref(), Some("TokyoNight"));
        let bg = theme.settings.background.expect("theme background");
        assert_eq!((bg.r, bg.g, bg.b, bg.a), (0x1a, 0x1b, 0x26, 0xff));
        let fg = theme.settings.foreground.expect("theme foreground");
        assert_eq!((fg.r, fg.g, fg.b, fg.a), (0xc0, 0xca, 0xf5, 0xff));

        let lines = render_code_card(&CodeCardSpec {
            header: "go",
            code: "const s = \"hello\"",
            lang_hint: Some("go"),
            file_path: None,
            start_line: None,
            width: 40,
        });
        let str_span = lines
            .iter()
            .flat_map(|line| line.spans.iter())
            .find(|span| span.content.contains("hello"))
            .expect("string literal span");
        assert_eq!(str_span.style.fg, Some(Color::Rgb(158, 206, 106)));
        assert_eq!(str_span.style.bg, Some(BG_PANEL));
    }
}
