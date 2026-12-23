use std::collections::HashSet;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash as _, Hasher as _};

use imara_diff::sources::lines;
use imara_diff::{Algorithm, Diff as ImaraDiff, InternedInput};

use crate::api::{CompareFileResult, ReviewFile};
use crate::pb;

use super::unified::parse_unified_diff;

pub const MIN_FOLD_LINES: usize = 3;
const MAX_WORD_DIFF_BLOCK_LINES: usize = 4;
const MAX_WORD_DIFF_LINE_BYTES: usize = 2048;

/// High-level change status for a `DiffDocument`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DiffFileStatus {
    Added,
    Deleted,
    Modified,
    Renamed,
    Unchanged,
}

/// Classification of one rendered line inside a `DiffSegment`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DiffLineKind {
    Context,
    Added,
    Deleted,
}

/// UTF-8 char-boundary byte range within a single line for inline word-diff emphasis.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DiffLineSpan {
    pub start: usize,
    pub end: usize,
}

/// One structured line inside a diff segment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffLine {
    pub kind: DiffLineKind,
    pub old_line: Option<usize>,
    pub new_line: Option<usize>,
    pub text: String,
    pub emphasis_ranges: Vec<DiffLineSpan>,
}

/// Contiguous sequence of diff lines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffSegment {
    pub header: Option<String>,
    pub lines: Vec<DiffLine>,
}

/// Unique key identifying a foldable context run inside a document.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FoldKey {
    pub doc_id: u64,
    pub segment_ix: usize,
    pub start_line_ix: usize,
}

/// Flattened display row produced by `build_folded_rows`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DisplayRow {
    HunkHeader {
        segment_ix: usize,
        header: String,
    },
    Fold {
        key: FoldKey,
        segment_ix: usize,
        start_line_ix: usize,
        end_line_ix: usize,
        hidden_count: usize,
    },
    Line {
        segment_ix: usize,
        line_ix: usize,
    },
}

pub(super) struct DiffBuildParts {
    pub path: String,
    pub old_path: Option<String>,
    pub status: DiffFileStatus,
    pub language: String,
    pub segments: Vec<DiffSegment>,
    pub additions: usize,
    pub deletions: usize,
    pub foldable: bool,
}

/// Immutable structured diff document built from file snapshots or unified diff text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffDocument {
    pub doc_id: u64,
    pub path: String,
    pub old_path: Option<String>,
    pub status: DiffFileStatus,
    pub language: String,
    pub segments: Vec<DiffSegment>,
    pub additions: usize,
    pub deletions: usize,
    pub foldable: bool,
}

impl DiffDocument {
    /// Builds an unchanged document from full file text.
    pub fn unchanged(path: impl Into<String>, explicit_language: &str, content: &str) -> Self {
        let path = path.into();
        let language = normalize_language(explicit_language, &path);
        let diff_lines = context_lines_from_text(content);
        let segments = if diff_lines.is_empty() {
            Vec::new()
        } else {
            vec![DiffSegment {
                header: None,
                lines: diff_lines,
            }]
        };
        Self::finish(DiffBuildParts {
            path,
            old_path: None,
            status: DiffFileStatus::Unchanged,
            language,
            segments,
            additions: 0,
            deletions: 0,
            foldable: false,
        })
    }

