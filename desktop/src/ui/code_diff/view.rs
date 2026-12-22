use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::hash::{Hash as _, Hasher as _};
use std::rc::Rc;
use std::sync::Arc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, Axis, Bounds, ClipboardItem, Element, ElementId, Entity, FocusHandle,
    Focusable as _, GlobalElementId, Hsla, InspectorElementId, InteractiveElement as _,
    IntoElement, LayoutId, ListState, ParentElement as _, Pixels, Point, Refineable as _,
    RenderOnce, ScrollHandle, SharedString, Size, StatefulInteractiveElement as _, StyleRefinement,
    Styled, StyledText, Window, div, fill, list, point, px, relative, size,
};
use gpui_component::input::Copy as CopyAction;
use gpui_component::scroll::{ScrollableMask, Scrollbar, ScrollbarHandle, ScrollbarMode};
use gpui_component::tooltip::Tooltip;
use gpui_component::{ActiveTheme as _, Icon, ThemeMode, h_flex, v_flex};
use gpui_kit_assets::IconName;

use crate::assets::lucide_icon;
use crate::theme::{MONO_FONT, ThemePalette};
use crate::ui::kit::{
    Metrics, ResizeHandleAnchor, neutral_badge, pane_resize_capture_layer, vertical_resize_handle,
};

use super::highlight::HighlightedDocument;
use super::model::{
    DiffAnnotation, DiffChangeIndicator, DiffDecoration, DiffDocument, DiffFileStatus,
    DiffGutterMarker, DiffHoverHighlight, DiffLine, DiffLineKind, DiffLinePosition, DiffLineRange,
    DiffMode, DiffSide, InlineSpan,
};
use super::state::{
    DiffState, DisplayRow, FoldKey, LINE_HEIGHT_PX, SPLIT_RATIO_DEFAULT, SPLIT_RATIO_MIN,
    SplitTextWidths,
};

#[derive(Clone)]
struct DiffVerticalScrollbarHandle {
    list_state: ListState,
    user_scroll_generation: Rc<Cell<u64>>,
}

impl ScrollbarHandle for DiffVerticalScrollbarHandle {
    fn viewport_bounds(&self) -> Bounds<Pixels> {
        self.list_state.viewport_bounds()
    }

    fn offset(&self) -> Point<Pixels> {
        self.list_state.scroll_px_offset_for_scrollbar()
    }

    fn set_offset(&self, offset: Point<Pixels>) {
        let prev = self.list_state.logical_scroll_top();
        self.list_state.set_offset_from_scrollbar(offset);
        if self.list_state.logical_scroll_top() != prev {
            self.user_scroll_generation
                .set(self.user_scroll_generation.get().wrapping_add(1));
        }
    }

    fn content_size(&self) -> Size<Pixels> {
        self.list_state.viewport_bounds().size + self.list_state.max_offset_for_scrollbar().into()
    }

    fn start_drag(&self) {
        self.list_state.scrollbar_drag_started();
    }

    fn end_drag(&self) {
        self.list_state.scrollbar_drag_ended();
    }
}

/// Key context attached to the `Diff` root container for `Cmd+C` line-selection copy.
pub const CODE_DIFF_CONTEXT: &str = "CodeDiff";

const LINE_NUM_WIDTH_PX: f32 = 48.0;
const ADD_BTN_WIDTH_PX: f32 = 20.0;
const MARKER_SLOT_WIDTH_PX: f32 = 20.0;
const SPLIT_MIN_CODE_WIDTH_PX: f32 = 48.0;

type HeaderSlotFn = Rc<dyn Fn(&DiffDocument, &mut Window, &mut App) -> AnyElement>;
type GutterMarkerFn = Rc<dyn Fn(&DiffGutterMarker, &mut Window, &mut App) -> AnyElement>;
type AnnotationRenderFn = Rc<dyn Fn(&DiffAnnotation, &mut Window, &mut App) -> AnyElement>;
type AddAnnotationFn = Rc<dyn Fn(&DiffLineRange, &mut Window, &mut App)>;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct LineAnchorKey {
    path: SharedString,
    side: DiffSide,
    line: usize,
}

#[derive(Default)]
struct OverlayIndex {
    line_annotations: HashMap<LineAnchorKey, Vec<DiffAnnotation>>,
    file_annotations: HashMap<SharedString, Vec<DiffAnnotation>>,
    gutter_markers: HashMap<LineAnchorKey, Vec<DiffGutterMarker>>,
    max_markers_left: usize,
    max_markers_right: usize,
    decorations: HashMap<SharedString, Vec<DiffDecoration>>,
    annotation_fingerprint: u64,
    marker_fingerprint: u64,
}

struct SideLineCounts {
    orig: HashMap<usize, usize>,
    modified: HashMap<usize, usize>,
}

impl OverlayIndex {
    fn max_markers_per_side(&self) -> usize {
        self.max_markers_left.max(self.max_markers_right)
    }

    fn max_markers_unified(&self, files: &[DiffDocument]) -> usize {
        if self.gutter_markers.is_empty() {
            return 0;
        }
        let mut max_row = self.max_markers_per_side();
        if self.max_markers_left == 0 || self.max_markers_right == 0 {
            return max_row;
        }
        let mut by_path: HashMap<&SharedString, SideLineCounts> = HashMap::new();
        for (key, markers) in &self.gutter_markers {
            let entry = by_path.entry(&key.path).or_insert_with(|| SideLineCounts {
                orig: HashMap::new(),
                modified: HashMap::new(),
            });
            match key.side {
                DiffSide::Original => {
                    entry.orig.insert(key.line, markers.len());
                }
                DiffSide::Modified => {
                    entry.modified.insert(key.line, markers.len());
                }
            }
        }
        by_path.retain(|_, counts| !counts.orig.is_empty() && !counts.modified.is_empty());
        if by_path.is_empty() {
            return max_row;
        }
        let upper_bound = self.max_markers_left + self.max_markers_right;
        for doc in files {
            let Some(counts) = by_path.get(doc.path()) else {
                continue;
            };
            for seg in doc.segments() {
                for line in &seg.lines {
                    if line.kind != DiffLineKind::Context {
                        continue;
                    }
                    let (Some(old_n), Some(new_n)) = (line.old_line, line.new_line) else {
                        continue;
                    };
                    let Some(&left_count) = counts.orig.get(&old_n) else {
                        continue;
                    };
                    let right_count = counts.modified.get(&new_n).copied().unwrap_or(0);
                    max_row = max_row.max(left_count + right_count);
                    if max_row == upper_bound {
                        return max_row;
                    }
                }
            }
        }
        max_row
    }

    fn build(
        annotations: Vec<DiffAnnotation>,
        gutter_markers: Vec<DiffGutterMarker>,
        decorations: Vec<DiffDecoration>,
    ) -> Self {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        annotations.len().hash(&mut hasher);
        let mut line_annotations: HashMap<LineAnchorKey, Vec<DiffAnnotation>> = HashMap::new();
        let mut file_annotations: HashMap<SharedString, Vec<DiffAnnotation>> = HashMap::new();

        for ann in annotations {
            ann.id().hash(&mut hasher);
            ann.path().hash(&mut hasher);
            if let Some(pos) = ann.position() {
                pos.side().hash(&mut hasher);
                pos.line().hash(&mut hasher);
                let key = LineAnchorKey {
                    path: pos.path().clone(),
                    side: pos.side(),
                    line: pos.line(),
                };
                line_annotations.entry(key).or_default().push(ann);
            } else {
                file_annotations
                    .entry(ann.path().clone())
                    .or_default()
                    .push(ann);
            }
        }

        let mut marker_hasher = std::collections::hash_map::DefaultHasher::new();
        gutter_markers.len().hash(&mut marker_hasher);
        let mut marker_map: HashMap<LineAnchorKey, Vec<DiffGutterMarker>> = HashMap::new();
        let mut max_markers_left = 0usize;
        let mut max_markers_right = 0usize;
        for marker in gutter_markers {
            let pos = marker.position();
            let side = pos.side();
            pos.path().hash(&mut marker_hasher);
            side.hash(&mut marker_hasher);
            pos.line().hash(&mut marker_hasher);
            let key = LineAnchorKey {
                path: pos.path().clone(),
                side,
                line: pos.line(),
            };
            let entry = marker_map.entry(key).or_default();
            entry.push(marker);
            match side {
                DiffSide::Original => max_markers_left = max_markers_left.max(entry.len()),
                DiffSide::Modified => max_markers_right = max_markers_right.max(entry.len()),
            }
        }

        let mut dec_map: HashMap<SharedString, Vec<DiffDecoration>> = HashMap::new();
        for dec in decorations {
            dec_map
                .entry(dec.range().path().clone())
                .or_default()
                .push(dec);
        }

        Self {
            line_annotations,
            file_annotations,
            gutter_markers: marker_map,
            max_markers_left,
            max_markers_right,
            decorations: dec_map,
            annotation_fingerprint: hasher.finish(),
            marker_fingerprint: marker_hasher.finish(),
        }
    }

    fn decoration_bg(&self, path: &SharedString, side: DiffSide, line: usize) -> Option<Hsla> {
        let decs = self.decorations.get(path)?;
        for dec in decs {
            let range = dec.range();
            if range.side() == range.end_side()
                && range.side() == side
                && line >= range.start()
                && line <= range.end()
            {
                return dec.background();
            }
        }
        None
    }

    fn annotated_row_indices(&self, state: &DiffState) -> Vec<usize> {
        let mut rows = Vec::new();
        for path in self.file_annotations.keys() {
            if let Some(row_ix) = state.file_header_row(path) {
                rows.push(row_ix);
            }
        }
        for key in self.line_annotations.keys() {
            let pos = DiffLinePosition::new(key.path.clone(), key.side, key.line);
            if let Some(row_ix) = state.find_row_for_position(&pos) {
                rows.push(row_ix);
            }
        }
        rows.sort_unstable();
        rows.dedup();
        rows
    }
}

struct RenderConfig {
    show_line_numbers: bool,
    syntax_highlight: bool,
    soft_wrap: bool,
    change_indicator: DiffChangeIndicator,
    hover_highlight: DiffHoverHighlight,
    header_prefix: Option<HeaderSlotFn>,
    header_suffix: Option<HeaderSlotFn>,
    render_gutter_marker: Option<GutterMarkerFn>,
    render_annotation: Option<AnnotationRenderFn>,
    on_add_annotation: Option<AddAnnotationFn>,
    overlays: OverlayIndex,
    horizontal_scroll: ScrollHandle,
    left_scroll: ScrollHandle,
    right_scroll: ScrollHandle,
    split_ratio: f32,
    split_viewport_w: f32,
    split_left_w: f32,
    split_min_ratio: f32,
    split_max_ratio: f32,
    resizing_split: bool,
    max_markers_unified: usize,
    left_overflow: f32,
    right_overflow: f32,
    highlight_cache: RefCell<HashMap<u64, Option<Arc<HighlightedDocument>>>>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct SplitPaneLayout {
    left_w: f32,
    right_w: f32,
    min_ratio: f32,
    max_ratio: f32,
}

fn compute_split_pane_layout(viewport_w: f32, ratio: f32, side_gutter: f32) -> SplitPaneLayout {
    let avail = (viewport_w - 1.0).max(0.0);
    let min_side = (side_gutter + SPLIT_MIN_CODE_WIDTH_PX).min(avail * 0.5);
    let min_ratio = if avail > 0.0 {
        (min_side / avail).clamp(SPLIT_RATIO_MIN, 0.5)
    } else {
        SPLIT_RATIO_MIN
    };
    let max_ratio = (1.0 - min_ratio).max(0.5);
    let effective_ratio = ratio.clamp(min_ratio, max_ratio);
    let left_w = (avail * effective_ratio).round();
    let right_w = (avail - left_w).max(0.0);
    SplitPaneLayout {
        left_w,
        right_w,
        min_ratio,
        max_ratio,
    }
}

#[derive(Debug, Clone, Copy)]
struct RowEdgePad {
    top: bool,
    bottom: bool,
}

/// Virtualized OpenCode-styled code diff viewer supporting Unified and Split modes, annotations, and inline word diffs.
#[derive(IntoElement)]
pub struct Diff {
    state: Entity<DiffState>,
    style: StyleRefinement,
    show_line_numbers: bool,
    syntax_highlight: bool,
    soft_wrap: bool,
    change_indicator: DiffChangeIndicator,
    hover_highlight: DiffHoverHighlight,
    header_prefix: Option<HeaderSlotFn>,
    header_suffix: Option<HeaderSlotFn>,
    gutter_markers: Vec<DiffGutterMarker>,
    render_gutter_marker: Option<GutterMarkerFn>,
    decorations: Vec<DiffDecoration>,
    annotations: Vec<DiffAnnotation>,
    render_annotation: Option<AnnotationRenderFn>,
    on_add_annotation: Option<AddAnnotationFn>,
}

impl Diff {
    pub fn new(state: &Entity<DiffState>) -> Self {
        Self {
            state: state.clone(),
            style: StyleRefinement::default(),
            show_line_numbers: true,
            syntax_highlight: true,
            soft_wrap: false,
            change_indicator: DiffChangeIndicator::Bars,
            hover_highlight: DiffHoverHighlight::Both,
            header_prefix: None,
            header_suffix: None,
            gutter_markers: Vec::new(),
            render_gutter_marker: None,
            decorations: Vec::new(),
            annotations: Vec::new(),
            render_annotation: None,
            on_add_annotation: None,
        }
    }

    pub fn line_number(mut self, show: bool) -> Self {
        self.show_line_numbers = show;
        self
    }

    pub fn syntax_highlight(mut self, enabled: bool) -> Self {
        self.syntax_highlight = enabled;
        self
    }

    pub fn soft_wrap(mut self, wrap: bool) -> Self {
        self.soft_wrap = wrap;
        self
    }

    pub fn change_indicator(mut self, indicator: DiffChangeIndicator) -> Self {
        self.change_indicator = indicator;
        self
    }

    pub fn hover_highlight(mut self, hover: DiffHoverHighlight) -> Self {
        self.hover_highlight = hover;
        self
    }

    pub fn render_header_prefix<E, F>(mut self, f: F) -> Self
    where
        E: IntoElement,
        F: Fn(&DiffDocument, &mut Window, &mut App) -> E + 'static,
    {
        self.header_prefix = Some(Rc::new(move |doc, window, cx| {
            f(doc, window, cx).into_any_element()
        }));
        self
    }

