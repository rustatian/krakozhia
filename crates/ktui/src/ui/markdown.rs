use std::borrow::Cow;

use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_segmentation::UnicodeSegmentation;

use super::highlight::{CodeCardSpec, infer_lang_label, render_code_card_sanitized};
use super::theme::{
    BG_PANEL, FG_ACCENT, FG_MUTED, FG_PURPLE, FG_SUCCESS, FG_TEXT, border_style, muted_style,
    sanitize_lines, sanitize_terminal_text, single_line_excerpt,
};

struct ActiveLink {
    url: String,
    text: String,
}

struct ListState {
    next_index: Option<u64>,
}

const MIN_TABLE_COL_WIDTH: usize = 4;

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

    fn render(self, max_width: usize) -> Vec<Line<'static>> {
        let col_count = self
            .headers
            .len()
            .max(self.rows.iter().map(Vec::len).max().unwrap_or(0));
        if col_count == 0 {
            return Vec::new();
        }
        let chrome = col_count.saturating_sub(1) * 3;
        if max_width < chrome + col_count * MIN_TABLE_COL_WIDTH {
            return self.render_stacked(col_count, max_width.max(1));
        }

        let avail = max_width - chrome;
        let mut natural = vec![1usize; col_count];
        for (idx, cell) in self.headers.iter().enumerate() {
            natural[idx] = natural[idx].max(display_width(cell));
        }
        for row in &self.rows {
            for (idx, cell) in row.iter().enumerate() {
                natural[idx] = natural[idx].max(display_width(cell));
            }
        }
        let widths = fit_table_column_widths(&natural, avail);

        let wrapped_headers: Vec<Vec<String>> = (0..col_count)
            .map(|idx| {
                let text = self.headers.get(idx).map_or("", String::as_str);
                wrap_cell_text(text, widths[idx])
            })
            .collect();
        let wrapped_rows: Vec<Vec<Vec<String>>> = self
            .rows
            .iter()
            .map(|row| {
                (0..col_count)
                    .map(|idx| {
                        let text = row.get(idx).map_or("", String::as_str);
                        wrap_cell_text(text, widths[idx])
                    })
                    .collect()
            })
            .collect();
        let any_multiline = wrapped_rows
            .iter()
            .any(|row| row.iter().map(Vec::len).max().unwrap_or(1) > 1);

        let sep = widths
            .iter()
            .map(|w| "─".repeat(*w))
            .collect::<Vec<_>>()
            .join("─┼─");
        let mut out = Vec::new();
        if !self.headers.is_empty() {
            let header_style = Style::new().fg(FG_TEXT).add_modifier(Modifier::BOLD);
            push_wrapped_table_row(&mut out, &wrapped_headers, &widths, header_style);
            out.push(Line::from(Span::styled(sep.clone(), border_style())));
        }

        let cell_style = Style::new().fg(FG_TEXT);
        for (idx, row_cols) in wrapped_rows.iter().enumerate() {
            if any_multiline && idx > 0 {
                out.push(Line::from(Span::styled(sep.clone(), border_style())));
            }
            push_wrapped_table_row(&mut out, row_cols, &widths, cell_style);
        }
        out
    }

    fn render_stacked(self, col_count: usize, max_width: usize) -> Vec<Line<'static>> {
        let mut out = Vec::new();
        let header_style = Style::new().fg(FG_TEXT).add_modifier(Modifier::BOLD);
        let cell_style = Style::new().fg(FG_TEXT);
        let divider_w = max_width.min(40);
        if self.rows.is_empty() {
            for col_idx in 0..col_count {
                let header = self.headers.get(col_idx).map_or("", String::as_str);
                for line in wrap_cell_text(header, max_width) {
                    out.push(Line::from(Span::styled(line, header_style)));
                }
            }
            return out;
        }
        for (row_idx, row) in self.rows.iter().enumerate() {
            if row_idx > 0 {
                out.push(Line::from(Span::styled(
                    "─".repeat(divider_w),
                    border_style(),
                )));
            }
            for col_idx in 0..col_count {
                let header = self.headers.get(col_idx).map_or("", String::as_str);
                let val = row.get(col_idx).map_or("", String::as_str);
                let prefix = if header.is_empty() {
                    String::new()
                } else {
                    format!("{header}:")
                };
                let entry = if prefix.is_empty() {
                    val.to_string()
                } else {
                    format!("{prefix} {val}")
                };
                for (line_idx, line) in wrap_cell_text(&entry, max_width).into_iter().enumerate() {
                    if line_idx == 0
                        && !prefix.is_empty()
                        && let Some(rest) = line.strip_prefix(&prefix)
                    {
                        out.push(Line::from(vec![
                            Span::styled(prefix.clone(), header_style),
                            Span::styled(rest.to_string(), cell_style),
                        ]));
                    } else {
                        out.push(Line::from(Span::styled(line, cell_style)));
                    }
                }
            }
        }
        out
    }
}

