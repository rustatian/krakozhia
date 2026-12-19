use std::hash::{Hash as _, Hasher as _};
use std::sync::Arc;

use gpui::{ElementId, Hsla, SharedString};
use imara_diff::sources::lines;
use imara_diff::{Algorithm, Diff as ImaraDiff, InternedInput};

use crate::api::{CompareFileResult, ReviewFile, TutorialFile};
use crate::pb;

use super::unified_fallback::parse_unified_diff;

const CONTEXT_HUNK_MERGE_GAP: u32 = 6;
const MAX_WORD_DIFF_BLOCK_LINES: usize = 4;
const MAX_WORD_DIFF_LINE_BYTES: usize = 2048;

/// Side of a diff line (`Original` = before snapshot, `Modified` = after snapshot).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DiffSide {
    Original,
    Modified,
}

/// Active rendering layout for `DiffState` and `Diff`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum DiffMode {
    #[default]
    Unified,
    Split,
}

/// High-level change status for a `DiffDocument`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DiffFileStatus {
    Added,
    Deleted,
    Modified,
    Renamed,
    Unchanged,
}

/// Visual change indicator style in the diff gutter.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum DiffChangeIndicator {
    #[default]
    Bars,
    Signs,
    None,
}

/// Hover highlight scope for diff rows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum DiffHoverHighlight {
    None,
    Line,
    LineNumber,
    #[default]
    Both,
}

/// Exact 1-based line coordinate inside a file on either diff side.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DiffLinePosition {
    path: SharedString,
    side: DiffSide,
    line: usize,
}

impl DiffLinePosition {
    pub fn new(path: impl Into<SharedString>, side: DiffSide, line: usize) -> Self {
        Self {
            path: path.into(),
            side,
            line,
        }
    }

    pub fn path(&self) -> &SharedString {
        &self.path
    }

    pub fn side(&self) -> DiffSide {
        self.side
    }

    pub fn line(&self) -> usize {
        self.line
    }
}

/// Inclusive 1-based line range within a file (may span sides when created programmatically).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DiffLineRange {
    path: SharedString,
    side: DiffSide,
    start: usize,
    end_side: DiffSide,
    end: usize,
}

impl DiffLineRange {
    pub fn new(path: impl Into<SharedString>, side: DiffSide, start: usize, end: usize) -> Self {
        let (lo, hi) = if start <= end {
            (start, end)
        } else {
            (end, start)
        };
        Self {
            path: path.into(),
            side,
            start: lo,
            end_side: side,
            end: hi,
        }
    }

    pub fn with_end_side(mut self, end_side: DiffSide) -> Self {
        self.end_side = end_side;
        self
    }

    pub fn path(&self) -> &SharedString {
        &self.path
    }

    pub fn side(&self) -> DiffSide {
        self.side
    }

    pub fn start(&self) -> usize {
        self.start
    }

    pub fn end_side(&self) -> DiffSide {
        self.end_side
    }

    pub fn end(&self) -> usize {
        self.end
    }
}

/// Inline card anchor rendered below a specific diff line or file header.
#[derive(Debug, Clone)]
pub struct DiffAnnotation {
    id: ElementId,
    path: SharedString,
    position: Option<DiffLinePosition>,
}

impl DiffAnnotation {
    pub fn line(id: impl Into<ElementId>, position: DiffLinePosition) -> Self {
        let path = position.path().clone();
        Self {
            id: id.into(),
            path,
            position: Some(position),
        }
    }

    pub fn file(id: impl Into<ElementId>, path: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            path: path.into(),
            position: None,
        }
    }

    pub fn id(&self) -> &ElementId {
        &self.id
    }

    pub fn path(&self) -> &SharedString {
        &self.path
    }

    pub fn position(&self) -> Option<&DiffLinePosition> {
        self.position.as_ref()
    }
}

/// Compact clickable marker rendered in the line gutter (findings, comments, tutorial notes).
#[derive(Debug, Clone)]
pub struct DiffGutterMarker {
    id: ElementId,
    position: DiffLinePosition,
    label: SharedString,
}

impl DiffGutterMarker {
    pub fn new(id: impl Into<ElementId>, position: DiffLinePosition) -> Self {
        Self {
            id: id.into(),
            position,
            label: SharedString::default(),
        }
    }

    pub fn with_label(mut self, label: impl Into<SharedString>) -> Self {
        self.label = label.into();
        self
    }

    pub fn id(&self) -> &ElementId {
        &self.id
    }

    pub fn position(&self) -> &DiffLinePosition {
        &self.position
    }

    pub fn label(&self) -> &SharedString {
        &self.label
    }
}

/// Line-range background tint overlaid onto matching diff rows.
#[derive(Debug, Clone)]
pub struct DiffDecoration {
    range: DiffLineRange,
    background: Option<Hsla>,
}

impl DiffDecoration {
    pub fn new(range: DiffLineRange) -> Self {
        Self {
            range,
            background: None,
        }
    }

    pub fn with_background(mut self, color: Hsla) -> Self {
        self.background = Some(color);
        self
    }

    pub fn range(&self) -> &DiffLineRange {
        &self.range
    }

    pub fn background(&self) -> Option<Hsla> {
        self.background
    }
}

/// Classification of one rendered line inside a `DiffSegment`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DiffLineKind {
    Context,
    Added,
    Deleted,
}

/// UTF-8 char-boundary byte range within a single line's text for inline word-diff emphasis.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct InlineSpan {
    pub start: usize,
    pub end: usize,
}

/// One structured line inside a diff segment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffLine {
    pub kind: DiffLineKind,
    pub old_line: Option<usize>,
    pub new_line: Option<usize>,
    pub text: SharedString,
    pub emphasis_ranges: Vec<InlineSpan>,
}

/// Contiguous sequence of diff lines (full file, excerpt slice, or parsed fallback hunk).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffSegment {
    pub header: Option<SharedString>,
    pub lines: Vec<DiffLine>,
}

