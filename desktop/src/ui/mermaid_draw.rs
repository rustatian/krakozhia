use gpui::{
    App, BorderStyle, Bounds, ContentMask, FillOptions, FillRule, Font, FontFeatures, FontStyle,
    FontWeight, Hsla, LineCap, LineJoin, PathBuilder, PathStyle, Pixels, Point, Rgba, SharedString,
    StrokeOptions, TextAlign, TextRun, Window, fill, point, px, quad, size,
};
use merman::DrawList;
use merman::draw_list::{
    DrawBox, DrawColor, DrawFontFamily, DrawFontStyle, DrawGenericFontFamily, DrawGroupTransform,
    DrawItem, DrawLineCap, DrawLineJoin, DrawLocalClip, DrawPaint, DrawPath, DrawPathCommand,
    DrawStroke, DrawText, DrawTextAnchor, DrawTextBaseline, DrawTextRuns, DrawTextStyle,
};

use crate::theme::MONO_FONT;

const ELLIPSE_KAPPA: f64 = 0.552_284_749_8;

#[derive(Clone, Copy)]
pub(super) struct DrawViewportSize {
    pub width: f32,
    pub height: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct DiagramBounds {
    min_x: f64,
    min_y: f64,
    max_x: f64,
    max_y: f64,
}

impl DiagramBounds {
    fn from_point(pt: [f64; 2]) -> Self {
        Self {
            min_x: pt[0],
            min_y: pt[1],
            max_x: pt[0],
            max_y: pt[1],
        }
    }

    fn include_point(&mut self, pt: [f64; 2]) {
        self.min_x = self.min_x.min(pt[0]);
        self.min_y = self.min_y.min(pt[1]);
        self.max_x = self.max_x.max(pt[0]);
        self.max_y = self.max_y.max(pt[1]);
    }

    fn union(self, other: Self) -> Self {
        Self {
            min_x: self.min_x.min(other.min_x),
            min_y: self.min_y.min(other.min_y),
            max_x: self.max_x.max(other.max_x),
            max_y: self.max_y.max(other.max_y),
        }
    }

    fn intersect(self, other: Self) -> Option<Self> {
        let min_x = self.min_x.max(other.min_x);
        let min_y = self.min_y.max(other.min_y);
        let max_x = self.max_x.min(other.max_x);
        let max_y = self.max_y.min(other.max_y);
        (max_x > min_x && max_y > min_y).then_some(Self {
            min_x,
            min_y,
            max_x,
            max_y,
        })
    }

    fn expand(self, outset: f64) -> Self {
        Self {
            min_x: self.min_x - outset,
            min_y: self.min_y - outset,
            max_x: self.max_x + outset,
            max_y: self.max_y + outset,
        }
    }

    fn from_draw_box(b: DrawBox, transform: Option<DrawGroupTransform>) -> Self {
        let corners = [
            apply_transform([b.x, b.y], transform),
            apply_transform([b.x + b.width, b.y], transform),
            apply_transform([b.x + b.width, b.y + b.height], transform),
            apply_transform([b.x, b.y + b.height], transform),
        ];
        let mut bounds = Self::from_point(corners[0]);
        for corner in &corners[1..] {
            bounds.include_point(*corner);
        }
        bounds
    }

    fn to_window_bounds(self, ctx: &DrawContext) -> Bounds<Pixels> {
        let ox = f64::from(f32::from(ctx.origin.x));
        let oy = f64::from(f32::from(ctx.origin.y));
        let min_x = (ox + (self.min_x - ctx.vb_x)).floor() as f32;
        let min_y = (oy + (self.min_y - ctx.vb_y)).floor() as f32;
        let max_x = (ox + (self.max_x - ctx.vb_x)).ceil() as f32;
        let max_y = (oy + (self.max_y - ctx.vb_y)).ceil() as f32;
        Bounds::new(
            point(px(min_x), px(min_y)),
            size(px((max_x - min_x).max(0.0)), px((max_y - min_y).max(0.0))),
        )
    }
}

/// DrawList paired with precomputed conservative per-group bounds for viewport culling.
pub(super) struct PreparedDrawList {
    draw_list: DrawList,
    size: DrawViewportSize,
    group_bounds: Vec<Option<DiagramBounds>>,
}

impl PreparedDrawList {
    pub(super) fn new(draw_list: DrawList) -> Self {
        let size = draw_list_size(&draw_list);
        let group_bounds = draw_list
            .groups()
            .iter()
            .map(compute_group_bounds)
            .collect();
        Self {
            draw_list,
            size,
            group_bounds,
        }
    }

    #[cfg(test)]
    pub(super) fn draw_list(&self) -> &DrawList {
        &self.draw_list
    }

