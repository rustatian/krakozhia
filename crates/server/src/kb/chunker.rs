//! Heading-aware Markdown chunker for knowledge base indexing.

/// Target maximum character count for a standard prose chunk.
pub const KB_CHUNK_TARGET_CHARS: usize = 1500;
/// Target trailing character overlap carried between adjacent prose chunks in one section.
pub const KB_CHUNK_OVERLAP_CHARS: usize = 200;
/// Maximum character count allowed for an intact fenced code block.
pub const KB_MAX_CODE_BLOCK_CHARS: usize = 8000;

const MIN_OVERLAP_LINE_DIVISOR: usize = 4;

/// One indexed slice of a Markdown document body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkdownChunk {
    /// Zero-based sequential chunk index within the document.
    pub chunk_index: i32,
    /// Nearest ATX H1 to H4 heading text for this chunk.
    pub heading: String,
    /// Markdown content stored and indexed for this chunk.
    pub content: String,
}

struct FenceSpec {
    marker: char,
    len: usize,
    opening_line: String,
}

enum Block {
    Paragraph(String),
    CodeFence {
        opening_line: String,
        closing_line: String,
        body_lines: Vec<String>,
    },
}

struct Section {
    heading: String,
    blocks: Vec<Block>,
}

enum Atom {
    Prose(String),
    Code(String),
}

struct PendingChunk {
    content: String,
    last_was_code: bool,
}

/// Splits Markdown text into heading-scoped chunks suitable for lexical and vector indexing.
pub fn chunk_markdown(body_md: &str) -> Vec<MarkdownChunk> {
    if body_md.trim().is_empty() {
        return Vec::new();
    }

    let sections = parse_sections(body_md);
    let mut chunks = Vec::new();

    for section in sections {
        let atoms = expand_section_blocks(section.blocks);
        pack_section_atoms(&section.heading, atoms, &mut chunks);
    }

    chunks
}

fn parse_sections(body_md: &str) -> Vec<Section> {
    let mut sections: Vec<Section> = Vec::new();
    let mut current_heading = String::new();
    let mut current_blocks: Vec<Block> = Vec::new();
    let mut para_lines: Vec<String> = Vec::new();
    let mut active_fence: Option<FenceSpec> = None;
    let mut code_lines: Vec<String> = Vec::new();

    for raw_line in body_md.lines() {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);

        if let Some(fence) = active_fence.take() {
            if is_closing_fence(line, &fence) {
                current_blocks.push(Block::CodeFence {
                    opening_line: fence.opening_line,
                    closing_line: line.to_string(),
                    body_lines: std::mem::take(&mut code_lines),
                });
            } else {
                code_lines.push(line.to_string());
                active_fence = Some(fence);
            }
            continue;
        }

        if let Some(fence) = parse_opening_fence(line) {
            flush_paragraph(&mut para_lines, &mut current_blocks);
            active_fence = Some(fence);
            continue;
        }

        if let Some(heading) = parse_atx_heading(line) {
            flush_paragraph(&mut para_lines, &mut current_blocks);
            if !current_blocks.is_empty() {
                sections.push(Section {
                    heading: std::mem::take(&mut current_heading),
                    blocks: std::mem::take(&mut current_blocks),
                });
            }
            current_heading = heading;
            para_lines.push(line.to_string());
            continue;
        }

        if line.trim().is_empty() {
            flush_paragraph(&mut para_lines, &mut current_blocks);
        } else {
            para_lines.push(line.to_string());
        }
    }

    if let Some(fence) = active_fence.take() {
        let closing_line = std::iter::repeat_n(fence.marker, fence.len).collect();
        current_blocks.push(Block::CodeFence {
            opening_line: fence.opening_line,
            closing_line,
            body_lines: code_lines,
        });
    } else {
        flush_paragraph(&mut para_lines, &mut current_blocks);
    }

    if !current_blocks.is_empty() {
        sections.push(Section {
            heading: current_heading,
            blocks: current_blocks,
        });
    }

    sections
}

