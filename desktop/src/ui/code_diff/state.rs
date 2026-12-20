use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::hash::{Hash as _, Hasher as _};
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    App, Context, FocusHandle, Focusable, ListAlignment, ListOffset, ListState, MouseMoveEvent,
    Pixels, ScrollHandle, SharedString, WeakEntity, point, px,
};
use gpui_component::highlighter::HighlightTheme;
use gpui_component::{ActiveTheme as _, ThemeMode};
use unicode_width::UnicodeWidthChar;

use super::highlight::{
    HighlightCacheKey, HighlightLookup, HighlightedDocument, finish_background_highlight,
    highlight_document_sync, is_language_supported, lookup_or_claim_highlight,
};
use super::model::{
    DiffDocument, DiffLine, DiffLineKind, DiffLinePosition, DiffLineRange, DiffMode, DiffRowAnchor,
    DiffSide, DiffTopAnchor,
};

pub(super) const LINE_HEIGHT_PX: f32 = 22.0;
const LIST_OVERDRAW_PX: f32 = 240.0;
const EAGER_HIGHLIGHT_DOCS: usize = 4;
const MIN_FOLD_LINES: usize = 3;
const MONO_CHAR_WIDTH_PX: f32 = 8.4;
const UNIFIED_CHROME_WIDTH_PX: f32 = 160.0;
const TEXT_PAD_ESTIMATE_PX: f32 = 28.0;

pub(super) const SPLIT_RATIO_DEFAULT: f32 = 0.5;
pub(super) const SPLIT_RATIO_MIN: f32 = 0.2;
pub(super) const SPLIT_RATIO_MAX: f32 = 0.8;

#[derive(Debug, Clone, Copy)]
pub(super) struct SplitRatioDrag {
    pub start_x: Pixels,
    pub start_ratio: f32,
    pub viewport_w: f32,
    pub min_ratio: f32,
    pub max_ratio: f32,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct SplitTextWidths {
    pub left: f32,
    pub right: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct FoldKey {
    pub doc_id: u64,
    pub segment_ix: usize,
    pub start_line_ix: usize,
}

#[derive(Debug, Clone)]
pub(super) enum DisplayRow {
    FileHeader {
        file_ix: usize,
    },
    HunkHeader {
        file_ix: usize,
        segment_ix: usize,
        header: SharedString,
    },
    Fold {
        file_ix: usize,
        segment_ix: usize,
        start_line_ix: usize,
        end_line_ix: usize,
        hidden_count: usize,
    },
    UnifiedLine {
        file_ix: usize,
        segment_ix: usize,
        line_ix: usize,
    },
    SplitLine {
        file_ix: usize,
        segment_ix: usize,
        left_line_ix: Option<usize>,
        right_line_ix: Option<usize>,
    },
}

#[derive(Default)]
struct RowWidths {
    max_line_chars: usize,
    max_left_chars: usize,
    max_right_chars: usize,
}

struct RowIndex {
    rows: Vec<DisplayRow>,
    file_header_rows: Vec<usize>,
    change_rows: Vec<usize>,
    widths: RowWidths,
}

#[derive(Default)]
struct AnnotationTracking {
    fingerprint: u64,
    annotated_rows: Vec<usize>,
}

#[derive(Default, Clone, Copy)]
struct UnifiedMarkerCache {
    valid: bool,
    files_hash: u64,
    marker_hash: u64,
    max_markers: usize,
}

struct MatchedFold {
    row_ix: usize,
    key: FoldKey,
}

fn hash_file_doc_ids(files: &[DiffDocument]) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    files.len().hash(&mut hasher);
    for doc in files {
        doc.doc_id().hash(&mut hasher);
    }
    hasher.finish()
}

/// Entity owning structured diff documents, virtualized row layout, folding, selection, and scrolling.
pub struct DiffState {
    files: Vec<DiffDocument>,
    files_doc_hash: u64,
    mode: DiffMode,
    context_lines: Option<usize>,
    collapsed_files: HashSet<SharedString>,
    expanded_folds: HashSet<FoldKey>,
    selected_lines: Option<DiffLineRange>,
    selection_anchor: Option<DiffLinePosition>,
    rows: Vec<DisplayRow>,
    file_header_rows: Vec<usize>,
    change_rows: Vec<usize>,
    max_line_chars: usize,
    max_left_chars: usize,
    max_right_chars: usize,
    split_ratio: f32,
    resizing_split: Option<SplitRatioDrag>,
    active_change_row: Option<usize>,
    hinted_width: Option<Pixels>,
    list_state: ListState,
    horizontal_scroll: ScrollHandle,
    left_scroll: ScrollHandle,
    right_scroll: ScrollHandle,
    focus_handle: FocusHandle,
    annotation_tracking: RefCell<AnnotationTracking>,
    unified_marker_cache: Cell<UnifiedMarkerCache>,
    user_scroll_generation: Rc<Cell<u64>>,
}

impl Focusable for DiffState {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl DiffState {
    /// Creates a new `DiffState` in Unified mode with `Some(3)` default context lines.
    pub fn new(files: Vec<DiffDocument>, cx: &mut Context<Self>) -> Self {
        let files_doc_hash = hash_file_doc_ids(&files);
        let user_scroll_generation: Rc<Cell<u64>> = Rc::new(Cell::new(0));
        let list_state = ListState::new(0, ListAlignment::Top, px(LIST_OVERDRAW_PX));
        let scroll_gen_for_handler = Rc::clone(&user_scroll_generation);
        list_state.set_scroll_handler(move |_, _, _| {
            scroll_gen_for_handler.set(scroll_gen_for_handler.get().wrapping_add(1));
        });
        let mut state = Self {
            files,
            files_doc_hash,
            mode: DiffMode::Unified,
            context_lines: Some(3),
            collapsed_files: HashSet::new(),
            expanded_folds: HashSet::new(),
            selected_lines: None,
            selection_anchor: None,
            rows: Vec::new(),
            file_header_rows: Vec::new(),
            change_rows: Vec::new(),
            max_line_chars: 0,
            max_left_chars: 0,
            max_right_chars: 0,
            split_ratio: SPLIT_RATIO_DEFAULT,
            resizing_split: None,
            active_change_row: None,
            hinted_width: None,
            list_state,
            horizontal_scroll: ScrollHandle::new(),
            left_scroll: ScrollHandle::new(),
            right_scroll: ScrollHandle::new(),
            focus_handle: cx.focus_handle(),
            annotation_tracking: RefCell::new(AnnotationTracking::default()),
            unified_marker_cache: Cell::new(UnifiedMarkerCache::default()),
            user_scroll_generation,
        };
        state.rebuild_rows(true);
        state.prefetch_initial_highlights(cx);
        state
    }

    /// Monotonic counter incremented on user vertical scroll, scrollbar, collapse, or fold actions.
    pub fn user_scroll_generation(&self) -> u64 {
        self.user_scroll_generation.get()
    }

    pub fn viewport_bounds(&self) -> gpui::Bounds<Pixels> {
        self.list_state.viewport_bounds()
    }

    pub(super) fn user_scroll_generation_cell(&self) -> Rc<Cell<u64>> {
        Rc::clone(&self.user_scroll_generation)
    }

    fn bump_user_scroll_generation(&self) {
        self.user_scroll_generation
            .set(self.user_scroll_generation.get().wrapping_add(1));
    }

    pub fn files(&self) -> &[DiffDocument] {
        &self.files
    }

    pub fn mode(&self) -> DiffMode {
        self.mode
    }

    pub fn context_lines(&self) -> Option<usize> {
        self.context_lines
    }

    pub fn selected_lines(&self) -> Option<DiffLineRange> {
        self.selected_lines.clone()
    }

