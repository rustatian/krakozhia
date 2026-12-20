use std::collections::HashSet;
use std::hash::{Hash as _, Hasher as _};
use std::sync::{Arc, Mutex, OnceLock};

use gpui::{
    App, AppContext as _, IntoElement, ParentElement as _, RenderImage, ScrollHandle, SharedString,
    Styled as _, Window, canvas, div, img, px,
};
use gpui_component::text::{MarkdownNode, MarkdownParseContext, MarkdownPlugin, markdown_ast};
use gpui_component::{ActiveTheme as _, ThemeMode};
use merman::svg::{RenderError as SvgRenderError, SvgPipeline};
use merman::theme::{Appearance, ThemeCompiler, ThemeSelection};
use merman::{MermaidConfig, OperationControl, RenderError, Renderer};

use crate::state::BoundedLru;
use crate::theme::{MONO_FONT, ThemePalette};
use crate::ui::kit::Metrics;

#[path = "mermaid_draw.rs"]
mod mermaid_draw;

const MERMAID_CACHE_CAPACITY: usize = 64;

const OPENCODE_DARK_THEME_JSON: &str = r##"{
  "schema_version": 2,
  "extends": "studio",
  "seed": {
    "canvas": "#161616",
    "surface": "#242424",
    "ink": "#fafafa",
    "accent": "#a2bcff",
    "info": "#7698fd",
    "success": "#6bd586",
    "warn": "#f2cf76",
    "danger": "#f17471"
  },
  "roles": {
    "canvas": "#161616",
    "surface.node": "#242424",
    "surface.container": "#1d1d1d",
    "surface.callout": "#2a2a2a",
    "stroke.border": "#3a3a3a",
    "stroke.connector": "#8c8c8c",
    "stroke.guide": "#2e2e2e",
    "text.primary": "#fafafa",
    "text.muted": "#aeaeae",
    "text.title": "#fafafa"
  },
  "typography": {
    "base_size_px": 13.0
  },
  "form": {
    "radius": 8,
    "container_radius": 8,
    "edge_style": "straight",
    "edge_label_bg": "pill",
    "elevation": "flat"
  }
}"##;

const OPENCODE_LIGHT_THEME_JSON: &str = r##"{
  "schema_version": 2,
  "extends": "studio",
  "seed": {
    "canvas": "#ffffff",
    "surface": "#f2f2f2",
    "ink": "#161616",
    "accent": "#3b5cf6",
    "info": "#3250df",
    "success": "#1d783c",
    "warn": "#805711",
    "danger": "#b82d35"
  },
  "roles": {
    "canvas": "#ffffff",
    "surface.node": "#f8f8f8",
    "surface.container": "#fafafa",
    "surface.callout": "#f2f2f2",
    "stroke.border": "#d4d4d4",
    "stroke.connector": "#6b6b6b",
    "stroke.guide": "#e5e5e5",
    "text.primary": "#161616",
    "text.muted": "#5c5c5c",
    "text.title": "#161616"
  },
  "typography": {
    "base_size_px": 13.0
  },
  "form": {
    "radius": 8,
    "container_radius": 8,
    "edge_style": "straight",
    "edge_label_bg": "pill",
    "elevation": "flat"
  }
}"##;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct MermaidCacheKey {
    dark: bool,
    source_hash: u64,
}

#[derive(Clone)]
enum CachedMermaidBlock {
    DrawList(Arc<mermaid_draw::PreparedDrawList>),
    SvgImage(Arc<RenderImage>),
    Failed(SharedString),
}

enum MermaidRenderOutput {
    DrawList(Arc<mermaid_draw::PreparedDrawList>),
    Svg(String),
}

struct MermaidCacheState {
    entries: BoundedLru<MermaidCacheKey, CachedMermaidBlock>,
    in_flight: HashSet<MermaidCacheKey>,
}

enum CacheLookup {
    Hit(CachedMermaidBlock),
    AlreadyInFlight,
    StartRender,
}

fn hash_source(source: &str) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    source.hash(&mut hasher);
    hasher.finish()
}

fn opencode_mermaid_theme_json(mode: ThemeMode) -> &'static str {
    match mode {
        ThemeMode::Dark => OPENCODE_DARK_THEME_JSON,
        ThemeMode::Light => OPENCODE_LIGHT_THEME_JSON,
    }
}

struct MermaidRenderers {
    draw: Renderer,
    svg: Renderer,
}

fn cached_mermaid_renderers(mode: ThemeMode) -> Result<&'static MermaidRenderers, String> {
    static DARK_RENDERERS: OnceLock<Result<MermaidRenderers, String>> = OnceLock::new();
    static LIGHT_RENDERERS: OnceLock<Result<MermaidRenderers, String>> = OnceLock::new();

    let slot = match mode {
        ThemeMode::Dark => &DARK_RENDERERS,
        ThemeMode::Light => &LIGHT_RENDERERS,
    };
    let result = slot.get_or_init(|| {
        let appearance = match mode {
            ThemeMode::Dark => Appearance::Dark,
            ThemeMode::Light => Appearance::Light,
        };
        let compiled = ThemeCompiler::new()
            .compile_json(
                opencode_mermaid_theme_json(mode).as_bytes(),
                Some(appearance),
            )
            .map_err(|err| format!("mermaid theme compile error: {err}"))?;
        // Omit `SvgPipeline` on the DrawList renderer because `validate_svg_output_profile`
        // rejects `resvg_safe` postprocessors for `NativeCompact` (`DrawList`), and configure
        // classic SVG-label / linear-curve defaults required by `merman-render-flow` compact mode.
        let draw_config = MermaidConfig::from_value(serde_json::json!({
            "layout": "dagre",
            "look": "classic",
            "htmlLabels": false,
            "flowchart": {
                "htmlLabels": false,
                "curve": "linear"
            },
            "class": { "htmlLabels": false },
            "state": { "htmlLabels": false },
            "er": { "htmlLabels": false }
        }));
        let draw = Renderer::builder()
            .with_site_config(draw_config)
            .with_native_theme(ThemeSelection::compiled(Arc::clone(&compiled)))
            .build()
            .map_err(|err| format!("mermaid draw renderer error: {err}"))?;
        let svg = Renderer::builder()
            .with_svg_pipeline(SvgPipeline::resvg_safe())
            .with_native_theme(ThemeSelection::compiled(compiled))
            .build()
            .map_err(|err| format!("mermaid svg renderer error: {err}"))?;
        Ok(MermaidRenderers { draw, svg })
    });
    match result {
        Ok(renderers) => Ok(renderers),
        Err(err) => Err(err.clone()),
    }
}