    pub fn render_header_suffix<E, F>(mut self, f: F) -> Self
    where
        E: IntoElement,
        F: Fn(&DiffDocument, &mut Window, &mut App) -> E + 'static,
    {
        self.header_suffix = Some(Rc::new(move |doc, window, cx| {
            f(doc, window, cx).into_any_element()
        }));
        self
    }

    pub fn gutter_markers(mut self, markers: Vec<DiffGutterMarker>) -> Self {
        self.gutter_markers = markers;
        self
    }

    pub fn render_gutter_marker<E, F>(mut self, f: F) -> Self
    where
        E: IntoElement,
        F: Fn(&DiffGutterMarker, &mut Window, &mut App) -> E + 'static,
    {
        self.render_gutter_marker = Some(Rc::new(move |m, window, cx| {
            f(m, window, cx).into_any_element()
        }));
        self
    }

    pub fn decorations(mut self, decorations: Vec<DiffDecoration>) -> Self {
        self.decorations = decorations;
        self
    }

    pub fn annotations(mut self, annotations: Vec<DiffAnnotation>) -> Self {
        self.annotations = annotations;
        self
    }

    pub fn render_annotation<E, F>(mut self, f: F) -> Self
    where
        E: IntoElement,
        F: Fn(&DiffAnnotation, &mut Window, &mut App) -> E + 'static,
    {
        self.render_annotation = Some(Rc::new(move |ann, window, cx| {
            f(ann, window, cx).into_any_element()
        }));
        self
    }

    pub fn on_add_annotation<F>(mut self, f: F) -> Self
    where
        F: Fn(&DiffLineRange, &mut Window, &mut App) + 'static,
    {
        self.on_add_annotation = Some(Rc::new(f));
        self
    }
}

impl Styled for Diff {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

struct RenderStateSnapshot {
    mode: DiffMode,
    list_state: ListState,
    horizontal_scroll: ScrollHandle,
    left_scroll: ScrollHandle,
    right_scroll: ScrollHandle,
    split_ratio: f32,
    resizing_split: bool,
    split_text_widths: SplitTextWidths,
    focus_handle: FocusHandle,
    estimated_content_width: Pixels,
    has_rows: bool,
}

const MARKER_GAP_PX: f32 = 2.0;

fn marker_slot_width(marker_count: usize) -> f32 {
    if marker_count == 0 {
        0.0
    } else {
        marker_count as f32 * MARKER_SLOT_WIDTH_PX
            + marker_count.saturating_sub(1) as f32 * MARKER_GAP_PX
    }
}

fn split_side_gutter_width(
    show_line_numbers: bool,
    change_indicator: DiffChangeIndicator,
    marker_count: usize,
) -> f32 {
    let bar_w = if change_indicator == DiffChangeIndicator::Bars {
        3.0
    } else {
        0.0
    };
    let marker_w = marker_slot_width(marker_count);
    let ln_w = if show_line_numbers {
        LINE_NUM_WIDTH_PX
    } else {
        0.0
    };
    let sign_w = if change_indicator == DiffChangeIndicator::Signs {
        14.0
    } else {
        0.0
    };
    bar_w + ADD_BTN_WIDTH_PX + marker_w + ln_w + sign_w
}

impl RenderOnce for Diff {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let overlays = OverlayIndex::build(self.annotations, self.gutter_markers, self.decorations);
        let (snapshot, max_markers_unified) = {
            let state = self.state.read(cx);
            if overlays.annotation_fingerprint != state.annotation_fingerprint() {
                let annotated_rows = overlays.annotated_row_indices(state);
                state.sync_annotations(overlays.annotation_fingerprint, annotated_rows);
            }
            let max_markers_unified = if state.mode() == DiffMode::Split {
                0
            } else if let Some(cached) = state.cached_unified_markers(overlays.marker_fingerprint) {
                cached
            } else {
                let computed = overlays.max_markers_unified(state.files());
                state.store_cached_unified_markers(overlays.marker_fingerprint, computed);
                computed
            };
            (
                RenderStateSnapshot {
                    mode: state.mode(),
                    list_state: state.list_state(),
                    horizontal_scroll: state.horizontal_scroll(),
                    left_scroll: state.left_scroll(),
                    right_scroll: state.right_scroll(),
                    split_ratio: state.split_ratio(),
                    resizing_split: state.is_resizing_split(),
                    split_text_widths: state.estimated_split_text_widths(),
                    focus_handle: state.focus_handle(cx),
                    estimated_content_width: state.estimated_content_width(),
                    has_rows: !state.rows().is_empty(),
                },
                max_markers_unified,
            )
        };

        let horizontal = snapshot.horizontal_scroll.clone();
        let left_scroll = snapshot.left_scroll.clone();
        let right_scroll = snapshot.right_scroll.clone();
        let vertical_list = DiffVerticalScrollbarHandle {
            list_state: snapshot.list_state.clone(),
            user_scroll_generation: self.state.read(cx).user_scroll_generation_cell(),
        };
        let entity_uid = self.state.entity_id().as_u64();
        let soft_wrap = self.soft_wrap;
        let is_split = snapshot.mode == DiffMode::Split;
        let split_viewport_w = if is_split {
            f32::from(horizontal.bounds().size.width)
        } else {
            0.0
        };
        let side_gutter = split_side_gutter_width(
            self.show_line_numbers,
            self.change_indicator,
            overlays.max_markers_per_side(),
        );
        let split_layout = if is_split && split_viewport_w > 1.0 {
            compute_split_pane_layout(split_viewport_w, snapshot.split_ratio, side_gutter)
        } else {
            SplitPaneLayout {
                left_w: 0.0,
                right_w: 0.0,
                min_ratio: SPLIT_RATIO_MIN,
                max_ratio: 1.0 - SPLIT_RATIO_MIN,
            }
        };
        let left_w = split_layout.left_w;
        let right_w = split_layout.right_w;
        let left_overflow = if is_split && !soft_wrap && split_viewport_w > 1.0 {
            (snapshot.split_text_widths.left - (left_w - side_gutter).max(0.0)).max(0.0)
        } else {
            0.0
        };
        let right_overflow = if is_split && !soft_wrap && split_viewport_w > 1.0 {
            (snapshot.split_text_widths.right - (right_w - side_gutter).max(0.0)).max(0.0)
        } else {
            0.0
        };

        let cfg = Rc::new(RenderConfig {
            show_line_numbers: self.show_line_numbers,
            syntax_highlight: self.syntax_highlight,
            soft_wrap,
            change_indicator: self.change_indicator,
            hover_highlight: self.hover_highlight,
            header_prefix: self.header_prefix,
            header_suffix: self.header_suffix,
            render_gutter_marker: self.render_gutter_marker,
            render_annotation: self.render_annotation,
            on_add_annotation: self.on_add_annotation,
            overlays,
            horizontal_scroll: horizontal.clone(),
            left_scroll: left_scroll.clone(),
            right_scroll: right_scroll.clone(),
            split_ratio: snapshot.split_ratio,
            split_viewport_w,
            split_left_w: left_w,
            split_min_ratio: split_layout.min_ratio,
            split_max_ratio: split_layout.max_ratio,
            resizing_split: snapshot.resizing_split,
            max_markers_unified,
            left_overflow,
            right_overflow,
            highlight_cache: RefCell::new(HashMap::new()),
        });

        let state_for_rows = self.state.clone();
        let state_for_hint = self.state.clone();
        let state_for_copy = self.state.clone();
        let state_for_move = self.state.clone();
        let state_for_up = self.state.clone();
        let palette = ThemePalette::for_mode(cx.theme().mode);

        let list_state_obs = snapshot.list_state.clone();
        let scroll_gen_obs = self.state.read(cx).user_scroll_generation_cell();
        let scroll_observer = gpui::canvas(
            |_, _, _| (),
            move |_, (), window, _| {
                let mut before_scroll: Option<gpui::ListOffset> = None;
                window.on_mouse_event(move |_: &gpui::ScrollEvent, phase, _, cx| match phase {
                    gpui::DispatchPhase::Capture => {
                        before_scroll = Some(list_state_obs.logical_scroll_top());
                    }
                    gpui::DispatchPhase::Bubble => {
                        if let Some(prev) = before_scroll.take()
                            && list_state_obs.logical_scroll_top() != prev
                        {
                            scroll_gen_obs.set(scroll_gen_obs.get().wrapping_add(1));
                            cx.stop_propagation();
                        }
                    }
                });
            },
        )
        .absolute()
        .size_0();

        let list_el = list(snapshot.list_state, move |ix, window, cx| {
            render_list_row(ix, &state_for_rows, &cfg, window, cx)
        })
        .h_full()
        .when(soft_wrap || is_split, |el| el.w_full())
        .when(!soft_wrap && !is_split, |el| {
            el.w_full().min_w(snapshot.estimated_content_width)
        });

        let reserve = f32::from(Scrollbar::width());
        let unified_w = f32::from(horizontal.bounds().size.width);
        let unified_overflow = if !is_split && !soft_wrap {
            (f32::from(snapshot.estimated_content_width) - unified_w).max(0.0)
        } else {
            0.0
        };
        let horiz_for_prepaint = horizontal.clone();
        let expected_w = if is_split {
            split_viewport_w
        } else {
            unified_w
        };
        let tracked_strip = div()
            .on_children_prepainted(move |_, window, cx| {
                let rehinted = state_for_hint.update(cx, |state, _| state.keep_row_height_hint());
                let width_changed = (!soft_wrap || is_split)
                    && (f32::from(horiz_for_prepaint.bounds().size.width) - expected_w).abs() > 0.5;
                if rehinted || width_changed {
                    window.request_animation_frame();
                }
            })
            .id(("code-diff-strip", entity_uid))
            .relative()
            .size_full()
            .overflow_x_hidden()
            .when(!soft_wrap || is_split, |el| el.track_scroll(&horizontal))
            .child(scroll_observer)
            .child(list_el);

        let mut root = div()
            .id(("code-diff-root", entity_uid))
            .relative()
            .key_context(CODE_DIFF_CONTEXT)
            .track_focus(&snapshot.focus_handle)
            .on_action(move |_: &CopyAction, _window, cx| {
                let text = state_for_copy.read(cx).selected_text();
                if text.is_empty() {
                    cx.propagate();
                } else {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                }
            })
            .bg(palette.bg)
            .text_color(palette.fg)
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .child(tracked_strip)
            .when(!soft_wrap && !is_split && snapshot.has_rows, |el| {
                el.child(
                    ScrollableMask::new(Axis::Horizontal, &horizontal)
                        .id(("code-diff-hmask", entity_uid)),
                )
            })
            .when(
                is_split && !soft_wrap && snapshot.has_rows && split_viewport_w > 1.0,
                |el| {
                    let left_track = div()
                        .id(("code-diff-split-left-track", entity_uid))
                        .w(px(left_w))
                        .h(px(1.))
                        .overflow_x_hidden()
                        .track_scroll(&left_scroll)
                        .child(div().w(px(left_w + left_overflow)).h(px(1.)));
                    let right_track = div()
                        .id(("code-diff-split-right-track", entity_uid))
                        .w(px(right_w))
                        .h(px(1.))
                        .overflow_x_hidden()
                        .track_scroll(&right_scroll)
                        .child(div().w(px(right_w + right_overflow)).h(px(1.)));

                    el.child(
                        div()
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .left_0()
                            .w(px(left_w))
                            .child(left_track)
                            .child(
                                ScrollableMask::new(Axis::Horizontal, &left_scroll)
                                    .id(("code-diff-split-left-hmask", entity_uid)),
                            )
                            .child(
                                div().absolute().inset_0().child(
                                    Scrollbar::horizontal(&left_scroll)
                                        .viewport_from_layout()
                                        .mode(ScrollbarMode::Always),
                                ),
                            ),
                    )
                    .child(
                        div()
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .left(px(left_w + 1.0))
                            .right_0()
                            .child(right_track)
                            .child(
                                ScrollableMask::new(Axis::Horizontal, &right_scroll)
                                    .id(("code-diff-split-right-hmask", entity_uid)),
                            )
                            .child({
                                let reserve_right = right_overflow > 0.0 && right_w > reserve;
                                let right_sb = Scrollbar::horizontal(&right_scroll)
                                    .viewport_from_layout()
                                    .mode(ScrollbarMode::Always);
                                let right_sb = if reserve_right {
                                    right_sb.scroll_size(size(
                                        px(right_w - reserve + right_overflow),
                                        px(0.0),
                                    ))
                                } else {
                                    right_sb
                                };
                                div()
                                    .absolute()
                                    .top_0()
                                    .bottom_0()
                                    .left_0()
                                    .when(reserve_right, |el| el.right(px(reserve)))
                                    .when(!reserve_right, |el| el.right_0())
                                    .child(right_sb)
                            }),
                    )
                },
            )
            .child(
                div().absolute().inset_0().child(
                    Scrollbar::vertical(&vertical_list)
                        .viewport_from_layout()
                        .mode(ScrollbarMode::Always),
                ),
            )
            .when(!soft_wrap && !is_split && snapshot.has_rows, |el| {
                let reserve_right = unified_overflow > 0.0 && unified_w > reserve;
                let unified_sb = Scrollbar::horizontal(&horizontal)
                    .viewport_from_layout()
                    .mode(ScrollbarMode::Always);
                let unified_sb = if reserve_right {
                    unified_sb
                        .scroll_size(size(px(unified_w - reserve + unified_overflow), px(0.0)))
                } else {
                    unified_sb
                };
                el.child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left_0()
                        .when(reserve_right, |el| el.right(px(reserve)))
                        .when(!reserve_right, |el| el.right_0())
                        .child(unified_sb),
                )
            })
            .when(
                is_split && snapshot.has_rows && split_viewport_w > 1.0,
                |el| {
                    el.child(pane_resize_capture_layer(
                        snapshot.resizing_split,
                        move |ev, _, cx| {
                            if !state_for_move.read(cx).is_resizing_split() {
                                return false;
                            }
                            state_for_move.update(cx, |state, cx| {
                                state.update_split_resize(ev, cx);
                            });
                            true
                        },
                        move |_, cx| {
                            if !state_for_up.read(cx).is_resizing_split() {
                                return false;
                            }
                            state_for_up.update(cx, |state, cx| {
                                state.end_split_resize(cx);
                            });
                            true
                        },
                    ))
                },
            );

        root.style().refine(&self.style);
        root
    }
}

struct RowSnapshot {
    row: DisplayRow,
    doc: DiffDocument,
    collapsed: bool,
    top_pad: bool,
    bottom_pad: bool,
}

