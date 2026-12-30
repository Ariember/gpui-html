use gpui_html_protocol::{SceneSnapshot, Viewport};
use gpui_kit::*;

/// A scrollbar is a projection of document scroll. No nested GPUI scroll
/// container is involved, including while the user drags a thumb.
#[derive(Clone, Copy)]
pub(super) struct Thumb {
    pub bounds: Bounds<Pixels>,
    horizontal: bool,
    css_per_pixel: f32,
}

impl Thumb {
    pub fn visible(
        panel: Bounds<Pixels>,
        scene: &SceneSnapshot,
        v: Viewport,
    ) -> impl Iterator<Item = Self> {
        [false, true].into_iter().filter_map(move |horizontal| {
            let (page, total, offset, extent) = if horizontal {
                (v.width, scene.doc_width, v.scroll_x, panel.size.width)
            } else {
                (v.height, scene.doc_height, v.scroll_y, panel.size.height)
            };
            let track = f32::from(extent) - 12.;
            if total <= page || track <= 24. || page <= 0. {
                return None;
            }
            let len = (track * page / total).max(24.);
            let css_per_pixel = (total - page) / (track - len);
            let pos = px(3. + offset.clamp(0., total - page) / css_per_pixel);
            let bounds = if horizontal {
                Bounds::new(
                    point(panel.left() + pos, panel.bottom() - px(8.)),
                    size(px(len), px(6.)),
                )
            } else {
                Bounds::new(
                    point(panel.right() - px(8.), panel.top() + pos),
                    size(px(6.), px(len)),
                )
            };
            Some(Self {
                bounds,
                horizontal,
                css_per_pixel,
            })
        })
    }

    pub fn drag(self, start: Point<Pixels>, v: Viewport, end: Point<Pixels>) -> (f32, f32) {
        let delta = end - start;
        if self.horizontal {
            (
                v.scroll_x + f32::from(delta.x) * self.css_per_pixel,
                v.scroll_y,
            )
        } else {
            (
                v.scroll_x,
                v.scroll_y + f32::from(delta.y) * self.css_per_pixel,
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Bounds, Point, SceneSnapshot, Thumb, point, px, size};
    #[test]
    fn thumb_uses_projected_scroll_without_replacing_snapshot() {
        let scene = SceneSnapshot {
            doc_height: 1800.,
            ..Default::default()
        };
        let panel = Bounds::new(point(px(0.), px(0.)), size(px(960.), px(600.)));
        let mut live = scene.viewport;
        live.scroll_y = 100.;
        let thumb = Thumb::visible(panel, &scene, live).next().unwrap();
        assert!((f32::from(thumb.bounds.top()) - (3. + 588. / 18.)).abs() < 0.01);
        assert_eq!(scene.viewport.scroll_y, 0.);
    }

    #[test]
    fn minimum_thumb_reaches_both_document_endpoints() {
        let scene = SceneSnapshot {
            doc_height: 250_000.,
            ..Default::default()
        };
        let panel = Bounds::new(point(px(0.), px(0.)), size(px(960.), px(600.)));
        let thumb = Thumb::visible(panel, &scene, scene.viewport)
            .next()
            .unwrap();
        let (_, end) = thumb.drag(Point::default(), scene.viewport, point(px(0.), px(564.)));
        assert!((end - 249400.).abs() < 0.1);
    }
}
