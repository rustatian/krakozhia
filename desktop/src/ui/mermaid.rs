use std::collections::HashSet;
use std::hash::{Hash as _, Hasher as _};
use std::sync::{Arc, Mutex, OnceLock};

use gpui::{
    App, AppContext as _, IntoElement, ParentElement as _, RenderImage, SharedString, Styled as _,
    Window, div, img, px,
};
use gpui_component::text::{MarkdownNode, MarkdownParseContext, MarkdownPlugin, markdown_ast};
use gpui_component::{ActiveTheme as _, ThemeMode};
use merman::Renderer;
use merman::svg::SvgPipeline;
use merman::theme::{Appearance, BuiltinPreset};

use crate::state::BoundedLru;
use crate::theme::{MONO_FONT, ThemePalette};
use crate::ui::kit::Metrics;

const MERMAID_CACHE_CAPACITY: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct MermaidCacheKey {
    dark: bool,
    source_hash: u64,
}

#[derive(Clone)]
enum CachedMermaidBlock {
    Rendered(Arc<RenderImage>),
    Failed(SharedString),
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

fn cached_mermaid_renderer(mode: ThemeMode) -> Result<&'static Renderer, String> {
    static DARK_RENDERER: OnceLock<Result<Renderer, String>> = OnceLock::new();
    static LIGHT_RENDERER: OnceLock<Result<Renderer, String>> = OnceLock::new();

    let slot = match mode {
        ThemeMode::Dark => &DARK_RENDERER,
        ThemeMode::Light => &LIGHT_RENDERER,
    };
    let result = slot.get_or_init(|| {
        let appearance = match mode {
            ThemeMode::Dark => Appearance::Dark,
            ThemeMode::Light => Appearance::Light,
        };
        Renderer::builder()
            .with_svg_pipeline(SvgPipeline::resvg_safe())
            .with_theme_preset(BuiltinPreset::Studio, Some(appearance))
            .build()
            .map_err(|err| format!("mermaid renderer error: {err}"))
    });
    match result {
        Ok(renderer) => Ok(renderer),
        Err(err) => Err(err.clone()),
    }
}

/// Renders Mermaid source to a resvg-safe Studio-themed SVG string using `merman`.
fn render_mermaid_svg(source: &str, mode: ThemeMode) -> Result<String, String> {
    let renderer = cached_mermaid_renderer(mode)?;
    let output = renderer
        .render_svg(source)
        .map_err(|err| format!("mermaid render error: {err}"))?;
    Ok(output.svg().to_string())
}

/// `TextView` plugin intercepting `mermaid` fenced code blocks into asynchronously rasterized GPUI images.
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
    /// Creates a shared Mermaid Markdown block plugin with a bounded image cache.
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
            .rounded(px(8.))
            .bg(palette.surface)
            .border_1()
            .border_color(palette.border)
            .text_size(px(Metrics::TYPE_DESC))
            .text_color(palette.fg_muted)
            .child("Rendering diagram...")
            .into_any_element()
    }

    /// Renders raw Mermaid source into a cached polychrome image, placeholder while rasterizing off-thread, or error diagnostic element.
    fn render_block(&self, source: &str, window: &mut Window, cx: &mut App) -> gpui::AnyElement {
        let mode = cx.theme().mode;
        let palette = ThemePalette::for_mode(mode);
        let key = MermaidCacheKey {
            dark: mode == ThemeMode::Dark,
            source_hash: hash_source(source),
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
            CacheLookup::Hit(CachedMermaidBlock::Rendered(rendered)) => div()
                .my_2()
                .p(px(10.))
                .rounded(px(8.))
                .bg(palette.surface)
                .border_1()
                .border_color(palette.border)
                .overflow_hidden()
                .child(img(rendered).max_w_full())
                .into_any_element(),
            CacheLookup::Hit(CachedMermaidBlock::Failed(err)) => div()
                .my_2()
                .p(px(10.))
                .rounded(px(8.))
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
                    let rendered = executor
                        .spawn(async move {
                            render_mermaid_svg(&source_owned, mode).and_then(|svg| {
                                svg_renderer
                                    .render_single_frame(svg.as_bytes(), 1.0)
                                    .map_err(|err| {
                                        format!("mermaid svg rasterization error: {err}")
                                    })
                            })
                        })
                        .await;
                    let next_entry = match rendered {
                        Ok(image) => CachedMermaidBlock::Rendered(image),
                        Err(err) => CachedMermaidBlock::Failed(SharedString::from(err)),
                    };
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

    #[test]
    fn render_mermaid_svg_table() {
        let flowchart = "flowchart LR\n  A[Start] --> B[End]";
        let svg_dark =
            render_mermaid_svg(flowchart, ThemeMode::Dark).expect("render dark mermaid svg");
        assert!(svg_dark.contains("<svg"));
        assert!(svg_dark.contains("Start"));
        assert!(svg_dark.contains("End"));

        let svg_light =
            render_mermaid_svg(flowchart, ThemeMode::Light).expect("render light mermaid svg");
        assert!(svg_light.contains("<svg"));
        assert!(svg_light.contains("Start"));
        assert!(svg_light.contains("End"));
        assert_ne!(svg_dark, svg_light);

        let invalid = render_mermaid_svg("", ThemeMode::Dark);
        assert!(invalid.is_err());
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
    async fn render_block_caches_by_theme_errors_and_bounds_capacity(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(|cx| {
            gpui_component::init(cx);
        });
        let plugin = MermaidMarkdownPlugin::new();
        let valid_src = "flowchart LR\n  A[One] --> B[Two]";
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

        // 1. Dark and Light renders enqueue in-flight immediately and complete asynchronously.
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
            assert!(matches!(
                guard.entries.peek(&light_valid_key),
                Some(CachedMermaidBlock::Rendered(_))
            ));
            assert!(matches!(
                guard.entries.peek(&dark_valid_key),
                Some(CachedMermaidBlock::Rendered(_))
            ));
        }

        // 2. Render errors are cached so subsequent calls avoid re-invoking merman.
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

        // 3. Rendering past MERMAID_CACHE_CAPACITY evicts oldest completed entries without looping in-flight keys.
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
}
