use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Padding, Paragraph};

use crate::api::{ReviewAuditNodeKind, ReviewAuditRunStatus, ReviewAuditStatus};
use crate::state::{
    AppState, GraphEdgeView, GraphLayout, GraphNodeView, build_review_graph_layout,
};

use super::layout::{GraphLayoutHits, GraphNodeHit};
use super::theme::{
    FG_ACCENT, FG_BORDER, FG_ERROR, FG_MUTED, FG_SUCCESS, FG_TEXT, FG_WARNING, audit_status_badge,
    border_style, focused_border_style, muted_style, run_status_color, sanitize_terminal_text,
    single_line_excerpt, truncate_chars,
};

const NODE_HEIGHT: u16 = 4;

fn current_epoch_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

fn format_elapsed(
    started_at: Option<i64>,
    finished_at: Option<i64>,
    status: ReviewAuditRunStatus,
    now_secs: i64,
) -> Option<String> {
    let start = started_at?;
    let end = match (finished_at, status) {
        (Some(fin), _) => fin,
        (None, ReviewAuditRunStatus::Running) => now_secs,
        (None, _) => return None,
    };
    let secs = end.saturating_sub(start).max(0);
    if secs < 60 {
        Some(format!("{secs}s"))
    } else if secs < 3600 {
        Some(format!("{}m{:02}s", secs / 60, secs % 60))
    } else {
        Some(format!("{}h{:02}m", secs / 3600, (secs % 3600) / 60))
    }
}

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

/// Renders the `1:Graph` tab with animated active spinners and static directed edges.
pub fn render_graph(
    frame: &mut Frame<'_>,
    area: Rect,
    state: &AppState,
    hits: &mut GraphLayoutHits,
) {
    if area.width < 8 || area.height < 6 {
        return;
    }

    let selected_height = if area.height >= 18 {
        4
    } else if area.height >= 12 {
        3
    } else {
        2
    };
    let spacing = u16::from(area.height >= 16);
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .spacing(spacing)
        .constraints([
            Constraint::Length(1),
            Constraint::Min(4),
            Constraint::Length(selected_height),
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
    hits.canvas = Some(inner);
    frame.render_widget(canvas_block, chunks[1]);

    let now_secs = current_epoch_secs();
    let nodes = flattened_nodes(&layout);
    if nodes.is_empty() || inner.width < 4 || inner.height < 3 {
        render_selected_bar(frame, chunks[2], None, now_secs);
        return;
    }

    let selected_idx = detail_state.selected_graph_node_index.min(nodes.len() - 1);
    let selected_node = nodes[selected_idx];

    let geom = compute_geometry(inner.width, inner.height);
    let header_y = i32::from(inner.height >= 12);
    let scroll = compute_scroll(&layout, selected_node, geom, inner);
    let vp = ViewportTransform { inner, scroll };

    let status_map: HashMap<&str, ReviewAuditRunStatus> = nodes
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
            header_y,
            &label,
            Style::new().fg(FG_MUTED).add_modifier(Modifier::BOLD),
        );
    }

    for edge in &layout.edges {
        let from_status = status_map.get(edge.from_node.as_str()).copied();
        let to_status = status_map.get(edge.to_node.as_str()).copied();
        let active = from_status == Some(ReviewAuditRunStatus::Running)
            || to_status == Some(ReviewAuditRunStatus::Running);
        draw_edge(buf, vp, geom, edge, bottom_lane_y, active);
    }

    for (idx, node) in nodes.iter().enumerate() {
        draw_node_card(
            buf,
            vp,
            geom,
            node,
            idx == selected_idx,
            state.anim.spinner_char(),
            now_secs,
        );
        let top_left = node_top_left(geom, node.column, node.row);
        let sx0 = (top_left.x - vp.scroll.x).max(0);
        let sy0 = (top_left.y - vp.scroll.y).max(0);
        let sx1 =
            (top_left.x - vp.scroll.x + i32::from(geom.node_width)).min(i32::from(inner.width));
        let sy1 =
            (top_left.y - vp.scroll.y + i32::from(geom.node_height)).min(i32::from(inner.height));
        if sx1 > sx0 && sy1 > sy0 {
            hits.nodes.push(GraphNodeHit {
                area: Rect::new(
                    inner.x + sx0 as u16,
                    inner.y + sy0 as u16,
                    (sx1 - sx0) as u16,
                    (sy1 - sy0) as u16,
                ),
                node_index: idx,
            });
        }
    }

    render_selected_bar(frame, chunks[2], Some(selected_node), now_secs);
}

