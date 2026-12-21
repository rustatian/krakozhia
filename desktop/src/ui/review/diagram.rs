use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, Bounds, InteractiveElement as _, IntoElement, ParentElement as _, PathBuilder,
    Point, RenderOnce, ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled as _,
    Window, canvas, div, px,
};
use gpui_component::{h_flex, v_flex};

use crate::api::{ReviewDiagram, ReviewDiagramEdge, ReviewDiagramNode};
use crate::theme::{MONO_FONT, ThemePalette, ToneStyle};
use crate::ui::kit::{
    Metrics, SegmentOption, neutral_badge, segmented_control, surface_card, tone_badge,
};

const PAD_X: f32 = 28.0;
const PAD_Y: f32 = 24.0;
const BOX_W: f32 = 232.0;
const COL_GAP_LR: f32 = 120.0;
const ROW_GAP_LR: f32 = 24.0;
const COL_GAP_TB: f32 = 32.0;
const ROW_GAP_TB: f32 = 64.0;

/// Callback invoked when the user clicks a diagram node linked to a file and line.
pub type DiagramJumpHandler = Rc<dyn Fn(String, i32, &mut Window, &mut App)>;

/// Callback invoked when the user switches a structured diagram between Preview and Code.
pub type DiagramToggleCodeHandler = Rc<dyn Fn(bool, &mut Window, &mut App)>;

/// OpenCode semantic diagram node tone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiagramTone {
    Cream,
    Yellow,
    Green,
    Aqua,
    Orange,
    Purple,
    Neutral,
}

impl DiagramTone {
    fn style(self, palette: ThemePalette) -> ToneStyle {
        match self {
            Self::Cream => palette.diagram_cream,
            Self::Yellow => palette.diagram_yellow,
            Self::Green => palette.diagram_green,
            Self::Aqua => palette.diagram_aqua,
            Self::Orange => palette.diagram_orange,
            Self::Purple => palette.diagram_purple,
            Self::Neutral => palette.diagram_neutral,
        }
    }
}

/// Positioned node box inside a computed `DiagramLayout`.
#[derive(Debug, Clone, PartialEq)]
pub struct DiagramNodeBox {
    pub id: String,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub title_rows: Vec<String>,
    pub sub_rows: Vec<String>,
    pub tone: DiagramTone,
    pub ref_path: String,
    pub ref_line: i32,
}

/// Routed cubic Bezier edge inside a computed `DiagramLayout`.
#[derive(Debug, Clone, PartialEq)]
pub struct DiagramEdgeRoute {
    pub x1: f32,
    pub y1: f32,
    pub c1x: f32,
    pub c1y: f32,
    pub c2x: f32,
    pub c2y: f32,
    pub x2: f32,
    pub y2: f32,
    pub label_rows: Vec<String>,
    pub label_x: f32,
    pub label_y: f32,
    pub dashed: bool,
}

/// Complete geometry computed for a `ReviewDiagram`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DiagramLayout {
    pub width: f32,
    pub height: f32,
    pub top_to_bottom: bool,
    pub nodes: Vec<DiagramNodeBox>,
    pub edges: Vec<DiagramEdgeRoute>,
}

/// Resolves semantic node color tone from node `role` first, then enclosing `group.tone`.
pub fn resolve_node_tone(role: &str, group_tone: Option<&str>) -> DiagramTone {
    match role.trim().to_ascii_lowercase().as_str() {
        "entry" => DiagramTone::Cream,
        "guard" | "warn" => DiagramTone::Yellow,
        "io" => DiagramTone::Green,
        "error" => DiagramTone::Orange,
        "shutdown" => DiagramTone::Purple,
        _ => match group_tone
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "blue" => DiagramTone::Aqua,
            "green" => DiagramTone::Green,
            "amber" => DiagramTone::Yellow,
            "red" => DiagramTone::Orange,
            "purple" => DiagramTone::Purple,
            _ => DiagramTone::Neutral,
        },
    }
}

/// Wraps text to at most `max_lines` lines of `max_chars` Unicode scalar values.
pub fn wrap_diagram_text(raw: &str, max_chars: usize, max_lines: usize) -> Vec<String> {
    let words: Vec<&str> = raw.split_whitespace().collect();
    if words.is_empty() || max_chars == 0 || max_lines == 0 {
        return Vec::new();
    }
    let mut lines: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut truncated = false;

    for word in words {
        let word_len = word.chars().count();
        if word_len > max_chars {
            if !current.is_empty() {
                lines.push(std::mem::take(&mut current));
                if lines.len() >= max_lines {
                    truncated = true;
                    break;
                }
            }
            let mut rem: Vec<char> = word.chars().collect();
            while rem.len() > max_chars && lines.len() < max_lines {
                if max_chars <= 2 {
                    let take: String = rem.drain(..max_chars).collect();
                    lines.push(take);
                } else {
                    let mut chunk: String = rem.drain(..(max_chars - 1)).collect();
                    chunk.push('-');
                    lines.push(chunk);
                }
            }
            if lines.len() < max_lines && !rem.is_empty() {
                current = rem.into_iter().collect();
            } else if !rem.is_empty() {
                truncated = true;
                break;
            }
            continue;
        }

        if current.is_empty() {
            current.push_str(word);
        } else if current.chars().count() + 1 + word_len <= max_chars {
            current.push(' ');
            current.push_str(word);
        } else {
            lines.push(std::mem::take(&mut current));
            if lines.len() >= max_lines {
                truncated = true;
                break;
            }
            current.push_str(word);
        }
    }

    if !current.is_empty() && lines.len() < max_lines {
        lines.push(current);
    }

    if truncated && lines.len() == max_lines {
        let last = lines.last_mut().expect("max_lines > 0");
        let keep = max_chars.saturating_sub(3);
        let mut trimmed: String = last.chars().take(keep).collect();
        while trimmed.ends_with([' ', '-']) {
            trimmed.pop();
        }
        if max_chars <= 3 {
            *last = ".".repeat(max_chars);
        } else {
            trimmed.push_str("...");
            *last = trimmed;
        }
    }
    lines
}

#[derive(Clone, Copy)]
enum VisitState {
    Unseen,
    InStack,
    Done,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct EdgePair {
    from: usize,
    to: usize,
}

struct DfsBackEdges<'a> {
    adj: &'a [Vec<usize>],
    visit: Vec<VisitState>,
    back_edges: HashSet<EdgePair>,
}

impl<'a> DfsBackEdges<'a> {
    fn visit_node(&mut self, u: usize) {
        self.visit[u] = VisitState::InStack;
        for &v in &self.adj[u] {
            match self.visit[v] {
                VisitState::Unseen => self.visit_node(v),
                VisitState::InStack => {
                    self.back_edges.insert(EdgePair { from: u, to: v });
                }
                VisitState::Done => {}
            }
        }
        self.visit[u] = VisitState::Done;
    }
}

