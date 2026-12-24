pub mod findings;
pub mod graph;
pub mod header;
pub mod highlight;
pub mod inbox;
pub mod layout;
pub mod markdown;
pub mod modals;
pub mod overview;
pub mod theme;

pub use layout::UiLayout;

use chrono::{DateTime, Utc};
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Margin, Rect};
use ratatui::text::{Line, Span};

use crate::state::{AppState, DetailTab, Route};

/// Zero-allocation FNV-1a hasher with per-field tags and length prefixes for render-cache keys.
pub(super) struct ContentHash(u64);

impl ContentHash {
    const OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0100_0000_01b3;

    pub(super) const fn new() -> Self {
        Self(Self::OFFSET_BASIS)
    }

    fn write_byte(&mut self, byte: u8) {
        self.0 ^= u64::from(byte);
        self.0 = self.0.wrapping_mul(Self::PRIME);
    }

    pub(super) fn write_str(&mut self, s: &str) {
        self.write_byte(0xff);
        self.write_u64(s.len() as u64);
        for &b in s.as_bytes() {
            self.write_byte(b);
        }
    }

    pub(super) fn write_u64(&mut self, v: u64) {
        self.write_byte(0xfe);
        for b in v.to_le_bytes() {
            self.write_byte(b);
        }
    }

    pub(super) fn write_bool(&mut self, b: bool) {
        self.write_byte(0xfd);
        self.write_byte(u8::from(b));
    }

