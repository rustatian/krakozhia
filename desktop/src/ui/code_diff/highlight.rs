use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::{Arc, Mutex, OnceLock};

use gpui::{HighlightStyle, SharedString};
use gpui_component::highlighter::{HighlightTheme, LanguageRegistry};
use tree_sitter::{Parser, Query, QueryCursor, StreamingIterator as _};

use crate::state::BoundedLru;

use super::model::{DiffDocument, DiffFileStatus, DiffLineKind, DiffSide};

const HIGHLIGHT_CACHE_CAPACITY: usize = 128;

/// Single-line syntax highlight byte span with resolved GPUI style and capture specificity.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HighlightSpan {
    pub start: usize,
    pub end: usize,
    pub style: HighlightStyle,
    specificity: u8,
    order: u32,
}

enum SideHighlights {
    Empty,
    Dense(Vec<Vec<HighlightSpan>>),
    Sparse(HashMap<usize, Vec<HighlightSpan>>),
}

impl SideHighlights {
    fn get(&self, line_1based: usize) -> &[HighlightSpan] {
        if line_1based == 0 {
            return &[];
        }
        match self {
            Self::Empty => &[],
            Self::Dense(lines) => lines.get(line_1based - 1).map_or(&[], Vec::as_slice),
            Self::Sparse(map) => map.get(&line_1based).map_or(&[], Vec::as_slice),
        }
    }
}

pub type HighlightRun = (Range<usize>, HighlightStyle);

enum SyntaxLineRuns {
    Empty,
    Original(Vec<HighlightRun>),
    Modified(Vec<HighlightRun>),
    Shared(Vec<HighlightRun>),
    Split {
        original: Vec<HighlightRun>,
        modified: Vec<HighlightRun>,
    },
}

/// Cached `tree-sitter` syntax highlight runs for a `DiffDocument`.
///
/// Word-diff emphasis fills are painted separately by `WordDiffText` so translucent
/// rounded pills blend cleanly over row, hover, selection, and decoration colors.
#[derive(Default)]
pub struct HighlightedDocument {
    syntax_lines: Vec<Vec<SyntaxLineRuns>>,
}

