use std::borrow::Cow;

use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use super::highlight::{CodeCardSpec, infer_lang_label, render_code_card};
use super::theme::{
    BG_PANEL, FG_ACCENT, FG_MUTED, FG_PURPLE, FG_SUCCESS, FG_TEXT, border_style, muted_style,
    sanitize_terminal_text, single_line_excerpt,
};

struct ActiveLink {
    url: String,
    text: String,
}

struct ListState {
    next_index: Option<u64>,
}

struct TableBuffer {
    in_head: bool,
    headers: Vec<String>,
    rows: Vec<Vec<String>>,
    current_row: Vec<String>,
    current_cell: String,
}

impl TableBuffer {
    fn new() -> Self {
        Self {
            in_head: false,
            headers: Vec::new(),
            rows: Vec::new(),
            current_row: Vec::new(),
            current_cell: String::new(),
        }
    }

    fn finish_cell(&mut self) {
        let cell = std::mem::take(&mut self.current_cell);
        self.current_row.push(cell.trim().to_string());
    }

    fn finish_row(&mut self) {
        let row = std::mem::take(&mut self.current_row);
        if self.in_head {
            self.headers = row;
        } else if !row.is_empty() {
            self.rows.push(row);
        }
    }

    fn render(self) -> Vec<Line<'static>> {
        let col_count = self
            .headers
            .len()
            .max(self.rows.iter().map(Vec::len).max().unwrap_or(0));
        if col_count == 0 {
            return Vec::new();
        }
        let mut widths = vec![1usize; col_count];
        for (idx, cell) in self.headers.iter().enumerate() {
            widths[idx] = widths[idx].max(cell.chars().count());
        }
        for row in &self.rows {
            for (idx, cell) in row.iter().enumerate() {
                widths[idx] = widths[idx].max(cell.chars().count());
            }
        }

        let mut out = Vec::new();
        if !self.headers.is_empty() {
            let mut spans = Vec::new();
            for (idx, width) in widths.iter().enumerate() {
                if idx > 0 {
                    spans.push(Span::styled(" │ ", border_style()));
                }
                let text = self.headers.get(idx).map_or("", String::as_str);
                spans.push(Span::styled(
                    format!("{text:<width$}"),
                    Style::new().fg(FG_TEXT).add_modifier(Modifier::BOLD),
                ));
            }
            out.push(Line::from(spans));

            let sep = widths
                .iter()
                .map(|w| "─".repeat(*w))
                .collect::<Vec<_>>()
                .join("─┼─");
            out.push(Line::from(Span::styled(sep, border_style())));
        }

        for row in self.rows {
            let mut spans = Vec::new();
            for (idx, width) in widths.iter().enumerate() {
                if idx > 0 {
                    spans.push(Span::styled(" │ ", border_style()));
                }
                let text = row.get(idx).map_or("", String::as_str);
                spans.push(Span::styled(
                    format!("{text:<width$}"),
                    Style::new().fg(FG_TEXT),
                ));
            }
            out.push(Line::from(spans));
        }
        out
    }
}

struct CodeBlockBuffer {
    lang_hint: Option<String>,
    text: String,
}

struct MarkdownRenderer<'a> {
    width: u16,
    fallback_file_path: Option<&'a str>,
    lines: Vec<Line<'static>>,
    current: Vec<Span<'static>>,
    style_stack: Vec<Style>,
    lists: Vec<ListState>,
    blockquote_depth: usize,
    code_block: Option<CodeBlockBuffer>,
    pending_list_prefix: bool,
    link: Option<ActiveLink>,
    table: Option<TableBuffer>,
}

impl<'a> MarkdownRenderer<'a> {
    fn new(width: u16, fallback_file_path: Option<&'a str>) -> Self {
        Self {
            width,
            fallback_file_path,
            lines: Vec::new(),
            current: Vec::new(),
            style_stack: vec![Style::new().fg(FG_TEXT)],
            lists: Vec::new(),
            blockquote_depth: 0,
            code_block: None,
            pending_list_prefix: false,
            link: None,
            table: None,
        }
    }

    fn current_style(&self) -> Style {
        self.style_stack
            .last()
            .copied()
            .unwrap_or_else(|| Style::new().fg(FG_TEXT))
    }

    fn push_style(&mut self, style: Style) {
        self.style_stack.push(style);
    }

    fn pop_style(&mut self) {
        if self.style_stack.len() > 1 {
            self.style_stack.pop();
        }
    }

