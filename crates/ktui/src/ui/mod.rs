pub mod findings;
pub mod graph;
pub mod header;
pub mod highlight;
pub mod inbox;
pub mod markdown;
pub mod modals;
pub mod overview;
pub mod theme;

use chrono::{DateTime, Utc};
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Margin, Rect};
use ratatui::text::Line;

use crate::state::{AppState, DetailTab, Route};

/// Maximum scroll bounds returned by `ui::render` for clamping keyboard scroll offsets.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UiLayout {
    pub findings_detail_max_scroll: Option<usize>,
    pub overview_max_scroll: Option<usize>,
}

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
            inbox::render_inbox(frame, chunks[0], state);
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
            header::render_detail_header(frame, chunks[0], state);
            let body = inset_body(chunks[1]);
            let active_tab = state
                .detail
                .as_ref()
                .map_or(DetailTab::Graph, |d| d.active_tab);
            match active_tab {
                DetailTab::Graph => graph::render_graph(frame, body, state),
                DetailTab::Findings => {
                    findings::render_findings(
                        frame,
                        body,
                        state,
                        &mut layout.findings_detail_max_scroll,
                        cache,
                    );
                }
                DetailTab::Overview => {
                    overview::render_overview(
                        frame,
                        body,
                        state,
                        &mut layout.overview_max_scroll,
                        cache,
                    );
                }
            }
            header::render_footer(frame, chunks[2], state);
        }
    }

    modals::render_modal(frame, area, state);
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

        let mut cache = RenderCache::default();
        let _ = cache.get_or_build_finding_detail("aud_1", 1, ts1, 80, 11, build);
        let _ = cache.get_or_build_finding_detail("aud_1", 1, ts1, 80, 11, build);
        let _ = cache.get_or_build_finding_detail("aud_1", 1, ts2, 80, 11, build);
        assert_eq!(cache.finding_detail.hits, 1);
        assert_eq!(cache.finding_detail.misses, 2);

        let _ = cache.get_or_build_overview("rev_1", 1, 80, 1, build);
        let _ = cache.get_or_build_overview("rev_1", 1, 80, 1, build);
        let _ = cache.get_or_build_overview("rev_1", 2, 80, 1, build);
        assert_eq!(cache.overview.hits, 1);
        assert_eq!(cache.overview.misses, 2);
    }
}