fn assign_layers(diagram: &ReviewDiagram, node_index: &HashMap<&str, usize>) -> Vec<usize> {
    let n = diagram.nodes.len();
    let mut layer = vec![0usize; n];
    if !diagram.edges.is_empty() {
        let mut adj = vec![Vec::new(); n];
        for e in &diagram.edges {
            let (Some(&fi), Some(&ti)) = (
                node_index.get(e.from.as_str()),
                node_index.get(e.to.as_str()),
            ) else {
                continue;
            };
            if fi != ti {
                adj[fi].push(ti);
            }
        }
        let mut dfs = DfsBackEdges {
            adj: &adj,
            visit: vec![VisitState::Unseen; n],
            back_edges: HashSet::new(),
        };
        for i in 0..n {
            if matches!(dfs.visit[i], VisitState::Unseen) {
                dfs.visit_node(i);
            }
        }
        let mut forward_edges = Vec::new();
        for e in &diagram.edges {
            let (Some(&fi), Some(&ti)) = (
                node_index.get(e.from.as_str()),
                node_index.get(e.to.as_str()),
            ) else {
                continue;
            };
            if fi == ti {
                continue;
            }
            let pair = EdgePair { from: fi, to: ti };
            if !dfs.back_edges.contains(&pair) {
                forward_edges.push(pair);
            }
        }
        for _ in 0..n {
            let mut changed = false;
            for &ep in &forward_edges {
                if layer[ep.to] < layer[ep.from] + 1 {
                    layer[ep.to] = layer[ep.from] + 1;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
    } else if diagram.groups.len() > 1 {
        let mut group_order = HashMap::new();
        for (idx, g) in diagram.groups.iter().enumerate() {
            group_order.insert(g.id.as_str(), idx);
        }
        for (idx, node) in diagram.nodes.iter().enumerate() {
            if let Some(&ord) = group_order.get(node.group.as_str()) {
                layer[idx] = ord;
            }
        }
    }
    layer
}

fn measure_node_box(node: &ReviewDiagramNode, group_tone: Option<&str>) -> DiagramNodeBox {
    let title_rows = wrap_diagram_text(&node.label, 25, 2);
    let mut sub_text = node.detail.trim().to_string();
    let mut ref_path = String::new();
    let mut ref_line = 0;
    if let Some(first_ref) = node.references.first() {
        ref_path = first_ref.file_path.clone();
        ref_line = first_ref.start_line;
        if sub_text.is_empty() && !first_ref.file_path.is_empty() {
            sub_text = if first_ref.start_line > 0 {
                format!("{}:{}", first_ref.file_path, first_ref.start_line)
            } else {
                first_ref.file_path.clone()
            };
        }
    }
    let sub_rows = wrap_diagram_text(&sub_text, 29, 2);
    let extra = if sub_rows.is_empty() { 0.0 } else { 6.0 };
    let h =
        (24.0 + title_rows.len() as f32 * 18.0 + sub_rows.len() as f32 * 15.0 + extra).max(64.0);

    DiagramNodeBox {
        id: node.id.clone(),
        x: 0.0,
        y: 0.0,
        w: BOX_W,
        h,
        title_rows,
        sub_rows,
        tone: resolve_node_tone(&node.role, group_tone),
        ref_path,
        ref_line,
    }
}

struct VerticalEndpoints {
    y1: f32,
    y2: f32,
    c1y: f32,
    c2y: f32,
}

struct EdgeDetourLanes {
    tb_gutter: usize,
    lr_bottom: usize,
}

struct DiagramCanvasSize {
    width: f32,
    height: f32,
}

fn route_edge(
    fi: usize,
    ti: usize,
    boxes: &[DiagramNodeBox],
    edge: &ReviewDiagramEdge,
    is_tb: bool,
    canvas: &mut DiagramCanvasSize,
    lanes: &mut EdgeDetourLanes,
) -> DiagramEdgeRoute {
    let src = &boxes[fi];
    let dst = &boxes[ti];
    let dashed = edge.style.eq_ignore_ascii_case("dashed");
    let label_rows = wrap_diagram_text(&edge.label, 24, 1);

    if is_tb {
        let x1_mid = src.x + src.w / 2.0;
        let x2_mid = dst.x + dst.w / 2.0;
        let x_min = x1_mid.min(x2_mid) - 70.0;
        let x_max = x1_mid.max(x2_mid) + 70.0;
        let obstructed = dst.y < src.y
            || boxes.iter().enumerate().any(|(idx, b)| {
                idx != fi
                    && idx != ti
                    && b.y + b.h > src.y + src.h
                    && b.y < dst.y
                    && b.x + b.w > x_min
                    && b.x < x_max
            });
        if obstructed {
            let span_top = src.y.min(dst.y);
            let span_bottom = (src.y + src.h).max(dst.y + dst.h);
            let max_right = boxes
                .iter()
                .filter(|b| b.y + b.h >= span_top && b.y <= span_bottom)
                .map(|b| b.x + b.w)
                .fold((src.x + src.w).max(dst.x + dst.w), f32::max);
            let lane_offset = (lanes.tb_gutter as f32) * 36.0;
            lanes.tb_gutter += 1;
            let label_half_w = 136.0 / 2.0;
            let target_x = max_right + 14.0 + label_half_w + lane_offset;
            let x1 = src.x + src.w;
            let y1 = src.y + src.h * 0.5;
            let x2 = dst.x + dst.w;
            let y2 = dst.y + dst.h * 0.5;
            let cx = (target_x - 0.125 * (x1 + x2)) / 0.75;
            let dy = ((y2 - y1).abs() * 0.25).max(16.0);
            let ends = if dst.y < src.y {
                VerticalEndpoints {
                    y1,
                    y2,
                    c1y: y1 - dy,
                    c2y: y2 + dy,
                }
            } else {
                VerticalEndpoints {
                    y1,
                    y2,
                    c1y: y1 + dy,
                    c2y: y2 - dy,
                }
            };
            canvas.width = canvas.width.max(target_x + label_half_w + PAD_X);
            return DiagramEdgeRoute {
                x1,
                y1: ends.y1,
                c1x: cx,
                c1y: ends.c1y,
                c2x: cx,
                c2y: ends.c2y,
                x2,
                y2: ends.y2,
                label_rows,
                label_x: target_x,
                label_y: (ends.y1 + ends.y2) / 2.0,
                dashed,
            };
        }

        let ends = if dst.y >= src.y {
            let y1 = src.y + src.h;
            let y2 = dst.y;
            let dy = ((y2 - y1).abs() / 2.0).max(28.0);
            VerticalEndpoints {
                y1,
                y2,
                c1y: y1 + dy,
                c2y: y2 - dy,
            }
        } else {
            let y1 = src.y;
            let y2 = dst.y + dst.h;
            let dy = ((y2 - y1).abs() / 2.0).max(28.0);
            VerticalEndpoints {
                y1,
                y2,
                c1y: y1 - dy,
                c2y: y2 + dy,
            }
        };
        return DiagramEdgeRoute {
            x1: x1_mid,
            y1: ends.y1,
            c1x: x1_mid,
            c1y: ends.c1y,
            c2x: x2_mid,
            c2y: ends.c2y,
            x2: x2_mid,
            y2: ends.y2,
            label_rows,
            label_x: (x1_mid + x2_mid) / 2.0,
            label_y: (ends.y1 + ends.y2) / 2.0,
            dashed,
        };
    }

    // LR layout routing: return and skip-column edges arc cleanly below intermediate node boxes.
    let y1_mid = src.y + src.h / 2.0;
    let y2_mid = dst.y + dst.h / 2.0;
    let needs_bottom_arc = dst.x < src.x
        || boxes.iter().enumerate().any(|(idx, b)| {
            idx != fi
                && idx != ti
                && b.x + b.w > src.x + src.w
                && b.x < dst.x
                && b.y + b.h > y1_mid.min(y2_mid) - 24.0
                && b.y < y1_mid.max(y2_mid) + 24.0
        });
    if needs_bottom_arc {
        let min_x = src.x.min(dst.x);
        let max_x = (src.x + src.w).max(dst.x + dst.w);
        let max_bottom = boxes
            .iter()
            .filter(|b| b.x + b.w >= min_x && b.x <= max_x)
            .map(|b| b.y + b.h)
            .fold((src.y + src.h).max(dst.y + dst.h), f32::max);
        let lane_offset = (lanes.lr_bottom as f32) * 30.0;
        lanes.lr_bottom += 1;
        let target_y = max_bottom + 24.0 + lane_offset;
        let x1 = src.x + src.w / 2.0;
        let y1 = src.y + src.h;
        let x2 = dst.x + dst.w / 2.0;
        let y2 = dst.y + dst.h;
        let cy = (target_y - 0.125 * (y1 + y2)) / 0.75;
        canvas.height = canvas.height.max(target_y + 24.0);
        return DiagramEdgeRoute {
            x1,
            y1,
            c1x: x1,
            c1y: cy,
            c2x: x2,
            c2y: cy,
            x2,
            y2,
            label_rows,
            label_x: (x1 + x2) / 2.0,
            label_y: target_y,
            dashed,
        };
    }

    let x1 = src.x + src.w;
    let x2 = dst.x;
    let dx = ((x2 - x1).abs() / 2.0).max(42.0);
    DiagramEdgeRoute {
        x1,
        y1: y1_mid,
        c1x: x1 + dx,
        c1y: y1_mid,
        c2x: x2 - dx,
        c2y: y2_mid,
        x2,
        y2: y2_mid,
        label_rows,
        label_x: (x1 + x2) / 2.0,
        label_y: (y1_mid + y2_mid) / 2.0 - 6.0,
        dashed,
    }
}

/// Explicit width and height overrides for custom-rendered diagram node cards.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct DiagramBoxSizing {
    pub width: f32,
    pub height: f32,
}

/// Computes deterministic node boxes and Bezier edge routes for `diagram`.
pub fn build_diagram_layout(diagram: &ReviewDiagram) -> DiagramLayout {
    if diagram.nodes.is_empty() {
        return DiagramLayout::default();
    }

    let mut group_tone = HashMap::new();
    for g in &diagram.groups {
        group_tone.insert(g.id.as_str(), g.tone.as_str());
    }

    let boxes: Vec<DiagramNodeBox> = diagram
        .nodes
        .iter()
        .map(|n| measure_node_box(n, group_tone.get(n.group.as_str()).copied()))
        .collect();

    layout_diagram_boxes(diagram, boxes)
}

/// Computes deterministic node boxes and Bezier edge routes using explicit per-node card sizes.
pub(super) fn build_diagram_layout_with_sizes(
    diagram: &ReviewDiagram,
    sizes: &[DiagramBoxSizing],
) -> DiagramLayout {
    if diagram.nodes.is_empty() {
        return DiagramLayout::default();
    }

    let boxes: Vec<DiagramNodeBox> = diagram
        .nodes
        .iter()
        .enumerate()
        .map(|(idx, node)| {
            let size = sizes.get(idx).copied().unwrap_or(DiagramBoxSizing {
                width: BOX_W,
                height: 64.0,
            });
            DiagramNodeBox {
                id: node.id.clone(),
                x: 0.0,
                y: 0.0,
                w: size.width,
                h: size.height,
                title_rows: Vec::new(),
                sub_rows: Vec::new(),
                tone: resolve_node_tone(&node.role, None),
                ref_path: String::new(),
                ref_line: 0,
            }
        })
        .collect();

    layout_diagram_boxes(diagram, boxes)
}

fn layout_diagram_boxes(diagram: &ReviewDiagram, mut boxes: Vec<DiagramNodeBox>) -> DiagramLayout {
    let mut node_index = HashMap::new();
    for (idx, n) in diagram.nodes.iter().enumerate() {
        node_index.insert(n.id.as_str(), idx);
    }

    let layers = assign_layers(diagram, &node_index);
    let max_layer = layers.iter().copied().max().unwrap_or(0);
    let mut buckets: Vec<Vec<usize>> = vec![Vec::new(); max_layer + 1];
    for (idx, &l) in layers.iter().enumerate() {
        buckets[l].push(idx);
    }

    let is_tb = diagram.direction.trim().eq_ignore_ascii_case("tb");
    let total_w;
    let total_h;

    if is_tb {
        let mut row_heights = vec![0.0f32; max_layer + 1];
        let mut row_widths = vec![0.0f32; max_layer + 1];
        let mut max_row_w = 0.0f32;
        for (l, ids) in buckets.iter().enumerate() {
            if ids.is_empty() {
                continue;
            }
            let sum_w: f32 = ids.iter().map(|&id| boxes[id].w).sum();
            let row_w = sum_w + ids.len().saturating_sub(1) as f32 * COL_GAP_TB;
            row_widths[l] = row_w;
            max_row_w = max_row_w.max(row_w);
            for &id in ids {
                row_heights[l] = row_heights[l].max(boxes[id].h);
            }
        }
        total_w = (PAD_X * 2.0 + max_row_w).max(320.0);
        let mut cur_y = PAD_Y;
        for (l, ids) in buckets.iter().enumerate() {
            if ids.is_empty() {
                continue;
            }
            let mut cur_x = (total_w - row_widths[l]) / 2.0;
            for &id in ids {
                boxes[id].x = cur_x;
                boxes[id].y = cur_y + (row_heights[l] - boxes[id].h) / 2.0;
                cur_x += boxes[id].w + COL_GAP_TB;
            }
            cur_y += row_heights[l] + ROW_GAP_TB;
        }
        total_h = (cur_y - ROW_GAP_TB + PAD_Y).max(160.0);
    } else {
        let mut non_empty_cols = 0usize;
        let mut col_heights = vec![0.0f32; max_layer + 1];
        let mut col_widths = vec![0.0f32; max_layer + 1];
        let mut max_col_h = 0.0f32;
        let mut total_col_w = 0.0f32;
        for (l, ids) in buckets.iter().enumerate() {
            if ids.is_empty() {
                continue;
            }
            non_empty_cols += 1;
            let mut col_h = 0.0f32;
            let mut col_w = 0.0f32;
            for (pos, &id) in ids.iter().enumerate() {
                if pos > 0 {
                    col_h += ROW_GAP_LR;
                }
                col_h += boxes[id].h;
                col_w = col_w.max(boxes[id].w);
            }
            col_heights[l] = col_h;
            col_widths[l] = col_w;
            total_col_w += col_w;
            max_col_h = max_col_h.max(col_h);
        }
        total_h = (PAD_Y * 2.0 + max_col_h).max(180.0);
        total_w =
            (PAD_X * 2.0 + total_col_w + non_empty_cols.saturating_sub(1) as f32 * COL_GAP_LR)
                .max(360.0);
        let mut cur_x = PAD_X;
        for (l, ids) in buckets.iter().enumerate() {
            if ids.is_empty() {
                continue;
            }
            let mut cur_y = (total_h - col_heights[l]) / 2.0;
            for &id in ids {
                boxes[id].x = cur_x;
                boxes[id].y = cur_y;
                cur_y += boxes[id].h + ROW_GAP_LR;
            }
            cur_x += col_widths[l] + COL_GAP_LR;
        }
    }

    let mut canvas = DiagramCanvasSize {
        width: total_w,
        height: total_h,
    };
    let mut lanes = EdgeDetourLanes {
        tb_gutter: 0,
        lr_bottom: 0,
    };
    let mut edges = Vec::new();
    for e in &diagram.edges {
        let (Some(&fi), Some(&ti)) = (
            node_index.get(e.from.as_str()),
            node_index.get(e.to.as_str()),
        ) else {
            continue;
        };
        if fi == ti {
            continue;
        }
        edges.push(route_edge(
            fi,
            ti,
            &boxes,
            e,
            is_tb,
            &mut canvas,
            &mut lanes,
        ));
    }

    DiagramLayout {
        width: canvas.width,
        height: canvas.height,
        top_to_bottom: is_tb,
        nodes: boxes,
        edges,
    }
}

/// Formats a structured `ReviewDiagram` as Mermaid flowchart source for the `Code` view.
pub fn render_structured_diagram_mermaid_code(diagram: &ReviewDiagram) -> String {
    let dir = if diagram.direction.trim().eq_ignore_ascii_case("tb") {
        "TD"
    } else {
        "LR"
    };
    let mut lines = vec![format!("flowchart {dir}")];
    for node in &diagram.nodes {
        let clean_label = node.label.replace('"', "'");
        let label = if node.detail.trim().is_empty() {
            clean_label
        } else {
            format!("{clean_label}<br/>{}", node.detail.trim().replace('"', "'"))
        };
        lines.push(format!("  {}[\"{label}\"]", node.id));
    }
    for edge in &diagram.edges {
        let conn = if edge.style.eq_ignore_ascii_case("dashed") {
            "-.->"
        } else {
            "-->"
        };
        if edge.label.trim().is_empty() {
            lines.push(format!("  {} {conn} {}", edge.from, edge.to));
        } else {
            let lbl = edge.label.trim().replace('|', "/");
            lines.push(format!("  {} {conn}|{lbl}| {}", edge.from, edge.to));
        }
    }
    lines.join("\n")
}

pub(super) fn paint_diagram_edges(
    bounds: Bounds<gpui::Pixels>,
    layout: &DiagramLayout,
    palette: ThemePalette,
    window: &mut Window,
) {
    let ox = bounds.origin.x;
    let oy = bounds.origin.y;
    let stroke_color = palette.border_strong;

    for edge in &layout.edges {
        let mut builder = PathBuilder::stroke(px(1.6));
        if edge.dashed {
            builder = builder.dash_array(&[px(5.), px(5.)]);
        }
        builder.move_to(Point::new(ox + px(edge.x1), oy + px(edge.y1)));
        builder.cubic_bezier_to(
            Point::new(ox + px(edge.x2), oy + px(edge.y2)),
            Point::new(ox + px(edge.c1x), oy + px(edge.c1y)),
            Point::new(ox + px(edge.c2x), oy + px(edge.c2y)),
        );
        if let Ok(path) = builder.build() {
            window.paint_path(path, stroke_color);
        }

        // Orient arrowhead along terminal curve tangent (falling back to chord vector).
        let mut tx = edge.x2 - edge.c2x;
        let mut ty = edge.y2 - edge.c2y;
        if (tx * tx + ty * ty) < 1e-3 {
            tx = edge.x2 - edge.x1;
            ty = edge.y2 - edge.y1;
        }
        let mag = (tx * tx + ty * ty).sqrt();
        if mag > 1e-3 {
            let ux = tx / mag;
            let uy = ty / mag;
            let bx = edge.x2 - ux * 8.0;
            let by = edge.y2 - uy * 8.0;
            let px_v = -uy * 3.5;
            let py_v = ux * 3.5;
            let mut arrow = PathBuilder::fill();
            arrow.move_to(Point::new(ox + px(edge.x2), oy + px(edge.y2)));
            arrow.line_to(Point::new(ox + px(bx + px_v), oy + px(by + py_v)));
            arrow.line_to(Point::new(ox + px(bx - px_v), oy + px(by - py_v)));
            arrow.close();
            if let Ok(path) = arrow.build() {
                window.paint_path(path, stroke_color);
            }
        }
    }
}

pub(super) struct EdgeLabelRect {
    pub(super) left: f32,
    pub(super) width: f32,
}

pub(super) fn compute_edge_label_rect(
    layout: &DiagramLayout,
    edge: &DiagramEdgeRoute,
) -> EdgeLabelRect {
    let width = if layout.top_to_bottom {
        136.0
    } else {
        COL_GAP_LR - 8.0
    };
    let max_left = (layout.width - width - 4.0).max(4.0);
    let left = (edge.label_x - width / 2.0).clamp(4.0, max_left);
    EdgeLabelRect { left, width }
}

/// Rendering options for an interactive structured `ReviewDiagram` card.
pub struct ReviewDiagramProps<'a> {
    pub id_prefix: &'a str,
    pub diagram: &'a ReviewDiagram,
    pub fallback_mermaid: &'a str,
    pub show_code: bool,
    pub inherited_from_revision: Option<i32>,
    pub palette: ThemePalette,
    pub on_toggle_code: DiagramToggleCodeHandler,
    pub on_jump: DiagramJumpHandler,
}

/// Renders an interactive structured `ReviewDiagram` card with `Preview | Code` mode toggle.
pub fn render_review_diagram(props: ReviewDiagramProps<'_>) -> AnyElement {
    let ReviewDiagramProps {
        id_prefix,
        diagram,
        fallback_mermaid,
        show_code,
        inherited_from_revision,
        palette,
        on_toggle_code,
        on_jump,
    } = props;

    let title = if diagram.title.trim().is_empty() {
        "Architecture Diagram".to_string()
    } else {
        diagram.title.clone()
    };

    let mode_toggle = segmented_control(
        format!("{id_prefix}-mode"),
        vec![SegmentOption::new("Preview"), SegmentOption::new("Code")],
        usize::from(show_code),
        palette,
        move |idx, window, cx| on_toggle_code(idx == 1, window, cx),
    );

    let mut body = v_flex().w_full().min_w_0().p(px(14.)).gap(px(10.)).child(
        h_flex()
            .w_full()
            .min_w_0()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(10.))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.))
                    .child(
                        h_flex()
                            .min_w_0()
                            .flex_wrap()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                div()
                                    .min_w_0()
                                    .text_size(px(Metrics::TYPE_BODY))
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(palette.fg)
                                    .child(title),
                            )
                            .when_some(inherited_from_revision, |el, from_rev| {
                                el.child(tone_badge(
                                    format!("Inherited from r{from_rev}"),
                                    palette.info_tone(),
                                ))
                            }),
                    )
                    .when(!diagram.subtitle.trim().is_empty(), |el| {
                        el.child(
                            div()
                                .text_size(px(Metrics::TYPE_DESC))
                                .text_color(palette.fg_muted)
                                .child(diagram.subtitle.clone()),
                        )
                    }),
            )
            .child(mode_toggle),
    );

    if show_code {
        let code_source = if !fallback_mermaid.trim().is_empty() {
            fallback_mermaid.trim().to_string()
        } else {
            render_structured_diagram_mermaid_code(diagram)
        };
        let code_el = div()
            .flex_shrink_0()
            .font_family(MONO_FONT)
            .text_size(px(Metrics::TYPE_DESC))
            .text_color(palette.fg)
            .child(code_source)
            .into_any_element();
        body = body.child(DiagramScrollViewport {
            id: SharedString::from(format!("{id_prefix}-code-scroll")),
            content: code_el,
            palette,
            inner_pad: 12.0,
        });
        return surface_card(palette).child(body).into_any_element();
    }

    let layout = build_diagram_layout(diagram);
    let inner_canvas = build_diagram_canvas(&layout, id_prefix, palette, on_jump);

    body = body.child(DiagramScrollViewport {
        id: SharedString::from(format!("{id_prefix}-scroll")),
        content: inner_canvas,
        palette,
        inner_pad: 0.0,
    });

    if !diagram.edges.is_empty() {
        let chips = diagram.edges.iter().map(|edge| {
            let label = if edge.label.trim().is_empty() {
                format!("{} -> {}", edge.from, edge.to)
            } else {
                format!("{} -> {} ({})", edge.from, edge.to, edge.label.trim())
            };
            neutral_badge(label, palette)
        });
        body = body.child(
            h_flex()
                .w_full()
                .min_w_0()
                .gap(px(6.))
                .flex_wrap()
                .children(chips),
        );
    }

    surface_card(palette).child(body).into_any_element()
}