    pub(super) const fn finish(self) -> u64 {
        self.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct FindingRenderKeyRef<'a> {
    pub(super) audit_id: &'a str,
    pub(super) finding_id: i64,
    pub(super) updated_at: DateTime<Utc>,
    pub(super) width: u16,
    pub(super) content_hash: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FindingRenderKey {
    audit_id: String,
    finding_id: i64,
    updated_at: DateTime<Utc>,
    width: u16,
    content_hash: u64,
}

impl FindingRenderKey {
    fn matches(&self, key: FindingRenderKeyRef<'_>) -> bool {
        self.audit_id == key.audit_id
            && self.finding_id == key.finding_id
            && self.updated_at == key.updated_at
            && self.width == key.width
            && self.content_hash == key.content_hash
    }

    fn from_ref(key: FindingRenderKeyRef<'_>) -> Self {
        Self {
            audit_id: key.audit_id.to_string(),
            finding_id: key.finding_id,
            updated_at: key.updated_at,
            width: key.width,
            content_hash: key.content_hash,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct OverviewRenderKeyRef<'a> {
    pub(super) review_id: &'a str,
    pub(super) revision: i32,
    pub(super) width: u16,
    pub(super) compact: bool,
    pub(super) content_hash: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct OverviewRenderKey {
    review_id: String,
    revision: i32,
    width: u16,
    compact: bool,
    content_hash: u64,
}

impl OverviewRenderKey {
    fn matches(&self, key: OverviewRenderKeyRef<'_>) -> bool {
        self.review_id == key.review_id
            && self.revision == key.revision
            && self.width == key.width
            && self.compact == key.compact
            && self.content_hash == key.content_hash
    }

    fn from_ref(key: OverviewRenderKeyRef<'_>) -> Self {
        Self {
            review_id: key.review_id.to_string(),
            revision: key.revision,
            width: key.width,
            compact: key.compact,
            content_hash: key.content_hash,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct DesignDocRenderKeyRef<'a> {
    pub(super) review_id: &'a str,
    pub(super) width: u16,
    pub(super) content_hash: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DesignDocRenderKey {
    review_id: String,
    width: u16,
    content_hash: u64,
}

impl DesignDocRenderKey {
    fn matches(&self, key: DesignDocRenderKeyRef<'_>) -> bool {
        self.review_id == key.review_id
            && self.width == key.width
            && self.content_hash == key.content_hash
    }

    fn from_ref(key: DesignDocRenderKeyRef<'_>) -> Self {
        Self {
            review_id: key.review_id.to_string(),
            width: key.width,
            content_hash: key.content_hash,
        }
    }
}

#[derive(Debug)]
pub(super) struct CachedLines {
    pub(super) lines: Vec<Line<'static>>,
    pub(super) total_lines: usize,
}

pub(super) fn borrow_cached_lines<'a>(lines: &'a [Line<'static>]) -> Vec<Line<'a>> {
    lines
        .iter()
        .map(|line| {
            Line::from(
                line.spans
                    .iter()
                    .map(|span| Span::styled(span.content.as_ref(), span.style))
                    .collect::<Vec<_>>(),
            )
        })
        .collect()
}

#[derive(Debug)]
struct CachedEntry<K> {
    key: K,
    value: CachedLines,
}

/// Reusable render cache owned by the runtime loop to avoid re-highlighting on ticks or scrolls.
#[derive(Debug, Default)]
pub struct RenderCache {
    finding_detail: Option<CachedEntry<FindingRenderKey>>,
    overview: Option<CachedEntry<OverviewRenderKey>>,
    design_doc: Option<CachedEntry<DesignDocRenderKey>>,
    #[cfg(test)]
    finding_hits: usize,
    #[cfg(test)]
    finding_misses: usize,
    #[cfg(test)]
    overview_hits: usize,
    #[cfg(test)]
    overview_misses: usize,
    #[cfg(test)]
    design_doc_hits: usize,
    #[cfg(test)]
    design_doc_misses: usize,
}

impl RenderCache {
    pub(super) fn get_or_build_finding_detail<F>(
        &mut self,
        key: FindingRenderKeyRef<'_>,
        build: F,
    ) -> &CachedLines
    where
        F: FnOnce() -> CachedLines,
    {
        let hit = self
            .finding_detail
            .as_ref()
            .is_some_and(|entry| entry.key.matches(key));
        if hit {
            #[cfg(test)]
            {
                self.finding_hits += 1;
            }
        } else {
            #[cfg(test)]
            {
                self.finding_misses += 1;
            }
            self.finding_detail = None;
        }
        &self
            .finding_detail
            .get_or_insert_with(|| CachedEntry {
                key: FindingRenderKey::from_ref(key),
                value: build(),
            })
            .value
    }

    pub(super) fn get_or_build_overview<F>(
        &mut self,
        key: OverviewRenderKeyRef<'_>,
        build: F,
    ) -> &CachedLines
    where
        F: FnOnce() -> CachedLines,
    {
        let hit = self
            .overview
            .as_ref()
            .is_some_and(|entry| entry.key.matches(key));
        if hit {
            #[cfg(test)]
            {
                self.overview_hits += 1;
            }
        } else {
            #[cfg(test)]
            {
                self.overview_misses += 1;
            }
            self.overview = None;
        }
        &self
            .overview
            .get_or_insert_with(|| CachedEntry {
                key: OverviewRenderKey::from_ref(key),
                value: build(),
            })
            .value
    }

    pub(super) fn get_or_build_design_doc<F>(
        &mut self,
        key: DesignDocRenderKeyRef<'_>,
        build: F,
    ) -> &CachedLines
    where
        F: FnOnce() -> CachedLines,
    {
        let hit = self
            .design_doc
            .as_ref()
            .is_some_and(|entry| entry.key.matches(key));
        if hit {
            #[cfg(test)]
            {
                self.design_doc_hits += 1;
            }
        } else {
            #[cfg(test)]
            {
                self.design_doc_misses += 1;
            }
            self.design_doc = None;
        }
        &self
            .design_doc
            .get_or_insert_with(|| CachedEntry {
                key: DesignDocRenderKey::from_ref(key),
                value: build(),
            })
            .value
    }
}

pub(super) fn inset_body(area: Rect) -> Rect {
    let horizontal = if area.width >= 100 {
        2
    } else if area.width >= 84 {
        1
    } else {
        0
    };
    let vertical = u16::from(area.height >= 26);
    area.inner(Margin {
        horizontal,
        vertical,
    })
}

/// Renders the active screen, footer, and any open modal overlay using a fresh temporary cache.
pub fn render(frame: &mut Frame<'_>, state: &AppState) -> UiLayout {
    let mut cache = RenderCache::default();
    render_with_cache(frame, state, &mut cache)
}

/// Renders the active screen, footer, and any open modal overlay while reusing `cache`.
pub fn render_with_cache(
    frame: &mut Frame<'_>,
    state: &AppState,
    cache: &mut RenderCache,
) -> UiLayout {
    let mut layout = UiLayout::default();
    let area = frame.area();
    if area.width == 0 || area.height == 0 {
        return layout;
    }
    frame.render_widget(
        ratatui::widgets::Block::default().style(theme::base_style()),
        area,
    );

    match &state.route {
        Route::Inbox => {
            let chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Min(1), Constraint::Length(1)])
                .split(area);
            inbox::render_inbox(frame, chunks[0], state, &mut layout.inbox);
            header::render_footer(frame, chunks[1], state);
        }
        Route::Detail { .. } => {
            let chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([
                    Constraint::Length(2),
                    Constraint::Min(1),
                    Constraint::Length(1),
                ])
                .split(area);
            header::render_detail_header(frame, chunks[0], state, &mut layout.detail_header);
            let body = inset_body(chunks[1]);
            let active_tab = state
                .detail
                .as_ref()
                .map_or(DetailTab::Graph, |d| d.active_tab);
            match active_tab {
                DetailTab::Graph => graph::render_graph(frame, body, state, &mut layout.graph),
                DetailTab::Findings => {
                    findings::render_findings(frame, body, state, &mut layout.findings, cache);
                }
                DetailTab::Overview => {
                    overview::render_overview(frame, body, state, &mut layout.overview, cache);
                }
            }
            header::render_footer(frame, chunks[2], state);
        }
    }

    modals::render_modal(frame, area, state, &mut layout.modal, cache);
    layout
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_cache_reuses_entry_and_invalidates_on_key_change() {
        let mut cache = RenderCache::default();
        let ts1 = DateTime::from_timestamp(100, 0).expect("ts1");
        let ts2 = DateTime::from_timestamp(200, 0).expect("ts2");
        let base = FindingRenderKeyRef {
            audit_id: "aud_1",
            finding_id: 1,
            updated_at: ts1,
            width: 80,
            content_hash: 11,
        };
        let build = || CachedLines {
            lines: vec![Line::from("cached")],
            total_lines: 1,
        };

        let _ = cache.get_or_build_finding_detail(base, build);
        let _ = cache.get_or_build_finding_detail(base, build);
        assert_eq!(cache.finding_misses, 1);
        assert_eq!(cache.finding_hits, 1);

        let variants = [
            FindingRenderKeyRef {
                audit_id: "aud_2",
                ..base
            },
            FindingRenderKeyRef {
                finding_id: 2,
                ..base
            },
            FindingRenderKeyRef {
                updated_at: ts2,
                ..base
            },
            FindingRenderKeyRef { width: 100, ..base },
            FindingRenderKeyRef {
                content_hash: 22,
                ..base
            },
        ];
        for (idx, variant) in variants.into_iter().enumerate() {
            let _ = cache.get_or_build_finding_detail(variant, build);
            assert_eq!(cache.finding_misses, idx + 2, "variant {idx} should miss");
        }
        assert_eq!(cache.finding_hits, 1);

        let ov = OverviewRenderKeyRef {
            review_id: "rev_1",
            revision: 1,
            width: 80,
            compact: false,
            content_hash: 1,
        };
        let _ = cache.get_or_build_overview(ov, build);
        let _ = cache.get_or_build_overview(ov, build);
        let _ = cache.get_or_build_overview(
            OverviewRenderKeyRef {
                content_hash: 2,
                ..ov
            },
            build,
        );
        assert_eq!(cache.overview_hits, 1);
        assert_eq!(cache.overview_misses, 2);

        let doc = DesignDocRenderKeyRef {
            review_id: "rev_1",
            width: 80,
            content_hash: 1,
        };
        let _ = cache.get_or_build_design_doc(doc, build);
        let _ = cache.get_or_build_design_doc(doc, build);
        let _ = cache.get_or_build_design_doc(
            DesignDocRenderKeyRef {
                content_hash: 2,
                ..doc
            },
            build,
        );
        assert_eq!(cache.design_doc_hits, 1);
        assert_eq!(cache.design_doc_misses, 2);
    }
}
