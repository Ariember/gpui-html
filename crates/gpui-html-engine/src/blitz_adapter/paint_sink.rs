//! Blitz emits device coordinates after scrolling. Paint at 1x, with the
//! prefetch origin as its scroll offset, and undo exactly that translation.
use super::text_extract::{Origins, intersect, origin_key};
use anyrender::{CustomPaint, Glyph, NormalizedCoord, Paint, PaintRef, PaintScene};
use blitz_dom::BaseDocument;
use gpui_html_protocol::{DrawOp, HtmlError, Rect, SceneSnapshot};
use peniko::{
    BlendMode, Color, Fill, FontData, Gradient, GradientKind, StyleRef,
    kurbo::{self, Affine, PathEl, Shape, Stroke},
};
use std::sync::Mutex;

// blitz-paint 0.2.1 resets process-wide layer counters at paint_scene entry.
// A concurrent reset between another scene's push and pop wraps LAYER_DEPTH
// and corrupts its clip budget. Only serialize that call, never layout or UI.
static BLITZ_PAINT: Mutex<()> = Mutex::new(());

pub(super) fn rgba(color: Color, alpha: f32) -> u32 {
    let mut c = color.components;
    c[3] *= alpha;
    u32::from_be_bytes(c.map(|v| (v.clamp(0., 1.) * 255.).round() as u8))
}

#[derive(Clone, Copy)]
struct Layer {
    clip: Rect,
    opacity: f32,
    index: usize,
}

struct Sink<'a> {
    doc: &'a BaseDocument,
    scene: &'a mut SceneSnapshot,
    origins: Origins,
    scroll: Affine,
    layers: Vec<Layer>,
    failed: bool,
}

pub(crate) fn paint(
    doc: &mut BaseDocument,
    scene: &mut SceneSnapshot,
    origins: Origins,
) -> Result<(), HtmlError> {
    let cover = scene.coverage;
    let origin = blitz_dom::Point {
        x: f64::from(cover.x),
        y: f64::from(cover.y),
    };
    doc.set_viewport_scroll(origin);
    let mut sink = Sink {
        doc,
        scene,
        origins,
        scroll: Affine::translate((origin.x, origin.y)),
        layers: Vec::new(),
        failed: false,
    };
    {
        // A panic still propagates to the worker's error boundary. No document
        // is shared here and the next call initializes the counters afresh.
        let _guard = BLITZ_PAINT
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        blitz_paint::paint_scene(
            &mut sink,
            doc,
            1.,
            cover.width.ceil() as u32,
            cover.height.ceil() as u32,
        );
    }
    if sink.failed || !sink.layers.is_empty() {
        return Err(HtmlError::EngineError("Invalid Blitz clip stack".into()));
    }
    if !sink.origins.is_empty() {
        sink.warn("UnsupportedPaint: layout text without a paint group");
    }
    // No prefetch scroll offset is exposed to normal document operations.
    doc.set_viewport_scroll(blitz_dom::Point {
        x: f64::from(scene.viewport.scroll_x),
        y: f64::from(scene.viewport.scroll_y),
    });
    Ok(())
}