    pub fn set_selected_lines(&mut self, range: Option<DiffLineRange>, cx: &mut Context<Self>) {
        self.selected_lines = range.clone();
        self.selection_anchor =
            range.map(|r| DiffLinePosition::new(r.path().clone(), r.side(), r.start()));
        cx.notify();
    }

    /// Replaces the active document list while preserving fold/collapse state and cached syntax highlights.
    pub fn set_files(&mut self, files: Vec<DiffDocument>, cx: &mut Context<Self>) {
        let live_paths: HashSet<SharedString> = files.iter().map(|f| f.path().clone()).collect();
        let live_ids: HashSet<u64> = files.iter().map(DiffDocument::doc_id).collect();
        let is_incremental =
            !self.files.is_empty() && self.files.iter().all(|f| live_ids.contains(&f.doc_id()));
        self.collapsed_files.retain(|p| live_paths.contains(p));
        self.expanded_folds.retain(|k| live_ids.contains(&k.doc_id));
        self.files = files;
        self.files_doc_hash = hash_file_doc_ids(&self.files);
        self.unified_marker_cache.set(UnifiedMarkerCache::default());
        self.selected_lines = None;
        self.selection_anchor = None;
        self.active_change_row = None;
        if !is_incremental {
            self.resizing_split = None;
            self.horizontal_scroll.set_offset(point(px(0.), px(0.)));
            self.left_scroll.set_offset(point(px(0.), px(0.)));
            self.right_scroll.set_offset(point(px(0.), px(0.)));
        }
        self.rebuild_rows(true);
        self.prefetch_initial_highlights(cx);
        cx.notify();
    }

    pub fn set_mode(&mut self, mode: DiffMode, cx: &mut Context<Self>) {
        if self.mode == mode {
            return;
        }
        let anchor = self.top_visible_anchor();
        self.mode = mode;
        self.resizing_split = None;
        self.horizontal_scroll.set_offset(point(px(0.), px(0.)));
        self.left_scroll.set_offset(point(px(0.), px(0.)));
        self.right_scroll.set_offset(point(px(0.), px(0.)));
        self.rebuild_rows(true);
        if let Some(a) = anchor {
            self.apply_top_anchor(&a, false);
        }
        cx.notify();
    }

    pub(super) fn cached_unified_markers(&self, marker_hash: u64) -> Option<usize> {
        let cached = self.unified_marker_cache.get();
        (cached.valid
            && cached.files_hash == self.files_doc_hash
            && cached.marker_hash == marker_hash)
            .then_some(cached.max_markers)
    }

    pub(super) fn store_cached_unified_markers(&self, marker_hash: u64, max_markers: usize) {
        self.unified_marker_cache.set(UnifiedMarkerCache {
            valid: true,
            files_hash: self.files_doc_hash,
            marker_hash,
            max_markers,
        });
    }

    pub fn set_context_lines(&mut self, context_lines: Option<usize>, cx: &mut Context<Self>) {
        if self.context_lines == context_lines {
            return;
        }
        let anchor = self.top_visible_anchor();
        self.context_lines = context_lines;
        self.rebuild_rows(true);
        if let Some(a) = anchor {
            self.apply_top_anchor(&a, false);
        }
        cx.notify();
    }

    /// Returns whether `pos` exists anywhere in the active documents (even if currently folded).
    pub fn has_line(&self, pos: &DiffLinePosition) -> bool {
        self.files.iter().any(|doc| doc.has_line(pos))
    }

    /// Returns whether `anchor` maps to a document, segment, or line in the active documents.
    pub fn has_anchor(&self, anchor: &DiffRowAnchor) -> bool {
        match anchor {
            DiffRowAnchor::FileHeader { path } => self.files.iter().any(|d| d.path() == path),
            DiffRowAnchor::HunkHeader { path, segment_ix } => self
                .files
                .iter()
                .find(|d| d.path() == path)
                .is_some_and(|d| {
                    d.segments()
                        .get(*segment_ix)
                        .is_some_and(|s| s.header.is_some())
                }),
            DiffRowAnchor::Fold { first_line } | DiffRowAnchor::Line(first_line) => {
                self.has_line(first_line)
            }
        }
    }

    /// Returns the topmost visible row identity paired with its own pixel offset.
    pub fn top_visible_anchor(&self) -> Option<DiffTopAnchor> {
        if self.rows.is_empty() {
            return None;
        }
        let scroll_top = self.list_state.logical_scroll_top();
        let row_ix = scroll_top.item_ix.min(self.rows.len() - 1);
        let row = &self.rows[row_ix];
        let anchor = match row {
            DisplayRow::FileHeader { file_ix } => DiffRowAnchor::FileHeader {
                path: self.files.get(*file_ix)?.path().clone(),
            },
            DisplayRow::HunkHeader {
                file_ix,
                segment_ix,
                ..
            } => DiffRowAnchor::HunkHeader {
                path: self.files.get(*file_ix)?.path().clone(),
                segment_ix: *segment_ix,
            },
            DisplayRow::Fold {
                file_ix,
                segment_ix,
                start_line_ix,
                ..
            } => {
                let doc = self.files.get(*file_ix)?;
                let first = doc.segments().get(*segment_ix)?.lines.get(*start_line_ix);
                let first_line = first.and_then(|line| {
                    line.new_line
                        .map(|n| DiffLinePosition::new(doc.path().clone(), DiffSide::Modified, n))
                        .or_else(|| {
                            line.old_line.map(|n| {
                                DiffLinePosition::new(doc.path().clone(), DiffSide::Original, n)
                            })
                        })
                });
                match first_line {
                    Some(first_line) => DiffRowAnchor::Fold { first_line },
                    None => DiffRowAnchor::FileHeader {
                        path: doc.path().clone(),
                    },
                }
            }
            DisplayRow::UnifiedLine { .. } | DisplayRow::SplitLine { .. } => {
                let pos = self
                    .row_position(row, DiffSide::Modified)
                    .or_else(|| self.row_position(row, DiffSide::Original))?;
                DiffRowAnchor::Line(pos)
            }
        };
        Some(DiffTopAnchor {
            anchor,
            offset_in_item: scroll_top.offset_in_item,
            mode: self.mode,
        })
    }