pub(super) fn build_diagram_canvas_shell(
    layout: &DiagramLayout,
    id_prefix: &str,
    palette: ThemePalette,
    node_elements: Vec<AnyElement>,
) -> AnyElement {
    let layout_for_paint = layout.clone();
    let edge_canvas = canvas(
        |_, _, _| (),
        move |bounds, (), window, _| {
            paint_diagram_edges(bounds, &layout_for_paint, palette, window)
        },
    )
    .absolute()
    .inset_0()
    .w(px(layout.width))
    .h(px(layout.height));

    let edge_label_prefix: SharedString = format!("{id_prefix}-edge-label").into();
    let max_label_top = (layout.height - 24.0).max(2.0);
    let edge_label_elements = layout.edges.iter().enumerate().filter_map(|(idx, edge)| {
        let text = edge.label_rows.first()?.clone();
        let rect = compute_edge_label_rect(layout, edge);
        Some(
            div()
                .id((edge_label_prefix.clone(), idx))
                .absolute()
                .left(px(rect.left))
                .top(px((edge.label_y - 10.0).clamp(2.0, max_label_top)))
                .w(px(rect.width))
                .flex()
                .justify_center()
                .child(
                    div()
                        .px(px(5.))
                        .py(px(1.))
                        .rounded(px(Metrics::RADIUS_SM))
                        .bg(palette.surface)
                        .border_1()
                        .border_color(palette.border)
                        .text_size(px(Metrics::TYPE_META))
                        .text_color(palette.fg_muted)
                        .truncate()
                        .child(text),
                ),
        )
    });

    div()
        .relative()
        .flex_shrink_0()
        .w(px(layout.width))
        .min_w(px(layout.width))
        .h(px(layout.height))
        .child(edge_canvas)
        .children(node_elements)
        .children(edge_label_elements)
        .into_any_element()
}