    /// Builds a full-context diff document from `before` and `after` using Histogram diff.
    pub fn from_snapshots(
        path: impl Into<String>,
        old_path: Option<String>,
        status: DiffFileStatus,
        explicit_language: &str,
        before: &str,
        after: &str,
    ) -> Self {
        let path = path.into();
        let language = normalize_language(explicit_language, &path);

        if before == after {
            let diff_lines = context_lines_from_text(after);
            let segments = if diff_lines.is_empty() {
                Vec::new()
            } else {
                vec![DiffSegment {
                    header: None,
                    lines: diff_lines,
                }]
            };
            return Self::finish(DiffBuildParts {
                path,
                old_path,
                status,
                language,
                segments,
                additions: 0,
                deletions: 0,
                foldable: false,
            });
        }

        let before_lines: Vec<&str> = lines(before).collect();
        let after_lines: Vec<&str> = lines(after).collect();
        let mut input = InternedInput::default();
        input.update_before(before_lines.iter().copied());
        input.update_after(after_lines.iter().copied());
        let mut diff = ImaraDiff::compute(Algorithm::Histogram, &input);
        diff.postprocess_lines(&input);

        let mut out_lines = Vec::with_capacity(before_lines.len().max(after_lines.len()) + 16);
        let mut before_pos = 0usize;
        let mut after_pos = 0usize;
        let mut additions = 0usize;
        let mut deletions = 0usize;

        for hunk in diff.hunks() {
            let b_start = hunk.before.start as usize;
            let b_end = hunk.before.end as usize;
            let a_start = hunk.after.start as usize;
            let a_end = hunk.after.end as usize;

            while before_pos < b_start && after_pos < a_start {
                out_lines.push(DiffLine {
                    kind: DiffLineKind::Context,
                    old_line: Some(before_pos + 1),
                    new_line: Some(after_pos + 1),
                    text: strip_line_ending(after_lines[after_pos]).to_string(),
                    emphasis_ranges: Vec::new(),
                });
                before_pos += 1;
                after_pos += 1;
            }

            let block_start = out_lines.len();
            for (offset, raw) in before_lines[b_start..b_end].iter().enumerate() {
                deletions += 1;
                out_lines.push(DiffLine {
                    kind: DiffLineKind::Deleted,
                    old_line: Some(b_start + offset + 1),
                    new_line: None,
                    text: strip_line_ending(raw).to_string(),
                    emphasis_ranges: Vec::new(),
                });
            }
            for (offset, raw) in after_lines[a_start..a_end].iter().enumerate() {
                additions += 1;
                out_lines.push(DiffLine {
                    kind: DiffLineKind::Added,
                    old_line: None,
                    new_line: Some(a_start + offset + 1),
                    text: strip_line_ending(raw).to_string(),
                    emphasis_ranges: Vec::new(),
                });
            }
            apply_inline_word_diffs(&mut out_lines[block_start..]);

            before_pos = b_end;
            after_pos = a_end;
        }

        while before_pos < before_lines.len() && after_pos < after_lines.len() {
            out_lines.push(DiffLine {
                kind: DiffLineKind::Context,
                old_line: Some(before_pos + 1),
                new_line: Some(after_pos + 1),
                text: strip_line_ending(after_lines[after_pos]).to_string(),
                emphasis_ranges: Vec::new(),
            });
            before_pos += 1;
            after_pos += 1;
        }

        let segments = if out_lines.is_empty() {
            Vec::new()
        } else {
            vec![DiffSegment {
                header: None,
                lines: out_lines,
            }]
        };

        Self::finish(DiffBuildParts {
            path,
            old_path,
            status,
            language,
            segments,
            additions,
            deletions,
            foldable: additions > 0 || deletions > 0,
        })
    }

    pub(super) fn finish(parts: DiffBuildParts) -> Self {
        let mut hasher = DefaultHasher::new();
        parts.path.hash(&mut hasher);
        parts.old_path.hash(&mut hasher);
        parts.status.hash(&mut hasher);
        parts.language.hash(&mut hasher);
        parts.segments.len().hash(&mut hasher);
        for seg in &parts.segments {
            seg.header.hash(&mut hasher);
            seg.lines.len().hash(&mut hasher);
            for line in &seg.lines {
                line.kind.hash(&mut hasher);
                line.old_line.hash(&mut hasher);
                line.new_line.hash(&mut hasher);
                line.text.hash(&mut hasher);
            }
        }
        let doc_id = hasher.finish();
        Self {
            doc_id,
            path: parts.path,
            old_path: parts.old_path,
            status: parts.status,
            language: parts.language,
            segments: parts.segments,
            additions: parts.additions,
            deletions: parts.deletions,
            foldable: parts.foldable,
        }
    }
}