impl Sink<'_> {
    fn bounds(&self, transform: Affine, shape: &impl Shape) -> Rect {
        let r = (self.scroll * transform).transform_rect_bbox(shape.bounding_box());
        Rect {
            x: r.x0 as f32,
            y: r.y0 as f32,
            width: r.width() as f32,
            height: r.height() as f32,
        }
    }
    fn clip(&self) -> Rect {
        self.layers.last().map_or(self.scene.coverage, |l| l.clip)
    }
    fn opacity(&self) -> f32 {
        self.layers.last().map_or(1., |l| l.opacity)
    }
    fn visible(&self, r: Rect) -> bool {
        intersect(self.clip(), r).is_some()
    }
    fn warn(&mut self, message: &str) {
        if !self.scene.diagnostics.iter().any(|d| d == message) {
            self.scene.diagnostics.push(message.into())
        }
    }
    fn quad(&mut self, rect: Rect, color: u32, radius: f32) {
        if color & 255 != 0 && self.visible(rect) {
            self.scene.ops.push(DrawOp::FillRect {
                rect,
                color,
                radius,
            });
        }
    }

    fn gradient(&mut self, rect: Rect, g: &Gradient) {
        let Some(first) = g.stops.first() else { return };
        let Some(last) = g.stops.last() else { return };
        let (vertical, backwards) = match g.kind {
            GradientKind::Linear(line) => {
                let d = line.end - line.start;
                let vertical = d.y.abs() >= d.x.abs();
                (vertical, if vertical { d.y < 0. } else { d.x < 0. })
            }
            _ => {
                self.warn("UnsupportedPaint: radial or sweep gradient");
                self.quad(rect, rgba(first.color.to_alpha_color(), self.opacity()), 0.);
                return;
            }
        };
        self.warn("UnsupportedPaint: gradient approximated by color bands");
        let start: Color = first.color.to_alpha_color();
        let end: Color = last.color.to_alpha_color();
        let n = 32;
        let step = (if vertical { rect.height } else { rect.width }) / n as f32;
        for i in 0..n {
            let mut t = (i as f32 + 0.5) / n as f32;
            if backwards {
                t = 1. - t
            }
            let c = Color::new(std::array::from_fn(|j| {
                start.components[j] * (1. - t) + end.components[j] * t
            }));
            let band = if vertical {
                Rect {
                    y: rect.y + i as f32 * step,
                    height: step,
                    ..rect
                }
            } else {
                Rect {
                    x: rect.x + i as f32 * step,
                    width: step,
                    ..rect
                }
            };
            self.quad(band, rgba(c, self.opacity()), 0.);
        }
    }
    fn image(&mut self, rect: Rect, custom: &CustomPaint) {
        let Some(el) = self
            .doc
            .get_node(custom.source_id as usize)
            .and_then(|n| n.element_data())
        else {
            return;
        };
        if el.name.local.as_ref() != "img" {
            self.warn("NeedsBrowser: custom paint");
            return;
        }
        self.scene.ops.push(DrawOp::Image {
            rect,
            src: el
                .attr(blitz_dom::LocalName::from("src"))
                .unwrap_or_default()
                .into(),
            alt: el
                .attr(blitz_dom::LocalName::from("alt"))
                .unwrap_or_default()
                .into(),
        });
    }

    fn solid(&mut self, shape: &impl Shape, t: Affine, rect: Rect, color: u32) {
        if color & 255 == 0 {
            return;
        }
        if shape.as_rect().is_some() || rect.width <= 1. || rect.height <= 1. {
            self.quad(rect, color, 0.);
            return;
        }
        let mut points = Vec::with_capacity(8);
        let m = self.scroll * t;
        // Flatten corners at a fixed error in CSS pixels. Large coordinates
        // fall back to the box rather than causing excessive subdivision.
        if rect.width.max(rect.height) > 65536. {
            self.warn("UnsupportedPaint: oversized path");
            self.quad(rect, color, 0.);
            return;
        }
        kurbo::flatten(shape.path_elements(0.25), 0.25, |e| {
            if let PathEl::MoveTo(p) | PathEl::LineTo(p) = e {
                let p = m * p;
                if p.is_finite() && points.len() <= 1024 {
                    points.push((p.x as f32, p.y as f32));
                }
            }
        });
        if points.len() > 1024 {
            self.warn("UnsupportedPaint: complex path");
            self.quad(rect, color, 0.);
        } else if points.len() >= 3 {
            let right = rect.x + rect.width;
            let bottom = rect.y + rect.height;
            if points
                .iter()
                .all(|&(x, y)| (x == rect.x || x == right) && (y == rect.y || y == bottom))
            {
                self.quad(rect, color, 0.);
            } else {
                self.scene.ops.push(DrawOp::Path { points, color });
            }
        }
    }
}