impl HighlightedDocument {
    /// Returns syntax-only highlight runs for `(side, segment_ix, line_ix)`.
    pub fn syntax_line_runs(
        &self,
        side: DiffSide,
        segment_ix: usize,
        line_ix: usize,
    ) -> Option<&[HighlightRun]> {
        let entry = self.syntax_lines.get(segment_ix)?.get(line_ix)?;
        Some(match (entry, side) {
            (SyntaxLineRuns::Empty, _) => &[],
            (SyntaxLineRuns::Original(v), DiffSide::Original) => v.as_slice(),
            (SyntaxLineRuns::Original(_), DiffSide::Modified) => &[],
            (SyntaxLineRuns::Modified(v), DiffSide::Modified) => v.as_slice(),
            (SyntaxLineRuns::Modified(_), DiffSide::Original) => &[],
            (SyntaxLineRuns::Shared(v), _) => v.as_slice(),
            (SyntaxLineRuns::Split { original, .. }, DiffSide::Original) => original.as_slice(),
            (SyntaxLineRuns::Split { modified, .. }, DiffSide::Modified) => modified.as_slice(),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct HighlightCacheKey {
    pub doc_id: u64,
    pub dark: bool,
}

struct CompiledLanguage {
    grammar: tree_sitter::Language,
    query: Query,
}

fn compiled_language(lang: &str) -> Option<Arc<CompiledLanguage>> {
    if lang.is_empty() {
        return None;
    }
    static QUERY_CACHE: OnceLock<Mutex<HashMap<SharedString, Option<Arc<CompiledLanguage>>>>> =
        OnceLock::new();
    let cache = QUERY_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let key = SharedString::from(lang.to_string());
    {
        let guard = cache.lock().unwrap_or_else(|poison| poison.into_inner());
        if let Some(found) = guard.get(&key) {
            return found.clone();
        }
    }

    let compiled = LanguageRegistry::singleton()
        .language(lang)
        .and_then(|cfg| {
            let grammar = cfg.language?;
            let query = Query::new(&grammar, cfg.highlights.as_ref()).ok()?;
            Some(Arc::new(CompiledLanguage { grammar, query }))
        });

    let mut guard = cache.lock().unwrap_or_else(|poison| poison.into_inner());
    guard.insert(key, compiled.clone());
    compiled
}

/// Returns whether `lang` maps to a compiled `tree-sitter` grammar and highlight query.
pub(super) fn is_language_supported(lang: &str) -> bool {
    compiled_language(lang).is_some()
}

/// Assigns capture specificity so semantic captures win over catch-all patterns on the same node.
fn capture_specificity(name: &str) -> u8 {
    match name {
        "comment.doc" | "comment_doc" => 4,
        "variable" | "variable.member" | "embedded" | "primary" | "string" | "punctuation" => 1,
        "property"
        | "constructor"
        | "type"
        | "type.builtin"
        | "variable.builtin"
        | "variable.special"
        | "variable.parameter"
        | "punctuation.bracket"
        | "punctuation.delimiter" => 2,
        _ => 3,
    }
}

struct LineByteBounds {
    start: usize,
    content_end: usize,
}

fn compute_line_bounds(source: &str) -> Vec<LineByteBounds> {
    let mut out = Vec::new();
    let mut offset = 0usize;
    for raw in imara_diff::sources::lines(source) {
        let end = offset + raw.len();
        let no_lf = raw.strip_suffix('\n').unwrap_or(raw);
        let trimmed_len = no_lf.strip_suffix('\r').unwrap_or(no_lf).len();
        out.push(LineByteBounds {
            start: offset,
            content_end: offset + trimmed_len,
        });
        offset = end;
    }
    out
}

/// Highlights a full source string with `tree-sitter`, slicing captures into per-line spans.
pub(super) fn highlight_source_lines(
    lang: &str,
    source: &str,
    theme: &HighlightTheme,
) -> Vec<Vec<HighlightSpan>> {
    if source.is_empty() {
        return Vec::new();
    }
    let Some(compiled) = compiled_language(lang) else {
        return Vec::new();
    };
    let mut parser = Parser::new();
    if parser.set_language(&compiled.grammar).is_err() {
        return Vec::new();
    }
    let Some(tree) = parser.parse(source, None) else {
        return Vec::new();
    };

    let line_bounds = compute_line_bounds(source);
    if line_bounds.is_empty() {
        return Vec::new();
    }
    let mut per_line: Vec<Vec<HighlightSpan>> = vec![Vec::new(); line_bounds.len()];
    let names = compiled.query.capture_names();
    let mut cursor = QueryCursor::new();
    let mut captures = cursor.captures(&compiled.query, tree.root_node(), source.as_bytes());
    let mut order: u32 = 0;

    while let Some((m, capture_ix)) = captures.next() {
        let Some(capture) = m.captures().get(*capture_ix) else {
            continue;
        };
        let Some(&name) = names.get(capture.index as usize) else {
            continue;
        };
        let Some(style) = theme.style(name) else {
            continue;
        };
        let range = capture.node.byte_range();
        if range.start >= range.end || range.end > source.len() {
            continue;
        }
        let specificity = capture_specificity(name);
        let capture_order = order;
        order = order.saturating_add(1);

        let first_line = line_bounds
            .partition_point(|b| b.start <= range.start)
            .saturating_sub(1);
        let mut line_ix = first_line;
        while line_ix < line_bounds.len() {
            let bounds = &line_bounds[line_ix];
            if bounds.start >= range.end {
                break;
            }
            let seg_start = range.start.max(bounds.start);
            let seg_end = range.end.min(bounds.content_end);
            if seg_start < seg_end {
                per_line[line_ix].push(HighlightSpan {
                    start: seg_start - bounds.start,
                    end: seg_end - bounds.start,
                    style,
                    specificity,
                    order: capture_order,
                });
            }
            line_ix += 1;
        }
    }

    per_line
}

fn highlight_fallback_side(
    doc: &DiffDocument,
    side: DiffSide,
    theme: &HighlightTheme,
) -> SideHighlights {
    let mut map: HashMap<usize, Vec<HighlightSpan>> = HashMap::new();
    let mut snippet = String::new();
    let mut line_numbers = Vec::new();
    for seg in doc.segments() {
        for line in &seg.lines {
            let line_no = match side {
                DiffSide::Original => line.old_line,
                DiffSide::Modified => line.new_line,
            };
            if let Some(num) = line_no {
                line_numbers.push(num);
                snippet.push_str(line.text.as_ref());
                snippet.push('\n');
            }
        }
    }
    if snippet.is_empty() {
        return SideHighlights::Empty;
    }
    let parsed = highlight_source_lines(doc.language().as_ref(), &snippet, theme);
    for (num, spans) in line_numbers.into_iter().zip(parsed) {
        if !spans.is_empty() {
            map.insert(num, spans);
        }
    }
    if map.is_empty() {
        SideHighlights::Empty
    } else {
        SideHighlights::Sparse(map)
    }
}

fn precompute_syntax_lines(
    doc: &DiffDocument,
    original: &SideHighlights,
    modified: &SideHighlights,
    same_sides: bool,
) -> Vec<Vec<SyntaxLineRuns>> {
    doc.segments()
        .iter()
        .map(|seg| {
            seg.lines
                .iter()
                .map(|line| match line.kind {
                    DiffLineKind::Deleted => {
                        let runs = resolve_syntax_runs(
                            line.text.as_ref(),
                            line.old_line.map(|n| original.get(n)).unwrap_or(&[]),
                        );
                        if runs.is_empty() {
                            SyntaxLineRuns::Empty
                        } else {
                            SyntaxLineRuns::Original(runs)
                        }
                    }
                    DiffLineKind::Added => {
                        let runs = resolve_syntax_runs(
                            line.text.as_ref(),
                            line.new_line.map(|n| modified.get(n)).unwrap_or(&[]),
                        );
                        if runs.is_empty() {
                            SyntaxLineRuns::Empty
                        } else {
                            SyntaxLineRuns::Modified(runs)
                        }
                    }
                    DiffLineKind::Context if same_sides => {
                        let runs = resolve_syntax_runs(
                            line.text.as_ref(),
                            line.new_line
                                .or(line.old_line)
                                .map(|n| modified.get(n))
                                .unwrap_or(&[]),
                        );
                        if runs.is_empty() {
                            SyntaxLineRuns::Empty
                        } else {
                            SyntaxLineRuns::Shared(runs)
                        }
                    }
                    DiffLineKind::Context => {
                        let orig_runs = resolve_syntax_runs(
                            line.text.as_ref(),
                            line.old_line.map(|n| original.get(n)).unwrap_or(&[]),
                        );
                        let mod_runs = resolve_syntax_runs(
                            line.text.as_ref(),
                            line.new_line.map(|n| modified.get(n)).unwrap_or(&[]),
                        );
                        if orig_runs == mod_runs {
                            if orig_runs.is_empty() {
                                SyntaxLineRuns::Empty
                            } else {
                                SyntaxLineRuns::Shared(orig_runs)
                            }
                        } else {
                            SyntaxLineRuns::Split {
                                original: orig_runs,
                                modified: mod_runs,
                            }
                        }
                    }
                })
                .collect()
        })
        .collect()
}

/// Computes full-file `tree-sitter` syntax highlights for `doc` against `theme`.
pub(super) fn highlight_document_sync(
    doc: &DiffDocument,
    theme: &HighlightTheme,
) -> HighlightedDocument {
    let lang = doc.language().as_ref();
    if lang.is_empty() || compiled_language(lang).is_none() {
        return HighlightedDocument::default();
    }

    let same_sides = doc.before_source().is_none()
        && doc.after_source().is_some()
        && doc.status() != DiffFileStatus::Added;

    let original = if let Some(before) = doc.before_source() {
        SideHighlights::Dense(highlight_source_lines(lang, before.as_ref(), theme))
    } else if doc.after_source().is_none() {
        highlight_fallback_side(doc, DiffSide::Original, theme)
    } else {
        SideHighlights::Empty
    };

    let modified = if let Some(after) = doc.after_source() {
        SideHighlights::Dense(highlight_source_lines(lang, after.as_ref(), theme))
    } else if doc.before_source().is_none() {
        highlight_fallback_side(doc, DiffSide::Modified, theme)
    } else {
        SideHighlights::Empty
    };

    let syntax_lines = precompute_syntax_lines(doc, &original, &modified, same_sides);
    HighlightedDocument { syntax_lines }
}

struct HighlightCacheState {
    entries: BoundedLru<HighlightCacheKey, Arc<HighlightedDocument>>,
    in_flight: HashSet<HighlightCacheKey>,
}

impl HighlightCacheState {
    fn new(capacity: usize) -> Self {
        Self {
            entries: BoundedLru::new(capacity),
            in_flight: HashSet::new(),
        }
    }
}

fn global_highlight_cache() -> &'static Mutex<HighlightCacheState> {
    static CACHE: OnceLock<Mutex<HighlightCacheState>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HighlightCacheState::new(HIGHLIGHT_CACHE_CAPACITY)))
}

/// RAII guard that releases an `in_flight` highlight claim if the background task is cancelled or panics.
pub(super) struct InFlightGuard {
    key: HighlightCacheKey,
    armed: bool,
}

impl InFlightGuard {
    pub(super) fn key(&self) -> HighlightCacheKey {
        self.key
    }
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        if self.armed {
            let mut guard = global_highlight_cache()
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            guard.in_flight.remove(&self.key);
        }
    }
}

