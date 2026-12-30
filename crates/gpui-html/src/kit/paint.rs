//! Prepare Kit primitives for one clipped, immutable scene. Device scale is
//! applied by GPUI, never by our CSS-to-logical coordinate transform.
use super::{
    images::{Images, scale_alpha, texture_alpha},
    selection::Lines,
};
use gpui_html_protocol::{
    BorderLineStyle, DrawOp, HtmlTheme, ImageFit, PathCmd, Rect, SceneSnapshot, Viewport,
};
use gpui_kit::*;
use std::{cell::OnceCell, collections::HashSet, ops::Range, rc::Rc, sync::Arc};

#[derive(Clone, Copy, PartialEq)]
pub(crate) struct Transform([f32; 6]);

impl Transform {
    pub fn for_view(bounds: Bounds<Pixels>, v: Viewport) -> Self {
        Self([
            v.zoom,
            0.,
            0.,
            v.zoom,
            f32::from(bounds.left()) - v.scroll_x * v.zoom,
            f32::from(bounds.top()) - v.scroll_y * v.zoom,
        ])
    }

    fn then_local(self, [a, b, c, d, e, f]: [f32; 6]) -> Self {
        let [m, n, p, q, x, y] = self.0;
        Self([
            m * a + p * b,
            n * a + q * b,
            m * c + p * d,
            n * c + q * d,
            m * e + p * f + x,
            n * e + q * f + y,
        ])
    }

    fn map(self, x: f32, y: f32) -> Point<Pixels> {
        let [a, b, c, d, e, f] = self.0;
        point(px(a * x + c * y + e), px(b * x + d * y + f))
    }

    pub fn inverse(self, pos: Point<Pixels>) -> (f32, f32) {
        let [a, b, c, d, e, f] = self.0;
        let (x, y) = (f32::from(pos.x) - e, f32::from(pos.y) - f);
        let det = a * d - b * c;
        ((d * x - c * y) / det, (a * y - b * x) / det)
    }

    pub fn bounds(self, r: Rect) -> Bounds<Pixels> {
        if !r.valid() {
            return Bounds::default();
        }
        let [a, b, c, d, _, _] = self.0;
        let p = self.map(r.x, r.y);
        let dx = point(px(a * r.width), px(b * r.width));
        let dy = point(px(c * r.height), px(d * r.height));
        let lo = p + point(
            dx.x.min(px(0.)) + dy.x.min(px(0.)),
            dx.y.min(px(0.)) + dy.y.min(px(0.)),
        );
        Bounds::new(lo, size(dx.x.abs() + dy.x.abs(), dx.y.abs() + dy.y.abs()))
    }
}

fn corners(radii: [f32; 4], scale: f32, quad_size: Size<Pixels>) -> Corners<Pixels> {
    Corners {
        top_left: px(scale * radii[0]),
        top_right: px(scale * radii[1]),
        bottom_right: px(scale * radii[2]),
        bottom_left: px(scale * radii[3]),
    }
    .clamp_radii_for_quad_size(quad_size)
}

fn fill_quad(bounds: Bounds<Pixels>, color: u32, corner_radii: Corners<Pixels>) -> PaintQuad {
    let fill_hsla: Hsla = rgba(color).into();
    // Match GPUI Style::paint: transparent border carries the same RGB as the fill
    // to prevent dark antialiased fringes on rounded corners.
    let mut border_color = fill_hsla;
    border_color.a = 0.;
    quad(
        bounds,
        corner_radii,
        fill_hsla,
        Edges::default(),
        border_color,
        BorderStyle::Solid,
    )
}

fn border_quad(
    bounds: Bounds<Pixels>,
    color: u32,
    widths: Edges<Pixels>,
    corner_radii: Corners<Pixels>,
    border_style: BorderStyle,
) -> PaintQuad {
    let border_hsla: Hsla = rgba(color).into();
    // Transparent background carries border RGB so inner antialiased pixels stay halo-free.
    let mut bg = border_hsla;
    bg.a = 0.;
    quad(bounds, corner_radii, bg, widths, border_hsla, border_style)
}

/// Compensate for GPUI's non-square linear-gradient aspect scaling so diagonal
/// CSS gradients keep their exact W3C angle on wide or tall rectangles.
fn gpui_gradient_angle(css_angle_deg: f32, quad_size: Size<Pixels>) -> f32 {
    let w = f32::from(quad_size.width);
    let h = f32::from(quad_size.height);
    if w <= 0. || h <= 0. || (w - h).abs() < 0.5 {
        return css_angle_deg.rem_euclid(360.);
    }
    let rad = css_angle_deg.to_radians();
    let sin_a = rad.sin();
    let cos_a = rad.cos();
    if sin_a.abs() < 1e-4 || cos_a.abs() < 1e-4 {
        return css_angle_deg.rem_euclid(360.);
    }
    // CSS direction is (sin a, -cos a). Pre-scaling x by h and y by w cancels
    // GPUI's shader aspect compression on either wide (w > h) or tall (h > w) quads.
    let pre_x = sin_a * h;
    let pre_y = -cos_a * w;
    pre_x.atan2(-pre_y).to_degrees().rem_euclid(360.)
}