fn context_lines_from_text(content: &str) -> Vec<DiffLine> {
    lines(content)
        .enumerate()
        .map(|(idx, raw)| DiffLine {
            kind: DiffLineKind::Context,
            old_line: Some(idx + 1),
            new_line: Some(idx + 1),
            text: strip_line_ending(raw).to_string(),
            emphasis_ranges: Vec::new(),
        })
        .collect()
}

fn strip_line_ending(line: &str) -> &str {
    let without_lf = line.strip_suffix('\n').unwrap_or(line);
    without_lf.strip_suffix('\r').unwrap_or(without_lf)
}

struct WordToken<'a> {
    slice: &'a str,
    start: usize,
    end: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TokenClass {
    Word,
    Whitespace,
    Punct,
}

fn classify_char(ch: char) -> TokenClass {
    if ch.is_alphanumeric() || ch == '_' {
        TokenClass::Word
    } else if ch.is_whitespace() {
        TokenClass::Whitespace
    } else {
        TokenClass::Punct
    }
}

fn tokenize_line(line: &str) -> Vec<WordToken<'_>> {
    let mut out = Vec::new();
    let mut iter = line.char_indices().peekable();
    while let Some((start, ch)) = iter.next() {
        let class = classify_char(ch);
        let mut end = start + ch.len_utf8();
        if class != TokenClass::Punct {
            while let Some(&(next_ix, next_ch)) = iter.peek() {
                if classify_char(next_ch) != class {
                    break;
                }
                end = next_ix + next_ch.len_utf8();
                iter.next();
            }
        }
        out.push(WordToken {
            slice: &line[start..end],
            start,
            end,
        });
    }
    out
}

fn push_merged_span(spans: &mut Vec<DiffLineSpan>, start: usize, end: usize) {
    if start >= end {
        return;
    }
    if let Some(last) = spans.last_mut()
        && start <= last.end
    {
        last.end = last.end.max(end);
        return;
    }
    spans.push(DiffLineSpan { start, end });
}

struct PairEmphasisMatch {
    old: Vec<DiffLineSpan>,
    new: Vec<DiffLineSpan>,
}

fn leading_indent_len(line: &str) -> usize {
    line.len() - line.trim_start().len()
}

fn is_whitespace_token(slice: &str) -> bool {
    slice.chars().next().is_some_and(char::is_whitespace)
}

fn is_word_token(slice: &str) -> bool {
    slice
        .chars()
        .next()
        .is_some_and(|ch| ch.is_alphanumeric() || ch == '_')
}

