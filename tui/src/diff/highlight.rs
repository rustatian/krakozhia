use ratatui::style::Color;
use syntect::easy::HighlightLines;
use syntect::highlighting::{Style, Theme, ThemeSet};
use syntect::parsing::{SyntaxReference, SyntaxSet};

/// One syntax-highlighted segment within a single rendered source line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HighlightedSegment {
    pub text: String,
    pub fg: Option<Color>,
}

/// Syntax highlighter backed by `syntect` with plain-text fallback.
pub struct SyntaxHighlighter {
    syntax_set: SyntaxSet,
    theme: Theme,
}

impl Default for SyntaxHighlighter {
    fn default() -> Self {
        Self::new()
    }
}

impl SyntaxHighlighter {
    /// Loads default `syntect` syntax definitions and a dark theme.
    pub fn new() -> Self {
        let syntax_set = SyntaxSet::load_defaults_newlines();
        let mut themes = ThemeSet::load_defaults();
        let theme = themes
            .themes
            .remove("base16-ocean.dark")
            .or_else(|| themes.themes.into_values().next())
            .unwrap_or_default();
        Self { syntax_set, theme }
    }

    /// Returns true when a syntax definition matches `language` or `path`.
    pub fn has_syntax(&self, language: &str, path: &str) -> bool {
        self.find_syntax(language, path).is_some()
    }

    /// Highlights one line or returns plain text when no syntax matches.
    pub fn highlight_line(
        &self,
        language: &str,
        path: &str,
        line: &str,
    ) -> Vec<HighlightedSegment> {
        let Some(syntax) = self.find_syntax(language, path) else {
            return plain_segments(line);
        };
        let mut highlighter = HighlightLines::new(syntax, &self.theme);
        highlight_with_state(&mut highlighter, &self.syntax_set, line)
    }

    /// Highlights multiple contiguous lines while preserving parser state across lines.
    pub fn highlight_lines(
        &self,
        language: &str,
        path: &str,
        lines: &[&str],
    ) -> Vec<Vec<HighlightedSegment>> {
        let Some(syntax) = self.find_syntax(language, path) else {
            return lines.iter().map(|line| plain_segments(line)).collect();
        };
        let mut highlighter = HighlightLines::new(syntax, &self.theme);
        lines
            .iter()
            .map(|line| highlight_with_state(&mut highlighter, &self.syntax_set, line))
            .collect()
    }

    fn find_syntax(&self, language: &str, path: &str) -> Option<&SyntaxReference> {
        let token = language.trim().to_ascii_lowercase();
        if !token.is_empty() {
            let ext = match token.as_str() {
                "rust" => "rs",
                "typescript" => "ts",
                "tsx" => "tsx",
                "javascript" => "js",
                "python" => "py",
                "bash" => "sh",
                "markdown" => "md",
                "make" => "Makefile",
                other => other,
            };
            if let Some(syntax) = self
                .syntax_set
                .find_syntax_by_token(&token)
                .or_else(|| self.syntax_set.find_syntax_by_extension(ext))
                .or_else(|| self.syntax_set.find_syntax_by_name(language.trim()))
            {
                return Some(syntax);
            }
        }
        let file_name = path.rsplit('/').next().unwrap_or(path);
        let ext = file_name.rsplit_once('.').map(|(_, ext)| ext)?;
        self.syntax_set.find_syntax_by_extension(ext)
    }
}

fn plain_segments(line: &str) -> Vec<HighlightedSegment> {
    vec![HighlightedSegment {
        text: line.to_string(),
        fg: None,
    }]
}

fn highlight_with_state(
    highlighter: &mut HighlightLines<'_>,
    syntax_set: &SyntaxSet,
    line: &str,
) -> Vec<HighlightedSegment> {
    let with_newline = format!("{line}\n");
    let Ok(ranges) = highlighter.highlight_line(&with_newline, syntax_set) else {
        return plain_segments(line);
    };
    let mut out: Vec<HighlightedSegment> = Vec::with_capacity(ranges.len());
    for (style, text) in ranges {
        let trimmed = text.strip_suffix('\n').unwrap_or(text);
        if trimmed.is_empty() {
            continue;
        }
        let fg = Some(to_ratatui_color(style));
        if let Some(last) = out.last_mut()
            && last.fg == fg
        {
            last.text.push_str(trimmed);
            continue;
        }
        out.push(HighlightedSegment {
            text: trimmed.to_string(),
            fg,
        });
    }
    if out.is_empty() {
        plain_segments(line)
    } else {
        out
    }
}

fn to_ratatui_color(style: Style) -> Color {
    Color::Rgb(style.foreground.r, style.foreground.g, style.foreground.b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn highlighter_falls_back_to_plain_text_for_unknown_extension() {
        let highlighter = SyntaxHighlighter::new();
        assert!(!highlighter.has_syntax("", "data.unknownext123"));
        let segments = highlighter.highlight_line("", "data.unknownext123", "raw content");
        assert_eq!(
            segments,
            vec![HighlightedSegment {
                text: "raw content".to_string(),
                fg: None,
            }]
        );
    }

    #[test]
    fn highlighter_highlights_rust_source() {
        let highlighter = SyntaxHighlighter::new();
        assert!(highlighter.has_syntax("rust", "src/lib.rs"));
        let segments = highlighter.highlight_line("rust", "src/lib.rs", "pub fn demo() {}");
        let combined: String = segments.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(combined, "pub fn demo() {}");
        assert!(segments.iter().any(|s| s.fg.is_some()));
    }

    #[test]
    fn highlighter_preserves_multiline_block_comment_state() {
        let highlighter = SyntaxHighlighter::new();
        let lines = highlighter.highlight_lines("rust", "src/lib.rs", &["/* start", "end */"]);
        assert_eq!(lines.len(), 2);
        let first_text: String = lines[0].iter().map(|s| s.text.as_str()).collect();
        let second_text: String = lines[1].iter().map(|s| s.text.as_str()).collect();
        assert_eq!(first_text, "/* start");
        assert_eq!(second_text, "end */");
    }
}