fn display_width(text: &str) -> usize {
    Span::raw(text).width()
}

fn pad_to_display_width(text: &str, target_width: usize) -> String {
    let mut out = text.to_string();
    let pad = target_width.saturating_sub(display_width(text));
    for _ in 0..pad {
        out.push(' ');
    }
    out
}

fn fit_table_column_widths(natural: &[usize], avail: usize) -> Vec<usize> {
    if natural.iter().sum::<usize>() <= avail {
        return natural.to_vec();
    }
    let col_count = natural.len();
    let mut widths = vec![0usize; col_count];
    let mut locked = vec![false; col_count];
    let mut remaining = avail;

    loop {
        let unlocked_count = locked.iter().filter(|&&is_locked| !is_locked).count();
        if unlocked_count == 0 {
            break;
        }
        let fair = remaining / unlocked_count;
        let mut locked_any = false;
        for idx in 0..col_count {
            if !locked[idx] && natural[idx] <= fair {
                widths[idx] = natural[idx];
                locked[idx] = true;
                remaining = remaining.saturating_sub(natural[idx]);
                locked_any = true;
            }
        }
        if !locked_any {
            break;
        }
    }

    let unlocked: Vec<usize> = (0..col_count).filter(|&i| !locked[i]).collect();
    if unlocked.is_empty() {
        return widths;
    }
    // Callers enforce `avail >= col_count * MIN_TABLE_COL_WIDTH` before calling this function.
    let floor = MIN_TABLE_COL_WIDTH;
    let total_natural: usize = unlocked.iter().map(|&i| natural[i]).sum::<usize>().max(1);
    for &idx in &unlocked {
        let share = ((remaining as u128 * natural[idx] as u128) / total_natural as u128) as usize;
        widths[idx] = share.max(floor).min(natural[idx]);
    }
    while unlocked.iter().map(|&i| widths[i]).sum::<usize>() > remaining {
        let Some(&widest) = unlocked
            .iter()
            .filter(|&&i| widths[i] > floor)
            .max_by_key(|&&i| widths[i])
        else {
            break;
        };
        widths[widest] -= 1;
    }
    let mut leftover = remaining.saturating_sub(unlocked.iter().map(|&i| widths[i]).sum::<usize>());
    while leftover > 0 {
        let Some(&target) = unlocked
            .iter()
            .filter(|&&i| widths[i] < natural[i])
            .max_by_key(|&&i| natural[i] - widths[i])
        else {
            break;
        };
        widths[target] += 1;
        leftover -= 1;
    }
    widths
}

fn split_long_token(token: &str, max_width: usize) -> Vec<String> {
    let max_w = max_width.max(1);
    let mut pieces = Vec::new();
    let mut current = String::new();
    let mut used = 0usize;
    let mut last_sep_byte = None;
    let half_w = max_w / 2;

    for grapheme in UnicodeSegmentation::graphemes(token, true) {
        let gw = display_width(grapheme);
        if used > 0 && used + gw > max_w {
            if let Some(sep_end) = last_sep_byte.filter(|&end| end < current.len()) {
                let tail = current.split_off(sep_end);
                pieces.push(std::mem::take(&mut current));
                current = tail;
                used = display_width(&current);
            } else {
                pieces.push(std::mem::take(&mut current));
                used = 0;
            }
            last_sep_byte = None;
            if used > 0 && used + gw > max_w {
                pieces.push(std::mem::take(&mut current));
                used = 0;
            }
        }
        current.push_str(grapheme);
        used += gw;
        if used >= half_w && matches!(grapheme, "/" | "," | "." | "_" | "-") {
            last_sep_byte = Some(current.len());
        }
    }
    if !current.is_empty() {
        pieces.push(current);
    }
    pieces
}