fn pin_to_viewport<E: Styled>(el: E, cfg: &RenderConfig) -> E {
    if cfg.soft_wrap {
        return el.w_full();
    }
    let offset_x = cfg.horizontal_scroll.offset().x;
    if cfg.horizontal_scroll.max_offset().x <= px(0.) && offset_x == px(0.) {
        return el.w_full();
    }
    let viewport_w = cfg.horizontal_scroll.bounds().size.width;
    if viewport_w > px(0.) {
        el.w(viewport_w).ml(-offset_x)
    } else {
        el.w_full()
    }
}

fn cached_highlight_for_doc(
    doc: &DiffDocument,
    mode: ThemeMode,
    highlight_theme: Arc<gpui_component::highlighter::HighlightTheme>,
    weak_state: gpui::WeakEntity<DiffState>,
    cfg: &RenderConfig,
    cx: &mut App,
) -> Option<Arc<HighlightedDocument>> {
    let doc_id = doc.doc_id();
    if let Some(cached) = cfg.highlight_cache.borrow().get(&doc_id) {
        return cached.clone();
    }
    let loaded = DiffState::ensure_highlighted(doc, mode, highlight_theme, weak_state, cx);
    cfg.highlight_cache
        .borrow_mut()
        .insert(doc_id, loaded.clone());
    loaded
}

fn render_list_row(
    ix: usize,
    state_entity: &Entity<DiffState>,
    cfg: &Rc<RenderConfig>,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let mode = cx.theme().mode;
    let palette = ThemePalette::for_mode(mode);
    let highlight_theme = Arc::clone(&cx.theme().highlight_theme);
    let weak_state = state_entity.downgrade();

    let Some(snap) = ({
        let state = state_entity.read(cx);
        let rows = state.rows();
        rows.get(ix).cloned().and_then(|row| {
            let file_ix = match &row {
                DisplayRow::FileHeader { file_ix }
                | DisplayRow::HunkHeader { file_ix, .. }
                | DisplayRow::Fold { file_ix, .. }
                | DisplayRow::UnifiedLine { file_ix, .. }
                | DisplayRow::SplitLine { file_ix, .. } => *file_ix,
            };
            let doc = state.files().get(file_ix).cloned()?;
            let collapsed = state.is_file_collapsed(doc.path());
            let top_pad = ix > 0 && matches!(rows.get(ix - 1), Some(DisplayRow::FileHeader { .. }));
            let bottom_pad = matches!(rows.get(ix + 1), None | Some(DisplayRow::FileHeader { .. }));
            Some(RowSnapshot {
                row,
                doc,
                collapsed,
                top_pad,
                bottom_pad,
            })
        })
    }) else {
        return div().into_any_element();
    };
    let RowSnapshot {
        row,
        doc,
        collapsed,
        top_pad,
        bottom_pad,
    } = snap;

    let (rendered, edge_pad) = match row {
        DisplayRow::FileHeader { file_ix } => (
            render_file_header_row(
                ix,
                file_ix,
                &doc,
                collapsed,
                top_pad,
                state_entity,
                cfg,
                palette,
                window,
                cx,
            ),
            RowEdgePad {
                top: false,
                bottom: false,
            },
        ),
        DisplayRow::HunkHeader { header, .. } => (
            render_hunk_header_row(header, top_pad, cfg, palette),
            RowEdgePad {
                top: false,
                bottom: true,
            },
        ),
        DisplayRow::Fold {
            segment_ix,
            start_line_ix,
            hidden_count,
            ..
        } => (
            render_fold_row(
                ix,
                FoldKey {
                    doc_id: doc.doc_id(),
                    segment_ix,
                    start_line_ix,
                },
                hidden_count,
                top_pad,
                state_entity,
                cfg,
                palette,
            ),
            RowEdgePad {
                top: false,
                bottom: true,
            },
        ),
        DisplayRow::UnifiedLine {
            segment_ix,
            line_ix,
            ..
        } => {
            let highlighted_doc = cfg
                .syntax_highlight
                .then(|| cached_highlight_for_doc(&doc, mode, highlight_theme, weak_state, cfg, cx))
                .flatten();
            (
                render_unified_line_row(
                    ix,
                    &doc,
                    segment_ix,
                    line_ix,
                    highlighted_doc.as_deref(),
                    state_entity,
                    cfg,
                    palette,
                    window,
                    cx,
                ),
                RowEdgePad {
                    top: true,
                    bottom: true,
                },
            )
        }
        DisplayRow::SplitLine {
            segment_ix,
            left_line_ix,
            right_line_ix,
            ..
        } => {
            let highlighted_doc = cfg
                .syntax_highlight
                .then(|| cached_highlight_for_doc(&doc, mode, highlight_theme, weak_state, cfg, cx))
                .flatten();
            (
                render_split_line_row(
                    ix,
                    &doc,
                    segment_ix,
                    left_line_ix,
                    right_line_ix,
                    highlighted_doc.as_deref(),
                    state_entity,
                    cfg,
                    palette,
                    window,
                    cx,
                ),
                RowEdgePad {
                    top: true,
                    bottom: true,
                },
            )
        }
    };

    let apply_top = edge_pad.top && top_pad;
    let apply_bottom = edge_pad.bottom && bottom_pad;
    if apply_top || apply_bottom {
        return v_flex()
            .w_full()
            .min_w_0()
            .when(apply_top, |el| {
                el.child(div().h(px(6.)).w_full().bg(palette.bg))
            })
            .child(rendered)
            .when(apply_bottom, |el| {
                let pad_h = if cfg.soft_wrap { px(12.) } else { px(16.) };
                el.child(div().h(pad_h).w_full().bg(palette.bg))
            })
            .into_any_element();
    }
    rendered
}

fn render_annotation_tray(
    left_pad: f32,
    content: impl IntoElement,
    cfg: &RenderConfig,
    palette: ThemePalette,
) -> gpui::Div {
    pin_to_viewport(
        div()
            .w_full()
            .min_w_0()
            .pl(px(left_pad))
            .pr(px(12.))
            .py(px(10.))
            .bg(palette.diff_comment_bg)
            .child(
                v_flex()
                    .w_full()
                    .max_w(px(680.))
                    .min_w_0()
                    .gap(px(8.))
                    .child(content),
            ),
        cfg,
    )
}

fn unified_gutter_width(cfg: &RenderConfig, single_column: bool) -> f32 {
    let bar_w = if cfg.change_indicator == DiffChangeIndicator::Bars {
        3.0
    } else {
        0.0
    };
    let marker_w = marker_slot_width(cfg.max_markers_unified);
    let ln_w = if cfg.show_line_numbers {
        if single_column {
            LINE_NUM_WIDTH_PX
        } else {
            LINE_NUM_WIDTH_PX * 2.0
        }
    } else {
        0.0
    };
    let sign_w = if cfg.change_indicator == DiffChangeIndicator::Signs
        || (!single_column && cfg.change_indicator == DiffChangeIndicator::Bars)
    {
        14.0
    } else {
        0.0
    };
    bar_w + ADD_BTN_WIDTH_PX + marker_w + ln_w + sign_w + 8.0
}

struct FileDisplayPath<'a> {
    dir: Option<&'a str>,
    name: &'a str,
}

fn split_file_display_path(path: &str) -> FileDisplayPath<'_> {
    match path.rsplit_once('/') {
        Some((dir, name)) if !dir.is_empty() && !name.is_empty() => FileDisplayPath {
            dir: Some(dir),
            name,
        },
        _ => FileDisplayPath {
            dir: None,
            name: path,
        },
    }
}

struct FileHeaderLabels {
    primary: String,
    secondary: Option<String>,
    tooltip: SharedString,
}

fn file_header_labels(doc: &DiffDocument) -> FileHeaderLabels {
    let path_str = doc.path().as_ref();
    let parts = split_file_display_path(path_str);
    let (tooltip, secondary) = match doc.old_path() {
        Some(old) if old.as_ref() != path_str => {
            let label = format!("{old} -> {path_str}");
            (SharedString::from(label.clone()), Some(label))
        }
        _ => (doc.path().clone(), parts.dir.map(str::to_string)),
    };
    FileHeaderLabels {
        primary: parts.name.to_string(),
        secondary,
        tooltip,
    }
}