    fn push_blank_line_if_needed(&mut self) {
        if !self.current.is_empty() {
            self.flush_line();
        }
        if self
            .lines
            .last()
            .is_some_and(|line| !line.spans.is_empty() && line.width() > 0)
        {
            self.lines.push(Line::default());
        }
    }

    fn push_quote_prefix(&mut self) {
        for _ in 0..self.blockquote_depth {
            self.current
                .push(Span::styled("│ ", Style::new().fg(FG_PURPLE)));
        }
    }

    fn ensure_line_prefix(&mut self) {
        if !self.current.is_empty() {
            return;
        }
        self.push_quote_prefix();
        if self.pending_list_prefix {
            self.pending_list_prefix = false;
            let depth = self.lists.len();
            if let Some(list) = self.lists.last_mut() {
                let indent = "  ".repeat(depth.saturating_sub(1));
                if !indent.is_empty() {
                    self.current.push(Span::raw(indent));
                }
                match &mut list.next_index {
                    Some(index) => {
                        let marker = format!("{index}. ");
                        *index = index.saturating_add(1);
                        self.current
                            .push(Span::styled(marker, Style::new().fg(FG_ACCENT)));
                    }
                    None => {
                        self.current
                            .push(Span::styled("• ", Style::new().fg(FG_ACCENT)));
                    }
                }
            }
        } else if !self.lists.is_empty() {
            let indent = "  ".repeat(self.lists.len());
            self.current.push(Span::raw(indent));
        }
    }

    fn flush_line(&mut self) {
        let spans = std::mem::take(&mut self.current);
        self.lines.push(Line::from(spans));
    }

    fn push_text_span(&mut self, raw: &str, style: Style) {
        let clean = sanitize_terminal_text(raw);
        if clean.is_empty() {
            return;
        }
        if let Some(table) = self.table.as_mut() {
            table.current_cell.push_str(&clean);
            return;
        }
        if let Some(link) = self.link.as_mut() {
            link.text.push_str(&clean);
        }
        self.ensure_line_prefix();
        self.current.push(Span::styled(clean, style));
    }

    fn push_code_block_text(&mut self, raw: &str) {
        if let Some(buf) = self.code_block.as_mut() {
            buf.text.push_str(raw);
        }
    }

    fn flush_code_block(&mut self) {
        let Some(block) = self.code_block.take() else {
            return;
        };
        if block.text.is_empty() || block.text == "\n" || block.text == "\r\n" {
            return;
        }
        let prefix_w = (self.blockquote_depth + self.lists.len()) * 2;
        let card_width = self.width.saturating_sub(prefix_w as u16).max(12);
        let inferred_header: Cow<'_, str> = block
            .lang_hint
            .as_deref()
            .map(Cow::Borrowed)
            .or_else(|| {
                self.fallback_file_path
                    .and_then(infer_lang_label)
                    .map(Cow::Owned)
            })
            .unwrap_or(Cow::Borrowed(""));
        let card_lines = render_code_card(&CodeCardSpec {
            header: &inferred_header,
            code: &block.text,
            lang_hint: block.lang_hint.as_deref(),
            file_path: self.fallback_file_path,
            start_line: None,
            width: card_width,
        });
        for card_line in card_lines {
            let mut spans = Vec::with_capacity(
                card_line.spans.len() + self.blockquote_depth + usize::from(!self.lists.is_empty()),
            );
            for _ in 0..self.blockquote_depth {
                spans.push(Span::styled("│ ", Style::new().fg(FG_PURPLE)));
            }
            if !self.lists.is_empty() {
                spans.push(Span::raw("  ".repeat(self.lists.len())));
            }
            spans.extend(card_line.spans);
            self.lines.push(Line::from(spans));
        }
    }