pub(super) enum HighlightLookup {
    Hit(Arc<HighlightedDocument>),
    InFlight,
    StartBackground(InFlightGuard),
}

pub(super) fn lookup_or_claim_highlight(key: HighlightCacheKey) -> HighlightLookup {
    let mut guard = global_highlight_cache()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    if let Some(hit) = guard.entries.get(&key) {
        return HighlightLookup::Hit(Arc::clone(hit));
    }
    if guard.in_flight.contains(&key) {
        return HighlightLookup::InFlight;
    }
    guard.in_flight.insert(key);
    HighlightLookup::StartBackground(InFlightGuard { key, armed: true })
}

pub(super) fn finish_background_highlight(
    mut in_flight: InFlightGuard,
    doc: Arc<HighlightedDocument>,
) {
    let key = in_flight.key();
    in_flight.armed = false;
    let mut guard = global_highlight_cache()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    guard.in_flight.remove(&key);
    guard.entries.insert(key, doc);
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum SweepEventKind {
    SyntaxEnd,
    SyntaxStart,
}

#[derive(Clone, Copy)]
struct SweepEvent {
    offset: usize,
    kind: SweepEventKind,
    index: usize,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct SpanPriority {
    inv_len: Reverse<usize>,
    specificity: u8,
    inv_order: Reverse<u32>,
}

fn span_priority(span: &HighlightSpan) -> SpanPriority {
    SpanPriority {
        inv_len: Reverse(span.end.saturating_sub(span.start)),
        specificity: span.specificity,
        inv_order: Reverse(span.order),
    }
}

/// Resolves overlapping syntax highlight captures in `O(S log S)` with no background colors.
fn resolve_syntax_runs(text: &str, syntax: &[HighlightSpan]) -> Vec<HighlightRun> {
    if text.is_empty() || syntax.is_empty() {
        return Vec::new();
    }
    let len = text.len();
    let mut events = Vec::with_capacity(syntax.len() * 2);

    for (idx, span) in syntax.iter().enumerate() {
        let s = span.start.min(len);
        let e = span.end.min(len);
        if s < e && text.is_char_boundary(s) && text.is_char_boundary(e) {
            events.push(SweepEvent {
                offset: s,
                kind: SweepEventKind::SyntaxStart,
                index: idx,
            });
            events.push(SweepEvent {
                offset: e,
                kind: SweepEventKind::SyntaxEnd,
                index: idx,
            });
        }
    }
    if events.len() < 2 {
        return Vec::new();
    }
    events.sort_unstable_by_key(|ev| (ev.offset, ev.kind));

    let mut active_syntax: Vec<usize> = Vec::new();
    let mut runs: Vec<HighlightRun> = Vec::new();
    let mut pos = 0usize;
    let mut cursor = 0usize;

    while cursor < events.len() {
        let next_offset = events[cursor].offset;
        if next_offset > pos && !active_syntax.is_empty() {
            let mut style = HighlightStyle::default();
            if let Some(&best_idx) = active_syntax
                .iter()
                .max_by_key(|&&ix| span_priority(&syntax[ix]))
            {
                let chosen = &syntax[best_idx].style;
                style.color = chosen.color;
                style.font_weight = chosen.font_weight;
                style.font_style = chosen.font_style;
                style.underline = chosen.underline;
            }
            if let Some((prev_range, prev_style)) = runs.last_mut()
                && prev_range.end == pos
                && *prev_style == style
            {
                prev_range.end = next_offset;
            } else {
                runs.push((pos..next_offset, style));
            }
        }

        while cursor < events.len() && events[cursor].offset == next_offset {
            let ev = events[cursor];
            match ev.kind {
                SweepEventKind::SyntaxStart => active_syntax.push(ev.index),
                SweepEventKind::SyntaxEnd => {
                    if let Some(p) = active_syntax.iter().position(|&ix| ix == ev.index) {
                        active_syntax.swap_remove(p);
                    }
                }
            }
            cursor += 1;
        }
        pos = next_offset;
    }

    runs
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::code_diff::model::DiffFileStatus;
    use gpui::Hsla;

    fn resolved_color_for_token(
        lang: &str,
        source: &str,
        line_1based: usize,
        token: &str,
        theme: &HighlightTheme,
    ) -> Option<Hsla> {
        let lines = highlight_source_lines(lang, source, theme);
        let line_text = source.lines().nth(line_1based - 1)?;
        let token_start = line_text.find(token)?;
        let token_end = token_start + token.len();
        let runs = resolve_syntax_runs(line_text, &lines[line_1based - 1]);
        runs.into_iter()
            .find(|(range, _)| range.start <= token_start && range.end >= token_end)
            .and_then(|(_, style)| style.color)
    }

    #[test]
    fn tree_sitter_capture_precedence_preserves_go_rust_and_json_tokens() {
        let theme = HighlightTheme::default_dark();
        let fn_color = theme.style("function").and_then(|s| s.color);
        let const_color = theme.style("constant").and_then(|s| s.color);
        let kw_color = theme.style("keyword").and_then(|s| s.color);
        let prop_color = theme.style("property").and_then(|s| s.color);
        let str_color = theme.style("string").and_then(|s| s.color);

        // Go function declarations and method calls must resolve to `function`, not `variable`.
        let go_src = "package main\n\nfunc foo() {\n\tm.Bar()\n}\n";
        assert_eq!(
            resolved_color_for_token("go", go_src, 3, "foo", &theme),
            fn_color,
            "Go function declaration should highlight as function"
        );
        assert_eq!(
            resolved_color_for_token("go", go_src, 4, "Bar", &theme),
            fn_color,
            "Go method call should highlight as function"
        );

        // Rust constants, `use self`, and method calls must resolve to their specific colors.
        let rust_src = "use self::foo;\nconst MAX_SIZE: usize = 10;\nfn run() { foo.bar(); }\n";
        assert_eq!(
            resolved_color_for_token("rust", rust_src, 1, "self", &theme),
            kw_color,
            "Rust `use self::foo` should highlight `self` as keyword"
        );
        assert_eq!(
            resolved_color_for_token("rust", rust_src, 2, "MAX_SIZE", &theme),
            const_color,
            "Rust constant should highlight as constant"
        );
        assert_eq!(
            resolved_color_for_token("rust", rust_src, 3, "bar", &theme),
            fn_color,
            "Rust method call should highlight as function"
        );

        // JSON object keys must highlight as `property`, while string values stay `string`.
        let json_src = "{\"key\": \"value\"}\n";
        assert_eq!(
            resolved_color_for_token("json", json_src, 1, "\"key\"", &theme),
            prop_color,
            "JSON object key should highlight as property"
        );
        assert_eq!(
            resolved_color_for_token("json", json_src, 1, "\"value\"", &theme),
            str_color,
            "JSON string value should highlight as string"
        );
    }

    #[test]
    fn tree_sitter_highlights_rust_with_syntax_only_utf8_runs() {
        let theme = HighlightTheme::default_dark();
        let src = "fn greet() {\n    let msg = \"Привет мир\";\n}\n";
        let doc = DiffDocument::from_snapshots(
            "src/greet.rs",
            None,
            DiffFileStatus::Modified,
            "rust",
            src,
            "fn greet() {\n    let msg = \"Привет Rust\";\n}\n",
        );

        let highlighted = highlight_document_sync(&doc, &theme);
        let line1 = highlighted
            .syntax_line_runs(DiffSide::Modified, 0, 0)
            .expect("line 1 runs");
        assert!(!line1.is_empty());

        let mod_line2_text = "    let msg = \"Привет Rust\";";
        let mod_lines = highlight_source_lines(
            "rust",
            "fn greet() {\n    let msg = \"Привет Rust\";\n}\n",
            &theme,
        );
        let runs = resolve_syntax_runs(mod_line2_text, &mod_lines[1]);
        assert!(!runs.is_empty());
        for (idx, (range, style)) in runs.iter().enumerate() {
            assert!(range.start < range.end);
            assert!(mod_line2_text.is_char_boundary(range.start));
            assert!(mod_line2_text.is_char_boundary(range.end));
            assert!(
                style.background_color.is_none(),
                "syntax runs must not bake opaque word-diff backgrounds"
            );
            if idx > 0 {
                assert!(runs[idx - 1].0.end <= range.start);
            }
        }

        let added_line_ix = doc.segments()[0]
            .lines
            .iter()
            .position(|l| l.kind == DiffLineKind::Added)
            .expect("added line");
        assert_eq!(
            highlighted.syntax_line_runs(DiffSide::Modified, 0, added_line_ix),
            Some(runs.as_slice())
        );
    }

    #[test]
    fn added_file_and_split_context_keep_per_side_highlights() {
        let theme = HighlightTheme::default_dark();
        let added = DiffDocument::from_snapshots(
            "src/new.rs",
            None,
            DiffFileStatus::Added,
            "rust",
            "",
            "fn created() {}\n",
        );
        let hl = highlight_document_sync(&added, &theme);
        assert!(
            !hl.syntax_line_runs(DiffSide::Modified, 0, 0)
                .expect("added modified line runs")
                .is_empty()
        );
        assert!(
            hl.syntax_line_runs(DiffSide::Original, 0, 0)
                .expect("added original line runs")
                .is_empty()
        );

        let comment_diff = DiffDocument::from_snapshots(
            "src/comment.rs",
            None,
            DiffFileStatus::Modified,
            "rust",
            "fn a() {}\nlet x = 1;\n",
            "/* unclosed\nfn a() {}\nlet x = 1;\n",
        );
        let comment_hl = highlight_document_sync(&comment_diff, &theme);
        let ctx_line_ix = comment_diff.segments()[0]
            .lines
            .iter()
            .position(|l| l.kind == DiffLineKind::Context && l.text.as_ref() == "fn a() {}")
            .expect("context line");
        let orig_runs = comment_hl
            .syntax_line_runs(DiffSide::Original, 0, ctx_line_ix)
            .expect("original context runs");
        let mod_runs = comment_hl
            .syntax_line_runs(DiffSide::Modified, 0, ctx_line_ix)
            .expect("modified context runs");
        assert!(!orig_runs.is_empty());
        assert_ne!(
            orig_runs, mod_runs,
            "split context line must keep distinct original and modified syntax runs"
        );

        let renamed = DiffDocument::from_snapshots(
            "src/new_name.rs",
            Some("src/old_name.rs".to_string()),
            DiffFileStatus::Renamed,
            "rust",
            "fn moved() -> usize { 42 }\n",
            "fn moved() -> usize { 42 }\n",
        );
        let renamed_hl = highlight_document_sync(&renamed, &theme);
        let renamed_orig = renamed_hl
            .syntax_line_runs(DiffSide::Original, 0, 0)
            .expect("renamed original runs");
        let renamed_mod = renamed_hl
            .syntax_line_runs(DiffSide::Modified, 0, 0)
            .expect("renamed modified runs");
        assert!(!renamed_orig.is_empty());
        assert_eq!(renamed_orig, renamed_mod);

        let unchanged =
            DiffDocument::unchanged("src/same.rs", "rust", "fn same() -> bool { true }\n");
        let unchanged_hl = highlight_document_sync(&unchanged, &theme);
        let unchanged_orig = unchanged_hl
            .syntax_line_runs(DiffSide::Original, 0, 0)
            .expect("unchanged original runs");
        let unchanged_mod = unchanged_hl
            .syntax_line_runs(DiffSide::Modified, 0, 0)
            .expect("unchanged modified runs");
        assert!(!unchanged_orig.is_empty());
        assert_eq!(unchanged_orig, unchanged_mod);
    }

    #[test]
    fn in_flight_guard_releases_claim_on_drop_and_separates_modes() {
        let key_dark = HighlightCacheKey {
            doc_id: u64::MAX - 11,
            dark: true,
        };
        let key_light = HighlightCacheKey {
            doc_id: u64::MAX - 11,
            dark: false,
        };
        let guard_dark = match lookup_or_claim_highlight(key_dark) {
            HighlightLookup::StartBackground(g) => g,
            _ => panic!("expected StartBackground for dark"),
        };
        assert!(matches!(
            lookup_or_claim_highlight(key_dark),
            HighlightLookup::InFlight
        ));
        assert!(matches!(
            lookup_or_claim_highlight(key_light),
            HighlightLookup::StartBackground(_)
        ));
        // Dropping guard_dark without finishing must clear in_flight so callers are not stuck.
        drop(guard_dark);
        assert!(matches!(
            lookup_or_claim_highlight(key_dark),
            HighlightLookup::StartBackground(_)
        ));
    }
}