fn render_gutter_add_button(
    id: (&'static str, usize),
    row_group: SharedString,
    selected: bool,
    add_target: Option<(&AddAnnotationFn, DiffLinePosition)>,
    state_entity: &Entity<DiffState>,
    palette: ThemePalette,
) -> AnyElement {
    let Some((on_add, pos)) = add_target else {
        return div()
            .w(px(ADD_BTN_WIDTH_PX))
            .flex_shrink_0()
            .into_any_element();
    };
    let on_add = Rc::clone(on_add);
    let state_add = state_entity.clone();
    let interactive_hover = palette.interactive.opacity(0.88);
    div()
        .w(px(ADD_BTN_WIDTH_PX))
        .h(px(LINE_HEIGHT_PX))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .child(
            div()
                .id(id)
                .w(px(18.))
                .h(px(18.))
                .rounded(px(Metrics::RADIUS_SM))
                .bg(palette.interactive)
                .shadow_xs()
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .text_color(gpui::white())
                .when(!selected, |el| {
                    el.opacity(0.0).group_hover(row_group, |s| s.opacity(1.0))
                })
                .hover(move |s| s.bg(interactive_hover))
                .on_click(move |_, window, cx| {
                    let range = state_add.read(cx).range_for_add_button(pos.clone());
                    on_add(&range, window, cx);
                })
                .child(Icon::new(IconName::Plus).size(px(11.))),
        )
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_file_header_row(
    row_ix: usize,
    file_ix: usize,
    doc: &DiffDocument,
    collapsed: bool,
    prev_is_file_header: bool,
    state_entity: &Entity<DiffState>,
    cfg: &Rc<RenderConfig>,
    palette: ThemePalette,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let entity_toggle = state_entity.clone();
    let chevron = if collapsed {
        IconName::ChevronRight
    } else {
        IconName::ChevronDown
    };
    let FileHeaderLabels {
        primary: primary_name,
        secondary: secondary_text,
        tooltip: tooltip_text,
    } = file_header_labels(doc);
    let prefix_el = cfg.header_prefix.as_ref().map(|f| f(doc, window, cx));
    let suffix_el = cfg.header_suffix.as_ref().map(|f| f(doc, window, cx));

    let header = pin_to_viewport(
        h_flex()
            .id(("code-diff-file-hdr", row_ix))
            .w_full()
            .min_w_0()
            .min_h(px(38.))
            .bg(palette.surface)
            .when(!prev_is_file_header, |el| el.border_t_1())
            .border_b_1()
            .border_color(palette.border_subtle)
            .items_center()
            .justify_between()
            .gap(px(8.))
            .hover(move |s| s.bg(resolve_hover_bg(palette.surface, palette)))
            .debug_selector(move || format!("code-diff-file-header-{row_ix}"))
            .child(
                div()
                    .id(("code-diff-collapse", row_ix))
                    .flex_1()
                    .min_w_0()
                    .self_stretch()
                    .pl(px(12.))
                    .pr(px(8.))
                    .py(px(7.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .cursor_pointer()
                    .tooltip(move |window, cx| Tooltip::new(tooltip_text.clone()).build(window, cx))
                    .on_click(move |_, _window, cx| {
                        entity_toggle.update(cx, |s, cx| {
                            s.toggle_file_collapsed(file_ix, cx);
                        });
                    })
                    .child(lucide_icon(chevron, px(14.), palette.fg_subtle))
                    .when_some(prefix_el, |el, p| el.child(div().flex_shrink_0().child(p)))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_family(MONO_FONT)
                            .text_size(px(Metrics::TYPE_DESC))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(palette.fg)
                            .child(primary_name),
                    )
                    .when_some(secondary_text, |el, dir| {
                        el.child(
                            div()
                                .min_w_0()
                                .truncate()
                                .font_family(MONO_FONT)
                                .text_size(px(Metrics::TYPE_META))
                                .text_color(palette.fg_subtle)
                                .child(dir),
                        )
                    }),
            )
            .when_some(suffix_el, |el, s| {
                el.child(div().flex_shrink_0().pr(px(14.)).py(px(6.)).child(s))
            }),
        cfg,
    );

    let wrapped_header = div()
        .w_full()
        .min_w_0()
        .when(row_ix > 0 && !prev_is_file_header, |el| el.pt(px(8.)))
        .child(header);

    let file_anns = cfg.overlays.file_annotations.get(doc.path());
    if let (Some(anns), Some(render_ann)) = (file_anns, &cfg.render_annotation)
        && !anns.is_empty()
    {
        let mut ann_stack = v_flex().w_full().min_w_0().gap(px(8.));
        for ann in anns {
            ann_stack = ann_stack.child(render_ann(ann, window, cx));
        }
        return v_flex()
            .w_full()
            .min_w_0()
            .child(wrapped_header)
            .child(render_annotation_tray(16.0, ann_stack, cfg, palette))
            .into_any_element();
    }

    wrapped_header.into_any_element()
}

fn render_hunk_header_row(
    header: SharedString,
    prev_is_file_header: bool,
    cfg: &RenderConfig,
    palette: ThemePalette,
) -> AnyElement {
    pin_to_viewport(
        h_flex()
            .w_full()
            .min_w_0()
            .h(px(26.))
            .px(px(14.))
            .items_center()
            .bg(palette.diff_hunk_bg.opacity(0.55))
            .when(!prev_is_file_header, |el| el.border_t_1())
            .border_b_1()
            .border_color(palette.border_subtle)
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .font_family(MONO_FONT)
                    .text_size(px(Metrics::TYPE_META))
                    .text_color(palette.fg_subtle)
                    .child(header),
            ),
        cfg,
    )
    .into_any_element()
}

fn render_fold_row(
    row_ix: usize,
    fold_key: FoldKey,
    hidden_count: usize,
    prev_is_file_header: bool,
    state_entity: &Entity<DiffState>,
    cfg: &RenderConfig,
    palette: ThemePalette,
) -> AnyElement {
    let entity_expand = state_entity.clone();
    let label = if hidden_count == 1 {
        "1 unmodified line".to_string()
    } else {
        format!("{hidden_count} unmodified lines")
    };
    pin_to_viewport(
        div()
            .id(("code-diff-fold", row_ix))
            .w_full()
            .min_w_0()
            .h(px(26.))
            .px(px(14.))
            .flex()
            .items_center()
            .gap(px(8.))
            .bg(palette.diff_hunk_bg.opacity(0.55))
            .when(!prev_is_file_header, |el| el.border_t_1())
            .border_b_1()
            .border_color(palette.border_subtle)
            .cursor_pointer()
            .hover(move |s| {
                s.bg(resolve_hover_bg(
                    palette.diff_hunk_bg.opacity(0.55),
                    palette,
                ))
            })
            .on_click(move |_, _window, cx| {
                entity_expand.update(cx, |s, cx| {
                    s.expand_fold(fold_key, cx);
                });
            })
            .child(lucide_icon(
                IconName::UnfoldVertical,
                px(12.),
                palette.fg_subtle,
            ))
            .child(
                div()
                    .font_family(MONO_FONT)
                    .text_size(px(Metrics::TYPE_META))
                    .text_color(palette.fg_subtle)
                    .child(label),
            ),
        cfg,
    )
    .into_any_element()
}

struct LineColors {
    row_bg: Hsla,
    bar_color: Hsla,
    sign_char: &'static str,
    sign_color: Hsla,
    emphasis_bg: Option<Hsla>,
}

fn resolve_line_colors(kind: DiffLineKind, palette: ThemePalette) -> LineColors {
    match kind {
        DiffLineKind::Added => LineColors {
            row_bg: palette.diff_add_bg,
            bar_color: palette.diff_add_fg,
            sign_char: "+",
            sign_color: palette.diff_add_fg,
            emphasis_bg: Some(palette.diff_add_strong_bg),
        },
        DiffLineKind::Deleted => LineColors {
            row_bg: palette.diff_del_bg,
            bar_color: palette.diff_del_fg,
            sign_char: "-",
            sign_color: palette.diff_del_fg,
            emphasis_bg: Some(palette.diff_del_strong_bg),
        },
        DiffLineKind::Context => LineColors {
            row_bg: gpui::transparent_black(),
            bar_color: gpui::transparent_black(),
            sign_char: " ",
            sign_color: palette.fg_subtle,
            emphasis_bg: None,
        },
    }
}

fn resolve_hover_bg(effective_bg: Hsla, palette: ThemePalette) -> Hsla {
    if effective_bg.a <= 0.0 {
        palette.hover
    } else {
        effective_bg.blend(palette.hover)
    }
}

struct WordDiffText {
    text: StyledText,
    emphasis_ranges: Vec<InlineSpan>,
    emphasis_bg: Option<Hsla>,
}

impl Element for WordDiffText {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        self.text.request_layout(id, inspector_id, window, cx)
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        self.text
            .prepaint(id, inspector_id, bounds, request_layout, window, cx)
    }

    fn paint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some(bg) = self.emphasis_bg
            && !self.emphasis_ranges.is_empty()
        {
            let layout = self.text.layout();
            let lines = layout.line_layouts();
            if let Some(wrapped) = lines.first() {
                let text_bounds = layout.bounds();
                let line_height = layout.line_height();
                let unwrapped = &wrapped.unwrapped_layout;
                let line_len = wrapped.len();
                let mut row_starts = Vec::with_capacity(wrapped.wrap_boundaries().len() + 2);
                row_starts.push(0usize);
                for b in wrapped.wrap_boundaries() {
                    if let Some(run) = unwrapped.runs.get(b.run_ix)
                        && let Some(glyph) = run.glyphs.get(b.glyph_ix)
                    {
                        row_starts.push(glyph.index.min(line_len));
                    }
                }
                row_starts.push(line_len);

                let inset_y = px(2.);
                let pill_h = (line_height - inset_y * 2.).max(px(0.));
                for (row_ix, pair) in row_starts.windows(2).enumerate() {
                    let row_start = pair[0];
                    let row_end = pair[1];
                    if row_start >= row_end {
                        continue;
                    }
                    let line_start_x = unwrapped.x_for_index(row_start);
                    let row_y = text_bounds.origin.y + line_height * row_ix as f32;
                    for span in &self.emphasis_ranges {
                        let seg_start = span.start.min(line_len).max(row_start);
                        let seg_end = span.end.min(line_len).min(row_end);
                        if seg_start >= seg_end {
                            continue;
                        }
                        let x0 = unwrapped.x_for_index(seg_start) - line_start_x;
                        let x1 = unwrapped.x_for_index(seg_end) - line_start_x;
                        if x1 > x0 {
                            let pill = Bounds::new(
                                point(text_bounds.origin.x + x0, row_y + inset_y),
                                size(x1 - x0, pill_h),
                            );
                            window.paint_quad(fill(pill, bg).corner_radii(px(3.)));
                        }
                    }
                }
            }
        }
        self.text.paint(
            id,
            inspector_id,
            bounds,
            request_layout,
            prepaint,
            window,
            cx,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn build_code_element(
    line: &DiffLine,
    side: DiffSide,
    segment_ix: usize,
    line_ix: usize,
    syntax_highlight: bool,
    highlighted: Option<&HighlightedDocument>,
    emphasis_bg: Option<Hsla>,
    soft_wrap: bool,
    split_shift_x: Option<f32>,
    palette: ThemePalette,
) -> AnyElement {
    let text_str = line.text.as_ref();
    let styled_text = if text_str.is_empty() {
        StyledText::new(SharedString::from(" "))
    } else if syntax_highlight
        && let Some(runs) = highlighted.and_then(|h| h.syntax_line_runs(side, segment_ix, line_ix))
        && !runs.is_empty()
    {
        StyledText::new(line.text.clone()).with_highlights(runs.iter().cloned())
    } else {
        StyledText::new(line.text.clone())
    };

    let word_diff = WordDiffText {
        text: styled_text,
        emphasis_ranges: if text_str.is_empty() {
            Vec::new()
        } else {
            line.emphasis_ranges.clone()
        },
        emphasis_bg,
    };

    div()
        .when_none(&split_shift_x, |el| el.flex_1().min_w_0())
        .when_some(split_shift_x, |el, shift_x| {
            el.flex_shrink_0().relative().left(px(-shift_x))
        })
        .pl(px(8.))
        .pr(px(18.))
        .font_family(MONO_FONT)
        .text_size(px(Metrics::TYPE_UI))
        .line_height(px(LINE_HEIGHT_PX))
        .text_color(palette.fg)
        .when(!soft_wrap, |el| el.whitespace_nowrap())
        .child(word_diff)
        .into_any_element()
}

#[derive(Clone, Copy)]
struct LineAnchor {
    side: DiffSide,
    line: usize,
}

fn line_anchor_side_and_number(line: &DiffLine) -> Option<LineAnchor> {
    match line.kind {
        DiffLineKind::Deleted => line.old_line.map(|line| LineAnchor {
            side: DiffSide::Original,
            line,
        }),
        DiffLineKind::Added | DiffLineKind::Context => line
            .new_line
            .map(|line| LineAnchor {
                side: DiffSide::Modified,
                line,
            })
            .or_else(|| {
                line.old_line.map(|line| LineAnchor {
                    side: DiffSide::Original,
                    line,
                })
            }),
    }
}

fn collect_annotations_for_line<'a>(
    overlays: &'a OverlayIndex,
    path: &SharedString,
    old_line: Option<usize>,
    new_line: Option<usize>,
    kind: DiffLineKind,
) -> Vec<&'a DiffAnnotation> {
    if overlays.line_annotations.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    if let Some(n) = old_line
        && kind != DiffLineKind::Added
        && let Some(anns) = overlays.line_annotations.get(&LineAnchorKey {
            path: path.clone(),
            side: DiffSide::Original,
            line: n,
        })
    {
        out.extend(anns.iter());
    }
    if let Some(n) = new_line
        && kind != DiffLineKind::Deleted
        && let Some(anns) = overlays.line_annotations.get(&LineAnchorKey {
            path: path.clone(),
            side: DiffSide::Modified,
            line: n,
        })
    {
        out.extend(anns.iter());
    }
    out
}

fn render_marker_slot(
    markers: Vec<&DiffGutterMarker>,
    marker_count: usize,
    cfg: &RenderConfig,
    window: &mut Window,
    cx: &mut App,
) -> gpui::Div {
    let mut slot = h_flex()
        .w(px(marker_slot_width(marker_count)))
        .h(px(LINE_HEIGHT_PX))
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .gap(px(MARKER_GAP_PX));
    if let Some(render_fn) = &cfg.render_gutter_marker {
        for marker in markers {
            slot = slot.child(render_fn(marker, window, cx));
        }
    }
    slot
}

#[derive(Clone, Copy)]
struct LineSelectionState {
    old: bool,
    new: bool,
}

#[allow(clippy::too_many_arguments)]
fn render_unified_line_row(
    row_ix: usize,
    doc: &DiffDocument,
    segment_ix: usize,
    line_ix: usize,
    highlighted: Option<&HighlightedDocument>,
    state_entity: &Entity<DiffState>,
    cfg: &Rc<RenderConfig>,
    palette: ThemePalette,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let line = &doc.segments()[segment_ix].lines[line_ix];
    let colors = resolve_line_colors(line.kind, palette);
    let anchor = line_anchor_side_and_number(line);
    let primary_side = anchor.map_or(DiffSide::Modified, |a| a.side);
    let primary_line_no = anchor.map(|a| a.line);

    let sel = {
        let state = state_entity.read(cx);
        LineSelectionState {
            old: line
                .old_line
                .is_some_and(|n| state.is_line_selected(doc.path(), DiffSide::Original, n)),
            new: line
                .new_line
                .is_some_and(|n| state.is_line_selected(doc.path(), DiffSide::Modified, n)),
        }
    };
    let selected = sel.old || sel.new;

    let dec_bg = if cfg.overlays.decorations.is_empty() {
        None
    } else {
        primary_line_no.and_then(|n| {
            cfg.overlays
                .decoration_bg(doc.path(), primary_side, n)
                .or_else(|| {
                    line.old_line.and_then(|old_n| {
                        cfg.overlays
                            .decoration_bg(doc.path(), DiffSide::Original, old_n)
                    })
                })
        })
    };

    let effective_bg = if selected {
        palette.info_bg
    } else if let Some(bg) = dec_bg {
        bg
    } else {
        colors.row_bg
    };
    let hover_bg = resolve_hover_bg(effective_bg, palette);

    let single_column = doc.status() == DiffFileStatus::Unchanged;
    let mut markers: Vec<&DiffGutterMarker> = Vec::new();
    if !cfg.overlays.gutter_markers.is_empty() {
        if let Some(old_n) = line.old_line
            && line.kind != DiffLineKind::Added
            && let Some(found) = cfg.overlays.gutter_markers.get(&LineAnchorKey {
                path: doc.path().clone(),
                side: DiffSide::Original,
                line: old_n,
            })
        {
            markers.extend(found.iter());
        }
        if let Some(new_n) = line.new_line
            && line.kind != DiffLineKind::Deleted
            && let Some(found) = cfg.overlays.gutter_markers.get(&LineAnchorKey {
                path: doc.path().clone(),
                side: DiffSide::Modified,
                line: new_n,
            })
        {
            markers.extend(found.iter());
        }
    }
    let marker_slot = render_marker_slot(markers, cfg.max_markers_unified, cfg, window, cx);

    let hover_line = matches!(
        cfg.hover_highlight,
        DiffHoverHighlight::Line | DiffHoverHighlight::Both
    );
    let hover_line_number = matches!(
        cfg.hover_highlight,
        DiffHoverHighlight::LineNumber | DiffHoverHighlight::Both
    );

    let add_anchor = if sel.old && !sel.new {
        line.old_line.map(|line| LineAnchor {
            side: DiffSide::Original,
            line,
        })
    } else {
        anchor
    };

    let row_group = SharedString::from(format!("code-diff-row-grp-{row_ix}"));
    let show_marker_col = !cfg.overlays.gutter_markers.is_empty();
    let add_target = cfg
        .on_add_annotation
        .as_ref()
        .zip(add_anchor.map(|a| DiffLinePosition::new(doc.path().clone(), a.side, a.line)));
    let add_btn = render_gutter_add_button(
        ("code-diff-add", row_ix),
        row_group.clone(),
        selected,
        add_target,
        state_entity,
        palette,
    );

    let num_cell = |id_tag: &'static str, num: Option<usize>, click_side: DiffSide| {
        let entity_sel = state_entity.clone();
        let path_sel = doc.path().clone();
        let cell_selected = match click_side {
            DiffSide::Original => sel.old,
            DiffSide::Modified => sel.new,
        };
        div()
            .id((id_tag, row_ix))
            .w(px(LINE_NUM_WIDTH_PX))
            .flex_shrink_0()
            .pr(px(8.))
            .text_right()
            .whitespace_nowrap()
            .font_family(MONO_FONT)
            .text_size(px(Metrics::TYPE_DESC))
            .line_height(px(LINE_HEIGHT_PX))
            .text_color(if cell_selected {
                palette.fg
            } else {
                palette.fg_subtle
            })
            .when_some(num, |el, n| {
                el.cursor_pointer()
                    .when(hover_line_number, |el| {
                        el.hover(move |s| s.bg(palette.hover).text_color(palette.fg))
                    })
                    .on_click(move |ev, _window, cx| {
                        let shift = ev.modifiers().shift;
                        entity_sel.update(cx, |s, cx| {
                            s.select_line_click(
                                DiffLinePosition::new(path_sel.clone(), click_side, n),
                                shift,
                                cx,
                            );
                        });
                    })
                    .child(n.to_string())
            })
    };

    let highlight_side = match line.kind {
        DiffLineKind::Deleted => DiffSide::Original,
        DiffLineKind::Added | DiffLineKind::Context => DiffSide::Modified,
    };
    let code_el = build_code_element(
        line,
        highlight_side,
        segment_ix,
        line_ix,
        cfg.syntax_highlight,
        highlighted,
        colors.emphasis_bg,
        cfg.soft_wrap,
        None,
        palette,
    );

    let line_row = h_flex()
        .id(("code-diff-row", row_ix))
        .group(row_group)
        .w_full()
        .min_w_0()
        .min_h(px(LINE_HEIGHT_PX))
        .items_start()
        .bg(effective_bg)
        .when(hover_line && !selected, |el| {
            el.hover(move |s| s.bg(hover_bg))
        })
        .when(cfg.change_indicator == DiffChangeIndicator::Bars, |el| {
            el.child(
                div()
                    .w(px(3.))
                    .h_full()
                    .min_h(px(LINE_HEIGHT_PX))
                    .flex_shrink_0()
                    .bg(colors.bar_color),
            )
        })
        .child(add_btn)
        .when(show_marker_col, |el| el.child(marker_slot))
        .when(cfg.show_line_numbers && !single_column, |el| {
            el.child(num_cell(
                "code-diff-old-ln",
                line.old_line,
                DiffSide::Original,
            ))
            .child(num_cell(
                "code-diff-new-ln",
                line.new_line,
                DiffSide::Modified,
            ))
        })
        .when(cfg.show_line_numbers && single_column, |el| {
            el.child(num_cell("code-diff-ln", primary_line_no, primary_side))
        })
        .when(
            cfg.change_indicator == DiffChangeIndicator::Signs
                || (!single_column && cfg.change_indicator == DiffChangeIndicator::Bars),
            |el| {
                el.child(
                    div()
                        .w(px(14.))
                        .flex_shrink_0()
                        .text_center()
                        .font_family(MONO_FONT)
                        .text_size(px(Metrics::TYPE_DESC))
                        .line_height(px(LINE_HEIGHT_PX))
                        .text_color(colors.sign_color)
                        .child(colors.sign_char),
                )
            },
        )
        .child(code_el);

    let anns = collect_annotations_for_line(
        &cfg.overlays,
        doc.path(),
        line.old_line,
        line.new_line,
        line.kind,
    );
    if !anns.is_empty()
        && let Some(render_ann) = &cfg.render_annotation
    {
        let mut ann_stack = v_flex().w_full().min_w_0().gap(px(8.));
        for ann in anns {
            ann_stack = ann_stack.child(render_ann(ann, window, cx));
        }
        let scroll_w = f32::from(cfg.horizontal_scroll.bounds().size.width);
        let avail_w = if scroll_w > 0.0 {
            scroll_w
        } else {
            f32::from(window.viewport_size().width)
        };
        let left_pad = unified_gutter_width(cfg, single_column).min((avail_w - 320.0).max(16.0));
        return v_flex()
            .w_full()
            .min_w_0()
            .child(line_row)
            .child(render_annotation_tray(left_pad, ann_stack, cfg, palette))
            .into_any_element();
    }

    line_row.into_any_element()
}