fn rounded_rect_polygon(bounds: Bounds<Pixels>, cr: Corners<Pixels>) -> Vec<(f32, f32)> {
    let x0 = f32::from(bounds.left());
    let y0 = f32::from(bounds.top());
    let x1 = f32::from(bounds.right());
    let y1 = f32::from(bounds.bottom());
    let rtl = f32::from(cr.top_left);
    let rtr = f32::from(cr.top_right);
    let rbr = f32::from(cr.bottom_right);
    let rbl = f32::from(cr.bottom_left);
    let mut pts = Vec::with_capacity(32);
    let mut arc = |cx: f32, cy: f32, r: f32, start: f32, end: f32| {
        if r <= 0.25 {
            pts.push((cx, cy));
            return;
        }
        let segs = 6usize;
        for i in 0..=segs {
            let a = start + (end - start) * (i as f32 / segs as f32);
            pts.push((cx + r * a.cos(), cy + r * a.sin()));
        }
    };
    use std::f32::consts::{FRAC_PI_2, PI};
    arc(x0 + rtl, y0 + rtl, rtl, PI, PI + FRAC_PI_2);
    arc(x1 - rtr, y0 + rtr, rtr, -FRAC_PI_2, 0.0);
    arc(x1 - rbr, y1 - rbr, rbr, 0.0, FRAC_PI_2);
    arc(x0 + rbl, y1 - rbl, rbl, FRAC_PI_2, PI);
    pts
}

fn clip_polygon_half_plane(
    poly: &[(f32, f32)],
    cx: f32,
    cy: f32,
    ux: f32,
    uy: f32,
    threshold: f32,
    keep_greater: bool,
) -> Vec<(f32, f32)> {
    if poly.is_empty() {
        return Vec::new();
    }
    let eval = |(x, y): (f32, f32)| -> f32 {
        let proj = (x - cx) * ux + (y - cy) * uy;
        if keep_greater {
            proj - threshold
        } else {
            threshold - proj
        }
    };
    let mut out = Vec::with_capacity(poly.len() + 2);
    let mut prev = *poly.last().unwrap();
    let mut prev_d = eval(prev);
    for &curr in poly {
        let curr_d = eval(curr);
        let prev_in = prev_d >= 0.;
        let curr_in = curr_d >= 0.;
        if prev_in != curr_in {
            let denom = prev_d - curr_d;
            if denom.abs() > 1e-6 {
                let t = (prev_d / denom).clamp(0., 1.);
                out.push((
                    prev.0 + (curr.0 - prev.0) * t,
                    prev.1 + (curr.1 - prev.1) * t,
                ));
            }
        }
        if curr_in {
            out.push(curr);
        }
        prev = curr;
        prev_d = curr_d;
    }
    out
}

fn sample_stop_color(stops: &[(f32, u32)], t: f32) -> u32 {
    if t <= stops[0].0 {
        return stops[0].1;
    }
    for pair in stops.windows(2) {
        let (p0, c0) = pair[0];
        let (p1, c1) = pair[1];
        if t <= p1 {
            let frac = if (p1 - p0).abs() < 1e-6 {
                1.
            } else {
                ((t - p0) / (p1 - p0)).clamp(0., 1.)
            };
            let a = c0.to_be_bytes();
            let b = c1.to_be_bytes();
            let mix = |i: usize| {
                ((a[i] as f32 * (1. - frac) + b[i] as f32 * frac).clamp(0., 255.)).round() as u8
            };
            return u32::from_be_bytes([mix(0), mix(1), mix(2), mix(3)]);
        }
    }
    stops.last().unwrap().1
}

/// Build a dotted rounded-rect (or partial-side) stroke path with round caps.
fn build_dotted_border_path(
    bounds: Bounds<Pixels>,
    widths: [f32; 4],
    radii: Corners<Pixels>,
) -> Option<Path> {
    let active: Vec<f32> = widths.iter().copied().filter(|&w| w > 0.).collect();
    if active.is_empty() {
        return None;
    }
    let w = active.iter().copied().fold(0.0_f32, f32::max).max(1.);
    let half = w * 0.5;
    let x0 = f32::from(bounds.left()) + half;
    let y0 = f32::from(bounds.top()) + half;
    let x1 = (f32::from(bounds.right()) - half).max(x0);
    let y1 = (f32::from(bounds.bottom()) - half).max(y0);

    let mut builder = PathBuilder::stroke(px(w))
        .with_style(PathStyle::Stroke(StrokeOptions {
            line_width: w,
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            miter_limit: 4.0,
        }))
        .dash_array(&[px(0.01), px((w * 2.0).max(2.5))]);

    let all_sides = widths.iter().all(|&s| s > 0.);
    if all_sides {
        let rtl = (f32::from(radii.top_left) - half).max(0.);
        let rtr = (f32::from(radii.top_right) - half).max(0.);
        let rbr = (f32::from(radii.bottom_right) - half).max(0.);
        let rbl = (f32::from(radii.bottom_left) - half).max(0.);
        // Cubic Bezier circle constant (4/3 * (sqrt(2) - 1))
        const K: f32 = 0.552_284_8;
        builder.move_to(point(px(x0 + rtl), px(y0)));
        builder.line_to(point(px(x1 - rtr), px(y0)));
        if rtr > 0. {
            builder.cubic_bezier_to(
                point(px(x1), px(y0 + rtr)),
                point(px(x1 - rtr * (1. - K)), px(y0)),
                point(px(x1), px(y0 + rtr * (1. - K))),
            );
        }
        builder.line_to(point(px(x1), px(y1 - rbr)));
        if rbr > 0. {
            builder.cubic_bezier_to(
                point(px(x1 - rbr), px(y1)),
                point(px(x1), px(y1 - rbr * (1. - K))),
                point(px(x1 - rbr * (1. - K)), px(y1)),
            );
        }
        builder.line_to(point(px(x0 + rbl), px(y1)));
        if rbl > 0. {
            builder.cubic_bezier_to(
                point(px(x0), px(y1 - rbl)),
                point(px(x0 + rbl * (1. - K)), px(y1)),
                point(px(x0), px(y1 - rbl * (1. - K))),
            );
        }
        builder.line_to(point(px(x0), px(y0 + rtl)));
        if rtl > 0. {
            builder.cubic_bezier_to(
                point(px(x0 + rtl), px(y0)),
                point(px(x0), px(y0 + rtl * (1. - K))),
                point(px(x0 + rtl * (1. - K)), px(y0)),
            );
        }
        builder.close();
    } else {
        if widths[0] > 0. {
            builder.move_to(point(px(x0), px(y0)));
            builder.line_to(point(px(x1), px(y0)));
        }
        if widths[1] > 0. {
            builder.move_to(point(px(x1), px(y0)));
            builder.line_to(point(px(x1), px(y1)));
        }
        if widths[2] > 0. {
            builder.move_to(point(px(x1), px(y1)));
            builder.line_to(point(px(x0), px(y1)));
        }
        if widths[3] > 0. {
            builder.move_to(point(px(x0), px(y1)));
            builder.line_to(point(px(x0), px(y0)));
        }
    }
    builder.build().ok()
}

