//! A transformed box is a contour, not its axis-aligned envelope.
//! Build rounded corners in layout space, then map every point (including
//! Bézier controls). Even-odd contours preserve unequal and missing sides.
use super::{BorderLineStyle, Rect, Transform};
use gpui_kit::{FillOptions, FillRule, LineCap, Path, PathBuilder, PathStyle, StrokeOptions, px};

impl Transform {
    pub(super) fn needs_path(self) -> bool {
        let [a, b, c, d, _, _] = self.0;
        b.abs() > 1e-6 || c.abs() > 1e-6 || a < 0. || d < 0. || (a - d).abs() > 1e-6
    }

    pub(super) fn box_path(
        self,
        rect: Rect,
        radii: [f32; 4],
        border: Option<([f32; 4], BorderLineStyle)>,
    ) -> Option<Path> {
        let mut builder = PathBuilder::fill().with_style(PathStyle::Fill(FillOptions {
            fill_rule: FillRule::EvenOdd,
        }));
        if let Some((widths, style)) = border {
            let width = widths.iter().copied().fold(0., f32::max);
            let w = width * self.0[0].hypot(self.0[1]);
            if !w.is_finite() || w <= 0. {
                return None;
            }
            let inset = |builder: &mut PathBuilder, fraction: f32| {
                let [t, r, b, l] = widths.map(|v| v * fraction);
                let inner = Rect {
                    x: rect.x + l,
                    y: rect.y + t,
                    width: rect.width - l - r,
                    height: rect.height - t - b,
                };
                let mut corners = radii;
                for (radius, delta) in
                    corners
                        .iter_mut()
                        .zip([t.max(l), t.max(r), b.max(r), b.max(l)])
                {
                    *radius = (*radius - delta).max(0.);
                }
                self.contour(builder, inner, corners);
            };
            if matches!(style, BorderLineStyle::Dashed | BorderLineStyle::Dotted) {
                let dotted = style == BorderLineStyle::Dotted;
                let dash = if dotted {
                    [px(0.01), px((w * 2.).max(2.5))]
                } else {
                    [px((w * 3.).max(1.)), px((w * 2.).max(1.))]
                };
                builder = PathBuilder::stroke(px(w))
                    .with_style(PathStyle::Stroke(StrokeOptions {
                        line_width: w,
                        line_cap: if dotted {
                            LineCap::Round
                        } else {
                            LineCap::Butt
                        },
                        ..Default::default()
                    }))
                    .dash_array(&dash);
                if widths.iter().all(|&side| side > 0.) {
                    inset(&mut builder, 0.5);
                } else {
                    let x = rect.x;
                    let y = rect.y;
                    let r = x + rect.width;
                    let b = y + rect.height;
                    let h = width * 0.5;
                    for (side, (x0, y0, x1, y1)) in widths.into_iter().zip([
                        (x, y + h, r, y + h),
                        (r - h, y, r - h, b),
                        (r, b - h, x, b - h),
                        (x + h, b, x + h, y),
                    ]) {
                        if side > 0. {
                            builder.move_to(self.map(x0, y0));
                            builder.line_to(self.map(x1, y1));
                        }
                    }
                }
            } else {
                self.contour(&mut builder, rect, radii);
                if style == BorderLineStyle::Double && w >= 3. {
                    inset(&mut builder, 1. / 3.);
                    inset(&mut builder, 2. / 3.);
                }
                inset(&mut builder, 1.);
            }
        } else {
            self.contour(&mut builder, rect, radii);
        }
        builder.build().ok()
    }

    fn contour(self, path: &mut PathBuilder, rect: Rect, radii: [f32; 4]) {
        if rect.width <= 0. || rect.height <= 0. {
            return;
        }
        const K: f32 = 0.552_284_8;
        let x = rect.x;
        let y = rect.y;
        let r = x + rect.width;
        let b = y + rect.height;
        let [tl, tr, br, bl] = radii.map(|v| v.min(0.5 * rect.width.min(rect.height)));
        path.move_to(self.map(x + tl, y));
        for (cx, cy, dx, dy, radius) in [
            (r, y, 1., 0., tr),
            (r, b, 0., 1., br),
            (x, b, -1., 0., bl),
            (x, y, 0., -1., tl),
        ] {
            path.line_to(self.map(cx - dx * radius, cy - dy * radius));
            if radius > 0. {
                let k = radius * (1. - K);
                path.cubic_bezier_to(
                    self.map(cx - dy * radius, cy + dx * radius),
                    self.map(cx - dx * k, cy - dy * k),
                    self.map(cx - dy * k, cy + dx * k),
                );
            }
        }
        path.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skew_and_rotation_use_projected_paths_for_fills_and_each_border_style() {
        let rect = Rect {
            x: 30.,
            y: 40.,
            width: 100.,
            height: 24.,
        };
        let base = Transform([1.25, 0., 0., 1.25, 100., -20.]);
        assert!(!base.needs_path());
        for local in [[0., 1., -1., 0., 150., 0.], [1., 0., 0.5, 1., 0., 0.]] {
            let matrix = base.then_local(local);
            assert!(matrix.needs_path());
            let radii = [4., 6., 8., 0.];
            assert!(matrix.box_path(rect, radii, None).is_some());
            for style in [
                BorderLineStyle::Solid,
                BorderLineStyle::Double,
                BorderLineStyle::Dashed,
                BorderLineStyle::Dotted,
            ] {
                for widths in [[3.; 4], [0., 0., 3., 0.]] {
                    assert!(
                        matrix
                            .box_path(rect, radii, Some((widths, style)))
                            .is_some()
                    );
                }
            }
        }
    }
}