    fn handle_start(&mut self, tag: Tag<'_>) {
        match tag {
            Tag::Heading { level, .. } => {
                self.push_blank_line_if_needed();
                let color = match level {
                    HeadingLevel::H1 | HeadingLevel::H2 => FG_ACCENT,
                    _ => FG_TEXT,
                };
                self.push_style(Style::new().fg(color).add_modifier(Modifier::BOLD));
            }
            Tag::Paragraph => {
                if !self.lists.is_empty() && !self.pending_list_prefix && !self.current.is_empty() {
                    self.flush_line();
                } else if self.lists.is_empty() && !self.lines.is_empty() && self.current.is_empty()
                {
                    self.push_blank_line_if_needed();
                }
            }
            Tag::BlockQuote(_) => {
                self.push_blank_line_if_needed();
                self.blockquote_depth += 1;
                self.push_style(muted_style().add_modifier(Modifier::ITALIC));
            }
            Tag::CodeBlock(kind) => {
                self.push_blank_line_if_needed();
                let lang_hint = match kind {
                    CodeBlockKind::Fenced(lang) => lang
                        .split_whitespace()
                        .next()
                        .map(sanitize_terminal_text)
                        .filter(|token| !token.is_empty()),
                    CodeBlockKind::Indented => None,
                };
                self.code_block = Some(CodeBlockBuffer {
                    lang_hint,
                    text: String::new(),
                });
            }
            Tag::List(start) => {
                if self.lists.is_empty() {
                    self.push_blank_line_if_needed();
                } else if !self.current.is_empty() {
                    self.flush_line();
                }
                self.lists.push(ListState { next_index: start });
            }
            Tag::Item => {
                if !self.current.is_empty() {
                    self.flush_line();
                }
                self.pending_list_prefix = true;
            }
            Tag::Strong => {
                let next = self.current_style().add_modifier(Modifier::BOLD);
                self.push_style(next);
            }
            Tag::Emphasis => {
                let next = self.current_style().add_modifier(Modifier::ITALIC);
                self.push_style(next);
            }
            Tag::Strikethrough => {
                let next = self.current_style().add_modifier(Modifier::CROSSED_OUT);
                self.push_style(next);
            }
            Tag::Link { dest_url, .. } => {
                let clean_url = sanitize_terminal_text(&dest_url);
                self.link = Some(ActiveLink {
                    url: clean_url,
                    text: String::new(),
                });
                self.push_style(
                    Style::new()
                        .fg(FG_ACCENT)
                        .add_modifier(Modifier::UNDERLINED),
                );
            }
            Tag::Table(_) => {
                self.push_blank_line_if_needed();
                self.table = Some(TableBuffer::new());
            }
            Tag::TableHead => {
                if let Some(table) = self.table.as_mut() {
                    table.in_head = true;
                }
            }
            Tag::TableRow => {
                if let Some(table) = self.table.as_mut() {
                    table.current_row.clear();
                }
            }
            Tag::TableCell => {
                if let Some(table) = self.table.as_mut() {
                    table.current_cell.clear();
                }
            }
            _ => {}
        }
    }

    fn handle_end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Heading(_) => {
                self.pop_style();
                self.flush_line();
            }
            TagEnd::Paragraph => {
                if !self.current.is_empty() {
                    self.flush_line();
                }
            }
            TagEnd::BlockQuote(_) => {
                if !self.current.is_empty() {
                    self.flush_line();
                }
                self.blockquote_depth = self.blockquote_depth.saturating_sub(1);
                self.pop_style();
            }
            TagEnd::CodeBlock => {
                self.flush_code_block();
            }
            TagEnd::List(_) => {
                if !self.current.is_empty() {
                    self.flush_line();
                }
                self.lists.pop();
            }
            TagEnd::Item => {
                if !self.current.is_empty() {
                    self.flush_line();
                }
                self.pending_list_prefix = false;
            }
            TagEnd::Strong | TagEnd::Emphasis | TagEnd::Strikethrough => {
                self.pop_style();
            }
            TagEnd::Link => {
                self.pop_style();
                if let Some(link) = self.link.take()
                    && !link.url.is_empty()
                    && link.url != link.text.trim()
                {
                    self.current
                        .push(Span::styled(format!(" ({})", link.url), muted_style()));
                }
            }
            TagEnd::TableHead => {
                if let Some(table) = self.table.as_mut() {
                    table.finish_row();
                    table.in_head = false;
                }
            }
            TagEnd::TableRow => {
                if let Some(table) = self.table.as_mut() {
                    table.finish_row();
                }
            }
            TagEnd::TableCell => {
                if let Some(table) = self.table.as_mut() {
                    table.finish_cell();
                }
            }
            TagEnd::Table => {
                if let Some(table) = self.table.take() {
                    self.lines.extend(table.render());
                }
            }
            _ => {}
        }
    }

    fn finish(mut self) -> Vec<Line<'static>> {
        if !self.current.is_empty() {
            self.flush_line();
        }
        while self.lines.first().is_some_and(|line| line.width() == 0) {
            self.lines.remove(0);
        }
        while self.lines.last().is_some_and(|line| line.width() == 0) {
            self.lines.pop();
        }
        self.lines
    }
}

