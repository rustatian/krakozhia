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

use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Margin, Rect};

use crate::state::{AppState, DetailTab, Route};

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

/// Renders the active screen, footer, and any open modal overlay into `frame`.
pub fn render(frame: &mut Frame<'_>, state: &AppState) -> UiLayout {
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
                    findings::render_findings(frame, body, state, &mut layout.findings);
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