impl PaintScene for Sink<'_> {
    fn reset(&mut self) {
        self.scene.ops.clear();
        self.layers.clear();
        self.failed = false;
    }
    fn push_layer(
        &mut self,
        _blend: impl Into<BlendMode>,
        alpha: f32,
        transform: Affine,
        shape: &impl Shape,
    ) {
        let clip = intersect(self.clip(), self.bounds(transform, shape)).unwrap_or_default();
        let opacity = self.opacity() * alpha.clamp(0., 1.);
        if alpha != 1. {
            self.warn("UnsupportedPaint: group opacity applied per primitive")
        }
        self.layers.push(Layer {
            clip,
            opacity,
            index: self.scene.ops.len(),
        });
        self.scene.ops.push(DrawOp::PushClip(clip));
    }
    fn pop_layer(&mut self) {
        let Some(layer) = self.layers.pop() else {
            self.failed = true;
            return;
        };
        if self.scene.ops.len() == layer.index + 1 {
            self.scene.ops.pop();
        } else {
            self.scene.ops.push(DrawOp::PopClip)
        }
    }
    fn stroke<'a>(
        &mut self,
        style: &Stroke,
        t: Affine,
        brush: impl Into<PaintRef<'a>>,
        _brush_transform: Option<Affine>,
        shape: &impl Shape,
    ) {
        let Paint::Solid(c) = brush.into() else {
            self.warn("UnsupportedPaint: stroke brush");
            return;
        };
        let width = style.width as f32;
        let mut rect = self.bounds(t, shape);
        let color = rgba(c, self.opacity());
        if rect.width == 0. || rect.height == 0. {
            if rect.width == 0. {
                rect.x -= width / 2.;
                rect.width = width;
            }
            if rect.height == 0. {
                rect.y -= width / 2.;
                rect.height = width;
            }
            self.quad(rect, color, 0.);
        } else if self.visible(rect) && width.is_finite() && width > 0. {
            self.scene.ops.push(DrawOp::Border {
                rect,
                color,
                width,
                radius: 0.,
            });
        }
    }
    fn fill<'a>(
        &mut self,
        _style: Fill,
        t: Affine,
        brush: impl Into<PaintRef<'a>>,
        _brush_transform: Option<Affine>,
        shape: &impl Shape,
    ) {
        let rect = self.bounds(t, shape);
        if !self.visible(rect) {
            return;
        }
        match brush.into() {
            Paint::Solid(c) => self.solid(shape, t, rect, rgba(c, self.opacity())),
            Paint::Gradient(g) => self.gradient(rect, g),
            Paint::Custom(c) => {
                if let Some(custom) = c.downcast_ref::<CustomPaint>() {
                    self.image(rect, custom)
                } else {
                    self.warn("UnsupportedPaint: custom source")
                }
            }
            Paint::Image(_) => self.warn("ResourceDenied: unregistered bitmap"),
        }
    }
    fn draw_glyphs<'a, 's: 'a>(
        &'s mut self,
        _font: &'a FontData,
        _font_size: f32,
        _hint: bool,
        _coords: &'a [NormalizedCoord],
        _style: impl Into<StyleRef<'a>>,
        _brush: impl Into<PaintRef<'a>>,
        _alpha: f32,
        t: Affine,
        _glyph_transform: Option<Affine>,
        _glyphs: impl Iterator<Item = Glyph>,
    ) {
        // Use the first glyph callback at this content origin as a placement
        // marker. Consume our Parley runs once, never replay native glyph IDs.
        let [_, _, _, _, x, y] = (self.scroll * t).as_coeffs();
        if let Some(indices) = self.origins.remove(&origin_key((x, y))) {
            for i in indices {
                let opacity = self.opacity();
                let run = &mut self.scene.runs[i];
                run.color =
                    (run.color & !255) | (((run.color & 255) as f32 * opacity).round() as u32);
                self.scene.ops.push(DrawOp::TextRun(i));
            }
        }
    }
    fn draw_box_shadow(
        &mut self,
        t: Affine,
        rect: kurbo::Rect,
        c: Color,
        radius: f64,
        std_dev: f64,
    ) {
        self.warn("UnsupportedPaint: approximated shadow blur");
        let r = self.bounds(t, &rect);
        for i in (0..4).rev() {
            let d = std_dev as f32 * 0.3 * i as f32;
            let rect = Rect {
                x: r.x - d,
                y: r.y - d,
                width: r.width + d * 2.,
                height: r.height + d * 2.,
            };
            self.quad(
                rect,
                rgba(c, self.opacity() / 4.),
                (radius as f32 + d).max(0.),
            );
        }
    }
}