    fn apply_top_anchor(&mut self, anchor: &DiffTopAnchor, expand_if_hidden: bool) -> bool {
        let scroll_to_header = |state: &mut Self, file_ix: usize| -> bool {
            let Some(&hdr_ix) = state.file_header_rows.get(file_ix) else {
                return false;
            };
            state.list_state.scroll_to(ListOffset {
                item_ix: hdr_ix,
                offset_in_item: px(0.),
            });
            true
        };
        match &anchor.anchor {
            DiffRowAnchor::FileHeader { path } => {
                let Some(file_ix) = self.files.iter().position(|f| f.path() == path) else {
                    return false;
                };
                let Some(&hdr_ix) = self.file_header_rows.get(file_ix) else {
                    return false;
                };
                self.list_state.scroll_to(ListOffset {
                    item_ix: hdr_ix,
                    offset_in_item: anchor.offset_in_item,
                });
                true
            }
            DiffRowAnchor::HunkHeader { path, segment_ix } => {
                let Some(file_ix) = self.files.iter().position(|f| f.path() == path) else {
                    return false;
                };
                if !self.files[file_ix]
                    .segments()
                    .get(*segment_ix)
                    .is_some_and(|s| s.header.is_some())
                {
                    return false;
                }
                if expand_if_hidden && self.collapsed_files.remove(path) {
                    self.splice_file_body(file_ix);
                }
                if let Some(row_ix) = self.rows.iter().position(|r| {
                    matches!(
                        r,
                        DisplayRow::HunkHeader {
                            file_ix: f_ix,
                            segment_ix: s_ix,
                            ..
                        } if *f_ix == file_ix && *s_ix == *segment_ix
                    )
                }) {
                    self.list_state.scroll_to(ListOffset {
                        item_ix: row_ix,
                        offset_in_item: anchor.offset_in_item,
                    });
                    true
                } else {
                    scroll_to_header(self, file_ix)
                }
            }
            DiffRowAnchor::Fold { first_line } => {
                let Some(file_ix) = self
                    .files
                    .iter()
                    .position(|f| f.path() == first_line.path())
                else {
                    return false;
                };
                if !self.files[file_ix].has_line(first_line) {
                    return false;
                }
                if expand_if_hidden && self.collapsed_files.remove(first_line.path()) {
                    self.splice_file_body(file_ix);
                }
                if let Some(row_ix) = self
                    .find_fold_containing(file_ix, first_line)
                    .map(|m| m.row_ix)
                {
                    self.list_state.scroll_to(ListOffset {
                        item_ix: row_ix,
                        offset_in_item: anchor.offset_in_item,
                    });
                    true
                } else if let Some(row_ix) = self.find_row_for_position(first_line) {
                    self.list_state.scroll_to(ListOffset {
                        item_ix: row_ix,
                        offset_in_item: px(0.),
                    });
                    true
                } else {
                    scroll_to_header(self, file_ix)
                }
            }
            DiffRowAnchor::Line(pos) => {
                if !self.has_line(pos) {
                    return false;
                }
                let file_ix = if expand_if_hidden {
                    self.ensure_line_visible(pos)
                } else {
                    self.files.iter().position(|f| f.path() == pos.path())
                };
                let Some(file_ix) = file_ix else {
                    return false;
                };
                if let Some(row_ix) = self.find_row_for_position(pos) {
                    // Split pairs deleted/original annotations with modified lines, so reset row pixel offset when modes differ.
                    let offset_in_item = if anchor.mode == self.mode {
                        anchor.offset_in_item
                    } else {
                        px(0.)
                    };
                    self.list_state.scroll_to(ListOffset {
                        item_ix: row_ix,
                        offset_in_item,
                    });
                    true
                } else if !expand_if_hidden
                    && let Some(row_ix) = self.find_fold_containing(file_ix, pos).map(|m| m.row_ix)
                {
                    self.list_state.scroll_to(ListOffset {
                        item_ix: row_ix,
                        offset_in_item: px(0.),
                    });
                    true
                } else {
                    scroll_to_header(self, file_ix)
                }
            }
        }
    }

    /// Restores a previously captured row anchor, optionally expanding collapsed files or folds.
    pub fn restore_top_anchor(
        &mut self,
        anchor: &DiffTopAnchor,
        expand_if_hidden: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let applied = self.apply_top_anchor(anchor, expand_if_hidden);
        if applied {
            self.active_change_row = None;
            cx.notify();
        }
        applied
    }

    fn ensure_line_visible(&mut self, pos: &DiffLinePosition) -> Option<usize> {
        let file_ix = self.files.iter().position(|f| f.path() == pos.path())?;
        if self.collapsed_files.remove(pos.path()) {
            self.splice_file_body(file_ix);
        }
        if let Some(matched) = self.find_fold_containing(file_ix, pos) {
            self.expand_fold_internal(matched.key);
        }
        Some(file_ix)
    }

    /// Expands collapsed files or folds containing `pos` and scrolls `pos` into view with two lines of lead context.
    pub fn scroll_to_line(&mut self, pos: DiffLinePosition, cx: &mut Context<Self>) {
        let Some(file_ix) = self.ensure_line_visible(&pos) else {
            return;
        };
        if let Some(row_ix) = self.find_row_for_position(&pos) {
            self.list_state.scroll_to(ListOffset {
                item_ix: row_ix.saturating_sub(2),
                offset_in_item: px(0.),
            });
        } else if let Some(&hdr_ix) = self.file_header_rows.get(file_ix) {
            self.list_state.scroll_to(ListOffset {
                item_ix: hdr_ix,
                offset_in_item: px(0.),
            });
        }
        cx.notify();
    }

    pub fn scroll_top(&self) -> ListOffset {
        self.list_state.logical_scroll_top()
    }

    pub fn restore_scroll_top(&mut self, offset: ListOffset, cx: &mut Context<Self>) {
        if self.rows.is_empty() {
            return;
        }
        let item_ix = offset.item_ix.min(self.rows.len() - 1);
        self.list_state.scroll_to(ListOffset {
            item_ix,
            offset_in_item: offset.offset_in_item,
        });
        cx.notify();
    }

    /// Scrolls directly to the header of the document matching `path`.
    pub fn scroll_to_file(&mut self, path: &str, cx: &mut Context<Self>) {
        let Some(file_ix) = self.files.iter().position(|f| f.path().as_ref() == path) else {
            return;
        };
        if let Some(&hdr_ix) = self.file_header_rows.get(file_ix) {
            self.list_state.scroll_to(ListOffset {
                item_ix: hdr_ix,
                offset_in_item: px(0.),
            });
            cx.notify();
        }
    }

    fn current_change_cursor(&self) -> usize {
        if let Some(active) = self.active_change_row
            && self.list_state.bounds_for_item(active).is_some()
        {
            return active;
        }
        self.list_state.logical_scroll_top().item_ix
    }

    /// Scrolls to the next change block across all loaded files (wrapping around at the end).
    pub fn next_change(&mut self, cx: &mut Context<Self>) {
        if self.change_rows.is_empty() {
            return;
        }
        let cursor = self.current_change_cursor();
        let next = self
            .change_rows
            .iter()
            .copied()
            .find(|&ix| ix > cursor)
            .unwrap_or(self.change_rows[0]);
        self.active_change_row = Some(next);
        self.list_state.scroll_to(ListOffset {
            item_ix: next.saturating_sub(2),
            offset_in_item: px(0.),
        });
        cx.notify();
    }

    /// Scrolls to the previous change block across all loaded files (wrapping around at the start).
    pub fn previous_change(&mut self, cx: &mut Context<Self>) {
        if self.change_rows.is_empty() {
            return;
        }
        let cursor = self.current_change_cursor();
        let prev = self
            .change_rows
            .iter()
            .rev()
            .copied()
            .find(|&ix| ix < cursor)
            .unwrap_or(*self.change_rows.last().expect("non-empty change_rows"));
        self.active_change_row = Some(prev);
        self.list_state.scroll_to(ListOffset {
            item_ix: prev.saturating_sub(2),
            offset_in_item: px(0.),
        });
        cx.notify();
    }

    /// Extracts plain newline-joined text for the active line selection (`Cmd+C` copy).
    pub fn selected_text(&self) -> String {
        let Some(range) = &self.selected_lines else {
            return String::new();
        };
        if range.side() != range.end_side() {
            return String::new();
        }
        let Some(doc) = self.files.iter().find(|f| f.path() == range.path()) else {
            return String::new();
        };
        let mut out = Vec::new();
        for seg in doc.segments() {
            for line in &seg.lines {
                let line_no = match range.side() {
                    DiffSide::Original => line.old_line,
                    DiffSide::Modified => line.new_line,
                };
                if let Some(num) = line_no
                    && num >= range.start()
                    && num <= range.end()
                {
                    out.push(line.text.as_ref());
                }
            }
        }
        out.join("\n")
    }

    pub(super) fn rows(&self) -> &[DisplayRow] {
        &self.rows
    }

    pub(super) fn list_state(&self) -> ListState {
        self.list_state.clone()
    }

