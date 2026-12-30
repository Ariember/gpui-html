//! CSS linear, elliptical radial, and conic gradient emission with bounded
//! per-frame texture and geometry budgets.
//!
//! Radial and conic gradients rasterize into small aspect-preserving PNG
//! textures (`DrawOp::Image`) so they share the host's existing image resource
//! pool, gain exact GPU bilinear interpolation, rounded-corner SDF clipping,
//! and premultiplied transparency without layered alpha doubling. If the
//! per-frame gradient budget is exhausted, emission degrades cleanly to
//! strictly bounded cubic-Bezier ellipse paths or solid fills plus an explicit
//! `ResourceLimit` diagnostic.
use super::{
    CSSPixelLength, DrawOp, ImageFit, Painter, PathCmd, Rect, RgbaColor, effects, rgba, scale_alpha,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use blitz_dom::util::ToColorColor;
use resvg::tiny_skia;
use std::collections::HashMap;
use style::{
    color::{AbsoluteColor, mix::ColorInterpolationMethod},
    values::{
        computed::{
            AngleOrPercentage, Gradient as StyloGradient, LengthPercentage, LineDirection,
            Percentage,
        },
        generics::{
            NonNegative,
            color::GenericColor,
            image::{
                EndingShape, GenericCircle, GenericEllipse, GenericEndingShape, GenericGradient,
                GenericGradientItem, GradientFlags, ShapeExtent,
            },
        },
        specified::{
            percentage::ToPercentage,
            position::{HorizontalPositionKeyword, VerticalPositionKeyword},
        },
    },
};

const MAX_LINEAR_STOPS: usize = 64;
const MAX_GRADIENT_DIM: u32 = 192;
const MAX_GRADIENT_PIXELS: usize = 24_576;
const MAX_GRADIENT_TEXTURES: usize = 32;
const MAX_GRADIENT_TOTAL_PIXELS: usize = 262_144;
const MAX_GRADIENT_ENCODED_BYTES: usize = 512 * 1024;
const MAX_FALLBACK_OPS: usize = 64;
const RADIAL_FALLBACK_LAYERS: usize = 6;

const DATA_PNG_PREFIX: &str = "data:image/png;base64,";
const ROTATED_GRID_2X2: [(f32, f32); 4] = [
    (-0.375, -0.125),
    (0.125, -0.375),
    (0.375, 0.125),
    (-0.125, 0.375),
];

#[derive(Default)]
pub(super) struct Budget {
    unique_textures: usize,
    unique_pixels: usize,
    encoded_bytes: usize,
    fallback_ops: usize,
    cache: HashMap<TextureKey, String>,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum TextureKind {
    Radial,
    Conic,
}

#[derive(PartialEq, Eq, Hash)]
struct TextureKey {
    kind: TextureKind,
    tex_w: u32,
    tex_h: u32,
    repeating: bool,
    // Quantized geometry parameters (in 1/64 px or 1/64 deg units) for dedup.
    params: [i32; 6],
    stops: Vec<(i32, RgbaColor, i32)>,
}

#[derive(Clone, Copy, Debug)]
struct ResolvedStop {
    pos: f32,
    color: RgbaColor,
    /// Relative midpoint hint in `[0.0, 1.0]` for the segment `[self, next]`.
    hint_after: Option<f32>,
}

#[derive(Clone, Copy, Debug)]
struct PmColor {
    r: f32,
    g: f32,
    b: f32,
    a: f32,
}

impl PmColor {
    fn from_rgba(color: RgbaColor) -> Self {
        let [r, g, b, a] = color.to_be_bytes();
        let af = a as f32 / 255.0;
        Self {
            r: r as f32 * af,
            g: g as f32 * af,
            b: b as f32 * af,
            a: a as f32,
        }
    }

    fn lerp(self, other: Self, t: f32) -> Self {
        let inv = 1.0 - t;
        Self {
            r: self.r * inv + other.r * t,
            g: self.g * inv + other.g * t,
            b: self.b * inv + other.b * t,
            a: self.a * inv + other.a * t,
        }
    }

    fn add(self, other: Self) -> Self {
        Self {
            r: self.r + other.r,
            g: self.g + other.g,
            b: self.b + other.b,
            a: self.a + other.a,
        }
    }

    fn scale(self, factor: f32) -> Self {
        Self {
            r: self.r * factor,
            g: self.g * factor,
            b: self.b * factor,
            a: self.a * factor,
        }
    }

    fn to_premultiplied_u8(self) -> tiny_skia::PremultipliedColorU8 {
        let a = self.a.clamp(0.0, 255.0).round() as u8;
        let af = a as f32;
        let r = self.r.clamp(0.0, af).round() as u8;
        let g = self.g.clamp(0.0, af).round() as u8;
        let b = self.b.clamp(0.0, af).round() as u8;
        tiny_skia::PremultipliedColorU8::from_rgba(r, g, b, a)
            .expect("clamped premultiplied channels <= alpha")
    }

    fn to_rgba(self) -> RgbaColor {
        let a = self.a.clamp(0.0, 255.0).round() as u8;
        if a == 0 {
            return 0;
        }
        let inv = 255.0 / self.a.max(1e-4);
        let r = (self.r * inv).clamp(0.0, 255.0).round() as u8;
        let g = (self.g * inv).clamp(0.0, 255.0).round() as u8;
        let b = (self.b * inv).clamp(0.0, 255.0).round() as u8;
        u32::from_be_bytes([r, g, b, a])
    }
}

impl Painter<'_> {
    pub(super) fn paint_gradient_impl(
        &mut self,
        grad: &StyloGradient,
        rect: Rect,
        radii: [f32; 4],
        current: &AbsoluteColor,
        opacity: f32,
    ) {
        if !rect.valid() || rect.width <= 0.0 || rect.height <= 0.0 || opacity <= 0.0 {
            return;
        }
        match grad {
            GenericGradient::Linear {
                direction,
                color_interpolation_method,
                items,
                flags,
                ..
            } => {
                self.diagnose_color_space(*color_interpolation_method);
                self.paint_linear_gradient(direction, items, *flags, rect, radii, current, opacity);
            }
            GenericGradient::Radial {
                shape,
                position,
                color_interpolation_method,
                items,
                flags,
                ..
            } => {
                self.diagnose_color_space(*color_interpolation_method);
                self.paint_radial_gradient(
                    shape, position, items, *flags, rect, radii, current, opacity,
                );
            }
            GenericGradient::Conic {
                angle,
                position,
                color_interpolation_method,
                items,
                flags,
                ..
            } => {
                self.diagnose_color_space(*color_interpolation_method);
                self.paint_conic_gradient(
                    angle.degrees(),
                    position,
                    items,
                    *flags,
                    rect,
                    radii,
                    current,
                    opacity,
                );
            }
        }
    }

    fn diagnose_color_space(&mut self, method: ColorInterpolationMethod) {
        if method != ColorInterpolationMethod::srgb() {
            effects::push_diagnostic(self.scene, effects::DIAG_GRADIENT_COLOR_SPACE);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_linear_gradient(
        &mut self,
        direction: &LineDirection,
        items: &[GenericGradientItem<GenericColor<Percentage>, LengthPercentage>],
        flags: GradientFlags,
        rect: Rect,
        radii: [f32; 4],
        current: &AbsoluteColor,
        opacity: f32,
    ) {
        let angle_deg = match direction {
            LineDirection::Angle(a) => a.degrees().rem_euclid(360.0),
            LineDirection::Horizontal(HorizontalPositionKeyword::Right) => 90.0,
            LineDirection::Horizontal(HorizontalPositionKeyword::Left) => 270.0,
            LineDirection::Vertical(VerticalPositionKeyword::Bottom) => 180.0,
            LineDirection::Vertical(VerticalPositionKeyword::Top) => 0.0,
            LineDirection::Corner(h, v) => {
                // W3C CSS Images 3 §3.2.1 magic corner direction.
                let sx = match h {
                    HorizontalPositionKeyword::Right => rect.height,
                    HorizontalPositionKeyword::Left => -rect.height,
                };
                let sy = match v {
                    VerticalPositionKeyword::Bottom => rect.width,
                    VerticalPositionKeyword::Top => -rect.width,
                };
                sx.atan2(-sy).to_degrees().rem_euclid(360.0)
            }
        };
        let rad = angle_deg.to_radians();
        let grad_len = (rect.width * rad.sin().abs() + rect.height * rad.cos().abs()).max(1.0);
        let repeating = flags.contains(GradientFlags::REPEATING);
        let resolved = resolve_length_stops(items, grad_len, current, opacity);
        if resolved.is_empty() {
            return;
        }
        let (stops, limited) = build_linear_stops(&resolved, repeating, grad_len);
        if limited {
            effects::push_diagnostic(self.scene, effects::DIAG_GRADIENT_LIMIT);
        }
        if stops.is_empty() {
            return;
        }
        if is_uniform_stops(&stops) {
            let color = stops[0].1;
            if color & 255 != 0 {
                self.scene.ops.push(DrawOp::FillRect { rect, color, radii });
            }
            return;
        }
        self.scene.ops.push(DrawOp::LinearGradient {
            rect,
            angle: angle_deg,
            stops,
            radii,
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_radial_gradient(
        &mut self,
        shape: &EndingShape<NonNegative<CSSPixelLength>, NonNegative<LengthPercentage>>,
        position: &style::values::computed::Position,
        items: &[GenericGradientItem<GenericColor<Percentage>, LengthPercentage>],
        flags: GradientFlags,
        rect: Rect,
        radii: [f32; 4],
        current: &AbsoluteColor,
        opacity: f32,
    ) {
        let cx = position
            .horizontal
            .resolve(CSSPixelLength::new(rect.width))
            .px();
        let cy = position
            .vertical
            .resolve(CSSPixelLength::new(rect.height))
            .px();
        let (rx, ry) = resolve_radial_extents(shape, rect.width, rect.height, cx, cy);
        let repeating = flags.contains(GradientFlags::REPEATING);
        // W3C CSS Images 3 §3.3.1: percentage/length stops measure along the horizontal ray.
        let ray_len = if rx > 1e-4 { rx } else { ry.max(1.0) };
        let resolved = resolve_length_stops(items, ray_len, current, 1.0);
        if resolved.is_empty() {
            return;
        }
        if let Some(solid) = degenerate_or_uniform_radial(&resolved, rx, ry, repeating) {
            let color = scale_alpha(solid, opacity);
            if color & 255 != 0 {
                self.scene.ops.push(DrawOp::FillRect { rect, color, radii });
            }
            return;
        }

        let scale = (self.scene.viewport.zoom * self.scene.viewport.scale).clamp(1.0, 2.0);
        let (tex_w, tex_h) = bounded_texture_size(rect.width, rect.height, scale);
        let key = TextureKey {
            kind: TextureKind::Radial,
            tex_w,
            tex_h,
            repeating,
            params: [
                quantize(rect.width),
                quantize(rect.height),
                quantize(cx),
                quantize(cy),
                quantize(rx),
                quantize(ry),
            ],
            stops: quantize_stops(&resolved),
        };
        if let Some(src) = self.gradient_budget.get_or_encode(key, tex_w, tex_h, || {
            rasterize_radial(
                tex_w,
                tex_h,
                rect.width,
                rect.height,
                cx,
                cy,
                rx,
                ry,
                &resolved,
                repeating,
            )
        }) {
            self.scene.ops.push(DrawOp::Image {
                rect,
                radii,
                object_fit: ImageFit::Fill,
                object_position: [0.5, 0.5],
                opacity,
                src,
                alt: String::new(),
            });
            return;
        }

        effects::push_diagnostic(self.scene, effects::DIAG_GRADIENT_LIMIT);
        self.paint_radial_fallback(rect, radii, cx, cy, rx, ry, &resolved, repeating, opacity);
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_radial_fallback(
        &mut self,
        rect: Rect,
        radii: [f32; 4],
        cx: f32,
        cy: f32,
        rx: f32,
        ry: f32,
        stops: &[ResolvedStop],
        repeating: bool,
        opacity: f32,
    ) {
        let outer = if repeating {
            average_stops_pm(stops).to_rgba()
        } else {
            stops.last().unwrap().color
        };
        let outer = scale_alpha(outer, opacity);
        if outer & 255 != 0 {
            self.scene.ops.push(DrawOp::FillRect {
                rect,
                color: outer,
                radii,
            });
        }
        // Only emit bounded true-ellipse Bezier rings when fallback op budget permits
        // and the stops are opaque (avoids alpha-doubling on semi-transparent stacks).
        let opaque = opacity >= 0.999 && stops.iter().all(|s| s.color & 255 == 255);
        if !opaque
            || repeating
            || self.gradient_budget.fallback_ops + RADIAL_FALLBACK_LAYERS > MAX_FALLBACK_OPS
        {
            return;
        }
        self.gradient_budget.fallback_ops += RADIAL_FALLBACK_LAYERS;
        let push_idx = self.scene.ops.len();
        self.push_clip(rect, radii);
        let max_t = stops.last().unwrap().pos.clamp(0.1, 2.0);
        for i in (0..RADIAL_FALLBACK_LAYERS).rev() {
            let t = max_t * (i as f32 + 0.5) / RADIAL_FALLBACK_LAYERS as f32;
            let color = sample_stops_pm(stops, t, false).to_rgba();
            if color & 255 == 0 {
                continue;
            }
            let commands = ellipse_path_commands(rect.x + cx, rect.y + cy, rx * t, ry * t);
            self.scene.ops.push(DrawOp::Path {
                commands,
                color,
                stroke_width: None,
                dash: Vec::new(),
            });
        }
        self.pop_clip(push_idx);
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_conic_gradient(
        &mut self,
        start_deg: f32,
        position: &style::values::computed::Position,
        items: &[GenericGradientItem<GenericColor<Percentage>, AngleOrPercentage>],
        flags: GradientFlags,
        rect: Rect,
        radii: [f32; 4],
        current: &AbsoluteColor,
        opacity: f32,
    ) {
        let cx = position
            .horizontal
            .resolve(CSSPixelLength::new(rect.width))
            .px();
        let cy = position
            .vertical
            .resolve(CSSPixelLength::new(rect.height))
            .px();
        let repeating = flags.contains(GradientFlags::REPEATING);
        let resolved = resolve_conic_stops(items, current, 1.0);
        if resolved.is_empty() {
            return;
        }
        if let Some(solid) = degenerate_or_uniform_conic(&resolved, repeating) {
            let color = scale_alpha(solid, opacity);
            if color & 255 != 0 {
                self.scene.ops.push(DrawOp::FillRect { rect, color, radii });
            }
            return;
        }

        let scale = (self.scene.viewport.zoom * self.scene.viewport.scale).clamp(1.0, 2.0);
        let (tex_w, tex_h) = bounded_texture_size(rect.width, rect.height, scale);
        let key = TextureKey {
            kind: TextureKind::Conic,
            tex_w,
            tex_h,
            repeating,
            params: [
                quantize(rect.width),
                quantize(rect.height),
                quantize(cx),
                quantize(cy),
                quantize(start_deg.rem_euclid(360.0)),
                0,
            ],
            stops: quantize_stops(&resolved),
        };
        if let Some(src) = self.gradient_budget.get_or_encode(key, tex_w, tex_h, || {
            rasterize_conic(
                tex_w,
                tex_h,
                rect.width,
                rect.height,
                cx,
                cy,
                start_deg,
                &resolved,
                repeating,
            )
        }) {
            self.scene.ops.push(DrawOp::Image {
                rect,
                radii,
                object_fit: ImageFit::Fill,
                object_position: [0.5, 0.5],
                opacity,
                src,
                alt: String::new(),
            });
            return;
        }

        effects::push_diagnostic(self.scene, effects::DIAG_GRADIENT_LIMIT);
        let fallback = scale_alpha(average_stops_pm(&resolved).to_rgba(), opacity);
        if fallback & 255 != 0 {
            self.scene.ops.push(DrawOp::FillRect {
                rect,
                color: fallback,
                radii,
            });
        }
    }
}

impl Budget {
    fn get_or_encode(
        &mut self,
        key: TextureKey,
        tex_w: u32,
        tex_h: u32,
        rasterize: impl FnOnce() -> Option<tiny_skia::Pixmap>,
    ) -> Option<String> {
        if let Some(cached) = self.cache.get(&key) {
            let cost = cached.len() + size_of::<DrawOp>();
            if self.encoded_bytes.saturating_add(cost) > MAX_GRADIENT_ENCODED_BYTES {
                return None;
            }
            self.encoded_bytes += cost;
            return Some(cached.clone());
        }
        let pixels = (tex_w as usize).checked_mul(tex_h as usize)?;
        if self.unique_textures >= MAX_GRADIENT_TEXTURES
            || self.unique_pixels.saturating_add(pixels) > MAX_GRADIENT_TOTAL_PIXELS
        {
            return None;
        }
        let pixmap = rasterize()?;
        let png = pixmap.encode_png().ok()?;
        let len = DATA_PNG_PREFIX.len() + png.len().div_ceil(3) * 4;
        let cost = len + size_of::<DrawOp>();
        if self.encoded_bytes.saturating_add(cost) > MAX_GRADIENT_ENCODED_BYTES {
            return None;
        }
        let mut src = String::with_capacity(len);
        src.push_str(DATA_PNG_PREFIX);
        STANDARD.encode_string(png, &mut src);
        self.unique_textures += 1;
        self.unique_pixels += pixels;
        self.encoded_bytes += cost;
        self.cache.insert(key, src.clone());
        Some(src)
    }
}

fn quantize(v: f32) -> i32 {
    if !v.is_finite() {
        return 0;
    }
    (v * 64.0).round().clamp(i32::MIN as f32, i32::MAX as f32) as i32
}

fn quantize_stops(stops: &[ResolvedStop]) -> Vec<(i32, RgbaColor, i32)> {
    stops
        .iter()
        .map(|s| {
            (
                (s.pos * 10_000.0)
                    .round()
                    .clamp(i32::MIN as f32, i32::MAX as f32) as i32,
                s.color,
                s.hint_after
                    .map_or(-1, |h| (h.clamp(0.0, 1.0) * 10_000.0).round() as i32),
            )
        })
        .collect()
}

fn bounded_texture_size(width: f32, height: f32, scale: f32) -> (u32, u32) {
    let fw = (width * scale).max(1.0);
    let fh = (height * scale).max(1.0);
    let area = fw * fh;
    let s = if area > MAX_GRADIENT_PIXELS as f32 {
        (MAX_GRADIENT_PIXELS as f32 / area).sqrt()
    } else {
        1.0
    };
    let max_dim = MAX_GRADIENT_DIM as f32;
    let mut w = (fw * s).min(max_dim);
    let mut h = (fh * s).min(max_dim);
    // When one axis hits MAX_GRADIENT_DIM while uniform scaling shrank the other
    // below its target size, reclaim unused pixel budget on the unclamped axis.
    if w >= max_dim - 1e-3 && h < fh.min(max_dim) {
        h = fh.min(max_dim).min(MAX_GRADIENT_PIXELS as f32 / w);
    } else if h >= max_dim - 1e-3 && w < fw.min(max_dim) {
        w = fw.min(max_dim).min(MAX_GRADIENT_PIXELS as f32 / h);
    }
    let min_w = if width >= 2.0 { 2 } else { 1 };
    let min_h = if height >= 2.0 { 2 } else { 1 };
    let mut tex_w = (w.floor() as u32).clamp(min_w, MAX_GRADIENT_DIM);
    let mut tex_h = (h.floor() as u32).clamp(min_h, MAX_GRADIENT_DIM);
    while (tex_w as usize) * (tex_h as usize) > MAX_GRADIENT_PIXELS {
        if tex_w >= tex_h && tex_w > min_w {
            tex_w -= 1;
        } else if tex_h > min_h {
            tex_h -= 1;
        } else {
            break;
        }
    }
    (tex_w, tex_h)
}

fn resolve_length_stops(
    items: &[GenericGradientItem<GenericColor<Percentage>, LengthPercentage>],
    grad_len: f32,
    current: &AbsoluteColor,
    opacity: f32,
) -> Vec<ResolvedStop> {
    let len = CSSPixelLength::new(grad_len.max(1e-4));
    let mut raw: Vec<(Option<f32>, RgbaColor)> = Vec::with_capacity(items.len());
    let mut hints: Vec<(usize, f32)> = Vec::new();
    for item in items {
        match item {
            GenericGradientItem::SimpleColorStop(c) => {
                raw.push((
                    None,
                    rgba(c.resolve_to_absolute(current).as_color_color(), opacity),
                ));
            }
            GenericGradientItem::ComplexColorStop { color, position } => {
                let off = position.resolve(len).px() / grad_len.max(1e-4);
                raw.push((
                    off.is_finite().then_some(off),
                    rgba(color.resolve_to_absolute(current).as_color_color(), opacity),
                ));
            }
            GenericGradientItem::InterpolationHint(hint) => {
                if let Some(prev_idx) = raw.len().checked_sub(1) {
                    let h = hint.resolve(len).px() / grad_len.max(1e-4);
                    if h.is_finite() {
                        hints.push((prev_idx, h));
                    }
                }
            }
        }
    }
    finalize_stops(raw, hints)
}

fn resolve_conic_stops(
    items: &[GenericGradientItem<GenericColor<Percentage>, AngleOrPercentage>],
    current: &AbsoluteColor,
    opacity: f32,
) -> Vec<ResolvedStop> {
    let to_turn = |pos: &AngleOrPercentage| -> Option<f32> {
        let v = match pos {
            AngleOrPercentage::Angle(a) => a.degrees() / 360.0,
            AngleOrPercentage::Percentage(p) => p.to_percentage(),
        };
        v.is_finite().then_some(v)
    };
    let mut raw: Vec<(Option<f32>, RgbaColor)> = Vec::with_capacity(items.len());
    let mut hints: Vec<(usize, f32)> = Vec::new();
    for item in items {
        match item {
            GenericGradientItem::SimpleColorStop(c) => {
                raw.push((
                    None,
                    rgba(c.resolve_to_absolute(current).as_color_color(), opacity),
                ));
            }
            GenericGradientItem::ComplexColorStop { color, position } => {
                raw.push((
                    to_turn(position),
                    rgba(color.resolve_to_absolute(current).as_color_color(), opacity),
                ));
            }
            GenericGradientItem::InterpolationHint(hint) => {
                if let Some(prev_idx) = raw.len().checked_sub(1)
                    && let Some(h) = to_turn(hint)
                {
                    hints.push((prev_idx, h));
                }
            }
        }
    }
    finalize_stops(raw, hints)
}

/// W3C CSS Images 4 §4.2.3 color stop fixup + relative midpoint hints.
fn finalize_stops(
    mut raw: Vec<(Option<f32>, RgbaColor)>,
    hints: Vec<(usize, f32)>,
) -> Vec<ResolvedStop> {
    if raw.is_empty() {
        return Vec::new();
    }
    if raw.len() == 1 {
        let c = raw[0].1;
        return vec![
            ResolvedStop {
                pos: 0.0,
                color: c,
                hint_after: None,
            },
            ResolvedStop {
                pos: 1.0,
                color: c,
                hint_after: None,
            },
        ];
    }
    if raw[0].0.is_none() {
        raw[0].0 = Some(0.0);
    }
    if raw.last().unwrap().0.is_none() {
        raw.last_mut().unwrap().0 = Some(1.0);
    }
    let mut max_so_far = f32::NEG_INFINITY;
    for (pos, _) in &mut raw {
        if let Some(p) = pos {
            if *p < max_so_far {
                *p = max_so_far;
            } else {
                max_so_far = *p;
            }
        }
    }
    let mut i = 0;
    while i < raw.len() {
        if raw[i].0.is_some() {
            i += 1;
            continue;
        }
        let start = i - 1;
        let mut end = i + 1;
        while end < raw.len() && raw[end].0.is_none() {
            end += 1;
        }
        let p0 = raw[start].0.unwrap_or(0.0);
        let p1 = raw[end].0.unwrap_or(1.0);
        let span = (end - start) as f32;
        for k in 1..(end - start) {
            raw[start + k].0 = Some(p0 + (p1 - p0) * (k as f32 / span));
        }
        i = end;
    }

    let mut stops: Vec<ResolvedStop> = raw
        .into_iter()
        .map(|(p, color)| ResolvedStop {
            pos: p.unwrap_or(0.0),
            color,
            hint_after: None,
        })
        .collect();

    for (idx, h) in hints {
        if idx + 1 < stops.len() {
            let p0 = stops[idx].pos;
            let p1 = stops[idx + 1].pos;
            let span = p1 - p0;
            if span > 1e-6 {
                stops[idx].hint_after = Some(((h - p0) / span).clamp(0.0, 1.0));
            }
        }
    }
    stops
}

fn hint_curve(frac: f32, hint: Option<f32>) -> f32 {
    let Some(h) = hint else {
        return frac;
    };
    if h <= 0.0 {
        return if frac > 0.0 { 1.0 } else { 0.0 };
    }
    if h >= 1.0 {
        return if frac < 1.0 { 0.0 } else { 1.0 };
    }
    if (h - 0.5).abs() < 1e-4 {
        return frac;
    }
    if frac <= 0.0 {
        return 0.0;
    }
    if frac >= 1.0 {
        return 1.0;
    }
    frac.powf(0.5_f32.ln() / h.ln())
}

fn sample_stops_pm(stops: &[ResolvedStop], t: f32, repeating: bool) -> PmColor {
    let first = stops[0].pos;
    let last = stops.last().unwrap().pos;
    let eval_t = if repeating {
        let period = last - first;
        if period <= 1e-4 {
            return average_stops_pm(stops);
        }
        first + (t - first).rem_euclid(period)
    } else {
        t
    };

    if eval_t <= first {
        return PmColor::from_rgba(stops[0].color);
    }
    for pair in stops.windows(2) {
        let a = pair[0];
        let b = pair[1];
        if eval_t <= b.pos {
            let span = b.pos - a.pos;
            if span <= 1e-6 {
                // Hard stop at exact position: use incoming color on the left side.
                return PmColor::from_rgba(a.color);
            }
            let frac = ((eval_t - a.pos) / span).clamp(0.0, 1.0);
            let curved = hint_curve(frac, a.hint_after);
            return PmColor::from_rgba(a.color).lerp(PmColor::from_rgba(b.color), curved);
        }
    }
    PmColor::from_rgba(stops.last().unwrap().color)
}

fn average_stops_pm(stops: &[ResolvedStop]) -> PmColor {
    let first = stops[0].pos;
    let last = stops.last().unwrap().pos;
    let period = last - first;
    if period <= 1e-6 {
        let n = stops.len().max(1) as f32;
        let mut acc = PmColor {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.0,
        };
        for s in stops {
            acc = acc.add(PmColor::from_rgba(s.color));
        }
        return acc.scale(1.0 / n);
    }
    let mut acc = PmColor {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 0.0,
    };
    for pair in stops.windows(2) {
        let w = (pair[1].pos - pair[0].pos).max(0.0);
        if w <= 0.0 {
            continue;
        }
        let c0 = PmColor::from_rgba(pair[0].color);
        let c1 = PmColor::from_rgba(pair[1].color);
        let mid = match pair[0].hint_after {
            None => c0.lerp(c1, 0.5),
            Some(h) => {
                // 4-point midpoint quadrature for hinted segments.
                let mut sum = PmColor {
                    r: 0.0,
                    g: 0.0,
                    b: 0.0,
                    a: 0.0,
                };
                for k in 0..4 {
                    let f = hint_curve((k as f32 + 0.5) * 0.25, Some(h));
                    sum = sum.add(c0.lerp(c1, f));
                }
                sum.scale(0.25)
            }
        };
        acc = acc.add(mid.scale(w / period));
    }
    acc
}

fn is_uniform_stops(stops: &[(f32, RgbaColor)]) -> bool {
    stops.first().is_some_and(|first| {
        stops.iter().all(|&(_, c)| c == first.1) || stops.iter().all(|&(_, c)| c & 255 == 0)
    })
}

fn degenerate_or_uniform_radial(
    stops: &[ResolvedStop],
    rx: f32,
    ry: f32,
    repeating: bool,
) -> Option<RgbaColor> {
    if stops.iter().all(|s| s.color & 255 == 0) {
        return Some(0);
    }
    let first = stops[0].color;
    if stops.iter().all(|s| s.color == first) {
        return Some(first);
    }
    if !rx.is_finite() || !ry.is_finite() || rx <= 1e-4 || ry <= 1e-4 {
        return Some(if repeating {
            average_stops_pm(stops).to_rgba()
        } else {
            stops.last().unwrap().color
        });
    }
    if repeating && (stops.last().unwrap().pos - stops[0].pos) <= 1e-4 {
        return Some(average_stops_pm(stops).to_rgba());
    }
    None
}

fn degenerate_or_uniform_conic(stops: &[ResolvedStop], repeating: bool) -> Option<RgbaColor> {
    if stops.iter().all(|s| s.color & 255 == 0) {
        return Some(0);
    }
    let first = stops[0].color;
    if stops.iter().all(|s| s.color == first) {
        return Some(first);
    }
    if repeating && (stops.last().unwrap().pos - stops[0].pos) <= 1e-4 {
        return Some(average_stops_pm(stops).to_rgba());
    }
    None
}

/// Convert resolved stops (which may carry hints, out-of-range positions, or
/// repeating periods) into a bounded `[0.0, 1.0]` `(offset, rgba)` list for
/// `DrawOp::LinearGradient`.
fn build_linear_stops(
    resolved: &[ResolvedStop],
    repeating: bool,
    grad_len: f32,
) -> (Vec<(f32, RgbaColor)>, bool) {
    let mut limited = false;
    let first = resolved[0].pos;
    let last = resolved.last().unwrap().pos;

    if repeating {
        let period = last - first;
        if period <= 1e-4 || period * grad_len < 0.75 {
            let avg = average_stops_pm(resolved).to_rgba();
            return (vec![(0.0, avg), (1.0, avg)], false);
        }
        let unit_period = bake_hints(resolved);
        let start_k = ((0.0 - first) / period).floor() as i32;
        let end_k = ((1.0 - first) / period).ceil() as i32;
        let mut combined = Vec::new();
        for k in start_k..=end_k {
            let shift = k as f32 * period;
            if first + shift > 1.0 + 1e-4 {
                break;
            }
            if last + shift < -1e-4 {
                continue;
            }
            for &(p, c) in &unit_period {
                if combined.len() >= MAX_LINEAR_STOPS + 4 {
                    limited = true;
                    break;
                }
                combined.push((p + shift, c));
            }
            if limited {
                break;
            }
        }
        if combined.len() < 2 {
            let c0 = sample_stops_pm(resolved, 0.0, true).to_rgba();
            let c1 = sample_stops_pm(resolved, 1.0, true).to_rgba();
            return (vec![(0.0, c0), (1.0, c1)], limited);
        }
        let mut stops = slice_baked_to_unit(&combined);
        if stops.len() > MAX_LINEAR_STOPS {
            limited = true;
            stops.truncate(MAX_LINEAR_STOPS - 1);
            stops.push((1.0, sample_stops_pm(resolved, 1.0, true).to_rgba()));
        }
        return (stops, limited);
    }

    let baked = bake_hints(resolved);
    let mut stops = slice_baked_to_unit(&baked);
    if stops.len() > MAX_LINEAR_STOPS {
        limited = true;
        stops = downsample_linear_stops(resolved, MAX_LINEAR_STOPS);
    }
    (stops, limited)
}

fn bake_hints(stops: &[ResolvedStop]) -> Vec<(f32, RgbaColor)> {
    // Expand any non-midpoint color hints into piecewise-linear samples first.
    let mut baked: Vec<(f32, RgbaColor)> = Vec::with_capacity(stops.len());
    for (i, s) in stops.iter().enumerate() {
        baked.push((s.pos, s.color));
        if i + 1 < stops.len()
            && let Some(h) = s.hint_after
            && (h - 0.5).abs() > 0.01
        {
            let next = stops[i + 1];
            let span = next.pos - s.pos;
            if span > 1e-5 {
                let c0 = PmColor::from_rgba(s.color);
                let c1 = PmColor::from_rgba(next.color);
                if h <= 0.0 {
                    baked.push((s.pos, next.color));
                } else if h >= 1.0 {
                    baked.push((next.pos, s.color));
                } else {
                    // Place 4 interior samples at inverse-curve quantiles so steep hints
                    // (e.g. 5% / 95%) hit the exact 50% midpoint with low chord error
                    // and zero extra stop count.
                    const Y_KNOTS: [f32; 4] = [0.125, 0.25, 0.5, 0.75];
                    let inv_p = h.ln() / 0.5_f32.ln();
                    for y in Y_KNOTS {
                        let frac = y.powf(inv_p).clamp(0.0, 1.0);
                        let pos = s.pos + span * frac;
                        baked.push((pos, c0.lerp(c1, y).to_rgba()));
                    }
                }
            }
        }
    }
    baked
}

fn slice_baked_to_unit(baked: &[(f32, RgbaColor)]) -> Vec<(f32, RgbaColor)> {
    // Slice accurately to [0.0, 1.0] so stops outside [0, 1] keep exact endpoint colors.
    let has_out_of_range = baked.iter().any(|&(p, _)| !(0.0..=1.0).contains(&p));
    if !has_out_of_range {
        return baked.to_vec();
    }

    let mut out = Vec::with_capacity(baked.len() + 2);
    let sample_baked = |t: f32| -> RgbaColor {
        if t <= baked[0].0 {
            return baked[0].1;
        }
        for pair in baked.windows(2) {
            let (p0, c0) = pair[0];
            let (p1, c1) = pair[1];
            if t <= p1 {
                let span = p1 - p0;
                if span <= 1e-6 {
                    return c0;
                }
                let frac = ((t - p0) / span).clamp(0.0, 1.0);
                return PmColor::from_rgba(c0)
                    .lerp(PmColor::from_rgba(c1), frac)
                    .to_rgba();
            }
        }
        baked.last().unwrap().1
    };

    let c_start = sample_baked(0.0);
    let c_end = sample_baked(1.0);
    let mut has_zero = false;
    let mut has_one = false;
    for &(p, c) in baked {
        if (0.0..=1.0).contains(&p) {
            if p <= 1e-5 {
                has_zero = true;
            }
            if p >= 1.0 - 1e-5 {
                has_one = true;
            }
            out.push((p, c));
        }
    }
    if !has_zero {
        out.insert(0, (0.0, c_start));
    }
    if !has_one {
        out.push((1.0, c_end));
    }
    if out.len() == 1 {
        out.push((1.0, c_end));
    }
    out
}

fn downsample_linear_stops(resolved: &[ResolvedStop], count: usize) -> Vec<(f32, RgbaColor)> {
    let n = count.max(2);
    (0..n)
        .map(|i| {
            let t = i as f32 / (n - 1) as f32;
            (t, sample_stops_pm(resolved, t, false).to_rgba())
        })
        .collect()
}

fn has_sharp_transition(stops: &[ResolvedStop], repeating: bool) -> bool {
    if stops.windows(2).any(|w| {
        w[0].color != w[1].color
            && ((w[1].pos - w[0].pos) < 0.015
                || w[0].hint_after.is_some_and(|h| h <= 0.02 || h >= 0.98))
    }) {
        return true;
    }
    repeating && stops.first().unwrap().color != stops.last().unwrap().color
}

#[allow(clippy::too_many_arguments)]
fn rasterize_radial(
    tex_w: u32,
    tex_h: u32,
    rect_w: f32,
    rect_h: f32,
    cx: f32,
    cy: f32,
    rx: f32,
    ry: f32,
    stops: &[ResolvedStop],
    repeating: bool,
) -> Option<tiny_skia::Pixmap> {
    let mut pixmap = tiny_skia::Pixmap::new(tex_w, tex_h)?;
    let pixels = pixmap.pixels_mut();
    let step_x = rect_w / tex_w as f32;
    let step_y = rect_h / tex_h as f32;
    let inv_rx = 1.0 / rx;
    let inv_ry = 1.0 / ry;
    let supersample = has_sharp_transition(stops, repeating);

    for py in 0..tex_h {
        let row = (py * tex_w) as usize;
        let base_y = (py as f32 + 0.5) * step_y;
        for px in 0..tex_w {
            let base_x = (px as f32 + 0.5) * step_x;
            let pm = if supersample {
                let mut acc = PmColor {
                    r: 0.0,
                    g: 0.0,
                    b: 0.0,
                    a: 0.0,
                };
                for (ox, oy) in ROTATED_GRID_2X2 {
                    let nx = (base_x + ox * step_x - cx) * inv_rx;
                    let ny = (base_y + oy * step_y - cy) * inv_ry;
                    acc = acc.add(sample_stops_pm(stops, nx.hypot(ny), repeating));
                }
                acc.scale(0.25)
            } else {
                let nx = (base_x - cx) * inv_rx;
                let ny = (base_y - cy) * inv_ry;
                sample_stops_pm(stops, nx.hypot(ny), repeating)
            };
            pixels[row + px as usize] = pm.to_premultiplied_u8();
        }
    }
    Some(pixmap)
}

#[allow(clippy::too_many_arguments)]
fn rasterize_conic(
    tex_w: u32,
    tex_h: u32,
    rect_w: f32,
    rect_h: f32,
    cx: f32,
    cy: f32,
    start_deg: f32,
    stops: &[ResolvedStop],
    repeating: bool,
) -> Option<tiny_skia::Pixmap> {
    let mut pixmap = tiny_skia::Pixmap::new(tex_w, tex_h)?;
    let pixels = pixmap.pixels_mut();
    let step_x = rect_w / tex_w as f32;
    let step_y = rect_h / tex_h as f32;
    let start_turn = start_deg / 360.0;
    let c_zero = sample_stops_pm(stops, 0.0, repeating).to_rgba();
    let c_one = sample_stops_pm(stops, 0.9999, repeating).to_rgba();
    let supersample = has_sharp_transition(stops, repeating) || c_zero != c_one;
    let apex_r2 = step_x.max(step_y).powi(2);

    let eval_at = |x: f32, y: f32| -> PmColor {
        let dx = x - cx;
        let dy = y - cy;
        let turn = (dx.atan2(-dy) * std::f32::consts::FRAC_1_PI * 0.5 - start_turn).rem_euclid(1.0);
        sample_stops_pm(stops, turn, repeating)
    };

    for py in 0..tex_h {
        let row = (py * tex_w) as usize;
        let base_y = (py as f32 + 0.5) * step_y;
        for px in 0..tex_w {
            let base_x = (px as f32 + 0.5) * step_x;
            let dx = base_x - cx;
            let dy = base_y - cy;
            let near_apex = dx * dx + dy * dy <= apex_r2;
            let pm = if supersample || near_apex {
                let mut acc = PmColor {
                    r: 0.0,
                    g: 0.0,
                    b: 0.0,
                    a: 0.0,
                };
                for (ox, oy) in ROTATED_GRID_2X2 {
                    acc = acc.add(eval_at(base_x + ox * step_x, base_y + oy * step_y));
                }
                acc.scale(0.25)
            } else {
                eval_at(base_x, base_y)
            };
            pixels[row + px as usize] = pm.to_premultiplied_u8();
        }
    }
    Some(pixmap)
}

fn resolve_radial_extents(
    shape: &EndingShape<NonNegative<CSSPixelLength>, NonNegative<LengthPercentage>>,
    w: f32,
    h: f32,
    cx: f32,
    cy: f32,
) -> (f32, f32) {
    let dx_near = cx.abs().min((w - cx).abs());
    let dy_near = cy.abs().min((h - cy).abs());
    let dx_far = cx.abs().max((w - cx).abs());
    let dy_far = cy.abs().max((h - cy).abs());
    match shape {
        GenericEndingShape::Circle(circle) => {
            let r = match circle {
                GenericCircle::Radius(r) => r.0.px(),
                GenericCircle::Extent(ShapeExtent::ClosestSide | ShapeExtent::Contain) => {
                    dx_near.min(dy_near)
                }
                GenericCircle::Extent(ShapeExtent::FarthestSide) => dx_far.max(dy_far),
                GenericCircle::Extent(ShapeExtent::ClosestCorner) => dx_near.hypot(dy_near),
                GenericCircle::Extent(ShapeExtent::FarthestCorner | ShapeExtent::Cover) => {
                    dx_far.hypot(dy_far)
                }
            };
            (r, r)
        }
        GenericEndingShape::Ellipse(ellipse) => match ellipse {
            GenericEllipse::Radii(rx, ry) => (
                rx.0.resolve(CSSPixelLength::new(w)).px(),
                ry.0.resolve(CSSPixelLength::new(h)).px(),
            ),
            GenericEllipse::Extent(ShapeExtent::ClosestSide | ShapeExtent::Contain) => {
                (dx_near, dy_near)
            }
            GenericEllipse::Extent(ShapeExtent::FarthestSide) => (dx_far, dy_far),
            GenericEllipse::Extent(ShapeExtent::ClosestCorner) => (
                dx_near * std::f32::consts::SQRT_2,
                dy_near * std::f32::consts::SQRT_2,
            ),
            GenericEllipse::Extent(ShapeExtent::FarthestCorner | ShapeExtent::Cover) => (
                dx_far * std::f32::consts::SQRT_2,
                dy_far * std::f32::consts::SQRT_2,
            ),
        },
    }
}

/// Four-segment cubic Bezier approximation of an axis-aligned ellipse.
fn ellipse_path_commands(cx: f32, cy: f32, rx: f32, ry: f32) -> Vec<PathCmd> {
    const K: f32 = 0.552_284_8;
    let kx = rx * K;
    let ky = ry * K;
    vec![
        PathCmd::MoveTo(cx + rx, cy),
        PathCmd::CubicTo(cx + rx, cy + ky, cx + kx, cy + ry, cx, cy + ry),
        PathCmd::CubicTo(cx - kx, cy + ry, cx - rx, cy + ky, cx - rx, cy),
        PathCmd::CubicTo(cx - rx, cy - ky, cx - kx, cy - ry, cx, cy - ry),
        PathCmd::CubicTo(cx + kx, cy - ry, cx + rx, cy - ky, cx + rx, cy),
        PathCmd::Close,
    ]
}
