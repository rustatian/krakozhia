use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{Hash as _, Hasher as _};
use std::rc::Rc;
use std::sync::Arc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, Axis, Bounds, ClipboardItem, Element, ElementId, Entity, FocusHandle,
    Focusable as _, GlobalElementId, Hsla, InspectorElementId, InteractiveElement as _,
    IntoElement, LayoutId, ListState, ParentElement as _, Pixels, Refineable as _, RenderOnce,
    ScrollHandle, SharedString, StatefulInteractiveElement as _, StyleRefinement, Styled,
    StyledText, Window, div, fill, list, point, px, size,
};
use gpui_component::input::Copy as CopyAction;
use gpui_component::scroll::{ScrollableMask, Scrollbar};
use gpui_component::tooltip::Tooltip;
use gpui_component::{ActiveTheme as _, Icon, ThemeMode, h_flex, v_flex};
use gpui_kit_assets::IconName;

use crate::assets::lucide_icon;
use crate::theme::{MONO_FONT, ThemePalette};
use crate::ui::kit::{Metrics, neutral_badge};

use super::highlight::HighlightedDocument;
use super::model::{
    DiffAnnotation, DiffChangeIndicator, DiffDecoration, DiffDocument, DiffFileStatus,
    DiffGutterMarker, DiffHoverHighlight, DiffLine, DiffLineKind, DiffLinePosition, DiffLineRange,
    DiffSide, InlineSpan,
};
use super::state::{DiffState, DisplayRow, FoldKey};

/// Key context attached to the `Diff` root container for `Cmd+C` line-selection copy.
pub const CODE_DIFF_CONTEXT: &str = "CodeDiff";

const LINE_HEIGHT_PX: f32 = 22.0;
const LINE_NUM_WIDTH_PX: f32 = 42.0;
const ADD_BTN_WIDTH_PX: f32 = 20.0;
const MARKER_SLOT_WIDTH_PX: f32 = 20.0;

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
    decorations: HashMap<SharedString, Vec<DiffDecoration>>,
    annotation_fingerprint: u64,
}

impl OverlayIndex {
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

        let mut marker_map: HashMap<LineAnchorKey, Vec<DiffGutterMarker>> = HashMap::new();
        for marker in gutter_markers {
            let pos = marker.position();
            let key = LineAnchorKey {
                path: pos.path().clone(),
                side: pos.side(),
                line: pos.line(),
            };
            marker_map.entry(key).or_default().push(marker);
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
            decorations: dec_map,
            annotation_fingerprint: hasher.finish(),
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
    highlight_cache: RefCell<HashMap<u64, Option<Arc<HighlightedDocument>>>>,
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
    list_state: ListState,
    horizontal_scroll: ScrollHandle,
    focus_handle: FocusHandle,
    estimated_content_width: Pixels,
    has_rows: bool,
}

impl RenderOnce for Diff {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let overlays = OverlayIndex::build(self.annotations, self.gutter_markers, self.decorations);
        let snapshot = {
            let state = self.state.read(cx);
            if overlays.annotation_fingerprint != state.annotation_fingerprint() {
                let annotated_rows = overlays.annotated_row_indices(state);
                state.sync_annotations(overlays.annotation_fingerprint, annotated_rows);
            }
            RenderStateSnapshot {
                list_state: state.list_state(),
                horizontal_scroll: state.horizontal_scroll(),
                focus_handle: state.focus_handle(cx),
                estimated_content_width: state.estimated_content_width(),
                has_rows: !state.rows().is_empty(),
            }
        };