    pub(super) fn horizontal_scroll(&self) -> ScrollHandle {
        self.horizontal_scroll.clone()
    }

    pub(super) fn left_scroll(&self) -> ScrollHandle {
        self.left_scroll.clone()
    }

    pub(super) fn right_scroll(&self) -> ScrollHandle {
        self.right_scroll.clone()
    }

    pub(super) fn split_ratio(&self) -> f32 {
        self.split_ratio
    }

    pub(super) fn set_split_ratio(&mut self, ratio: f32, cx: &mut Context<Self>) {
        let clamped = ratio.clamp(SPLIT_RATIO_MIN, SPLIT_RATIO_MAX);
        if (clamped - self.split_ratio).abs() > 0.001 {
            self.split_ratio = clamped;
            cx.notify();
        }
    }

    pub(crate) fn is_resizing_split(&self) -> bool {
        self.resizing_split.is_some()
    }

    pub(crate) fn begin_split_resize(
        &mut self,
        start_x: Pixels,
        viewport_w: f32,
        min_ratio: f32,
        max_ratio: f32,
        cx: &mut Context<Self>,
    ) {
        let min_ratio = min_ratio.clamp(SPLIT_RATIO_MIN, 0.5);
        let max_ratio = max_ratio.clamp(0.5, SPLIT_RATIO_MAX);
        self.resizing_split = Some(SplitRatioDrag {
            start_x,
            start_ratio: self.split_ratio.clamp(min_ratio, max_ratio),
            viewport_w,
            min_ratio,
            max_ratio,
        });
        cx.notify();
    }

    pub(super) fn update_split_resize(&mut self, ev: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some(drag) = self.resizing_split else {
            return;
        };
        if !ev.dragging() {
            self.resizing_split = None;
            cx.notify();
            return;
        }
        let denom = (drag.viewport_w - 1.0).max(1.0);
        let delta_ratio = f32::from(ev.position.x - drag.start_x) / denom;
        let next = (drag.start_ratio + delta_ratio).clamp(drag.min_ratio, drag.max_ratio);
        if (next - self.split_ratio).abs() > 0.001 {
            self.split_ratio = next;
            cx.notify();
        }
    }

    pub(crate) fn end_split_resize(&mut self, cx: &mut Context<Self>) {
        if self.resizing_split.take().is_some() {
            cx.notify();
        }
    }

    /// Estimates minimum horizontal content width in pixels so long lines scroll cleanly when unwrapped in Unified mode.
    pub(super) fn estimated_content_width(&self) -> Pixels {
        let text_w = self.max_line_chars as f32 * MONO_CHAR_WIDTH_PX + TEXT_PAD_ESTIMATE_PX;
        px(UNIFIED_CHROME_WIDTH_PX + text_w)
    }

    /// Estimates horizontal text widths for the left and right panes in Split mode.
    pub(super) fn estimated_split_text_widths(&self) -> SplitTextWidths {
        SplitTextWidths {
            left: self.max_left_chars as f32 * MONO_CHAR_WIDTH_PX + TEXT_PAD_ESTIMATE_PX,
            right: self.max_right_chars as f32 * MONO_CHAR_WIDTH_PX + TEXT_PAD_ESTIMATE_PX,
        }
    }

    pub(super) fn is_file_collapsed(&self, path: &SharedString) -> bool {
        self.collapsed_files.contains(path)
    }

    pub(super) fn toggle_file_collapsed(&mut self, file_ix: usize, cx: &mut Context<Self>) {
        let Some(path) = self.files.get(file_ix).map(|f| f.path().clone()) else {
            return;
        };
        if !self.collapsed_files.remove(&path) {
            self.collapsed_files.insert(path);
        }
        self.splice_file_body(file_ix);
        self.bump_user_scroll_generation();
        cx.notify();
    }

    pub(super) fn expand_fold(&mut self, key: FoldKey, cx: &mut Context<Self>) {
        if self.expand_fold_internal(key) {
            self.bump_user_scroll_generation();
            cx.notify();
        }
    }

    pub(super) fn select_line_click(
        &mut self,
        pos: DiffLinePosition,
        shift_held: bool,
        cx: &mut Context<Self>,
    ) -> DiffLineRange {
        let range = if shift_held
            && let Some(anchor) = &self.selection_anchor
            && anchor.path() == pos.path()
            && anchor.side() == pos.side()
        {
            DiffLineRange::new(pos.path().clone(), pos.side(), anchor.line(), pos.line())
        } else {
            self.selection_anchor = Some(pos.clone());
            DiffLineRange::new(pos.path().clone(), pos.side(), pos.line(), pos.line())
        };
        self.selected_lines = Some(range.clone());
        cx.notify();
        range
    }

    pub(super) fn range_for_add_button(&self, pos: DiffLinePosition) -> DiffLineRange {
        if let Some(sel) = &self.selected_lines
            && sel.path() == pos.path()
            && sel.side() == pos.side()
            && sel.end_side() == pos.side()
            && pos.line() >= sel.start()
            && pos.line() <= sel.end()
        {
            return sel.clone();
        }
        DiffLineRange::new(pos.path().clone(), pos.side(), pos.line(), pos.line())
    }

    pub(super) fn is_line_selected(
        &self,
        path: &SharedString,
        side: DiffSide,
        line: usize,
    ) -> bool {
        self.selected_lines.as_ref().is_some_and(|sel| {
            sel.path() == path
                && sel.side() == side
                && sel.end_side() == side
                && line >= sel.start()
                && line <= sel.end()
        })
    }

    /// Returns the last synced annotation fingerprint so callers skip scanning rows when unchanged.
    pub(super) fn annotation_fingerprint(&self) -> u64 {
        self.annotation_tracking.borrow().fingerprint
    }

    /// Remeasures only the rows whose attached annotations changed, preserving cached measurements elsewhere.
    pub(super) fn sync_annotations(&self, fingerprint: u64, annotated_rows: Vec<usize>) {
        let mut tracking = self.annotation_tracking.borrow_mut();
        if tracking.fingerprint == fingerprint {
            return;
        }
        let row_count = self.list_state.item_count();
        let mut dirty: Vec<usize> = tracking
            .annotated_rows
            .iter()
            .chain(annotated_rows.iter())
            .copied()
            .filter(|&ix| ix < row_count)
            .collect();
        dirty.sort_unstable();
        dirty.dedup();
        for ix in dirty {
            self.list_state.remeasure_items(ix..ix + 1);
        }
        tracking.fingerprint = fingerprint;
        tracking.annotated_rows = annotated_rows;
    }

    pub(super) fn find_row_for_position(&self, pos: &DiffLinePosition) -> Option<usize> {
        let target = pos.line();
        for (row_ix, row) in self.rows.iter().enumerate() {
            match row {
                DisplayRow::UnifiedLine {
                    file_ix,
                    segment_ix,
                    line_ix,
                } => {
                    let doc = &self.files[*file_ix];
                    if doc.path() != pos.path() {
                        continue;
                    }
                    let line = &doc.segments()[*segment_ix].lines[*line_ix];
                    let matched = match pos.side() {
                        DiffSide::Original => line.old_line == Some(target),
                        DiffSide::Modified => line.new_line == Some(target),
                    };
                    if matched {
                        return Some(row_ix);
                    }
                }
                DisplayRow::SplitLine {
                    file_ix,
                    segment_ix,
                    left_line_ix,
                    right_line_ix,
                } => {
                    let doc = &self.files[*file_ix];
                    if doc.path() != pos.path() {
                        continue;
                    }
                    let seg = &doc.segments()[*segment_ix];
                    let matched = match pos.side() {
                        DiffSide::Original => {
                            left_line_ix.is_some_and(|i| seg.lines[i].old_line == Some(target))
                        }
                        DiffSide::Modified => {
                            right_line_ix.is_some_and(|i| seg.lines[i].new_line == Some(target))
                        }
                    };
                    if matched {
                        return Some(row_ix);
                    }
                }
                _ => {}
            }
        }
        None
    }