/// Renders Mermaid source to an OpenCode-themed SVG string using `merman`.
fn render_mermaid_svg(source: &str, mode: ThemeMode) -> Result<String, String> {
    let renderers = cached_mermaid_renderers(mode)?;
    let output = renderers
        .svg
        .render_svg(source)
        .map_err(|err| format!("mermaid render error: {err}"))?;
    Ok(output.svg().to_string())
}

/// Renders Mermaid source to a native `DrawList`, falling back to SVG for unsupported families.
fn render_mermaid_output(source: &str, mode: ThemeMode) -> Result<MermaidRenderOutput, String> {
    let renderers = cached_mermaid_renderers(mode)?;
    let request = renderers
        .draw
        .default_draw_list_request()
        .with_expand_markers(true);
    match renderers
        .draw
        .render_draw_list_with(source, request, OperationControl::new())
    {
        Ok(draw_list) if mermaid_draw::draw_list_requires_svg_fallback(&draw_list) => {
            render_mermaid_svg(source, mode).map(MermaidRenderOutput::Svg)
        }
        Ok(draw_list) => Ok(MermaidRenderOutput::DrawList(Arc::new(
            mermaid_draw::PreparedDrawList::new(draw_list),
        ))),
        Err(RenderError::Svg(SvgRenderError::UnsupportedSvgOutputProfile { .. })) => {
            render_mermaid_svg(source, mode).map(MermaidRenderOutput::Svg)
        }
        Err(err) => Err(format!("mermaid render error: {err}")),
    }
}

struct MermaidInFlightGuard {
    state: Arc<Mutex<MermaidCacheState>>,
    key: MermaidCacheKey,
    armed: bool,
}

impl MermaidInFlightGuard {
    fn new(state: Arc<Mutex<MermaidCacheState>>, key: MermaidCacheKey) -> Self {
        Self {
            state,
            key,
            armed: true,
        }
    }

    fn complete(mut self, entry: CachedMermaidBlock) -> bool {
        self.armed = false;
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let was_in_flight = guard.in_flight.remove(&self.key);
        if was_in_flight && guard.entries.peek(&self.key).is_none() {
            guard.entries.insert(self.key, entry);
            true
        } else {
            false
        }
    }
}

impl Drop for MermaidInFlightGuard {
    fn drop(&mut self) {
        if self.armed {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            guard.in_flight.remove(&self.key);
        }
    }
}

fn block_instance_hash(source_hash: u64, start_offset: usize) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    source_hash.hash(&mut hasher);
    start_offset.hash(&mut hasher);
    hasher.finish()
}

fn wrap_scrollable_diagram(
    instance_hash: u64,
    content: gpui::AnyElement,
    palette: ThemePalette,
    window: &mut Window,
    cx: &mut App,
) -> gpui::AnyElement {
    let scroll_handle = window.use_keyed_state(
        SharedString::from(format!("mermaid-scroll-{instance_hash:x}")),
        cx,
        |_, _| ScrollHandle::new(),
    );
    let handle = scroll_handle.read(cx).clone();
    crate::ui::kit::scrollable_diagram_viewport(
        crate::ui::kit::DiagramViewportSpec {
            frame_id: SharedString::from(format!("mermaid-frame-{instance_hash:x}")),
            viewport_id: SharedString::from(format!("mermaid-scroll-vp-{instance_hash:x}")),
            hbar_id: SharedString::from(format!("mermaid-hbar-{instance_hash:x}")),
            scroll_handle: handle,
            palette,
            outer_margin_y: 8.0,
            inner_pad: 12.0,
            wrap_flex_shrink_0: true,
            viewport_debug_selector: Some(format!("mermaid-vp-{instance_hash:x}")),
            content_debug_selector: Some(format!("mermaid-content-{instance_hash:x}")),
        },
        content,
    )
}

/// `TextView` plugin intercepting `mermaid` fenced code blocks into native GPUI `DrawList` canvases
/// with OpenCode-themed SVG fallback for diagram families outside `native-compact`.
#[derive(Clone)]
pub struct MermaidMarkdownPlugin {
    state: Arc<Mutex<MermaidCacheState>>,
}