fn wrap_cell_text(text: &str, max_width: usize) -> Vec<String> {
    let max_w = max_width.max(1);
    if display_width(text) <= max_w {
        return vec![text.to_string()];
    }
    let mut lines = Vec::new();
    let mut current = String::new();
    let mut current_w = 0usize;
    let mut pending_ws_start = 0usize;
    let mut pending_ws_end = 0usize;
    let mut pending_ws_w = 0usize;
    let mut iter = UnicodeSegmentation::grapheme_indices(text, true).peekable();

    while let Some((run_start, first)) = iter.next() {
        let is_ws = first.chars().all(char::is_whitespace);
        let mut run_end = run_start + first.len();
        while let Some(&(next_idx, next_g)) = iter.peek() {
            if next_g.chars().all(char::is_whitespace) != is_ws {
                break;
            }
            run_end = next_idx + next_g.len();
            let _ = iter.next();
        }
        let token_str = &text[run_start..run_end];
        let token_w = display_width(token_str);
        if is_ws {
            if current.is_empty() && lines.is_empty() {
                current.push_str(token_str);
                current_w += token_w;
            } else {
                pending_ws_start = run_start;
                pending_ws_end = run_end;
                pending_ws_w = token_w;
            }
            continue;
        }
        if !current.is_empty() && current_w + pending_ws_w + token_w <= max_w {
            current.push_str(&text[pending_ws_start..pending_ws_end]);
            current.push_str(token_str);
            current_w += pending_ws_w + token_w;
            pending_ws_start = 0;
            pending_ws_end = 0;
            pending_ws_w = 0;
            continue;
        }
        if !current.is_empty() {
            lines.push(std::mem::take(&mut current));
            current_w = 0;
        }
        pending_ws_start = 0;
        pending_ws_end = 0;
        pending_ws_w = 0;
        if token_w <= max_w {
            current.push_str(token_str);
            current_w = token_w;
        } else {
            let mut parts = split_long_token(token_str, max_w);
            if let Some(last) = parts.pop() {
                lines.extend(parts);
                current_w = display_width(&last);
                current = last;
            }
        }
    }
    if !current.is_empty() || lines.is_empty() {
        lines.push(current);
    }
    lines
}