fn compute_image_bounds(
    bounds: Bounds<Pixels>,
    image: &RenderImage,
    fit: ImageFit,
    position: [f32; 2],
    device_scale: f32,
) -> Bounds<Pixels> {
    let img_px = image.size(0);
    let iw = img_px.width.0 as f32;
    let ih = img_px.height.0 as f32;
    let bw = f32::from(bounds.size.width);
    let bh = f32::from(bounds.size.height);
    if iw <= 0. || ih <= 0. || bw <= 0. || bh <= 0. {
        return bounds;
    }
    let (draw_w, draw_h) = match fit {
        ImageFit::Fill => (bw, bh),
        ImageFit::Contain => {
            let s = (bw / iw).min(bh / ih);
            (iw * s, ih * s)
        }
        ImageFit::Cover => {
            let s = (bw / iw).max(bh / ih);
            (iw * s, ih * s)
        }
        ImageFit::None => {
            let inv = 1. / device_scale.max(1.);
            (iw * inv, ih * inv)
        }
        ImageFit::ScaleDown => {
            let inv = 1. / device_scale.max(1.);
            let nat_w = iw * inv;
            let nat_h = ih * inv;
            if nat_w <= bw && nat_h <= bh {
                (nat_w, nat_h)
            } else {
                let s = (bw / iw).min(bh / ih);
                (iw * s, ih * s)
            }
        }
    };
    let dx = (bw - draw_w) * position[0].clamp(0., 1.);
    let dy = (bh - draw_h) * position[1].clamp(0., 1.);
    Bounds::new(
        bounds.origin + point(px(dx), px(dy)),
        size(px(draw_w), px(draw_h)),
    )
}

struct PreparedPlaceholderText {
    line: ShapedLine,
    origin: Point<Pixels>,
    line_height: Pixels,
}

enum Primitive {
    Quad(PaintQuad),
    DropShadow(Bounds<Pixels>, Corners<Pixels>, BoxShadow),
    InsetShadow(Bounds<Pixels>, Corners<Pixels>, BoxShadow),
    Path(Path, Background),
    Text(usize),
    PlaceholderText(Box<PreparedPlaceholderText>),
    Image {
        bounds: Bounds<Pixels>,
        image_bounds: Bounds<Pixels>,
        radii: Corners<Pixels>,
        image: Arc<RenderImage>,
        fallback: Placeholder,
    },
    BrokenImage(Bounds<Pixels>, Corners<Pixels>, String, Placeholder),
}

struct PendingImage<'a> {
    item_index: usize,
    bounds: Bounds<Pixels>,
    radii: Corners<Pixels>,
    fit: ImageFit,
    position: [f32; 2],
    opacity: u8,
    data: &'a gpui_html_protocol::ImageData,
}

#[derive(Default)]
pub(crate) struct GpuiBackend {
    items: Vec<(Bounds<Pixels>, Primitive)>,
    pub lines: Rc<Lines>,
}

