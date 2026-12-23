use std::collections::HashMap;

use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};

use crate::pb;
use crate::state::{
    AppState, GraphEdgeView, GraphLayout, GraphNodeView, build_review_graph_layout,
};

use super::theme::{
    FG_ACCENT, FG_BORDER, FG_ERROR, FG_MUTED, FG_SUCCESS, FG_TEXT, FG_WARNING, audit_status_badge,
    border_style, focused_border_style, muted_style, run_status_color, single_line_excerpt,
    truncate_chars,
};

const NODE_HEIGHT: u16 = 4;
const ROW_GAP: u16 = 1;

#[derive(Clone, Copy)]
struct GraphGeometry {
    node_width: u16,
    col_gap: u16,
    node_height: u16,
    row_gap: u16,
    origin_x: i32,
    origin_y: i32,
}

#[derive(Clone, Copy)]
struct CanvasPoint {
    x: i32,
    y: i32,
}

#[derive(Clone, Copy)]
struct EdgeCell {
    x: i32,
    y: i32,
    ch: char,
}

#[derive(Clone, Copy)]
struct ScrollOffset {
    x: i32,
    y: i32,
}

#[derive(Clone, Copy)]
struct ViewportTransform {
    inner: Rect,
    scroll: ScrollOffset,
}

impl ViewportTransform {
    fn put_char(&self, buf: &mut Buffer, x: i32, y: i32, ch: char, style: Style) {
        let sx = x - self.scroll.x;
        let sy = y - self.scroll.y;
        if sx < 0 || sy < 0 {
            return;
        }
        let Ok(vx) = u16::try_from(sx) else {
            return;
        };
        let Ok(vy) = u16::try_from(sy) else {
            return;
        };
        if vx >= self.inner.width || vy >= self.inner.height {
            return;
        }
        if let Some(cell) = buf.cell_mut((self.inner.x + vx, self.inner.y + vy)) {
            cell.set_char(ch).set_style(style);
        }
    }

    fn put_str(&self, buf: &mut Buffer, x: i32, y: i32, text: &str, style: Style) {
        for (offset, ch) in text.chars().enumerate() {
            if let Ok(dx) = i32::try_from(offset) {
                self.put_char(buf, x + dx, y, ch, style);
            }
        }
    }
}

/// Returns the flattened list of nodes ordered column-by-column.
pub fn flattened_nodes(layout: &GraphLayout) -> Vec<&GraphNodeView> {
    let mut out = Vec::with_capacity(layout.total_runs);
    for col in &layout.columns {
        for node in &col.nodes {
            out.push(node);
        }
    }
    out
}

/// Renders the `1:Graph` tab with animated active spinners and edge pulse markers.
pub fn render_graph(frame: &mut Frame<'_>, area: Rect, state: &AppState) {
    if area.width < 8 || area.height < 6 {
        return;
    }

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Min(4),
            Constraint::Length(2),
        ])
        .split(area);

    let Some(detail_state) = state.detail.as_ref() else {
        frame.render_widget(
            Paragraph::new("No review loaded.").style(muted_style()),
            chunks[1],
        );
        return;
    };
    let Some(audit) = detail_state
        .detail
        .as_ref()
        .and_then(|d| d.latest_audit.as_ref())
    else {
        frame.render_widget(
            Paragraph::new("No audit yet. Press u to start an audit.")
                .style(muted_style())
                .block(
                    Block::default()
                        .borders(Borders::ALL)
                        .title(" Review Graph "),
                ),
            chunks[1],
        );
        return;
    };

    let layout = build_review_graph_layout(audit);
    render_summary_line(frame, chunks[0], audit.audit.status, &layout, state);

    let canvas_block = Block::default()
        .borders(Borders::ALL)
        .border_style(focused_border_style())
        .title(" Review Graph ");
    let inner = canvas_block.inner(chunks[1]);
    frame.render_widget(canvas_block, chunks[1]);

    let nodes = flattened_nodes(&layout);
    if nodes.is_empty() || inner.width < 4 || inner.height < 3 {
        render_selected_bar(frame, chunks[2], None);
        return;
    }

    let selected_idx = detail_state.selected_graph_node_index.min(nodes.len() - 1);
    let selected_node = nodes[selected_idx];

    let geom = compute_geometry(inner.width);
    let scroll = compute_scroll(&layout, selected_node, geom, inner);
    let vp = ViewportTransform { inner, scroll };

    let status_map: HashMap<&str, pb::AuditRunStatus> = nodes
        .iter()
        .map(|node| (node.node_key.as_str(), node.status))
        .collect();
    let max_rows = layout
        .columns
        .iter()
        .map(|col| col.nodes.len())
        .max()
        .unwrap_or(1) as i32;
    let bottom_lane_y = geom.origin_y + max_rows * i32::from(geom.node_height + geom.row_gap);

    let buf = frame.buffer_mut();
    for col in &layout.columns {
        let col_x = geom.origin_x + (col.index as i32) * i32::from(geom.node_width + geom.col_gap);
        let label = truncate_chars(&col.label, geom.node_width as usize);
        vp.put_str(
            buf,
            col_x,
            0,
            &label,
            Style::new().fg(FG_MUTED).add_modifier(Modifier::BOLD),
        );
    }

    for edge in &layout.edges {
        let from_status = status_map.get(edge.from_node.as_str()).copied();
        let to_status = status_map.get(edge.to_node.as_str()).copied();
        let active = from_status == Some(pb::AuditRunStatus::Running)
            || to_status == Some(pb::AuditRunStatus::Running);
        draw_edge(
            buf,
            vp,
            geom,
            edge,
            bottom_lane_y,
            active,
            state.anim.edge_pulse_phase(),
        );
    }

    for (idx, node) in nodes.iter().enumerate() {
        draw_node_card(
            buf,
            vp,
            geom,
            node,
            idx == selected_idx,
            state.anim.spinner_char(),
        );
    }

    render_selected_bar(frame, chunks[2], Some(selected_node));
}