    pub(super) fn file_header_row(&self, path: &SharedString) -> Option<usize> {
        let file_ix = self.files.iter().position(|f| f.path() == path)?;
        self.file_header_rows.get(file_ix).copied()
    }

    pub(super) fn ensure_highlighted(
        doc: &DiffDocument,
        mode: ThemeMode,
        theme: Arc<HighlightTheme>,
        entity: WeakEntity<Self>,
        cx: &mut App,
    ) -> Option<Arc<HighlightedDocument>> {
        if !is_language_supported(doc.language().as_ref()) {
            return None;
        }
        let key = HighlightCacheKey {
            doc_id: doc.doc_id(),
            dark: mode == ThemeMode::Dark,
        };
        match lookup_or_claim_highlight(key) {
            HighlightLookup::Hit(hit) => Some(hit),
            HighlightLookup::InFlight => None,
            HighlightLookup::StartBackground(in_flight_guard) => {
                let doc_clone = doc.clone();
                let executor = cx.background_executor().clone();
                cx.spawn(async move |cx| {
                    let highlighted = executor
                        .spawn(async move { Arc::new(highlight_document_sync(&doc_clone, &theme)) })
                        .await;
                    finish_background_highlight(in_flight_guard, highlighted);
                    let _ = entity.update(cx, |_, cx| {
                        cx.notify();
                    });
                })
                .detach();
                None
            }
        }
    }

    fn prefetch_initial_highlights(&self, cx: &mut Context<Self>) {
        let mode = cx.theme().mode;
        let theme = Arc::clone(&cx.theme().highlight_theme);
        let entity = cx.entity().downgrade();
        for doc in self.files.iter().take(EAGER_HIGHLIGHT_DOCS) {
            let _ = Self::ensure_highlighted(doc, mode, Arc::clone(&theme), entity.clone(), cx);
        }
    }

    fn row_position(&self, row: &DisplayRow, side: DiffSide) -> Option<DiffLinePosition> {
        match row {
            DisplayRow::UnifiedLine {
                file_ix,
                segment_ix,
                line_ix,
            } => {
                let doc = self.files.get(*file_ix)?;
                let line = doc.segments().get(*segment_ix)?.lines.get(*line_ix)?;
                let num = match side {
                    DiffSide::Original => line.old_line?,
                    DiffSide::Modified => line.new_line?,
                };
                Some(DiffLinePosition::new(doc.path().clone(), side, num))
            }
            DisplayRow::SplitLine {
                file_ix,
                segment_ix,
                left_line_ix,
                right_line_ix,
            } => {
                let doc = self.files.get(*file_ix)?;
                let seg = doc.segments().get(*segment_ix)?;
                let line_ix = match side {
                    DiffSide::Original => (*left_line_ix)?,
                    DiffSide::Modified => (*right_line_ix)?,
                };
                let line = seg.lines.get(line_ix)?;
                let num = match side {
                    DiffSide::Original => line.old_line?,
                    DiffSide::Modified => line.new_line?,
                };
                Some(DiffLinePosition::new(doc.path().clone(), side, num))
            }
            _ => None,
        }
    }

    fn find_fold_containing(&self, file_ix: usize, pos: &DiffLinePosition) -> Option<MatchedFold> {
        let doc = self.files.get(file_ix)?;
        let target = pos.line();
        for (row_ix, row) in self.rows.iter().enumerate() {
            if let DisplayRow::Fold {
                file_ix: f_ix,
                segment_ix,
                start_line_ix,
                end_line_ix,
                ..
            } = row
                && *f_ix == file_ix
            {
                let lines = &doc.segments()[*segment_ix].lines[*start_line_ix..*end_line_ix];
                let hit = lines.iter().any(|l| match pos.side() {
                    DiffSide::Original => l.old_line == Some(target),
                    DiffSide::Modified => l.new_line == Some(target),
                });
                if hit {
                    return Some(MatchedFold {
                        row_ix,
                        key: FoldKey {
                            doc_id: doc.doc_id(),
                            segment_ix: *segment_ix,
                            start_line_ix: *start_line_ix,
                        },
                    });
                }
            }
        }
        None
    }

    fn splice_file_body(&mut self, file_ix: usize) {
        let Some(&old_hdr_ix) = self.file_header_rows.get(file_ix) else {
            self.rebuild_rows(false);
            return;
        };
        let old_body_start = old_hdr_ix + 1;
        let old_body_end = self
            .file_header_rows
            .get(file_ix + 1)
            .copied()
            .unwrap_or(self.rows.len());

        let index = build_row_index(
            &self.files,
            self.mode,
            self.context_lines,
            &self.collapsed_files,
            &self.expanded_folds,
        );
        let new_hdr_ix = index.file_header_rows[file_ix];
        let new_body_start = new_hdr_ix + 1;
        let new_body_end = index
            .file_header_rows
            .get(file_ix + 1)
            .copied()
            .unwrap_or(index.rows.len());
        let new_body_len = new_body_end.saturating_sub(new_body_start);

        self.apply_row_index(index);
        self.list_state
            .splice(old_body_start..old_body_end, new_body_len);
        self.apply_row_height_hint();
    }

    fn apply_row_height_hint(&mut self) {
        self.list_state = self
            .list_state
            .clone()
            .with_uniform_item_height(px(LINE_HEIGHT_PX));
    }

    /// Re-applies uniform row-height hints after GPUI clears item hints on first layout or width changes.
    pub(super) fn keep_row_height_hint(&mut self) -> bool {
        let width = self.list_state.viewport_bounds().size.width;
        if width <= px(0.) || self.hinted_width == Some(width) {
            return false;
        }
        self.hinted_width = Some(width);
        self.apply_row_height_hint();
        true
    }

    fn apply_row_index(&mut self, index: RowIndex) {
        self.rows = index.rows;
        self.file_header_rows = index.file_header_rows;
        self.change_rows = index.change_rows;
        self.max_line_chars = index.widths.max_line_chars;
        self.max_left_chars = index.widths.max_left_chars;
        self.max_right_chars = index.widths.max_right_chars;
        self.active_change_row = None;
    }

    fn expand_fold_internal(&mut self, key: FoldKey) -> bool {
        if !self.expanded_folds.insert(key) {
            return false;
        }
        let fold_row_ix = self.rows.iter().position(|row| {
            matches!(
                row,
                DisplayRow::Fold {
                    file_ix,
                    segment_ix,
                    start_line_ix,
                    ..
                } if self.files[*file_ix].doc_id() == key.doc_id
                    && *segment_ix == key.segment_ix
                    && *start_line_ix == key.start_line_ix
            )
        });
        let old_len = self.rows.len();
        let index = build_row_index(
            &self.files,
            self.mode,
            self.context_lines,
            &self.collapsed_files,
            &self.expanded_folds,
        );
        let new_len = index.rows.len();
        self.apply_row_index(index);

        if let Some(row_ix) = fold_row_ix {
            let inserted = new_len.saturating_sub(old_len) + 1;
            self.list_state.splice(row_ix..row_ix + 1, inserted);
        } else {
            let list_len = self.list_state.item_count();
            self.list_state.splice(0..list_len, new_len);
        }
        self.apply_row_height_hint();
        true
    }