impl GpuiBackend {
    pub fn prepare(
        scene: &SceneSnapshot,
        transform: Transform,
        mut clip: Bounds<Pixels>,
        images: &mut Images,
        budget: usize,
        window: &mut Window,
        cx: &mut App,
    ) -> Self {
        let (mut clips, mut transforms) = (Vec::new(), Vec::new());
        let mut matrix = transform;
        let mut items = Vec::new();
        let mut lines = Lines::default();
        let mut visible = HashSet::new();
        let mut pending: Vec<PendingImage<'_>> = Vec::new();
        let device_scale = window.scale_factor();

        for op in &scene.ops {
            let scale = matrix.0[0].hypot(matrix.0[1]);
            match op {
                DrawOp::PushClip(r) => {
                    clips.push(clip);
                    clip = clip.intersect(&matrix.bounds(*r));
                }
                DrawOp::PopClip => {
                    let Some(parent) = clips.pop() else { break };
                    clip = parent;
                }
                DrawOp::PushTransform(m) => {
                    transforms.push(matrix);
                    matrix = matrix.then_local(*m);
                }
                DrawOp::PopTransform => {
                    let Some(parent) = transforms.pop() else {
                        break;
                    };
                    matrix = parent;
                }
                _ if clip.is_empty() => {}
                DrawOp::FillRect { rect, color, radii } => {
                    let bounds = matrix.bounds(*rect);
                    if !clip.intersects(&bounds) {
                        continue;
                    }
                    let cr = corners(*radii, scale, bounds.size);
                    items.push((clip, Primitive::Quad(fill_quad(bounds, *color, cr))));
                }
                DrawOp::LinearGradient {
                    rect,
                    angle,
                    stops,
                    radii,
                } => {
                    let bounds = matrix.bounds(*rect);
                    if !clip.intersects(&bounds) || stops.len() < 2 {
                        continue;
                    }
                    let cr = corners(*radii, scale, bounds.size);
                    Self::emit_linear_gradient(&mut items, clip, bounds, *angle, stops, cr);
                }
                DrawOp::Border {
                    rect,
                    color,
                    widths,
                    radii,
                    style,
                } => {
                    let bounds = matrix.bounds(*rect);
                    if !clip.intersects(&bounds) {
                        continue;
                    }
                    let cr = corners(*radii, scale, bounds.size);
                    let sw = widths.map(|w| scale * w);
                    let edges = Edges {
                        top: px(sw[0]),
                        right: px(sw[1]),
                        bottom: px(sw[2]),
                        left: px(sw[3]),
                    };
                    match style {
                        BorderLineStyle::Solid => {
                            items.push((
                                clip,
                                Primitive::Quad(border_quad(
                                    bounds,
                                    *color,
                                    edges,
                                    cr,
                                    BorderStyle::Solid,
                                )),
                            ));
                        }
                        BorderLineStyle::Dashed => {
                            items.push((
                                clip,
                                Primitive::Quad(border_quad(
                                    bounds,
                                    *color,
                                    edges,
                                    cr,
                                    BorderStyle::Dashed,
                                )),
                            ));
                        }
                        BorderLineStyle::Double => {
                            let max_w = sw.iter().copied().fold(0.0_f32, f32::max);
                            if max_w < 3.0 {
                                items.push((
                                    clip,
                                    Primitive::Quad(border_quad(
                                        bounds,
                                        *color,
                                        edges,
                                        cr,
                                        BorderStyle::Solid,
                                    )),
                                ));
                            } else {
                                let third = |w: f32| if w > 0. { (w / 3.).max(1.) } else { 0. };
                                let outer_w = Edges {
                                    top: px(third(sw[0])),
                                    right: px(third(sw[1])),
                                    bottom: px(third(sw[2])),
                                    left: px(third(sw[3])),
                                };
                                items.push((
                                    clip,
                                    Primitive::Quad(border_quad(
                                        bounds,
                                        *color,
                                        outer_w,
                                        cr,
                                        BorderStyle::Solid,
                                    )),
                                ));
                                let step = |w: f32| if w > 0. { w - third(w) } else { 0. };
                                let st = step(sw[0]);
                                let sr = step(sw[1]);
                                let sb = step(sw[2]);
                                let sl = step(sw[3]);
                                let inner_bounds = Bounds::new(
                                    bounds.origin + point(px(sl), px(st)),
                                    size(
                                        (bounds.size.width - px(sl + sr)).max(px(0.)),
                                        (bounds.size.height - px(st + sb)).max(px(0.)),
                                    ),
                                );
                                if !inner_bounds.is_empty() {
                                    let inner_cr = Corners {
                                        top_left: (cr.top_left - px(st.max(sl))).max(px(0.)),
                                        top_right: (cr.top_right - px(st.max(sr))).max(px(0.)),
                                        bottom_right: (cr.bottom_right - px(sb.max(sr)))
                                            .max(px(0.)),
                                        bottom_left: (cr.bottom_left - px(sb.max(sl))).max(px(0.)),
                                    }
                                    .clamp_radii_for_quad_size(inner_bounds.size);
                                    items.push((
                                        clip,
                                        Primitive::Quad(border_quad(
                                            inner_bounds,
                                            *color,
                                            outer_w,
                                            inner_cr,
                                            BorderStyle::Solid,
                                        )),
                                    ));
                                }
                            }
                        }
                        BorderLineStyle::Dotted => {
                            if let Some(path) = build_dotted_border_path(bounds, sw, cr) {
                                items.push((clip, Primitive::Path(path, rgba(*color).into())));
                            } else {
                                items.push((
                                    clip,
                                    Primitive::Quad(border_quad(
                                        bounds,
                                        *color,
                                        edges,
                                        cr,
                                        BorderStyle::Dashed,
                                    )),
                                ));
                            }
                        }
                    }
                }
                DrawOp::BoxShadow {
                    rect,
                    radii,
                    offset_x,
                    offset_y,
                    blur,
                    spread,
                    color,
                    inset,
                } => {
                    let bounds = matrix.bounds(*rect);
                    let reach = px(scale * (spread.max(0.) + blur * 2.0));
                    let cull_bounds = Bounds::new(
                        bounds.origin + point(px(scale * offset_x), px(scale * offset_y)),
                        bounds.size,
                    )
                    .dilate(reach);
                    if !clip.intersects(&cull_bounds) && !clip.intersects(&bounds) {
                        continue;
                    }
                    let cr = corners(*radii, scale, bounds.size);
                    // CSS blur-radius is 2 * Gaussian sigma; GPUI's shadow shader expects sigma.
                    let shadow = BoxShadow {
                        color: rgba(*color).into(),
                        offset: point(px(scale * offset_x), px(scale * offset_y)),
                        blur_radius: px(scale * blur * 0.5),
                        spread_radius: px(scale * spread),
                        inset: *inset,
                    };
                    if *inset {
                        items.push((clip, Primitive::InsetShadow(bounds, cr, shadow)));
                    } else {
                        items.push((clip, Primitive::DropShadow(bounds, cr, shadow)));
                    }
                }
                DrawOp::Path {
                    commands,
                    color,
                    stroke_width,
                    dash,
                } => {
                    if commands.is_empty() {
                        continue;
                    }
                    let mut builder = if let Some(w) = stroke_width {
                        let b = PathBuilder::stroke(px(scale * w)).with_style(PathStyle::Stroke(
                            StrokeOptions {
                                line_width: scale * w,
                                line_cap: LineCap::Round,
                                line_join: LineJoin::Round,
                                miter_limit: 4.0,
                            },
                        ));
                        if !dash.is_empty() {
                            let scaled_dash: Vec<Pixels> =
                                dash.iter().map(|&d| px((scale * d).max(0.01))).collect();
                            b.dash_array(&scaled_dash)
                        } else {
                            b
                        }
                    } else {
                        PathBuilder::fill().with_style(PathStyle::Fill(FillOptions {
                            fill_rule: FillRule::NonZero,
                        }))
                    };
                    for &cmd in commands {
                        match cmd {
                            PathCmd::MoveTo(x, y) => builder.move_to(matrix.map(x, y)),
                            PathCmd::LineTo(x, y) => builder.line_to(matrix.map(x, y)),
                            PathCmd::QuadTo(cx, cy, x, y) => {
                                builder.curve_to(matrix.map(x, y), matrix.map(cx, cy));
                            }
                            PathCmd::CubicTo(c1x, c1y, c2x, c2y, x, y) => {
                                builder.cubic_bezier_to(
                                    matrix.map(x, y),
                                    matrix.map(c1x, c1y),
                                    matrix.map(c2x, c2y),
                                );
                            }
                            PathCmd::Close => builder.close(),
                        }
                    }
                    let Ok(path) = builder.build() else {
                        continue;
                    };
                    items.push((clip, Primitive::Path(path, rgba(*color).into())));
                }
                DrawOp::TextRun(i) => {
                    let Some(run) = scene.runs.get(*i) else {
                        continue;
                    };
                    let b = matrix.bounds(run.rect);
                    if !clip.intersects(&b) {
                        continue;
                    }
                    let baseline = matrix.map(run.rect.x, run.baseline).y;
                    let Some(index) = lines.shape(run, b, baseline, scale, clip, window, cx) else {
                        continue;
                    };
                    items.push((clip, Primitive::Text(index)));
                }
                DrawOp::PlaceholderText {
                    rect,
                    baseline,
                    text,
                    family,
                    fallbacks,
                    size: font_px,
                    weight,
                    italic,
                    color,
                } => {
                    let b = matrix.bounds(*rect);
                    if !clip.intersects(&b) || text.is_empty() {
                        continue;
                    }
                    let mut text_font = font(family.clone());
                    text_font.weight = FontWeight(f32::from(*weight).clamp(1., 1000.));
                    if *italic {
                        text_font.style = FontStyle::Italic;
                    }
                    if !fallbacks.is_empty() {
                        text_font.fallbacks = Some(FontFallbacks(Arc::new(fallbacks.clone())));
                    }
                    let shaped_size = px((scale * font_px).clamp(1., 512.));
                    let run = gpui_kit::TextRun {
                        len: text.len(),
                        font: text_font,
                        color: rgba(*color).into(),
                        background_color: None,
                        underline: None,
                        strikethrough: None,
                    };
                    let line = window.text_system().shape_line(
                        text.clone().into(),
                        shaped_size,
                        &[run],
                        None,
                    );
                    let line_height = b.size.height.max(shaped_size);
                    let base_y = matrix.map(rect.x, *baseline).y;
                    let top = base_y - (line_height + line.ascent - line.descent) / 2.;
                    let text_clip = clip.intersect(&b);
                    if !text_clip.is_empty() {
                        items.push((
                            text_clip,
                            Primitive::PlaceholderText(Box::new(PreparedPlaceholderText {
                                line,
                                origin: point(b.left(), top),
                                line_height,
                            })),
                        ));
                    }
                }
                DrawOp::Image {
                    rect,
                    radii,
                    object_fit,
                    object_position,
                    src,
                    alt,
                    opacity,
                } => {
                    let opacity = texture_alpha(*opacity);
                    let b = matrix.bounds(*rect);
                    if opacity == 0 || !clip.intersects(&b) {
                        continue;
                    }
                    let cr = corners(*radii, scale, b.size);
                    if let Some(data) = scene.images.get(src) {
                        visible.insert((data.id.clone(), opacity));
                        pending.push(PendingImage {
                            item_index: items.len(),
                            bounds: b,
                            radii: cr,
                            fit: *object_fit,
                            position: *object_position,
                            opacity,
                            data,
                        });
                    }
                    items.push((
                        clip,
                        Primitive::BrokenImage(b, cr, alt.clone(), Placeholder::new(opacity)),
                    ));
                }
            }
        }

        // Retire textures before allocating a replacement on a fast scroll.
        images.retain(&visible, window);
        if images.bytes() > budget {
            images.retain(&HashSet::new(), window);
        }
        for p in pending {
            if let Some(image) = images.upload(p.data, p.opacity, budget) {
                let image_bounds =
                    compute_image_bounds(p.bounds, &image, p.fit, p.position, device_scale);
                items[p.item_index].1 = Primitive::Image {
                    bounds: p.bounds,
                    image_bounds,
                    radii: p.radii,
                    image,
                    fallback: Placeholder::new(p.opacity),
                };
            } else if let Primitive::BrokenImage(_, _, text, _) = &mut items[p.item_index].1 {
                text.insert_str(0, "图片超出限制 · ");
            }
        }
        Self {
            items,
            lines: Rc::new(lines),
        }
    }