fn split_cell_size<E: Styled>(el: E, side: DiffSide, cfg: &RenderConfig) -> E {
    let el = el.overflow_hidden();
    if cfg.split_viewport_w > 1.0 && side == DiffSide::Original {
        el.w(px(cfg.split_left_w)).flex_shrink_0()
    } else if side == DiffSide::Original {
        el.w(relative(cfg.split_ratio)).flex_shrink_0()
    } else {
        el.flex_1().min_w_0()
    }
}

#[allow(clippy::too_many_arguments)]
fn render_split_side_cell(
    row_ix: usize,
    row_id_tag: &'static str,
    id_suffix: &'static str,
    side: DiffSide,
    doc: &DiffDocument,
    segment_ix: usize,
    line_ix: Option<usize>,
    highlighted: Option<&HighlightedDocument>,
    state_entity: &Entity<DiffState>,
    cfg: &Rc<RenderConfig>,
    palette: ThemePalette,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let Some(line_ix) = line_ix else {
        return split_cell_size(div(), side, cfg)
            .min_h(px(LINE_HEIGHT_PX))
            .bg(palette.surface)
            .debug_selector(move || format!("{row_id_tag}-{row_ix}"))
            .into_any_element();
    };
    let line = &doc.segments()[segment_ix].lines[line_ix];

    let line_no = match side {
        DiffSide::Original => line.old_line,
        DiffSide::Modified => line.new_line,
    };
    let colors = resolve_line_colors(line.kind, palette);
    let selected =
        line_no.is_some_and(|n| state_entity.read(cx).is_line_selected(doc.path(), side, n));
    let dec_bg = if cfg.overlays.decorations.is_empty() {
        None
    } else {
        line_no.and_then(|n| cfg.overlays.decoration_bg(doc.path(), side, n))
    };
    let effective_bg = if selected {
        palette.info_bg
    } else if let Some(bg) = dec_bg {
        bg
    } else {
        colors.row_bg
    };
    let hover_bg = resolve_hover_bg(effective_bg, palette);

    let markers: Vec<&DiffGutterMarker> = if cfg.overlays.gutter_markers.is_empty() {
        Vec::new()
    } else {
        line_no
            .and_then(|n| {
                cfg.overlays.gutter_markers.get(&LineAnchorKey {
                    path: doc.path().clone(),
                    side,
                    line: n,
                })
            })
            .map(|v| v.iter().collect())
            .unwrap_or_default()
    };
    let marker_slot = render_marker_slot(
        markers,
        cfg.overlays.max_markers_per_side(),
        cfg,
        window,
        cx,
    );

    let hover_line = matches!(
        cfg.hover_highlight,
        DiffHoverHighlight::Line | DiffHoverHighlight::Both
    );
    let hover_line_number = matches!(
        cfg.hover_highlight,
        DiffHoverHighlight::LineNumber | DiffHoverHighlight::Both
    );

    let cell_group = SharedString::from(format!("{row_id_tag}-grp-{row_ix}"));
    let show_marker_col = !cfg.overlays.gutter_markers.is_empty();
    let add_target = cfg
        .on_add_annotation
        .as_ref()
        .zip(line_no.map(|num| DiffLinePosition::new(doc.path().clone(), side, num)));
    let add_btn = render_gutter_add_button(
        (id_suffix, row_ix),
        cell_group.clone(),
        selected,
        add_target,
        state_entity,
        palette,
    );

    let entity_sel = state_entity.clone();
    let path_sel = doc.path().clone();
    let ln_id = match side {
        DiffSide::Original => "code-diff-split-old-ln",
        DiffSide::Modified => "code-diff-split-new-ln",
    };

    let split_shift_x = if cfg.soft_wrap {
        None
    } else {
        Some(match side {
            DiffSide::Original => {
                f32::from(-cfg.left_scroll.offset().x).clamp(0.0, cfg.left_overflow)
            }
            DiffSide::Modified => {
                f32::from(-cfg.right_scroll.offset().x).clamp(0.0, cfg.right_overflow)
            }
        })
    };
    let code_el = build_code_element(
        line,
        side,
        segment_ix,
        line_ix,
        cfg.syntax_highlight,
        highlighted,
        colors.emphasis_bg,
        cfg.soft_wrap,
        split_shift_x,
        palette,
    );
    let code_slot = div()
        .flex()
        .flex_1()
        .min_w_0()
        .overflow_hidden()
        .child(code_el)
        .into_any_element();

    let cell = h_flex()
        .id((row_id_tag, row_ix))
        .debug_selector(move || format!("{row_id_tag}-{row_ix}"))
        .group(cell_group)
        .min_h(px(LINE_HEIGHT_PX))
        .items_start()
        .bg(effective_bg)
        .when(hover_line && !selected, |el| {
            el.hover(move |s| s.bg(hover_bg))
        })
        .when(cfg.change_indicator == DiffChangeIndicator::Bars, |el| {
            el.child(
                div()
                    .w(px(3.))
                    .h_full()
                    .min_h(px(LINE_HEIGHT_PX))
                    .flex_shrink_0()
                    .bg(colors.bar_color),
            )
        })
        .child(add_btn)
        .when(show_marker_col, |el| el.child(marker_slot))
        .when(cfg.show_line_numbers, |el| {
            el.child(
                div()
                    .id((ln_id, row_ix))
                    .w(px(LINE_NUM_WIDTH_PX))
                    .flex_shrink_0()
                    .pr(px(8.))
                    .text_right()
                    .whitespace_nowrap()
                    .font_family(MONO_FONT)
                    .text_size(px(Metrics::TYPE_DESC))
                    .line_height(px(LINE_HEIGHT_PX))
                    .text_color(if selected {
                        palette.fg
                    } else {
                        palette.fg_subtle
                    })
                    .when_some(line_no, |cell, n| {
                        cell.cursor_pointer()
                            .when(hover_line_number, |el| {
                                el.hover(move |s| s.bg(palette.hover).text_color(palette.fg))
                            })
                            .on_click(move |ev, _window, cx| {
                                let shift = ev.modifiers().shift;
                                entity_sel.update(cx, |s, cx| {
                                    s.select_line_click(
                                        DiffLinePosition::new(path_sel.clone(), side, n),
                                        shift,
                                        cx,
                                    );
                                });
                            })
                            .child(n.to_string())
                    }),
            )
        })
        .when(cfg.change_indicator == DiffChangeIndicator::Signs, |el| {
            el.child(
                div()
                    .w(px(14.))
                    .flex_shrink_0()
                    .text_center()
                    .font_family(MONO_FONT)
                    .text_size(px(Metrics::TYPE_DESC))
                    .line_height(px(LINE_HEIGHT_PX))
                    .text_color(colors.sign_color)
                    .child(colors.sign_char),
            )
        })
        .child(code_slot);
    split_cell_size(cell, side, cfg).into_any_element()
}

struct SplitAnnotationEntry<'a> {
    side: DiffSide,
    ann: &'a DiffAnnotation,
}