/// Reference to one source line yielded by `DiffDocument::source_lines`.
#[derive(Debug, Clone)]
pub struct SourceLineRef<'a> {
    pub position: DiffLinePosition,
    pub text: &'a SharedString,
}

#[derive(Debug)]
struct DiffDocumentData {
    doc_id: u64,
    path: SharedString,
    old_path: Option<SharedString>,
    status: DiffFileStatus,
    language: SharedString,
    segments: Vec<DiffSegment>,
    additions: usize,
    deletions: usize,
    hunk_count: usize,
    before_source: Option<Arc<str>>,
    after_source: Option<Arc<str>>,
    foldable: bool,
}

/// Immutable, cheaply cloneable structured diff document computed directly from snapshots.
#[derive(Debug, Clone)]
pub struct DiffDocument {
    data: Arc<DiffDocumentData>,
}

impl DiffDocument {
    pub fn doc_id(&self) -> u64 {
        self.data.doc_id
    }

    pub fn path(&self) -> &SharedString {
        &self.data.path
    }

    pub fn old_path(&self) -> Option<&SharedString> {
        self.data.old_path.as_ref()
    }

    pub fn status(&self) -> DiffFileStatus {
        self.data.status
    }

    pub fn language(&self) -> &SharedString {
        &self.data.language
    }

    pub fn segments(&self) -> &[DiffSegment] {
        &self.data.segments
    }

    pub fn additions(&self) -> usize {
        self.data.additions
    }

    pub fn deletions(&self) -> usize {
        self.data.deletions
    }

    pub fn hunk_count(&self) -> usize {
        self.data.hunk_count
    }

    pub fn before_source(&self) -> Option<&Arc<str>> {
        self.data.before_source.as_ref()
    }

    pub fn after_source(&self) -> Option<&Arc<str>> {
        self.data.after_source.as_ref()
    }

    pub fn is_foldable(&self) -> bool {
        self.data.foldable
    }

    /// Returns whether this document contains `pos` (including currently folded lines).
    pub fn has_line(&self, pos: &DiffLinePosition) -> bool {
        if pos.path() != self.path() {
            return false;
        }
        let target = pos.line();
        for seg in &self.data.segments {
            for line in &seg.lines {
                let matched = match pos.side() {
                    DiffSide::Original => line.old_line == Some(target),
                    DiffSide::Modified => line.new_line == Some(target),
                };
                if matched {
                    return true;
                }
            }
        }
        false
    }