    fn emit_linear_gradient(
        items: &mut Vec<(Bounds<Pixels>, Primitive)>,
        clip: Bounds<Pixels>,
        bounds: Bounds<Pixels>,
        angle: f32,
        stops: &[(f32, u32)],
        cr: Corners<Pixels>,
    ) {
        if stops.len() == 2 {
            let gpui_angle = gpui_gradient_angle(angle, bounds.size);
            let bg = linear_gradient(
                gpui_angle,
                linear_color_stop(rgba(stops[0].1), stops[0].0),
                linear_color_stop(rgba(stops[1].1), stops[1].0),
            );
            let mut border_color: Hsla = rgba(stops[0].1).into();
            border_color.a = 0.;
            items.push((
                clip,
                Primitive::Quad(quad(
                    bounds,
                    cr,
                    bg,
                    Edges::default(),
                    border_color,
                    BorderStyle::Solid,
                )),
            ));
            return;
        }

        // Multi-stop axis-aligned gradients: render each consecutive stop interval as a
        // seamless native GPU linear_gradient strip, preserving rounded corners at the ends.
        let norm = angle.rem_euclid(360.);
        let vertical = (norm - 180.).abs() < 1. || norm < 1. || (360. - norm) < 1.;
        let horizontal = (norm - 90.).abs() < 1. || (norm - 270.).abs() < 1.;
        if vertical || horizontal {
            let reversed = (vertical && (norm < 1. || (360. - norm) < 1.))
                || (horizontal && (norm - 270.).abs() < 1.);
            let ordered: Vec<(f32, u32)> = if reversed {
                stops.iter().rev().map(|&(p, c)| (1. - p, c)).collect()
            } else {
                stops.to_vec()
            };
            let strip_angle = if vertical { 180. } else { 90. };
            // Pad before first stop & after last stop if needed
            let mut segs: Vec<(f32, f32, u32, u32)> = Vec::new();
            if ordered[0].0 > 0.001 {
                segs.push((0., ordered[0].0, ordered[0].1, ordered[0].1));
            }
            for pair in ordered.windows(2) {
                if pair[1].0 > pair[0].0 + 1e-4 {
                    segs.push((pair[0].0, pair[1].0, pair[0].1, pair[1].1));
                }
            }
            if ordered.last().unwrap().0 < 0.999 {
                let last = ordered.last().unwrap();
                segs.push((last.0, 1., last.1, last.1));
            }
            let total_w = f32::from(bounds.size.width);
            let total_h = f32::from(bounds.size.height);
            let last_idx = segs.len().saturating_sub(1);
            for (idx, (p0, p1, c0, c1)) in segs.into_iter().enumerate() {
                let seg_bounds = if vertical {
                    let y0 = p0 * total_h;
                    let y1 = p1 * total_h;
                    Bounds::new(
                        bounds.origin + point(px(0.), px(y0)),
                        size(bounds.size.width, px((y1 - y0).max(0.5))),
                    )
                } else {
                    let x0 = p0 * total_w;
                    let x1 = p1 * total_w;
                    Bounds::new(
                        bounds.origin + point(px(x0), px(0.)),
                        size(px((x1 - x0).max(0.5)), bounds.size.height),
                    )
                };
                if !clip.intersects(&seg_bounds) {
                    continue;
                }
                let seg_cr = Corners {
                    top_left: if idx == 0 { cr.top_left } else { px(0.) },
                    top_right: if (vertical && idx == 0) || (horizontal && idx == last_idx) {
                        cr.top_right
                    } else {
                        px(0.)
                    },
                    bottom_right: if idx == last_idx {
                        cr.bottom_right
                    } else {
                        px(0.)
                    },
                    bottom_left: if (vertical && idx == last_idx) || (horizontal && idx == 0) {
                        cr.bottom_left
                    } else {
                        px(0.)
                    },
                }
                .clamp_radii_for_quad_size(seg_bounds.size);
                let bg = linear_gradient(
                    strip_angle,
                    linear_color_stop(rgba(c0), 0.0),
                    linear_color_stop(rgba(c1), 1.0),
                );
                let mut border_color: Hsla = rgba(c0).into();
                border_color.a = 0.;
                items.push((
                    clip,
                    Primitive::Quad(quad(
                        seg_bounds,
                        seg_cr,
                        bg,
                        Edges::default(),
                        border_color,
                        BorderStyle::Solid,
                    )),
                ));
            }
            return;
        }

        // Angled multi-stop gradient: slice a smooth rounded-rect polygon into
        // overlapping parallel bands along the exact CSS gradient vector using
        // Sutherland-Hodgman half-plane clipping so all intermediate color stops
        // and rounded corners stay accurate.
        let poly = rounded_rect_polygon(bounds, cr);
        if poly.len() < 3 {
            return;
        }
        let w = f32::from(bounds.size.width);
        let h = f32::from(bounds.size.height);
        let cx = f32::from(bounds.left()) + w * 0.5;
        let cy = f32::from(bounds.top()) + h * 0.5;
        let rad = angle.to_radians();
        let (ux, uy) = (rad.sin(), -rad.cos());
        let grad_len = (w * ux.abs() + h * uy.abs()).max(1.);
        let half_len = grad_len * 0.5;
        let steps = 28usize;
        let step_px = grad_len / steps as f32;
        for i in 0..steps {
            let t_mid = (i as f32 + 0.5) / steps as f32;
            let color = sample_stop_color(stops, t_mid);
            if color & 255 == 0 {
                continue;
            }
            let d0 = -half_len + i as f32 * step_px - 0.6;
            let d1 = -half_len + (i + 1) as f32 * step_px + 0.6;
            let mut band = clip_polygon_half_plane(&poly, cx, cy, ux, uy, d0, true);
            band = clip_polygon_half_plane(&band, cx, cy, ux, uy, d1, false);
            if band.len() < 3 {
                continue;
            }
            let mut builder = PathBuilder::fill().with_style(PathStyle::Fill(FillOptions {
                fill_rule: FillRule::NonZero,
            }));
            builder.move_to(point(px(band[0].0), px(band[0].1)));
            for &(x, y) in &band[1..] {
                builder.line_to(point(px(x), px(y)));
            }
            builder.close();
            if let Ok(path) = builder.build() {
                items.push((clip, Primitive::Path(path, rgba(color).into())));
            }
        }
    }

