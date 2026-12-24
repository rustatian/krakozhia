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
pub(super) struct FindingRenderKey {
    pub(super) audit_id: String,
    pub(super) finding_id: i64,
    pub(super) updated_at: DateTime<Utc>,
    pub(super) width: u16,
}

#[derive(Debug)]
pub(super) struct CachedFindingDetail {
    pub(super) lines: Vec<Line<'static>>,
    pub(super) total_lines: usize,
}

#[derive(Debug)]
struct CachedFindingEntry {
    key: FindingRenderKey,
    value: CachedFindingDetail,
}

/// Reusable render cache owned by the runtime loop to avoid re-highlighting on ticks or scrolls.
#[derive(Debug, Default)]
pub struct RenderCache {
    finding_detail: Option<CachedFindingEntry>,
    #[cfg(test)]
    finding_hits: usize,
    #[cfg(test)]
    finding_misses: usize,
}

impl RenderCache {
    pub(super) fn get_or_build_finding_detail<F>(
        &mut self,
        key: FindingRenderKey,
        build: F,
    ) -> &CachedFindingDetail
    where
        F: FnOnce() -> CachedFindingDetail,
    {
        let hit = self
            .finding_detail
            .as_ref()
            .is_some_and(|entry| entry.key == key);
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
            self.finding_detail = Some(CachedFindingEntry {
                key,
                value: build(),
            });
        }
        // The slot was just verified present or populated above.
        match self.finding_detail.as_ref() {
            Some(entry) => &entry.value,
            None => unreachable!("finding_detail cache slot must be populated"),
        }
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
                    overview::render_overview(frame, body, state, &mut layout.overview);
                }
            }
            header::render_footer(frame, chunks[2], state);
        }
    }

    modals::render_modal(frame, area, state, &mut layout.modal);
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
        let base = FindingRenderKey {
            audit_id: "aud_1".to_string(),
            finding_id: 1,
            updated_at: ts1,
            width: 80,
        };
        let build = || CachedFindingDetail {
            lines: vec![Line::from("cached")],
            total_lines: 1,
        };

        let _ = cache.get_or_build_finding_detail(base.clone(), build);
        let _ = cache.get_or_build_finding_detail(base.clone(), build);
        assert_eq!(cache.finding_misses, 1);
        assert_eq!(cache.finding_hits, 1);

        let variants = [
            FindingRenderKey {
                audit_id: "aud_2".to_string(),
                ..base.clone()
            },
            FindingRenderKey {
                finding_id: 2,
                ..base.clone()
            },
            FindingRenderKey {
                updated_at: ts2,
                ..base.clone()
            },
            FindingRenderKey {
                width: 100,
                ..base
            },
        ];
        for (idx, variant) in variants.into_iter().enumerate() {
            let _ = cache.get_or_build_finding_detail(variant, build);
            assert_eq!(cache.finding_misses, idx + 2, "variant {idx} should miss");
        }
        assert_eq!(cache.finding_hits, 1);
    }
}