impl Default for MermaidMarkdownPlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl MermaidMarkdownPlugin {
    /// Creates a shared Mermaid Markdown block plugin with a bounded cache.
    pub fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(MermaidCacheState {
                entries: BoundedLru::new(MERMAID_CACHE_CAPACITY),
                in_flight: HashSet::new(),
            })),
        }
    }

    fn render_pending_placeholder(palette: ThemePalette) -> gpui::AnyElement {
        div()
            .my_2()
            .px(px(12.))
            .py(px(10.))
            .rounded(px(Metrics::RADIUS_LG))
            .bg(palette.surface)
            .border_1()
            .border_color(palette.border)
            .text_size(px(Metrics::TYPE_DESC))
            .text_color(palette.fg_muted)
            .child("Rendering diagram...")
            .into_any_element()
    }

    /// Renders raw Mermaid source as a native GPUI `DrawList`, SVG fallback, placeholder, or error card.
    fn render_block(
        &self,
        source: &str,
        start_offset: usize,
        window: &mut Window,
        cx: &mut App,
    ) -> gpui::AnyElement {
        let mode = cx.theme().mode;
        let palette = ThemePalette::for_mode(mode);
        let source_hash = hash_source(source);
        let instance_hash = block_instance_hash(source_hash, start_offset);
        let key = MermaidCacheKey {
            dark: mode == ThemeMode::Dark,
            source_hash,
        };

        let lookup = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            if let Some(entry) = guard.entries.get(&key).cloned() {
                CacheLookup::Hit(entry)
            } else if guard.in_flight.contains(&key) {
                CacheLookup::AlreadyInFlight
            } else {
                guard.in_flight.insert(key);
                CacheLookup::StartRender
            }
        };

        match lookup {
            CacheLookup::Hit(CachedMermaidBlock::DrawList(draw_list)) => {
                let sz = draw_list.size();
                let paint_list = Arc::clone(&draw_list);
                let diagram_canvas = canvas(
                    |_, _, _| (),
                    move |bounds, (), window, cx| {
                        mermaid_draw::paint_draw_list(bounds, &paint_list, window, cx)
                    },
                )
                .flex_shrink_0()
                .w(px(sz.width))
                .min_w(px(sz.width))
                .h(px(sz.height));
                wrap_scrollable_diagram(
                    instance_hash,
                    diagram_canvas.into_any_element(),
                    palette,
                    window,
                    cx,
                )
            }
            CacheLookup::Hit(CachedMermaidBlock::SvgImage(rendered)) => {
                // `gpui::SvgRenderer::render_single_frame(_, 1.0)` rasterizes at 2.0x (`SMOOTH_SVG_SCALE_FACTOR`).
                let raw = rendered.size(0);
                let w = px(raw.width.0 as f32 / 2.0);
                let h = px(raw.height.0 as f32 / 2.0);
                let mut image_el = img(rendered).flex_shrink_0();
                if w > px(0.) && h > px(0.) {
                    image_el = image_el.w(w).min_w(w).h(h);
                }
                wrap_scrollable_diagram(
                    instance_hash,
                    image_el.into_any_element(),
                    palette,
                    window,
                    cx,
                )
            }
            CacheLookup::Hit(CachedMermaidBlock::Failed(err)) => div()
                .my_2()
                .p(px(10.))
                .rounded(px(Metrics::RADIUS_LG))
                .bg(palette.danger_bg)
                .border_1()
                .border_color(palette.danger_border)
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(
                    div()
                        .text_size(px(Metrics::TYPE_DESC))
                        .text_color(palette.danger)
                        .child(err),
                )
                .child(
                    div()
                        .text_size(px(Metrics::TYPE_DESC))
                        .font_family(MONO_FONT)
                        .text_color(palette.fg_muted)
                        .child(source.to_string()),
                )
                .into_any_element(),
            CacheLookup::AlreadyInFlight => Self::render_pending_placeholder(palette),
            CacheLookup::StartRender => {
                let state = Arc::clone(&self.state);
                let svg_renderer = cx.svg_renderer();
                let source_owned = source.to_string();
                let window_handle = window.window_handle();
                let executor = cx.background_executor().clone();

                cx.spawn(async move |cx| {
                    let in_flight_guard = MermaidInFlightGuard::new(state, key);
                    let next_entry = executor
                        .spawn(async move {
                            match render_mermaid_output(&source_owned, mode) {
                                Ok(MermaidRenderOutput::DrawList(list)) => {
                                    CachedMermaidBlock::DrawList(list)
                                }
                                Ok(MermaidRenderOutput::Svg(svg)) => {
                                    match svg_renderer.render_single_frame(svg.as_bytes(), 1.0) {
                                        Ok(image) => CachedMermaidBlock::SvgImage(image),
                                        Err(err) => CachedMermaidBlock::Failed(SharedString::from(
                                            format!("mermaid svg rasterization error: {err}"),
                                        )),
                                    }
                                }
                                Err(err) => CachedMermaidBlock::Failed(SharedString::from(err)),
                            }
                        })
                        .await;
                    if in_flight_guard.complete(next_entry) {
                        let _ = cx.update_window(window_handle, |_, window, _| {
                            window.refresh();
                        });
                    }
                })
                .detach();

                Self::render_pending_placeholder(palette)
            }
        }
    }
}

fn parse_mermaid_code_node(node: &markdown_ast::Node) -> Option<MarkdownNode> {
    let markdown_ast::Node::Code(code) = node else {
        return None;
    };
    let lang = code.lang.as_deref()?;
    if !lang.eq_ignore_ascii_case("mermaid") {
        return None;
    }
    Some(
        MarkdownNode::new("mermaid", ())
            .text(code.value.clone())
            .accessibility_label("Mermaid diagram"),
    )
}

impl MarkdownPlugin for MermaidMarkdownPlugin {
    fn is_block(&self) -> bool {
        true
    }

    fn name(&self) -> &str {
        "mermaid"
    }

    fn parse(
        &self,
        node: &markdown_ast::Node,
        _cx: &MarkdownParseContext<'_>,
    ) -> Option<MarkdownNode> {
        parse_mermaid_code_node(node)
    }