fn flush_paragraph(para_lines: &mut Vec<String>, blocks: &mut Vec<Block>) {
    if para_lines.is_empty() {
        return;
    }
    let joined = para_lines.join("\n");
    para_lines.clear();
    let trimmed = joined.trim();
    if !trimmed.is_empty() {
        blocks.push(Block::Paragraph(trimmed.to_string()));
    }
}

fn strip_up_to_three_spaces(line: &str) -> Option<&str> {
    let spaces = line.bytes().take_while(|b| *b == b' ').count();
    if spaces > 3 {
        return None;
    }
    Some(&line[spaces..])
}

fn parse_opening_fence(line: &str) -> Option<FenceSpec> {
    let rest = strip_up_to_three_spaces(line)?;
    let first = rest.as_bytes().first().copied()?;
    if first != b'`' && first != b'~' {
        return None;
    }
    let len = rest.bytes().take_while(|b| *b == first).count();
    if len < 3 {
        return None;
    }
    let info = &rest[len..];
    if first == b'`' && info.contains('`') {
        return None;
    }
    Some(FenceSpec {
        marker: first as char,
        len,
        opening_line: line.to_string(),
    })
}

fn is_closing_fence(line: &str, fence: &FenceSpec) -> bool {
    let Some(rest) = strip_up_to_three_spaces(line) else {
        return false;
    };
    let marker_byte = fence.marker as u8;
    let len = rest.bytes().take_while(|b| *b == marker_byte).count();
    if len < fence.len {
        return false;
    }
    rest[len..].bytes().all(|b| b == b' ' || b == b'\t')
}

fn parse_atx_heading(line: &str) -> Option<String> {
    let rest = strip_up_to_three_spaces(line)?;
    let level = rest.bytes().take_while(|b| *b == b'#').count();
    if !(1..=4).contains(&level) {
        return None;
    }
    let after_hashes = &rest[level..];
    if let Some(first) = after_hashes.as_bytes().first()
        && *first != b' '
        && *first != b'\t'
    {
        return None;
    }
    let trimmed = after_hashes.trim();
    if !trimmed.ends_with('#') {
        return Some(trimmed.to_string());
    }
    let without_closing = trimmed.trim_end_matches('#');
    if without_closing.is_empty() || without_closing.ends_with([' ', '\t']) {
        Some(without_closing.trim_end().to_string())
    } else {
        Some(trimmed.to_string())
    }
}

fn expand_section_blocks(blocks: Vec<Block>) -> Vec<Atom> {
    let mut atoms = Vec::new();
    for block in blocks {
        match block {
            Block::Paragraph(text) => {
                if text.chars().count() <= KB_CHUNK_TARGET_CHARS {
                    atoms.push(Atom::Prose(text));
                } else {
                    // Leave room so overlap from the preceding chunk fits near the target size.
                    let max_piece = KB_CHUNK_TARGET_CHARS
                        .saturating_sub(KB_CHUNK_OVERLAP_CHARS + 2)
                        .max(1);
                    for piece in split_prose(&text, max_piece) {
                        atoms.push(Atom::Prose(piece));
                    }
                }
            }
            Block::CodeFence {
                opening_line,
                closing_line,
                body_lines,
            } => {
                let full = format_code_block(&opening_line, &body_lines, &closing_line);
                if full.chars().count() <= KB_MAX_CODE_BLOCK_CHARS {
                    atoms.push(Atom::Code(full));
                } else {
                    for part in split_code_block(&opening_line, &body_lines, &closing_line) {
                        atoms.push(Atom::Code(part));
                    }
                }
            }
        }
    }
    atoms
}

fn format_code_block(opening_line: &str, body_lines: &[String], closing_line: &str) -> String {
    if body_lines.is_empty() {
        format!("{opening_line}\n{closing_line}")
    } else {
        format!("{opening_line}\n{}\n{closing_line}", body_lines.join("\n"))
    }
}