fn build_diagram_canvas(
    layout: &DiagramLayout,
    id_prefix: &str,
    palette: ThemePalette,
    on_jump: DiagramJumpHandler,
) -> AnyElement {
    let node_id_prefix: SharedString = format!("{id_prefix}-node").into();
    let node_elements: Vec<AnyElement> = layout
        .nodes
        .iter()
        .enumerate()
        .map(|(idx, node)| {
            let tone = node.tone.style(palette);
            let jump_path = node.ref_path.clone();
            let jump_line = node.ref_line;
            let has_jump = !jump_path.is_empty();
            let on_jump = Rc::clone(&on_jump);

            div()
                .id((node_id_prefix.clone(), idx))
                .absolute()
                .left(px(node.x))
                .top(px(node.y))
                .w(px(node.w))
                .h(px(node.h))
                .px(px(12.))
                .py(px(8.))
                .rounded(px(Metrics::RADIUS_LG))
                .bg(tone.bg)
                .border_1()
                .border_color(tone.border)
                .flex()
                .flex_col()
                .justify_center()
                .gap(px(2.))
                .when(has_jump, |el| {
                    el.cursor_pointer()
                        .hover(move |s| s.border_color(palette.border_strong))
                        .on_click(move |_, window, cx| {
                            on_jump(jump_path.clone(), jump_line, window, cx)
                        })
                })
                .children(node.title_rows.iter().map(|row| {
                    div()
                        .text_size(px(Metrics::TYPE_DESC))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(tone.fg)
                        .truncate()
                        .child(row.clone())
                }))
                .children(node.sub_rows.iter().map(|row| {
                    div()
                        .text_size(px(Metrics::TYPE_META))
                        .text_color(palette.fg_muted)
                        .truncate()
                        .child(row.clone())
                }))
                .into_any_element()
        })
        .collect();

    build_diagram_canvas_shell(layout, id_prefix, palette, node_elements)
}