    fn render(&self, node: &MarkdownNode, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let start_offset = node.source_range().map_or(0, |range| range.start);
        self.render_block(node.as_text(), start_offset, window, cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Context, Render, size};
    use gpui::{InteractiveElement as _, StatefulInteractiveElement as _};

    #[test]
    fn opencode_themes_compile_and_render_draw_list_and_svg_fallback() {
        ThemeCompiler::new()
            .compile_json(OPENCODE_DARK_THEME_JSON.as_bytes(), Some(Appearance::Dark))
            .expect("dark OpenCode theme v2 must compile");
        ThemeCompiler::new()
            .compile_json(
                OPENCODE_LIGHT_THEME_JSON.as_bytes(),
                Some(Appearance::Light),
            )
            .expect("light OpenCode theme v2 must compile");

        let flow = "flowchart LR\n  A[\"POST /reviews\"] --> B{\"sameGradeInputs()?\"}\n  B -->|yes| C[\"storeGradeCache()\"]\n  B -->|no| D[\"Skip cache write\"]";
        let renderers = cached_mermaid_renderers(ThemeMode::Dark).expect("dark renderers");
        let draw_req = renderers
            .draw
            .default_draw_list_request()
            .with_expand_markers(true);
        let list = renderers
            .draw
            .render_draw_list_with(flow, draw_req, OperationControl::new())
            .expect("flowchart must produce DrawList directly");
        assert!(!list.groups().is_empty());
        assert!(list.viewport().view_box.width > 0.0);
        assert!(list.viewport().view_box.height > 0.0);
        let has_edge_label_pill = list.groups().iter().any(|g| {
            g.role == merman::draw_list::DrawRole::EdgeLabel
                && g.items.iter().any(|item| {
                    matches!(
                        item,
                        merman::draw_list::DrawItem::Rect { .. }
                            | merman::draw_list::DrawItem::Path(_)
                    )
                })
        });
        assert!(
            has_edge_label_pill,
            "expected EdgeLabel group with background shape for edge_label_bg=\"pill\""
        );
        match render_mermaid_output(flow, ThemeMode::Dark).expect("dark flowchart draw list") {
            MermaidRenderOutput::DrawList(_) => {}
            MermaidRenderOutput::Svg(_) => panic!("expected DrawList for flowchart"),
        }

        let mindmap = "mindmap\n  root((Krakozhia))\n    Desktop\n      GPUI";
        match render_mermaid_output(mindmap, ThemeMode::Dark).expect("mindmap fallback svg") {
            MermaidRenderOutput::Svg(svg) => {
                assert!(svg.contains("<svg"));
                assert!(
                    !svg.to_ascii_lowercase().contains("#0f141c"),
                    "Studio navy canvas leaked into OpenCode SVG"
                );
            }
            MermaidRenderOutput::DrawList(_) => {
                // If upstream later adds mindmap DrawList support, that is also acceptable.
            }
        }

        let svg_dark = render_mermaid_svg(flow, ThemeMode::Dark).expect("render dark svg");
        let svg_light = render_mermaid_svg(flow, ThemeMode::Light).expect("render light svg");
        assert!(svg_dark.contains("<svg"));
        assert!(svg_light.contains("<svg"));
        assert!(!svg_dark.to_ascii_lowercase().contains("#0f141c"));
        assert_ne!(svg_dark, svg_light);
        assert!(render_mermaid_output("", ThemeMode::Dark).is_err());
    }

    #[test]
    fn markdown_plugin_parse_matches_mermaid_fences_only() {
        struct ParseCase {
            name: &'static str,
            node: markdown_ast::Node,
            expected_text: Option<&'static str>,
        }

        let cases = [
            ParseCase {
                name: "lowercase mermaid fence",
                node: markdown_ast::Node::Code(markdown_ast::Code {
                    lang: Some("mermaid".to_string()),
                    meta: None,
                    value: "flowchart LR\nA-->B".to_string(),
                    position: None,
                }),
                expected_text: Some("flowchart LR\nA-->B"),
            },
            ParseCase {
                name: "uppercase MERMAID fence",
                node: markdown_ast::Node::Code(markdown_ast::Code {
                    lang: Some("MERMAID".to_string()),
                    meta: None,
                    value: "flowchart TD\nX-->Y".to_string(),
                    position: None,
                }),
                expected_text: Some("flowchart TD\nX-->Y"),
            },
            ParseCase {
                name: "non-mermaid rust fence ignored",
                node: markdown_ast::Node::Code(markdown_ast::Code {
                    lang: Some("rust".to_string()),
                    meta: None,
                    value: "fn main() {}".to_string(),
                    position: None,
                }),
                expected_text: None,
            },
            ParseCase {
                name: "plain code fence without lang ignored",
                node: markdown_ast::Node::Code(markdown_ast::Code {
                    lang: None,
                    meta: None,
                    value: "plain".to_string(),
                    position: None,
                }),
                expected_text: None,
            },
        ];

        for case in cases {
            let parsed = parse_mermaid_code_node(&case.node);
            assert_eq!(
                parsed.as_ref().map(|n| n.as_text()),
                case.expected_text,
                "case '{}' mismatch",
                case.name
            );
        }
    }

    #[test]
    fn render_mermaid_output_falls_back_to_svg_for_unsupported_transforms_and_cutouts() {
        let xychart = "xychart-beta\n  title \"Sales\"\n  x-axis [jan, feb]\n  y-axis \"Revenue\" 0 --> 100\n  bar [40, 80]";
        match render_mermaid_output(xychart, ThemeMode::Dark) {
            Ok(MermaidRenderOutput::Svg(_)) => {}
            Ok(MermaidRenderOutput::DrawList(_)) => {
                panic!("expected SVG fallback for XY chart rotated Y-axis title")
            }
            Err(err) => panic!("xychart render failed: {err}"),
        }

        let state = "stateDiagram-v2\n  Idle --> Active : start";
        match render_mermaid_output(state, ThemeMode::Dark) {
            Ok(MermaidRenderOutput::Svg(_)) => {}
            Ok(MermaidRenderOutput::DrawList(_)) => {
                panic!("expected SVG fallback for state transition label cutout")
            }
            Err(err) => panic!("state diagram render failed: {err}"),
        }

        let er = "erDiagram\n  CUSTOMER ||--o{ ORDER : places";
        let er_renderer = Renderer::builder()
            .with_site_config(MermaidConfig::from_value(serde_json::json!({
                "layout": "dagre",
                "look": "classic",
                "htmlLabels": false,
                "er": { "htmlLabels": false }
            })))
            .build()
            .expect("er renderer builds");
        let er_request = er_renderer
            .default_draw_list_request()
            .with_expand_markers(true);
        let er_list = er_renderer
            .render_draw_list_with(er, er_request, OperationControl::new())
            .expect("er draw list renders");
        assert!(
            mermaid_draw::draw_list_requires_svg_fallback(&er_list),
            "expected transparent-canvas ER diagram zero-marker circle cutout to trigger SVG fallback"
        );
    }

    #[test]
    fn draw_list_requires_svg_fallback_for_fitted_text_length() {
        let packet = "packet-beta\n  0-0: \"ExtremelyLongOverflowingPacketFieldName\"";
        let packet_renderer = Renderer::builder().build().expect("packet renderer builds");
        let packet_list = packet_renderer
            .render_draw_list_with(
                packet,
                packet_renderer.default_draw_list_request(),
                OperationControl::new(),
            )
            .expect("packet draw list renders");
        assert!(
            mermaid_draw::draw_list_requires_svg_fallback(&packet_list),
            "expected packet-beta overflowing label with text_length to trigger SVG fallback"
        );

        let fitting = "packet-beta\n  0-15: \"Port\"";
        let fitting_list = packet_renderer
            .render_draw_list_with(
                fitting,
                packet_renderer.default_draw_list_request(),
                OperationControl::new(),
            )
            .expect("fitting packet draw list renders");
        assert!(
            !mermaid_draw::draw_list_requires_svg_fallback(&fitting_list),
            "expected short fitting packet-beta label to render natively"
        );
    }

    #[test]
    fn transformed_rect_clips_allow_axis_aligned_sequence_and_fallback_when_rotated() {
        let seq = "sequenceDiagram\n  A->>B: Ping";
        let seq_list = match render_mermaid_output(seq, ThemeMode::Dark) {
            Ok(MermaidRenderOutput::DrawList(list)) => {
                assert!(!mermaid_draw::draw_list_requires_svg_fallback(
                    list.draw_list()
                ));
                list
            }
            Ok(MermaidRenderOutput::Svg(_)) => {
                panic!("expected sequence diagram with axis-aligned marker clip to render natively")
            }
            Err(err) => panic!("sequence render failed: {err}"),
        };

        let s = std::f64::consts::FRAC_1_SQRT_2;
        let mut rotated_json =
            serde_json::to_value(seq_list.draw_list()).expect("serialize sequence DrawList");
        let groups = rotated_json["groups"].as_array_mut().expect("groups array");
        let path_item = groups
            .iter_mut()
            .flat_map(|g| g["items"].as_array_mut().into_iter().flatten())
            .find(|item| item["kind"] == "path")
            .expect("path item in sequence diagram");
        path_item["clips"] = serde_json::json!([{
            "kind": "transformedRect",
            "bounds": { "x": 0.0, "y": 0.0, "width": 10.0, "height": 10.0 },
            "transform": { "columns": [[s, s], [-s, s]], "translation": [0.0, 0.0] }
        }]);
        let rotated: merman::DrawList =
            serde_json::from_value(rotated_json).expect("deserialize rotated DrawList");
        assert!(
            mermaid_draw::draw_list_requires_svg_fallback(&rotated),
            "rotated TransformedRect clip must trigger SVG fallback"
        );
    }

    #[gpui::test]
    fn zero_width_stroke_renders_natively_and_preserves_fill(cx: &mut gpui::TestAppContext) {
        let zero_src = "flowchart LR\n  A[Box]\n  style A stroke-width:0px";
        let pos_src = "flowchart LR\n  A[Box]\n  style A stroke-width:2px";
        let zero_list = match render_mermaid_output(zero_src, ThemeMode::Dark) {
            Ok(MermaidRenderOutput::DrawList(list)) => list,
            Ok(MermaidRenderOutput::Svg(_)) => panic!("expected native DrawList for zero stroke"),
            Err(err) => panic!("zero stroke render failed: {err}"),
        };
        let pos_list = match render_mermaid_output(pos_src, ThemeMode::Dark) {
            Ok(MermaidRenderOutput::DrawList(list)) => list,
            Ok(MermaidRenderOutput::Svg(_)) => {
                panic!("expected native DrawList for positive stroke")
            }
            Err(err) => panic!("positive stroke render failed: {err}"),
        };
        let zero_has_zero_stroke_with_fill = zero_list.draw_list().groups().iter().any(|g| {
            g.items.iter().any(|item| match item {
                merman::draw_list::DrawItem::Rect { paint, .. }
                | merman::draw_list::DrawItem::Polygon { paint, .. } => {
                    paint.fill.is_some() && paint.stroke.is_some_and(|s| s.width == 0.0)
                }
                merman::draw_list::DrawItem::Path(path) => {
                    path.paint.fill.is_some() && path.paint.stroke.is_some_and(|s| s.width == 0.0)
                }
                _ => false,
            })
        });
        let pos_has_positive_stroke = pos_list.draw_list().groups().iter().any(|g| {
            g.items.iter().any(|item| match item {
                merman::draw_list::DrawItem::Rect { paint, .. }
                | merman::draw_list::DrawItem::Polygon { paint, .. } => {
                    paint.stroke.is_some_and(|s| s.width > 0.0)
                }
                merman::draw_list::DrawItem::Path(path) => {
                    path.paint.stroke.is_some_and(|s| s.width > 0.0)
                }
                _ => false,
            })
        });
        assert!(zero_has_zero_stroke_with_fill);
        assert!(pos_has_positive_stroke);

        // #986 / #999: Transformed zero-width stroke stays native; positive stroke triggers fallback.
        let attach_transform = |dl: &merman::DrawList, want_zero: bool| -> merman::DrawList {
            let mut val = serde_json::to_value(dl).expect("serialize DrawList");
            let groups = val["groups"].as_array_mut().expect("groups array");
            let mut touched = false;
            for g in groups {
                let Some(items) = g["items"].as_array() else {
                    continue;
                };
                let matching: Vec<serde_json::Value> = items
                    .iter()
                    .filter(|item| {
                        let w = item["paint"]["stroke"]["width"].as_f64();
                        if want_zero {
                            w == Some(0.0)
                        } else {
                            w.is_some_and(|v| v > 0.0)
                        }
                    })
                    .cloned()
                    .collect();
                if !matching.is_empty() {
                    // Isolate shape items so Text in the same node group does not trigger fallback.
                    g["items"] = serde_json::Value::Array(matching);
                    g["effects"] = serde_json::json!({
                        "transform": { "columns": [[1.0, 0.2], [0.0, 1.0]], "translation": [0.0, 0.0] }
                    });
                    touched = true;
                }
            }
            assert!(
                touched,
                "expected matching stroke group (want_zero={want_zero})"
            );
            serde_json::from_value(val).expect("deserialize transformed DrawList")
        };
        let transformed_zero = attach_transform(zero_list.draw_list(), true);
        let transformed_pos = attach_transform(pos_list.draw_list(), false);
        assert!(
            !mermaid_draw::draw_list_requires_svg_fallback(&transformed_zero),
            "transformed zero-width stroke must not trigger SVG fallback"
        );
        assert!(
            mermaid_draw::draw_list_requires_svg_fallback(&transformed_pos),
            "transformed positive-width stroke must trigger SVG fallback"
        );

        struct PaintQuadCounts {
            filled_node_quads: usize,
            bordered_quads: usize,
        }
        let mut paint_and_inspect =
            |prepared: std::sync::Arc<mermaid_draw::PreparedDrawList>| -> PaintQuadCounts {
                let (_root, visual_cx) = cx.add_window_view(move |_window, _cx| {
                    struct Probe(std::sync::Arc<mermaid_draw::PreparedDrawList>);
                    impl gpui::Render for Probe {
                        fn render(
                            &mut self,
                            _window: &mut gpui::Window,
                            _cx: &mut gpui::Context<Self>,
                        ) -> impl gpui::IntoElement {
                            let bounds = gpui::Bounds::new(
                                gpui::point(gpui::px(0.), gpui::px(0.)),
                                gpui::size(gpui::px(400.), gpui::px(400.)),
                            );
                            let mask = gpui::ContentMask { bounds };
                            let p = std::sync::Arc::clone(&self.0);
                            gpui::canvas(
                                |_, _, _| (),
                                move |_, (), window, cx| {
                                    window.with_content_mask(Some(mask), |window| {
                                        mermaid_draw::paint_draw_list(bounds, &p, window, cx);
                                    });
                                },
                            )
                        }
                    }
                    Probe(prepared)
                });
                visual_cx.update(|window, cx| {
                    window.draw(cx).clear(cx);
                    let scale = window.scale_factor();
                    let quads = window.painted_quads();
                    let zero_scaled = gpui::px(0.).scale(scale);
                    let max_scaled = gpui::px(399.).scale(scale);
                    let filled_node_quads = quads
                        .iter()
                        .filter(|q| {
                            q.bounds.size.width > zero_scaled
                                && q.bounds.size.width < max_scaled
                                && q.background != gpui::transparent_black().into()
                        })
                        .count();
                    let bordered_quads = quads
                        .iter()
                        .filter(|q| q.border_widths != gpui::Edges::all(zero_scaled))
                        .count();
                    PaintQuadCounts {
                        filled_node_quads,
                        bordered_quads,
                    }
                })
            };

        let zero_counts = paint_and_inspect(zero_list);
        let pos_counts = paint_and_inspect(pos_list);
        assert!(
            zero_counts.filled_node_quads >= 1,
            "zero-width stroke node must preserve fill quad"
        );
        assert_eq!(
            zero_counts.bordered_quads, 0,
            "zero-width stroke node must not emit bordered quads"
        );
        assert!(
            pos_counts.bordered_quads >= 1,
            "positive-width stroke control must emit bordered quad (got {})",
            pos_counts.bordered_quads
        );
    }

    #[gpui::test]
    async fn render_block_caches_draw_list_and_errors(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
        });
        let plugin = MermaidMarkdownPlugin::new();
        let valid_src = "flowchart LR\n  A[One] --> B[Two] --> C[Three] --> D[Four] --> E[Five]";
        let light_valid_key = MermaidCacheKey {
            dark: false,
            source_hash: hash_source(valid_src),
        };
        let dark_valid_key = MermaidCacheKey {
            dark: true,
            source_hash: hash_source(valid_src),
        };
        let invalid_src = "";
        let invalid_key = MermaidCacheKey {
            dark: false,
            source_hash: hash_source(invalid_src),
        };
        let visual_cx = cx.add_empty_window();

