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
use ratatui::text::Line;

use crate::state::{AppState, DetailTab, Route};

trait CacheKey: Sized {
    type Borrowed<'a>: Copy;

    fn matches(&self, key: Self::Borrowed<'_>) -> bool;
    fn from_ref(key: Self::Borrowed<'_>) -> Self;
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

impl CacheKey for FindingRenderKey {
    type Borrowed<'a> = FindingRenderKeyRef<'a>;

    fn matches(&self, key: Self::Borrowed<'_>) -> bool {
        self.audit_id == key.audit_id
            && self.finding_id == key.finding_id
            && self.updated_at == key.updated_at
            && self.width == key.width
            && self.content_hash == key.content_hash
    }

    fn from_ref(key: Self::Borrowed<'_>) -> Self {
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
    pub(super) content_hash: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct OverviewRenderKey {
    review_id: String,
    revision: i32,
    width: u16,
    content_hash: u64,
}

impl CacheKey for OverviewRenderKey {
    type Borrowed<'a> = OverviewRenderKeyRef<'a>;

    fn matches(&self, key: Self::Borrowed<'_>) -> bool {
        self.review_id == key.review_id
            && self.revision == key.revision
            && self.width == key.width
            && self.content_hash == key.content_hash
    }

    fn from_ref(key: Self::Borrowed<'_>) -> Self {
        Self {
            review_id: key.review_id.to_string(),
            revision: key.revision,
            width: key.width,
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

impl CacheKey for DesignDocRenderKey {
    type Borrowed<'a> = DesignDocRenderKeyRef<'a>;

    fn matches(&self, key: Self::Borrowed<'_>) -> bool {
        self.review_id == key.review_id
            && self.width == key.width
            && self.content_hash == key.content_hash
    }

    fn from_ref(key: Self::Borrowed<'_>) -> Self {
        Self {
            review_id: key.review_id.to_string(),
            width: key.width,
            content_hash: key.content_hash,
        }
    }
}

/// Pre-wrapped lines cached for exact row-count scrolling without per-frame re-wrapping.
#[derive(Debug)]
pub(super) struct CachedLines {
    pub(super) lines: Vec<Line<'static>>,
}

#[derive(Debug)]
struct CachedEntry<K> {
    key: K,
    value: CachedLines,
}

#[derive(Debug)]
struct CacheSlot<K> {
    entry: Option<CachedEntry<K>>,
    #[cfg(test)]
    hits: usize,
    #[cfg(test)]
    misses: usize,
}

impl<K> Default for CacheSlot<K> {
    fn default() -> Self {
        Self {
            entry: None,
            #[cfg(test)]
            hits: 0,
            #[cfg(test)]
            misses: 0,
        }
    }
}

impl<K: CacheKey> CacheSlot<K> {
    fn get_or_build<F>(&mut self, key: K::Borrowed<'_>, build: F) -> &CachedLines
    where
        F: FnOnce() -> CachedLines,
    {
        let hit = self.entry.as_ref().is_some_and(|e| e.key.matches(key));
        if hit {
            #[cfg(test)]
            {
                self.hits += 1;
            }
        } else {
            #[cfg(test)]
            {
                self.misses += 1;
            }
            self.entry = None;
        }
        &self
            .entry
            .get_or_insert_with(|| CachedEntry {
                key: K::from_ref(key),
                value: build(),
            })
            .value
    }
}

/// Reusable render cache owned by the runtime loop to avoid re-highlighting on ticks or scrolls.
#[derive(Debug, Default)]
pub struct RenderCache {
    finding_detail: CacheSlot<FindingRenderKey>,
    overview: CacheSlot<OverviewRenderKey>,
    design_doc: CacheSlot<DesignDocRenderKey>,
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
        self.finding_detail.get_or_build(key, build)
    }

    pub(super) fn get_or_build_overview<F>(
        &mut self,
        key: OverviewRenderKeyRef<'_>,
        build: F,
    ) -> &CachedLines
    where
        F: FnOnce() -> CachedLines,
    {
        self.overview.get_or_build(key, build)
    }

    pub(super) fn get_or_build_design_doc<F>(
        &mut self,
        key: DesignDocRenderKeyRef<'_>,
        build: F,
    ) -> &CachedLines
    where
        F: FnOnce() -> CachedLines,
    {
        self.design_doc.get_or_build(key, build)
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
        };

        let _ = cache.get_or_build_finding_detail(base, build);
        let _ = cache.get_or_build_finding_detail(base, build);
        assert_eq!(cache.finding_detail.misses, 1);
        assert_eq!(cache.finding_detail.hits, 1);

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
            assert_eq!(
                cache.finding_detail.misses,
                idx + 2,
                "variant {idx} should miss"
            );
        }
        assert_eq!(cache.finding_detail.hits, 1);

        let ov = OverviewRenderKeyRef {
            review_id: "rev_1",
            revision: 1,
            width: 80,
            content_hash: 1,
        };
        let _ = cache.get_or_build_overview(ov, build);
        let _ = cache.get_or_build_overview(ov, build);
        let ov_variants = [
            OverviewRenderKeyRef {
                review_id: "rev_2",
                ..ov
            },
            OverviewRenderKeyRef { revision: 2, ..ov },
            OverviewRenderKeyRef { width: 100, ..ov },
            OverviewRenderKeyRef {
                content_hash: 2,
                ..ov
            },
        ];
        for (idx, variant) in ov_variants.into_iter().enumerate() {
            let _ = cache.get_or_build_overview(variant, build);
            assert_eq!(
                cache.overview.misses,
                idx + 2,
                "overview variant {idx} should miss"
            );
        }
        assert_eq!(cache.overview.hits, 1);

        let doc = DesignDocRenderKeyRef {
            review_id: "rev_1",
            width: 80,
            content_hash: 1,
        };
        let _ = cache.get_or_build_design_doc(doc, build);
        let _ = cache.get_or_build_design_doc(doc, build);
        let doc_variants = [
            DesignDocRenderKeyRef {
                review_id: "rev_2",
                ..doc
            },
            DesignDocRenderKeyRef { width: 100, ..doc },
            DesignDocRenderKeyRef {
                content_hash: 2,
                ..doc
            },
        ];
        for (idx, variant) in doc_variants.into_iter().enumerate() {
            let _ = cache.get_or_build_design_doc(variant, build);
            assert_eq!(
                cache.design_doc.misses,
                idx + 2,
                "design doc variant {idx} should miss"
            );
        }
        assert_eq!(cache.design_doc.hits, 1);
    }
}