#[allow(clippy::too_many_arguments)]
fn render_split_line_row(
    row_ix: usize,
    doc: &DiffDocument,
    segment_ix: usize,
    left_line_ix: Option<usize>,
    right_line_ix: Option<usize>,
    highlighted: Option<&HighlightedDocument>,
    state_entity: &Entity<DiffState>,
    cfg: &Rc<RenderConfig>,
    palette: ThemePalette,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let lines = &doc.segments()[segment_ix].lines;
    let left_line = left_line_ix.map(|i| &lines[i]);
    let right_line = right_line_ix.map(|i| &lines[i]);

    let left_cell = render_split_side_cell(
        row_ix,
        "code-diff-split-left-row",
        "code-diff-split-add-left",
        DiffSide::Original,
        doc,
        segment_ix,
        left_line_ix,
        highlighted,
        state_entity,
        cfg,
        palette,
        window,
        cx,
    );
    let right_cell = render_split_side_cell(
        row_ix,
        "code-diff-split-right-row",
        "code-diff-split-add-right",
        DiffSide::Modified,
        doc,
        segment_ix,
        right_line_ix,
        highlighted,
        state_entity,
        cfg,
        palette,
        window,
        cx,
    );

    let split_row = h_flex()
        .relative()
        .w_full()
        .min_w_0()
        .items_stretch()
        .child(left_cell)
        .child(div().w(px(1.)).flex_shrink_0().bg(palette.border_subtle))
        .child(right_cell)
        .when(cfg.split_viewport_w > 1.0, |el| {
            let state_start = state_entity.clone();
            let state_reset = state_entity.clone();
            let viewport_w = cfg.split_viewport_w;
            let min_ratio = cfg.split_min_ratio;
            let max_ratio = cfg.split_max_ratio;
            el.child(vertical_resize_handle(
                SharedString::from(format!("code-diff-split-resize-{row_ix}")),
                ResizeHandleAnchor::Left(cfg.split_left_w),
                cfg.resizing_split,
                palette,
                move |start_x, _, cx| {
                    state_start.update(cx, |state, cx| {
                        state.begin_split_resize(start_x, viewport_w, min_ratio, max_ratio, cx);
                    });
                },
                move |_, cx| {
                    state_reset.update(cx, |state, cx| {
                        state.set_split_ratio(SPLIT_RATIO_DEFAULT, cx);
                    });
                },
            ))
        });

    let mut anns: Vec<SplitAnnotationEntry<'_>> = Vec::new();
    let mut has_original = false;
    if !cfg.overlays.line_annotations.is_empty() {
        if let Some(old_n) = left_line.and_then(|l| l.old_line)
            && let Some(found) = cfg.overlays.line_annotations.get(&LineAnchorKey {
                path: doc.path().clone(),
                side: DiffSide::Original,
                line: old_n,
            })
        {
            has_original = true;
            anns.extend(found.iter().map(|ann| SplitAnnotationEntry {
                side: DiffSide::Original,
                ann,
            }));
        }
        if let Some(new_n) = right_line.and_then(|l| l.new_line)
            && let Some(found) = cfg.overlays.line_annotations.get(&LineAnchorKey {
                path: doc.path().clone(),
                side: DiffSide::Modified,
                line: new_n,
            })
        {
            anns.extend(found.iter().map(|ann| SplitAnnotationEntry {
                side: DiffSide::Modified,
                ann,
            }));
        }
    }

    if !anns.is_empty()
        && let Some(render_ann) = &cfg.render_annotation
    {
        let mut ann_stack = v_flex().w_full().min_w_0().gap(px(8.));
        for entry in anns {
            let side_label = match entry.side {
                DiffSide::Original => "Original",
                DiffSide::Modified => "Modified",
            };
            ann_stack = ann_stack.child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .gap(px(6.))
                    .when(has_original, |el| {
                        el.child(h_flex().child(neutral_badge(side_label, palette)))
                    })
                    .child(render_ann(entry.ann, window, cx)),
            );
        }
        return v_flex()
            .w_full()
            .min_w_0()
            .child(split_row)
            .child(render_annotation_tray(16.0, ann_stack, cfg, palette))
            .into_any_element();
    }

    split_row.into_any_element()
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use gpui::{AppContext as _, Context, Modifiers, MouseButton, Render, TestAppContext, point};
    use gpui_component::Root;

    use super::*;
    use crate::test_support::draw_frames;

    #[test]
    fn resolve_hover_bg_preserves_diff_hue_and_handles_transparent_rows() {
        for mode in [ThemeMode::Dark, ThemeMode::Light] {
            let palette = ThemePalette::for_mode(mode);
            let ctx_hover = resolve_hover_bg(gpui::transparent_black(), palette);
            assert_eq!(ctx_hover, palette.hover);

            let add_hover = resolve_hover_bg(palette.diff_add_bg, palette);
            assert_ne!(add_hover, palette.hover);
            assert_ne!(add_hover, palette.diff_add_bg);
            assert_eq!(add_hover, palette.diff_add_bg.blend(palette.hover));

            let del_hover = resolve_hover_bg(palette.diff_del_bg, palette);
            assert_ne!(del_hover, palette.hover);
            assert_ne!(del_hover, palette.diff_del_bg);
            assert_eq!(del_hover, palette.diff_del_bg.blend(palette.hover));
        }
    }

    struct HoverProbeView {
        diff_state: Entity<DiffState>,
    }

    impl Render for HoverProbeView {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(
                Diff::new(&self.diff_state)
                    .size_full()
                    .syntax_highlight(false),
            )
        }
    }

    #[gpui::test]
    async fn diff_code_line_hover_notifies_view_on_mouse_move(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
        });
        let doc = DiffDocument::from_snapshots(
            "src/hover.rs",
            None,
            DiffFileStatus::Modified,
            "rust",
            "fn alpha() { let x = 1; }\n",
            "fn alpha() { let x = 2; }\n",
        );
        let notify_count = Rc::new(Cell::new(0usize));
        let notify_for_probe = Rc::clone(&notify_count);
        let (_root, visual_cx) = cx.add_window_view(move |window, cx| {
            let diff_state = cx.new(|cx| DiffState::new(vec![doc], cx));
            let probe = cx.new(|_| HoverProbeView { diff_state });
            cx.observe(&probe, move |_, _, _| {
                notify_for_probe.set(notify_for_probe.get() + 1);
            })
            .detach();
            Root::new(probe, window, cx)
        });
        draw_frames(visual_cx, 3);
        let before_hover = notify_count.get();

        // Point inside the code text area of row 1 (past the 141px gutter and below the 38px file header).
        visual_cx.simulate_mouse_move(point(px(320.), px(46.)), None, Modifiers::default());
        assert_eq!(
            notify_count.get(),
            before_hover + 1,
            "entering the code text area must notify the enclosing view once"
        );
        visual_cx.simulate_mouse_move(point(px(340.), px(46.)), None, Modifiers::default());
        assert_eq!(
            notify_count.get(),
            before_hover + 1,
            "moving within the same row must not notify again"
        );
        visual_cx.simulate_mouse_move(point(px(320.), px(200.)), None, Modifiers::default());
        assert_eq!(
            notify_count.get(),
            before_hover + 2,
            "leaving the code text area must notify the enclosing view once"
        );
    }

    struct HeaderOverlapProbeView {
        diff_state: Entity<DiffState>,
    }

    impl Render for HeaderOverlapProbeView {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(
                Diff::new(&self.diff_state)
                    .size_full()
                    .syntax_highlight(false)
                    .render_header_suffix(|_, _, _| div().h(px(24.)).w(px(80.)).into_any_element()),
            )
        }
    }

    #[gpui::test]
    async fn expanded_file_header_does_not_overlap_following_row(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
        });
        let doc_a = DiffDocument::from_snapshots(
            "backend/a.go",
            None,
            DiffFileStatus::Modified,
            "go",
            "package a\nfunc a() {}\n",
            "package a\nfunc a() { return }\n",
        );
        let doc_b = DiffDocument::from_snapshots(
            "backend/internal/api/reviews.go",
            None,
            DiffFileStatus::Modified,
            "go",
            "package api\nfunc old() {}\n",
            "package api\nfunc new() {}\n",
        );
        let mut diff_state_slot: Option<Entity<DiffState>> = None;
        let (_root, visual_cx) = cx.add_window_view(|window, cx| {
            let diff_state = cx.new(|cx| DiffState::new(vec![doc_a, doc_b], cx));
            diff_state_slot = Some(diff_state.clone());
            let probe = cx.new(|_| HeaderOverlapProbeView { diff_state });
            Root::new(probe, window, cx)
        });
        draw_frames(visual_cx, 3);

        let diff_state = diff_state_slot.expect("diff state initialized");
        let list_state = visual_cx.update(|_, cx| diff_state.read(cx).list_state());
        let doc_b_header_row = visual_cx.update(|_, cx| {
            diff_state
                .read(cx)
                .file_header_row(&"backend/internal/api/reviews.go".into())
                .expect("doc_b header row")
        });
        assert!(
            doc_b_header_row > 1,
            "doc_a must stay expanded so doc_b hits the spaced pt(8) header branch"
        );
        assert_eq!(
            doc_b_header_row, 4,
            "doc_a has 1 header + 3 unified lines so doc_b header must sit at row 4"
        );
        let expanded_header_bounds = visual_cx
            .debug_bounds("code-diff-file-header-4")
            .expect("rendered expanded doc_b header bounds");
        let expanded_next_bounds = list_state
            .bounds_for_item(doc_b_header_row + 1)
            .expect("bounds for row after expanded doc_b header");
        assert!(
            expanded_header_bounds.bottom() <= expanded_next_bounds.top(),
            "spaced file header bottom ({:?}) overlaps next row top ({:?})",
            expanded_header_bounds.bottom(),
            expanded_next_bounds.top()
        );

        visual_cx.update(|_, cx| {
            diff_state.update(cx, |s, cx| {
                s.toggle_file_collapsed(0, cx);
            });
        });
        draw_frames(visual_cx, 3);
        let header_bounds = visual_cx
            .debug_bounds("code-diff-file-header-1")
            .expect("collapsed-preceded header bounds for row 1 recorded");
        let next_row_bounds = list_state
            .bounds_for_item(2)
            .expect("bounds for row 2 recorded");

        assert!(
            header_bounds.bottom() <= next_row_bounds.top(),
            "expanded file header bottom ({:?}) overlaps next row top ({:?})",
            header_bounds.bottom(),
            next_row_bounds.top()
        );
    }

    #[gpui::test]
    async fn split_diff_keeps_ratio_scrolls_per_side_and_resizes_divider(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
        });
        let long_left = format!("let before = \"{}\";\n", "L".repeat(160));
        let long_right = format!("let after = \"{}\";\n", "R".repeat(180));
        let doc = DiffDocument::from_snapshots(
            "src/split.rs",
            None,
            DiffFileStatus::Modified,
            "rust",
            &long_left,
            &long_right,
        );
        let diff_state_slot: Rc<RefCell<Option<Entity<DiffState>>>> = Rc::new(RefCell::new(None));
        let slot_for_view = Rc::clone(&diff_state_slot);
        let (_root, visual_cx) = cx.add_window_view(move |window, cx| {
            let diff_state = cx.new(|cx| {
                let mut state = DiffState::new(vec![doc], cx);
                state.set_mode(DiffMode::Split, cx);
                state
            });
            *slot_for_view.borrow_mut() = Some(diff_state.clone());
            let probe = cx.new(|_| HoverProbeView { diff_state });
            Root::new(probe, window, cx)
        });
        visual_cx.simulate_resize(size(px(800.), px(400.)));
        draw_frames(visual_cx, 4);

        let diff_state = diff_state_slot
            .borrow()
            .clone()
            .expect("diff state initialized");
        let left_bounds = visual_cx
            .debug_bounds("code-diff-split-left-row-1")
            .expect("left split cell bounds");
        let right_bounds = visual_cx
            .debug_bounds("code-diff-split-right-row-1")
            .expect("right split cell bounds");
        assert!(
            (f32::from(left_bounds.size.width) - 400.0).abs() <= 2.0,
            "left split cell should stay near 50% of 800px, got {:?}",
            left_bounds.size.width
        );
        assert!(
            f32::from(right_bounds.right()) <= 801.0,
            "right split cell must stay inside 800px viewport, got {:?}",
            right_bounds.right()
        );

        let (left_scroll, right_scroll) = visual_cx.update(|_, cx| {
            let s = diff_state.read(cx);
            (s.left_scroll(), s.right_scroll())
        });
        assert!(left_scroll.max_offset().x > px(0.));
        assert!(right_scroll.max_offset().x > px(0.));
        visual_cx.simulate_event(gpui::ScrollEvent {
            position: left_bounds.center(),
            delta: gpui::ScrollDelta::Pixels(point(px(-120.), px(0.))),
            touch_phase: gpui::TouchPhase::Moved,
            ..Default::default()
        });
        draw_frames(visual_cx, 2);
        assert!(
            left_scroll.offset().x < px(0.),
            "horizontal wheel scroll over left pane must scroll left_scroll, got {:?}",
            left_scroll.offset().x
        );
        assert_eq!(
            right_scroll.offset().x,
            px(0.),
            "horizontal wheel scroll over left pane must leave right_scroll untouched"
        );

        visual_cx.update(|_, cx| {
            diff_state.update(cx, |s, cx| {
                s.set_split_ratio(0.3, cx);
            });
        });
        draw_frames(visual_cx, 3);
        let resized_left = visual_cx
            .debug_bounds("code-diff-split-left-row-1")
            .expect("resized left cell bounds");
        assert!(
            (f32::from(resized_left.size.width) - 240.0).abs() <= 2.0,
            "left cell should follow 0.3 split ratio at 800px, got {:?}",
            resized_left.size.width
        );

        let divider_center = point(resized_left.right(), resized_left.center().y);
        visual_cx.simulate_mouse_down(divider_center, MouseButton::Left, Modifiers::default());
        visual_cx.simulate_mouse_move(
            point(px(560.), divider_center.y),
            Some(MouseButton::Left),
            Modifiers::default(),
        );
        visual_cx.simulate_mouse_up(
            point(px(560.), divider_center.y),
            MouseButton::Left,
            Modifiers::default(),
        );
        draw_frames(visual_cx, 2);
        let ratio_after_drag = visual_cx.update(|_, cx| diff_state.read(cx).split_ratio());
        assert!(
            (ratio_after_drag - 0.7).abs() < 0.03,
            "dragging split divider to x=560 at 800px should set ratio near 0.7, got {ratio_after_drag}"
        );

        let dragged_left = visual_cx
            .debug_bounds("code-diff-split-left-row-1")
            .expect("dragged left cell bounds");
        let reset_center = point(dragged_left.right(), dragged_left.center().y);
        visual_cx.simulate_event(gpui::MouseDownEvent {
            button: MouseButton::Left,
            position: reset_center,
            modifiers: Modifiers::none(),
            click_count: 2,
            first_mouse: false,
        });
        draw_frames(visual_cx, 2);
        let ratio_after_double_click = visual_cx.update(|_, cx| diff_state.read(cx).split_ratio());
        assert!(
            (ratio_after_double_click - SPLIT_RATIO_DEFAULT).abs() < 0.01,
            "double-click must reset split ratio to 0.5, got {ratio_after_double_click}"
        );
    }

    #[test]
    fn split_file_display_path_separates_name_and_dir() {
        struct PathCase {
            name: &'static str,
            input: &'static str,
            expected_dir: Option<&'static str>,
            expected_name: &'static str,
        }

        let cases = [
            PathCase {
                name: "root file",
                input: "README.md",
                expected_dir: None,
                expected_name: "README.md",
            },
            PathCase {
                name: "single directory",
                input: "api/openapi.yaml",
                expected_dir: Some("api"),
                expected_name: "openapi.yaml",
            },
            PathCase {
                name: "deep path",
                input: "backend/internal/api/reviews.go",
                expected_dir: Some("backend/internal/api"),
                expected_name: "reviews.go",
            },
            PathCase {
                name: "leading slash only",
                input: "/main.rs",
                expected_dir: None,
                expected_name: "/main.rs",
            },
            PathCase {
                name: "trailing slash",
                input: "dir/",
                expected_dir: None,
                expected_name: "dir/",
            },
        ];

        for case in cases {
            let parts = split_file_display_path(case.input);
            assert_eq!(parts.dir, case.expected_dir, "case '{}' dir", case.name);
            assert_eq!(parts.name, case.expected_name, "case '{}' name", case.name);
        }
    }

    struct HeaderClickProbeView {
        diff_state: Entity<DiffState>,
        suffix_clicks: Rc<Cell<usize>>,
    }

    impl Render for HeaderClickProbeView {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            let clicks = Rc::clone(&self.suffix_clicks);
            div().size_full().child(
                Diff::new(&self.diff_state)
                    .size_full()
                    .syntax_highlight(false)
                    .render_header_suffix(move |_, _, _| {
                        let clicks = Rc::clone(&clicks);
                        div()
                            .id("probe-header-suffix")
                            .h(px(24.))
                            .w(px(80.))
                            .on_click(move |_, _, _| {
                                clicks.set(clicks.get() + 1);
                            })
                            .into_any_element()
                    }),
            )
        }
    }

    #[gpui::test]
    async fn clicking_header_left_toggles_collapse_and_suffix_does_not(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
        });
        let doc = DiffDocument::from_snapshots(
            "backend/internal/api/reviews.go",
            None,
            DiffFileStatus::Modified,
            "go",
            "package api\nfunc old() {}\n",
            "package api\nfunc new() {}\n",
        );
        let suffix_clicks = Rc::new(Cell::new(0usize));
        let clicks_for_view = Rc::clone(&suffix_clicks);
        let diff_state_slot: Rc<RefCell<Option<Entity<DiffState>>>> = Rc::new(RefCell::new(None));
        let slot_for_view = Rc::clone(&diff_state_slot);
        let (_root, visual_cx) = cx.add_window_view(move |window, cx| {
            let diff_state = cx.new(|cx| DiffState::new(vec![doc], cx));
            *slot_for_view.borrow_mut() = Some(diff_state.clone());
            let probe = cx.new(|_| HeaderClickProbeView {
                diff_state,
                suffix_clicks: clicks_for_view,
            });
            Root::new(probe, window, cx)
        });
        draw_frames(visual_cx, 3);

        let diff_state = diff_state_slot
            .borrow()
            .clone()
            .expect("diff state initialized");
        let bounds = visual_cx
            .debug_bounds("code-diff-file-header-0")
            .expect("header bounds for row 0 recorded");
        let mid_y = bounds.origin.y + bounds.size.height / 2.0;

        // Click suffix button on right side: must increment suffix_clicks and stay expanded.
        visual_cx.simulate_click(point(bounds.right() - px(40.), mid_y), Modifiers::default());
        draw_frames(visual_cx, 2);
        assert_eq!(suffix_clicks.get(), 1);
        let collapsed_after_suffix = visual_cx.update(|_, cx| {
            diff_state
                .read(cx)
                .is_file_collapsed(&"backend/internal/api/reviews.go".into())
        });
        assert!(
            !collapsed_after_suffix,
            "clicking suffix must not collapse file"
        );

        // Click open middle space of left header region: must collapse the file.
        visual_cx.simulate_click(
            point(bounds.origin.x + bounds.size.width / 2.0, mid_y),
            Modifiers::default(),
        );
        draw_frames(visual_cx, 2);
        let collapsed_after_header = visual_cx.update(|_, cx| {
            diff_state
                .read(cx)
                .is_file_collapsed(&"backend/internal/api/reviews.go".into())
        });
        assert!(
            collapsed_after_header,
            "clicking left header region must collapse file"
        );
    }

    #[test]
    fn renamed_file_header_labels_include_full_old_and_new_paths() {
        let doc = DiffDocument::from_snapshots(
            "pkg/new/service.go",
            Some("pkg/old/handler.go".to_string()),
            DiffFileStatus::Renamed,
            "go",
            "package old\n",
            "package new\n",
        );
        let labels = file_header_labels(&doc);
        assert_eq!(labels.primary, "service.go");
        assert_eq!(
            labels.secondary.as_deref(),
            Some("pkg/old/handler.go -> pkg/new/service.go")
        );
        assert_eq!(
            labels.tooltip.as_ref(),
            "pkg/old/handler.go -> pkg/new/service.go"
        );
    }

    struct SoftWrapProbeView {
        diff_state: Entity<DiffState>,
    }

    impl Render for SoftWrapProbeView {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(
                Diff::new(&self.diff_state)
                    .size_full()
                    .syntax_highlight(false)
                    .soft_wrap(true),
            )
        }
    }

    struct AnnotationProbeView {
        diff_state: Entity<DiffState>,
        annotations: Vec<DiffAnnotation>,
        ann_clicks: Rc<Cell<usize>>,
    }

    impl Render for AnnotationProbeView {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            let clicks = Rc::clone(&self.ann_clicks);
            div().size_full().child(
                Diff::new(&self.diff_state)
                    .size_full()
                    .syntax_highlight(false)
                    .annotations(self.annotations.clone())
                    .render_annotation(move |_, _, _| {
                        let clicks = Rc::clone(&clicks);
                        div()
                            .id("probe-ann-btn")
                            .debug_selector(|| "probe-ann-btn".to_string())
                            .w_full()
                            .h(px(32.))
                            .on_click(move |_, _, _| {
                                clicks.set(clicks.get() + 1);
                            })
                            .into_any_element()
                    }),
            )
        }
    }

    #[gpui::test]
    async fn vertical_scrollbar_keeps_full_height_hint_after_layout_and_resize(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            gpui_component::init(cx);
        });
        let mut before = String::new();
        let mut after = String::new();
        for i in 1..=400 {
            before.push_str(&format!("let line_{i} = {i};\n"));
            if i == 1 || i == 400 {
                after.push_str(&format!("let line_{i} = {};\n", i + 1));
            } else {
                after.push_str(&format!("let line_{i} = {i};\n"));
            }
        }
        let doc = DiffDocument::from_snapshots(
            "src/long.rs",
            None,
            DiffFileStatus::Modified,
            "rust",
            &before,
            &after,
        );
        let diff_state_slot: Rc<RefCell<Option<Entity<DiffState>>>> = Rc::new(RefCell::new(None));
        let slot_for_view = Rc::clone(&diff_state_slot);
        let (_root, visual_cx) = cx.add_window_view(move |window, cx| {
            let diff_state = cx.new(|cx| {
                let mut s = DiffState::new(vec![doc], cx);
                s.set_context_lines(None, cx);
                s
            });
            *slot_for_view.borrow_mut() = Some(diff_state.clone());
            let probe = cx.new(|_| HoverProbeView { diff_state });
            Root::new(probe, window, cx)
        });
        visual_cx.simulate_resize(size(px(800.), px(400.)));
        draw_frames(visual_cx, 4);

        let diff_state = diff_state_slot
            .borrow()
            .clone()
            .expect("diff state initialized");
        let list_state = visual_cx.update(|_, cx| diff_state.read(cx).list_state());
        let max_initial = list_state.max_offset_for_scrollbar().y;
        assert!(
            max_initial > px(6000.),
            "initial max scrollbar offset must reflect unmeasured rows, got {max_initial:?}"
        );

        visual_cx.simulate_resize(size(px(640.), px(400.)));
        draw_frames(visual_cx, 4);
        let max_after_resize = list_state.max_offset_for_scrollbar().y;
        assert!(
            max_after_resize > px(6000.),
            "max scrollbar offset must keep row hints after width resize, got {max_after_resize:?}"
        );

        visual_cx.update(|_, cx| {
            diff_state.update(cx, |s, cx| {
                s.restore_top_anchor(
                    &crate::ui::code_diff::DiffTopAnchor {
                        anchor: crate::ui::code_diff::DiffRowAnchor::Line(DiffLinePosition::new(
                            "src/long.rs",
                            DiffSide::Modified,
                            200,
                        )),
                        offset_in_item: px(0.),
                        mode: DiffMode::Unified,
                    },
                    true,
                    cx,
                );
            });
        });
        draw_frames(visual_cx, 4);
        let cur_offset = -list_state.scroll_px_offset_for_scrollbar().y;
        let max_mid = list_state.max_offset_for_scrollbar().y;
        let fraction = f32::from(cur_offset) / f32::from(max_mid);
        assert!(
            (0.4..0.6).contains(&fraction),
            "scrolling to line 200 of 400 must sit near 50% of scrollbar (cur={cur_offset:?}, max={max_mid:?}, fraction={fraction:.2})"
        );
    }

    #[gpui::test]
    async fn split_divider_does_not_occlude_file_header_or_annotation_tray(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            gpui_component::init(cx);
        });
        let doc = DiffDocument::from_snapshots(
            "src/tray.rs",
            None,
            DiffFileStatus::Modified,
            "rust",
            "let a = 1;\n",
            "let a = 2;\n",
        );
        let ann = DiffAnnotation::line(
            "note-1",
            DiffLinePosition::new("src/tray.rs", DiffSide::Modified, 1),
        );
        let ann_clicks = Rc::new(Cell::new(0usize));
        let clicks_for_view = Rc::clone(&ann_clicks);
        let diff_state_slot: Rc<RefCell<Option<Entity<DiffState>>>> = Rc::new(RefCell::new(None));
        let slot_for_view = Rc::clone(&diff_state_slot);
        let (_root, visual_cx) = cx.add_window_view(move |window, cx| {
            let diff_state = cx.new(|cx| {
                let mut s = DiffState::new(vec![doc], cx);
                s.set_mode(DiffMode::Split, cx);
                s
            });
            *slot_for_view.borrow_mut() = Some(diff_state.clone());
            let probe = cx.new(|_| AnnotationProbeView {
                diff_state,
                annotations: vec![ann],
                ann_clicks: clicks_for_view,
            });
            Root::new(probe, window, cx)
        });
        visual_cx.simulate_resize(size(px(800.), px(400.)));
        draw_frames(visual_cx, 4);

        let diff_state = diff_state_slot
            .borrow()
            .clone()
            .expect("diff state initialized");
        let left_bounds = visual_cx
            .debug_bounds("code-diff-split-left-row-1")
            .expect("left split row bounds");
        let divider_x = left_bounds.right();
        let ann_btn_bounds = visual_cx
            .debug_bounds("probe-ann-btn")
            .expect("probe-ann-btn bounds");
        visual_cx.simulate_click(
            point(divider_x, ann_btn_bounds.center().y),
            Modifiers::default(),
        );
        draw_frames(visual_cx, 2);
        assert_eq!(
            ann_clicks.get(),
            1,
            "clicking inline annotation tray at divider seam must reach annotation button"
        );
        assert!(!visual_cx.update(|_, cx| diff_state.read(cx).is_resizing_split()));

        let hdr_bounds = visual_cx
            .debug_bounds("code-diff-file-header-0")
            .expect("file header bounds");
        visual_cx.simulate_click(
            point(divider_x, hdr_bounds.center().y),
            Modifiers::default(),
        );
        draw_frames(visual_cx, 2);
        let collapsed = visual_cx.update(|_, cx| {
            diff_state
                .read(cx)
                .is_file_collapsed(&SharedString::from("src/tray.rs"))
        });
        assert!(
            collapsed,
            "clicking file header at divider seam must toggle collapse"
        );
    }

    #[gpui::test]
    async fn split_narrow_viewport_clamps_ratio_and_soft_wrap_tracks_width(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            gpui_component::init(cx);
        });
        let doc = DiffDocument::from_snapshots(
            "src/narrow.rs",
            None,
            DiffFileStatus::Modified,
            "rust",
            "let before = \"value\";\n",
            "let after = \"value\";\n",
        );
        let diff_state_slot: Rc<RefCell<Option<Entity<DiffState>>>> = Rc::new(RefCell::new(None));
        let slot_for_view = Rc::clone(&diff_state_slot);
        let (_root, visual_cx) = cx.add_window_view(move |window, cx| {
            let diff_state = cx.new(|cx| {
                let mut s = DiffState::new(vec![doc], cx);
                s.set_mode(DiffMode::Split, cx);
                s.set_split_ratio(0.2, cx);
                s
            });
            *slot_for_view.borrow_mut() = Some(diff_state.clone());
            let probe = cx.new(|_| SoftWrapProbeView { diff_state });
            Root::new(probe, window, cx)
        });
        visual_cx.simulate_resize(size(px(320.), px(400.)));
        draw_frames(visual_cx, 4);

        let diff_state = diff_state_slot
            .borrow()
            .clone()
            .expect("diff state initialized");
        let left_bounds = visual_cx
            .debug_bounds("code-diff-split-left-row-1")
            .expect("narrow left cell bounds");
        let right_bounds = visual_cx
            .debug_bounds("code-diff-split-right-row-1")
            .expect("narrow right cell bounds");
        let min_pane =
            split_side_gutter_width(true, DiffChangeIndicator::Bars, 0) + SPLIT_MIN_CODE_WIDTH_PX;
        assert!(
            f32::from(left_bounds.size.width) >= min_pane - 1.0,
            "left pane must stay >= {min_pane}px at 320px width, got {:?}",
            left_bounds.size.width
        );
        assert!(
            f32::from(right_bounds.size.width) >= min_pane - 1.0,
            "right pane must stay >= {min_pane}px at 320px width, got {:?}",
            right_bounds.size.width
        );

        let tracked_w = visual_cx
            .update(|_, cx| f32::from(diff_state.read(cx).horizontal_scroll().bounds().size.width));
        assert!(
            (tracked_w - 320.0).abs() <= 2.0,
            "Split + soft_wrap(true) must track viewport width, got {tracked_w}"
        );
    }

    struct FramedProbeView {
        diff_state: Entity<DiffState>,
    }

    impl Render for FramedProbeView {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(
                div().w(px(500.)).h(px(300.)).child(
                    Diff::new(&self.diff_state)
                        .size_full()
                        .syntax_highlight(false),
                ),
            )
        }
    }

    #[gpui::test]
    async fn split_drag_continues_outside_diff_root(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
        });
        let doc = DiffDocument::from_snapshots(
            "src/drag.rs",
            None,
            DiffFileStatus::Modified,
            "rust",
            "let a = 1;\n",
            "let a = 2;\n",
        );
        let diff_state_slot: Rc<RefCell<Option<Entity<DiffState>>>> = Rc::new(RefCell::new(None));
        let slot_for_view = Rc::clone(&diff_state_slot);
        let (_root, visual_cx) = cx.add_window_view(move |window, cx| {
            let diff_state = cx.new(|cx| {
                let mut s = DiffState::new(vec![doc], cx);
                s.set_mode(DiffMode::Split, cx);
                s
            });
            *slot_for_view.borrow_mut() = Some(diff_state.clone());
            let probe = cx.new(|_| FramedProbeView { diff_state });
            Root::new(probe, window, cx)
        });
        visual_cx.simulate_resize(size(px(800.), px(500.)));
        draw_frames(visual_cx, 4);

        let diff_state = diff_state_slot
            .borrow()
            .clone()
            .expect("diff state initialized");
        let left_bounds = visual_cx
            .debug_bounds("code-diff-split-left-row-1")
            .expect("left cell bounds");
        let seam = point(left_bounds.right(), left_bounds.center().y);
        visual_cx.simulate_mouse_down(seam, MouseButton::Left, Modifiers::default());
        draw_frames(visual_cx, 2);
        // Move outside the 500x300 diff container (y=420) and release.
        visual_cx.simulate_mouse_move(
            point(px(350.), px(420.)),
            Some(MouseButton::Left),
            Modifiers::default(),
        );
        visual_cx.simulate_mouse_up(
            point(px(350.), px(420.)),
            MouseButton::Left,
            Modifiers::default(),
        );
        draw_frames(visual_cx, 2);

        let (ratio, resizing) = visual_cx.update(|_, cx| {
            let s = diff_state.read(cx);
            (s.split_ratio(), s.is_resizing_split())
        });
        assert!(
            ratio > 0.6,
            "drag moving outside diff root must keep updating ratio, got {ratio}"
        );
        assert!(!resizing, "mouse release outside diff root must end drag");

        // Same-frame down -> move -> up without intervening draw_frames must still resize and release.
        let left_bounds = visual_cx
            .debug_bounds("code-diff-split-left-row-1")
            .expect("left cell bounds before same-frame drag");
        let seam = point(left_bounds.right(), left_bounds.center().y);
        let target = point(left_bounds.right() - px(80.), left_bounds.center().y);
        visual_cx.simulate_mouse_down(seam, MouseButton::Left, Modifiers::default());
        visual_cx.simulate_mouse_move(target, Some(MouseButton::Left), Modifiers::default());
        visual_cx.simulate_mouse_up(target, MouseButton::Left, Modifiers::default());
        let (same_frame_ratio, same_frame_resizing) = visual_cx.update(|_, cx| {
            let s = diff_state.read(cx);
            (s.split_ratio(), s.is_resizing_split())
        });
        assert!(
            same_frame_ratio < ratio - 0.05,
            "same-frame drag must update ratio from {ratio}, got {same_frame_ratio}"
        );
        assert!(
            !same_frame_resizing,
            "same-frame mouse up must end split resize immediately"
        );

        // Non-dragging mouse move clears an active split resize.
        visual_cx.update(|_, cx| {
            diff_state.update(cx, |s, cx| {
                s.begin_split_resize(seam.x, 500.0, 0.2, 0.8, cx);
                assert!(s.is_resizing_split());
            });
        });
        visual_cx.simulate_mouse_move(point(px(10.), px(10.)), None, Modifiers::default());
        visual_cx.update(|_, cx| {
            assert!(!diff_state.read(cx).is_resizing_split());
        });
    }

    #[gpui::test]
    async fn split_multi_marker_gutter_preserves_min_code_width(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
        });
        let doc = DiffDocument::from_snapshots(
            "src/marked.rs",
            None,
            DiffFileStatus::Modified,
            "rust",
            "old line 1\n",
            "new line 1 with content\n",
        );

        struct MarkerProbeView {
            diff_state: Entity<DiffState>,
        }
        impl Render for MarkerProbeView {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> impl IntoElement {
                let markers = vec![
                    DiffGutterMarker::new(
                        "m1",
                        DiffLinePosition::new("src/marked.rs", DiffSide::Modified, 1),
                    ),
                    DiffGutterMarker::new(
                        "m2",
                        DiffLinePosition::new("src/marked.rs", DiffSide::Modified, 1),
                    ),
                ];
                div().size_full().child(
                    div().w(px(500.)).h(px(300.)).child(
                        Diff::new(&self.diff_state)
                            .size_full()
                            .syntax_highlight(false)
                            .gutter_markers(markers)
                            .render_gutter_marker(|_, _, _| div().w(px(20.)).h(px(20.))),
                    ),
                )
            }
        }

        let (_root, visual_cx) = cx.add_window_view(move |window, cx| {
            let diff_state = cx.new(|cx| {
                let mut s = DiffState::new(vec![doc], cx);
                s.set_mode(DiffMode::Split, cx);
                // Force split ratio near the right edge so only the clamped minimum width protects code.
                s.begin_split_resize(px(250.), 500.0, 0.2, 0.8, cx);
                s.update_split_resize(
                    &gpui::MouseMoveEvent {
                        position: point(px(500.), px(100.)),
                        pressed_button: Some(MouseButton::Left),
                        modifiers: gpui::Modifiers::none(),
                    },
                    cx,
                );
                s.end_split_resize(cx);
                s
            });
            let probe = cx.new(|_| MarkerProbeView { diff_state });
            Root::new(probe, window, cx)
        });
        visual_cx.simulate_resize(size(px(500.), px(300.)));
        draw_frames(visual_cx, 3);
        let right_code_w = visual_cx
            .debug_bounds("code-diff-split-right-row-1")
            .expect("split right cell bounds")
            .size
            .width;
        // #940: Independently derive minimum width (bar 3 + add 20 + 2 markers with gap 42 + line num 48 + code 48 = 161px).
        let expected_min = 3.0 + 20.0 + 42.0 + 48.0 + 48.0;
        assert!(
            f32::from(right_code_w) >= expected_min - 1.0,
            "multi-marker split cell must reserve code width >= {expected_min}, got {right_code_w:?}"
        );
    }

    #[test]
    fn max_markers_unified_counts_only_shared_context_rows() {
        let doc = DiffDocument::from_snapshots(
            "src/ctx.rs",
            None,
            DiffFileStatus::Modified,
            "rust",
            "line 1\nline 2\nline 3\n",
            "line 1\nline 2 changed\nline 3\n",
        );
        let unrelated = OverlayIndex::build(
            Vec::new(),
            vec![
                DiffGutterMarker::new(
                    "left-1",
                    DiffLinePosition::new("src/ctx.rs", DiffSide::Original, 1),
                ),
                DiffGutterMarker::new(
                    "right-3",
                    DiffLinePosition::new("src/ctx.rs", DiffSide::Modified, 3),
                ),
            ],
            Vec::new(),
        );
        assert_eq!(unrelated.max_markers_unified(std::slice::from_ref(&doc)), 1);

        let shared = OverlayIndex::build(
            Vec::new(),
            vec![
                DiffGutterMarker::new(
                    "left-1",
                    DiffLinePosition::new("src/ctx.rs", DiffSide::Original, 1),
                ),
                DiffGutterMarker::new(
                    "right-1",
                    DiffLinePosition::new("src/ctx.rs", DiffSide::Modified, 1),
                ),
            ],
            Vec::new(),
        );
        assert_eq!(shared.max_markers_unified(std::slice::from_ref(&doc)), 2);

        // #917: Shifted context row pairs old_line=2 with new_line=3.
        let shifted = DiffDocument::from_snapshots(
            "src/shifted.rs",
            None,
            DiffFileStatus::Modified,
            "rust",
            "header\nkeep\n",
            "header\ninserted\nkeep\n",
        );
        let shifted_markers = OverlayIndex::build(
            Vec::new(),
            vec![
                DiffGutterMarker::new(
                    "orig-2",
                    DiffLinePosition::new("src/shifted.rs", DiffSide::Original, 2),
                ),
                DiffGutterMarker::new(
                    "mod-3",
                    DiffLinePosition::new("src/shifted.rs", DiffSide::Modified, 3),
                ),
            ],
            Vec::new(),
        );
        assert_eq!(
            shifted_markers.max_markers_unified(std::slice::from_ref(&shifted)),
            2
        );

        // #917: Deleted line 2 and Added line 2 sit on separate Unified rows.
        let replaced_markers = OverlayIndex::build(
            Vec::new(),
            vec![
                DiffGutterMarker::new(
                    "del-2",
                    DiffLinePosition::new("src/ctx.rs", DiffSide::Original, 2),
                ),
                DiffGutterMarker::new(
                    "add-2",
                    DiffLinePosition::new("src/ctx.rs", DiffSide::Modified, 2),
                ),
            ],
            Vec::new(),
        );
        assert_eq!(
            replaced_markers.max_markers_unified(std::slice::from_ref(&doc)),
            1
        );

        // #917: Opposite-side markers in different files must not sum.
        let cross_file = OverlayIndex::build(
            Vec::new(),
            vec![
                DiffGutterMarker::new(
                    "orig-ctx",
                    DiffLinePosition::new("src/ctx.rs", DiffSide::Original, 1),
                ),
                DiffGutterMarker::new(
                    "mod-shifted",
                    DiffLinePosition::new("src/shifted.rs", DiffSide::Modified, 1),
                ),
            ],
            Vec::new(),
        );
        assert_eq!(cross_file.max_markers_unified(&[doc, shifted]), 1);
    }

    #[gpui::test]
    async fn five_digit_line_numbers_stay_on_single_row(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
        });
        let doc = crate::ui::code_diff::unified_fallback::parse_unified_diff(
            "src/large.rs",
            "",
            DiffFileStatus::Modified,
            "rust",
            "--- a/src/large.rs\n+++ b/src/large.rs\n@@ -9999,3 +9999,3 @@\n line 9999\n-old 10000\n+new 10000\n line 10001\n",
        )
        .expect("large line number doc");

        struct ProbeView {
            diff_state: Entity<DiffState>,
        }
        impl Render for ProbeView {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> impl IntoElement {
                div().size_full().child(Diff::new(&self.diff_state))
            }
        }

        let diff_state_slot: Rc<RefCell<Option<Entity<DiffState>>>> = Rc::new(RefCell::new(None));
        let slot_clone = Rc::clone(&diff_state_slot);
        let (_root, visual_cx) = cx.add_window_view(move |window, cx| {
            let diff_state = cx.new(|cx| DiffState::new(vec![doc], cx));
            *slot_clone.borrow_mut() = Some(diff_state.clone());
            let probe = cx.new(|_| ProbeView { diff_state });
            Root::new(probe, window, cx)
        });
        let diff_state = diff_state_slot.borrow().clone().expect("diff state");

        for mode in [DiffMode::Unified, DiffMode::Split] {
            visual_cx.update(|_, cx| {
                diff_state.update(cx, |s, cx| s.set_mode(mode, cx));
            });
            draw_frames(visual_cx, 3);
            visual_cx.read_entity(&diff_state, |s, _| {
                let list_state = s.list_state();
                let row_count = s.rows().len();
                for (row_ix, row) in s.rows().iter().enumerate() {
                    if row_ix + 1 < row_count
                        && matches!(
                            row,
                            DisplayRow::UnifiedLine { .. } | DisplayRow::SplitLine { .. }
                        )
                    {
                        let bounds = list_state.bounds_for_item(row_ix).expect("code row bounds");
                        assert!(
                            f32::from(bounds.size.height) <= LINE_HEIGHT_PX + 2.0,
                            "mode {mode:?} row {row_ix} wrapped line number to height {:?}",
                            bounds.size.height
                        );
                    }
                }
            });
        }
    }

    #[gpui::test]
    async fn final_fold_row_keeps_bottom_scrollbar_clearance(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
        });
        let mut before = String::from("changed before\n");
        let mut after = String::from("changed after\n");
        for i in 2..=12 {
            before.push_str(&format!("context {i}\n"));
            after.push_str(&format!("context {i}\n"));
        }
        let doc = DiffDocument::from_snapshots(
            "src/fold.rs",
            None,
            DiffFileStatus::Modified,
            "rust",
            &before,
            &after,
        );
        let diff_state_slot: Rc<RefCell<Option<Entity<DiffState>>>> = Rc::new(RefCell::new(None));
        let slot_for_view = Rc::clone(&diff_state_slot);
        let (_root, visual_cx) = cx.add_window_view(move |window, cx| {
            let diff_state = cx.new(|cx| DiffState::new(vec![doc], cx));
            *slot_for_view.borrow_mut() = Some(diff_state.clone());
            let probe = cx.new(|_| HoverProbeView { diff_state });
            Root::new(probe, window, cx)
        });
        visual_cx.simulate_resize(size(px(800.), px(400.)));
        draw_frames(visual_cx, 4);

        let diff_state = diff_state_slot
            .borrow()
            .clone()
            .expect("diff state initialized");
        let (list_state, fold_row_ix) = visual_cx.update(|_, cx| {
            let s = diff_state.read(cx);
            let ix = s
                .rows()
                .iter()
                .position(|r| matches!(r, DisplayRow::Fold { .. }))
                .expect("trailing fold row");
            (s.list_state(), ix)
        });
        let bounds = list_state
            .bounds_for_item(fold_row_ix)
            .expect("fold row bounds");
        assert!(
            f32::from(bounds.size.height) >= 42.0,
            "final fold row must include 16px bottom clearance (26 + 16 = 42), got {:?}",
            bounds.size.height
        );
    }

    #[gpui::test]
    async fn wheel_scroll_and_scrollbar_set_offset_bump_user_scroll_generation(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            gpui_component::init(cx);
        });
        let mut content = String::new();
        for i in 1..=80 {
            content.push_str(&format!("line {i}\n"));
        }
        let doc = DiffDocument::from_snapshots(
            "src/scroll.rs",
            None,
            DiffFileStatus::Modified,
            "rust",
            &content,
            &content,
        );
        let diff_state_slot: Rc<RefCell<Option<Entity<DiffState>>>> = Rc::new(RefCell::new(None));
        let slot_for_view = Rc::clone(&diff_state_slot);
        let (_root, visual_cx) = cx.add_window_view(move |window, cx| {
            let diff_state = cx.new(|cx| DiffState::new(vec![doc], cx));
            *slot_for_view.borrow_mut() = Some(diff_state.clone());
            let probe = cx.new(|_| HoverProbeView { diff_state });
            Root::new(probe, window, cx)
        });
        visual_cx.simulate_resize(size(px(800.), px(400.)));
        draw_frames(visual_cx, 4);

        let diff_state = diff_state_slot
            .borrow()
            .clone()
            .expect("diff state initialized");
        let (list_state, gen_cell, gen0) = visual_cx.update(|_, cx| {
            let s = diff_state.read(cx);
            (
                s.list_state(),
                s.user_scroll_generation_cell(),
                s.user_scroll_generation(),
            )
        });
        // #981: Horizontal-only and clamped zero-movement wheel events must not bump generation.
        visual_cx.update(|window, cx| {
            let _ = window.dispatch_event(
                gpui::PlatformInput::Scroll(gpui::ScrollEvent {
                    position: point(px(200.), px(200.)),
                    delta: gpui::ScrollDelta::Pixels(point(px(-40.), px(0.))),
                    modifiers: gpui::Modifiers::none(),
                    touch_phase: gpui::TouchPhase::Moved,
                    source: gpui::ScrollSource::default(),
                }),
                cx,
            );
            let _ = window.dispatch_event(
                gpui::PlatformInput::Scroll(gpui::ScrollEvent {
                    position: point(px(200.), px(200.)),
                    delta: gpui::ScrollDelta::Pixels(point(px(0.), px(40.))),
                    modifiers: gpui::Modifiers::none(),
                    touch_phase: gpui::TouchPhase::Moved,
                    source: gpui::ScrollSource::default(),
                }),
                cx,
            );
        });
        assert_eq!(
            visual_cx.read_entity(&diff_state, |s, _| s.user_scroll_generation()),
            gen0,
            "horizontal-only and zero-movement scroll events must not bump user_scroll_generation"
        );

        visual_cx.update(|window, cx| {
            let _ = window.dispatch_event(
                gpui::PlatformInput::Scroll(gpui::ScrollEvent {
                    position: point(px(200.), px(200.)),
                    delta: gpui::ScrollDelta::Pixels(point(px(0.), px(-88.))),
                    modifiers: gpui::Modifiers::none(),
                    touch_phase: gpui::TouchPhase::Moved,
                    source: gpui::ScrollSource::default(),
                }),
                cx,
            );
        });
        let (after_wheel, top_after_wheel) = visual_cx.read_entity(&diff_state, |s, _| {
            (s.user_scroll_generation(), s.scroll_top())
        });
        assert_eq!(
            after_wheel,
            gen0 + 1,
            "vertical wheel scroll must bump user_scroll_generation by 1"
        );
        assert!(
            top_after_wheel.item_ix > 0,
            "vertical wheel scroll must move scroll_top off row 0, got {top_after_wheel:?}"
        );

        let handle = DiffVerticalScrollbarHandle {
            list_state,
            user_scroll_generation: gen_cell,
        };
        handle.set_offset(handle.offset());
        assert_eq!(
            visual_cx.read_entity(&diff_state, |s, _| s.user_scroll_generation()),
            after_wheel,
            "no-op scrollbar set_offset must not bump user_scroll_generation"
        );

        // #1000: Drag the displayed vertical scrollbar thumb and verify offset and generation update.
        draw_frames(visual_cx, 2);
        let vp = visual_cx.read_entity(&diff_state, |s, _| s.viewport_bounds());
        let sb_start = point(vp.right() - px(6.), vp.top() + px(40.));
        let sb_end = point(vp.right() - px(6.), vp.top() + px(220.));
        visual_cx.simulate_mouse_move(sb_start, None, gpui::Modifiers::none());
        draw_frames(visual_cx, 2);
        let (gen_before_sb, top_before_sb) = visual_cx.read_entity(&diff_state, |s, _| {
            (s.user_scroll_generation(), s.scroll_top())
        });
        visual_cx.simulate_mouse_down(sb_start, gpui::MouseButton::Left, gpui::Modifiers::none());
        visual_cx.simulate_mouse_move(
            sb_end,
            Some(gpui::MouseButton::Left),
            gpui::Modifiers::none(),
        );
        visual_cx.simulate_mouse_up(sb_end, gpui::MouseButton::Left, gpui::Modifiers::none());
        draw_frames(visual_cx, 2);
        let (after_sb, top_after_sb) = visual_cx.read_entity(&diff_state, |s, _| {
            (s.user_scroll_generation(), s.scroll_top())
        });
        assert!(
            top_after_sb.item_ix > top_before_sb.item_ix,
            "dragging displayed vertical scrollbar must advance scroll_top (before={top_before_sb:?}, after={top_after_sb:?})"
        );
        assert!(
            after_sb > gen_before_sb,
            "dragging displayed vertical scrollbar must bump user_scroll_generation (before={gen_before_sb}, after={after_sb})"
        );
    }
}
