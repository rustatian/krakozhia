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
    if let Some(stroke) = paint.stroke {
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
    let has_dash = paint.stroke.is_some_and(|s| s.dash.is_some());
    if !has_dash && is_axis_aligned_identity(transform) {
        let mapped = ctx.map_box(bounds, transform);
        let r = px(radius.max(0.0) as f32);
        let bg = paint
            .fill
            .map_or_else(gpui::transparent_black, |c| to_hsla(c, opacity));
        if let Some(stroke) = paint.stroke {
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
    if let Some(stroke) = paint.stroke {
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
                        && (path.paint.stroke.is_some()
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
                    if non_identity && paint.stroke.is_some() =>
                {
                    return true;
                }
                DrawItem::Path(path) => {
                    if path_clips_require_svg_fallback(&path.clips, group_transform) {
                        return true;
                    }
                    if non_identity
                        && (path.paint.stroke.is_some()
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

/// Paints a `merman` `DrawList` natively using GPUI quads, vector paths, and shaped text.
pub(super) fn paint_draw_list(
    bounds: Bounds<Pixels>,
    draw_list: &DrawList,
    window: &mut Window,
    cx: &mut App,
) {
    if bounds.intersect(&window.content_mask().bounds).is_empty() {
        return;
    }
    let vp = draw_list.viewport();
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

    for group in draw_list.groups() {
        let effects = group.effects.as_ref();
        let opacity = effects.and_then(|e| e.opacity).unwrap_or(1.0);
        if opacity <= 0.0 {
            continue;
        }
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
