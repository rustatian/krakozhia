use std::collections::HashSet;
use std::hash::{Hash as _, Hasher as _};
use std::sync::{Arc, Mutex, OnceLock};

use gpui::{
    App, AppContext as _, InteractiveElement as _, IntoElement, ParentElement as _, RenderImage,
    ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled as _, Window, canvas, div,
    img, px,
};
use gpui_component::scroll::{Scrollbar, ScrollbarMode};
use gpui_component::text::{MarkdownNode, MarkdownParseContext, MarkdownPlugin, markdown_ast};
use gpui_component::{ActiveTheme as _, ThemeMode, h_flex};
use merman::svg::{RenderError as SvgRenderError, SvgPipeline};
use merman::theme::{Appearance, ThemeCompiler, ThemeSelection};
use merman::{DrawList, MermaidConfig, OperationControl, RenderError, Renderer};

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
    DrawList(Arc<DrawList>),
    SvgImage(Arc<RenderImage>),
    Failed(SharedString),
}

enum MermaidRenderOutput {
    DrawList(Arc<DrawList>),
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
        Ok(draw_list) => Ok(MermaidRenderOutput::DrawList(Arc::new(draw_list))),
        Err(RenderError::Svg(SvgRenderError::UnsupportedSvgOutputProfile { .. })) => {
            render_mermaid_svg(source, mode).map(MermaidRenderOutput::Svg)
        }
        Err(err) => Err(format!("mermaid render error: {err}")),
    }
}

fn wrap_scrollable_diagram(
    source_hash: u64,
    content: gpui::AnyElement,
    palette: ThemePalette,
    window: &mut Window,
    cx: &mut App,
) -> gpui::AnyElement {
    let scroll_handle = window.use_keyed_state(
        SharedString::from(format!("mermaid-scroll-{source_hash:x}")),
        cx,
        |_, _| ScrollHandle::new(),
    );
    let handle = scroll_handle.read(cx).clone();
    let shift_handle = handle.clone();
    div()
        .id(SharedString::from(format!("mermaid-frame-{source_hash:x}")))
        .relative()
        .my_2()
        .w_full()
        .min_w_0()
        .rounded(px(Metrics::RADIUS_LG))
        .bg(palette.bg)
        .border_1()
        .border_color(palette.border)
        .overflow_hidden()
        .child(
            h_flex()
                .id(SharedString::from(format!(
                    "mermaid-scroll-vp-{source_hash:x}"
                )))
                .w_full()
                .min_w_0()
                .overflow_x_scroll()
                .restrict_scroll_to_axis()
                .track_scroll(&handle)
                .on_scroll(move |event: &gpui::ScrollEvent, window, cx| {
                    if !event.modifiers.shift {
                        return;
                    }
                    let max_x = shift_handle.max_offset().x;
                    if max_x <= px(0.) {
                        return;
                    }
                    let pixel_delta = event.delta.pixel_delta(px(20.));
                    if pixel_delta.x != px(0.) || pixel_delta.y == px(0.) {
                        return;
                    }
                    let offset = shift_handle.offset();
                    let next_x = (offset.x + pixel_delta.y).clamp(-max_x, px(0.));
                    if next_x != offset.x {
                        shift_handle.set_offset(gpui::point(next_x, offset.y));
                        window.refresh();
                    }
                    cx.stop_propagation();
                })
                .p(px(12.))
                .pb(px(18.))
                .child(content),
        )
        .child(
            Scrollbar::horizontal(&handle)
                .id(SharedString::from(format!("mermaid-hbar-{source_hash:x}")))
                .mode(ScrollbarMode::Always),
        )
        .into_any_element()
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
    fn render_block(&self, source: &str, window: &mut Window, cx: &mut App) -> gpui::AnyElement {
        let mode = cx.theme().mode;
        let palette = ThemePalette::for_mode(mode);
        let source_hash = hash_source(source);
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
                let sz = mermaid_draw::draw_list_size(&draw_list);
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
                    source_hash,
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
                    source_hash,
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
                    let updated = {
                        let mut guard = state.lock().unwrap_or_else(|poison| poison.into_inner());
                        let was_in_flight = guard.in_flight.remove(&key);
                        if was_in_flight && guard.entries.peek(&key).is_none() {
                            guard.entries.insert(key, next_entry);
                            true
                        } else {
                            false
                        }
                    };
                    if updated {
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
        MarkdownNode::new("mermaid", code.value.clone())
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
        let source = node
            .data::<String>()
            .map(String::as_str)
            .unwrap_or_else(|| node.as_text());
        self.render_block(source, window, cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Context, Render, size};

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

    #[gpui::test]
    async fn render_block_caches_draw_list_errors_and_scrolls_horizontally(
        cx: &mut gpui::TestAppContext,
    ) {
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
            let _ = plugin.render_block(valid_src, window, cx);
            gpui_component::Theme::change(ThemeMode::Dark, Some(window), cx);
            let _ = plugin.render_block(valid_src, window, cx);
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
            let _ = plugin.render_block(invalid_src, window, cx);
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
            let _ = plugin.render_block(invalid_src, window, cx);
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
                let _ = plugin.render_block(&invalid_filler, window, cx);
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
    async fn render_block_draw_list_paints_and_scrolls_horizontally(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
        });
        let plugin = MermaidMarkdownPlugin::new();
        let valid_src = "flowchart LR\n  A[One] --> B[Two] --> C[Three] --> D[Four] --> E[Five]";

        struct DiagramHost {
            plugin: MermaidMarkdownPlugin,
            source: &'static str,
            handle: Option<ScrollHandle>,
        }
        impl Render for DiagramHost {
            fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let source_hash = hash_source(self.source);
                let el = self.plugin.render_block(self.source, window, cx);
                let h = window.use_keyed_state(
                    SharedString::from(format!("mermaid-scroll-{source_hash:x}")),
                    cx,
                    |_, _| ScrollHandle::new(),
                );
                self.handle = Some(h.read(cx).clone());
                div().w(px(320.)).h(px(300.)).child(el)
            }
        }

        let host_window = cx.add_window(|_, _| DiagramHost {
            plugin: plugin.clone(),
            source: valid_src,
            handle: None,
        });
        let any_window: gpui::AnyWindowHandle = host_window.into();
        cx.update(|cx| {
            let _ = any_window.update(cx, |_, window, cx| {
                window.resize(size(px(320.), px(300.)));
                window.draw(cx).clear(cx);
            });
        });
        cx.run_until_parked();
        cx.update(|cx| {
            let _ = any_window.update(cx, |_, window, cx| {
                window.draw(cx).clear(cx);
            });
        });
        let max_x = host_window
            .read_with(cx, |host, _| {
                host.handle.as_ref().expect("scroll handle").max_offset().x
            })
            .expect("read handle");
        assert!(
            max_x > px(0.),
            "wide DrawList diagram should overflow horizontally in a 320px host, got max_x={max_x:?}"
        );
    }
}