fn render_summary_line(
    frame: &mut Frame<'_>,
    area: Rect,
    status: ReviewAuditStatus,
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

fn compute_geometry(viewport_width: u16, viewport_height: u16) -> GraphGeometry {
    let (node_width, col_gap) = if viewport_width >= 140 {
        (30, 8)
    } else if viewport_width >= 110 {
        (26, 7)
    } else if viewport_width >= 88 {
        (24, 6)
    } else {
        (20, 4)
    };
    let row_gap = if viewport_height >= 14 { 2 } else { 1 };
    let origin_x = if viewport_width >= 90 { 3 } else { 2 };
    let origin_y = if viewport_height >= 12 { 3 } else { 2 };
    GraphGeometry {
        node_width,
        col_gap,
        node_height: NODE_HEIGHT,
        row_gap,
        origin_x,
        origin_y,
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
        vp.put_char(
            buf,
            top_left.x + i32::from(geom.node_width),
            top_left.y + 1,
            '↻',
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
}

fn node_status_glyph(status: ReviewAuditRunStatus, spinner: char) -> char {
    match status {
        ReviewAuditRunStatus::Running => spinner,
        ReviewAuditRunStatus::Completed => '✓',
        ReviewAuditRunStatus::Failed => '✗',
        ReviewAuditRunStatus::Skipped => '⊘',
        ReviewAuditRunStatus::Queued => '○',
        ReviewAuditRunStatus::Cancelled => '–',
    }
}

fn shows_finding_count(node: &GraphNodeView) -> bool {
    node.raw_finding_count > 0
        || (node.status == ReviewAuditRunStatus::Completed
            && matches!(
                node.node_kind,
                ReviewAuditNodeKind::Reviewer
                    | ReviewAuditNodeKind::Specialist
                    | ReviewAuditNodeKind::Synthesizer
            )
            && !matches!(node.node_key.as_str(), "gate" | "planner"))
}

const fn node_kind_label(kind: ReviewAuditNodeKind) -> &'static str {
    match kind {
        ReviewAuditNodeKind::Gate => "gate",
        ReviewAuditNodeKind::Planner => "planner",
        ReviewAuditNodeKind::Reviewer => "reviewer",
        ReviewAuditNodeKind::Specialist => "specialist",
        ReviewAuditNodeKind::Synthesizer => "synthesizer",
    }
}

fn format_finding_badge(count: i32, compact: bool) -> String {
    if compact {
        format!("{count}f")
    } else if count == 1 {
        "1 finding".to_string()
    } else {
        format!("{count} findings")
    }
}

fn draw_node_card(
    buf: &mut Buffer,
    vp: ViewportTransform,
    geom: GraphGeometry,
    node: &GraphNodeView,
    selected: bool,
    spinner: char,
    now_secs: i64,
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

    // Reserve 1 blank space column on both left and right inside every node card.
    let text_x = top_left.x + 2;
    let text_w = geom.node_width.saturating_sub(4) as usize;
    let glyph = node_status_glyph(node.status, spinner);
    let line1 = truncate_chars(
        &format!(
            "{glyph} {}",
            truncate_chars(&node.label, text_w.saturating_sub(2))
        ),
        text_w,
    );
    vp.put_str(
        buf,
        text_x,
        top_left.y + 1,
        &line1,
        Style::new().fg(color).add_modifier(Modifier::BOLD),
    );

    if h >= 4 {
        let elapsed = format_elapsed(node.started_at, node.finished_at, node.status, now_secs);
        if shows_finding_count(node) {
            let mut rest_parts = Vec::new();
            if let Some(note) = node.note.as_deref() {
                rest_parts.push(single_line_excerpt(note, text_w));
            } else {
                if !node.assigned_skills.is_empty() {
                    rest_parts.push(format!("sk:{}", node.assigned_skills.len()));
                }
                if !node.reasoning_effort.is_empty() {
                    rest_parts.push(sanitize_terminal_text(&node.reasoning_effort));
                } else if !node.model.is_empty() {
                    rest_parts.push(sanitize_terminal_text(&node.model));
                }
                if let Some(el) = elapsed {
                    rest_parts.push(el);
                }
            }
            let rest = rest_parts.join(" ");
            let full = format_finding_badge(node.raw_finding_count, false);
            let sep = if rest.is_empty() { 0 } else { 3 };
            let badge = if full.chars().count() + sep + rest.chars().count() <= text_w {
                full
            } else {
                format_finding_badge(node.raw_finding_count, true)
            };
            let badge_text = truncate_chars(&badge, text_w);
            let badge_style = if node.raw_finding_count > 0 {
                Style::new().fg(FG_WARNING).add_modifier(Modifier::BOLD)
            } else {
                Style::new().fg(FG_SUCCESS)
            };
            vp.put_str(buf, text_x, top_left.y + 2, &badge_text, badge_style);
            let used = badge_text.chars().count();
            if !rest.is_empty() && text_w.saturating_sub(used) > 3 {
                let tail = format!(" · {}", truncate_chars(&rest, text_w - used - 3));
                vp.put_str(
                    buf,
                    text_x + used as i32,
                    top_left.y + 2,
                    &tail,
                    Style::new().fg(FG_MUTED),
                );
            }
        } else {
            let mut meta_parts = Vec::new();
            if node.node_kind == ReviewAuditNodeKind::Gate {
                meta_parts.push("deterministic".to_string());
            } else if let Some(note) = node.note.as_deref() {
                meta_parts.push(single_line_excerpt(note, text_w));
            } else {
                if !node.assigned_skills.is_empty() {
                    meta_parts.push(format!("sk:{}", node.assigned_skills.len()));
                }
                if !node.reasoning_effort.is_empty() {
                    meta_parts.push(sanitize_terminal_text(&node.reasoning_effort));
                } else if !node.model.is_empty() {
                    meta_parts.push(sanitize_terminal_text(&node.model));
                } else if meta_parts.is_empty() {
                    meta_parts.push(node_kind_label(node.node_kind).to_string());
                }
            }
            if let Some(el) = elapsed {
                meta_parts.push(el);
            }
            let meta = truncate_chars(&meta_parts.join(" "), text_w);
            vp.put_str(
                buf,
                text_x,
                top_left.y + 2,
                &meta,
                Style::new().fg(FG_MUTED),
            );
        }
    }
}

fn render_selected_bar(
    frame: &mut Frame<'_>,
    area: Rect,
    selected: Option<&GraphNodeView>,
    now_secs: i64,
) {
    let padding = if area.height >= 4 {
        Padding::new(1, 1, 1, 0)
    } else {
        Padding::horizontal(1)
    };
    let block = Block::default()
        .borders(Borders::TOP)
        .border_style(border_style())
        .padding(padding);
    let inner = block.inner(area);
    let Some(node) = selected else {
        frame.render_widget(
            Paragraph::new("No audit runs to display.")
                .style(Style::new().fg(FG_TEXT))
                .block(block),
            area,
        );
        return;
    };

    let mut line1_parts = vec![if node.node_kind == ReviewAuditNodeKind::Gate {
        format!(
            "{} (gate, deterministic)",
            sanitize_terminal_text(&node.node_key)
        )
    } else {
        format!(
            "{} ({})",
            sanitize_terminal_text(&node.node_key),
            node_kind_label(node.node_kind)
        )
    }];
    if !node.model.is_empty() {
        line1_parts.push(format!("model:{}", sanitize_terminal_text(&node.model)));
    }
    if !node.reasoning_effort.is_empty() {
        line1_parts.push(format!(
            "effort:{}",
            sanitize_terminal_text(&node.reasoning_effort)
        ));
    }
    if let Some(elapsed) = format_elapsed(node.started_at, node.finished_at, node.status, now_secs)
    {
        line1_parts.push(format!("elapsed:{elapsed}"));
    }
    if shows_finding_count(node) {
        line1_parts.push(format!("findings:{}", node.raw_finding_count));
    }
    if let Some(note) = node.note.as_deref() {
        line1_parts.push(single_line_excerpt(note, 48));
    }

    let mut line2_parts = Vec::new();
    if !node.assigned_skills.is_empty() {
        let skills: Vec<String> = node
            .assigned_skills
            .iter()
            .map(|s| sanitize_terminal_text(s))
            .collect();
        line2_parts.push(format!("skills:{}", skills.join(",")));
    }
    if !node.target_bundles.is_empty() {
        let bundles: Vec<String> = node
            .target_bundles
            .iter()
            .map(|b| sanitize_terminal_text(b))
            .collect();
        line2_parts.push(format!("bundles:{}", bundles.join(",")));
    }
    if node.can_filter_findings {
        line2_parts.push("Enter:Filter".to_string());
    }
    if node.can_retry {
        line2_parts.push("r:Retry".to_string());
    }
    line2_parts.push("hjkl/arrows:Move  p:Prompts".to_string());

    let lines = if inner.height >= 2 {
        vec![
            Line::from(truncate_chars(
                &line1_parts.join(" | "),
                inner.width as usize,
            )),
            Line::from(Span::styled(
                truncate_chars(&line2_parts.join(" | "), inner.width as usize),
                muted_style(),
            )),
        ]
    } else {
        line1_parts.extend(line2_parts);
        vec![Line::from(truncate_chars(
            &line1_parts.join(" | "),
            inner.width as usize,
        ))]
    };
    frame.render_widget(
        Paragraph::new(lines)
            .style(Style::new().fg(FG_TEXT))
            .block(block),
        area,
    );
}
