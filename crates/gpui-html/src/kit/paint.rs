//! Prepare Kit primitives for one clipped, immutable scene. Device scale is
//! applied by GPUI, never by our CSS-to-logical coordinate transform.
use super::{images::Images, selection::Lines};
use gpui_html_protocol::{DrawOp, HtmlTheme, Rect, SceneSnapshot, Viewport};
use gpui_kit::*;
use std::{collections::HashSet, ops::Range, rc::Rc, sync::Arc};

#[derive(Clone, Copy)]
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

enum Primitive {
    Quad(PaintQuad),
    Path(Path, u32),
    Text(usize),
    Image(Bounds<Pixels>, Arc<RenderImage>),
    Placeholder(Bounds<Pixels>, String),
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
        let mut pending = Vec::new();
        for op in &scene.ops {
            let scale = matrix.0[0].hypot(matrix.0[1]);
            let primitive = match op {
                DrawOp::PushClip(r) => {
                    clips.push(clip);
                    clip = clip.intersect(&matrix.bounds(*r));
                    continue;
                }
                DrawOp::PopClip => {
                    let Some(parent) = clips.pop() else { break };
                    clip = parent;
                    continue;
                }
                DrawOp::PushTransform(m) => {
                    transforms.push(matrix);
                    matrix = matrix.then_local(*m);
                    continue;
                }
                DrawOp::PopTransform => {
                    let Some(parent) = transforms.pop() else {
                        break;
                    };
                    matrix = parent;
                    continue;
                }
                _ if clip.is_empty() => continue,
                DrawOp::FillRect {
                    rect,
                    color,
                    radius,
                } => {
                    let bounds = matrix.bounds(*rect);
                    if !clip.intersects(&bounds) {
                        continue;
                    }
                    Primitive::Quad(fill(bounds, rgba(*color)).corner_radii(px(scale * radius)))
                }
                DrawOp::Border {
                    rect,
                    color,
                    width,
                    radius,
                } => {
                    let bounds = matrix.bounds(*rect);
                    if !clip.intersects(&bounds) {
                        continue;
                    }
                    Primitive::Quad(
                        outline(bounds, rgba(*color), BorderStyle::default())
                            .corner_radii(px(scale * radius))
                            .border_widths(px(scale * width)),
                    )
                }
                DrawOp::Path { points, color } => {
                    let Some((&(x, y), rest)) = points.split_first() else {
                        continue;
                    };
                    let mut builder = PathBuilder::fill();
                    builder.move_to(matrix.map(x, y));
                    for &(x, y) in rest {
                        builder.line_to(matrix.map(x, y));
                    }
                    builder.close();
                    let Ok(path) = builder.build() else {
                        eprintln!("gpui-html: unsupported path");
                        continue;
                    };
                    Primitive::Path(path, *color)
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
                    let Some(index) = lines.shape(run, b, baseline, clip, window, cx) else {
                        continue;
                    };
                    Primitive::Text(index)
                }
                DrawOp::Image { rect, src, alt } => {
                    let b = matrix.bounds(*rect);
                    if !clip.intersects(&b) {
                        continue;
                    }
                    if let Some(data) = scene.images.get(src) {
                        visible.insert(data.id.clone());
                        pending.push((items.len(), b, data));
                    }
                    Primitive::Placeholder(b, alt.clone())
                }
            };
            items.push((clip, primitive));
        }
        // Retire textures before allocating a replacement on a fast scroll.
        images.retain(&visible, window);
        if images.bytes() > budget {
            // A runtime budget cut also applies to images that did not scroll.
            images.retain(&HashSet::new(), window);
        }
        for (i, b, data) in pending {
            if let Some(image) = images.upload(data, budget) {
                items[i].1 = Primitive::Image(b, image);
            } else if let Primitive::Placeholder(_, text) = &mut items[i].1 {
                text.insert_str(0, "图片超出限制 · ");
            }
        }
        Self {
            items,
            lines: Rc::new(lines),
        }
    }

    pub fn paint(
        self,
        selection: Option<Range<usize>>,
        theme: &HtmlTheme,
        window: &mut Window,
        cx: &mut App,
    ) {
        for (bounds, item) in self.items {
            window.with_content_mask(Some(ContentMask { bounds }), |window| match item {
                Primitive::Quad(quad) => window.paint_quad(quad),
                Primitive::Path(path, color) => window.paint_path(path, rgba(color)),
                Primitive::Text(index) => {
                    if let Some(range) = &selection
                        && let Some(rect) = self.lines.highlight(index, range)
                    {
                        window.paint_quad(fill(rect, rgba(theme.selection)));
                    }
                    if self.lines.runs[index]
                        .layout()
                        .paint_foreground(window, cx)
                        .is_err()
                    {
                        eprintln!("gpui-html: text paint failed");
                    }
                }
                Primitive::Image(b, image) => {
                    if window
                        .paint_image(b, b, Corners::default(), image, 0, false)
                        .is_err()
                    {
                        placeholder(b, "图片绘制失败", theme, window, cx);
                    }
                }
                Primitive::Placeholder(b, alt) => placeholder(b, &alt, theme, window, cx),
            });
        }
    }
}

pub(crate) fn placeholder(
    bounds: Bounds<Pixels>,
    alt: &str,
    theme: &HtmlTheme,
    window: &mut Window,
    cx: &mut App,
) {
    window.paint_quad(outline(bounds, rgba(theme.border), BorderStyle::default()));
    let text: SharedString = if alt.is_empty() {
        "图片不可用".into()
    } else {
        alt.replace(['\r', '\n'], " ").into()
    };
    let mut run = window.text_style().to_run(text.len());
    run.color = rgba(theme.muted).into();
    let line = window.text_system().shape_line(text, px(14.), &[run], None);
    window.with_content_mask(Some(ContentMask { bounds }), |window| {
        if line
            .paint(
                bounds.origin + point(px(4.), px(0.)),
                bounds.size.height,
                TextAlign::Left,
                None,
                window,
                cx,
            )
            .is_err()
        {
            eprintln!("gpui-html: image alt text paint failed");
        }
    });
}

#[cfg(test)]
mod tests {
    use super::{Bounds, Rect, Transform, Viewport, point, px, size};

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
}