        visual_cx.update(|window, cx| {
            gpui_component::Theme::change(ThemeMode::Light, Some(window), cx);
            let _ = plugin.render_block(valid_src, 0, window, cx);
            gpui_component::Theme::change(ThemeMode::Dark, Some(window), cx);
            let _ = plugin.render_block(valid_src, 0, window, cx);
            let guard = plugin
                .state
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            assert!(guard.in_flight.contains(&light_valid_key));
            assert!(guard.in_flight.contains(&dark_valid_key));
            assert!(guard.entries.peek(&light_valid_key).is_none());
        });
        visual_cx.run_until_parked();
        {
            let guard = plugin
                .state
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            assert!(guard.in_flight.is_empty());
            match guard.entries.peek(&light_valid_key) {
                Some(CachedMermaidBlock::DrawList(_)) => {}
                Some(CachedMermaidBlock::SvgImage(_)) => panic!("expected DrawList, got SvgImage"),
                Some(CachedMermaidBlock::Failed(err)) => {
                    panic!("expected DrawList for light, got Failed: {err}")
                }
                None => panic!("missing light cached entry"),
            }
            match guard.entries.peek(&dark_valid_key) {
                Some(CachedMermaidBlock::DrawList(_)) => {}
                Some(CachedMermaidBlock::SvgImage(_)) => panic!("expected DrawList, got SvgImage"),
                Some(CachedMermaidBlock::Failed(err)) => {
                    panic!("expected DrawList for dark, got Failed: {err}")
                }
                None => panic!("missing dark cached entry"),
            }
        }