pub(super) fn diagram_scroll_viewport(
    id: SharedString,
    content: AnyElement,
    handle: ScrollHandle,
    palette: ThemePalette,
    inner_pad: f32,
) -> AnyElement {
    let frame_id = SharedString::from(format!("{id}-frame"));
    let hbar_id = SharedString::from(format!("{id}-hbar"));
    crate::ui::kit::scrollable_diagram_viewport(
        crate::ui::kit::DiagramViewportSpec {
            frame_id,
            viewport_id: id,
            hbar_id,
            scroll_handle: handle,
            palette,
            outer_margin_y: 0.0,
            inner_pad,
            wrap_flex_shrink_0: false,
            viewport_debug_selector: None,
            content_debug_selector: None,
        },
        content,
    )
}

#[derive(IntoElement)]
pub(super) struct DiagramScrollViewport {
    pub(super) id: SharedString,
    pub(super) content: AnyElement,
    pub(super) palette: ThemePalette,
    pub(super) inner_pad: f32,
}

impl RenderOnce for DiagramScrollViewport {
    fn render(self, window: &mut Window, cx: &mut gpui::App) -> impl IntoElement {
        let handle_state = window.use_keyed_state(
            SharedString::from(format!("{}-handle", self.id)),
            cx,
            |_, _| ScrollHandle::new(),
        );
        let handle = handle_state.read(cx).clone();
        diagram_scroll_viewport(self.id, self.content, handle, self.palette, self.inner_pad)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::{CodeReference, ReviewDiagramGroup};

    #[test]
    fn wrap_and_tone_resolution_match_spec() {
        assert_eq!(wrap_diagram_text("", 25, 2), Vec::<String>::new());
        let wrapped = wrap_diagram_text("one two three four five six seven eight nine", 14, 2);
        assert_eq!(wrapped.len(), 2);
        assert!(wrapped[1].ends_with("..."));

        assert_eq!(resolve_node_tone("entry", Some("blue")), DiagramTone::Cream);
        assert_eq!(resolve_node_tone("guard", None), DiagramTone::Yellow);
        assert_eq!(resolve_node_tone("", Some("blue")), DiagramTone::Aqua);
        assert_eq!(resolve_node_tone("", None), DiagramTone::Neutral);
    }

    #[test]
    fn lr_layout_routes_forward_and_cyclic_back_edges_under_boxes() {
        let diagram = ReviewDiagram {
            title: "Pipeline".to_string(),
            subtitle: "LR cycle".to_string(),
            direction: "lr".to_string(),
            groups: vec![ReviewDiagramGroup {
                id: "g1".to_string(),
                title: "Core".to_string(),
                tone: "blue".to_string(),
            }],
            nodes: vec![
                ReviewDiagramNode {
                    id: "a".to_string(),
                    group: "g1".to_string(),
                    label: "Receive Request".to_string(),
                    detail: "Validate headers".to_string(),
                    role: "entry".to_string(),
                    references: vec![CodeReference {
                        file_path: "server.go".to_string(),
                        start_line: 18,
                        ..Default::default()
                    }],
                },
                ReviewDiagramNode {
                    id: "b".to_string(),
                    group: "g1".to_string(),
                    label: "Retry Stream".to_string(),
                    detail: String::new(),
                    role: "io".to_string(),
                    references: vec![CodeReference {
                        file_path: "client.rs".to_string(),
                        start_line: 42,
                        ..Default::default()
                    }],
                },
            ],
            edges: vec![
                ReviewDiagramEdge {
                    from: "a".to_string(),
                    to: "b".to_string(),
                    label: "dispatch".to_string(),
                    style: "solid".to_string(),
                },
                ReviewDiagramEdge {
                    from: "b".to_string(),
                    to: "a".to_string(),
                    label: "backoff".to_string(),
                    style: "dashed".to_string(),
                },
            ],
        };

        let layout = build_diagram_layout(&diagram);
        assert_eq!(layout.nodes.len(), 2);
        assert_eq!(layout.edges.len(), 2);
        assert!(layout.nodes[1].x > layout.nodes[0].x);
        assert_eq!(layout.nodes[0].tone, DiagramTone::Cream);
        assert_eq!(layout.nodes[1].ref_path, "client.rs");
        assert_eq!(layout.nodes[1].ref_line, 42);

        // Return edge routes below boxes and expands height cleanly.
        let back_edge = &layout.edges[1];
        assert!(back_edge.dashed);
        assert!(back_edge.c1y > layout.nodes[0].y + layout.nodes[0].h);
        assert!(layout.height >= back_edge.c1y + 20.0);

        let code = render_structured_diagram_mermaid_code(&diagram);
        assert!(code.starts_with("flowchart LR"));
        assert!(code.contains("b -.->|backoff| a"));
    }

    #[test]
    fn tb_layout_centers_rows_and_emits_td_code() {
        let diagram = ReviewDiagram {
            direction: "TB".to_string(),
            nodes: vec![
                ReviewDiagramNode {
                    id: "top".to_string(),
                    label: "Top".to_string(),
                    ..Default::default()
                },
                ReviewDiagramNode {
                    id: "bot".to_string(),
                    label: "Bottom \"Quoted\"".to_string(),
                    ..Default::default()
                },
            ],
            edges: vec![ReviewDiagramEdge {
                from: "top".to_string(),
                to: "bot".to_string(),
                label: "a|b".to_string(),
                style: "solid".to_string(),
            }],
            ..Default::default()
        };

        let layout = build_diagram_layout(&diagram);
        assert!(layout.nodes[1].y > layout.nodes[0].y);
        assert!((layout.nodes[0].x - layout.nodes[1].x).abs() < f32::EPSILON);

        let code = render_structured_diagram_mermaid_code(&diagram);
        assert!(code.starts_with("flowchart TD"));
        assert!(code.contains("Bottom 'Quoted'"));
        assert!(code.contains("top -->|a/b| bot"));
    }

    #[test]
    fn diagram_edge_cases_cover_empty_self_loop_same_col_tb_back_and_group_order() {
        let empty = build_diagram_layout(&ReviewDiagram::default());
        assert!(empty.nodes.is_empty());
        assert!(empty.edges.is_empty());
        assert_eq!(empty.width, 0.0);
        assert_eq!(empty.height, 0.0);

        let wrapped_long = wrap_diagram_text("superlongidentifiername", 8, 2);
        assert_eq!(wrapped_long.len(), 2);
        assert!(wrapped_long[0].ends_with('-'));

        // Same-column LR edge expands canvas width past the right arc, and self-loops are skipped.
        let same_col = ReviewDiagram {
            direction: "lr".to_string(),
            groups: vec![
                ReviewDiagramGroup {
                    id: "g1".to_string(),
                    title: "G1".to_string(),
                    tone: "neutral".to_string(),
                },
                ReviewDiagramGroup {
                    id: "g2".to_string(),
                    title: "G2".to_string(),
                    tone: "green".to_string(),
                },
            ],
            nodes: vec![
                ReviewDiagramNode {
                    id: "n1".to_string(),
                    group: "g2".to_string(),
                    label: "N1".to_string(),
                    ..Default::default()
                },
                ReviewDiagramNode {
                    id: "n2".to_string(),
                    group: "g1".to_string(),
                    label: "N2".to_string(),
                    ..Default::default()
                },
            ],
            edges: vec![
                ReviewDiagramEdge {
                    from: "n1".to_string(),
                    to: "n1".to_string(),
                    label: "self".to_string(),
                    style: String::new(),
                },
                ReviewDiagramEdge {
                    from: "n1".to_string(),
                    to: "n2".to_string(),
                    label: "peer".to_string(),
                    style: String::new(),
                },
            ],
            ..Default::default()
        };
        let lr_with_self = build_diagram_layout(&same_col);
        assert_eq!(lr_with_self.edges.len(), 1);
        assert!(!lr_with_self.top_to_bottom);

        // Zero-edge group-order layering keeps lower group index on the left in LR mode.
        let zero_edges = ReviewDiagram {
            edges: Vec::new(),
            ..same_col
        };
        let zero_layout = build_diagram_layout(&zero_edges);
        assert!(zero_layout.nodes[1].x < zero_layout.nodes[0].x);

        // TB multi-step cycle: upward back-edge uses top of source -> bottom of destination.
        let tb_cycle = ReviewDiagram {
            direction: "tb".to_string(),
            nodes: vec![
                ReviewDiagramNode {
                    id: "a".to_string(),
                    label: "A".to_string(),
                    ..Default::default()
                },
                ReviewDiagramNode {
                    id: "b".to_string(),
                    label: "B".to_string(),
                    ..Default::default()
                },
                ReviewDiagramNode {
                    id: "c".to_string(),
                    label: "C".to_string(),
                    ..Default::default()
                },
            ],
            edges: vec![
                ReviewDiagramEdge {
                    from: "a".to_string(),
                    to: "b".to_string(),
                    label: "1".to_string(),
                    style: String::new(),
                },
                ReviewDiagramEdge {
                    from: "b".to_string(),
                    to: "c".to_string(),
                    label: "2".to_string(),
                    style: String::new(),
                },
                ReviewDiagramEdge {
                    from: "c".to_string(),
                    to: "a".to_string(),
                    label: "back".to_string(),
                    style: "dashed".to_string(),
                },
            ],
            ..Default::default()
        };
        let tb_layout = build_diagram_layout(&tb_cycle);
        assert!(tb_layout.nodes[2].y > tb_layout.nodes[0].y);
        let up_edge = &tb_layout.edges[2];
        assert!(up_edge.y2 < up_edge.y1);
        assert!(up_edge.c1y < up_edge.y1);
        assert!(tb_layout.top_to_bottom);
    }

    #[test]
    fn wrap_diagram_text_marks_long_hyphenated_overflow_with_ellipsis() {
        struct Case<'a> {
            name: &'static str,
            raw: &'a str,
            max_chars: usize,
            max_lines: usize,
            expect_ellipsis: bool,
            expect_lines: usize,
        }

        let token_49 = "a".repeat(49);
        let token_50 = "a".repeat(50);
        let token_51 = "a".repeat(51);
        let token_57 = "p".repeat(57);
        let token_58 = "p".repeat(58);
        let token_59 = "p".repeat(59);

        let cases = [
            Case {
                name: "49_chars_at_25x2_exact_fit",
                raw: &token_49,
                max_chars: 25,
                max_lines: 2,
                expect_ellipsis: false,
                expect_lines: 2,
            },
            Case {
                name: "50_chars_at_25x2_overflows",
                raw: &token_50,
                max_chars: 25,
                max_lines: 2,
                expect_ellipsis: true,
                expect_lines: 2,
            },
            Case {
                name: "51_chars_at_25x2_overflows",
                raw: &token_51,
                max_chars: 25,
                max_lines: 2,
                expect_ellipsis: true,
                expect_lines: 2,
            },
            Case {
                name: "57_chars_at_29x2_exact_fit",
                raw: &token_57,
                max_chars: 29,
                max_lines: 2,
                expect_ellipsis: false,
                expect_lines: 2,
            },
            Case {
                name: "58_chars_at_29x2_overflows",
                raw: &token_58,
                max_chars: 29,
                max_lines: 2,
                expect_ellipsis: true,
                expect_lines: 2,
            },
            Case {
                name: "59_chars_at_29x2_overflows",
                raw: &token_59,
                max_chars: 29,
                max_lines: 2,
                expect_ellipsis: true,
                expect_lines: 2,
            },
        ];

        for case in cases {
            let lines = wrap_diagram_text(case.raw, case.max_chars, case.max_lines);
            assert_eq!(lines.len(), case.expect_lines, "case {}", case.name);
            for line in &lines {
                assert!(
                    line.chars().count() <= case.max_chars,
                    "line exceeds max_chars in {}",
                    case.name
                );
            }
            let last = lines.last().expect("non-empty wrapped output");
            assert_eq!(
                last.ends_with("..."),
                case.expect_ellipsis,
                "ellipsis mismatch in {}: {lines:?}",
                case.name
            );
        }
    }