    pub fn paint(
        &self,
        selection: Option<Range<usize>>,
        matches: Option<&crate::find::Matches>,
        theme: &HtmlTheme,
        window: &mut Window,
        cx: &mut App,
    ) {
        for (bounds, item) in &self.items {
            window.with_content_mask(Some(ContentMask { bounds: *bounds }), |window| match item {
                Primitive::Quad(q) => window.paint_quad(q.clone()),
                Primitive::DropShadow(b, cr, shadow) => {
                    window.paint_drop_shadows(*b, *cr, std::slice::from_ref(shadow));
                }
                Primitive::InsetShadow(b, cr, shadow) => {
                    window.paint_inset_shadows(*b, *cr, std::slice::from_ref(shadow));
                }
                Primitive::Path(path, bg) => window.paint_path(path.clone(), *bg),
                Primitive::Text(index) => {
                    if let Some(matches) = matches {
                        let run = self.lines.logical_range(*index);
                        let start = matches.ranges.partition_point(|r| r.end <= run.start);
                        for (i, range) in matches
                            .ranges
                            .iter()
                            .enumerate()
                            .skip(start)
                            .take_while(|(_, r)| r.start < run.end)
                        {
                            if let Some(rect) = self.lines.highlight(*index, range) {
                                let mut color = rgba(theme.accent);
                                color.a = if i == matches.index { 0.48 } else { 0.18 };
                                window.paint_quad(fill(rect, color));
                            }
                        }
                    }
                    if let Some(range) = &selection
                        && let Some(rect) = self.lines.highlight(*index, range)
                    {
                        window.paint_quad(fill(rect, rgba(theme.selection)));
                    }
                    self.lines.paint_run(*index, window, cx);
                }
                Primitive::PlaceholderText(ph) => {
                    if ph
                        .line
                        .paint(ph.origin, ph.line_height, TextAlign::Left, None, window, cx)
                        .is_err()
                    {
                        eprintln!("gpui-html: placeholder text paint failed");
                    }
                }
                Primitive::Image {
                    bounds: b,
                    image_bounds,
                    radii,
                    image,
                    fallback,
                } => {
                    if window
                        .paint_image(*b, *image_bounds, *radii, image.clone(), 0, false)
                        .is_err()
                    {
                        placeholder(*b, *radii, "图片绘制失败", fallback, theme, window, cx);
                    }
                }
                Primitive::BrokenImage(b, radii, alt, fallback) => {
                    placeholder(*b, *radii, alt, fallback, theme, window, cx);
                }
            });
        }
    }
}

