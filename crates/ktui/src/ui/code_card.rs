use std::borrow::Cow;

use ratatui::text::{Line, Span};
use unicode_segmentation::UnicodeSegmentation;

use super::style::{
    bold_style, border_style, muted_style, sanitize_lines, sanitize_terminal_text,
    truncate_sanitized_display_width,
};

pub(super) struct CodeCardSpec<'a> {
    pub(super) header: &'a str,
    pub(super) code: &'a str,
    pub(super) start_line: Option<usize>,
    pub(super) width: u16,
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

fn wrap_plain_line(line: &str, max_width: usize) -> Vec<String> {
    let mut rows = Vec::new();
    let mut current = String::new();
    let mut col = 0usize;

    for grapheme in UnicodeSegmentation::graphemes(line, true) {
        let gw = Span::raw(grapheme).width();
        if col > 0 && col + gw > max_width {
            rows.push(std::mem::take(&mut current));
            col = 0;
        }
        current.push_str(grapheme);
        col += gw;
    }
    if !current.is_empty() || rows.is_empty() {
        rows.push(current);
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
        Span::styled(label, bold_style()),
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

    let code_col_w = card_w - chrome_w;
    let mut out = Vec::with_capacity(estimated_lines + 2);
    out.push(build_top_border(spec.header, card_w));

    let card_border = border_style();
    let gutter_style = muted_style();

    for (idx, line) in dedented.split('\n').enumerate() {
        for (wrap_idx, content) in wrap_plain_line(line, code_col_w).into_iter().enumerate() {
            let used_w = Span::raw(content.as_str()).width();
            let mut spans = Vec::with_capacity(6);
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
            spans.push(Span::raw(content));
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
    use super::*;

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

    fn assert_no_colors(lines: &[Line<'_>], label: &str) {
        for line in lines {
            for span in &line.spans {
                assert_eq!(span.style.fg, None, "{label}: unexpected fg on {span:?}");
                assert_eq!(span.style.bg, None, "{label}: unexpected bg on {span:?}");
            }
        }
    }

    #[test]
    fn dedent_code_strips_common_indent_and_preserves_relative_indent() {
        let input = sanitize_lines("\t\tif a {\n\n\t\t    return b\n\t\t}");
        assert_eq!(dedent_code(&input), "if a {\n\n    return b\n}");
    }

    #[test]
    fn render_code_card_adds_line_numbers_only_when_start_line_is_some() {
        let with_nums = lines_text(&render_code_card(&CodeCardSpec {
            header: "Code · parse.go:82-83",
            code: "if ok {\n    return nil\n}",
            start_line: Some(82),
            width: 48,
        }));
        assert!(with_nums.contains("82 │ if ok {"), "{with_nums}");
        assert!(with_nums.contains("83 │     return nil"), "{with_nums}");

        let without_nums = lines_text(&render_code_card(&CodeCardSpec {
            header: "go",
            code: "if ok {\n    return nil\n}",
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
        assert_no_colors(&lines, "unicode");
    }

    #[test]
    fn render_code_card_sanitizes_terminal_escape_sequences() {
        let lines = render_code_card(&CodeCardSpec {
            header: "go\x1b]7501;state=error\x1b\\",
            code: "x := \"hi\x1b[31m\x07\"",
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
            start_line: Some(10),
            width: 40,
        });
        let text = lines_text(&lines);
        assert_eq!(lines.len(), 3, "expected top, 1 code row, bottom:\n{text}");
        assert!(text.contains("10 │ fn main() {}"), "{text}");
        assert!(!text.contains("11 │"), "{text}");
    }

    #[test]
    fn wrap_plain_line_preserves_zwj_emoji_at_boundary() {
        let rows = wrap_plain_line("ab👩‍💻z", 3);
        assert_eq!(rows, vec!["ab", "👩‍💻z"]);
    }

    #[test]
    fn infer_lang_label_maps_common_extensions_and_filenames() {
        assert_eq!(
            infer_lang_label("handler/parse.golang").as_deref(),
            Some("go")
        );
        assert_eq!(infer_lang_label("src/lib.rs").as_deref(), Some("rs"));
        assert_eq!(
            infer_lang_label("deploy/Dockerfile").as_deref(),
            Some("dockerfile")
        );
        assert_eq!(infer_lang_label("Makefile").as_deref(), Some("makefile"));
        assert_eq!(infer_lang_label("notes").as_deref(), None);
        assert_eq!(infer_lang_label("   ").as_deref(), None);
    }
}