    #[test]
    fn lr_forward_edge_label_stays_within_column_gap() {
        let diag = ReviewDiagram {
            direction: "lr".to_string(),
            nodes: vec![
                ReviewDiagramNode {
                    id: "src".to_string(),
                    label: "Source".to_string(),
                    ..Default::default()
                },
                ReviewDiagramNode {
                    id: "dst".to_string(),
                    label: "Target".to_string(),
                    ..Default::default()
                },
            ],
            edges: vec![ReviewDiagramEdge {
                from: "src".to_string(),
                to: "dst".to_string(),
                label: "streams events".to_string(),
                style: String::new(),
            }],
            ..Default::default()
        };
        let layout = build_diagram_layout(&diag);
        assert!(!layout.top_to_bottom);
        let src = &layout.nodes[0];
        let dst = &layout.nodes[1];
        let edge = &layout.edges[0];
        let rect = compute_edge_label_rect(&layout, edge);
        assert!(
            rect.left >= src.x + src.w + 4.0,
            "left {} overlaps src right {}",
            rect.left,
            src.x + src.w
        );
        assert!(
            rect.left + rect.width <= dst.x - 4.0,
            "right {} overlaps dst left {}",
            rect.left + rect.width,
            dst.x
        );
    }

    #[test]
    fn multi_layer_and_return_edges_keep_labels_clear_of_intermediate_nodes() {
        let label_overlaps_node =
            |layout: &DiagramLayout, edge: &DiagramEdgeRoute, node: &DiagramNodeBox| -> bool {
                let rect = compute_edge_label_rect(layout, edge);
                let top = (edge.label_y - 10.0).clamp(2.0, (layout.height - 24.0).max(2.0));
                let bottom = top + 20.0;
                rect.left < node.x + node.w
                    && rect.left + rect.width > node.x
                    && top < node.y + node.h
                    && bottom > node.y
            };

        // 1. 3-layer TB cycle: c -> a back-edge label clears every node box.
        let tb_cycle = ReviewDiagram {
            direction: "tb".to_string(),
            nodes: vec![
                ReviewDiagramNode {
                    id: "a".to_string(),
                    label: "A".to_string(),
                    ..Default::default()
                },
                ReviewDiagramNode {
                    id: "b".to_string(),
                    label: "B".to_string(),
                    ..Default::default()
                },
                ReviewDiagramNode {
                    id: "c".to_string(),
                    label: "C".to_string(),
                    ..Default::default()
                },
            ],
            edges: vec![
                ReviewDiagramEdge {
                    from: "a".to_string(),
                    to: "b".to_string(),
                    label: "step1".to_string(),
                    style: String::new(),
                },
                ReviewDiagramEdge {
                    from: "b".to_string(),
                    to: "c".to_string(),
                    label: "step2".to_string(),
                    style: String::new(),
                },
                ReviewDiagramEdge {
                    from: "c".to_string(),
                    to: "a".to_string(),
                    label: "back".to_string(),
                    style: "dashed".to_string(),
                },
            ],
            ..Default::default()
        };
        let tb_layout = build_diagram_layout(&tb_cycle);
        let back_edge = &tb_layout.edges[2];
        for node in &tb_layout.nodes {
            assert!(
                !label_overlaps_node(&tb_layout, back_edge, node),
                "TB back-edge label overlapped node {}",
                node.id
            );
        }

        // 2 & 3. 3-column LR graph with skip-column forward edge a -> c and return edge c -> a over a taller middle node b.
        let lr_diagram = ReviewDiagram {
            direction: "lr".to_string(),
            nodes: vec![
                ReviewDiagramNode {
                    id: "a".to_string(),
                    label: "A".to_string(),
                    ..Default::default()
                },
                ReviewDiagramNode {
                    id: "b".to_string(),
                    label: "Middle node with a long title that wraps across two lines".to_string(),
                    detail:
                        "Detailed explanation text that wraps across two lines to make b taller"
                            .to_string(),
                    ..Default::default()
                },
                ReviewDiagramNode {
                    id: "c".to_string(),
                    label: "C".to_string(),
                    ..Default::default()
                },
            ],
            edges: vec![
                ReviewDiagramEdge {
                    from: "a".to_string(),
                    to: "b".to_string(),
                    label: "ab".to_string(),
                    style: String::new(),
                },
                ReviewDiagramEdge {
                    from: "b".to_string(),
                    to: "c".to_string(),
                    label: "bc".to_string(),
                    style: String::new(),
                },
                ReviewDiagramEdge {
                    from: "a".to_string(),
                    to: "c".to_string(),
                    label: "skip".to_string(),
                    style: String::new(),
                },
                ReviewDiagramEdge {
                    from: "c".to_string(),
                    to: "a".to_string(),
                    label: "return".to_string(),
                    style: "dashed".to_string(),
                },
            ],
            ..Default::default()
        };
        let lr_layout = build_diagram_layout(&lr_diagram);
        let mid = &lr_layout.nodes[1];
        assert!(mid.h > lr_layout.nodes[0].h);
        let skip_edge = &lr_layout.edges[2];
        assert!(
            !label_overlaps_node(&lr_layout, skip_edge, mid),
            "LR skip edge label overlapped middle node b"
        );
        let return_edge = &lr_layout.edges[3];
        let bezier_mid_y = 0.125 * (return_edge.y1 + return_edge.y2) + 0.75 * return_edge.c1y;
        assert!(
            bezier_mid_y > mid.y + mid.h,
            "return arc midpoint {bezier_mid_y} did not clear middle node bottom {}",
            mid.y + mid.h
        );
        assert!(
            return_edge.label_y - 10.0 > mid.y + mid.h,
            "return label top {} did not clear middle node bottom {}",
            return_edge.label_y - 10.0,
            mid.y + mid.h
        );
    }