    fn rebuild_rows(&mut self, reset_scroll: bool) {
        let index = build_row_index(
            &self.files,
            self.mode,
            self.context_lines,
            &self.collapsed_files,
            &self.expanded_folds,
        );
        self.apply_row_index(index);
        if reset_scroll {
            self.list_state
                .reset_with_uniform_height(self.rows.len(), px(LINE_HEIGHT_PX));
        } else {
            let old_len = self.list_state.item_count();
            self.list_state.splice(0..old_len, self.rows.len());
            self.apply_row_height_hint();
        }
    }
}

fn build_row_index(
    files: &[DiffDocument],
    mode: DiffMode,
    context_lines: Option<usize>,
    collapsed_files: &HashSet<SharedString>,
    expanded_folds: &HashSet<FoldKey>,
) -> RowIndex {
    let mut rows = Vec::new();
    let mut file_header_rows = Vec::with_capacity(files.len());
    let mut change_rows = Vec::new();
    let mut widths = RowWidths::default();

    for (file_ix, doc) in files.iter().enumerate() {
        file_header_rows.push(rows.len());
        rows.push(DisplayRow::FileHeader { file_ix });

        if collapsed_files.contains(doc.path()) {
            continue;
        }

        for (segment_ix, seg) in doc.segments().iter().enumerate() {
            if let Some(header) = &seg.header {
                rows.push(DisplayRow::HunkHeader {
                    file_ix,
                    segment_ix,
                    header: header.clone(),
                });
            }
            let lines = &seg.lines;
            if lines.is_empty() {
                continue;
            }

            let visible_mask = compute_visible_mask(lines, doc.is_foldable(), context_lines);
            let mut ix = 0usize;
            while ix < lines.len() {
                if !visible_mask[ix] {
                    let fold_start = ix;
                    while ix < lines.len() && !visible_mask[ix] {
                        ix += 1;
                    }
                    let fold_end = ix;
                    let hidden_count = fold_end - fold_start;
                    let fold_key = FoldKey {
                        doc_id: doc.doc_id(),
                        segment_ix,
                        start_line_ix: fold_start,
                    };
                    if hidden_count >= MIN_FOLD_LINES && !expanded_folds.contains(&fold_key) {
                        rows.push(DisplayRow::Fold {
                            file_ix,
                            segment_ix,
                            start_line_ix: fold_start,
                            end_line_ix: fold_end,
                            hidden_count,
                        });
                    } else {
                        emit_visible_run(
                            file_ix,
                            segment_ix,
                            lines,
                            fold_start,
                            fold_end,
                            mode,
                            &mut rows,
                            &mut change_rows,
                            &mut widths,
                        );
                    }
                    continue;
                }

                let run_start = ix;
                while ix < lines.len() && visible_mask[ix] {
                    ix += 1;
                }
                emit_visible_run(
                    file_ix,
                    segment_ix,
                    lines,
                    run_start,
                    ix,
                    mode,
                    &mut rows,
                    &mut change_rows,
                    &mut widths,
                );
            }
        }
    }

    RowIndex {
        rows,
        file_header_rows,
        change_rows,
        widths,
    }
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

fn visual_char_width(text: &str) -> usize {
    text.chars()
        .map(|ch| {
            if ch == '\t' {
                4
            } else {
                UnicodeWidthChar::width(ch).unwrap_or(0)
            }
        })
        .sum()
}

#[allow(clippy::too_many_arguments)]
fn emit_visible_run(
    file_ix: usize,
    segment_ix: usize,
    lines: &[DiffLine],
    start: usize,
    end: usize,
    mode: DiffMode,
    rows: &mut Vec<DisplayRow>,
    change_rows: &mut Vec<usize>,
    widths: &mut RowWidths,
) {
    for line in &lines[start..end] {
        let w = visual_char_width(line.text.as_ref());
        widths.max_line_chars = widths.max_line_chars.max(w);
        match line.kind {
            DiffLineKind::Deleted => widths.max_left_chars = widths.max_left_chars.max(w),
            DiffLineKind::Added => widths.max_right_chars = widths.max_right_chars.max(w),
            DiffLineKind::Context => {
                widths.max_left_chars = widths.max_left_chars.max(w);
                widths.max_right_chars = widths.max_right_chars.max(w);
            }
        }
    }
    match mode {
        DiffMode::Unified => {
            let mut in_change = false;
            for (offset, line) in lines[start..end].iter().enumerate() {
                let line_ix = start + offset;
                let is_change = line.kind != DiffLineKind::Context;
                if is_change && !in_change {
                    change_rows.push(rows.len());
                }
                in_change = is_change;
                rows.push(DisplayRow::UnifiedLine {
                    file_ix,
                    segment_ix,
                    line_ix,
                });
            }
        }
        DiffMode::Split => {
            let mut ix = start;
            let mut in_change = false;
            while ix < end {
                match lines[ix].kind {
                    DiffLineKind::Context => {
                        in_change = false;
                        rows.push(DisplayRow::SplitLine {
                            file_ix,
                            segment_ix,
                            left_line_ix: Some(ix),
                            right_line_ix: Some(ix),
                        });
                        ix += 1;
                    }
                    DiffLineKind::Deleted => {
                        if !in_change {
                            change_rows.push(rows.len());
                            in_change = true;
                        }
                        let del_start = ix;
                        while ix < end && lines[ix].kind == DiffLineKind::Deleted {
                            ix += 1;
                        }
                        let del_end = ix;
                        let add_start = ix;
                        while ix < end && lines[ix].kind == DiffLineKind::Added {
                            ix += 1;
                        }
                        let add_end = ix;
                        let del_len = del_end - del_start;
                        let add_len = add_end - add_start;
                        let max_len = del_len.max(add_len);
                        for k in 0..max_len {
                            rows.push(DisplayRow::SplitLine {
                                file_ix,
                                segment_ix,
                                left_line_ix: (k < del_len).then_some(del_start + k),
                                right_line_ix: (k < add_len).then_some(add_start + k),
                            });
                        }
                    }
                    DiffLineKind::Added => {
                        if !in_change {
                            change_rows.push(rows.len());
                            in_change = true;
                        }
                        rows.push(DisplayRow::SplitLine {
                            file_ix,
                            segment_ix,
                            left_line_ix: None,
                            right_line_ix: Some(ix),
                        });
                        ix += 1;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use gpui::{AppContext as _, TestAppContext};

    use super::*;
    use crate::ui::code_diff::model::DiffFileStatus;

    fn thirty_line_doc(path: &str) -> DiffDocument {
        let mut before = String::new();
        let mut after = String::new();
        for i in 1..=30 {
            before.push_str(&format!("line {i}\n"));
            if i == 2 {
                after.push_str("line 2 modified\n");
            } else if i == 28 {
                after.push_str("line 28 modified\n");
            } else {
                after.push_str(&format!("line {i}\n"));
            }
        }
        DiffDocument::from_snapshots(
            path,
            None,
            DiffFileStatus::Modified,
            "rust",
            &before,
            &after,
        )
    }

    #[gpui::test]
    async fn state_folds_expands_navigates_and_copies_selected_text(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
        });
        let doc = thirty_line_doc("src/demo.rs");
        let state = cx.new(|cx| DiffState::new(vec![doc.clone()], cx));

        // Default context_lines = Some(3) folds lines 6..24 into one Fold row, while has_line stays true.
        state.read_with(cx, |s, _| {
            assert_eq!(s.context_lines(), Some(3));
            assert!(
                s.rows()
                    .iter()
                    .any(|r| matches!(r, DisplayRow::Fold { .. }))
            );
            let hidden_pos = DiffLinePosition::new("src/demo.rs", DiffSide::Modified, 15);
            assert!(s.has_line(&hidden_pos));
            assert_eq!(s.change_rows.len(), 2);
        });

        // Collapsing the file and then scrolling to a folded line uncollapses, expands the fold, and scrolls off row 0.
        state.update(cx, |s, cx| {
            s.toggle_file_collapsed(0, cx);
            assert!(s.is_file_collapsed(&SharedString::from("src/demo.rs")));
            s.scroll_to_line(
                DiffLinePosition::new("src/demo.rs", DiffSide::Modified, 15),
                cx,
            );
        });
        state.read_with(cx, |s, _| {
            assert!(!s.is_file_collapsed(&SharedString::from("src/demo.rs")));
            assert!(
                !s.rows()
                    .iter()
                    .any(|r| matches!(r, DisplayRow::Fold { .. }))
            );
            assert!(s.list_state().logical_scroll_top().item_ix > 0);
        });

        // Shift-click range selection extracts exact text for Cmd+C copy, and set_files clears stale selection.
        state.update(cx, |s, cx| {
            s.select_line_click(
                DiffLinePosition::new("src/demo.rs", DiffSide::Modified, 1),
                false,
                cx,
            );
            s.select_line_click(
                DiffLinePosition::new("src/demo.rs", DiffSide::Modified, 3),
                true,
                cx,
            );
        });
        state.read_with(cx, |s, _| {
            assert_eq!(s.selected_text(), "line 1\nline 2 modified\nline 3");
        });
        state.update(cx, |s, cx| {
            s.set_files(vec![thirty_line_doc("src/first.rs"), doc], cx);
        });
        state.read_with(cx, |s, _| {
            assert!(s.selected_lines().is_none());
        });

        // Collapsing file #2 while scrolled to file #2 keeps scroll anchored on file #2 header instead of jumping to row 0.
        state.update(cx, |s, cx| {
            s.scroll_to_file("src/demo.rs", cx);
            let hdr_ix = s.list_state().logical_scroll_top().item_ix;
            assert!(hdr_ix > 0);
            s.toggle_file_collapsed(1, cx);
            assert_eq!(s.list_state().logical_scroll_top().item_ix, hdr_ix);
        });

        // Switching to Split mode pairs deleted/added lines side-by-side.
        state.update(cx, |s, cx| {
            s.set_files(vec![thirty_line_doc("src/split.rs")], cx);
            s.set_context_lines(None, cx);
            s.set_mode(DiffMode::Split, cx);
        });
        state.read_with(cx, |s, _| {
            assert_eq!(s.mode(), DiffMode::Split);
            let split_count = s
                .rows()
                .iter()
                .filter(|r| matches!(r, DisplayRow::SplitLine { .. }))
                .count();
            assert_eq!(split_count, 30);
        });
    }

    #[test]
    fn visual_char_width_counts_tabs_wide_and_combining_chars() {
        assert_eq!(visual_char_width("abc"), 3);
        assert_eq!(visual_char_width("\ta"), 5);
        assert_eq!(visual_char_width("日本語"), 6);
        assert_eq!(visual_char_width("e\u{0301}x"), 2);
    }

    #[gpui::test]
    async fn top_visible_anchor_handles_deleted_file_and_set_mode_clears_drag(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            gpui_component::init(cx);
        });
        let deleted = DiffDocument::from_snapshots(
            "src/deleted.rs",
            None,
            DiffFileStatus::Deleted,
            "rust",
            "line 1\nline 2\nline 3\n",
            "",
        );
        let added = DiffDocument::from_snapshots(
            "src/added.rs",
            None,
            DiffFileStatus::Added,
            "rust",
            "",
            "new 1\nnew 2\n",
        );
        let state = cx.new(|cx| DiffState::new(vec![deleted, added], cx));
        state.update(cx, |s, cx| {
            s.restore_top_anchor(
                &DiffTopAnchor {
                    anchor: DiffRowAnchor::Line(DiffLinePosition::new(
                        "src/deleted.rs",
                        DiffSide::Original,
                        2,
                    )),
                    offset_in_item: px(0.),
                    mode: DiffMode::Unified,
                },
                true,
                cx,
            );
            let anchor = s.top_visible_anchor().expect("anchor on deleted file");
            assert_eq!(
                anchor.anchor,
                DiffRowAnchor::Line(DiffLinePosition::new(
                    "src/deleted.rs",
                    DiffSide::Original,
                    2,
                ))
            );

            // #941: Start drag in Split mode and verify leaving Split ends the drag.
            s.set_mode(DiffMode::Split, cx);
            s.begin_split_resize(px(400.), 800.0, 0.2, 0.8, cx);
            assert!(s.is_resizing_split());
            s.set_mode(DiffMode::Unified, cx);
            assert!(!s.is_resizing_split());
        });
    }

    #[gpui::test]
    async fn top_visible_anchor_and_incremental_set_files_preserve_state(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
        });
        let doc_a = thirty_line_doc("src/a.rs");
        let doc_b = thirty_line_doc("src/b.rs");
        let doc_c = thirty_line_doc("src/c.rs");
        let state = cx.new(|cx| DiffState::new(vec![doc_a.clone()], cx));
        state.update(cx, |s, cx| {
            s.restore_scroll_top(
                ListOffset {
                    item_ix: 0,
                    offset_in_item: px(18.),
                },
                cx,
            );
            let hdr_anchor = s.top_visible_anchor().expect("file header anchor");
            assert_eq!(
                hdr_anchor.anchor,
                DiffRowAnchor::FileHeader {
                    path: "src/a.rs".into()
                }
            );
            assert_eq!(hdr_anchor.offset_in_item, px(18.));
            s.set_mode(DiffMode::Split, cx);
            assert_eq!(s.scroll_top().item_ix, 0);
            assert_eq!(s.scroll_top().offset_in_item, px(18.));
            s.set_context_lines(None, cx);
            assert_eq!(s.scroll_top().item_ix, 0);
            assert_eq!(s.scroll_top().offset_in_item, px(18.));

            s.restore_top_anchor(
                &DiffTopAnchor {
                    anchor: DiffRowAnchor::Line(DiffLinePosition::new(
                        "src/a.rs",
                        DiffSide::Modified,
                        3,
                    )),
                    offset_in_item: px(12.),
                    mode: DiffMode::Split,
                },
                true,
                cx,
            );
            let line_anchor = s.top_visible_anchor().expect("line anchor");
            assert_eq!(
                line_anchor.anchor,
                DiffRowAnchor::Line(DiffLinePosition::new("src/a.rs", DiffSide::Modified, 3))
            );
            assert_eq!(line_anchor.offset_in_item, px(12.));

            // Incremental append keeps split drag and horizontal scroll offsets.
            s.begin_split_resize(px(400.), 800.0, 0.2, 0.8, cx);
            s.horizontal_scroll().set_offset(point(px(-24.), px(0.)));
            s.left_scroll().set_offset(point(px(-16.), px(0.)));
            s.right_scroll().set_offset(point(px(-12.), px(0.)));
            s.set_files(vec![doc_a, doc_b], cx);
            assert!(s.is_resizing_split());
            assert_eq!(s.horizontal_scroll().offset().x, px(-24.));
            assert_eq!(s.left_scroll().offset().x, px(-16.));
            assert_eq!(s.right_scroll().offset().x, px(-12.));

            // Replacing with a new document resets split drag and horizontal scroll offsets.
            s.set_files(vec![doc_c], cx);
            assert!(!s.is_resizing_split());
            assert_eq!(s.horizontal_scroll().offset().x, px(0.));
            assert_eq!(s.left_scroll().offset().x, px(0.));
            assert_eq!(s.right_scroll().offset().x, px(0.));

            // Empty file list also clears active drag.
            s.begin_split_resize(px(400.), 800.0, 0.2, 0.8, cx);
            s.set_files(Vec::new(), cx);
            assert!(!s.is_resizing_split());
        });
    }

    #[gpui::test]
    async fn restore_top_anchor_expands_collapsed_file_for_hunk_and_fold(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
        });
        let doc = thirty_line_doc("src/folded.rs");
        let parsed = crate::ui::code_diff::unified_fallback::parse_unified_diff(
            "src/hunked.rs",
            "",
            DiffFileStatus::Modified,
            "rust",
            "--- a/src/hunked.rs\n+++ b/src/hunked.rs\n@@ -1,1 +1,1 @@\n-old\n+new\n",
        )
        .expect("parsed hunk doc");
        let state = cx.new(|cx| DiffState::new(vec![doc, parsed], cx));
        state.update(cx, |s, cx| {
            let fold_row = s
                .rows()
                .iter()
                .position(|r| matches!(r, DisplayRow::Fold { .. }))
                .expect("fold row");
            s.restore_scroll_top(
                ListOffset {
                    item_ix: fold_row,
                    offset_in_item: px(6.),
                },
                cx,
            );
            let fold_anchor = s.top_visible_anchor().expect("fold anchor");
            assert!(matches!(fold_anchor.anchor, DiffRowAnchor::Fold { .. }));

            let hunk_row = s
                .rows()
                .iter()
                .position(|r| matches!(r, DisplayRow::HunkHeader { .. }))
                .expect("hunk header row");
            s.restore_scroll_top(
                ListOffset {
                    item_ix: hunk_row,
                    offset_in_item: px(4.),
                },
                cx,
            );
            let hunk_anchor = s.top_visible_anchor().expect("hunk anchor");
            assert!(matches!(
                hunk_anchor.anchor,
                DiffRowAnchor::HunkHeader { .. }
            ));

            s.toggle_file_collapsed(0, cx);
            s.toggle_file_collapsed(1, cx);
            // #910: Stale HunkHeader and Fold anchors must return false without uncollapsing.
            let stale_hunk = DiffTopAnchor {
                anchor: DiffRowAnchor::HunkHeader {
                    path: "src/hunked.rs".into(),
                    segment_ix: 99,
                },
                offset_in_item: px(0.),
                mode: DiffMode::Unified,
            };
            let stale_fold = DiffTopAnchor {
                anchor: DiffRowAnchor::Fold {
                    first_line: DiffLinePosition::new("src/folded.rs", DiffSide::Modified, 9999),
                },
                offset_in_item: px(0.),
                mode: DiffMode::Unified,
            };
            assert!(!s.restore_top_anchor(&stale_hunk, true, cx));
            assert!(!s.restore_top_anchor(&stale_fold, true, cx));
            assert!(s.collapsed_files.contains("src/folded.rs"));
            assert!(s.collapsed_files.contains("src/hunked.rs"));
            assert!(s.restore_top_anchor(&fold_anchor, true, cx));
            assert_eq!(s.top_visible_anchor(), Some(fold_anchor));
            assert!(s.restore_top_anchor(&hunk_anchor, true, cx));
            assert_eq!(s.top_visible_anchor(), Some(hunk_anchor));
        });
    }