        let horizontal = snapshot.horizontal_scroll.clone();
        let vertical_list = snapshot.list_state.clone();
        let entity_uid = self.state.entity_id().as_u64();
        let soft_wrap = self.soft_wrap;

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
            highlight_cache: RefCell::new(HashMap::new()),
        });

        let state_for_rows = self.state.clone();
        let state_for_copy = self.state.clone();
        let palette = ThemePalette::for_mode(cx.theme().mode);

        let list_el = list(snapshot.list_state, move |ix, window, cx| {
            render_list_row(ix, &state_for_rows, &cfg, window, cx)
        })
        .h_full()
        .when(soft_wrap, |el| el.w_full())
        .when(!soft_wrap, |el| {
            el.w_full().min_w(snapshot.estimated_content_width)
        });

        let tracked_strip = div()
            .id(("code-diff-strip", entity_uid))
            .size_full()
            .overflow_x_hidden()
            .when(!soft_wrap, |el| el.track_scroll(&horizontal))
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
            .when(!soft_wrap && snapshot.has_rows, |el| {
                el.child(
                    ScrollableMask::new(Axis::Horizontal, &horizontal)
                        .id(("code-diff-hmask", entity_uid)),
                )
            })
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .child(Scrollbar::vertical(&vertical_list).viewport_from_layout()),
            )
            .when(!soft_wrap && snapshot.has_rows, |el| {
                el.child(Scrollbar::horizontal(&horizontal))
            });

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

    let (rendered, allow_edge_pad) = match row {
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
            false,
        ),
        DisplayRow::HunkHeader { header, .. } => {
            (render_hunk_header_row(header, top_pad, cfg, palette), false)
        }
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
            false,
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
                true,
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
                true,
            )
        }
    };

    if allow_edge_pad && (top_pad || bottom_pad) {
        return v_flex()
            .w_full()
            .min_w_0()
            .when(top_pad, |el| {
                el.child(div().h(px(6.)).w_full().bg(palette.bg))
            })
            .child(rendered)
            .when(bottom_pad, |el| {
                el.child(div().h(px(12.)).w_full().bg(palette.bg))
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
    let marker_w = if cfg.overlays.gutter_markers.is_empty() {
        0.0
    } else {
        MARKER_SLOT_WIDTH_PX
    };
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
    let path_str = doc.path().as_ref();
    let parts = split_file_display_path(path_str);
    let (tooltip_text, secondary_text) = match doc.old_path() {
        Some(old) if old.as_ref() != path_str => {
            let tip = SharedString::from(format!("{old} -> {path_str}"));
            let dir_part = match parts.dir {
                Some(dir) => format!("{old} -> {dir}"),
                None => old.to_string(),
            };
            (tip, Some(dir_part))
        }
        _ => (doc.path().clone(), parts.dir.map(str::to_string)),
    };
    let primary_name = parts.name.to_string();
    let prefix_el = cfg.header_prefix.as_ref().map(|f| f(doc, window, cx));
    let suffix_el = cfg.header_suffix.as_ref().map(|f| f(doc, window, cx));

    let header = pin_to_viewport(
        h_flex()
            .w_full()
            .min_w_0()
            .min_h(px(38.))
            .bg(palette.surface)
            .when(row_ix == 0 || !prev_is_file_header, |el| el.border_t_1())
            .border_b_1()
            .border_color(palette.border_subtle)
            .items_center()
            .justify_between()
            .gap(px(8.))
            .hover(move |s| s.bg(palette.hover))
            .relative()
            .when_some(
                #[cfg(test)]
                Some(()),
                #[cfg(not(test))]
                None::<()>,
                |el, ()| {
                    #[cfg(test)]
                    {
                        el.child(
                            gpui::canvas(
                                move |bounds, _, _| {
                                    tests::record_header_bounds(row_ix, bounds);
                                },
                                |_, _, _, _| {},
                            )
                            .absolute()
                            .inset_0(),
                        )
                    }
                    #[cfg(not(test))]
                    {
                        el
                    }
                },
            )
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
            .hover(move |s| s.bg(palette.hover))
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
    segment_ix: usize,
    line_ix: usize,
    syntax_highlight: bool,
    highlighted: Option<&HighlightedDocument>,
    emphasis_bg: Option<Hsla>,
    soft_wrap: bool,
    palette: ThemePalette,
) -> AnyElement {
    let text_str = line.text.as_ref();
    let styled_text = if text_str.is_empty() {
        StyledText::new(SharedString::from(" "))
    } else if syntax_highlight
        && let Some(runs) = highlighted.and_then(|h| h.syntax_line_runs(segment_ix, line_ix))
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
        .flex_1()
        .min_w_0()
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
    cfg: &RenderConfig,
    window: &mut Window,
    cx: &mut App,
) -> gpui::Div {
    let mut slot = h_flex()
        .min_w(px(MARKER_SLOT_WIDTH_PX))
        .h(px(LINE_HEIGHT_PX))
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .gap(px(2.));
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
    let marker_slot = render_marker_slot(markers, cfg, window, cx);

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
    let add_btn = if let (Some(on_add), Some(add_anchor)) = (&cfg.on_add_annotation, add_anchor) {
        let on_add = Rc::clone(on_add);
        let state_add = state_entity.clone();
        let path_add = doc.path().clone();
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
                    .id(("code-diff-add", row_ix))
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
                        el.opacity(0.0)
                            .group_hover(row_group.clone(), |s| s.opacity(1.0))
                    })
                    .hover(move |s| s.bg(interactive_hover))
                    .on_click(move |_, window, cx| {
                        let pos = DiffLinePosition::new(
                            path_add.clone(),
                            add_anchor.side,
                            add_anchor.line,
                        );
                        let range = state_add.read(cx).range_for_add_button(pos);
                        on_add(&range, window, cx);
                    })
                    .child(Icon::new(IconName::Plus).size(px(11.))),
            )
            .into_any_element()
    } else {
        div()
            .w(px(ADD_BTN_WIDTH_PX))
            .flex_shrink_0()
            .into_any_element()
    };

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

    let code_el = build_code_element(
        line,
        segment_ix,
        line_ix,
        cfg.syntax_highlight,
        highlighted,
        colors.emphasis_bg,
        cfg.soft_wrap,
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
        return v_flex()
            .w_full()
            .min_w_0()
            .child(line_row)
            .child(render_annotation_tray(
                unified_gutter_width(cfg, single_column),
                ann_stack,
                cfg,
                palette,
            ))
            .into_any_element();
    }

    line_row.into_any_element()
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
        return div()
            .flex_1()
            .min_w_0()
            .min_h(px(LINE_HEIGHT_PX))
            .bg(palette.surface)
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
    let marker_slot = render_marker_slot(markers, cfg, window, cx);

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
    let add_btn = if let (Some(on_add), Some(num)) = (&cfg.on_add_annotation, line_no) {
        let on_add = Rc::clone(on_add);
        let state_add = state_entity.clone();
        let path_add = doc.path().clone();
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
                    .id((id_suffix, row_ix))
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
                        el.opacity(0.0)
                            .group_hover(cell_group.clone(), |s| s.opacity(1.0))
                    })
                    .hover(move |s| s.bg(interactive_hover))
                    .on_click(move |_, window, cx| {
                        let pos = DiffLinePosition::new(path_add.clone(), side, num);
                        let range = state_add.read(cx).range_for_add_button(pos);
                        on_add(&range, window, cx);
                    })
                    .child(Icon::new(IconName::Plus).size(px(11.))),
            )
            .into_any_element()
    } else {
        div()
            .w(px(ADD_BTN_WIDTH_PX))
            .flex_shrink_0()
            .into_any_element()
    };

    let entity_sel = state_entity.clone();
    let path_sel = doc.path().clone();
    let ln_id = match side {
        DiffSide::Original => "code-diff-split-old-ln",
        DiffSide::Modified => "code-diff-split-new-ln",
    };

    let code_el = build_code_element(
        line,
        segment_ix,
        line_ix,
        cfg.syntax_highlight,
        highlighted,
        colors.emphasis_bg,
        cfg.soft_wrap,
        palette,
    );

    h_flex()
        .id((row_id_tag, row_ix))
        .group(cell_group)
        .flex_1()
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
        .when(cfg.show_line_numbers, |el| {
            el.child(
                div()
                    .id((ln_id, row_ix))
                    .w(px(LINE_NUM_WIDTH_PX))
                    .flex_shrink_0()
                    .pr(px(8.))
                    .text_right()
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
        .child(code_el)
        .into_any_element()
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
        .w_full()
        .min_w_0()
        .items_stretch()
        .child(left_cell)
        .child(div().w(px(1.)).flex_shrink_0().bg(palette.border_subtle))
        .child(right_cell);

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

    use gpui::{AppContext as _, Context, Modifiers, Render, TestAppContext, point};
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
        render_count: Rc<Cell<usize>>,
    }

    impl Render for HoverProbeView {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            self.render_count.set(self.render_count.get() + 1);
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
        let render_count = Rc::new(Cell::new(0usize));
        let count_for_view = Rc::clone(&render_count);
        let (_root, visual_cx) = cx.add_window_view(move |window, cx| {
            let diff_state = cx.new(|cx| DiffState::new(vec![doc], cx));
            let probe = cx.new(|_| HoverProbeView {
                diff_state,
                render_count: count_for_view,
            });
            Root::new(probe, window, cx)
        });
        draw_frames(visual_cx, 3);
        let before_hover = render_count.get();

        // Point inside the code text area of row 1 (past the 141px gutter and below the 36px file header).
        visual_cx.simulate_mouse_move(point(px(320.), px(46.)), None, Modifiers::default());
        draw_frames(visual_cx, 2);
        assert!(
            render_count.get() > before_hover,
            "hovering over the code text area must trigger a hover redraw"
        );
    }

    thread_local! {
        static HEADER_BOUNDS: RefCell<HashMap<usize, Bounds<Pixels>>> = RefCell::new(HashMap::new());
    }

    pub(super) fn record_header_bounds(row_ix: usize, bounds: Bounds<Pixels>) {
        HEADER_BOUNDS.with(|map| {
            map.borrow_mut().insert(row_ix, bounds);
        });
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
        HEADER_BOUNDS.with(|map| map.borrow_mut().clear());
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
            diff_state.update(cx, |s, cx| {
                s.toggle_file_collapsed(0, cx);
            });
            diff_state_slot = Some(diff_state.clone());
            let probe = cx.new(|_| HeaderOverlapProbeView { diff_state });
            Root::new(probe, window, cx)
        });
        draw_frames(visual_cx, 3);

        let diff_state = diff_state_slot.expect("diff state initialized");
        let list_state = visual_cx.update(|_, cx| diff_state.read(cx).list_state());
        let header_bounds = HEADER_BOUNDS
            .with(|map| map.borrow().get(&1).copied())
            .expect("header bounds for row 1 recorded");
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
        HEADER_BOUNDS.with(|map| map.borrow_mut().clear());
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
        let bounds = HEADER_BOUNDS
            .with(|map| map.borrow().get(&0).copied())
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
}
