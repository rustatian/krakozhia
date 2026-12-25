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

#[derive(Debug, Clone, PartialEq, Eq)]
struct RenderKey {
    id: String,
    rev_or_finding: i64,
    updated_at: Option<DateTime<Utc>>,
    width: u16,
    content_hash: u64,
}

impl RenderKey {
    fn matches(
        &self,
        id: &str,
        rev_or_finding: i64,
        updated_at: Option<DateTime<Utc>>,
        width: u16,
        content_hash: u64,
    ) -> bool {
        self.id == id
            && self.rev_or_finding == rev_or_finding
            && self.updated_at == updated_at
            && self.width == width
            && self.content_hash == content_hash
    }
}

#[derive(Debug)]
struct CachedEntry {
    key: RenderKey,
    value: Vec<Line<'static>>,
}

#[derive(Debug, Default)]
struct CacheSlot {
    entry: Option<CachedEntry>,
    #[cfg(test)]
    hits: usize,
    #[cfg(test)]
    misses: usize,
}

impl CacheSlot {
    fn get_or_build<F>(
        &mut self,
        id: &str,
        rev_or_finding: i64,
        updated_at: Option<DateTime<Utc>>,
        width: u16,
        content_hash: u64,
        build: F,
    ) -> &[Line<'static>]
    where
        F: FnOnce() -> Vec<Line<'static>>,
    {
        let hit = self.entry.as_ref().is_some_and(|e| {
            e.key
                .matches(id, rev_or_finding, updated_at, width, content_hash)
        });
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
                key: RenderKey {
                    id: id.to_string(),
                    rev_or_finding,
                    updated_at,
                    width,
                    content_hash,
                },
                value: build(),
            })
            .value
    }
}

/// Reusable render cache owned by the runtime loop to avoid re-highlighting on ticks or scrolls.
#[derive(Debug, Default)]
pub struct RenderCache {
    finding_detail: CacheSlot,
    overview: CacheSlot,
    design_doc: CacheSlot,
}

impl RenderCache {
    pub(super) fn get_or_build_finding_detail<F>(
        &mut self,
        audit_id: &str,
        finding_id: i64,
        updated_at: DateTime<Utc>,
        width: u16,
        content_hash: u64,
        build: F,
    ) -> &[Line<'static>]
    where
        F: FnOnce() -> Vec<Line<'static>>,
    {
        self.finding_detail.get_or_build(
            audit_id,
            finding_id,
            Some(updated_at),
            width,
            content_hash,
            build,
        )
    }

    pub(super) fn get_or_build_overview<F>(
        &mut self,
        review_id: &str,
        revision: i32,
        width: u16,
        content_hash: u64,
        build: F,
    ) -> &[Line<'static>]
    where
        F: FnOnce() -> Vec<Line<'static>>,
    {
        self.overview.get_or_build(
            review_id,
            i64::from(revision),
            None,
            width,
            content_hash,
            build,
        )
    }

    pub(super) fn get_or_build_design_doc<F>(
        &mut self,
        review_id: &str,
        width: u16,
        content_hash: u64,
        build: F,
    ) -> &[Line<'static>]
    where
        F: FnOnce() -> Vec<Line<'static>>,
    {
        self.design_doc
            .get_or_build(review_id, 0, None, width, content_hash, build)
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
        let ts1 = DateTime::from_timestamp(100, 0).expect("ts1");
        let ts2 = DateTime::from_timestamp(200, 0).expect("ts2");
        let build = || vec![Line::from("cached")];

        let finding_variants = [
            ("aud_2", 1, ts1, 80, 11),
            ("aud_1", 2, ts1, 80, 11),
            ("aud_1", 1, ts2, 80, 11),
            ("aud_1", 1, ts1, 100, 11),
            ("aud_1", 1, ts1, 80, 22),
        ];
        for (idx, (aud, fid, ts, w, h)) in finding_variants.into_iter().enumerate() {
            let mut cache = RenderCache::default();
            let _ = cache.get_or_build_finding_detail("aud_1", 1, ts1, 80, 11, build);
            let _ = cache.get_or_build_finding_detail("aud_1", 1, ts1, 80, 11, build);
            let _ = cache.get_or_build_finding_detail(aud, fid, ts, w, h, build);
            assert_eq!(cache.finding_detail.hits, 1, "finding variant {idx} hits");
            assert_eq!(
                cache.finding_detail.misses, 2,
                "finding variant {idx} misses"
            );
        }

        let ov_variants = [
            ("rev_2", 1, 80, 1),
            ("rev_1", 2, 80, 1),
            ("rev_1", 1, 100, 1),
            ("rev_1", 1, 80, 2),
        ];
        for (idx, (rev_id, rev, w, h)) in ov_variants.into_iter().enumerate() {
            let mut cache = RenderCache::default();
            let _ = cache.get_or_build_overview("rev_1", 1, 80, 1, build);
            let _ = cache.get_or_build_overview("rev_1", 1, 80, 1, build);
            let _ = cache.get_or_build_overview(rev_id, rev, w, h, build);
            assert_eq!(cache.overview.hits, 1, "overview variant {idx} hits");
            assert_eq!(cache.overview.misses, 2, "overview variant {idx} misses");
        }

        let doc_variants = [("rev_2", 80, 1), ("rev_1", 100, 1), ("rev_1", 80, 2)];
        for (idx, (rev_id, w, h)) in doc_variants.into_iter().enumerate() {
            let mut cache = RenderCache::default();
            let _ = cache.get_or_build_design_doc("rev_1", 80, 1, build);
            let _ = cache.get_or_build_design_doc("rev_1", 80, 1, build);
            let _ = cache.get_or_build_design_doc(rev_id, w, h, build);
            assert_eq!(cache.design_doc.hits, 1, "design doc variant {idx} hits");
            assert_eq!(
                cache.design_doc.misses, 2,
                "design doc variant {idx} misses"
            );
        }
    }
}