    #[gpui::test]
    async fn restore_anchor_resets_active_change_and_mode_switch_resets_line_offset(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            gpui_component::init(cx);
        });
        let doc = DiffDocument::from_snapshots(
            "src/multi.rs",
            None,
            DiffFileStatus::Modified,
            "rust",
            "l1\nl2\nl3\nl4\nl5\nl6\nl7\nl8\nl9\nl10\nl11\nl12\nl13\nl14\nl15\nl16\nl17\nl18\nl19\nl20\n",
            "l1\nl2 changed\nl3\nl4\nl5\nl6\nl7\nl8\nl9\nl10\nl11\nl12 changed\nl13\nl14\nl15\nl16\nl17\nl18\nl19\nl20\n",
        );
        let state = cx.new(|cx| DiffState::new(vec![doc], cx));
        state.update(cx, |s, cx| {
            // #920: Restoring to the file header clears active_change_row.
            assert!(s.change_rows.len() >= 2);
            s.next_change(cx);
            assert_eq!(s.active_change_row, Some(s.change_rows[0]));
            let header_anchor = DiffTopAnchor {
                anchor: DiffRowAnchor::FileHeader {
                    path: "src/multi.rs".into(),
                },
                offset_in_item: px(0.),
                mode: DiffMode::Unified,
            };
            assert!(s.restore_top_anchor(&header_anchor, true, cx));
            assert_eq!(s.active_change_row, None);

            // #921: Switching Split -> Unified resets a line anchor's pixel offset to 0.
            s.set_mode(DiffMode::Split, cx);
            let split_line_row = s
                .rows()
                .iter()
                .position(|r| matches!(r, DisplayRow::SplitLine { .. }))
                .expect("split line row");
            s.restore_scroll_top(
                ListOffset {
                    item_ix: split_line_row,
                    offset_in_item: px(150.),
                },
                cx,
            );
            s.set_mode(DiffMode::Unified, cx);
            assert_eq!(s.scroll_top().offset_in_item, px(0.));
        });
    }

    #[gpui::test]
    async fn headerless_hunk_anchor_cross_mode_offset_and_scroll_gen(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
        });
        let doc = thirty_line_doc("src/snap.rs");
        let state = cx.new(|cx| DiffState::new(vec![doc.clone()], cx));
        state.update(cx, |s, cx| {
            // #947: Snapshot segment 0 has header == None; has_anchor and restore_top_anchor agree.
            let headerless = DiffRowAnchor::HunkHeader {
                path: "src/snap.rs".into(),
                segment_ix: 0,
            };
            assert!(!s.has_anchor(&headerless));
            assert!(!s.restore_top_anchor(
                &DiffTopAnchor {
                    anchor: headerless,
                    offset_in_item: px(0.),
                    mode: DiffMode::Unified,
                },
                true,
                cx,
            ));

            // #959: Line anchor captured in Split resets offset in Unified, keeps it in Split.
            let split_anchor = DiffTopAnchor {
                anchor: DiffRowAnchor::Line(DiffLinePosition::new(
                    "src/snap.rs",
                    DiffSide::Modified,
                    3,
                )),
                offset_in_item: px(150.),
                mode: DiffMode::Split,
            };
            assert!(s.restore_top_anchor(&split_anchor, true, cx));
            assert_eq!(s.scroll_top().offset_in_item, px(0.));

            s.set_mode(DiffMode::Split, cx);
            assert!(s.restore_top_anchor(&split_anchor, true, cx));
            assert_eq!(s.scroll_top().offset_in_item, px(150.));

            // Programmatic updates do not bump user_scroll_generation; user toggles do.
            let gen0 = s.user_scroll_generation();
            s.restore_scroll_top(
                ListOffset {
                    item_ix: 1,
                    offset_in_item: px(4.),
                },
                cx,
            );
            s.set_files(vec![doc], cx);
            assert_eq!(s.user_scroll_generation(), gen0);

            let fold_key = s
                .rows()
                .iter()
                .find_map(|r| match *r {
                    DisplayRow::Fold {
                        file_ix,
                        segment_ix,
                        start_line_ix,
                        ..
                    } => Some(FoldKey {
                        doc_id: s.files()[file_ix].doc_id(),
                        segment_ix,
                        start_line_ix,
                    }),
                    _ => None,
                })
                .expect("fold row");
            s.expand_fold(fold_key, cx);
            assert_eq!(s.user_scroll_generation(), gen0 + 1);
            s.toggle_file_collapsed(0, cx);
            assert_eq!(s.user_scroll_generation(), gen0 + 2);
        });
    }
}