fn sanitize_markdown_input(input: &str) -> String {
    input
        .replace("\r\n", "\n")
        .split(['\n', '\r'])
        .map(sanitize_terminal_text)
        .collect::<Vec<_>>()
        .join("\n")
}

/// Renders Markdown into styled Ratatui lines with terminal escape sanitization.
pub fn render_markdown(input: &str, width: u16) -> Vec<Line<'static>> {
    render_markdown_with_lang(input, width, None)
}

/// Renders Markdown into styled Ratatui lines, using `fallback_file_path` for untagged code blocks.
pub fn render_markdown_with_lang(
    input: &str,
    width: u16,
    fallback_file_path: Option<&str>,
) -> Vec<Line<'static>> {
    // Sanitize each line before parsing so escape sequences cannot split across Markdown events.
    let clean_input = sanitize_markdown_input(input);
    let options =
        Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TABLES | Options::ENABLE_TASKLISTS;
    let parser = Parser::new_ext(&clean_input, options);
    let mut renderer = MarkdownRenderer::new(width, fallback_file_path);

    for event in parser {
        match event {
            Event::Start(tag) => renderer.handle_start(tag),
            Event::End(tag) => renderer.handle_end(tag),
            Event::Text(text) => {
                if renderer.code_block.is_some() {
                    renderer.push_code_block_text(&text);
                } else {
                    let style = renderer.current_style();
                    renderer.push_text_span(&text, style);
                }
            }
            Event::Code(code) => {
                renderer.push_text_span(&code, Style::new().fg(FG_ACCENT).bg(BG_PANEL));
            }
            Event::Html(html) | Event::InlineHtml(html) => {
                if renderer.code_block.is_some() {
                    renderer.push_code_block_text(&html);
                } else {
                    let style = renderer.current_style();
                    renderer.push_text_span(&html, style);
                }
            }
            Event::SoftBreak | Event::HardBreak => {
                if let Some(table) = renderer.table.as_mut() {
                    table.current_cell.push(' ');
                } else {
                    renderer.flush_line();
                }
            }
            Event::Rule => {
                renderer.push_blank_line_if_needed();
                let rule_w = usize::from(renderer.width).clamp(8, 60);
                renderer
                    .lines
                    .push(Line::from(Span::styled("─".repeat(rule_w), border_style())));
            }
            Event::TaskListMarker(checked) => {
                renderer.pending_list_prefix = false;
                let indent = "  ".repeat(renderer.lists.len().saturating_sub(1));
                if !indent.is_empty() {
                    renderer.current.push(Span::raw(indent));
                }
                let (marker, color) = if checked {
                    ("[x] ", FG_SUCCESS)
                } else {
                    ("[ ] ", FG_MUTED)
                };
                renderer
                    .current
                    .push(Span::styled(marker, Style::new().fg(color)));
            }
            _ => {}
        }
    }

    renderer.finish()
}