fn push_wrapped_table_row(
    out: &mut Vec<Line<'static>>,
    row_cols: &[Vec<String>],
    widths: &[usize],
    style: Style,
) {
    let row_height = row_cols.iter().map(Vec::len).max().unwrap_or(1);
    for line_idx in 0..row_height {
        let mut spans = Vec::with_capacity(widths.len() * 2);
        for (col_idx, &width) in widths.iter().enumerate() {
            if col_idx > 0 {
                spans.push(Span::styled(" │ ", border_style()));
            }
            let text = row_cols
                .get(col_idx)
                .and_then(|col| col.get(line_idx))
                .map_or("", String::as_str);
            spans.push(Span::styled(pad_to_display_width(text, width), style));
        }
        out.push(Line::from(spans));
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
        let prefix_w =
            u16::try_from((self.blockquote_depth + self.lists.len()) * 2).unwrap_or(u16::MAX);
        let card_width = self.width.saturating_sub(prefix_w);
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
        let card_lines = render_code_card_sanitized(&CodeCardSpec {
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
                    let prefix_w = (self.blockquote_depth + self.lists.len()) * 2;
                    let max_w = usize::from(self.width).saturating_sub(prefix_w);
                    self.lines.extend(table.render(max_w));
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
    let clean_input = sanitize_lines(input);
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
    let clean_input = sanitize_lines(input);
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

        let body_colors = |lines: &[Line<'_>]| -> std::collections::BTreeSet<(u8, u8, u8)> {
            lines
                .iter()
                .skip(1)
                .take(lines.len().saturating_sub(2))
                .flat_map(|l| l.spans.iter())
                .filter_map(|s| match (s.style.fg, s.style.bg) {
                    (Some(Color::Rgb(r, g, b)), Some(BG_PANEL))
                        if !s.content.trim().is_empty() && s.content.trim() != "│" =>
                    {
                        Some((r, g, b))
                    }
                    _ => None,
                })
                .collect()
        };

        let tagged = render_markdown_with_lang("```go\nfunc f() int { return 1 }\n```", 50, None);
        let tagged_text = lines_text(&tagged);
        assert!(tagged_text.contains("╭─ go"), "{tagged_text}");
        assert!(tagged_text.contains("╰"), "{tagged_text}");
        let tagged_colors = body_colors(&tagged);
        assert!(
            tagged_colors.len() >= 2,
            "expected highlighted tagged Go code-body colors: {tagged_colors:?}"
        );

        let untagged = render_markdown_with_lang(
            "```\nfunc g() int { return 2 }\n```",
            50,
            Some("handler/parse.go"),
        );
        let untagged_text = lines_text(&untagged);
        assert!(untagged_text.contains("╭─ go"), "{untagged_text}");
        let colors = body_colors(&untagged);
        assert!(
            colors.len() >= 2,
            "expected highlighted fallback Go code-body colors: {colors:?}"
        );
    }

    #[test]
    fn wide_markdown_table_wraps_columns_within_pane_width() {
        let md = "\
| Area | Files | Behavior |
| :--- | :--- | :--- |
| Inbox sort and controls | `crates/ktui/src/state/inbox.rs`, `crates/ktui/src/api/client.rs`, `crates/ktui/src/runtime/keys.rs` | Groups Open, ChangesRequested, and Draft reviews above Approved and Archived before limit truncation. |
| Detail cleanup | `crates/ktui/src/state/detail.rs`, `crates/ktui/src/runtime/rpc.rs` | Always fetches the latest revision and keeps only three tabs. |";

        for width in [80u16, 120u16] {
            let lines = render_markdown(md, width);
            for (idx, line) in lines.iter().enumerate() {
                assert!(
                    line.width() <= usize::from(width),
                    "width={width} row={idx} overflowed ({} > {width}): {:?}",
                    line.width(),
                    line
                );
            }
            let text = lines_text(&lines);
            assert!(
                text.lines().any(|row| row.contains("─┼─")),
                "missing header separator at width={width}:\n{text}"
            );
            for row in text.lines() {
                if !row.contains('─') {
                    assert_eq!(
                        row.matches(" │ ").count(),
                        2,
                        "expected two column separators at width={width} in row: '{row}'"
                    );
                }
            }
            let joined_col = |col_idx: usize| -> String {
                text.lines()
                    .filter(|row| !row.contains('─'))
                    .filter_map(|row| row.split(" │ ").nth(col_idx))
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join(" ")
            };
            let area_col = joined_col(0);
            let files_col = joined_col(1).replace(' ', "");
            let behavior_col = joined_col(2);
            assert!(area_col.contains("Inbox sort and controls"), "{area_col}");
            assert!(
                files_col.contains("crates/ktui/src/state/inbox.rs"),
                "{files_col}"
            );
            assert!(behavior_col.contains("truncation."), "{behavior_col}");
            assert!(behavior_col.contains("three tabs."), "{behavior_col}");
            let sep_count = text.lines().filter(|row| row.contains("─┼─")).count();
            assert!(
                sep_count >= 2,
                "expected row separator for multi-line table at width={width}:\n{text}"
            );
        }
    }

    #[test]
    fn narrow_markdown_table_falls_back_to_stacked_rows() {
        let md = "\
| Area | Files | Behavior |
| :--- | :--- | :--- |
| Docs | README.md | Updates workflow notes. |";
        let lines = render_markdown(md, 14);
        for (idx, line) in lines.iter().enumerate() {
            assert!(
                line.width() <= 14,
                "row={idx} overflowed ({} > 14): {line:?}",
                line.width()
            );
        }
        let text = lines_text(&lines);
        assert!(text.contains("Area:"), "{text}");
        assert!(text.contains("Files:"), "{text}");
        assert!(text.contains("Behavior:"), "{text}");
        assert!(text.contains("README.md"), "{text}");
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

    #[test]
    fn narrow_code_block_falls_back_without_card_frame() {
        let lines = render_markdown("```rust\nlet x = 1;\n```", 10);
        let text = lines_text(&lines);
        assert!(!text.contains('╭'), "unexpected card frame:\n{text}");
        assert!(text.contains("let x = 1;"), "{text}");
    }

    #[test]
    fn table_wrapping_preserves_internal_spaces_and_combining_marks() {
        let md = "\
| A | B |
| --- | --- |
| `a  b` | `a b` |";
        let text = lines_text(&render_markdown(md, 40));
        assert!(text.contains("a  b"), "double space collapsed:\n{text}");
        assert_eq!(wrap_cell_text("a  b cdef", 6), vec!["a  b", "cdef"]);

        let pieces = split_long_token("cafe\u{0301}s", 4);
        assert_eq!(pieces, vec!["cafe\u{0301}", "s"]);

        let boundary_pieces = split_long_token("abcde\u{0301}f", 5);
        assert_eq!(boundary_pieces, vec!["abcde\u{0301}", "f"]);

        let long_token = "x".repeat(2500);
        let wrapped = split_long_token(&long_token, 50);
        assert_eq!(wrapped.len(), 50);
        assert!(wrapped.iter().all(|p| display_width(p) == 50));
    }

    #[test]
    fn wrapped_table_preserves_separator_alignment_for_zero_width_cell() {
        let md = "\
| A | B |
| --- | --- |
| \u{200b} | ok |";
        let lines = super::super::theme::wrap_styled_lines(render_markdown(md, 30), 30);
        let sep_col = |needle: &str| {
            let row = lines
                .iter()
                .map(ToString::to_string)
                .find(|s| s.contains(needle) && s.contains('│'))
                .unwrap_or_else(|| panic!("row containing {needle:?} missing"));
            let idx = row.find('│').expect("separator");
            Span::raw(&row[..idx]).width()
        };
        assert_eq!(sep_col("A"), sep_col("ok"));
    }
}