fn compute_pair_emphasis(old_text: &str, new_text: &str) -> Option<PairEmphasisMatch> {
    if old_text.is_empty()
        || new_text.is_empty()
        || old_text.len() > MAX_WORD_DIFF_LINE_BYTES
        || new_text.len() > MAX_WORD_DIFF_LINE_BYTES
    {
        return None;
    }
    let old_indent = leading_indent_len(old_text);
    let new_indent = leading_indent_len(new_text);
    let old_body = &old_text[old_indent..];
    let new_body = &new_text[new_indent..];
    if old_body.is_empty() || new_body.is_empty() || old_body == new_body {
        return None;
    }

    let old_tokens = tokenize_line(old_body);
    let new_tokens = tokenize_line(new_body);

    let mut input = InternedInput::default();
    input.update_before(old_tokens.iter().map(|t| t.slice));
    input.update_after(new_tokens.iter().map(|t| t.slice));
    let diff = ImaraDiff::compute(Algorithm::Myers, &input);

    let old_non_ws_bytes: usize = old_tokens
        .iter()
        .filter(|t| !is_whitespace_token(t.slice))
        .map(|t| t.slice.len())
        .sum();
    let new_non_ws_bytes: usize = new_tokens
        .iter()
        .filter(|t| !is_whitespace_token(t.slice))
        .map(|t| t.slice.len())
        .sum();

    let mut unchanged_non_ws_bytes = 0usize;
    let mut unchanged_word_tokens = 0usize;
    let mut old_cursor = 0usize;
    let mut old_spans = Vec::new();
    let mut new_spans = Vec::new();

    for hunk in diff.hunks() {
        let b_start = hunk.before.start as usize;
        let b_end = hunk.before.end as usize;
        for tok in &old_tokens[old_cursor..b_start] {
            if !is_whitespace_token(tok.slice) {
                unchanged_non_ws_bytes += tok.slice.len();
                if is_word_token(tok.slice) {
                    unchanged_word_tokens += 1;
                }
            }
        }
        old_cursor = b_end;

        if b_start < b_end {
            push_merged_span(
                &mut old_spans,
                old_indent + old_tokens[b_start].start,
                old_indent + old_tokens[b_end - 1].end,
            );
        }
        let a_start = hunk.after.start as usize;
        let a_end = hunk.after.end as usize;
        if a_start < a_end {
            push_merged_span(
                &mut new_spans,
                new_indent + new_tokens[a_start].start,
                new_indent + new_tokens[a_end - 1].end,
            );
        }
    }
    for tok in &old_tokens[old_cursor..] {
        if !is_whitespace_token(tok.slice) {
            unchanged_non_ws_bytes += tok.slice.len();
            if is_word_token(tok.slice) {
                unchanged_word_tokens += 1;
            }
        }
    }

    // Require Dice similarity >= 0.65 and at most two disjoint spans per side.
    if unchanged_non_ws_bytes < 4
        || unchanged_word_tokens == 0
        || unchanged_non_ws_bytes * 40 < (old_non_ws_bytes + new_non_ws_bytes) * 13
        || old_spans.len() > 2
        || new_spans.len() > 2
    {
        return None;
    }

    Some(PairEmphasisMatch {
        old: old_spans,
        new: new_spans,
    })
}

/// Computes inline word-diff emphasis spans for equal-size replacement blocks.
pub(super) fn apply_inline_word_diffs(lines: &mut [DiffLine]) {
    let mut ix = 0usize;
    while ix < lines.len() {
        if lines[ix].kind != DiffLineKind::Deleted {
            ix += 1;
            continue;
        }
        let del_start = ix;
        while ix < lines.len() && lines[ix].kind == DiffLineKind::Deleted {
            ix += 1;
        }
        let del_end = ix;
        let add_start = ix;
        while ix < lines.len() && lines[ix].kind == DiffLineKind::Added {
            ix += 1;
        }
        let add_end = ix;

        let del_len = del_end - del_start;
        let add_len = add_end - add_start;
        if del_len != add_len || del_len > MAX_WORD_DIFF_BLOCK_LINES {
            continue;
        }

        for offset in 0..del_len {
            if let Some(m) = compute_pair_emphasis(
                &lines[del_start + offset].text,
                &lines[add_start + offset].text,
            ) {
                lines[del_start + offset].emphasis_ranges = m.old;
                lines[add_start + offset].emphasis_ranges = m.new;
            }
        }
    }
}