fn split_code_block(opening_line: &str, body_lines: &[String], closing_line: &str) -> Vec<String> {
    let wrapper_chars = opening_line
        .chars()
        .count()
        .saturating_add(closing_line.chars().count())
        .saturating_add(2);
    let body_budget = KB_MAX_CODE_BLOCK_CHARS.saturating_sub(wrapper_chars).max(1);

    let mut parts = Vec::new();
    let mut current_lines: Vec<String> = Vec::new();
    let mut current_chars = 0usize;

    for line in body_lines {
        for piece in split_long_line(line, body_budget, false) {
            let piece_chars = piece.chars().count();
            let separator = usize::from(!current_lines.is_empty());
            if !current_lines.is_empty()
                && current_chars.saturating_add(separator + piece_chars) > body_budget
            {
                parts.push(format_code_block(
                    opening_line,
                    &current_lines,
                    closing_line,
                ));
                current_lines.clear();
                current_chars = 0;
            }
            let sep = usize::from(!current_lines.is_empty());
            current_chars = current_chars.saturating_add(sep + piece_chars);
            current_lines.push(piece);
        }
    }

    if !current_lines.is_empty() {
        parts.push(format_code_block(
            opening_line,
            &current_lines,
            closing_line,
        ));
    }

    parts
}

fn split_prose(text: &str, max_chars: usize) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut current_chars = 0usize;

    for line in text.lines() {
        for piece in split_long_line(line, max_chars, true) {
            let piece_chars = piece.chars().count();
            let separator = usize::from(!current.is_empty());
            if !current.is_empty()
                && current_chars.saturating_add(separator + piece_chars) > max_chars
            {
                let trimmed = current.trim();
                if !trimmed.is_empty() {
                    parts.push(trimmed.to_string());
                }
                current.clear();
                current_chars = 0;
            }
            if !current.is_empty() {
                current.push('\n');
                current_chars = current_chars.saturating_add(1);
            }
            current.push_str(&piece);
            current_chars = current_chars.saturating_add(piece_chars);
        }
    }

    let trimmed = current.trim();
    if !trimmed.is_empty() {
        parts.push(trimmed.to_string());
    }

    parts
}

fn split_long_line(line: &str, max_chars: usize, prefer_word_break: bool) -> Vec<String> {
    let limit = max_chars.max(1);
    let mut parts = Vec::new();
    let mut remaining = line;

    loop {
        let Some((hard_end, _)) = remaining.char_indices().nth(limit) else {
            if !remaining.is_empty() || parts.is_empty() {
                parts.push(remaining.to_string());
            }
            break;
        };
        let window = &remaining[..hard_end];
        let split_at = if prefer_word_break {
            window
                .rfind(char::is_whitespace)
                .filter(|pos| *pos > 0)
                .unwrap_or(hard_end)
        } else {
            hard_end
        };
        parts.push(remaining[..split_at].to_string());
        remaining = &remaining[split_at..];
        if prefer_word_break {
            remaining = remaining.trim_start();
        }
    }

    parts
}

fn pack_section_atoms(heading: &str, atoms: Vec<Atom>, out: &mut Vec<MarkdownChunk>) {
    let mut pending: Option<PendingChunk> = None;

    for atom in atoms {
        let (is_code, text) = match atom {
            Atom::Prose(t) => (false, t),
            Atom::Code(t) => (true, t),
        };
        let atom_chars = text.chars().count();

        match pending.take() {
            Some(mut current) => {
                let current_chars = current.content.chars().count();
                if current_chars.saturating_add(2 + atom_chars) <= KB_CHUNK_TARGET_CHARS {
                    current.content.push_str("\n\n");
                    current.content.push_str(&text);
                    current.last_was_code = is_code;
                    pending = Some(current);
                    continue;
                }

                // Do not carry partial prose into a large code block or a broken code tail into prose.
                let overlap = if !current.last_was_code && !is_code {
                    let tail = trailing_overlap(&current.content, KB_CHUNK_OVERLAP_CHARS);
                    (!tail.is_empty() && tail.len() < current.content.len())
                        .then(|| tail.to_string())
                } else {
                    None
                };
                push_chunk(out, heading, current.content);

                if is_code && atom_chars > KB_CHUNK_TARGET_CHARS {
                    push_chunk(out, heading, text);
                } else if let Some(prefix) = overlap {
                    pending = Some(PendingChunk {
                        content: format!("{prefix}\n\n{text}"),
                        last_was_code: is_code,
                    });
                } else {
                    pending = Some(PendingChunk {
                        content: text,
                        last_was_code: is_code,
                    });
                }
            }
            None if is_code && atom_chars > KB_CHUNK_TARGET_CHARS => {
                push_chunk(out, heading, text);
            }
            None => {
                pending = Some(PendingChunk {
                    content: text,
                    last_was_code: is_code,
                });
            }
        }
    }

    if let Some(flushed) = pending {
        push_chunk(out, heading, flushed.content);
    }
}

