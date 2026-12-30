//! GPUI's ContentMask takes a rectangle. A square solid child can use the
//! ancestor's rounded quad directly; other edge primitives use disjoint
//! horizontal masks in device pixels without reading back or copying textures.
use super::{Transform, corners, fill_quad};
use gpui_html_protocol::{DrawOp, Rect, RoundedClip, SceneSnapshot};
use gpui_kit::{Bounds, PaintQuad, Pixels, point, px, size};
use std::ops::Range;

fn rect(b: Bounds<Pixels>) -> Rect {
    Rect {
        x: b.left().into(),
        y: b.top().into(),
        width: b.size.width.into(),
        height: b.size.height.into(),
    }
}

pub(super) fn project(matrix: Transform, clip: RoundedClip) -> Option<RoundedClip> {
    let [a, b, c, d, _, _] = matrix.0;
    if b != 0. || c != 0. || a <= 0. || d <= 0. {
        return None;
    }
    Some(RoundedClip {
        rect: rect(matrix.bounds(clip.rect)),
        radii: clip.radii.map(|r| r * a.min(d)),
    })
}

pub(super) fn solid(
    stack: &[RoundedClip],
    visible: Bounds<Pixels>,
    color: u32,
) -> Option<PaintQuad> {
    let visible = rect(visible);
    let mut cuts = stack.iter().filter(|s| s.cuts(visible));
    let shape = cuts.next()?;
    if cuts.next().is_some() {
        return None;
    }
    let Rect {
        x,
        y,
        width,
        height,
    } = shape.rect;
    let b = Bounds::new(point(px(x), px(y)), size(px(width), px(height)));
    Some(fill_quad(b, color, corners(shape.radii, 1., b.size)))
}

#[derive(Default)]
pub(super) struct Masks {
    sets: Vec<(Range<usize>, Range<usize>)>,
    bands: Vec<Bounds<Pixels>>,
    extra: usize,
    warned: bool,
}

// Bound extra native draws across a whole prepared scene, including many
// primitives produced by one gradient. At saturation a single inscribed
// rectangle still respects the clip.
const EXTRA_DRAWS: usize = 4096;
const ROWS_PER_EDGE: usize = 24;

impl Masks {
    pub(super) fn get(&self, index: usize) -> Option<&[Bounds<Pixels>]> {
        let i = self.sets.partition_point(|(items, _)| items.end <= index);
        let (items, bands) = self.sets.get(i)?;
        items.contains(&index).then(|| &self.bands[bands.clone()])
    }

    pub(super) fn push(
        &mut self,
        items: Range<usize>,
        stack: &[RoundedClip],
        extent: Bounds<Pixels>,
        device_scale: f32,
    ) {
        if items.is_empty() || extent.is_empty() {
            return;
        }
        let r = rect(extent);
        let mut upper = r.y;
        let mut lower = r.y + r.height;
        let mut cut = false;
        for shape in stack.iter().filter(|s| s.cuts(r)) {
            cut = true;
            let [tl, tr, br, bl] = shape.radii;
            upper = upper.max(shape.rect.y + tl.max(tr));
            lower = lower.min(shape.rect.y + shape.rect.height - br.max(bl));
        }
        if !cut {
            return;
        }
        upper = upper.min(r.y + r.height);
        lower = lower.clamp(upper, r.y + r.height);
        let steps = |h: f32| ((h * device_scale).ceil() as usize).min(ROWS_PER_EDGE);
        let top = steps(upper - r.y);
        let bottom = steps(r.y + r.height - lower);
        let passes = (top + bottom + usize::from(lower > upper)).saturating_sub(1) * items.len();
        let start = self.bands.len();
        if self.extra + passes > EXTRA_DRAWS {
            if !self.warned {
                self.warned = true;
                eprintln!("gpui-html: rounded clip draw budget reached; using inscribed masks");
            }
            self.band(stack, r, r.y, r.y + r.height, true);
        } else {
            self.extra += passes;
            for (y0, y1, n) in [
                (r.y, upper, top),
                (upper, lower, 1),
                (lower, r.y + r.height, bottom),
            ] {
                for row in 0..n {
                    let at = |i: usize| y0 + (y1 - y0) * (i as f32 / n as f32);
                    let wide = (y1 - y0) * device_scale > n as f32;
                    self.band(stack, r, at(row), at(row + 1), wide);
                }
            }
        }
        self.sets.push((items, start..self.bands.len()));
    }