// Alternative text is needed only after a failed decode, upload or paint.
// Keep its layout with the same projection as the rest of the scene.
pub(crate) struct Placeholder {
    opacity: u8,
    icon: OnceCell<Option<Path>>,
    lines: OnceCell<Vec<WrappedLine>>,
}

impl Placeholder {
    pub fn new(opacity: u8) -> Self {
        Self {
            opacity,
            icon: OnceCell::new(),
            lines: OnceCell::new(),
        }
    }
}

pub(crate) fn placeholder(
    bounds: Bounds<Pixels>,
    radii: Corners<Pixels>,
    alt: &str,
    fallback: &Placeholder,
    theme: &HtmlTheme,
    window: &mut Window,
    cx: &mut App,
) {
    let color = |c: u32| (c & !0xff) | u32::from(scale_alpha(c as u8, fallback.opacity));
    let cr = radii.clamp_radii_for_quad_size(bounds.size);
    window.paint_quad(fill_quad(bounds, color(theme.surface), cr));
    window.paint_quad(border_quad(
        bounds,
        color(theme.border),
        Edges::all(px(1.)),
        cr,
        BorderStyle::Dashed,
    ));

    let pad = px(10.);
    let inner_w = bounds.size.width - pad * 2.;
    let inner_h = bounds.size.height - pad * 2.;
    if inner_w <= px(12.) || inner_h <= px(12.) {
        return;
    }

    window.with_content_mask(Some(ContentMask { bounds }), |window| {
        // Subtle browser-like broken-image icon at top-left when space permits.
        let mut text_x = bounds.left() + pad;
        let text_y = bounds.top() + pad;
        if inner_w >= px(64.) && inner_h >= px(24.) {
            let icon_size = px(18.);
            let icon_bounds = Bounds::new(point(text_x, text_y), size(icon_size, icon_size));
            window.paint_quad(border_quad(
                icon_bounds,
                color(theme.muted),
                Edges::all(px(1.25)),
                Corners::all(px(3.)),
                BorderStyle::Solid,
            ));
            let icon = fallback.icon.get_or_init(|| {
                let mut mountain =
                    PathBuilder::stroke(px(1.25)).with_style(PathStyle::Stroke(StrokeOptions {
                        line_width: 1.25,
                        line_cap: LineCap::Round,
                        line_join: LineJoin::Round,
                        miter_limit: 4.0,
                    }));
                let ix = f32::from(icon_bounds.left());
                let iy = f32::from(icon_bounds.top());
                mountain.move_to(point(px(ix + 3.), px(iy + 14.)));
                mountain.line_to(point(px(ix + 7.5), px(iy + 8.5)));
                mountain.line_to(point(px(ix + 11.), px(iy + 12.)));
                mountain.line_to(point(px(ix + 13.5), px(iy + 9.5)));
                mountain.line_to(point(px(ix + 15.5), px(iy + 14.)));
                mountain
                    .build()
                    .inspect_err(|_| eprintln!("gpui-html: image placeholder path failed"))
                    .ok()
            });
            if let Some(path) = icon {
                window.paint_path(path.clone(), rgba(color(theme.muted)));
            }
            text_x += icon_size + px(8.);
        }

        let wrap_w = (bounds.right() - pad - text_x).max(px(24.));
        let line_height = px(19.);
        let lines = fallback.lines.get_or_init(|| {
            let text: SharedString = if alt.is_empty() {
                "图片不可用".into()
            } else {
                alt.replace(['\r', '\n'], " ").into()
            };
            let mut text_font = font(theme.font.clone());
            text_font.fallbacks = Some(FontFallbacks(Arc::new(vec![
                "Microsoft YaHei UI".into(),
                "Segoe UI".into(),
            ])));
            let run = gpui_kit::TextRun {
                len: text.len(),
                font: text_font,
                color: rgba(color(theme.muted)).into(),
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let font_size = px(13.);
            match window
                .text_system()
                .shape_text(text, font_size, &[run], Some(wrap_w), None)
            {
                Ok(lines) => lines.into_vec(),
                Err(_) => {
                    eprintln!("gpui-html: image alt text shaping failed");
                    Vec::new()
                }
            }
        });
        let mut y = text_y;
        for line in lines {
            if y >= bounds.bottom() - px(4.) {
                break;
            }
            if line
                .paint(
                    point(text_x, y),
                    line_height,
                    TextAlign::Left,
                    Some(Bounds::new(
                        point(text_x, y),
                        size(wrap_w, line.size(line_height).height),
                    )),
                    window,
                    cx,
                )
                .is_err()
            {
                eprintln!("gpui-html: image alt text paint failed");
                break;
            }
            y += line.size(line_height).height;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::{Bounds, Rect, Transform, Viewport, gpui_gradient_angle, point, px, size};

    #[test]
    fn css_round_trip_omits_device_scale_and_respects_nested_clip() {
        let b = Bounds::new(point(px(10.), px(60.)), size(px(800.), px(600.)));
        let v = Viewport {
            scroll_x: 40.,
            scroll_y: 500.,
            zoom: 1.25,
            scale: 1.5,
            ..Default::default()
        };
        let t = Transform::for_view(b, v);
        assert_eq!(t.map(60., 512.), point(px(35.), px(75.)));
        let t = t.then_local([2., 0., 0., 2., 40., 500.]);
        assert_eq!(t.inverse(point(px(35.), px(75.))), (10., 6.));
        let clip = t.bounds(Rect {
            x: -8.,
            y: -4.,
            width: 20.,
            height: 10.,
        });
        assert_eq!(b.intersect(&clip).size, size(px(30.), px(15.)));
    }

    #[test]
    fn gradient_angle_preserves_axis_and_compensates_aspect_ratio() {
        assert!((gpui_gradient_angle(0., size(px(400.), px(100.))) - 0.).abs() < 1e-3);
        assert!((gpui_gradient_angle(90., size(px(400.), px(100.))) - 90.).abs() < 1e-3);
        assert!((gpui_gradient_angle(180., size(px(400.), px(100.))) - 180.).abs() < 1e-3);
        assert!((gpui_gradient_angle(135., size(px(200.), px(200.))) - 135.).abs() < 1e-3);
        // For a 2:1 box at CSS 135deg, pre-scaled vector is (1, 2) -> angle > 135deg so shader compression lands back at 135deg.
        let wide = gpui_gradient_angle(135., size(px(200.), px(100.)));
        assert!(wide > 150. && wide < 160., "unexpected angle {wide}");
    }
}
