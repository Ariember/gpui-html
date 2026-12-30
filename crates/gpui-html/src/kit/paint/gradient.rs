//! Native GPU linear-gradient preparation for 2-stop, axis-aligned, and
//! multi-stop angled CSS gradients with bounded primitive counts.
//!
//! GPUI's `PaintedPath` evaluates the same `background_color` linear-gradient
//! shader as `PaintQuad` against the path's axis-aligned bounds. Slicing a
//! multi-stop angled gradient into one convex clipped polygon per stop interval
//! and remapping each interval's `(angle, q0, q1)` to that polygon's AABB gives
//! smooth, dithered, per-pixel GPU interpolation with one path per stop interval
//! instead of banded solid strips.
use super::Primitive;
use gpui_kit::{
    Background, BorderStyle, Bounds, Corners, Edges, FillOptions, FillRule, Hsla, PathBuilder,
    PathStyle, Pixels, Size, linear_color_stop, linear_gradient, point, px, quad, rgba, size,
};

const MAX_LINEAR_SEGMENTS: usize = 64;
const OPAQUE_SEAM_OVERLAP_PX: f32 = 1.5;
const AXIS_ALIGNED_EPS_DEG: f32 = 1e-3;

/// Match W3C/Chromium premultiplied sRGB interpolation when one endpoint is
/// fully transparent (`alpha == 0`) by carrying the adjacent stop's RGB into
/// the zero-alpha stop, eliminating muddy dark fringes in straight-sRGB shaders.
fn normalize_transparent_pair(c0: u32, c1: u32) -> (u32, u32) {
    match (c0 & 255 == 0, c1 & 255 == 0) {
        (true, false) => (c1 & 0xffff_ff00, c1),
        (false, true) => (c0, c0 & 0xffff_ff00),
        _ => (c0, c1),
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Interval {
    p0: f32,
    p1: f32,
    c0: u32,
    c1: u32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum BandPaint {
    Solid(u32),
    Linear {
        gpui_angle: f32,
        q0: f32,
        q1: f32,
        c0: u32,
        c1: u32,
    },
}

impl BandPaint {
    fn into_background(self) -> Background {
        match self {
            Self::Solid(c) => rgba(c).into(),
            Self::Linear {
                gpui_angle,
                q0,
                q1,
                c0,
                c1,
            } => {
                let (c0, c1) = normalize_transparent_pair(c0, c1);
                linear_gradient(
                    gpui_angle,
                    linear_color_stop(rgba(c0), q0),
                    linear_color_stop(rgba(c1), q1),
                )
            }
        }
    }
}

#[derive(Clone, Debug)]
struct PlannedBand {
    poly: Vec<(f32, f32)>,
    bounds: Bounds<Pixels>,
    paint: BandPaint,
}

/// Compensate for GPUI's non-square linear-gradient aspect scaling so diagonal
/// CSS gradients keep their exact W3C angle on wide or tall rectangles.
pub(super) fn gpui_gradient_angle(css_angle_deg: f32, quad_size: Size<Pixels>) -> f32 {
    let w = f32::from(quad_size.width);
    let h = f32::from(quad_size.height);
    if w <= 0. || h <= 0. || (w - h).abs() < 1e-4 {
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

pub(super) fn emit_linear_gradient(
    items: &mut Vec<(Bounds<Pixels>, Primitive)>,
    clip: Bounds<Pixels>,
    bounds: Bounds<Pixels>,
    angle: f32,
    stops: &[(f32, u32)],
    cr: Corners<Pixels>,
) {
    let w = f32::from(bounds.size.width);
    let h = f32::from(bounds.size.height);
    if w <= 0.
        || h <= 0.
        || !w.is_finite()
        || !h.is_finite()
        || !angle.is_finite()
        || stops.len() < 2
    {
        return;
    }

    if stops.len() == 2 && stops[1].0 > stops[0].0 + 1e-4 {
        if stops[0].1 & 255 == 0 && stops[1].1 & 255 == 0 {
            return;
        }
        let paint = compute_band_paint(
            bounds, angle, stops[0].0, stops[1].0, stops[0].1, stops[1].1, bounds,
        );
        let bg = paint.into_background();
        let (c0, _) = normalize_transparent_pair(stops[0].1, stops[1].1);
        let mut border_color: Hsla = rgba(c0).into();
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

    // Fast path for multi-stop axis-aligned gradients when corner radii fit
    // cleanly within the first and last strips; otherwise fall through to the
    // exact rounded-rect polygon path slicer so large border-radii stay smooth.
    let norm = angle.rem_euclid(360.);
    let vertical = (norm - 180.).abs() < AXIS_ALIGNED_EPS_DEG
        || norm < AXIS_ALIGNED_EPS_DEG
        || (360. - norm) < AXIS_ALIGNED_EPS_DEG;
    let horizontal =
        (norm - 90.).abs() < AXIS_ALIGNED_EPS_DEG || (norm - 270.).abs() < AXIS_ALIGNED_EPS_DEG;
    if (vertical || horizontal)
        && emit_axis_aligned_strips(items, clip, bounds, norm, vertical, stops, cr)
    {
        return;
    }

    for band in plan_angled_bands(bounds, angle, stops, cr) {
        if !clip.intersects(&band.bounds) {
            continue;
        }
        let mut builder = PathBuilder::fill().with_style(PathStyle::Fill(FillOptions {
            fill_rule: FillRule::NonZero,
        }));
        builder.move_to(point(px(band.poly[0].0), px(band.poly[0].1)));
        for &(x, y) in &band.poly[1..] {
            builder.line_to(point(px(x), px(y)));
        }
        builder.close();
        if let Ok(path) = builder.build() {
            items.push((clip, Primitive::Path(path, band.paint.into_background())));
        }
    }
}

fn emit_axis_aligned_strips(
    items: &mut Vec<(Bounds<Pixels>, Primitive)>,
    clip: Bounds<Pixels>,
    bounds: Bounds<Pixels>,
    norm_angle: f32,
    vertical: bool,
    stops: &[(f32, u32)],
    cr: Corners<Pixels>,
) -> bool {
    let reversed = (vertical
        && (norm_angle < AXIS_ALIGNED_EPS_DEG || (360. - norm_angle) < AXIS_ALIGNED_EPS_DEG))
        || (!vertical && (norm_angle - 270.).abs() < AXIS_ALIGNED_EPS_DEG);
    let ordered: Vec<(f32, u32)> = if reversed {
        stops.iter().rev().map(|&(p, c)| (1. - p, c)).collect()
    } else {
        stops.to_vec()
    };
    let intervals = build_intervals(&ordered);
    if intervals.is_empty() {
        return true;
    }

    let total_w = f32::from(bounds.size.width);
    let total_h = f32::from(bounds.size.height);
    let first = intervals[0];
    let last = *intervals.last().unwrap();
    if vertical {
        let top_r = f32::from(cr.top_left).max(f32::from(cr.top_right));
        let bot_r = f32::from(cr.bottom_left).max(f32::from(cr.bottom_right));
        if top_r > (first.p1 - first.p0) * total_h + 0.25
            || bot_r > (last.p1 - last.p0) * total_h + 0.25
        {
            return false;
        }
    } else {
        let left_r = f32::from(cr.top_left).max(f32::from(cr.bottom_left));
        let right_r = f32::from(cr.top_right).max(f32::from(cr.bottom_right));
        if left_r > (first.p1 - first.p0) * total_w + 0.25
            || right_r > (last.p1 - last.p0) * total_w + 0.25
        {
            return false;
        }
    }

    let strip_angle = if vertical { 180. } else { 90. };
    let last_idx = intervals.len().saturating_sub(1);
    for idx in 0..intervals.len() {
        let seg = intervals[idx];
        if seg.c0 & 255 == 0 && seg.c1 & 255 == 0 {
            continue;
        }
        let axis_total = if vertical { total_h } else { total_w };
        let start = seg.p0 * axis_total;
        let span = (seg.p1 - seg.p0) * axis_total;
        if span <= 1e-3 {
            continue;
        }
        // Extend opaque strips slightly beneath the next opaque strip so
        // fractional-pixel boundaries do not bleed background through seams,
        // while keeping the gradient stop exact via `q1 = span / draw_span`.
        let overlap = if idx < last_idx {
            let next = intervals[idx + 1];
            if (seg.c1 & 255) == 255 && (next.c0 & 255) == 255 && (next.c1 & 255) == 255 {
                let next_span = (next.p1 - next.p0) * axis_total;
                1.0_f32.min(next_span)
            } else {
                0.0
            }
        } else {
            0.0
        };
        let draw_span = span + overlap;
        let seg_bounds = if vertical {
            Bounds::new(
                bounds.origin + point(px(0.), px(start)),
                size(bounds.size.width, px(draw_span)),
            )
        } else {
            Bounds::new(
                bounds.origin + point(px(start), px(0.)),
                size(px(draw_span), bounds.size.height),
            )
        };
        if !clip.intersects(&seg_bounds) {
            continue;
        }
        let seg_cr = Corners {
            top_left: if idx == 0 { cr.top_left } else { px(0.) },
            top_right: if (vertical && idx == 0) || (!vertical && idx == last_idx) {
                cr.top_right
            } else {
                px(0.)
            },
            bottom_right: if idx == last_idx {
                cr.bottom_right
            } else {
                px(0.)
            },
            bottom_left: if (vertical && idx == last_idx) || (!vertical && idx == 0) {
                cr.bottom_left
            } else {
                px(0.)
            },
        }
        .clamp_radii_for_quad_size(seg_bounds.size);
        let (c0, c1) = normalize_transparent_pair(seg.c0, seg.c1);
        let bg = if c0 == c1 {
            rgba(c0).into()
        } else {
            let q1 = (span / draw_span).clamp(1e-4, 1.0);
            linear_gradient(
                strip_angle,
                linear_color_stop(rgba(c0), 0.0),
                linear_color_stop(rgba(c1), q1),
            )
        };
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
    true
}

fn plan_angled_bands(
    bounds: Bounds<Pixels>,
    angle: f32,
    stops: &[(f32, u32)],
    cr: Corners<Pixels>,
) -> Vec<PlannedBand> {
    let poly = rounded_rect_polygon(bounds, cr);
    if poly.len() < 3 {
        return Vec::new();
    }
    let intervals = build_intervals(stops);
    if intervals.is_empty() {
        return Vec::new();
    }

    let w = f32::from(bounds.size.width);
    let h = f32::from(bounds.size.height);
    let cx = f32::from(bounds.left()) + w * 0.5;
    let cy = f32::from(bounds.top()) + h * 0.5;
    let rad = angle.to_radians();
    let (ux, uy) = (rad.sin(), -rad.cos());
    let grad_len = (w * ux.abs() + h * uy.abs()).max(1e-4);

    let last_idx = intervals.len().saturating_sub(1);
    let mut out = Vec::with_capacity(intervals.len());
    for idx in 0..intervals.len() {
        let seg = intervals[idx];
        if seg.c0 & 255 == 0 && seg.c1 & 255 == 0 {
            continue;
        }
        let d0 = (seg.p0 - 0.5) * grad_len;
        let overlap = if idx < last_idx {
            let next = intervals[idx + 1];
            if (seg.c1 & 255) == 255 && (next.c0 & 255) == 255 {
                let next_width = (next.p1 - next.p0) * grad_len;
                if (next.c1 & 255) == 255 {
                    OPAQUE_SEAM_OVERLAP_PX.min(next_width)
                } else {
                    OPAQUE_SEAM_OVERLAP_PX.min(next_width * 0.25)
                }
            } else {
                0.0
            }
        } else {
            0.0
        };
        let d1 = (seg.p1 - 0.5) * grad_len + overlap;

        let mut band = if seg.p0 > 1e-4 {
            clip_polygon_half_plane(&poly, cx, cy, ux, uy, d0, true)
        } else {
            poly.clone()
        };
        if seg.p1 < 1.0 - 1e-4 {
            band = clip_polygon_half_plane(&band, cx, cy, ux, uy, d1, false);
        }
        if band.len() < 3 {
            continue;
        }
        let Some(band_bounds) = polygon_bounds(&band) else {
            continue;
        };
        let paint = compute_band_paint(bounds, angle, seg.p0, seg.p1, seg.c0, seg.c1, band_bounds);
        out.push(PlannedBand {
            poly: band,
            bounds: band_bounds,
            paint,
        });
    }
    out
}

/// Map CSS linear-gradient interval `[p0, p1]` across `box_bounds` into GPUI's
/// native shader parameters `(gpui_angle, q0, q1)` relative to `target_bounds`.
fn compute_band_paint(
    box_bounds: Bounds<Pixels>,
    css_angle_deg: f32,
    p0: f32,
    p1: f32,
    c0: u32,
    c1: u32,
    target_bounds: Bounds<Pixels>,
) -> BandPaint {
    if c0 == c1 {
        return BandPaint::Solid(c0);
    }
    let w = f32::from(box_bounds.size.width);
    let h = f32::from(box_bounds.size.height);
    let bw = f32::from(target_bounds.size.width);
    let bh = f32::from(target_bounds.size.height);
    if bw < 1e-3 || bh < 1e-3 {
        return BandPaint::Solid(lerp_rgba(c0, c1, 0.5));
    }

    let rad = css_angle_deg.to_radians();
    let (ux, uy) = (rad.sin(), -rad.cos());
    let grad_len = (w * ux.abs() + h * uy.abs()).max(1e-4);

    let mut gpui_angle = gpui_gradient_angle(css_angle_deg, target_bounds.size);

    let shader_dir = |angle_deg: f32| -> (f32, f32) {
        let r = (angle_deg.rem_euclid(360.0) - 90.0).to_radians();
        let mut dx = r.cos();
        let mut dy = r.sin();
        if bw > bh {
            dy *= bh / bw;
        } else {
            dx *= bw / bh;
        }
        (dx, dy)
    };

    let (mut dx, mut dy) = shader_dir(gpui_angle);
    // Avoid CPU/GPU 1-ULP tie-break disagreement on `abs(dir.x) > abs(dir.y)`
    // for non-square bounds at exact 45°/135°/225°/315° diagonals. Nudge in CSS
    // angle space so extreme aspect ratios do not amplify the offset.
    if (bw - bh).abs() > 1e-3 && (dx.abs() - dy.abs()).abs() < 2e-4 {
        gpui_angle = gpui_gradient_angle(css_angle_deg + 0.05, target_bounds.size);
        (dx, dy) = shader_dir(gpui_angle);
    }

    let dir_len = dx.hypot(dy);
    let extent = if dx.abs() > dy.abs() { bw } else { bh };
    if !dir_len.is_finite() || dir_len < 1e-6 || !extent.is_finite() || extent < 1e-4 {
        return BandPaint::Solid(lerp_rgba(c0, c1, 0.5));
    }
    let (sux, suy) = (dx / dir_len, dy / dir_len);
    let cx = f32::from(box_bounds.left()) + w * 0.5;
    let cy = f32::from(box_bounds.top()) + h * 0.5;
    let bcx = f32::from(target_bounds.left()) + bw * 0.5;
    let bcy = f32::from(target_bounds.top()) + bh * 0.5;
    let shift = (bcx - cx) * sux + (bcy - cy) * suy;

    let q0 = 0.5 + ((p0 - 0.5) * grad_len - shift) / extent;
    let q1 = 0.5 + ((p1 - 0.5) * grad_len - shift) / extent;
    if !q0.is_finite() || !q1.is_finite() || q0.abs() > 1e5 || q1.abs() > 1e5 {
        return BandPaint::Solid(lerp_rgba(c0, c1, 0.5));
    }
    BandPaint::Linear {
        gpui_angle,
        q0,
        q1,
        c0,
        c1,
    }
}

fn build_intervals(stops: &[(f32, u32)]) -> Vec<Interval> {
    if stops.len() < 2 {
        return Vec::new();
    }
    let mut intervals = Vec::with_capacity(stops.len() + 1);
    if stops[0].0 > 1e-4 {
        intervals.push(Interval {
            p0: 0.0,
            p1: stops[0].0.min(1.0),
            c0: stops[0].1,
            c1: stops[0].1,
        });
    }
    for pair in stops.windows(2) {
        let (p0, c0) = pair[0];
        let (p1, c1) = pair[1];
        if p1 > p0 + 1e-4 {
            intervals.push(Interval {
                p0: p0.clamp(0.0, 1.0),
                p1: p1.clamp(0.0, 1.0),
                c0,
                c1,
            });
        }
    }
    let last = *stops.last().unwrap();
    if last.0 < 1.0 - 1e-4 {
        intervals.push(Interval {
            p0: last.0.max(0.0),
            p1: 1.0,
            c0: last.1,
            c1: last.1,
        });
    }
    if intervals.len() <= MAX_LINEAR_SEGMENTS {
        return intervals;
    }

    // Strictly bound primitive count for arbitrarily dense input stop lists.
    let mut bounded = Vec::with_capacity(MAX_LINEAR_SEGMENTS);
    let step = 1.0 / MAX_LINEAR_SEGMENTS as f32;
    for i in 0..MAX_LINEAR_SEGMENTS {
        let p0 = i as f32 * step;
        let p1 = if i + 1 == MAX_LINEAR_SEGMENTS {
            1.0
        } else {
            (i + 1) as f32 * step
        };
        bounded.push(Interval {
            p0,
            p1,
            c0: sample_stop_color(stops, p0),
            c1: sample_stop_color(stops, p1),
        });
    }
    bounded
}

fn polygon_bounds(poly: &[(f32, f32)]) -> Option<Bounds<Pixels>> {
    let &(first_x, first_y) = poly.first()?;
    let (mut min_x, mut max_x) = (first_x, first_x);
    let (mut min_y, mut max_y) = (first_y, first_y);
    for &(x, y) in &poly[1..] {
        min_x = min_x.min(x);
        max_x = max_x.max(x);
        min_y = min_y.min(y);
        max_y = max_y.max(y);
    }
    let w = max_x - min_x;
    let h = max_y - min_y;
    if !w.is_finite() || !h.is_finite() || w < 1e-3 || h < 1e-3 {
        return None;
    }
    Some(Bounds::new(point(px(min_x), px(min_y)), size(px(w), px(h))))
}

fn rounded_rect_polygon(bounds: Bounds<Pixels>, cr: Corners<Pixels>) -> Vec<(f32, f32)> {
    let cr = cr.clamp_radii_for_quad_size(bounds.size);
    let x0 = f32::from(bounds.left());
    let y0 = f32::from(bounds.top());
    let x1 = f32::from(bounds.right());
    let y1 = f32::from(bounds.bottom());
    let rtl = f32::from(cr.top_left);
    let rtr = f32::from(cr.top_right);
    let rbr = f32::from(cr.bottom_right);
    let rbl = f32::from(cr.bottom_left);
    let mut pts = Vec::with_capacity(48);
    let mut arc = |cx: f32, cy: f32, r: f32, start: f32, end: f32| {
        if r <= 0.25 {
            pts.push((cx, cy));
            return;
        }
        let segs = ((r * 0.5).ceil() as usize).clamp(8, 24);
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
            return lerp_rgba(c0, c1, frac);
        }
    }
    stops.last().unwrap().1
}

fn lerp_rgba(c0: u32, c1: u32, frac: f32) -> u32 {
    let a = c0.to_be_bytes();
    let b = c1.to_be_bytes();
    let a0 = a[3] as f32 / 255.0;
    let a1 = b[3] as f32 / 255.0;
    let inv = 1.0 - frac;
    let alpha = a0 * inv + a1 * frac;
    if alpha <= 1e-5 {
        return 0;
    }
    let ch = |i: usize| {
        let pm = a[i] as f32 * a0 * inv + b[i] as f32 * a1 * frac;
        ((pm / alpha).clamp(0.0, 255.0)).round() as u8
    };
    u32::from_be_bytes([
        ch(0),
        ch(1),
        ch(2),
        (alpha * 255.0).clamp(0.0, 255.0).round() as u8,
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Exact mirror of GPUI's HLSL/WGSL `background_color` linear-gradient math.
    fn eval_shader_t(
        paint: BandPaint,
        bounds: Bounds<Pixels>,
        x: f32,
        y: f32,
        scale: f32,
    ) -> Option<f32> {
        let BandPaint::Linear {
            gpui_angle, q0, q1, ..
        } = paint
        else {
            return None;
        };
        let bw = f32::from(bounds.size.width) * scale;
        let bh = f32::from(bounds.size.height) * scale;
        let bx = f32::from(bounds.left()) * scale;
        let by = f32::from(bounds.top()) * scale;
        let px_x = x * scale;
        let px_y = y * scale;

        let radians = (gpui_angle % 360.0 - 90.0).to_radians();
        let mut dir_x = radians.cos();
        let mut dir_y = radians.sin();
        if bw > bh {
            dir_y *= bh / bw;
        } else {
            dir_x *= bw / bh;
        }
        let extent = if dir_x.abs() > dir_y.abs() { bw } else { bh };
        let dir_len = dir_x.hypot(dir_y);
        let span = q1 - q0;
        let offset = 0.5 - q0;
        let cx = bx + bw * 0.5;
        let cy = by + bh * 0.5;
        let proj = (px_x - cx) * dir_x + (px_y - cy) * dir_y;
        let t = if span == 0.0 {
            const STEP: f32 = 1e30;
            (proj / (dir_len * extent) * STEP + offset * STEP).clamp(0.0, 1.0)
        } else {
            (proj / (dir_len * extent * span) + offset / span).clamp(0.0, 1.0)
        };
        Some(t)
    }

    fn eval_band_rgba(
        paint: BandPaint,
        bounds: Bounds<Pixels>,
        x: f32,
        y: f32,
        scale: f32,
    ) -> [f32; 4] {
        let to_f = |c: u32| c.to_be_bytes().map(|v| v as f32 / 255.0);
        match paint {
            BandPaint::Solid(c) => to_f(c),
            BandPaint::Linear { c0, c1, .. } => {
                let t = eval_shader_t(paint, bounds, x, y, scale).unwrap();
                let a = to_f(c0);
                let b = to_f(c1);
                [0, 1, 2, 3].map(|i| a[i] * (1.0 - t) + b[i] * t)
            }
        }
    }

    fn point_in_convex_poly(poly: &[(f32, f32)], x: f32, y: f32) -> bool {
        let mut sign = 0.0_f32;
        for i in 0..poly.len() {
            let (x0, y0) = poly[i];
            let (x1, y1) = poly[(i + 1) % poly.len()];
            let cross = (x1 - x0) * (y - y0) - (y1 - y0) * (x - x0);
            if cross.abs() < 1e-3 {
                continue;
            }
            if sign == 0.0 {
                sign = cross;
            } else if sign * cross < 0.0 {
                return false;
            }
        }
        true
    }

    fn css_reference_rgba(
        bounds: Bounds<Pixels>,
        angle: f32,
        stops: &[(f32, u32)],
        x: f32,
        y: f32,
    ) -> [f32; 4] {
        let w = f32::from(bounds.size.width);
        let h = f32::from(bounds.size.height);
        let cx = f32::from(bounds.left()) + w * 0.5;
        let cy = f32::from(bounds.top()) + h * 0.5;
        let rad = angle.to_radians();
        let (ux, uy) = (rad.sin(), -rad.cos());
        let grad_len = (w * ux.abs() + h * uy.abs()).max(1e-4);
        let t = (((x - cx) * ux + (y - cy) * uy) / grad_len + 0.5).clamp(0.0, 1.0);
        let to_f = |c: u32| c.to_be_bytes().map(|v| v as f32 / 255.0);
        if t <= stops[0].0 {
            return to_f(stops[0].1);
        }
        for pair in stops.windows(2) {
            let (p0, c0) = pair[0];
            let (p1, c1) = pair[1];
            if t <= p1 {
                let f = if (p1 - p0).abs() < 1e-6 {
                    1.0
                } else {
                    ((t - p0) / (p1 - p0)).clamp(0.0, 1.0)
                };
                let a = to_f(c0);
                let b = to_f(c1);
                return [0, 1, 2, 3].map(|i| a[i] * (1.0 - f) + b[i] * f);
            }
        }
        to_f(stops.last().unwrap().1)
    }

    #[test]
    fn angled_multi_stop_uses_one_gpu_gradient_path_per_interval_and_matches_css() {
        let stops = [
            (0.0, 0xff0000ff),
            (0.35, 0x00ff00ff),
            (0.75, 0x0000ffff),
            (1.0, 0xffff00ff),
        ];
        for (w, h, angle) in [
            (200.0, 100.0, 135.0),
            (100.0, 260.0, 37.0),
            (200.0, 200.0, 45.0),
            (320.0, 64.0, 215.0),
        ] {
            let bounds = Bounds::new(point(px(20.0), px(30.0)), size(px(w), px(h)));
            let bands = plan_angled_bands(bounds, angle, &stops, Corners::default());
            assert_eq!(
                bands.len(),
                3,
                "4 stops must emit exactly 3 intervals, not 28 strips"
            );

            for scale in [1.0_f32, 1.5, 2.0] {
                for gy in 1..10 {
                    for gx in 1..10 {
                        let x = 20.0 + w * (gx as f32 / 10.0);
                        let y = 30.0 + h * (gy as f32 / 10.0);
                        // Paint order is front-to-back override, so the topmost matching band wins.
                        let hit = bands
                            .iter()
                            .rev()
                            .find(|b| point_in_convex_poly(&b.poly, x, y))
                            .expect("point inside box must be covered by a gradient band");
                        let got = eval_band_rgba(hit.paint, hit.bounds, x, y, scale);
                        let want = css_reference_rgba(bounds, angle, &stops, x, y);
                        for ch in 0..4 {
                            assert!(
                                (got[ch] - want[ch]).abs() < 0.015,
                                "angle={angle} size={w}x{h} scale={scale} at ({x},{y}) ch={ch}: got={} want={}",
                                got[ch],
                                want[ch]
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn two_stop_diagonal_gradient_spans_exact_css_corners() {
        let bounds = Bounds::new(point(px(0.0), px(0.0)), size(px(200.0), px(200.0)));
        let paint = compute_band_paint(bounds, 135.0, 0.0, 1.0, 0xff0000ff, 0x0000ffff, bounds);
        let top_left = eval_shader_t(paint, bounds, 0.0, 0.0, 1.0).unwrap();
        let center = eval_shader_t(paint, bounds, 100.0, 100.0, 1.0).unwrap();
        let bottom_right = eval_shader_t(paint, bounds, 200.0, 200.0, 1.0).unwrap();
        let quarter = eval_shader_t(paint, bounds, 50.0, 50.0, 1.0).unwrap();
        assert!(top_left.abs() < 1e-3, "top_left={top_left}");
        assert!((quarter - 0.25).abs() < 1e-3, "quarter={quarter}");
        assert!((center - 0.5).abs() < 1e-3, "center={center}");
        assert!(
            (bottom_right - 1.0).abs() < 1e-3,
            "bottom_right={bottom_right}"
        );
    }

    #[test]
    fn dense_stops_and_translucent_seams_stay_bounded_and_clean() {
        let bounds = Bounds::new(point(px(0.0), px(0.0)), size(px(240.0), px(120.0)));
        let dense: Vec<(f32, u32)> = (0..300)
            .map(|i| {
                let t = i as f32 / 299.0;
                let r = (t * 255.0).round() as u8;
                (t, u32::from_be_bytes([r, 40, 255 - r, 255]))
            })
            .collect();
        let mut items = Vec::new();
        emit_linear_gradient(
            &mut items,
            bounds,
            bounds,
            125.0,
            &dense,
            Corners::all(px(8.0)),
        );
        assert!(
            !items.is_empty() && items.len() <= MAX_LINEAR_SEGMENTS,
            "emitted {} primitives, cap is {}",
            items.len(),
            MAX_LINEAR_SEGMENTS
        );

        // Translucent angled stops must NOT overlap adjacent polygons (avoids alpha doubling).
        let translucent = [(0.0, 0xff000080), (0.5, 0x00ff0080), (1.0, 0x0000ff80)];
        let bands = plan_angled_bands(bounds, 135.0, &translucent, Corners::default());
        assert_eq!(bands.len(), 2);
        let rad = 135.0_f32.to_radians();
        let (ux, uy) = (rad.sin(), -rad.cos());
        let max_proj_first = bands[0]
            .poly
            .iter()
            .map(|&(x, y)| (x - 120.0) * ux + (y - 60.0) * uy)
            .fold(f32::NEG_INFINITY, f32::max);
        assert!(
            max_proj_first.abs() < 1e-2,
            "translucent interval 0 should end exactly at 50% (proj=0), got {max_proj_first}"
        );
    }

    #[test]
    fn axis_aligned_pill_with_thin_end_stop_uses_rounded_polygon_paths() {
        let bounds = Bounds::new(point(px(0.0), px(0.0)), size(px(200.0), px(60.0)));
        let stops = [(0.0, 0xff0000ff), (0.05, 0x00ff00ff), (1.0, 0x0000ffff)];
        let mut items = Vec::new();
        emit_linear_gradient(
            &mut items,
            bounds,
            bounds,
            90.0,
            &stops,
            Corners::all(px(30.0)),
        );
        assert_eq!(items.len(), 2);
        assert!(
            items
                .iter()
                .all(|(_, p)| matches!(p, Primitive::Path(_, _))),
            "large corner radius exceeding a 10px first strip must use curved polygon paths"
        );
    }

    #[test]
    fn angled_hard_stops_emit_solid_bands_at_exact_boundaries() {
        let bounds = Bounds::new(point(px(0.0), px(0.0)), size(px(200.0), px(100.0)));
        let stops = [
            (0.0, 0xff0000ff),
            (0.4, 0xff0000ff),
            (0.4, 0x00ff00ff),
            (0.7, 0x00ff00ff),
            (0.7, 0x0000ffff),
            (1.0, 0x0000ffff),
        ];
        let bands = plan_angled_bands(bounds, -35.0, &stops, Corners::all(px(10.0)));
        assert_eq!(bands.len(), 3);
        assert!(
            bands.iter().all(|b| matches!(b.paint, BandPaint::Solid(_))),
            "constant-color intervals between hard stops should use solid fast path: {:?}",
            bands.iter().map(|b| b.paint).collect::<Vec<_>>()
        );
    }

    #[test]
    fn engine_gradients_decode_in_host_pool_and_prepare_without_fs_io() {
        use crate::{
            ResourceResolver,
            kit::images::{Images, texture_alpha},
        };
        use gpui_html_engine::Document;
        use gpui_html_protocol::{DrawOp, HtmlConfig, HtmlError, HtmlTheme, SceneHeader, Viewport};

        struct DenyResolver;
        impl ResourceResolver for DenyResolver {
            fn read(&self, _path: &str, _limit: usize) -> Result<Vec<u8>, HtmlError> {
                panic!("gradient data URI must not trigger filesystem reads");
            }
        }

        let html = r#"<body style="margin:0">
            <div style="width:200px;height:80px;border-radius:10px;opacity:0.5;
                background:radial-gradient(ellipse 90px 30px at 50% 50%, #ff0000 0%, #0000ff 100%)"></div>
            <div style="width:120px;height:120px;border-radius:60px;
                background:conic-gradient(from 90deg, #ff0000 0deg 90deg, #00ff00 90deg 180deg, #0000ff 180deg 360deg)"></div>
            <div style="width:220px;height:90px;border-radius:8px;
                background:linear-gradient(135deg, #2563eb 0%, #9333ea 50%, #ec4899 100%)"></div>
        </body>"#;
        let view = Viewport::default();
        let theme = HtmlTheme::default();
        let mut scene = Document::new(html, &view, &theme)
            .unwrap()
            .render(SceneHeader::default(), &view, &theme)
            .unwrap();

        crate::images::populate(&mut scene, 9_009, "", &DenyResolver, &HtmlConfig::default());
        assert!(
            scene.diagnostics.is_empty(),
            "unexpected diagnostics: {:?}",
            scene.diagnostics
        );
        assert_eq!(
            scene.images.len(),
            2,
            "radial and conic textures should decode in host pool"
        );

        let mut atlas = Images::default();
        let budget = 256 * 1024;
        let mut uploaded = 0usize;
        let mut linear_paths = 0usize;
        let clip = Bounds::new(point(px(0.0), px(0.0)), size(px(960.0), px(600.0)));
        for op in &scene.ops {
            match op {
                DrawOp::Image { src, opacity, .. } => {
                    let img = scene.images.get(src).expect("decoded gradient image");
                    assert!(
                        img.rgba.len() <= 96 * 1024,
                        "single gradient texture must stay within tens-of-KiB budget: {} bytes",
                        img.rgba.len()
                    );
                    assert!(atlas.upload(img, texture_alpha(*opacity), budget).is_some());
                    uploaded += 1;
                }
                DrawOp::LinearGradient {
                    rect,
                    angle,
                    stops,
                    radii,
                } => {
                    let bounds = Bounds::new(
                        point(px(rect.x), px(rect.y)),
                        size(px(rect.width), px(rect.height)),
                    );
                    let cr = Corners {
                        top_left: px(radii[0]),
                        top_right: px(radii[1]),
                        bottom_right: px(radii[2]),
                        bottom_left: px(radii[3]),
                    };
                    let mut items = Vec::new();
                    emit_linear_gradient(&mut items, clip, bounds, *angle, stops, cr);
                    assert_eq!(
                        items.len(),
                        2,
                        "3-stop 135deg linear gradient should emit 2 paths"
                    );
                    assert!(
                        items
                            .iter()
                            .all(|(_, p)| matches!(p, Primitive::Path(_, _)))
                    );
                    linear_paths += items.len();
                }
                _ => {}
            }
        }
        assert_eq!(uploaded, 2);
        assert_eq!(linear_paths, 2);
        assert!(atlas.bytes() > 0 && atlas.bytes() <= budget);
    }

    #[test]
    fn opaque_seam_overlap_exceeds_msaa_diagonal_and_never_leaks_into_transparent() {
        // css-1 linear gradient: 31deg 4-stop opaque bands must overlap by >= sqrt(2) px
        // so both adjacent MSAA edges never simultaneously have partial coverage.
        let bounds = Bounds::new(point(px(0.0), px(0.0)), size(px(320.0), px(140.0)));
        let stops = [
            (0.0, 0x112255ff),
            (0.30, 0x337799ff),
            (0.78, 0x66eeddff),
            (1.0, 0xffffeebb | 0xff),
        ];
        let bands = plan_angled_bands(bounds, 31.0, &stops, Corners::all(px(24.0)));
        assert_eq!(bands.len(), 3);
        let rad = 31.0_f32.to_radians();
        let (ux, uy) = (rad.sin(), -rad.cos());
        let grad_len = 320.0 * ux.abs() + 140.0 * uy.abs();
        let d_30 = (0.30 - 0.5) * grad_len;
        let max_proj_band0 = bands[0]
            .poly
            .iter()
            .map(|&(x, y)| (x - 160.0) * ux + (y - 70.0) * uy)
            .fold(f32::NEG_INFINITY, f32::max);
        let min_proj_band1 = bands[1]
            .poly
            .iter()
            .map(|&(x, y)| (x - 160.0) * ux + (y - 70.0) * uy)
            .fold(f32::INFINITY, f32::min);
        assert!(
            max_proj_band0 - min_proj_band1 >= 1.45,
            "opaque overlap must exceed sqrt(2) px, got {}",
            max_proj_band0 - min_proj_band1
        );
        assert!((min_proj_band1 - d_30).abs() < 1e-2);

        // Hard stop from opaque red to transparent MUST NOT extend red past 50%.
        let hard_to_transparent = [
            (0.0, 0xff0000ff),
            (0.5, 0xff0000ff),
            (0.5, 0x0000ff00),
            (1.0, 0x0000ff80),
        ];
        let hbands = plan_angled_bands(bounds, 135.0, &hard_to_transparent, Corners::default());
        assert_eq!(hbands.len(), 2);
        let rad135 = 135.0_f32.to_radians();
        let (u135x, u135y) = (rad135.sin(), -rad135.cos());
        let max_red = hbands[0]
            .poly
            .iter()
            .map(|&(x, y)| (x - 160.0) * u135x + (y - 70.0) * u135y)
            .fold(f32::NEG_INFINITY, f32::max);
        assert!(
            max_red.abs() < 1e-2,
            "opaque band must not leak under transparent next band: max_red={max_red}"
        );
    }

    #[test]
    fn near_axis_angles_and_extreme_aspect_tiebreak_preserve_css_direction() {
        // 0.5deg must NOT snap to vertical axis-aligned strips (would shift stops by ~10px on wide boxes).
        let wide = Bounds::new(point(px(0.0), px(0.0)), size(px(1000.0), px(40.0)));
        let stops = [(0.0, 0xff0000ff), (0.5, 0x00ff00ff), (1.0, 0x0000ffff)];
        let mut items = Vec::new();
        emit_linear_gradient(&mut items, wide, wide, 0.5, &stops, Corners::default());
        assert_eq!(items.len(), 2);
        assert!(
            items
                .iter()
                .all(|(_, p)| matches!(p, Primitive::Path(_, _))),
            "0.5deg gradient must stay angled, not snap to vertical quads"
        );

        // Extreme 200:1 ribbon at 135deg: tie-break must keep CSS angle accurate within <0.2deg.
        let ribbon = Bounds::new(point(px(0.0), px(0.0)), size(px(2000.0), px(10.0)));
        let paint = compute_band_paint(ribbon, 135.0, 0.0, 1.0, 0xff0000ff, 0x0000ffff, ribbon);
        let at_left = eval_shader_t(paint, ribbon, 0.0, 5.0, 1.0).unwrap();
        let at_right = eval_shader_t(paint, ribbon, 2000.0, 5.0, 1.0).unwrap();
        let rad = 135.0_f32.to_radians();
        let grad_len = 2000.0 * rad.sin().abs() + 10.0 * rad.cos().abs();
        let want_left = (-1000.0 * rad.sin()) / grad_len + 0.5;
        let want_right = (1000.0 * rad.sin()) / grad_len + 0.5;
        assert!(
            (at_left - want_left).abs() < 0.01 && (at_right - want_right).abs() < 0.01,
            "extreme aspect 135deg drifted: left={at_left} (want {want_left}), right={at_right} (want {want_right})"
        );
    }

    #[test]
    fn transparent_endpoints_carry_adjacent_rgb_and_two_stop_hard_stop_uses_smooth_bands() {
        assert_eq!(
            normalize_transparent_pair(0xffffffff, 0x00000000),
            (0xffffffff, 0xffffff00)
        );
        assert_eq!(
            normalize_transparent_pair(0x00000000, 0xff3366ff),
            (0xff336600, 0xff3366ff)
        );
        assert_eq!(
            normalize_transparent_pair(0xff000080, 0x0000ff80),
            (0xff000080, 0x0000ff80)
        );

        let bounds = Bounds::new(point(px(0.0), px(0.0)), size(px(200.0), px(100.0)));
        let hard_two = [(0.5, 0xff0000ff), (0.5, 0x0000ffff)];
        let mut items = Vec::new();
        emit_linear_gradient(
            &mut items,
            bounds,
            bounds,
            135.0,
            &hard_two,
            Corners::default(),
        );
        assert_eq!(items.len(), 2);
        assert!(
            items
                .iter()
                .all(|(_, p)| matches!(p, Primitive::Path(_, _))),
            "2-stop diagonal hard stop should use smooth MSAA bands"
        );
    }
}