        visual_cx.update(|window, cx| {
            gpui_component::Theme::change(ThemeMode::Light, Some(window), cx);
            let _ = plugin.render_block(invalid_src, 0, window, cx);
        });
        visual_cx.run_until_parked();
        let cached = {
            let guard = plugin
                .state
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            guard.entries.peek(&invalid_key).cloned()
        };
        assert!(matches!(cached, Some(CachedMermaidBlock::Failed(_))));
        plugin.state.lock().unwrap().entries.insert(
            invalid_key,
            CachedMermaidBlock::Failed(SharedString::from("sentinel cached error")),
        );
        visual_cx.update(|window, cx| {
            let _ = plugin.render_block(invalid_src, 0, window, cx);
        });
        visual_cx.run_until_parked();
        let still_sentinel = {
            let guard = plugin
                .state
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            matches!(
                guard.entries.peek(&invalid_key),
                Some(CachedMermaidBlock::Failed(msg)) if msg.as_ref() == "sentinel cached error"
            )
        };
        assert!(still_sentinel);

        visual_cx.update(|window, cx| {
            gpui_component::Theme::change(ThemeMode::Dark, Some(window), cx);
            for idx in 0..(MERMAID_CACHE_CAPACITY + 4) {
                let invalid_filler = format!("invalid diagram block {idx}");
                let _ = plugin.render_block(&invalid_filler, 0, window, cx);
            }
        });
        visual_cx.run_until_parked();
        let guard = plugin
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        assert!(guard.in_flight.is_empty());
        assert_eq!(guard.entries.len(), MERMAID_CACHE_CAPACITY);
        assert!(guard.entries.peek(&light_valid_key).is_none());
    }

    #[gpui::test]
    async fn mermaid_inside_selectable_markdown_card_scrolls_and_drags_scrollbar(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::{
            Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PlatformInput,
            ScrollDelta, ScrollEvent, ScrollSource, TouchPhase, point,
        };
        use gpui_component::{Root, v_flex};

        use crate::ui::kit::{markdown_view, surface_card};

        cx.update(|cx| {
            gpui_component::init(cx);
        });
        let plugin = MermaidMarkdownPlugin::new();
        let wide_src = "flowchart LR\n  A[\"POST /reviews\"] --> B[\"Validate (incl. no NUL) & answerKey()\"] --> C[\"Replay lookup (reviews)\"] -->|miss| D[\"Tx1: LEFT JOIN cards + card_progress + review_grade_cache\"] --> E[\"grade()\"] --> F[\"persist()\"]";
        let md = format!("### High-Level Flow\n\n```mermaid\n{wide_src}\n```\n");

        struct OverviewLikeHost {
            plugin: MermaidMarkdownPlugin,
            markdown: String,
            parent_handle: ScrollHandle,
        }
        impl Render for OverviewLikeHost {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> impl IntoElement {
                let palette = ThemePalette::for_mode(ThemeMode::Dark);
                let card = surface_card(palette).child(
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .p(px(14.))
                        .gap(px(8.))
                        .child(markdown_view(
                            "overview-high-level-flow",
                            self.markdown.clone(),
                            self.plugin.clone(),
                            palette,
                        )),
                );
                div()
                    .id("overview-parent-scroll")
                    .w(px(380.))
                    .h(px(360.))
                    .overflow_x_hidden()
                    .overflow_y_scroll()
                    .restrict_scroll_to_axis()
                    .track_scroll(&self.parent_handle)
                    .child(
                        v_flex()
                            .w_full()
                            .min_w_0()
                            .p(px(12.))
                            .gap(px(12.))
                            .child(card)
                            .child(div().w_full().h(px(800.))),
                    )
            }
        }

        let parent_handle = ScrollHandle::new();
        let (_root_view, visual_cx) = cx.add_window_view({
            let parent_handle = parent_handle.clone();
            move |window, cx| {
                let host = cx.new(|_| OverviewLikeHost {
                    plugin,
                    markdown: md,
                    parent_handle,
                });
                Root::new(host, window, cx)
            }
        });

        visual_cx.update(|window, cx| {
            window.resize(size(px(380.), px(360.)));
            window.draw(cx).clear(cx);
        });
        visual_cx.run_until_parked();
        for _ in 0..4 {
            visual_cx.update(|window, cx| {
                window.draw(cx).clear(cx);
            });
        }

        let instance_hash =
            block_instance_hash(hash_source(wide_src), "### High-Level Flow\n\n".len());
        let vp_sel: &'static str =
            Box::leak(format!("mermaid-vp-{instance_hash:x}").into_boxed_str());
        let content_sel: &'static str =
            Box::leak(format!("mermaid-content-{instance_hash:x}").into_boxed_str());
        let vp_bounds = visual_cx
            .debug_bounds(vp_sel)
            .expect("diagram viewport bounds recorded");
        let content_bounds_initial = visual_cx
            .debug_bounds(content_sel)
            .expect("diagram content bounds recorded");
        assert!(
            content_bounds_initial.size.width > vp_bounds.size.width,
            "wide Mermaid diagram inside TextView::markdown must overflow horizontally, got content={content_bounds_initial:?}, vp={vp_bounds:?}"
        );

        let wheel_pos = point(
            vp_bounds.origin.x + vp_bounds.size.width / 2.0,
            vp_bounds.origin.y + vp_bounds.size.height / 2.0,
        );
        visual_cx.update(|window, cx| {
            let _ = window.dispatch_event(
                PlatformInput::Scroll(ScrollEvent {
                    position: wheel_pos,
                    delta: ScrollDelta::Lines(point(0., -3.)),
                    modifiers: Modifiers::none(),
                    touch_phase: TouchPhase::Moved,
                    source: ScrollSource::default(),
                }),
                cx,
            );
            window.draw(cx).clear(cx);
        });
        let parent_y_after_plain = parent_handle.offset().y;
        let content_after_plain = visual_cx
            .debug_bounds(content_sel)
            .expect("diagram content bounds after plain wheel");
        assert!(
            parent_y_after_plain < px(0.),
            "plain vertical wheel over Mermaid diagram must scroll vertical parent, got {parent_y_after_plain:?}"
        );
        assert_eq!(
            content_after_plain.origin.x, content_bounds_initial.origin.x,
            "plain vertical wheel over Mermaid diagram must not scroll horizontally"
        );

        let vp_after_plain = visual_cx
            .debug_bounds(vp_sel)
            .expect("diagram viewport bounds after plain wheel");
        let wheel_pos_after_plain = point(
            vp_after_plain.origin.x + vp_after_plain.size.width / 2.0,
            vp_after_plain.origin.y + vp_after_plain.size.height / 2.0,
        );
        visual_cx.update(|window, cx| {
            let _ = window.dispatch_event(
                PlatformInput::Scroll(ScrollEvent {
                    position: wheel_pos_after_plain,
                    delta: ScrollDelta::Lines(point(0., -5.)),
                    modifiers: Modifiers {
                        shift: true,
                        ..Default::default()
                    },
                    touch_phase: TouchPhase::Moved,
                    source: ScrollSource::default(),
                }),
                cx,
            );
            window.draw(cx).clear(cx);
        });
        let content_after_shift = visual_cx
            .debug_bounds(content_sel)
            .expect("diagram content bounds after shift wheel");
        assert!(
            content_after_shift.origin.x < content_after_plain.origin.x,
            "Shift+wheel over Mermaid diagram must scroll horizontally, before={:?}, after={:?}",
            content_after_plain.origin.x,
            content_after_shift.origin.x
        );
        assert_eq!(
            parent_handle.offset().y,
            parent_y_after_plain,
            "Shift+wheel over Mermaid diagram must not scroll vertical parent"
        );

        let full_sweep = -(content_bounds_initial.size.width + px(400.));
        visual_cx.update(|window, cx| {
            let _ = window.dispatch_event(
                PlatformInput::Scroll(ScrollEvent {
                    position: wheel_pos_after_plain,
                    delta: ScrollDelta::Pixels(point(full_sweep, px(0.))),
                    modifiers: Modifiers::none(),
                    touch_phase: TouchPhase::Moved,
                    source: ScrollSource::default(),
                }),
                cx,
            );
            window.draw(cx).clear(cx);
        });
        let content_after_sweep = visual_cx
            .debug_bounds(content_sel)
            .expect("diagram content bounds after sweep");
        assert!(
            content_after_sweep.right() <= vp_after_plain.right(),
            "horizontal sweep must reach full right end: content_right={:?}, vp_right={:?}",
            content_after_sweep.right(),
            vp_after_plain.right()
        );

        // Scroll back to origin via positive wheel sweep, then verify scrollbar thumb drag.
        visual_cx.update(|window, cx| {
            let _ = window.dispatch_event(
                PlatformInput::Scroll(ScrollEvent {
                    position: wheel_pos_after_plain,
                    delta: ScrollDelta::Pixels(point(-full_sweep, px(0.))),
                    modifiers: Modifiers::none(),
                    touch_phase: TouchPhase::Moved,
                    source: ScrollSource::default(),
                }),
                cx,
            );
            window.draw(cx).clear(cx);
            window.draw(cx).clear(cx);
        });
        let vp_for_drag = visual_cx
            .debug_bounds(vp_sel)
            .expect("diagram viewport bounds before drag");
        let content_before_drag = visual_cx
            .debug_bounds(content_sel)
            .expect("diagram content bounds before drag");
        let drag_start = point(
            vp_for_drag.origin.x + px(24.),
            vp_for_drag.bottom() - px(6.),
        );
        let drag_end = point(
            vp_for_drag.origin.x + px(140.),
            vp_for_drag.bottom() - px(6.),
        );
        visual_cx.update(|window, cx| {
            let _ = window.dispatch_event(
                PlatformInput::MouseDown(MouseDownEvent {
                    button: MouseButton::Left,
                    position: drag_start,
                    modifiers: Modifiers::none(),
                    click_count: 1,
                    first_mouse: false,
                }),
                cx,
            );
            let _ = window.dispatch_event(
                PlatformInput::MouseMove(MouseMoveEvent {
                    position: drag_end,
                    pressed_button: Some(MouseButton::Left),
                    modifiers: Modifiers::none(),
                }),
                cx,
            );
            let _ = window.dispatch_event(
                PlatformInput::MouseUp(MouseUpEvent {
                    button: MouseButton::Left,
                    position: drag_end,
                    modifiers: Modifiers::none(),
                    click_count: 1,
                }),
                cx,
            );
            window.draw(cx).clear(cx);
        });
        let content_after_drag = visual_cx
            .debug_bounds(content_sel)
            .expect("diagram content bounds after drag");
        assert!(
            content_after_drag.origin.x < content_before_drag.origin.x,
            "dragging horizontal scrollbar thumb inside selectable TextView must scroll Mermaid diagram, before={:?}, after={:?}",
            content_before_drag.origin.x,
            content_after_drag.origin.x
        );
    }

    #[gpui::test]
    async fn duplicate_mermaid_blocks_scroll_independently(cx: &mut gpui::TestAppContext) {
        use gpui::{
            Modifiers, PlatformInput, ScrollDelta, ScrollEvent, ScrollSource, TouchPhase, point,
        };
        use gpui_component::Root;

        use crate::ui::kit::markdown_view;

        cx.update(gpui_component::init);
        let wide_src = "flowchart LR\n  A[Alpha Service] --> B[Beta Service] --> C[Gamma Service] --> D[Delta Service]";
        let prefix = "### Duplicate Blocks\n\n";
        let fence = format!("```mermaid\n{wide_src}\n```");
        let sep = "\n\nSpacer\n\n";
        let md = format!("{prefix}{fence}{sep}{fence}");
        let offset_1 = prefix.len();
        let offset_2 = prefix.len() + fence.len() + sep.len();
        let plugin = MermaidMarkdownPlugin::new();

        struct DualHost {
            plugin: MermaidMarkdownPlugin,
            markdown: String,
        }
        impl Render for DualHost {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> impl IntoElement {
                let palette = ThemePalette::for_mode(ThemeMode::Dark);
                div().size_full().bg(palette.bg).child(markdown_view(
                    "dual-mermaid-md",
                    self.markdown.clone(),
                    self.plugin.clone(),
                    palette,
                ))
            }
        }

        let (_root, visual_cx) = cx.add_window_view(move |window, cx| {
            let host = cx.new(|_| DualHost {
                plugin,
                markdown: md,
            });
            Root::new(host, window, cx)
        });
        visual_cx.simulate_resize(size(px(380.), px(900.)));
        visual_cx.update(|window, cx| {
            window.draw(cx).clear(cx);
        });
        visual_cx.run_until_parked();
        for _ in 0..4 {
            visual_cx.update(|window, cx| {
                window.draw(cx).clear(cx);
            });
        }

        let src_hash = hash_source(wide_src);
        let h1 = block_instance_hash(src_hash, offset_1);
        let h2 = block_instance_hash(src_hash, offset_2);
        assert_ne!(h1, h2);
        let vp1_sel: &'static str = Box::leak(format!("mermaid-vp-{h1:x}").into_boxed_str());
        let c1_sel: &'static str = Box::leak(format!("mermaid-content-{h1:x}").into_boxed_str());
        let vp2_sel: &'static str = Box::leak(format!("mermaid-vp-{h2:x}").into_boxed_str());
        let c2_sel: &'static str = Box::leak(format!("mermaid-content-{h2:x}").into_boxed_str());

        let vp1 = visual_cx.debug_bounds(vp1_sel).expect("first viewport");
        let c1_before = visual_cx.debug_bounds(c1_sel).expect("first content");
        let _vp2 = visual_cx.debug_bounds(vp2_sel).expect("second viewport");
        let c2_before = visual_cx.debug_bounds(c2_sel).expect("second content");
        assert!(
            c1_before.size.width > vp1.size.width,
            "first Mermaid block must overflow viewport horizontally (content={c1_before:?}, vp={vp1:?})"
        );

        visual_cx.update(|window, cx| {
            let _ = window.dispatch_event(
                PlatformInput::Scroll(ScrollEvent {
                    position: vp1.center(),
                    delta: ScrollDelta::Pixels(point(px(-120.), px(0.))),
                    modifiers: Modifiers::none(),
                    touch_phase: TouchPhase::Moved,
                    source: ScrollSource::default(),
                }),
                cx,
            );
            window.draw(cx).clear(cx);
        });

        let c1_after = visual_cx.debug_bounds(c1_sel).expect("first content after");
        let c2_after = visual_cx
            .debug_bounds(c2_sel)
            .expect("second content after");
        assert!(
            c1_after.origin.x < c1_before.origin.x,
            "scrolling first duplicate Mermaid block must shift first content left (before={:?}, after={:?})",
            c1_before.origin.x,
            c1_after.origin.x
        );
        assert_eq!(
            c2_after.origin.x, c2_before.origin.x,
            "scrolling first duplicate Mermaid block must leave second content unchanged"
        );
    }
}