    /// Iterates every source line with its canonical 1-based position.
    pub fn source_lines(&self) -> impl Iterator<Item = SourceLineRef<'_>> {
        let path = self.data.path.clone();
        self.data
            .segments
            .iter()
            .flat_map(|seg| seg.lines.iter())
            .filter_map(move |line| {
                let (side, num) = match line.kind {
                    DiffLineKind::Deleted => (DiffSide::Original, line.old_line?),
                    DiffLineKind::Added | DiffLineKind::Context => match line.new_line {
                        Some(n) => (DiffSide::Modified, n),
                        None => (DiffSide::Original, line.old_line?),
                    },
                };
                Some(SourceLineRef {
                    position: DiffLinePosition::new(path.clone(), side, num),
                    text: &line.text,
                })
            })
    }

    /// Builds an unchanged single-column document from full file text.
    pub fn unchanged(path: impl Into<String>, explicit_language: &str, content: &str) -> Self {
        let path_str = path.into();
        let language = normalize_language(explicit_language, &path_str);
        let mut diff_lines = Vec::new();
        for (idx, raw) in lines(content).enumerate() {
            let line_no = idx + 1;
            diff_lines.push(DiffLine {
                kind: DiffLineKind::Context,
                old_line: Some(line_no),
                new_line: Some(line_no),
                text: SharedString::from(strip_line_ending(raw).to_string()),
                emphasis_ranges: Vec::new(),
            });
        }
        let segments = if diff_lines.is_empty() {
            Vec::new()
        } else {
            vec![DiffSegment {
                header: None,
                lines: diff_lines,
            }]
        };
        let after_source = (!content.is_empty()).then(|| Arc::<str>::from(content));
        Self::finish(
            path_str,
            None,
            DiffFileStatus::Unchanged,
            language,
            segments,
            0,
            0,
            0,
            None,
            after_source,
            false,
        )
    }

    /// Builds an excerpt document over an inclusive 1-based line slice while preserving full-file syntax context.
    pub fn excerpt(
        path: impl Into<String>,
        explicit_language: &str,
        full_content: &str,
        start_line: usize,
        slice_text: &str,
    ) -> Self {
        let path_str = path.into();
        let language = normalize_language(explicit_language, &path_str);
        let mut diff_lines = Vec::new();
        for (offset, raw) in lines(slice_text).enumerate() {
            let line_no = start_line + offset;
            diff_lines.push(DiffLine {
                kind: DiffLineKind::Context,
                old_line: Some(line_no),
                new_line: Some(line_no),
                text: SharedString::from(strip_line_ending(raw).to_string()),
                emphasis_ranges: Vec::new(),
            });
        }
        let segments = if diff_lines.is_empty() {
            Vec::new()
        } else {
            vec![DiffSegment {
                header: None,
                lines: diff_lines,
            }]
        };
        let after_source = (!full_content.is_empty()).then(|| Arc::<str>::from(full_content));
        Self::finish(
            path_str,
            None,
            DiffFileStatus::Unchanged,
            language,
            segments,
            0,
            0,
            0,
            None,
            after_source,
            false,
        )
    }

    /// Builds a structured full-context diff document directly from `(before, after)` using `imara-diff` Histogram.
    pub fn from_snapshots(
        path: impl Into<String>,
        old_path: Option<String>,
        status: DiffFileStatus,
        explicit_language: &str,
        before: &str,
        after: &str,
    ) -> Self {
        let path_str = path.into();
        let language = normalize_language(explicit_language, &path_str);

        if before == after {
            let mut diff_lines = Vec::new();
            for (idx, raw) in lines(after).enumerate() {
                let line_no = idx + 1;
                diff_lines.push(DiffLine {
                    kind: DiffLineKind::Context,
                    old_line: Some(line_no),
                    new_line: Some(line_no),
                    text: SharedString::from(strip_line_ending(raw).to_string()),
                    emphasis_ranges: Vec::new(),
                });
            }
            let segments = if diff_lines.is_empty() {
                Vec::new()
            } else {
                vec![DiffSegment {
                    header: None,
                    lines: diff_lines,
                }]
            };
            let after_source = (!after.is_empty()).then(|| Arc::<str>::from(after));
            return Self::finish(
                path_str,
                old_path,
                status,
                language,
                segments,
                0,
                0,
                0,
                None,
                after_source,
                false,
            );
        }

        let before_lines: Vec<&str> = lines(before).collect();
        let after_lines: Vec<&str> = lines(after).collect();
        let mut input = InternedInput::default();
        input.update_before(before_lines.iter().copied());
        input.update_after(after_lines.iter().copied());
        let mut diff = ImaraDiff::compute(Algorithm::Histogram, &input);
        diff.postprocess_lines(&input);

        let hunks: Vec<_> = diff.hunks().collect();
        let hunk_count = count_grouped_hunks(&hunks, CONTEXT_HUNK_MERGE_GAP);

        let mut out_lines = Vec::with_capacity(before_lines.len().max(after_lines.len()) + 16);
        let mut before_pos: usize = 0;
        let mut after_pos: usize = 0;
        let mut additions: usize = 0;
        let mut deletions: usize = 0;

        for hunk in &hunks {
            let b_start = hunk.before.start as usize;
            let b_end = hunk.before.end as usize;
            let a_start = hunk.after.start as usize;
            let a_end = hunk.after.end as usize;

            while before_pos < b_start && after_pos < a_start {
                out_lines.push(DiffLine {
                    kind: DiffLineKind::Context,
                    old_line: Some(before_pos + 1),
                    new_line: Some(after_pos + 1),
                    text: SharedString::from(strip_line_ending(after_lines[after_pos]).to_string()),
                    emphasis_ranges: Vec::new(),
                });
                before_pos += 1;
                after_pos += 1;
            }

            let block_start_ix = out_lines.len();
            for (offset, raw) in before_lines[b_start..b_end].iter().enumerate() {
                deletions += 1;
                out_lines.push(DiffLine {
                    kind: DiffLineKind::Deleted,
                    old_line: Some(b_start + offset + 1),
                    new_line: None,
                    text: SharedString::from(strip_line_ending(raw).to_string()),
                    emphasis_ranges: Vec::new(),
                });
            }
            for (offset, raw) in after_lines[a_start..a_end].iter().enumerate() {
                additions += 1;
                out_lines.push(DiffLine {
                    kind: DiffLineKind::Added,
                    old_line: None,
                    new_line: Some(a_start + offset + 1),
                    text: SharedString::from(strip_line_ending(raw).to_string()),
                    emphasis_ranges: Vec::new(),
                });
            }
            apply_inline_word_diffs(&mut out_lines[block_start_ix..]);

            before_pos = b_end;
            after_pos = a_end;
        }

        while before_pos < before_lines.len() && after_pos < after_lines.len() {
            out_lines.push(DiffLine {
                kind: DiffLineKind::Context,
                old_line: Some(before_pos + 1),
                new_line: Some(after_pos + 1),
                text: SharedString::from(strip_line_ending(after_lines[after_pos]).to_string()),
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
        let before_source = (!before.is_empty()).then(|| Arc::<str>::from(before));
        let after_source = (!after.is_empty()).then(|| Arc::<str>::from(after));

        Self::finish(
            path_str,
            old_path,
            status,
            language,
            segments,
            additions,
            deletions,
            hunk_count,
            before_source,
            after_source,
            additions > 0 || deletions > 0,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn from_parsed_segments(
        path: &str,
        old_path: Option<String>,
        status: DiffFileStatus,
        language: SharedString,
        segments: Vec<DiffSegment>,
        additions: usize,
        deletions: usize,
        hunk_count: usize,
    ) -> Self {
        Self::finish(
            path.to_string(),
            old_path,
            status,
            language,
            segments,
            additions,
            deletions,
            hunk_count,
            None,
            None,
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn finish(
        path: String,
        old_path: Option<String>,
        status: DiffFileStatus,
        language: SharedString,
        segments: Vec<DiffSegment>,
        additions: usize,
        deletions: usize,
        hunk_count: usize,
        before_source: Option<Arc<str>>,
        after_source: Option<Arc<str>>,
        foldable: bool,
    ) -> Self {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        path.hash(&mut hasher);
        old_path.hash(&mut hasher);
        status.hash(&mut hasher);
        language.hash(&mut hasher);
        before_source.as_deref().hash(&mut hasher);
        after_source.as_deref().hash(&mut hasher);
        segments.len().hash(&mut hasher);
        for seg in &segments {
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
            data: Arc::new(DiffDocumentData {
                doc_id,
                path: SharedString::from(path),
                old_path: old_path.map(SharedString::from),
                status,
                language,
                segments,
                additions,
                deletions,
                hunk_count,
                before_source,
                after_source,
                foldable,
            }),
        }
    }
}

/// Built diff document and hunk count produced in one pass over structured snapshots.
pub struct BuiltDiff {
    pub file: Option<DiffDocument>,
    pub hunk_count: usize,
}

fn strip_line_ending(line: &str) -> &str {
    let without_lf = line.strip_suffix('\n').unwrap_or(line);
    without_lf.strip_suffix('\r').unwrap_or(without_lf)
}

fn count_grouped_hunks(hunks: &[imara_diff::Hunk], max_gap: u32) -> usize {
    let Some(first) = hunks.first() else {
        return 0;
    };
    let mut groups = 1usize;
    let mut prev_before_end = first.before.end;
    let mut prev_after_end = first.after.end;
    for hunk in &hunks[1..] {
        let before_gap = hunk.before.start.saturating_sub(prev_before_end);
        let after_gap = hunk.after.start.saturating_sub(prev_after_end);
        if before_gap > max_gap || after_gap > max_gap {
            groups += 1;
        }
        prev_before_end = hunk.before.end;
        prev_after_end = hunk.after.end;
    }
    groups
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

fn push_merged_span(spans: &mut Vec<InlineSpan>, start: usize, end: usize) {
    if start >= end {
        return;
    }
    if let Some(last) = spans.last_mut()
        && start <= last.end
    {
        last.end = last.end.max(end);
        return;
    }
    spans.push(InlineSpan { start, end });
}

struct PairEmphasisMatch {
    old: Vec<InlineSpan>,
    new: Vec<InlineSpan>,
}

fn leading_indent_len(line: &str) -> usize {
    let trimmed = line.trim_start();
    line.len() - trimmed.len()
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
    // Indentation-only changes carry no body token diff and should not highlight blank tabs or spaces.
    if old_body.is_empty() || new_body.is_empty() || old_body == new_body {
        return None;
    }

    let old_tokens = tokenize_line(old_body);
    let new_tokens = tokenize_line(new_body);
    if old_tokens.is_empty() || new_tokens.is_empty() {
        return None;
    }

    let mut input = InternedInput::default();
    input.update_before(old_tokens.iter().map(|t| t.slice));
    input.update_after(new_tokens.iter().map(|t| t.slice));
    let diff = ImaraDiff::compute(Algorithm::Myers, &input);

    let removed_count = diff.count_removals() as usize;
    let added_count = diff.count_additions() as usize;
    if removed_count == 0 && added_count == 0 {
        return None;
    }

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
    if old_non_ws_bytes == 0 || new_non_ws_bytes == 0 {
        return None;
    }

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

    // Require Dice similarity >= 0.65 (`2 * unchanged / (old + new) >= 13 / 20`) on non-whitespace bytes
    // and reject fragmented lines with more than two disjoint changed spans on either side.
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

/// Computes token-level inline word-diff emphasis spans for equal-size 1-to-1 replacement blocks inside `lines`.
pub(super) fn apply_inline_word_diffs(lines: &mut [DiffLine]) {
    let mut ix = 0;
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
        if del_len == 0 || del_len != add_len || del_len > MAX_WORD_DIFF_BLOCK_LINES {
            continue;
        }

        for offset in 0..del_len {
            if let Some(m) = compute_pair_emphasis(
                lines[del_start + offset].text.as_ref(),
                lines[add_start + offset].text.as_ref(),
            ) {
                lines[del_start + offset].emphasis_ranges = m.old;
                lines[add_start + offset].emphasis_ranges = m.new;
            }
        }
    }
}

/// Normalizes an explicit server language label or infers a registered `tree-sitter` language from `path`.
pub fn normalize_language(explicit: &str, path: &str) -> SharedString {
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
            _ => return SharedString::from(lower),
        };
        return SharedString::from(normalized);
    }

    if file_name.eq_ignore_ascii_case("makefile") || file_name.eq_ignore_ascii_case("gnumakefile") {
        return SharedString::from("make");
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
    SharedString::from(inferred)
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

fn build_diff_from_source(src: SnapshotSource<'_>) -> BuiltDiff {
    if !src.omitted_reason.is_empty() {
        return BuiltDiff {
            file: None,
            hunk_count: 0,
        };
    }

    if src.change_type == pb::FileChangeType::Context {
        let content = if !src.after_content.is_empty() {
            src.after_content
        } else {
            src.before_content
        };
        return BuiltDiff {
            file: Some(DiffDocument::unchanged(src.path, src.language, content)),
            hunk_count: 0,
        };
    }

    if src.force_unchanged {
        return BuiltDiff {
            file: Some(DiffDocument::unchanged(
                src.path,
                src.language,
                src.after_content,
            )),
            hunk_count: 0,
        };
    }

    let status = status_from_source(&src);
    let old_path =
        (!src.old_path.is_empty() && src.old_path != src.path).then(|| src.old_path.to_string());

    if src.before_content.is_empty() && src.after_content.is_empty() && !src.unified_diff.is_empty()
    {
        let parsed = parse_unified_diff(
            src.path,
            src.old_path,
            status,
            src.language,
            src.unified_diff,
        );
        let hunk_count = parsed.as_ref().map_or(0, DiffDocument::hunk_count);
        return BuiltDiff {
            file: parsed,
            hunk_count,
        };
    }

    let doc = DiffDocument::from_snapshots(
        src.path,
        old_path,
        status,
        src.language,
        src.before_content,
        src.after_content,
    );
    let hunk_count = doc.hunk_count();
    BuiltDiff {
        file: Some(doc),
        hunk_count,
    }
}

/// Builds a structured full-context `DiffDocument` and hunk count directly from a `ReviewFile`.
pub fn build_diff_from_review(file: &ReviewFile) -> BuiltDiff {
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

/// Builds a structured full-context `DiffDocument` and hunk count directly from a `CompareFileResult`.
pub fn build_diff_from_compare(cmp: &CompareFileResult) -> BuiltDiff {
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

struct LineSlice {
    start_line: usize,
    text: String,
}

fn tutorial_display_content(file: &TutorialFile) -> &str {
    match file.change_type {
        pb::FileChangeType::Deleted => &file.before_content,
        pb::FileChangeType::Context if file.after_content.is_empty() => &file.before_content,
        _ => &file.after_content,
    }
}

fn slice_one_based_lines(content: &str, start_line: i32, end_line: i32) -> Option<LineSlice> {
    let raw_lines: Vec<&str> = lines(content).collect();
    if raw_lines.is_empty() {
        return None;
    }
    let total = raw_lines.len();
    let start_line = (start_line.max(1) as usize).min(total);
    let end = if end_line <= 0 {
        total
    } else {
        (end_line as usize).clamp(start_line, total)
    };
    let mut text = String::new();
    for line in &raw_lines[start_line - 1..end] {
        text.push_str(line);
    }
    Some(LineSlice { start_line, text })
}

/// Builds a structured full-context `DiffDocument` and hunk count for a tutorial step file.
pub fn build_diff_from_tutorial(file: &TutorialFile) -> BuiltDiff {
    build_diff_from_source(SnapshotSource {
        path: &file.path,
        old_path: "",
        change_type: file.change_type,
        language: &file.language,
        before_content: &file.before_content,
        after_content: &file.after_content,
        unified_diff: &file.unified_diff,
        omitted_reason: "",
        force_unchanged: false,
    })
}

/// Builds an unchanged single-column `DiffDocument` for tutorial Full files mode.
pub fn build_full_file_for_tutorial(file: &TutorialFile) -> Option<DiffDocument> {
    let content = tutorial_display_content(file);
    Some(DiffDocument::unchanged(
        file.path.clone(),
        &file.language,
        content,
    ))
}

/// Builds an excerpt `DiffDocument` over an inclusive 1-based line slice of a `TutorialFile`.
pub fn build_excerpt_file_for_tutorial(
    file: &TutorialFile,
    start_line: i32,
    end_line: i32,
) -> Option<DiffDocument> {
    let content = tutorial_display_content(file);
    let slice = slice_one_based_lines(content, start_line, end_line)?;
    Some(DiffDocument::excerpt(
        file.path.clone(),
        &file.language,
        content,
        slice.start_line,
        &slice.text,
    ))
}

/// Extracts an inclusive 1-based line snippet from a `TutorialFile` for inline Q&A anchors.
pub fn extract_tutorial_code_snippet(
    file: &TutorialFile,
    side: pb::CommentSide,
    start_line: i32,
    end_line: i32,
) -> String {
    if start_line <= 0 {
        return String::new();
    }
    let content = match side {
        pb::CommentSide::Before => &file.before_content,
        pb::CommentSide::After => &file.after_content,
        pb::CommentSide::File | pb::CommentSide::General | pb::CommentSide::Unspecified => {
            tutorial_display_content(file)
        }
    };
    let Some(slice) = slice_one_based_lines(content, start_line, end_line) else {
        return String::new();
    };
    strip_line_ending(&slice.text).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_diff_document_table() {
        struct DiffCase {
            name: &'static str,
            file: ReviewFile,
            expected_status: Option<DiffFileStatus>,
            expected_hunk_count: usize,
            expected_additions: usize,
            expected_deletions: usize,
            min_source_lines: usize,
            expected_language: Option<&'static str>,
        }

        let cases = [
            DiffCase {
                name: "omitted file returns None",
                file: ReviewFile {
                    path: "large.bin".to_string(),
                    omitted_reason: "binary file".to_string(),
                    before_content: "a\n".to_string(),
                    after_content: "b\n".to_string(),
                    ..Default::default()
                },
                expected_status: None,
                expected_hunk_count: 0,
                expected_additions: 0,
                expected_deletions: 0,
                min_source_lines: 0,
                expected_language: None,
            },
            DiffCase {
                name: "multi-hunk modified file keeps full context and groups hunks",
                file: ReviewFile {
                    path: "src/lib.rs".to_string(),
                    change_type: pb::FileChangeType::Modified,
                    language: "rust".to_string(),
                    before_content: "l1\nl2\nl3\nl4\nl5\nl6\nl7\nl8\nl9\nl10\nl11\nl12\n"
                        .to_string(),
                    after_content: "l1\nL2\nl3\nl4\nl5\nl6\nl7\nl8\nl9\nl10\nL11\nl12\n"
                        .to_string(),
                    ..Default::default()
                },
                expected_status: Some(DiffFileStatus::Modified),
                expected_hunk_count: 2,
                expected_additions: 2,
                expected_deletions: 2,
                min_source_lines: 14,
                expected_language: Some("rust"),
            },
            DiffCase {
                name: "single-line modified file without trailing newline",
                file: ReviewFile {
                    path: "no_nl.txt".to_string(),
                    change_type: pb::FileChangeType::Modified,
                    before_content: "old".to_string(),
                    after_content: "new".to_string(),
                    ..Default::default()
                },
                expected_status: Some(DiffFileStatus::Modified),
                expected_hunk_count: 1,
                expected_additions: 1,
                expected_deletions: 1,
                min_source_lines: 2,
                expected_language: Some(""),
            },
            DiffCase {
                name: "pure added file infers go language from extension",
                file: ReviewFile {
                    path: "new.go".to_string(),
                    change_type: pb::FileChangeType::Added,
                    after_content: "package main\n".to_string(),
                    ..Default::default()
                },
                expected_status: Some(DiffFileStatus::Added),
                expected_hunk_count: 1,
                expected_additions: 1,
                expected_deletions: 0,
                min_source_lines: 1,
                expected_language: Some("go"),
            },
            DiffCase {
                name: "pure deleted file",
                file: ReviewFile {
                    path: "old.go".to_string(),
                    change_type: pb::FileChangeType::Deleted,
                    before_content: "package old\n".to_string(),
                    ..Default::default()
                },
                expected_status: Some(DiffFileStatus::Deleted),
                expected_hunk_count: 1,
                expected_additions: 0,
                expected_deletions: 1,
                min_source_lines: 1,
                expected_language: Some("go"),
            },
            DiffCase {
                name: "empty added file preserves Added status",
                file: ReviewFile {
                    path: ".gitkeep".to_string(),
                    change_type: pb::FileChangeType::Added,
                    ..Default::default()
                },
                expected_status: Some(DiffFileStatus::Added),
                expected_hunk_count: 0,
                expected_additions: 0,
                expected_deletions: 0,
                min_source_lines: 0,
                expected_language: Some(""),
            },
            DiffCase {
                name: "empty deleted file preserves Deleted status",
                file: ReviewFile {
                    path: ".obsolete".to_string(),
                    change_type: pb::FileChangeType::Deleted,
                    ..Default::default()
                },
                expected_status: Some(DiffFileStatus::Deleted),
                expected_hunk_count: 0,
                expected_additions: 0,
                expected_deletions: 0,
                min_source_lines: 0,
                expected_language: Some(""),
            },
            DiffCase {
                name: "unchanged renamed file preserves Renamed status, old_path, and full lines",
                file: ReviewFile {
                    path: "new_name.rs".to_string(),
                    old_path: "old_name.rs".to_string(),
                    change_type: pb::FileChangeType::Renamed,
                    language: "rust".to_string(),
                    before_content: "pub fn a() {}\npub fn b() {}\n".to_string(),
                    after_content: "pub fn a() {}\npub fn b() {}\n".to_string(),
                    ..Default::default()
                },
                expected_status: Some(DiffFileStatus::Renamed),
                expected_hunk_count: 0,
                expected_additions: 0,
                expected_deletions: 0,
                min_source_lines: 2,
                expected_language: Some("rust"),
            },
            DiffCase {
                name: "unified_diff fallback when full contents are absent",
                file: ReviewFile {
                    path: "patch.rs".to_string(),
                    change_type: pb::FileChangeType::Modified,
                    language: "rust".to_string(),
                    unified_diff: "--- a/patch.rs\n+++ b/patch.rs\n@@ -1,1 +1,1 @@\n-a\n+b\n"
                        .to_string(),
                    ..Default::default()
                },
                expected_status: Some(DiffFileStatus::Modified),
                expected_hunk_count: 1,
                expected_additions: 1,
                expected_deletions: 1,
                min_source_lines: 2,
                expected_language: Some("rust"),
            },
            DiffCase {
                name: "context file renders unchanged even when before_content is empty",
                file: ReviewFile {
                    path: "src/ctx.rs".to_string(),
                    change_type: pb::FileChangeType::Context,
                    language: "rust".to_string(),
                    before_content: String::new(),
                    after_content: "pub fn shared() {}\n".to_string(),
                    ..Default::default()
                },
                expected_status: Some(DiffFileStatus::Unchanged),
                expected_hunk_count: 0,
                expected_additions: 0,
                expected_deletions: 0,
                min_source_lines: 1,
                expected_language: Some("rust"),
            },
            DiffCase {
                name: "invalid fallback patch returns None",
                file: ReviewFile {
                    path: "broken.rs".to_string(),
                    change_type: pb::FileChangeType::Modified,
                    unified_diff: "not a valid diff".to_string(),
                    ..Default::default()
                },
                expected_status: None,
                expected_hunk_count: 0,
                expected_additions: 0,
                expected_deletions: 0,
                min_source_lines: 0,
                expected_language: None,
            },
        ];

        for case in cases {
            let built = build_diff_from_review(&case.file);
            assert_eq!(
                built.hunk_count, case.expected_hunk_count,
                "case '{}' hunk_count",
                case.name
            );
            match case.expected_status {
                None => assert!(built.file.is_none(), "case '{}' expected None", case.name),
                Some(status) => {
                    let df = built
                        .file
                        .unwrap_or_else(|| panic!("case '{}' expected DiffDocument", case.name));
                    assert_eq!(df.status(), status, "case '{}' status", case.name);
                    assert_eq!(
                        df.additions(),
                        case.expected_additions,
                        "case '{}' additions",
                        case.name
                    );
                    assert_eq!(
                        df.deletions(),
                        case.expected_deletions,
                        "case '{}' deletions",
                        case.name
                    );
                    assert!(
                        df.source_lines().count() >= case.min_source_lines,
                        "case '{}' source line count",
                        case.name
                    );
                    if let Some(lang) = case.expected_language {
                        assert_eq!(
                            df.language().as_ref(),
                            lang,
                            "case '{}' language",
                            case.name
                        );
                    }
                }
            }
        }

        let cmp_unchanged = CompareFileResult {
            path: "same.rs".to_string(),
            language: "rust".to_string(),
            after_content: "fn ok() {}\n".to_string(),
            before_content: "fn ok() {}\n".to_string(),
            unchanged: true,
            ..Default::default()
        };
        let cmp_built = build_diff_from_compare(&cmp_unchanged);
        assert_eq!(cmp_built.hunk_count, 0);
        let cmp_df = cmp_built.file.expect("compare unchanged");
        assert_eq!(cmp_df.status(), DiffFileStatus::Unchanged);
        assert_eq!(cmp_df.source_lines().count(), 1);
    }

    #[test]
    fn inline_word_diff_marks_changed_tokens_on_utf8_boundaries() {
        let doc = DiffDocument::from_snapshots(
            "src/app.rs",
            None,
            DiffFileStatus::Modified,
            "rust",
            "let greeting = \"Привет мир\";\n",
            "let greeting = \"Привет Rust\";\n",
        );
        let lines = &doc.segments()[0].lines;
        assert_eq!(lines.len(), 2);
        let del = &lines[0];
        let add = &lines[1];
        assert_eq!(del.kind, DiffLineKind::Deleted);
        assert_eq!(add.kind, DiffLineKind::Added);
        assert_eq!(del.emphasis_ranges.len(), 1);
        assert_eq!(add.emphasis_ranges.len(), 1);
        let del_span = del.emphasis_ranges[0];
        let add_span = add.emphasis_ranges[0];
        assert_eq!(&del.text.as_ref()[del_span.start..del_span.end], "мир");
        assert_eq!(&add.text.as_ref()[add_span.start..add_span.end], "Rust");
    }

    #[test]
    fn inline_word_diff_avoids_noise_on_go_begin_func_hunk() {
        let before = "\
\ttag, err := s.DB.Exec(ctx, \"UPDATE cards SET archived = true WHERE group_id = $1 AND id = $2 AND NOT archived\",
\t\tgroupID, cardID)
\tif err != nil {
\t\tserverError(w, r, me.Id, err)
\t\treturn
\t}
\tif tag.RowsAffected() != 1 {
";
        let after = "\
\terr := pgx.BeginFunc(ctx, s.DB, func(tx pgx.Tx) error {
\t\tvar exists int
\t\tif err := tx.QueryRow(ctx, \"SELECT 1 FROM cards WHERE group_id = $1 AND id = $2 AND NOT archived FOR UPDATE\",
\t\t\tgroupID, cardID).Scan(&exists); err != nil {
\t\t\treturn err
\t\t}
\t\tif _, err := tx.Exec(ctx, \"UPDATE cards SET archived = true WHERE group_id = $1 AND id = $2 AND NOT archived\",
\t\t\tgroupID, cardID); err != nil {
\t\t\treturn err
\t\t}
\t\treturn nil
\t})
";
        let doc = DiffDocument::from_snapshots(
            "backend/internal/api/cards.go",
            None,
            DiffFileStatus::Modified,
            "go",
            before,
            after,
        );
        let lines = &doc.segments()[0].lines;
        let del_lines: Vec<&DiffLine> = lines
            .iter()
            .filter(|l| l.kind == DiffLineKind::Deleted)
            .collect();
        let add_lines: Vec<&DiffLine> = lines
            .iter()
            .filter(|l| l.kind == DiffLineKind::Added)
            .collect();
        assert_eq!(del_lines.len(), 7);
        assert_eq!(add_lines.len(), 12);

        for (idx, line) in del_lines.iter().enumerate() {
            assert!(
                line.emphasis_ranges.is_empty(),
                "deleted line {idx} ({:?}) should not have word-diff emphasis: {:?}",
                line.text,
                line.emphasis_ranges
            );
        }
        for (idx, line) in add_lines.iter().enumerate() {
            assert!(
                line.emphasis_ranges.is_empty(),
                "added line {idx} ({:?}) should not have word-diff emphasis: {:?}",
                line.text,
                line.emphasis_ranges
            );
        }
    }

    #[test]
    fn inline_word_diff_pairing_rules_table() {
        struct Case {
            name: &'static str,
            before: &'static str,
            after: &'static str,
            expected_del_spans: &'static [&'static [&'static str]],
            expected_add_spans: &'static [&'static [&'static str]],
        }

        let cases = [
            Case {
                name: "surgical parameter addition highlights only new parameter",
                before: "init(api: any APIProtocol) {\n",
                after: "init(api: any APIProtocol, defaults: UserDefaults) {\n",
                expected_del_spans: &[&[]],
                expected_add_spans: &[&[", defaults: UserDefaults"]],
            },
            Case {
                name: "equal-size two-line edit pairs positionally",
                before: "let count = computeTotalItems(alpha, beta)\nlet limit = resolvePageLimit(first, second)\n",
                after: "let count = computeTotalItems(alpha, gamma)\nlet limit = resolvePageLimit(first, third)\n",
                expected_del_spans: &[&["beta"], &["second"]],
                expected_add_spans: &[&["gamma"], &["third"]],
            },
            Case {
                name: "unequal structural rewrite yields zero emphasis spans",
                before: "let a = fetchValue(item)\nreturn a\n",
                after: "let raw = fetchValue(item)\nif raw == 0 {\n    return 0\n}\n",
                expected_del_spans: &[&[], &[]],
                expected_add_spans: &[&[], &[], &[], &[]],
            },
            Case {
                name: "equal-size block above four lines yields zero emphasis spans",
                before: "let line1 = keep(a1)\nlet line2 = keep(a2)\nlet line3 = keep(a3)\nlet line4 = keep(a4)\nlet line5 = keep(a5)\n",
                after: "let line1 = keep(b1)\nlet line2 = keep(b2)\nlet line3 = keep(b3)\nlet line4 = keep(b4)\nlet line5 = keep(b5)\n",
                expected_del_spans: &[&[], &[], &[], &[], &[]],
                expected_add_spans: &[&[], &[], &[], &[], &[]],
            },
            Case {
                name: "choppy single-line edit with three disjoint spans yields zero emphasis spans",
                before: "fn configure(alpha: Alpha, beta: Beta, gamma: Gamma, delta: Delta, epsilon: Epsilon) {}\n",
                after: "fn configure(alpha: AltA, beta: Beta, gamma: AltG, delta: Delta, epsilon: AltE) {}\n",
                expected_del_spans: &[&[]],
                expected_add_spans: &[&[]],
            },
        ];

        for case in cases {
            let doc = DiffDocument::from_snapshots(
                "src/sample.rs",
                None,
                DiffFileStatus::Modified,
                "rust",
                case.before,
                case.after,
            );
            let lines = &doc.segments()[0].lines;
            let got_del: Vec<Vec<&str>> = lines
                .iter()
                .filter(|l| l.kind == DiffLineKind::Deleted)
                .map(|l| {
                    l.emphasis_ranges
                        .iter()
                        .map(|s| &l.text.as_ref()[s.start..s.end])
                        .collect()
                })
                .collect();
            let got_add: Vec<Vec<&str>> = lines
                .iter()
                .filter(|l| l.kind == DiffLineKind::Added)
                .map(|l| {
                    l.emphasis_ranges
                        .iter()
                        .map(|s| &l.text.as_ref()[s.start..s.end])
                        .collect()
                })
                .collect();
            assert_eq!(
                got_del, case.expected_del_spans,
                "case '{}' deleted",
                case.name
            );
            assert_eq!(
                got_add, case.expected_add_spans,
                "case '{}' added",
                case.name
            );
        }
    }

    #[test]
    fn inline_word_diff_skips_indentation_only_changes() {
        let doc = DiffDocument::from_snapshots(
            "src/indent.rs",
            None,
            DiffFileStatus::Modified,
            "rust",
            "}\n",
            "    }\n",
        );
        let lines = &doc.segments()[0].lines;
        assert_eq!(lines.len(), 2);
        assert!(lines[0].emphasis_ranges.is_empty());
        assert!(lines[1].emphasis_ranges.is_empty());
    }

    #[test]
    fn language_normalization_table() {
        struct LangCase {
            explicit: &'static str,
            path: &'static str,
            expected: &'static str,
        }

        let cases = [
            LangCase {
                explicit: "shell",
                path: "deploy.sh",
                expected: "bash",
            },
            LangCase {
                explicit: "golang",
                path: "main.go",
                expected: "go",
            },
            LangCase {
                explicit: "typescript",
                path: "src/App.tsx",
                expected: "tsx",
            },
            LangCase {
                explicit: "",
                path: "src/App.tsx",
                expected: "tsx",
            },
            LangCase {
                explicit: "",
                path: "styles/main.scss",
                expected: "css",
            },
            LangCase {
                explicit: "",
                path: "docs/guide.mdx",
                expected: "markdown",
            },
            LangCase {
                explicit: "MDX",
                path: "docs/guide.mdx",
                expected: "markdown",
            },
            LangCase {
                explicit: "",
                path: "Makefile",
                expected: "make",
            },
            LangCase {
                explicit: "",
                path: "proto/service.proto",
                expected: "proto",
            },
        ];

        for case in cases {
            assert_eq!(
                normalize_language(case.explicit, case.path).as_ref(),
                case.expected
            );
        }
    }

    #[test]
    fn tutorial_diff_full_excerpt_and_snippet_table() {
        let modified = TutorialFile {
            id: 1,
            tutorial_id: "tut_1".to_string(),
            step_index: 1,
            path: "src/lib.rs".to_string(),
            change_type: pb::FileChangeType::Modified,
            language: "rust".to_string(),
            before_content: "fn a() {}\nfn b() {}\nfn c() {}\nfn d() {}\n".to_string(),
            after_content: "fn a() {}\nfn b2() {}\nfn c() {}\nfn d() {}\n".to_string(),
            ..Default::default()
        };
        let deleted = TutorialFile {
            id: 2,
            tutorial_id: "tut_1".to_string(),
            step_index: 1,
            path: "src/old.rs".to_string(),
            change_type: pb::FileChangeType::Deleted,
            language: "rust".to_string(),
            before_content: "line1\nline2\nline3\n".to_string(),
            ..Default::default()
        };
        let empty = TutorialFile {
            id: 3,
            tutorial_id: "tut_1".to_string(),
            step_index: 0,
            path: ".gitkeep".to_string(),
            change_type: pb::FileChangeType::Added,
            ..Default::default()
        };

        let diff_built = build_diff_from_tutorial(&modified);
        assert_eq!(diff_built.hunk_count, 1);
        let diff_df = diff_built.file.expect("tutorial diff");
        assert_eq!(diff_df.status(), DiffFileStatus::Modified);
        assert_eq!(diff_df.language().as_ref(), "rust");

        struct ExcerptCase<'a> {
            name: &'a str,
            file: &'a TutorialFile,
            start: i32,
            end: i32,
            want_line_numbers: &'a [usize],
            want_empty: bool,
        }
        let excerpt_cases = [
            ExcerptCase {
                name: "modified inclusive middle slice preserves 1-based numbers",
                file: &modified,
                start: 2,
                end: 3,
                want_line_numbers: &[2, 3],
                want_empty: false,
            },
            ExcerptCase {
                name: "deleted file slice uses before_content",
                file: &deleted,
                start: 2,
                end: 3,
                want_line_numbers: &[2, 3],
                want_empty: false,
            },
            ExcerptCase {
                name: "zero bounds defaults to full range",
                file: &deleted,
                start: 0,
                end: 0,
                want_line_numbers: &[1, 2, 3],
                want_empty: false,
            },
            ExcerptCase {
                name: "out-of-range start clamps cleanly to final line",
                file: &deleted,
                start: 99,
                end: 120,
                want_line_numbers: &[3],
                want_empty: false,
            },
            ExcerptCase {
                name: "empty file returns None for excerpt",
                file: &empty,
                start: 1,
                end: 5,
                want_line_numbers: &[],
                want_empty: true,
            },
        ];
        for case in excerpt_cases {
            let got = build_excerpt_file_for_tutorial(case.file, case.start, case.end);
            if case.want_empty {
                assert!(got.is_none(), "case '{}'", case.name);
            } else {
                let df = got.unwrap_or_else(|| panic!("case '{}' expected excerpt", case.name));
                assert_eq!(
                    df.status(),
                    DiffFileStatus::Unchanged,
                    "case '{}'",
                    case.name
                );
                let line_nums: Vec<usize> =
                    df.source_lines().map(|line| line.position.line()).collect();
                assert_eq!(line_nums, case.want_line_numbers, "case '{}'", case.name);
            }
        }

        let full_deleted = build_full_file_for_tutorial(&deleted).expect("full deleted");
        assert_eq!(full_deleted.source_lines().count(), 3);
        let full_empty = build_full_file_for_tutorial(&empty).expect("full empty");
        assert_eq!(full_empty.source_lines().count(), 0);

        struct SnippetCase<'a> {
            name: &'a str,
            file: &'a TutorialFile,
            side: pb::CommentSide,
            start: i32,
            end: i32,
            want: &'a str,
        }
        let snippet_cases = [
            SnippetCase {
                name: "before side reads before_content",
                file: &modified,
                side: pb::CommentSide::Before,
                start: 2,
                end: 2,
                want: "fn b() {}",
            },
            SnippetCase {
                name: "after side reads after_content range",
                file: &modified,
                side: pb::CommentSide::After,
                start: 2,
                end: 3,
                want: "fn b2() {}\nfn c() {}",
            },
            SnippetCase {
                name: "file side on deleted uses before_content",
                file: &deleted,
                side: pb::CommentSide::File,
                start: 1,
                end: 2,
                want: "line1\nline2",
            },
            SnippetCase {
                name: "non-positive start returns empty snippet",
                file: &modified,
                side: pb::CommentSide::File,
                start: 0,
                end: 2,
                want: "",
            },
        ];
        for case in snippet_cases {
            let got = extract_tutorial_code_snippet(case.file, case.side, case.start, case.end);
            assert_eq!(got, case.want, "case '{}'", case.name);
        }
    }
}