fn push_chunk(out: &mut Vec<MarkdownChunk>, heading: &str, content: String) {
    let trimmed = content.trim();
    if trimmed.is_empty() {
        return;
    }
    let chunk_index = i32::try_from(out.len()).unwrap_or(i32::MAX);
    out.push(MarkdownChunk {
        chunk_index,
        heading: heading.to_string(),
        content: trimmed.to_string(),
    });
}

fn trailing_overlap(text: &str, max_chars: usize) -> &str {
    if max_chars == 0 || text.is_empty() {
        return "";
    }
    let mut start = None;
    for (seen, (byte_idx, _)) in text.char_indices().rev().enumerate() {
        if seen + 1 == max_chars {
            start = Some(byte_idx);
            break;
        }
    }
    let Some(byte_start) = start else {
        return text;
    };

    let candidate = &text[byte_start..];
    let min_line_chars = (max_chars / MIN_OVERLAP_LINE_DIVISOR).max(1);
    if let Some(nl_pos) = candidate.find('\n') {
        let after_nl = candidate[nl_pos + 1..].trim_start();
        if after_nl.chars().count() >= min_line_chars {
            return after_nl;
        }
    }

    let aligned_at_start = byte_start == 0
        || text[..byte_start]
            .chars()
            .next_back()
            .is_some_and(char::is_whitespace);
    if aligned_at_start {
        return candidate.trim_start();
    }

    if let Some(ws_pos) = candidate.find(char::is_whitespace) {
        let after_ws = candidate[ws_pos..].trim_start();
        if !after_ws.is_empty() {
            return after_ws;
        }
    }

    candidate
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunk_markdown_returns_empty_for_empty_and_whitespace() {
        assert!(chunk_markdown("").is_empty());
        assert!(chunk_markdown("   \n\t\r\n  ").is_empty());
    }

    #[test]
    fn chunk_markdown_keeps_short_document_as_single_chunk() {
        let body = "Short engineering note.\n\nSecond paragraph.";
        let chunks = chunk_markdown(body);
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0].chunk_index, 0);
        assert_eq!(chunks[0].heading, "");
        assert_eq!(chunks[0].content, body);
    }

    #[test]
    fn chunk_markdown_tracks_atx_h1_to_h4_and_trims_closing_hashes() {
        let body = "\
# Main Title ##

Intro text.

## Details #

Detail text.

### Subtopic

Sub text.

#### Leaf C# ###

Leaf text.

##### Ignored H5

Still under leaf.
";
        let chunks = chunk_markdown(body);
        let headings: Vec<&str> = chunks.iter().map(|c| c.heading.as_str()).collect();
        let indexes: Vec<i32> = chunks.iter().map(|c| c.chunk_index).collect();
        assert_eq!(
            headings,
            vec!["Main Title", "Details", "Subtopic", "Leaf C#"]
        );
        assert_eq!(indexes, vec![0, 1, 2, 3]);
        assert!(chunks[3].content.contains("##### Ignored H5"));
        assert!(chunks[3].content.contains("Still under leaf."));
    }

    #[test]
    fn chunk_markdown_ignores_headings_inside_backtick_and_tilde_fences() {
        let body = "\
# Real Heading

```bash
# not a heading
## also not a heading
~~~
# still inside backtick fence
```

   ~~~~markdown
# not a heading in tilde fence
~~~
# still inside 4-tilde fence
~~~~

After fences.
";
        let chunks = chunk_markdown(body);
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0].heading, "Real Heading");
        assert!(chunks[0].content.contains("# not a heading"));
        assert!(chunks[0].content.contains("# not a heading in tilde fence"));
        assert!(chunks[0].content.contains("After fences."));
    }

    #[test]
    fn chunk_markdown_keeps_fenced_code_block_intact_up_to_limit() {
        let code_line = "let value = compute_next_entry();\n";
        let mut code_body = String::new();
        while code_body.len() < 3200 {
            code_body.push_str(code_line);
        }
        let fence = format!("```rust\n{code_body}```");
        assert!(fence.chars().count() > KB_CHUNK_TARGET_CHARS);
        assert!(fence.chars().count() <= KB_MAX_CODE_BLOCK_CHARS);

        let body = format!("# Code\n\nBefore code.\n\n{fence}\n\nAfter code.");
        let chunks = chunk_markdown(&body);
        assert_eq!(chunks.len(), 3);
        assert_eq!(chunks[0].content, "# Code\n\nBefore code.");
        assert_eq!(chunks[1].content, fence);
        assert_eq!(chunks[2].content, "After code.");
    }

    #[test]
    fn chunk_markdown_splits_oversized_code_block_on_lines_with_rewrapped_fences() {
        let line = "let metric = record_latency_sample(request_id, elapsed_ms);\n";
        let mut code_body = String::new();
        while code_body.chars().count() < 10_000 {
            code_body.push_str(line);
        }
        let body = format!("# Big Code\n\n```rust\n{code_body}```");
        let chunks = chunk_markdown(&body);
        assert!(chunks.len() >= 2);
        for (idx, chunk) in chunks.iter().enumerate() {
            assert_eq!(
                chunk.chunk_index,
                i32::try_from(idx).expect("index fits i32")
            );
            assert_eq!(chunk.heading, "Big Code");
            assert!(
                chunk.content.chars().count() <= KB_MAX_CODE_BLOCK_CHARS,
                "chunk {idx} exceeded max code chars"
            );
            if idx > 0 {
                assert!(chunk.content.starts_with("```rust\n"));
                assert!(chunk.content.ends_with("\n```"));
            }
        }
        let code_chunks: Vec<&MarkdownChunk> = chunks
            .iter()
            .filter(|c| c.content.starts_with("```rust\n"))
            .collect();
        assert!(code_chunks.len() >= 2);
        for chunk in code_chunks {
            assert!(chunk.content.ends_with("\n```"));
        }
    }

    #[test]
    fn chunk_markdown_carries_overlap_within_heading_but_not_across_headings() {
        let para1 = format!("alpha {}", "word1 ".repeat(140));
        let para2 = format!("beta {}", "word2 ".repeat(140));
        let para3 = format!("gamma {}", "tailmarker ".repeat(10));
        let body = format!(
            "# First\n\n{para1}\n\n{para2}\n\n{para3}\n\n# Second\n\nFresh section content."
        );
        let chunks = chunk_markdown(&body);
        assert!(chunks.len() >= 3);

        let first_chunks: Vec<&MarkdownChunk> =
            chunks.iter().filter(|c| c.heading == "First").collect();
        assert!(first_chunks.len() >= 2);
        assert!(
            first_chunks[1].content.contains("word1"),
            "second chunk in same heading should contain overlap from first chunk"
        );

        let second_chunk = chunks
            .iter()
            .find(|c| c.heading == "Second")
            .expect("second heading chunk");
        assert!(
            !second_chunk.content.contains("tailmarker"),
            "overlap must not cross heading boundary"
        );
        assert!(second_chunk.content.contains("Fresh section content."));
    }

    #[test]
    fn chunk_markdown_handles_multibyte_utf8_without_panicking() {
        let long_unicode = "Привет🚀миру ".repeat(350);
        let body = format!("# Юникод\n\n{long_unicode}");
        let chunks = chunk_markdown(&body);
        assert!(chunks.len() >= 2);
        for chunk in &chunks {
            assert_eq!(chunk.heading, "Юникод");
            assert!(!chunk.content.is_empty());
        }
    }

    #[test]
    fn split_long_line_handles_very_long_single_line() {
        let line = "x".repeat(10_000);
        let parts = split_long_line(&line, 1200, true);
        assert_eq!(parts.len(), 9);
        assert_eq!(parts.iter().map(|p| p.len()).sum::<usize>(), 10_000);
        assert!(parts.iter().all(|p| p.len() <= 1200));
    }
}