    #[gpui::test]
    async fn review_diagram_scrolls_inside_vertical_parent_with_wheel_and_shift(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::{
            Context, Modifiers, Render, ScrollDelta, ScrollEvent, ScrollSource, TouchPhase, point,
            size,
        };
        use gpui_component::ThemeMode;

        cx.update(|cx| {
            gpui_component::init(cx);
        });

        let nodes: Vec<ReviewDiagramNode> = (1..=6)
            .map(|i| ReviewDiagramNode {
                id: format!("n{i}"),
                label: format!("Stage {i} Processor"),
                detail: format!("src/stage_{i}.rs :: run()"),
                ..Default::default()
            })
            .collect();
        let edges: Vec<ReviewDiagramEdge> = (1..6)
            .map(|i| ReviewDiagramEdge {
                from: format!("n{i}"),
                to: format!("n{}", i + 1),
                label: format!("step {i}"),
                style: String::new(),
            })
            .collect();
        let diagram = ReviewDiagram {
            title: "Nested Six-Stage Pipeline".to_string(),
            direction: "lr".to_string(),
            nodes,
            edges,
            ..Default::default()
        };

        struct NestedHost {
            diagram: ReviewDiagram,
            diagram_handle: ScrollHandle,
            parent_handle: ScrollHandle,
        }
        impl Render for NestedHost {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> impl IntoElement {
                let palette = ThemePalette::for_mode(ThemeMode::Dark);
                let layout = build_diagram_layout(&self.diagram);
                let canvas =
                    build_diagram_canvas(&layout, "nested-dag", palette, Rc::new(|_, _, _, _| {}));
                let viewport = diagram_scroll_viewport(
                    SharedString::from("nested-dag-scroll"),
                    canvas,
                    self.diagram_handle.clone(),
                    palette,
                    0.0,
                );
                div()
                    .id("parent-vscroll")
                    .w(px(600.))
                    .h(px(400.))
                    .overflow_y_scroll()
                    .overflow_x_hidden()
                    .restrict_scroll_to_axis()
                    .track_scroll(&self.parent_handle)
                    .child(
                        v_flex()
                            .w_full()
                            .min_w_0()
                            .child(viewport)
                            .child(div().w_full().h(px(800.))),
                    )
            }
        }

        let diagram_handle = ScrollHandle::new();
        let parent_handle = ScrollHandle::new();
        let win = cx.add_window(|_, _| NestedHost {
            diagram,
            diagram_handle: diagram_handle.clone(),
            parent_handle: parent_handle.clone(),
        });
        let any_win: gpui::AnyWindowHandle = win.into();
        cx.update(|cx| {
            let _ = any_win.update(cx, |_, window, cx| {
                window.resize(size(px(600.), px(400.)));
                window.draw(cx).clear(cx);
            });
        });

        let max_x = diagram_handle.max_offset().x;
        assert!(
            max_x > px(0.),
            "diagram must overflow horizontally inside vertical parent, got max_x={max_x:?}"
        );

        let wheel_pos = point(px(200.), px(100.));
        cx.update(|cx| {
            let _ = any_win.update(cx, |_, window, cx| {
                let _ = window.dispatch_event(
                    gpui::PlatformInput::Scroll(ScrollEvent {
                        position: wheel_pos,
                        delta: ScrollDelta::Lines(point(0., -3.)),
                        modifiers: Modifiers::none(),
                        touch_phase: TouchPhase::Moved,
                        source: ScrollSource::default(),
                    }),
                    cx,
                );
                window.draw(cx).clear(cx);
            });
        });
        assert_eq!(
            diagram_handle.offset().x,
            px(0.),
            "plain vertical wheel must not scroll diagram horizontally"
        );
        let parent_y_after_plain = parent_handle.offset().y;
        assert!(
            parent_y_after_plain < px(0.),
            "plain vertical wheel over diagram must scroll vertical parent, got {parent_y_after_plain:?}"
        );

        cx.update(|cx| {
            let _ = any_win.update(cx, |_, window, cx| {
                let _ = window.dispatch_event(
                    gpui::PlatformInput::Scroll(ScrollEvent {
                        position: wheel_pos,
                        delta: ScrollDelta::Lines(point(0., -5.)),
                        modifiers: Modifiers {
                            shift: true,
                            ..Default::default()
                        },
                        touch_phase: TouchPhase::Moved,
                        source: ScrollSource::default(),
                    }),
                    cx,
                );
                window.draw(cx).clear(cx);
            });
        });
        assert!(
            diagram_handle.offset().x < px(0.),
            "Shift+wheel must scroll diagram horizontally, got {:?}",
            diagram_handle.offset().x
        );
        assert_eq!(
            parent_handle.offset().y,
            parent_y_after_plain,
            "Shift+wheel over diagram must not scroll vertical parent"
        );

        let full_sweep = -(max_x + px(400.));
        cx.update(|cx| {
            let _ = any_win.update(cx, |_, window, cx| {
                let _ = window.dispatch_event(
                    gpui::PlatformInput::Scroll(ScrollEvent {
                        position: wheel_pos,
                        delta: ScrollDelta::Pixels(point(full_sweep, px(0.))),
                        modifiers: Modifiers::none(),
                        touch_phase: TouchPhase::Moved,
                        source: ScrollSource::default(),
                    }),
                    cx,
                );
                window.draw(cx).clear(cx);
            });
        });
        assert!(
            (diagram_handle.offset().x + max_x).abs() < px(1.),
            "horizontal sweep must reach full right end (-{max_x:?}), got {:?}",
            diagram_handle.offset().x
        );
    }

