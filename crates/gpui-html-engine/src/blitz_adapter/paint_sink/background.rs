//! CSS bitmap layers share the image resolver, texture cache and decode limits
//! with replaced elements. Only tiles intersecting the current band are emitted.
use super::{
    super::DOCUMENT_BASE, BackgroundSize, ComputedValues, DrawOp, ImageFit, Length, Lpa, Painter,
    Rect, inherit_rounded_clip, intersect,
};
use gpui_html_protocol::MAX_HTML;
use style::{
    properties::generated::longhands::background_attachment::single_value::computed_value::T as Attachment,
    values::specified::background::BackgroundRepeatKeyword as Repeat,
};

pub(super) struct Layer {
    pub origin: Rect,
    pub clip: Rect,
    pub radii: [f32; 4],
    pub opacity: f32,
}

// Only paths resolved within the synthetic document root are eligible. The host
// still validates percent encoding, path components, and allowed data: payloads.
fn source(url: &str) -> Option<&str> {
    if url.starts_with("data:image/") {
        return Some(url);
    }
    let path = url.strip_prefix(DOCUMENT_BASE)?.split(['?', '#']).next()?;
    (!path.is_empty() && !path.starts_with('/') && !path.contains([':', '\\'])).then_some(path)
}

fn tile_size(
    size: &BackgroundSize,
    origin: Rect,
    natural: impl FnOnce() -> Option<(u32, u32)>,
) -> Option<(f32, f32)> {
    let dimensions = || {
        natural()
            .filter(|&(w, h)| w > 0 && h > 0)
            .map(|(w, h)| (w as f32, h as f32))
    };
    match size {
        BackgroundSize::Cover | BackgroundSize::Contain => {
            let (w, h) = dimensions()?;
            let (sx, sy) = (origin.width / w, origin.height / h);
            let scale = if matches!(size, BackgroundSize::Cover) {
                sx.max(sy)
            } else {
                sx.min(sy)
            };
            Some((w * scale, h * scale))
        }
        BackgroundSize::ExplicitSize { width, height } => {
            let width = match width {
                Lpa::Auto => None,
                Lpa::LengthPercentage(v) => Some(v.0.resolve(Length::new(origin.width)).px()),
            };
            let height = match height {
                Lpa::Auto => None,
                Lpa::LengthPercentage(v) => Some(v.0.resolve(Length::new(origin.height)).px()),
            };
            match (width, height) {
                (Some(w), Some(h)) => Some((w, h)),
                (None, None) => dimensions(),
                (Some(width), None) => dimensions().map(|(w, h)| (width, width * h / w)),
                (None, Some(height)) => dimensions().map(|(w, h)| (height * w / h, height)),
            }
        }
    }
}

// Derive the first visible tile directly, even when the CSS offset is huge or
// the page is scrolled far from the origin. Never walk offscreen repetitions.
fn span(first: f32, step: f32, start: f32, extent: f32, repeat: bool) -> (f32, usize) {
    if !repeat {
        return (
            first,
            usize::from(first < start + extent && first + step > start),
        );
    }
    let offset = (start - first).rem_euclid(step);
    (start - offset, ((extent + offset) / step).ceil() as usize)
}

