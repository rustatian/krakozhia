pub mod changes;
pub mod findings;
pub mod graph;
pub mod header;
pub mod inbox;
pub mod modals;
pub mod overview;
pub mod theme;

use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout};

use crate::diff::SyntaxHighlighter;
use crate::state::{AppState, DetailTab, Route};

/// Renders the active screen, footer, and any open modal overlay into `frame`.
pub fn render(frame: &mut Frame<'_>, state: &AppState, highlighter: &SyntaxHighlighter) {
    let area = frame.area();
    if area.width == 0 || area.height == 0 {
        return;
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
            let active_tab = state
                .detail
                .as_ref()
                .map_or(DetailTab::Changes, |d| d.active_tab);
            match active_tab {
                DetailTab::Graph => graph::render_graph(frame, chunks[1], state),
                DetailTab::Findings => findings::render_findings(frame, chunks[1], state),
                DetailTab::Changes => changes::render_changes(frame, chunks[1], state, highlighter),
                DetailTab::OverviewDiscussion => overview::render_overview(frame, chunks[1], state),
            }
            header::render_footer(frame, chunks[2], state);
        }
    }

    modals::render_modal(frame, area, state);
}