/// Normalizes an explicit server language label or infers a language name from `path`.
pub fn normalize_language(explicit: &str, path: &str) -> String {
    let file_name = path.rsplit('/').next().unwrap_or(path);
    let ext = file_name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();

    let trimmed = explicit.trim();
    if !trimmed.is_empty() {
        let lower = trimmed.to_ascii_lowercase();
        let normalized = match lower.as_str() {
            "rs" | "rust" => "rust",
            "go" | "golang" => "go",
            "ts" | "mts" | "cts" | "typescript" => {
                if ext == "tsx" {
                    "tsx"
                } else {
                    "typescript"
                }
            }
            "tsx" => "tsx",
            "js" | "jsx" | "javascript" | "mjs" | "cjs" => "javascript",
            "py" | "pyi" | "python" | "python3" => "python",
            "sh" | "bash" | "zsh" | "shell" | "shellscript" => "bash",
            "c" => "c",
            "cc" | "cpp" | "cxx" | "c++" | "hpp" | "hh" | "hxx" => "cpp",
            "css" | "scss" => "css",
            "diff" | "patch" => "diff",
            "html" | "htm" => "html",
            "json" | "jsonc" => "json",
            "make" | "makefile" => "make",
            "md" | "mdx" | "markdown" => "markdown",
            "php" | "php3" | "php4" | "php5" | "phtml" => "php",
            "proto" | "protobuf" => "proto",
            "sql" => "sql",
            "swift" => "swift",
            "toml" => "toml",
            "yaml" | "yml" => "yaml",
            "zig" => "zig",
            _ => return lower,
        };
        return normalized.to_string();
    }

    if file_name.eq_ignore_ascii_case("makefile") || file_name.eq_ignore_ascii_case("gnumakefile") {
        return "make".to_string();
    }
    let inferred = match ext.as_str() {
        "rs" => "rust",
        "go" => "go",
        "ts" | "mts" | "cts" => "typescript",
        "tsx" => "tsx",
        "js" | "jsx" | "mjs" | "cjs" => "javascript",
        "py" | "pyi" => "python",
        "sh" | "bash" | "zsh" => "bash",
        "c" | "h" => "c",
        "cc" | "cpp" | "cxx" | "hpp" | "hh" | "hxx" => "cpp",
        "css" | "scss" => "css",
        "diff" | "patch" => "diff",
        "html" | "htm" => "html",
        "json" | "jsonc" => "json",
        "mk" => "make",
        "md" | "mdx" | "markdown" => "markdown",
        "php" | "php3" | "php4" | "php5" | "phtml" => "php",
        "proto" => "proto",
        "sql" => "sql",
        "swift" => "swift",
        "toml" => "toml",
        "yaml" | "yml" => "yaml",
        "zig" => "zig",
        _ => "",
    };
    inferred.to_string()
}

struct SnapshotSource<'a> {
    path: &'a str,
    old_path: &'a str,
    change_type: pb::FileChangeType,
    language: &'a str,
    before_content: &'a str,
    after_content: &'a str,
    unified_diff: &'a str,
    omitted_reason: &'a str,
    force_unchanged: bool,
}

fn status_from_source(src: &SnapshotSource<'_>) -> DiffFileStatus {
    if src.force_unchanged || src.change_type == pb::FileChangeType::Context {
        return DiffFileStatus::Unchanged;
    }
    if src.change_type == pb::FileChangeType::Renamed
        || (!src.old_path.is_empty() && src.old_path != src.path)
    {
        return DiffFileStatus::Renamed;
    }
    match src.change_type {
        pb::FileChangeType::Added => DiffFileStatus::Added,
        pb::FileChangeType::Deleted => DiffFileStatus::Deleted,
        pb::FileChangeType::Modified | pb::FileChangeType::Unspecified => DiffFileStatus::Modified,
        pb::FileChangeType::Renamed => DiffFileStatus::Renamed,
        pb::FileChangeType::Context => DiffFileStatus::Unchanged,
    }
}

fn build_diff_from_source(src: SnapshotSource<'_>) -> Option<DiffDocument> {
    if !src.omitted_reason.is_empty() {
        return None;
    }

    if src.change_type == pb::FileChangeType::Context {
        let content = if !src.after_content.is_empty() {
            src.after_content
        } else {
            src.before_content
        };
        return Some(DiffDocument::unchanged(src.path, src.language, content));
    }

    if src.force_unchanged {
        return Some(DiffDocument::unchanged(
            src.path,
            src.language,
            src.after_content,
        ));
    }

    let status = status_from_source(&src);
    let old_path =
        (!src.old_path.is_empty() && src.old_path != src.path).then(|| src.old_path.to_string());

    if src.before_content.is_empty() && src.after_content.is_empty() && !src.unified_diff.is_empty()
    {
        return parse_unified_diff(
            src.path,
            src.old_path,
            status,
            src.language,
            src.unified_diff,
        );
    }

    Some(DiffDocument::from_snapshots(
        src.path,
        old_path,
        status,
        src.language,
        src.before_content,
        src.after_content,
    ))
}