    fn band(&mut self, stack: &[RoundedClip], r: Rect, y0: f32, y1: f32, inset: bool) {
        if y1 <= y0 {
            return;
        }
        let (mut left, mut right) = (r.x, r.x + r.width);
        for shape in stack {
            let (l, h) = shape.span(if inset { y0 } else { y0 + (y1 - y0) * 0.5 });
            left = left.max(l);
            right = right.min(h);
            if inset {
                let (l, h) = shape.span(y1);
                left = left.max(l);
                right = right.min(h);
            }
        }
        if right > left {
            self.bands.push(Bounds::new(
                point(px(left), px(y0)),
                size(px(right - left), px(y1 - y0)),
            ));
        }
    }
}

pub(super) fn extent(
    scene: &SceneSnapshot,
    op: &DrawOp,
    matrix: Transform,
    clip: Bounds<Pixels>,
) -> Bounds<Pixels> {
    match op {
        DrawOp::Image { rect, .. }
        | DrawOp::FillRect { rect, .. }
        | DrawOp::Border { rect, .. }
        | DrawOp::LinearGradient { rect, .. }
        | DrawOp::PlaceholderText { rect, .. } => clip.intersect(&matrix.bounds(*rect)),
        DrawOp::TextRun(i) if scene.runs[*i].shadows.is_empty() => {
            clip.intersect(&matrix.bounds(scene.runs[*i].rect).dilate(px(2.)))
        }
        _ => clip,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shape() -> RoundedClip {
        RoundedClip {
            rect: Rect {
                x: 10.,
                y: 20.,
                width: 100.,
                height: 100.,
            },
            radii: [20.; 4],
        }
    }

    #[test]
    fn offset_fill_reuses_ancestor_contour_and_inner_cells_do_not_need_masks() {
        let c = shape();
        let extent = Bounds::new(point(px(12.), px(22.)), size(px(40.), px(28.)));
        let q = solid(&[c], extent, 0x123456ff).unwrap();
        assert_eq!(q.bounds.origin, point(px(10.), px(20.)));
        assert_eq!(q.corner_radii.top_left, px(20.));
        let inner = Bounds::new(point(px(50.), px(40.)), size(px(30.), px(12.)));
        assert!(solid(&[c], inner, 0x123456ff).is_none());
        let mut masks = Masks::default();
        masks.push(0..1, &[c], inner, 1.);
        assert!(masks.get(0).is_none());
    }

    #[test]
    fn image_and_text_masks_partition_the_edge_without_double_painting() {
        let c = shape();
        let mut masks = Masks::default();
        let image = Bounds::new(point(px(12.), px(22.)), size(px(95.), px(42.)));
        masks.push(1..4, &[c], image, 1.);
        let bands = masks.get(1).unwrap();
        assert!(bands.len() > 1 && bands.len() <= ROWS_PER_EDGE + 1);
        assert!(masks.get(0).is_none() && masks.get(4).is_none());
        assert_eq!(bands, masks.get(3).unwrap());
        for y in 22..64 {
            for x in 12..107 {
                let (x, y) = (x as f32 + 0.5, y as f32 + 0.5);
                assert_eq!(
                    bands.iter().filter(|b| rect(**b).contains(x, y)).count(),
                    usize::from(c.contains(x, y))
                );
            }
        }
    }

    #[test]
    fn large_radius_and_high_dpi_stay_bounded_and_fail_closed_under_pressure() {
        let shape = project(Transform([2., 0., 0., 2., -8., -16.]), shape()).unwrap();
        assert_eq!(shape.radii, [40.; 4]);
        let mut masks = Masks::default();
        let extent = Bounds::new(point(px(12.), px(24.)), size(px(200.), px(200.)));
        masks.push(0..1, &[shape], extent, 2.);
        assert!(masks.get(0).unwrap().len() <= 2 * ROWS_PER_EDGE + 1);
        masks.push(1..1001, &[shape], extent, 2.);
        let fallback = masks.get(1000).unwrap();
        assert_eq!(fallback.len(), 1);
        assert!(!shape.cuts(rect(fallback[0])));
        assert!(masks.extra <= EXTRA_DRAWS);
    }
}