    #[test]
    fn build_diagram_layout_with_sizes_handles_varied_widths_and_edge_cases() {
        struct Case {
            name: &'static str,
            direction: &'static str,
            node_ids: Vec<&'static str>,
            edges: Vec<(&'static str, &'static str)>,
            sizes: Vec<DiagramBoxSizing>,
            expected_width: f32,
            expected_positions: Vec<(&'static str, f32, f32, f32)>,
        }

        let cases = [
            Case {
                name: "empty diagram returns default",
                direction: "lr",
                node_ids: Vec::new(),
                edges: Vec::new(),
                sizes: Vec::new(),
                expected_width: 0.0,
                expected_positions: Vec::new(),
            },
            Case {
                name: "lr uses max width per column",
                direction: "lr",
                node_ids: vec!["a", "b", "c"],
                edges: vec![("a", "b"), ("a", "c")],
                sizes: vec![
                    DiagramBoxSizing {
                        width: 180.0,
                        height: 80.0,
                    },
                    DiagramBoxSizing {
                        width: 260.0,
                        height: 90.0,
                    },
                    DiagramBoxSizing {
                        width: 300.0,
                        height: 100.0,
                    },
                ],
                expected_width: PAD_X * 2.0 + 180.0 + COL_GAP_LR + 300.0,
                expected_positions: vec![
                    ("a", PAD_X, 180.0, 80.0),
                    ("b", PAD_X + 180.0 + COL_GAP_LR, 260.0, 90.0),
                    ("c", PAD_X + 180.0 + COL_GAP_LR, 300.0, 100.0),
                ],
            },
            Case {
                name: "tb centers varied row widths",
                direction: "tb",
                node_ids: vec!["root", "left", "right"],
                edges: vec![("root", "left"), ("root", "right")],
                sizes: vec![
                    DiagramBoxSizing {
                        width: 160.0,
                        height: 70.0,
                    },
                    DiagramBoxSizing {
                        width: 200.0,
                        height: 80.0,
                    },
                    DiagramBoxSizing {
                        width: 300.0,
                        height: 80.0,
                    },
                ],
                expected_width: PAD_X * 2.0 + 200.0 + COL_GAP_TB + 300.0,
                expected_positions: vec![
                    ("root", (PAD_X * 2.0 + 532.0 - 160.0) / 2.0, 160.0, 70.0),
                    ("left", PAD_X, 200.0, 80.0),
                    ("right", PAD_X + 200.0 + COL_GAP_TB, 300.0, 80.0),
                ],
            },
            Case {
                name: "short sizes slice falls back to BOX_W x 64",
                direction: "lr",
                node_ids: vec!["a", "b"],
                edges: vec![("a", "b")],
                sizes: vec![DiagramBoxSizing {
                    width: 210.0,
                    height: 90.0,
                }],
                expected_width: PAD_X * 2.0 + 210.0 + COL_GAP_LR + BOX_W,
                expected_positions: vec![
                    ("a", PAD_X, 210.0, 90.0),
                    ("b", PAD_X + 210.0 + COL_GAP_LR, BOX_W, 64.0),
                ],
            },
            Case {
                name: "empty edges keep legacy nodes in column zero",
                direction: "lr",
                node_ids: vec!["codex", "agy"],
                edges: Vec::new(),
                sizes: vec![
                    DiagramBoxSizing {
                        width: 268.0,
                        height: 102.0,
                    },
                    DiagramBoxSizing {
                        width: 268.0,
                        height: 102.0,
                    },
                ],
                expected_width: 360.0,
                expected_positions: vec![
                    ("codex", PAD_X, 268.0, 102.0),
                    ("agy", PAD_X, 268.0, 102.0),
                ],
            },
        ];

        for case in cases {
            let diagram = ReviewDiagram {
                direction: case.direction.to_string(),
                nodes: case
                    .node_ids
                    .into_iter()
                    .map(|id| ReviewDiagramNode {
                        id: id.to_string(),
                        label: id.to_string(),
                        ..Default::default()
                    })
                    .collect(),
                edges: case
                    .edges
                    .into_iter()
                    .map(|(from, to)| ReviewDiagramEdge {
                        from: from.to_string(),
                        to: to.to_string(),
                        ..Default::default()
                    })
                    .collect(),
                ..Default::default()
            };
            let layout = build_diagram_layout_with_sizes(&diagram, &case.sizes);
            assert_eq!(layout.width, case.expected_width, "{}", case.name);
            for (id, x, w, h) in case.expected_positions {
                let b = layout
                    .nodes
                    .iter()
                    .find(|n| n.id == id)
                    .unwrap_or_else(|| panic!("{}: missing node {id}", case.name));
                assert_eq!((b.x, b.w, b.h), (x, w, h), "{} node {id}", case.name);
            }
        }
    }
}
