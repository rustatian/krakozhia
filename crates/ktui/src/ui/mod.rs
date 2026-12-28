mod findings;
mod header;
mod highlight;
mod inbox;
mod markdown;
mod modals;
mod overview;
mod phases;
mod theme;

pub use highlight::warm_engine;
pub use theme::sanitize_terminal_text;

use chrono::{DateTime, Utc};
use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Margin, Rect};
use ratatui::text::Line;
use ratatui::widgets::Paragraph;

use crate::state::{AppState, DetailTab, Route};

pub(super) const MIN_RENDER_WIDTH: u16 = 20;
pub(super) const MIN_RENDER_HEIGHT: u16 = 8;
pub(super) const COMPACT_MAX_WIDTH: u16 = 60;
pub(super) const COMPACT_MAX_HEIGHT: u16 = 18;
pub(super) const WIDE_MIN_WIDTH: u16 = 110;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LayoutTier {
    Compact,
    Medium,
    Wide,
}

impl LayoutTier {
    pub(super) const fn from_width(width: u16) -> Self {
        match width {
            ..COMPACT_MAX_WIDTH => Self::Compact,
            COMPACT_MAX_WIDTH..WIDE_MIN_WIDTH => Self::Medium,
            WIDE_MIN_WIDTH.. => Self::Wide,
        }
    }
}

/// Maximum scroll bounds and layout flags from `ui::render`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UiLayout {
    pub findings_detail_max_scroll: Option<usize>,
    pub overview_max_scroll: Option<usize>,
    pub help_max_scroll: Option<usize>,
    pub findings_single_pane: bool,
}

#[derive(Clone, Copy)]
struct RenderKeyRef<'a> {
    id: &'a str,
    rev_or_finding: i64,
    updated_at: Option<DateTime<Utc>>,
    width: u16,
    content_hash: u64,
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
    fn matches(&self, other: RenderKeyRef<'_>) -> bool {
        self.id == other.id
            && self.rev_or_finding == other.rev_or_finding
            && self.updated_at == other.updated_at
            && self.width == other.width
            && self.content_hash == other.content_hash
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
    fn get_or_build<F>(&mut self, key: RenderKeyRef<'_>, build: F) -> &[Line<'static>]
    where
        F: FnOnce() -> Vec<Line<'static>>,
    {
        if self.entry.as_ref().is_some_and(|e| e.key.matches(key)) {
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
                    id: key.id.to_string(),
                    rev_or_finding: key.rev_or_finding,
                    updated_at: key.updated_at,
                    width: key.width,
                    content_hash: key.content_hash,
                },
                value: build(),
            })
            .value
    }
}

/// Render cache that avoids re-highlighting on ticks and scrolls.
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
            RenderKeyRef {
                id: audit_id,
                rev_or_finding: finding_id,
                updated_at: Some(updated_at),
                width,
                content_hash,
            },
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
            RenderKeyRef {
                id: review_id,
                rev_or_finding: i64::from(revision),
                updated_at: None,
                width,
                content_hash,
            },
            build,
        )
    }
}

pub(super) fn inset_body(area: Rect) -> Rect {
    let horizontal = match area.width {
        100.. => 2,
        84..100 => 1,
        _ => 0,
    };
    let vertical = u16::from(area.height >= 26);
    area.inner(Margin {
        horizontal,
        vertical,
    })
}

pub fn render(frame: &mut Frame<'_>, state: &AppState) -> UiLayout {
    let mut cache = RenderCache::default();
    render_with_cache(frame, state, &mut cache)
}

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
    if area.width < MIN_RENDER_WIDTH || area.height < MIN_RENDER_HEIGHT {
        let lines = if area.height >= 2 {
            vec![
                Line::from(theme::truncate_display_width(
                    "Terminal too small",
                    usize::from(area.width),
                )),
                Line::from(theme::truncate_display_width(
                    "(min 20x8)",
                    usize::from(area.width),
                )),
            ]
        } else {
            vec![Line::from(theme::truncate_display_width(
                "Too small (20x8)",
                usize::from(area.width),
            ))]
        };
        let content_h = lines.len() as u16;
        let top_pad = area.height.saturating_sub(content_h) / 2;
        let notice_area = Rect::new(
            area.x,
            area.y.saturating_add(top_pad),
            area.width,
            content_h,
        );
        frame.render_widget(
            Paragraph::new(lines)
                .style(theme::muted_style())
                .alignment(Alignment::Center),
            notice_area,
        );
        return layout;
    }

    match &state.route {
        Route::Inbox => {
            let chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Min(1), Constraint::Length(1)])
                .split(area);
            inbox::render_inbox(frame, chunks[0], state);
            header::render_footer(frame, chunks[1], state, false);
        }
        Route::Detail { .. } => {
            struct DetailAreas {
                header: Rect,
                body: Rect,
                footer: Rect,
            }
            let warnings = state
                .detail
                .as_ref()
                .map_or(&[][..], |d| d.warnings.as_slice());
            let areas = if warnings.is_empty() {
                let chunks = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([
                        Constraint::Length(2),
                        Constraint::Min(1),
                        Constraint::Length(1),
                    ])
                    .split(area);
                DetailAreas {
                    header: chunks[0],
                    body: chunks[1],
                    footer: chunks[2],
                }
            } else {
                let chunks = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([
                        Constraint::Length(2),
                        Constraint::Length(1),
                        Constraint::Min(1),
                        Constraint::Length(1),
                    ])
                    .split(area);
                header::render_warning_banner(frame, chunks[1], warnings);
                DetailAreas {
                    header: chunks[0],
                    body: chunks[2],
                    footer: chunks[3],
                }
            };
            header::render_detail_header(frame, areas.header, state);
            let body = inset_body(areas.body);
            let active_tab = state
                .detail
                .as_ref()
                .map_or(DetailTab::Phases, |d| d.active_tab);
            match active_tab {
                DetailTab::Phases => phases::render_phases(frame, body, state),
                DetailTab::Findings => {
                    findings::render_findings(
                        frame,
                        body,
                        state,
                        &mut layout.findings_detail_max_scroll,
                        &mut layout.findings_single_pane,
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
            header::render_footer(frame, areas.footer, state, layout.findings_single_pane);
        }
    }

    modals::render_modal(frame, area, state, &mut layout.help_max_scroll);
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