    pub(super) fn size(&self) -> DrawViewportSize {
        self.size
    }
}

fn union_bounds(acc: Option<DiagramBounds>, next: Option<DiagramBounds>) -> Option<DiagramBounds> {
    match (acc, next) {
        (Some(a), Some(b)) => Some(a.union(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

fn visible_stroke(paint: DrawPaint) -> Option<DrawStroke> {
    paint.stroke.filter(|s| s.width > 0.0)
}

fn stroke_outset(paint: DrawPaint) -> f64 {
    match visible_stroke(paint) {
        Some(stroke) => {
            let w = stroke.width.max(0.5);
            match stroke.line_join {
                DrawLineJoin::Miter => w * 2.0,
                DrawLineJoin::Round | DrawLineJoin::Bevel => w,
            }
        }
        None => 0.0,
    }
}

struct ArcBoundsSpec {
    start: [f64; 2],
    end: [f64; 2],
    radii: [f64; 2],
    x_axis_rotation_deg: f64,
    large_arc: bool,
    clockwise: bool,
    transform: Option<DrawGroupTransform>,
}

fn include_arc_bounds(bounds: &mut DiagramBounds, spec: ArcBoundsSpec) {
    bounds.include_point(apply_transform(spec.end, spec.transform));
    if spec.start == spec.end {
        return;
    }
    let mut rx = spec.radii[0].abs();
    let mut ry = spec.radii[1].abs();
    if rx <= 1e-9 || ry <= 1e-9 {
        return;
    }
    let phi = spec.x_axis_rotation_deg.to_radians();
    let cos_p = phi.cos();
    let sin_p = phi.sin();
    let dx = (spec.start[0] - spec.end[0]) * 0.5;
    let dy = (spec.start[1] - spec.end[1]) * 0.5;
    let x1p = cos_p * dx + sin_p * dy;
    let y1p = -sin_p * dx + cos_p * dy;
    let lambda = (x1p * x1p) / (rx * rx) + (y1p * y1p) / (ry * ry);
    if lambda > 1.0 {
        let scale = lambda.sqrt();
        rx *= scale;
        ry *= scale;
    }
    let rx2 = rx * rx;
    let ry2 = ry * ry;
    let x1p2 = x1p * x1p;
    let y1p2 = y1p * y1p;
    let num = (rx2 * ry2 - rx2 * y1p2 - ry2 * x1p2).max(0.0);
    let den = (rx2 * y1p2 + ry2 * x1p2).max(1e-18);
    let sign = if spec.large_arc == spec.clockwise {
        -1.0
    } else {
        1.0
    };
    let coef = sign * (num / den).sqrt();
    let cxp = coef * (rx * y1p / ry);
    let cyp = coef * (-ry * x1p / rx);
    let cx = cos_p * cxp - sin_p * cyp + (spec.start[0] + spec.end[0]) * 0.5;
    let cy = sin_p * cxp + cos_p * cyp + (spec.start[1] + spec.end[1]) * 0.5;
    let r_max = rx.max(ry);
    let arc_box = DiagramBounds::from_draw_box(
        DrawBox {
            x: cx - r_max,
            y: cy - r_max,
            width: r_max * 2.0,
            height: r_max * 2.0,
        },
        spec.transform,
    );
    *bounds = bounds.union(arc_box);
}

fn include_transformed_point(
    bounds: &mut Option<DiagramBounds>,
    pt: [f64; 2],
    transform: Option<DrawGroupTransform>,
) {
    let mapped = apply_transform(pt, transform);
    *bounds = Some(match *bounds {
        Some(mut acc) => {
            acc.include_point(mapped);
            acc
        }
        None => DiagramBounds::from_point(mapped),
    });
}

fn compute_path_bounds(
    draw_path: &DrawPath,
    transform: Option<DrawGroupTransform>,
) -> Option<DiagramBounds> {
    if draw_path.commands.is_empty()
        || (draw_path.paint.fill.is_none() && visible_stroke(draw_path.paint).is_none())
    {
        return None;
    }
    let mut bounds: Option<DiagramBounds> = None;
    let mut cur: Option<[f64; 2]> = None;
    let mut subpath_start: Option<[f64; 2]> = None;
    for cmd in &draw_path.commands {
        match *cmd {
            DrawPathCommand::MoveTo { end } => {
                include_transformed_point(&mut bounds, end, transform);
                cur = Some(end);
                subpath_start = Some(end);
            }
            DrawPathCommand::LineTo { end } => {
                include_transformed_point(&mut bounds, end, transform);
                cur = Some(end);
                if subpath_start.is_none() {
                    subpath_start = Some(end);
                }
            }
            DrawPathCommand::QuadTo { control, end } => {
                if cur.is_some() {
                    include_transformed_point(&mut bounds, control, transform);
                    include_transformed_point(&mut bounds, end, transform);
                    cur = Some(end);
                }
            }
            DrawPathCommand::CubicTo {
                control1,
                control2,
                end,
            } => {
                if cur.is_some() {
                    include_transformed_point(&mut bounds, control1, transform);
                    include_transformed_point(&mut bounds, control2, transform);
                    include_transformed_point(&mut bounds, end, transform);
                    cur = Some(end);
                }
            }
            DrawPathCommand::ArcTo {
                radii,
                x_axis_rotation_deg,
                large_arc,
                clockwise,
                end,
            } => {
                if let Some(start) = cur {
                    let mut acc = bounds.unwrap_or_else(|| {
                        DiagramBounds::from_point(apply_transform(start, transform))
                    });
                    include_arc_bounds(
                        &mut acc,
                        ArcBoundsSpec {
                            start,
                            end,
                            radii,
                            x_axis_rotation_deg,
                            large_arc,
                            clockwise,
                            transform,
                        },
                    );
                    bounds = Some(acc);
                    cur = Some(end);
                }
            }
            DrawPathCommand::Close => {
                cur = subpath_start;
                subpath_start = None;
            }
        }
    }
    let mut result = bounds?.expand(stroke_outset(draw_path.paint));
    for clip in &draw_path.clips {
        let clip_bounds = match *clip {
            DrawLocalClip::Rect { bounds, .. } => DiagramBounds::from_draw_box(bounds, transform),
            DrawLocalClip::TransformedRect {
                bounds,
                transform: clip_t,
            } => DiagramBounds::from_draw_box(bounds, Some(compose_transform(transform, clip_t))),
        };
        result = result.intersect(clip_bounds)?;
    }
    Some(result)
}

fn compute_text_segment_bounds(
    text: &str,
    position: [f64; 2],
    dy: f64,
    anchor: DrawTextAnchor,
    style: &DrawTextStyle,
    transform: Option<DrawGroupTransform>,
) -> Option<DiagramBounds> {
    if text.is_empty() {
        return None;
    }
    let segments: Vec<&str> = text.split('\n').collect();
    let max_chars = segments
        .iter()
        .filter(|seg| !seg.is_empty())
        .map(|seg| seg.chars().count())
        .max()?;
    let seg_count = segments.len() as f64;
    let font_size = style.size.max(8.0);
    let width = max_chars as f64 * font_size * 1.25 + font_size;
    let line_h = font_size * 2.0;
    let anchor_pt = apply_transform([position[0], position[1] + dy], transform);
    let x = match anchor {
        DrawTextAnchor::Start => anchor_pt[0],
        DrawTextAnchor::Middle => anchor_pt[0] - width * 0.5,
        DrawTextAnchor::End => anchor_pt[0] - width,
    };
    let pad = font_size * 0.5;
    let half_h = line_h * (seg_count * 0.5 + 1.0);
    Some(DiagramBounds {
        min_x: x - pad,
        min_y: anchor_pt[1] - half_h,
        max_x: x + width + pad,
        max_y: anchor_pt[1] + half_h,
    })
}

fn compute_item_bounds(
    item: &DrawItem,
    transform: Option<DrawGroupTransform>,
) -> Option<DiagramBounds> {
    match item {
        DrawItem::Rect { bounds, paint, .. } => {
            if paint.fill.is_none() && visible_stroke(*paint).is_none() {
                return None;
            }
            Some(DiagramBounds::from_draw_box(*bounds, transform).expand(stroke_outset(*paint)))
        }
        DrawItem::Circle {
            center,
            radius,
            paint,
        } => {
            if paint.fill.is_none() && visible_stroke(*paint).is_none() {
                return None;
            }
            let r = radius.abs();
            Some(
                DiagramBounds::from_draw_box(
                    DrawBox {
                        x: center[0] - r,
                        y: center[1] - r,
                        width: r * 2.0,
                        height: r * 2.0,
                    },
                    transform,
                )
                .expand(stroke_outset(*paint)),
            )
        }
        DrawItem::Ellipse {
            center,
            radii,
            paint,
        } => {
            if paint.fill.is_none() && visible_stroke(*paint).is_none() {
                return None;
            }
            let rx = radii[0].abs();
            let ry = radii[1].abs();
            Some(
                DiagramBounds::from_draw_box(
                    DrawBox {
                        x: center[0] - rx,
                        y: center[1] - ry,
                        width: rx * 2.0,
                        height: ry * 2.0,
                    },
                    transform,
                )
                .expand(stroke_outset(*paint)),
            )
        }
        DrawItem::Polygon { points, paint } => {
            if points.len() < 2 || (paint.fill.is_none() && visible_stroke(*paint).is_none()) {
                return None;
            }
            let mut acc = DiagramBounds::from_point(apply_transform(points[0], transform));
            for &pt in &points[1..] {
                acc.include_point(apply_transform(pt, transform));
            }
            Some(acc.expand(stroke_outset(*paint)))
        }
        DrawItem::Path(draw_path) => compute_path_bounds(draw_path, transform),
        DrawItem::WindowedPath { path, .. } => compute_path_bounds(path, transform),
        DrawItem::Text(dt) => {
            let fallback = compute_text_segment_bounds(
                &dt.text,
                dt.position,
                dt.dy,
                dt.anchor,
                &dt.style,
                transform,
            );
            let reserved = dt
                .reserved_bounds
                .map(|b| DiagramBounds::from_draw_box(b, transform));
            union_bounds(fallback, reserved)
        }
        DrawItem::TextRuns(dtr) => {
            let mut acc = dtr
                .reserved_bounds
                .map(|b| DiagramBounds::from_draw_box(b, transform));
            for run in &dtr.runs {
                let seg = compute_text_segment_bounds(
                    &run.text,
                    run.position,
                    run.dy,
                    dtr.anchor,
                    &dtr.style,
                    transform,
                );
                acc = union_bounds(acc, seg);
            }
            acc
        }
    }
}

fn compute_group_bounds(group: &merman::draw_list::DrawGroup) -> Option<DiagramBounds> {
    let effects = group.effects.as_ref();
    if effects.and_then(|e| e.opacity).unwrap_or(1.0) <= 0.0 || group.items.is_empty() {
        return None;
    }
    let transform = effects.and_then(|e| e.transform);
    let mut acc: Option<DiagramBounds> = None;
    for item in &group.items {
        acc = union_bounds(acc, compute_item_bounds(item, transform));
    }
    let mut bounds = acc?;
    if let Some(clip) = effects.and_then(|e| e.clip) {
        bounds = bounds.intersect(DiagramBounds::from_draw_box(clip, transform))?;
    }
    Some(bounds)
}

/// Returns the natural logical size (`width`, `height`) of `draw_list` in GPUI pixels.
pub(super) fn draw_list_size(draw_list: &DrawList) -> DrawViewportSize {
    let vp = draw_list.viewport();
    let width = vp.view_box.width.max(vp.width).max(1.0) as f32;
    let height = vp.view_box.height.max(vp.height).max(1.0) as f32;
    DrawViewportSize { width, height }
}

struct DrawContext {
    origin: Point<Pixels>,
    vb_x: f64,
    vb_y: f64,
    sans_font: SharedString,
}

impl DrawContext {
    fn map_point(&self, pt: [f64; 2], transform: Option<DrawGroupTransform>) -> Point<Pixels> {
        let [lx, ly] = apply_transform(pt, transform);
        point(
            self.origin.x + px((lx - self.vb_x) as f32),
            self.origin.y + px((ly - self.vb_y) as f32),
        )
    }

    fn map_box(&self, b: DrawBox, transform: Option<DrawGroupTransform>) -> Bounds<Pixels> {
        let corners = [
            self.map_point([b.x, b.y], transform),
            self.map_point([b.x + b.width, b.y], transform),
            self.map_point([b.x + b.width, b.y + b.height], transform),
            self.map_point([b.x, b.y + b.height], transform),
        ];
        let mut min_x = corners[0].x;
        let mut max_x = corners[0].x;
        let mut min_y = corners[0].y;
        let mut max_y = corners[0].y;
        for c in &corners[1..] {
            min_x = min_x.min(c.x);
            max_x = max_x.max(c.x);
            min_y = min_y.min(c.y);
            max_y = max_y.max(c.y);
        }
        Bounds::new(
            point(min_x, min_y),
            size((max_x - min_x).max(px(0.)), (max_y - min_y).max(px(0.))),
        )
    }
}

fn apply_transform(pt: [f64; 2], transform: Option<DrawGroupTransform>) -> [f64; 2] {
    match transform {
        Some(t) => [
            t.translation[0] + t.columns[0][0] * pt[0] + t.columns[1][0] * pt[1],
            t.translation[1] + t.columns[0][1] * pt[0] + t.columns[1][1] * pt[1],
        ],
        None => pt,
    }
}

fn compose_transform(
    outer: Option<DrawGroupTransform>,
    inner: DrawGroupTransform,
) -> DrawGroupTransform {
    match outer {
        None => inner,
        Some(o) => DrawGroupTransform {
            columns: [
                [
                    o.columns[0][0] * inner.columns[0][0] + o.columns[1][0] * inner.columns[0][1],
                    o.columns[0][1] * inner.columns[0][0] + o.columns[1][1] * inner.columns[0][1],
                ],
                [
                    o.columns[0][0] * inner.columns[1][0] + o.columns[1][0] * inner.columns[1][1],
                    o.columns[0][1] * inner.columns[1][0] + o.columns[1][1] * inner.columns[1][1],
                ],
            ],
            translation: apply_transform(inner.translation, Some(o)),
        },
    }
}

fn is_axis_aligned_rect_transform(t: DrawGroupTransform) -> bool {
    (t.columns[0][1].abs() < 1e-6 && t.columns[1][0].abs() < 1e-6)
        || (t.columns[0][0].abs() < 1e-6 && t.columns[1][1].abs() < 1e-6)
}

fn path_clips_require_svg_fallback(
    clips: &[DrawLocalClip],
    group_transform: Option<DrawGroupTransform>,
) -> bool {
    clips.iter().any(|clip| match *clip {
        DrawLocalClip::Rect { .. } => {
            group_transform.is_some_and(|t| !is_axis_aligned_rect_transform(t))
        }
        DrawLocalClip::TransformedRect { transform, .. } => {
            !is_axis_aligned_rect_transform(compose_transform(group_transform, transform))
        }
    })
}

fn is_axis_aligned_identity(transform: Option<DrawGroupTransform>) -> bool {
    match transform {
        None => true,
        Some(t) => {
            (t.columns[0][1].abs() < 1e-6)
                && (t.columns[1][0].abs() < 1e-6)
                && ((t.columns[0][0] - 1.0).abs() < 1e-6)
                && ((t.columns[1][1] - 1.0).abs() < 1e-6)
        }
    }
}

fn to_hsla(color: DrawColor, opacity: f64) -> Hsla {
    Rgba {
        r: (color.red / 255.0).clamp(0.0, 1.0) as f32,
        g: (color.green / 255.0).clamp(0.0, 1.0) as f32,
        b: (color.blue / 255.0).clamp(0.0, 1.0) as f32,
        a: (color.alpha * opacity).clamp(0.0, 1.0) as f32,
    }
    .into()
}

fn map_line_cap(cap: DrawLineCap) -> LineCap {
    match cap {
        DrawLineCap::Butt => LineCap::Butt,
        DrawLineCap::Round => LineCap::Round,
        DrawLineCap::Square => LineCap::Square,
    }
}

fn map_line_join(join: DrawLineJoin) -> LineJoin {
    match join {
        DrawLineJoin::Miter => LineJoin::Miter,
        DrawLineJoin::Round => LineJoin::Round,
        DrawLineJoin::Bevel => LineJoin::Bevel,
    }
}

fn make_stroke_builder(stroke: DrawStroke) -> PathBuilder {
    let mut builder = PathBuilder::default().with_style(PathStyle::Stroke(StrokeOptions {
        line_width: stroke.width.max(0.25) as f32,
        line_cap: map_line_cap(stroke.line_cap),
        line_join: map_line_join(stroke.line_join),
        miter_limit: 4.0,
    }));
    if let Some([dash, gap]) = stroke.dash
        && dash > 0.0
        && gap > 0.0
    {
        builder = builder.dash_array(&[px(dash as f32), px(gap as f32)]);
    }
    builder
}

fn paint_path_commands(
    commands: &[DrawPathCommand],
    paint: DrawPaint,
    opacity: f64,
    transform: Option<DrawGroupTransform>,
    ctx: &DrawContext,
    window: &mut Window,
) {
    if commands.is_empty() {
        return;
    }
    if let Some(fill_color) = paint.fill {
        let mut builder = PathBuilder::fill().with_style(PathStyle::Fill(FillOptions {
            fill_rule: FillRule::NonZero,
        }));
        append_commands(&mut builder, commands, transform, ctx);
        if let Ok(path) = builder.build() {
            window.paint_path(path, to_hsla(fill_color, opacity));
        }
    }
    if let Some(stroke) = visible_stroke(paint) {
        let mut builder = make_stroke_builder(stroke);
        append_commands(&mut builder, commands, transform, ctx);
        if let Ok(path) = builder.build() {
            window.paint_path(path, to_hsla(stroke.color, opacity));
        }
    }
}

fn append_commands(
    builder: &mut PathBuilder,
    commands: &[DrawPathCommand],
    transform: Option<DrawGroupTransform>,
    ctx: &DrawContext,
) {
    let mut has_open = false;
    for cmd in commands {
        match *cmd {
            DrawPathCommand::MoveTo { end } => {
                builder.move_to(ctx.map_point(end, transform));
                has_open = true;
            }
            DrawPathCommand::LineTo { end } => {
                let p = ctx.map_point(end, transform);
                if !has_open {
                    builder.move_to(p);
                    has_open = true;
                } else {
                    builder.line_to(p);
                }
            }
            DrawPathCommand::QuadTo { control, end } => {
                if has_open {
                    // GPUI PathBuilder::curve_to expects `(to, ctrl)`.
                    builder.curve_to(
                        ctx.map_point(end, transform),
                        ctx.map_point(control, transform),
                    );
                }
            }
            DrawPathCommand::CubicTo {
                control1,
                control2,
                end,
            } => {
                if has_open {
                    // GPUI PathBuilder::cubic_bezier_to expects `(to, control_a, control_b)`.
                    builder.cubic_bezier_to(
                        ctx.map_point(end, transform),
                        ctx.map_point(control1, transform),
                        ctx.map_point(control2, transform),
                    );
                }
            }
            DrawPathCommand::ArcTo {
                radii,
                x_axis_rotation_deg,
                large_arc,
                clockwise,
                end,
            } => {
                if has_open {
                    builder.arc_to(
                        point(px(radii[0].max(0.0) as f32), px(radii[1].max(0.0) as f32)),
                        px(x_axis_rotation_deg as f32),
                        large_arc,
                        clockwise,
                        ctx.map_point(end, transform),
                    );
                }
            }
            DrawPathCommand::Close => {
                if has_open {
                    builder.close();
                    has_open = false;
                }
            }
        }
    }
}

fn rect_commands(b: DrawBox, radius: f64) -> Vec<DrawPathCommand> {
    let x0 = b.x;
    let y0 = b.y;
    let x1 = b.x + b.width;
    let y1 = b.y + b.height;
    let r = radius.max(0.0).min(b.width * 0.5).min(b.height * 0.5);
    if r <= 0.01 {
        return vec![
            DrawPathCommand::MoveTo { end: [x0, y0] },
            DrawPathCommand::LineTo { end: [x1, y0] },
            DrawPathCommand::LineTo { end: [x1, y1] },
            DrawPathCommand::LineTo { end: [x0, y1] },
            DrawPathCommand::Close,
        ];
    }
    let k = r * ELLIPSE_KAPPA;
    vec![
        DrawPathCommand::MoveTo { end: [x0 + r, y0] },
        DrawPathCommand::LineTo { end: [x1 - r, y0] },
        DrawPathCommand::CubicTo {
            control1: [x1 - r + k, y0],
            control2: [x1, y0 + r - k],
            end: [x1, y0 + r],
        },
        DrawPathCommand::LineTo { end: [x1, y1 - r] },
        DrawPathCommand::CubicTo {
            control1: [x1, y1 - r + k],
            control2: [x1 - r + k, y1],
            end: [x1 - r, y1],
        },
        DrawPathCommand::LineTo { end: [x0 + r, y1] },
        DrawPathCommand::CubicTo {
            control1: [x0 + r - k, y1],
            control2: [x0, y1 - r + k],
            end: [x0, y1 - r],
        },
        DrawPathCommand::LineTo { end: [x0, y0 + r] },
        DrawPathCommand::CubicTo {
            control1: [x0, y0 + r - k],
            control2: [x0 + r - k, y0],
            end: [x0 + r, y0],
        },
        DrawPathCommand::Close,
    ]
}

fn ellipse_commands(center: [f64; 2], radii: [f64; 2]) -> Vec<DrawPathCommand> {
    let [cx, cy] = center;
    let rx = radii[0].max(0.0);
    let ry = radii[1].max(0.0);
    let kx = rx * ELLIPSE_KAPPA;
    let ky = ry * ELLIPSE_KAPPA;
    vec![
        DrawPathCommand::MoveTo { end: [cx + rx, cy] },
        DrawPathCommand::CubicTo {
            control1: [cx + rx, cy + ky],
            control2: [cx + kx, cy + ry],
            end: [cx, cy + ry],
        },
        DrawPathCommand::CubicTo {
            control1: [cx - kx, cy + ry],
            control2: [cx - rx, cy + ky],
            end: [cx - rx, cy],
        },
        DrawPathCommand::CubicTo {
            control1: [cx - rx, cy - ky],
            control2: [cx - kx, cy - ry],
            end: [cx, cy - ry],
        },
        DrawPathCommand::CubicTo {
            control1: [cx + kx, cy - ry],
            control2: [cx + rx, cy - ky],
            end: [cx + rx, cy],
        },
        DrawPathCommand::Close,
    ]
}

fn paint_rect(
    bounds: DrawBox,
    radius: f64,
    paint: DrawPaint,
    opacity: f64,
    transform: Option<DrawGroupTransform>,
    ctx: &DrawContext,
    window: &mut Window,
) {
    let stroke = visible_stroke(paint);
    let has_dash = stroke.is_some_and(|s| s.dash.is_some());
    if !has_dash && is_axis_aligned_identity(transform) {
        let mapped = ctx.map_box(bounds, transform);
        let r = px(radius.max(0.0) as f32);
        let bg = paint
            .fill
            .map_or_else(gpui::transparent_black, |c| to_hsla(c, opacity));
        if let Some(stroke) = stroke {
            window.paint_quad(quad(
                mapped,
                r,
                bg,
                px(stroke.width.max(0.5) as f32),
                to_hsla(stroke.color, opacity),
                BorderStyle::Solid,
            ));
        } else if paint.fill.is_some() {
            window.paint_quad(fill(mapped, bg).corner_radii(r));
        }
        return;
    }
    paint_path_commands(
        &rect_commands(bounds, radius),
        paint,
        opacity,
        transform,
        ctx,
        window,
    );
}

fn paint_polygon(
    points: &[[f64; 2]],
    paint: DrawPaint,
    opacity: f64,
    transform: Option<DrawGroupTransform>,
    ctx: &DrawContext,
    window: &mut Window,
) {
    if points.len() < 2 {
        return;
    }
    let mapped: Vec<Point<Pixels>> = points
        .iter()
        .map(|&pt| ctx.map_point(pt, transform))
        .collect();
    if let Some(fill_color) = paint.fill {
        let mut builder = PathBuilder::fill().with_style(PathStyle::Fill(FillOptions {
            fill_rule: FillRule::NonZero,
        }));
        builder.add_polygon(&mapped, true);
        if let Ok(path) = builder.build() {
            window.paint_path(path, to_hsla(fill_color, opacity));
        }
    }
    if let Some(stroke) = visible_stroke(paint) {
        let mut builder = make_stroke_builder(stroke);
        builder.add_polygon(&mapped, true);
        if let Ok(path) = builder.build() {
            window.paint_path(path, to_hsla(stroke.color, opacity));
        }
    }
}

fn resolve_font(style: &DrawTextStyle, sans_font: &SharedString) -> Font {
    let uses_mono = style.families.iter().any(|fam| match fam {
        DrawFontFamily::Generic(DrawGenericFontFamily::Monospace) => true,
        DrawFontFamily::Named(name) => {
            let lower = name.to_ascii_lowercase();
            lower.contains("mono")
                || lower.contains("code")
                || lower.contains("consolas")
                || lower.contains("courier")
                || lower.contains("menlo")
        }
        _ => false,
    });
    let family = if uses_mono {
        SharedString::from(MONO_FONT)
    } else {
        sans_font.clone()
    };
    let weight = FontWeight(style.weight.unwrap_or(400).clamp(100, 900) as f32);
    let font_style = match style.style {
        DrawFontStyle::Normal => FontStyle::Normal,
        DrawFontStyle::Italic => FontStyle::Italic,
        DrawFontStyle::Oblique => FontStyle::Oblique,
    };
    Font {
        family,
        features: FontFeatures::default(),
        fallbacks: None,
        weight,
        style: font_style,
    }
}

struct TextLinePlacement<'a> {
    position: [f64; 2],
    dy: f64,
    anchor: DrawTextAnchor,
    baseline: DrawTextBaseline,
    style: &'a DrawTextStyle,
    opacity: f64,
    transform: Option<DrawGroupTransform>,
}

fn paint_single_text_line(
    text: &str,
    placement: TextLinePlacement<'_>,
    ctx: &DrawContext,
    window: &mut Window,
    cx: &mut App,
) {
    if text.is_empty() {
        return;
    }
    let font = resolve_font(placement.style, &ctx.sans_font);
    let font_size = px(placement.style.size.max(8.0) as f32);
    let color = to_hsla(placement.style.fill, placement.opacity);
    let anchor_pt = ctx.map_point(
        [placement.position[0], placement.position[1] + placement.dy],
        placement.transform,
    );

    // GPUI `shape_line` panics on embedded newlines, so split multi-line labels explicitly.
    let segments: Vec<&str> = text.split('\n').collect();
    let seg_count = segments.len();
    for (idx, seg) in segments.into_iter().enumerate() {
        if seg.is_empty() {
            continue;
        }
        let run = TextRun {
            len: seg.len(),
            font: font.clone(),
            color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let shaped = window.text_system().shape_line(
            SharedString::from(seg.to_string()),
            font_size,
            &[run],
            None,
        );
        let line_h = shaped.ascent + shaped.descent;
        let x = match placement.anchor {
            DrawTextAnchor::Start => anchor_pt.x,
            DrawTextAnchor::Middle => anchor_pt.x - shaped.width() * 0.5,
            DrawTextAnchor::End => anchor_pt.x - shaped.width(),
        };
        let base_y = match placement.baseline {
            DrawTextBaseline::Alphabetic => anchor_pt.y - shaped.ascent,
            DrawTextBaseline::Central | DrawTextBaseline::Middle => anchor_pt.y - line_h * 0.5,
        };
        let offset_y = if seg_count > 1 {
            line_h * (idx as f32 - (seg_count - 1) as f32 * 0.5)
        } else {
            px(0.)
        };
        let _ = shaped.paint(
            point(x, base_y + offset_y),
            line_h,
            TextAlign::Left,
            None,
            window,
            cx,
        );
    }
}

fn paint_draw_text(
    dt: &DrawText,
    opacity: f64,
    transform: Option<DrawGroupTransform>,
    ctx: &DrawContext,
    window: &mut Window,
    cx: &mut App,
) {
    paint_single_text_line(
        &dt.text,
        TextLinePlacement {
            position: dt.position,
            dy: dt.dy,
            anchor: dt.anchor,
            baseline: dt.baseline,
            style: &dt.style,
            opacity,
            transform,
        },
        ctx,
        window,
        cx,
    );
}

fn paint_draw_text_runs(
    dtr: &DrawTextRuns,
    opacity: f64,
    transform: Option<DrawGroupTransform>,
    ctx: &DrawContext,
    window: &mut Window,
    cx: &mut App,
) {
    for run in &dtr.runs {
        paint_single_text_line(
            &run.text,
            TextLinePlacement {
                position: run.position,
                dy: run.dy,
                anchor: dtr.anchor,
                baseline: dtr.baseline,
                style: &dtr.style,
                opacity,
                transform,
            },
            ctx,
            window,
            cx,
        );
    }
}

/// Returns true when `draw_list` uses transforms or cutout windows that require SVG rendering.
pub(super) fn draw_list_requires_svg_fallback(draw_list: &DrawList) -> bool {
    for group in draw_list.groups() {
        let group_transform = group.effects.as_ref().and_then(|e| e.transform);
        if group.effects.as_ref().and_then(|e| e.clip).is_some()
            && group_transform.is_some_and(|t| !is_axis_aligned_rect_transform(t))
        {
            return true;
        }
        let non_identity = !is_axis_aligned_identity(group_transform);
        for item in &group.items {
            match item {
                DrawItem::WindowedPath { path, window } => {
                    if !window.cutouts.is_empty() || !window.circle_cutouts.is_empty() {
                        return true;
                    }
                    if path_clips_require_svg_fallback(&path.clips, group_transform) {
                        return true;
                    }
                    if non_identity
                        && (visible_stroke(path.paint).is_some()
                            || path
                                .commands
                                .iter()
                                .any(|cmd| matches!(cmd, DrawPathCommand::ArcTo { .. })))
                    {
                        return true;
                    }
                }
                DrawItem::Text(_) | DrawItem::TextRuns(_) if non_identity => return true,
                DrawItem::TextRuns(dtr) if dtr.text_length.is_some() => return true,
                DrawItem::Rect { paint, .. }
                | DrawItem::Circle { paint, .. }
                | DrawItem::Ellipse { paint, .. }
                | DrawItem::Polygon { paint, .. }
                    if non_identity && visible_stroke(*paint).is_some() =>
                {
                    return true;
                }
                DrawItem::Path(path) => {
                    if path_clips_require_svg_fallback(&path.clips, group_transform) {
                        return true;
                    }
                    if non_identity
                        && (visible_stroke(path.paint).is_some()
                            || path
                                .commands
                                .iter()
                                .any(|cmd| matches!(cmd, DrawPathCommand::ArcTo { .. })))
                    {
                        return true;
                    }
                }
                _ => {}
            }
        }
    }
    false
}

fn paint_draw_path_with_clips(
    draw_path: &DrawPath,
    opacity: f64,
    transform: Option<DrawGroupTransform>,
    ctx: &DrawContext,
    window: &mut Window,
) {
    let mut mask_bounds: Option<Bounds<Pixels>> = None;
    for clip in &draw_path.clips {
        let mapped = match *clip {
            DrawLocalClip::Rect { bounds, .. } => ctx.map_box(bounds, transform),
            DrawLocalClip::TransformedRect {
                bounds,
                transform: clip_t,
            } => ctx.map_box(bounds, Some(compose_transform(transform, clip_t))),
        };
        mask_bounds = Some(match mask_bounds {
            Some(acc) => acc.intersect(&mapped),
            None => mapped,
        });
    }
    if mask_bounds.is_some_and(|b| b.size.width <= px(0.) || b.size.height <= px(0.)) {
        return;
    }
    let mask = mask_bounds.map(|bounds| ContentMask { bounds });
    window.with_content_mask(mask, |window| {
        paint_path_commands(
            &draw_path.commands,
            draw_path.paint,
            opacity,
            transform,
            ctx,
            window,
        );
    });
}

fn paint_item(
    item: &DrawItem,
    opacity: f64,
    transform: Option<DrawGroupTransform>,
    ctx: &DrawContext,
    window: &mut Window,
    cx: &mut App,
) {
    match item {
        DrawItem::Rect {
            bounds,
            radius,
            paint,
        } => paint_rect(*bounds, *radius, *paint, opacity, transform, ctx, window),
        DrawItem::Circle {
            center,
            radius,
            paint,
        } => paint_path_commands(
            &ellipse_commands(*center, [*radius, *radius]),
            *paint,
            opacity,
            transform,
            ctx,
            window,
        ),
        DrawItem::Ellipse {
            center,
            radii,
            paint,
        } => paint_path_commands(
            &ellipse_commands(*center, *radii),
            *paint,
            opacity,
            transform,
            ctx,
            window,
        ),
        DrawItem::Polygon { points, paint } => {
            paint_polygon(points, *paint, opacity, transform, ctx, window)
        }
        DrawItem::Path(draw_path) => {
            paint_draw_path_with_clips(draw_path, opacity, transform, ctx, window)
        }
        DrawItem::WindowedPath { path, .. } => {
            paint_draw_path_with_clips(path, opacity, transform, ctx, window)
        }
        DrawItem::Text(dt) => paint_draw_text(dt, opacity, transform, ctx, window, cx),
        DrawItem::TextRuns(dtr) => paint_draw_text_runs(dtr, opacity, transform, ctx, window, cx),
    }
}

/// Paints a prepared `merman` `DrawList` natively using GPUI quads, vector paths, and shaped text.
pub(super) fn paint_draw_list(
    bounds: Bounds<Pixels>,
    prepared: &PreparedDrawList,
    window: &mut Window,
    cx: &mut App,
) {
    let window_mask = window.content_mask().bounds;
    if bounds.intersect(&window_mask).is_empty() {
        return;
    }
    let vp = prepared.draw_list.viewport();
    let ctx = DrawContext {
        origin: bounds.origin,
        vb_x: vp.view_box.x,
        vb_y: vp.view_box.y,
        sans_font: window.text_style().font_family,
    };

    if let Some(bg) = vp.canvas
        && bg.alpha > 0.0
    {
        window.paint_quad(fill(bounds, to_hsla(bg, 1.0)));
    }

    for (group, maybe_bounds) in prepared
        .draw_list
        .groups()
        .iter()
        .zip(prepared.group_bounds.iter())
    {
        let Some(group_bounds) = maybe_bounds else {
            continue;
        };
        if group_bounds
            .to_window_bounds(&ctx)
            .intersect(&window_mask)
            .is_empty()
        {
            continue;
        }
        let effects = group.effects.as_ref();
        let opacity = effects.and_then(|e| e.opacity).unwrap_or(1.0);
        let transform = effects.and_then(|e| e.transform);
        let group_mask = effects.and_then(|e| e.clip).map(|clip_box| ContentMask {
            bounds: ctx.map_box(clip_box, transform),
        });
        window.with_content_mask(group_mask, |window| {
            for item in &group.items {
                paint_item(item, opacity, transform, &ctx, window, cx);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use merman::draw_list::{DrawGroup, DrawGroupEffects, DrawRole, DrawTextRun};

    fn test_stroke(width: f64, line_join: DrawLineJoin) -> DrawStroke {
        DrawStroke {
            color: DrawColor {
                red: 255.0,
                green: 0.0,
                blue: 0.0,
                alpha: 1.0,
            },
            width,
            dash: None,
            line_cap: DrawLineCap::Butt,
            line_join,
        }
    }

    fn test_text_style(size: f64) -> DrawTextStyle {
        DrawTextStyle {
            families: Vec::new(),
            size,
            weight: None,
            style: DrawFontStyle::Normal,
            fill: DrawColor {
                red: 0.0,
                green: 0.0,
                blue: 0.0,
                alpha: 1.0,
            },
        }
    }

    fn test_fill() -> DrawColor {
        DrawColor {
            red: 0.0,
            green: 128.0,
            blue: 255.0,
            alpha: 1.0,
        }
    }

    #[test]
    fn visible_stroke_rejects_zero_negative_and_nan_widths() {
        let base = DrawPaint {
            fill: Some(test_fill()),
            stroke: None,
        };
        assert!(visible_stroke(base).is_none());
        for width in [0.0, -0.0, -1.0, f64::NAN] {
            let paint = DrawPaint {
                fill: Some(test_fill()),
                stroke: Some(test_stroke(width, DrawLineJoin::Miter)),
            };
            assert!(
                visible_stroke(paint).is_none(),
                "expected width {width:?} to be hidden"
            );
            assert_eq!(stroke_outset(paint), 0.0);
        }
        let positive = DrawPaint {
            fill: Some(test_fill()),
            stroke: Some(test_stroke(0.5, DrawLineJoin::Round)),
        };
        assert_eq!(visible_stroke(positive).map(|s| s.width), Some(0.5));
    }

    #[test]
    fn group_bounds_cover_arc_text_clips_miter_and_opacity() {
        // Opacity <= 0.0 skips the group.
        let hidden = DrawGroup {
            id: Some("hidden".into()),
            role: DrawRole::Node,
            interaction: None,
            effects: Some(DrawGroupEffects {
                opacity: Some(0.0),
                clip: None,
                transform: None,
            }),
            items: vec![DrawItem::Rect {
                bounds: DrawBox {
                    x: 0.0,
                    y: 0.0,
                    width: 40.0,
                    height: 20.0,
                },
                radius: 0.0,
                paint: DrawPaint {
                    fill: Some(test_fill()),
                    stroke: None,
                },
            }],
        };
        assert!(compute_group_bounds(&hidden).is_none());

        // Miter stroke expands bounds by 2 * width.
        let stroked = DrawGroup {
            id: Some("miter".into()),
            role: DrawRole::Node,
            interaction: None,
            effects: None,
            items: vec![DrawItem::Rect {
                bounds: DrawBox {
                    x: 10.0,
                    y: 20.0,
                    width: 30.0,
                    height: 40.0,
                },
                radius: 0.0,
                paint: DrawPaint {
                    fill: None,
                    stroke: Some(test_stroke(3.0, DrawLineJoin::Miter)),
                },
            }],
        };
        assert_eq!(
            compute_group_bounds(&stroked),
            Some(DiagramBounds {
                min_x: 4.0,
                min_y: 14.0,
                max_x: 46.0,
                max_y: 66.0,
            })
        );

        // ArcTo extends beyond endpoints along the scaled ellipse.
        let arc = DrawItem::Path(DrawPath {
            commands: vec![
                DrawPathCommand::MoveTo { end: [0.0, 0.0] },
                DrawPathCommand::ArcTo {
                    radii: [10.0, 10.0],
                    x_axis_rotation_deg: 0.0,
                    large_arc: true,
                    clockwise: true,
                    end: [10.0, 0.0],
                },
            ],
            paint: DrawPaint {
                fill: Some(test_fill()),
                stroke: None,
            },
            clips: Vec::new(),
            start_marker: None,
            end_marker: None,
        });
        let arc_bounds = compute_item_bounds(&arc, None).expect("arc bounds");
        assert!(
            arc_bounds.min_x < 0.0
                && arc_bounds.max_x > 10.0
                && arc_bounds.min_y < -15.0
                && arc_bounds.max_y > 0.0,
            "expected arc bounds to exceed endpoints, got {arc_bounds:?}"
        );

        // Clipped path intersects transformed rect clip.
        let clipped_path = DrawItem::Path(DrawPath {
            commands: vec![
                DrawPathCommand::MoveTo { end: [0.0, 0.0] },
                DrawPathCommand::LineTo {
                    end: [200.0, 200.0],
                },
            ],
            paint: DrawPaint {
                fill: None,
                stroke: Some(test_stroke(2.0, DrawLineJoin::Round)),
            },
            clips: vec![DrawLocalClip::TransformedRect {
                bounds: DrawBox {
                    x: 10.0,
                    y: 20.0,
                    width: 30.0,
                    height: 40.0,
                },
                transform: DrawGroupTransform {
                    columns: [[1.0, 0.0], [0.0, 1.0]],
                    translation: [5.0, 5.0],
                },
            }],
            start_marker: None,
            end_marker: None,
        });
        assert_eq!(
            compute_item_bounds(&clipped_path, None),
            Some(DiagramBounds {
                min_x: 15.0,
                min_y: 25.0,
                max_x: 45.0,
                max_y: 65.0,
            })
        );

        // Group clip trims item bounds.
        let clipped_group = DrawGroup {
            id: Some("clipped".into()),
            role: DrawRole::Node,
            interaction: None,
            effects: Some(DrawGroupEffects {
                opacity: None,
                clip: Some(DrawBox {
                    x: 0.0,
                    y: 0.0,
                    width: 20.0,
                    height: 20.0,
                }),
                transform: None,
            }),
            items: vec![DrawItem::Rect {
                bounds: DrawBox {
                    x: 10.0,
                    y: 10.0,
                    width: 100.0,
                    height: 100.0,
                },
                radius: 0.0,
                paint: DrawPaint {
                    fill: Some(test_fill()),
                    stroke: None,
                },
            }],
        };
        assert_eq!(
            compute_group_bounds(&clipped_group),
            Some(DiagramBounds {
                min_x: 10.0,
                min_y: 10.0,
                max_x: 20.0,
                max_y: 20.0,
            })
        );

        // Text with reserved_bounds: None and TextRuns produce non-empty conservative bounds.
        let text = DrawItem::Text(DrawText {
            text: "Hello\nWorld".into(),
            position: [50.0, 60.0],
            dy: 0.0,
            anchor: DrawTextAnchor::Middle,
            baseline: DrawTextBaseline::Alphabetic,
            style: test_text_style(12.0),
            reserved_bounds: None,
        });
        let tb = compute_item_bounds(&text, None).expect("text fallback bounds");
        assert!(tb.min_x < 50.0 && tb.max_x > 50.0 && tb.min_y < 60.0 && tb.max_y > 60.0);

        let runs = DrawItem::TextRuns(DrawTextRuns {
            runs: vec![DrawTextRun {
                text: "Run".into(),
                position: [120.0, 40.0],
                dy: 2.0,
            }],
            anchor: DrawTextAnchor::Start,
            baseline: DrawTextBaseline::Central,
            style: test_text_style(10.0),
            text_length: None,
            reserved_bounds: None,
        });
        let rb = compute_item_bounds(&runs, None).expect("text runs bounds");
        assert!(rb.min_x <= 120.0 && rb.max_x > 120.0 && rb.min_y < 42.0 && rb.max_y > 42.0);
    }

    #[gpui::test]
    async fn paint_draw_list_culls_offscreen_groups_under_narrow_mask(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(|cx| {
            gpui_component::init(cx);
        });
        let make_rect_group = |id: &str, x: f64, y: f64| DrawGroup {
            id: Some(id.into()),
            role: DrawRole::Node,
            interaction: None,
            effects: None,
            items: vec![DrawItem::Rect {
                bounds: DrawBox {
                    x,
                    y,
                    width: 40.0,
                    height: 40.0,
                },
                radius: 0.0,
                paint: DrawPaint {
                    fill: Some(test_fill()),
                    stroke: None,
                },
            }],
        };
        let renderers = super::super::cached_mermaid_renderers(gpui_component::ThemeMode::Dark)
            .expect("renderer for culling test");
        let base_list = renderers
            .draw
            .render_draw_list_with(
                "flowchart LR\n  A[Box]",
                renderers
                    .draw
                    .default_draw_list_request()
                    .with_expand_markers(true),
                merman::OperationControl::new(),
            )
            .expect("base flowchart DrawList");
        let mut template_json = serde_json::to_value(&base_list).expect("serialize base DrawList");
        template_json["viewport"] = serde_json::json!({
            "width": 500.0,
            "height": 500.0,
            "viewBox": { "x": 0.0, "y": 0.0, "width": 500.0, "height": 500.0 }
        });
        template_json["groups"] = serde_json::json!([
            make_rect_group("near", 10.0, 10.0),
            make_rect_group("far", 300.0, 300.0)
        ]);
        let draw_list: DrawList =
            serde_json::from_value(template_json).expect("deserialize culling DrawList");
        let prepared = PreparedDrawList::new(draw_list);
        assert_eq!(prepared.group_bounds.len(), 2);

        let ctx = DrawContext {
            origin: point(px(0.), px(0.)),
            vb_x: 0.0,
            vb_y: 0.0,
            sans_font: SharedString::from("Helvetica"),
        };
        let narrow_mask = Bounds::new(point(px(0.), px(0.)), size(px(100.), px(100.)));
        assert!(
            !prepared.group_bounds[0]
                .expect("near bounds")
                .to_window_bounds(&ctx)
                .intersect(&narrow_mask)
                .is_empty()
        );
        assert!(
            prepared.group_bounds[1]
                .expect("far bounds")
                .to_window_bounds(&ctx)
                .intersect(&narrow_mask)
                .is_empty()
        );

        let (probe, visual_cx) = cx.add_window_view(move |_window, _cx| {
            struct Probe {
                prepared: PreparedDrawList,
                cull_far: bool,
            }
            impl gpui::Render for Probe {
                fn render(
                    &mut self,
                    _window: &mut Window,
                    _cx: &mut gpui::Context<Self>,
                ) -> impl gpui::IntoElement {
                    let bounds = Bounds::new(point(px(0.), px(0.)), size(px(500.), px(500.)));
                    // #1007: Narrower 350px scroll mask inside 500px canvas proves painter checks window_mask.
                    let mask = ContentMask {
                        bounds: Bounds::new(point(px(0.), px(0.)), size(px(350.), px(500.))),
                    };
                    let near = self.prepared.group_bounds[0];
                    let far = if self.cull_far {
                        Some(DiagramBounds {
                            min_x: 400.0,
                            min_y: 300.0,
                            max_x: 440.0,
                            max_y: 340.0,
                        })
                    } else {
                        self.prepared.group_bounds[1]
                    };
                    let dl = self.prepared.draw_list.clone();
                    gpui::canvas(
                        |_, _, _| (),
                        move |_, (), window, cx| {
                            let prepared = PreparedDrawList {
                                size: draw_list_size(&dl),
                                draw_list: dl,
                                group_bounds: vec![near, far],
                            };
                            window.with_content_mask(Some(mask), |window| {
                                paint_draw_list(bounds, &prepared, window, cx);
                            });
                        },
                    )
                }
            }
            Probe {
                prepared,
                cull_far: false,
            }
        });
        struct PaintedRectPresence {
            has_near: bool,
            has_far: bool,
        }
        let unculled = visual_cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let scale = window.scale_factor();
            let quads = window.painted_quads();
            PaintedRectPresence {
                has_near: quads
                    .iter()
                    .any(|q| q.bounds.origin.x < px(50.).scale(scale)),
                has_far: quads
                    .iter()
                    .any(|q| q.bounds.origin.x >= px(250.).scale(scale)),
            }
        });
        assert!(unculled.has_near, "un-culled near rect must be painted");
        assert!(unculled.has_far, "un-culled far rect must be painted");

        visual_cx.update(|window, cx| {
            probe.update(cx, |p, cx| {
                p.cull_far = true;
                cx.notify();
            });
            window.draw(cx).clear(cx);
            let scale = window.scale_factor();
            let quads = window.painted_quads();
            assert!(
                quads
                    .iter()
                    .any(|q| q.bounds.origin.x < px(50.).scale(scale)),
                "visible near rect must remain painted when far group is culled"
            );
            assert!(
                quads
                    .iter()
                    .all(|q| q.bounds.origin.x < px(250.).scale(scale)),
                "culled far group must not emit quads even inside GPUI content mask"
            );
        });
    }

    #[test]
    fn text_segment_bounds_pad_start_and_end_anchors() {
        let style = test_text_style(12.0);
        let start = compute_text_segment_bounds(
            "f",
            [100.0, 50.0],
            0.0,
            DrawTextAnchor::Start,
            &style,
            None,
        )
        .expect("start bounds");
        let end =
            compute_text_segment_bounds("j", [100.0, 50.0], 0.0, DrawTextAnchor::End, &style, None)
                .expect("end bounds");
        assert!(
            start.min_x < 100.0,
            "Start-anchored text must pad min_x before anchor ({start:?})"
        );
        assert!(
            end.max_x > 100.0,
            "End-anchored text must pad max_x past anchor ({end:?})"
        );
    }
}