impl Painter<'_> {
    fn background_diagnostic(&mut self, message: &str) {
        if !self.scene.diagnostics.iter().any(|d| d == message) {
            self.scene.diagnostics.push(message.into());
        }
    }

    pub(super) fn paint_background_url(
        &mut self,
        style: &ComputedValues,
        idx: usize,
        url: Option<&str>,
        layer: Layer,
    ) {
        let Some(src) = url.and_then(source) else {
            self.background_diagnostic("ResourceDenied: background-image");
            return;
        };
        let bg = style.get_background();
        let repeat = &bg.background_repeat.0[idx % bg.background_repeat.0.len()];
        if !matches!(repeat.0, Repeat::Repeat | Repeat::NoRepeat)
            || !matches!(repeat.1, Repeat::Repeat | Repeat::NoRepeat)
            || bg.background_attachment.0[idx % bg.background_attachment.0.len()]
                != Attachment::Scroll
        {
            self.background_diagnostic("NeedsBrowser: background attachment or repeat");
            return;
        }
        let Some(visible) = intersect(self.clip(), layer.clip) else {
            return;
        };
        let size = &bg.background_size.0[idx % bg.background_size.0.len()];
        let x = &bg.background_position_x.0[idx % bg.background_position_x.0.len()];
        let y = &bg.background_position_y.0[idx % bg.background_position_y.0.len()];
        let origin = layer.origin;
        let mut repeat_x = repeat.0 == Repeat::Repeat;
        let mut repeat_y = repeat.1 == Repeat::Repeat;
        let mut fit = ImageFit::Fill;
        let mut position = [0.; 2];

        // A single percentage-positioned cover/contain layer can use the native
        // image fit directly, preserving rounded corners without header I/O.
        let native = origin == layer.clip
            && (matches!(size, BackgroundSize::Cover)
                || (matches!(size, BackgroundSize::Contain) && !repeat_x && !repeat_y))
            && [x, y].iter().all(|p| {
                p.to_percentage()
                    .is_some_and(|v| (0.0..=1.0).contains(&v.0))
            });
        let tile = if native {
            fit = if matches!(size, BackgroundSize::Cover) {
                ImageFit::Cover
            } else {
                ImageFit::Contain
            };
            position = [x, y].map(|p| p.resolve(Length::new(1.)).px());
            repeat_x = false;
            repeat_y = false;
            origin
        } else if let Some((width, height)) = tile_size(size, origin, || (self.image_sizes)(src)) {
            Rect {
                x: origin.x + x.resolve(Length::new(origin.width - width)).px(),
                y: origin.y + y.resolve(Length::new(origin.height - height)).px(),
                width,
                height,
            }
        } else {
            self.background_diagnostic("NeedsBrowser: background image dimensions unavailable");
            return;
        };
        if !tile.valid() || tile.width == 0. || tile.height == 0. {
            return;
        }
        let (left, cols) = span(tile.x, tile.width, visible.x, visible.width, repeat_x);
        let (top, rows) = span(tile.y, tile.height, visible.y, visible.height, repeat_y);
        if cols == 0 || rows == 0 {
            return;
        }
        // Each DrawOp owns its URL, which may itself be a large data URI.
        // Bound aggregate expansion to one input document, including clip ops.
        let bytes = rows
            .saturating_mul(cols)
            .saturating_mul(size_of::<DrawOp>() + src.len())
            .saturating_add(2 * size_of::<DrawOp>());
        if bytes > MAX_HTML - self.background_bytes {
            self.background_diagnostic("ResourceLimit: background image tiles");
            return;
        }
        self.background_bytes += bytes;
        let push_idx = self.scene.ops.len();
        self.push_clip(layer.clip, layer.radii);
        for row in 0..rows {
            for col in 0..cols {
                let rect = Rect {
                    x: left + col as f32 * tile.width,
                    y: top + row as f32 * tile.height,
                    ..tile
                };
                self.scene.ops.push(DrawOp::Image {
                    rect,
                    radii: inherit_rounded_clip(rect, [0.; 4], Some((layer.clip, layer.radii))),
                    object_fit: fit,
                    object_position: position,
                    opacity: layer.opacity,
                    src: src.to_owned(),
                    alt: String::new(),
                });
            }
        }
        self.pop_clip(push_idx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Document;
    use gpui_html_protocol::{HtmlTheme, SceneHeader, SceneSnapshot, Viewport};

    fn render(
        background: &str,
        mut sizes: impl FnMut(&str) -> Option<(u32, u32)>,
    ) -> SceneSnapshot {
        let view = Viewport::default();
        let theme = HtmlTheme::default();
        let html = format!(
            r#"<body style="margin:0"><div style="width:100px;height:40px;border-radius:4px;opacity:.5;background:{background}"></div>"#
        );
        Document::new(&html, &view, &theme)
            .unwrap()
            .render_with_image_sizes(SceneHeader::default(), &view, &theme, &mut sizes)
            .unwrap()
    }

    #[test]
    fn cover_preserves_position_clip_opacity_and_order() {
        let scene = render(
            "linear-gradient(red,blue), url(./assets/cover.png) right center / cover no-repeat green",
            |_| panic!("native cover does not require header metadata"),
        );
        let index = scene
            .ops
            .iter()
            .position(|op| {
                matches!(op,
                    DrawOp::Image {
                        src, object_fit: ImageFit::Cover, object_position: [1., 0.5],
                        opacity: 0.5, radii, ..
                    } if src == "assets/cover.png" && *radii == [4.; 4]
                )
            })
            .unwrap();
        assert!(matches!(scene.ops[index - 1], DrawOp::PushClip(_)));
        assert!(matches!(scene.ops[index + 1], DrawOp::PopClip));
        assert!(
            scene.ops[index + 2..]
                .iter()
                .any(|op| matches!(op, DrawOp::LinearGradient { .. }))
        );
    }

    #[test]
    fn repeat_x_emits_only_visible_tiles_with_natural_aspect_ratio() {
        let mut queries = 0;
        let scene = render("url(a.png) 10px bottom / 25% auto repeat-x", |src| {
            assert_eq!(src, "a.png");
            queries += 1;
            Some((50, 20))
        });
        assert_eq!(queries, 1);
        let tiles: Vec<_> = scene
            .ops
            .iter()
            .filter_map(|op| match op {
                DrawOp::Image { rect, .. } => Some(*rect),
                _ => None,
            })
            .collect();
        assert_eq!(tiles.len(), 5);
        for (i, rect) in tiles.iter().enumerate() {
            assert_eq!(
                *rect,
                Rect {
                    x: i as f32 * 25. - 15.,
                    y: 30.,
                    width: 25.,
                    height: 10.
                }
            );
        }
    }

    #[test]
    fn default_repeat_uses_intrinsic_size_and_a_bounded_number_of_ops() {
        let scene = render("url(a.png)", |_| Some((20, 10)));
        assert_eq!(
            scene
                .ops
                .iter()
                .filter(|op| matches!(op, DrawOp::Image { .. }))
                .count(),
            20
        );
        let scene = render("url(a.png) 0 0 / .01px .01px repeat", |_| panic!());
        assert!(
            !scene
                .ops
                .iter()
                .any(|op| matches!(op, DrawOp::Image { .. }))
        );
        assert!(
            scene
                .diagnostics
                .iter()
                .any(|d| d.contains("ResourceLimit: background image tiles"))
        );
    }

    #[test]
    fn denied_urls_never_reach_host_or_scene() {
        let scene = render(
            "url(https://example.invalid/a.png), url(//example.invalid/b.png), url(file:///x.png), url(/outside.png), url(../outside.png)",
            |_| panic!("unauthorized URL"),
        );
        assert!(
            !scene
                .ops
                .iter()
                .any(|op| matches!(op, DrawOp::Image { .. }))
        );
        assert!(
            scene
                .diagnostics
                .iter()
                .any(|d| d.contains("ResourceDenied: background-image"))
        );
    }

    #[test]
    fn linked_css_resolves_relative_to_the_sheet_and_tiles_from_document_origin() {
        let view = Viewport {
            width: 100.,
            height: 100.,
            scroll_y: 215.,
            ..Viewport::default()
        };
        let theme = HtmlTheme::default();
        let mut doc = Document::new_with_resources(
            r#"<link rel="stylesheet" href="css/base.css"><body style="height:1000px"></body>"#,
            &view,
            &theme,
            |href, _, _| {
                assert_eq!(href, "css/base.css");
                Ok("html{background:url(textures/grid.png) 0 0 / 100% 40px repeat-y}".into())
            },
            |_| None,
        )
        .unwrap();
        let scene = doc.render(SceneHeader::default(), &view, &theme).unwrap();
        assert_eq!(scene.coverage.y, 165.);
        let tiles = scene
            .ops
            .iter()
            .filter_map(|op| match op {
                DrawOp::Image { src, rect, .. } if src == "css/textures/grid.png" => Some(rect.y),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(tiles, [160., 200., 240., 280., 320., 360.]);
    }

    #[test]
    fn unsupported_attachment_and_spacing_are_diagnosed_before_lookup() {
        for css in ["url(a.png) fixed", "url(a.png) space", "url(a.png) round"] {
            let scene = render(css, |_| panic!("unsupported background"));
            assert!(
                scene
                    .diagnostics
                    .iter()
                    .any(|d| d.contains("NeedsBrowser: background attachment or repeat"))
            );
        }
    }
}