/// Builds a structured full-context `DiffDocument` from a `ReviewFile`.
pub fn build_diff_from_review(file: &ReviewFile) -> Option<DiffDocument> {
    build_diff_from_source(SnapshotSource {
        path: &file.path,
        old_path: &file.old_path,
        change_type: file.change_type,
        language: &file.language,
        before_content: &file.before_content,
        after_content: &file.after_content,
        unified_diff: &file.unified_diff,
        omitted_reason: &file.omitted_reason,
        force_unchanged: false,
    })
}

/// Builds a structured full-context `DiffDocument` from a `CompareFileResult`.
pub fn build_diff_from_compare(cmp: &CompareFileResult) -> Option<DiffDocument> {
    build_diff_from_source(SnapshotSource {
        path: &cmp.path,
        old_path: &cmp.old_path,
        change_type: cmp.change_type,
        language: &cmp.language,
        before_content: &cmp.before_content,
        after_content: &cmp.after_content,
        unified_diff: "",
        omitted_reason: &cmp.omitted_reason,
        force_unchanged: cmp.unchanged,
    })
}

fn compute_visible_mask(
    lines: &[DiffLine],
    foldable: bool,
    context_lines: Option<usize>,
) -> Vec<bool> {
    if !foldable {
        return vec![true; lines.len()];
    }
    let Some(ctx) = context_lines else {
        return vec![true; lines.len()];
    };
    let mut visible = vec![false; lines.len()];
    for (ix, line) in lines.iter().enumerate() {
        if line.kind != DiffLineKind::Context {
            let start = ix.saturating_sub(ctx);
            let end = (ix + ctx + 1).min(lines.len());
            for slot in &mut visible[start..end] {
                *slot = true;
            }
        }
    }
    visible
}