/// Converts Markdown into a sanitized single-line plain-text excerpt.
pub fn markdown_plain_excerpt(input: &str, max_chars: usize) -> String {
    let clean_input = sanitize_markdown_input(input);
    let options =
        Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TABLES | Options::ENABLE_TASKLISTS;
    let mut raw = String::new();
    for event in Parser::new_ext(&clean_input, options) {
        match event {
            Event::Text(text) | Event::Code(text) => {
                raw.push_str(&sanitize_terminal_text(&text));
            }
            Event::SoftBreak | Event::HardBreak => raw.push(' '),
            Event::End(
                TagEnd::Paragraph | TagEnd::Heading(_) | TagEnd::Item | TagEnd::BlockQuote(_),
            ) => raw.push(' '),
            _ => {}
        }
    }
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    single_line_excerpt(&collapsed, max_chars)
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

    #[test]
    fn renders_headings_emphasis_and_inline_code_without_raw_markers() {
        let lines = render_markdown(
            "### Root Cause\nUses **bold**, *italic*, ~~old~~, and `token`.",
            80,
        );
        let text = lines_text(&lines);
        assert!(text.contains("Root Cause"));
        assert!(text.contains("bold"));
        assert!(text.contains("italic"));
        assert!(text.contains("old"));
        assert!(text.contains("token"));
        assert!(!text.contains("###"));
        assert!(!text.contains("**"));
        assert!(!text.contains("~~"));
        assert!(!text.contains('`'));

        assert!(
            lines[0].spans[0]
                .style
                .add_modifier
                .contains(Modifier::BOLD)
        );
        let bold_span = lines
            .iter()
            .flat_map(|l| l.spans.iter())
            .find(|s| s.content.as_ref() == "bold")
            .expect("bold span");
        assert!(bold_span.style.add_modifier.contains(Modifier::BOLD));
        let italic_span = lines
            .iter()
            .flat_map(|l| l.spans.iter())
            .find(|s| s.content.as_ref() == "italic")
            .expect("italic span");
        assert!(italic_span.style.add_modifier.contains(Modifier::ITALIC));
        let strike_span = lines
            .iter()
            .flat_map(|l| l.spans.iter())
            .find(|s| s.content.as_ref() == "old")
            .expect("strike span");
        assert!(
            strike_span
                .style
                .add_modifier
                .contains(Modifier::CROSSED_OUT)
        );
        let code_span = lines
            .iter()
            .flat_map(|l| l.spans.iter())
            .find(|s| s.content.as_ref() == "token")
            .expect("code span");
        assert_eq!(code_span.style.bg, Some(BG_PANEL));
    }

    #[test]
    fn renders_code_blocks_lists_quotes_links_rules_and_tables() {
        let md = "\
```rust
let x = 1;
```

- one
  - nested
1. first
- [x] done
- [ ] todo

> quoted

[docs](https://example.com) and [https://same.example](https://same.example)

---

| Col | Val |
| --- | --- |
| a | 1 |";
        let text = lines_text(&render_markdown(md, 40));
        assert!(!text.contains("```"));
        assert!(text.contains("╭─ rust"));
        assert!(text.contains("│ let x = 1;"));
        assert!(text.contains("╰"));
        assert!(text.contains("• one"));
        assert!(text.contains("  • nested"));
        assert!(text.contains("1. first"));
        assert!(text.contains("[x] done"));
        assert!(text.contains("[ ] todo"));
        assert!(text.contains("│ quoted"));
        assert!(text.contains("docs (https://example.com)"));
        assert!(text.contains("https://same.example"));
        assert!(!text.contains("(https://same.example)"));
        assert!(text.contains("────────"));
        assert!(text.contains("Col │ Val"));
        assert!(text.contains("a   │ 1"));
    }

    #[test]
    fn render_markdown_with_lang_highlights_fenced_and_fallback_blocks() {
        use ratatui::style::Color;

        let tagged = render_markdown_with_lang("```go\nfunc f() int { return 1 }\n```", 50, None);
        let tagged_text = lines_text(&tagged);
        assert!(tagged_text.contains("╭─ go"), "{tagged_text}");
        assert!(tagged_text.contains("╰"), "{tagged_text}");
        assert!(tagged.iter().flat_map(|l| l.spans.iter()).any(|s| matches!(
            s.style.fg,
            Some(Color::Rgb(_, _, _))
        ) && s.style.bg
            == Some(BG_PANEL)));

        let untagged = render_markdown_with_lang(
            "```\nfunc g() int { return 2 }\n```",
            50,
            Some("handler/parse.go"),
        );
        let untagged_text = lines_text(&untagged);
        assert!(untagged_text.contains("╭─ go"), "{untagged_text}");
        let colors: std::collections::BTreeSet<(u8, u8, u8)> = untagged
            .iter()
            .flat_map(|l| l.spans.iter())
            .filter_map(|s| match (s.style.fg, s.style.bg) {
                (Some(Color::Rgb(r, g, b)), Some(BG_PANEL)) if !s.content.trim().is_empty() => {
                    Some((r, g, b))
                }
                _ => None,
            })
            .collect();
        assert!(
            colors.len() >= 2,
            "expected highlighted fallback Go colors: {colors:?}"
        );
    }

    #[test]
    fn preserves_soft_breaks_and_strips_escape_sequences() {
        let lines = render_markdown(
            "L1\nL2\n# Hi\x1b]7501;state=error\x1b\\\n`c\x1b[31md`\n[u](https://x\x07.com)",
            80,
        );
        let text = lines_text(&lines);
        assert!(text.contains("L1\nL2"));
        assert!(!text.contains('\x1b'));
        assert!(!text.contains('\x07'));
        assert!(text.contains("Hi"));
        assert!(text.contains("cd"));
        assert!(text.contains("https://x.com"));
    }

    #[test]
    fn markdown_plain_excerpt_strips_markers() {
        let out = markdown_plain_excerpt("**One** critical `token` issue\nconfirmed.", 40);
        assert_eq!(out, "One critical token issue confirmed.");
    }
}