fn render_summary_line(
    frame: &mut Frame<'_>,
    area: Rect,
    status: pb::AuditStatus,
    layout: &GraphLayout,
    state: &AppState,
) {
    let (st_label, st_color) = audit_status_badge(status);
    let mut spans = vec![
        Span::styled(
            format!(" Audit: {st_label} "),
            Style::new().fg(st_color).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("done:{} ", layout.completed_runs),
            Style::new().fg(FG_SUCCESS),
        ),
        Span::styled(
            format!(
                "run:{}{} ",
                layout.running_runs,
                if layout.running_runs > 0 {
                    format!(" {}", state.anim.spinner_char())
                } else {
                    String::new()
                }
            ),
            Style::new().fg(FG_ACCENT),
        ),
        Span::styled(
            format!("fail:{} ", layout.failed_runs),
            Style::new().fg(FG_ERROR),
        ),
        Span::styled(format!("skip:{} ", layout.skipped_runs), muted_style()),
        Span::styled(
            format!("queue:{} ", layout.queued_runs),
            Style::new().fg(FG_WARNING),
        ),
        Span::styled(
            format!("findings:{} ", layout.raw_findings),
            Style::new().fg(FG_TEXT),
        ),
    ];
    if layout.is_legacy {
        spans.push(Span::styled("[legacy]", muted_style()));
    }
    if layout.has_cycles {
        spans.push(Span::styled(" [cycle]", Style::new().fg(FG_WARNING)));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn compute_geometry(viewport_width: u16) -> GraphGeometry {
    let (node_width, col_gap) = if viewport_width >= 120 {
        (24, 8)
    } else if viewport_width >= 88 {
        (20, 6)
    } else {
        (16, 4)
    };
    GraphGeometry {
        node_width,
        col_gap,
        node_height: NODE_HEIGHT,
        row_gap: ROW_GAP,
        origin_x: 1,
        origin_y: 2,
    }
}

fn node_top_left(geom: GraphGeometry, col: usize, row: usize) -> CanvasPoint {
    CanvasPoint {
        x: geom.origin_x + (col as i32) * i32::from(geom.node_width + geom.col_gap),
        y: geom.origin_y + (row as i32) * i32::from(geom.node_height + geom.row_gap),
    }
}

fn compute_scroll(
    layout: &GraphLayout,
    selected: &GraphNodeView,
    geom: GraphGeometry,
    inner: Rect,
) -> ScrollOffset {
    let pos = node_top_left(geom, selected.column, selected.row);
    let node_right = pos.x + i32::from(geom.node_width);
    let node_bottom = pos.y + i32::from(geom.node_height);

    let max_col = layout.columns.len().saturating_sub(1);
    let content_w =
        geom.origin_x + ((max_col + 1) as i32) * i32::from(geom.node_width + geom.col_gap) + 1;
    let max_scroll_x = (content_w - i32::from(inner.width)).max(0);
    let mut scroll_x = 0;
    if node_right >= i32::from(inner.width) {
        scroll_x = (node_right - i32::from(inner.width) + 2).clamp(0, max_scroll_x);
    }

    let max_rows = layout
        .columns
        .iter()
        .map(|col| col.nodes.len())
        .max()
        .unwrap_or(1) as i32;
    let content_h = geom.origin_y + max_rows * i32::from(geom.node_height + geom.row_gap) + 2;
    let max_scroll_y = (content_h - i32::from(inner.height)).max(0);
    let mut scroll_y = 0;
    if node_bottom >= i32::from(inner.height) {
        scroll_y = (node_bottom - i32::from(inner.height) + 2).clamp(0, max_scroll_y);
    }
    ScrollOffset {
        x: scroll_x,
        y: scroll_y,
    }
}

fn draw_edge(
    buf: &mut Buffer,
    vp: ViewportTransform,
    geom: GraphGeometry,
    edge: &GraphEdgeView,
    bottom_lane_y: i32,
    active: bool,
    pulse_phase: usize,
) {
    let line_color: Color = if active {
        FG_ACCENT
    } else if edge.is_back_edge {
        FG_WARNING
    } else {
        FG_BORDER
    };
    let line_style = Style::new().fg(line_color);
    let horiz = if edge.dashed { '╌' } else { '─' };

    // Self-loops render safely on the node's right edge without routing off-grid.
    if edge.from_col == edge.to_col && edge.from_row == edge.to_row {
        let top_left = node_top_left(geom, edge.from_col, edge.from_row);
        let marker = if active { '▸' } else { '↻' };
        vp.put_char(
            buf,
            top_left.x + i32::from(geom.node_width),
            top_left.y + 1,
            marker,
            Style::new().fg(FG_WARNING).add_modifier(Modifier::BOLD),
        );
        return;
    }

    let from = node_top_left(geom, edge.from_col, edge.from_row);
    let to = node_top_left(geom, edge.to_col, edge.to_row);
    let start = CanvasPoint {
        x: from.x + i32::from(geom.node_width),
        y: from.y + i32::from(geom.node_height / 2),
    };
    let end = CanvasPoint {
        x: to.x - 1,
        y: to.y + i32::from(geom.node_height / 2),
    };

    let mut path = Vec::new();
    if edge.is_back_edge || edge.to_col <= edge.from_col {
        let start_x = from.x + i32::from(geom.node_width / 2);
        let start_y = from.y + i32::from(geom.node_height);
        let end_x = to.x + i32::from(geom.node_width / 2);
        let end_y = to.y + i32::from(geom.node_height);
        for y in start_y..=bottom_lane_y {
            path.push(EdgeCell {
                x: start_x,
                y,
                ch: '│',
            });
        }
        if end_x <= start_x {
            for x in (end_x..start_x).rev() {
                path.push(EdgeCell {
                    x,
                    y: bottom_lane_y,
                    ch: horiz,
                });
            }
        } else {
            for x in (start_x + 1)..=end_x {
                path.push(EdgeCell {
                    x,
                    y: bottom_lane_y,
                    ch: horiz,
                });
            }
        }
        for y in (end_y..bottom_lane_y).rev() {
            path.push(EdgeCell {
                x: end_x,
                y,
                ch: '│',
            });
        }
        vp.put_char(buf, end_x, end_y, '↩', line_style);
    } else {
        let mid_x = start.x + (end.x - start.x) / 2;
        for x in start.x..mid_x {
            path.push(EdgeCell {
                x,
                y: start.y,
                ch: horiz,
            });
        }
        if start.y == end.y {
            for x in mid_x..=end.x {
                let ch = if x == end.x { '→' } else { horiz };
                path.push(EdgeCell { x, y: start.y, ch });
            }
        } else {
            let step: i32 = if end.y > start.y { 1 } else { -1 };
            let turn_start = if end.y > start.y { '┐' } else { '┘' };
            let turn_end = if end.y > start.y { '└' } else { '┌' };
            path.push(EdgeCell {
                x: mid_x,
                y: start.y,
                ch: turn_start,
            });
            let mut y = start.y + step;
            while y != end.y {
                path.push(EdgeCell {
                    x: mid_x,
                    y,
                    ch: '│',
                });
                y += step;
            }
            path.push(EdgeCell {
                x: mid_x,
                y: end.y,
                ch: turn_end,
            });
            for x in (mid_x + 1)..=end.x {
                let ch = if x == end.x { '→' } else { horiz };
                path.push(EdgeCell { x, y: end.y, ch });
            }
        }
    }

    for cell in &path {
        vp.put_char(buf, cell.x, cell.y, cell.ch, line_style);
    }

    if active && !path.is_empty() {
        let pulse_idx = pulse_phase % path.len();
        let pulse = path[pulse_idx];
        vp.put_char(
            buf,
            pulse.x,
            pulse.y,
            '▸',
            Style::new().fg(FG_WARNING).add_modifier(Modifier::BOLD),
        );
    }
}

fn node_status_glyph(status: pb::AuditRunStatus, spinner: char) -> char {
    match status {
        pb::AuditRunStatus::Running => spinner,
        pb::AuditRunStatus::Completed => '✓',
        pb::AuditRunStatus::Failed => '✗',
        pb::AuditRunStatus::Skipped => '⊘',
        pb::AuditRunStatus::Queued => '○',
        pb::AuditRunStatus::Cancelled | pb::AuditRunStatus::Unspecified => '–',
    }
}

fn draw_node_card(
    buf: &mut Buffer,
    vp: ViewportTransform,
    geom: GraphGeometry,
    node: &GraphNodeView,
    selected: bool,
    spinner: char,
) {
    let top_left = node_top_left(geom, node.column, node.row);
    let w = i32::from(geom.node_width);
    let h = i32::from(geom.node_height);
    let color = run_status_color(node.status);
    let border_st = if selected {
        Style::new().fg(FG_ACCENT).add_modifier(Modifier::BOLD)
    } else {
        Style::new().fg(color)
    };
    let (tl, tr, bl, br, hz, vt) = if selected {
        ('┏', '┓', '┗', '┛', '━', '┃')
    } else {
        ('┌', '┐', '└', '┘', '─', '│')
    };

    vp.put_char(buf, top_left.x, top_left.y, tl, border_st);
    vp.put_char(buf, top_left.x + w - 1, top_left.y, tr, border_st);
    vp.put_char(buf, top_left.x, top_left.y + h - 1, bl, border_st);
    vp.put_char(buf, top_left.x + w - 1, top_left.y + h - 1, br, border_st);
    for dx in 1..(w - 1) {
        vp.put_char(buf, top_left.x + dx, top_left.y, hz, border_st);
        vp.put_char(buf, top_left.x + dx, top_left.y + h - 1, hz, border_st);
    }
    for dy in 1..(h - 1) {
        vp.put_char(buf, top_left.x, top_left.y + dy, vt, border_st);
        vp.put_char(buf, top_left.x + w - 1, top_left.y + dy, vt, border_st);
        for dx in 1..(w - 1) {
            vp.put_char(buf, top_left.x + dx, top_left.y + dy, ' ', Style::default());
        }
    }

    let inner_w = geom.node_width.saturating_sub(2) as usize;
    let glyph = node_status_glyph(node.status, spinner);
    let line1 = format!(
        "{glyph} {}",
        truncate_chars(&node.label, inner_w.saturating_sub(2))
    );
    vp.put_str(
        buf,
        top_left.x + 1,
        top_left.y + 1,
        &line1,
        Style::new().fg(color).add_modifier(Modifier::BOLD),
    );

    if h >= 4 {
        let meta = if let Some(note) = node.note.as_deref() {
            single_line_excerpt(note, inner_w)
        } else if node.raw_finding_count > 0 {
            format!("{} · {}f", node.node_kind, node.raw_finding_count)
        } else if !node.model.is_empty() {
            truncate_chars(&node.model, inner_w)
        } else {
            truncate_chars(&node.node_kind, inner_w)
        };
        vp.put_str(
            buf,
            top_left.x + 1,
            top_left.y + 2,
            &meta,
            Style::new().fg(FG_MUTED),
        );
    }
}

fn render_selected_bar(frame: &mut Frame<'_>, area: Rect, selected: Option<&GraphNodeView>) {
    let text = match selected {
        Some(node) => {
            let mut parts = vec![format!("{} ({})", node.node_key, node.node_kind)];
            if !node.model.is_empty() {
                parts.push(format!("model:{}", node.model));
            }
            if let Some(note) = node.note.as_deref() {
                parts.push(single_line_excerpt(note, 48));
            }
            if node.can_filter_findings {
                parts.push("Enter:Filter Findings".to_string());
            }
            if node.can_retry {
                parts.push("r:Retry".to_string());
            }
            parts.push("hjkl/arrows:Move  p:Prompts".to_string());
            parts.join("  |  ")
        }
        None => "No audit runs to display.".to_string(),
    };
    let block = Block::default()
        .borders(Borders::TOP)
        .border_style(border_style());
    frame.render_widget(
        Paragraph::new(truncate_chars(&text, area.width as usize))
            .style(Style::new().fg(FG_TEXT))
            .block(block),
        area,
    );
}