/// Flattens a `DiffDocument` into display rows with unchanged context runs folded.
pub fn build_folded_rows(
    doc: &DiffDocument,
    context_lines: Option<usize>,
    expanded: &HashSet<FoldKey>,
) -> Vec<DisplayRow> {
    let mut rows = Vec::new();
    for (segment_ix, seg) in doc.segments.iter().enumerate() {
        if let Some(header) = &seg.header {
            rows.push(DisplayRow::HunkHeader {
                segment_ix,
                header: header.clone(),
            });
        }
        let lines = &seg.lines;
        if lines.is_empty() {
            continue;
        }
        let visible = compute_visible_mask(lines, doc.foldable, context_lines);
        let mut ix = 0usize;
        while ix < lines.len() {
            if !visible[ix] {
                let start_line_ix = ix;
                while ix < lines.len() && !visible[ix] {
                    ix += 1;
                }
                let end_line_ix = ix;
                let hidden_count = end_line_ix - start_line_ix;
                let key = FoldKey {
                    doc_id: doc.doc_id,
                    segment_ix,
                    start_line_ix,
                };
                if hidden_count >= MIN_FOLD_LINES && !expanded.contains(&key) {
                    rows.push(DisplayRow::Fold {
                        key,
                        segment_ix,
                        start_line_ix,
                        end_line_ix,
                        hidden_count,
                    });
                } else {
                    for line_ix in start_line_ix..end_line_ix {
                        rows.push(DisplayRow::Line {
                            segment_ix,
                            line_ix,
                        });
                    }
                }
                continue;
            }
            rows.push(DisplayRow::Line {
                segment_ix,
                line_ix: ix,
            });
            ix += 1;
        }
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pb;

    #[test]
    fn build_diff_from_review_handles_snapshots_fallback_and_omitted() {
        let omitted = ReviewFile {
            path: "bin.dat".to_string(),
            omitted_reason: "binary file".to_string(),
            before_content: "a\n".to_string(),
            after_content: "b\n".to_string(),
            ..Default::default()
        };
        assert!(build_diff_from_review(&omitted).is_none());

        let modified = ReviewFile {
            path: "src/lib.rs".to_string(),
            change_type: pb::FileChangeType::Modified,
            before_content: "fn alpha() {}\nlet count = 1;\n".to_string(),
            after_content: "fn alpha() {}\nlet count = 2;\n".to_string(),
            ..Default::default()
        };
        let doc = build_diff_from_review(&modified).expect("modified diff");
        assert_eq!(doc.status, DiffFileStatus::Modified);
        assert_eq!(doc.language, "rust");
        assert_eq!(doc.additions, 1);
        assert_eq!(doc.deletions, 1);
        assert!(doc.foldable);

        let lines = &doc.segments[0].lines;
        let del = lines
            .iter()
            .find(|l| l.kind == DiffLineKind::Deleted)
            .expect("deleted line");
        let add = lines
            .iter()
            .find(|l| l.kind == DiffLineKind::Added)
            .expect("added line");
        assert_eq!(
            &del.text[del.emphasis_ranges[0].start..del.emphasis_ranges[0].end],
            "1"
        );
        assert_eq!(
            &add.text[add.emphasis_ranges[0].start..add.emphasis_ranges[0].end],
            "2"
        );
    }

    #[test]
    fn build_diff_from_compare_handles_unchanged() {
        let cmp = CompareFileResult {
            path: "same.go".to_string(),
            after_content: "package main\n".to_string(),
            before_content: "package main\n".to_string(),
            unchanged: true,
            ..Default::default()
        };
        let doc = build_diff_from_compare(&cmp).expect("compare unchanged");
        assert_eq!(doc.status, DiffFileStatus::Unchanged);
        assert_eq!(doc.language, "go");
        assert_eq!(doc.additions, 0);
        assert_eq!(doc.deletions, 0);
        assert!(!doc.foldable);
    }

    #[test]
    fn build_folded_rows_respects_min_fold_lines_and_expanded_keys() {
        let mut before = String::new();
        let mut after = String::new();
        for i in 1..=20 {
            before.push_str(&format!("line {i}\n"));
            if i == 1 || i == 20 {
                after.push_str(&format!("line {i} changed\n"));
            } else {
                after.push_str(&format!("line {i}\n"));
            }
        }
        let doc = DiffDocument::from_snapshots(
            "demo.rs",
            None,
            DiffFileStatus::Modified,
            "rust",
            &before,
            &after,
        );

        let folded = build_folded_rows(&doc, Some(3), &HashSet::new());
        let fold_row = folded
            .iter()
            .find_map(|row| match row {
                DisplayRow::Fold {
                    key, hidden_count, ..
                } => Some((*key, *hidden_count)),
                _ => None,
            })
            .expect("expected fold row");
        assert_eq!(fold_row.1, 12);

        let mut expanded = HashSet::new();
        expanded.insert(fold_row.0);
        let unfolded = build_folded_rows(&doc, Some(3), &expanded);
        assert!(
            unfolded
                .iter()
                .all(|r| !matches!(r, DisplayRow::Fold { .. }))
        );

        // Fewer than MIN_FOLD_LINES hidden lines must stay visible.
        let no_fold_doc = DiffDocument::from_snapshots(
            "short.rs",
            None,
            DiffFileStatus::Modified,
            "rust",
            "a\nb\nc\nd\ne\nf\ng\nh\n",
            "A\nb\nc\nd\ne\nf\ng\nH\n",
        );
        let short_rows = build_folded_rows(&no_fold_doc, Some(2), &HashSet::new());
        assert!(
            short_rows
                .iter()
                .all(|r| !matches!(r, DisplayRow::Fold { .. }))
        );
    }

    #[test]
    fn inline_word_diff_skips_indentation_only_changes() {
        let doc = DiffDocument::from_snapshots(
            "indent.rs",
            None,
            DiffFileStatus::Modified,
            "rust",
            "  let x = 1;\n",
            "    let x = 1;\n",
        );
        for line in &doc.segments[0].lines {
            assert!(line.emphasis_ranges.is_empty());
        }
    }
}
