//! Static inline SVG. Only geometry, text and local gradient paints cross the
//! DOM boundary. Raster output uses the host's existing image pool and limits.
use base64::{Engine, engine::general_purpose::STANDARD};
use blitz_dom::{Node, util::ToColorColor};
use gpui_html_protocol::{DrawOp, ImageFit, PathCmd, Rect, SceneSnapshot};
use resvg::{tiny_skia, usvg};
use std::sync::{Arc, LazyLock};

const LIMIT: &str = "ResourceLimit: inline SVG";
const UNSUPPORTED: &str = "NeedsBrowser: unsupported inline SVG";
const MAX_XML: usize = 128 * 1024;
const MAX_OUTPUT: usize = 2 * 1024 * 1024;
type Result<T> = std::result::Result<T, &'static str>;

#[derive(Default)]
pub(super) struct Budget {
    count: usize,
    bytes: usize,
    pixels: usize,
}

#[derive(Default)]
struct Source {
    xml: String,
    nodes: usize,
    text_bytes: usize,
    has_text: bool,
}

fn handled_by_layout(prop: &str) -> bool {
    matches!(
        prop,
        "width" | "height" | "max-width" | "max-height" | "min-width" | "min-height"
    ) || matches!(prop, "display" | "vertical-align" | "margin" | "overflow")
        || matches!(prop, "color" | "opacity" | "transform")
}

fn presentation(name: &str, value: &str) -> Result<()> {
    match name {
        "opacity" | "color" | "fill" | "fill-opacity" | "fill-rule" | "stroke" | "stroke-width"
        | "stroke-opacity" | "stroke-linecap" | "stroke-linejoin" | "stroke-miterlimit"
        | "stop-color" | "stop-opacity" | "font-family" | "font-size" | "font-weight"
        | "font-style" | "text-anchor" | "dominant-baseline" | "visibility" | "display" => {}
        _ => return Err(UNSUPPORTED),
    }
    if value.contains(['\\', '/', '@', '{', '}', ':']) {
        return Err(UNSUPPORTED);
    }
    if value.to_ascii_lowercase().contains("url") {
        let id = value
            .strip_prefix("url(#")
            .and_then(|s| s.strip_suffix(')'));
        if !matches!(name, "fill" | "stroke")
            || !id.is_some_and(|id| {
                !id.is_empty()
                    && id
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"_-.".contains(&c))
            })
        {
            return Err(UNSUPPORTED);
        }
    }
    Ok(())
}

impl Source {
    fn escape(&mut self, value: &str) -> Result<()> {
        for c in value.chars() {
            if self.xml.len() >= MAX_XML {
                return Err(LIMIT);
            }
            match c {
                '&' => self.xml.push_str("&amp;"),
                '<' => self.xml.push_str("&lt;"),
                '>' => self.xml.push_str("&gt;"),
                '"' => self.xml.push_str("&quot;"),
                _ => self.xml.push(c),
            }
        }
        Ok(())
    }

    fn write(&mut self, node: &Node, depth: usize) -> Result<()> {
        self.nodes += 1;
        if self.nodes > 1024 || depth > 24 || self.xml.len() > MAX_XML {
            return Err(LIMIT);
        }
        if let Some(text) = node.text_data() {
            let text: &str = &text.content;
            if !text.trim().is_empty() {
                self.text_bytes += text.len();
                if self.text_bytes > 4096 {
                    return Err(LIMIT);
                }
                self.escape(text)?;
            }
            return Ok(());
        }
        let Some(el) = node.element_data() else {
            return Ok(());
        };
        let tag = el.name.local.as_ref();
        self.has_text |= tag == "text";
        if depth != 0 {
            match tag {
                "path" | "rect" | "line" | "circle" | "ellipse" | "polyline" | "polygon" | "g"
                | "defs" | "linearGradient" | "radialGradient" | "stop" | "text" | "tspan"
                | "title" | "desc" => {}
                _ => return Err(UNSUPPORTED),
            }
            self.xml.push('<');
            self.xml.push_str(tag);
        }
        for attr in el.attrs() {
            let name = attr.name.local.as_ref();
            let value = attr.value.trim();
            if value.len() > MAX_XML {
                return Err(LIMIT);
            }
            // The outer box and computed color are owned by Blitz.
            if depth == 0 && matches!(name, "width" | "height" | "color") {
                continue;
            }
            if matches!(
                name,
                "xmlns" | "xlink" | "class" | "role" | "focusable" | "version"
            ) || name.starts_with("aria-")
                || name.starts_with("data-")
            {
                continue;
            }
            match name {
                "viewBox" | "preserveAspectRatio" | "id" | "d" | "points" | "width" | "height" => {}
                "x" | "y" | "x1" | "y1" | "x2" | "y2" | "cx" | "cy" | "r" | "rx" | "ry" => {}
                "fx" | "fy" | "dx" | "dy" | "transform" | "gradientUnits" | "gradientTransform"
                | "offset" | "spreadMethod" => {}
                "style" => {
                    self.xml.push_str(" style=\"");
                    for decl in value.split(';').map(str::trim).filter(|s| !s.is_empty()) {
                        let (prop, v) = decl.split_once(':').ok_or(UNSUPPORTED)?;
                        let (prop, v) = (prop.trim(), v.trim());
                        if depth == 0 && handled_by_layout(prop) {
                            continue;
                        }
                        presentation(prop, v)?;
                        self.xml.push_str(prop);
                        self.xml.push(':');
                        self.escape(v)?;
                        self.xml.push(';');
                    }
                    self.xml.push('"');
                    continue;
                }
                _ => presentation(name, value)?,
            }
            self.xml.push(' ');
            self.xml.push_str(name);
            self.xml.push_str("=\"");
            self.escape(value)?;
            self.xml.push('"');
        }
        self.xml.push('>');
        for &child in &node.children {
            self.write(&node.tree()[child], depth + 1)?;
        }
        self.xml.push_str("</");
        self.xml.push_str(tag);
        self.xml.push('>');
        Ok(())
    }

    fn parse(node: &Node, rect: Rect) -> Result<usvg::Tree> {
        let color = node.primary_styles().map_or(0x000000ff, |style| {
            super::paint_sink::rgba(style.clone_color().as_color_color(), 1.)
        });
        let mut source = Self {
            xml: format!(
                r##"<svg xmlns="http://www.w3.org/2000/svg" width="{}" height="{}" color="#{color:08x}""##,
                rect.width, rect.height
            ),
            ..Default::default()
        };
        source.write(node, 0)?;
        if source.xml.len() > MAX_XML {
            return Err(LIMIT);
        }
        let mut options = usvg::Options {
            image_href_resolver: usvg::ImageHrefResolver {
                resolve_data: Box::new(|_, _, _| None),
                resolve_string: Box::new(|_, _| None),
            },
            ..Default::default()
        };
        if source.has_text {
            static FONTS: LazyLock<Arc<usvg::fontdb::Database>> = LazyLock::new(|| {
                let mut fonts = usvg::fontdb::Database::new();
                fonts.load_system_fonts();
                Arc::new(fonts)
            });
            options.fontdb = FONTS.clone();
        }
        usvg::Tree::from_str(&source.xml, &options).map_err(|_| UNSUPPORTED)
    }
}

#[derive(Default)]
struct Geometry<'a> {
    paths: Vec<&'a usvg::Path>,
    segments: usize,
    layers: f32,
    raster: bool,
}

impl<'a> Geometry<'a> {
    fn inspect(&mut self, group: &'a usvg::Group, scale: f32) -> Result<()> {
        if group.should_isolate() {
            let b = group.abs_layer_bounding_box();
            self.layers += (b.width() * scale + 6.) * (b.height() * scale + 6.);
            if self.layers > 2_097_152. {
                return Err(LIMIT);
            }
            self.raster = true;
        }
        for child in group.children() {
            let bounds = child.abs_stroke_bounding_box();
            if [bounds.left(), bounds.top(), bounds.right(), bounds.bottom()]
                .iter()
                .any(|c| !c.is_finite() || c.abs() > 65_536.)
            {
                return Err(LIMIT);
            }
            match child {
                usvg::Node::Group(g) => self.inspect(g, scale)?,
                usvg::Node::Text(text) => {
                    self.raster = true;
                    self.inspect(text.flattened(), scale)?;
                }
                usvg::Node::Path(p) if p.is_visible() => {
                    self.segments += p.data().len();
                    if self.segments > 32_768 {
                        return Err(LIMIT);
                    }
                    self.paths.push(p);
                }
                usvg::Node::Path(_) => {}
                usvg::Node::Image(_) => return Err(UNSUPPORTED),
            }
        }
        Ok(())
    }

    fn vectors(&self, rect: Rect, opacity: f32) -> Option<Vec<DrawOp>> {
        if self.raster || self.segments > 1024 || self.paths.len() > 64 {
            return None;
        }
        let mut ops = vec![DrawOp::PushClip(rect)];
        for path in &self.paths {
            let transform = path.abs_transform().post_translate(rect.x, rect.y);
            let mut append = |data: tiny_skia::Path, paint: &usvg::Paint, alpha: f32| {
                let usvg::Paint::Color(c) = paint else {
                    return None;
                };
                let data = data.transform(transform)?;
                let commands = data
                    .segments()
                    .map(|seg| {
                        use tiny_skia::PathSegment::*;
                        match seg {
                            MoveTo(p) => PathCmd::MoveTo(p.x, p.y),
                            LineTo(p) => PathCmd::LineTo(p.x, p.y),
                            QuadTo(a, p) => PathCmd::QuadTo(a.x, a.y, p.x, p.y),
                            CubicTo(a, b, p) => PathCmd::CubicTo(a.x, a.y, b.x, b.y, p.x, p.y),
                            Close => PathCmd::Close,
                        }
                    })
                    .collect();
                ops.push(DrawOp::Path {
                    commands,
                    color: u32::from_be_bytes([
                        c.red,
                        c.green,
                        c.blue,
                        (alpha * opacity * 255.).round() as u8,
                    ]),
                    stroke_width: None,
                    dash: Vec::new(),
                });
                Some(())
            };
            if path.paint_order() != usvg::PaintOrder::FillAndStroke {
                return None;
            }
            if let Some(fill) = path.fill() {
                if fill.rule() != usvg::FillRule::NonZero {
                    return None;
                }
                append(path.data().clone(), fill.paint(), fill.opacity().get())?;
            }
            if let Some(stroke) = path.stroke() {
                // Outline before transforming so cap, join and skew survive GPUI's
                // round-only stroke primitive.
                let outline = path.data().stroke(&stroke.to_tiny_skia(), 1.)?;
                append(outline, stroke.paint(), stroke.opacity().get())?;
            }
        }
        ops.push(DrawOp::PopClip);
        Some(ops)
    }
}

impl Budget {
    fn draw(
        &mut self,
        node: &Node,
        rect: Rect,
        opacity: f32,
        scene: &mut SceneSnapshot,
    ) -> Result<()> {
        self.count += 1;
        if self.count > 256 || self.bytes >= MAX_OUTPUT || rect.width.max(rect.height) > 16_384. {
            return Err(LIMIT);
        }
        let tree = Source::parse(node, rect)?;
        let scale = (scene.viewport.zoom * scene.viewport.scale)
            .min(1024. / rect.width.max(rect.height))
            .min((524_288. / (rect.width * rect.height)).sqrt());
        let width = (rect.width * scale).ceil() as u32;
        let height = (rect.height * scale).ceil() as u32;
        let sx = width as f32 / rect.width;
        let sy = height as f32 / rect.height;
        let mut geometry = Geometry::default();
        geometry.inspect(tree.root(), sx.max(sy))?;
        if geometry.paths.is_empty() {
            return Err(UNSUPPORTED);
        }
        if let Some(ops) = geometry.vectors(rect, opacity) {
            self.bytes += ops.len() * size_of::<DrawOp>()
                + ops
                    .iter()
                    .map(|op| match op {
                        DrawOp::Path { commands, .. } => commands.capacity() * size_of::<PathCmd>(),
                        _ => 0,
                    })
                    .sum::<usize>();
            if self.bytes > MAX_OUTPUT {
                return Err(LIMIT);
            }
            scene.ops.extend(ops);
            return Ok(());
        }

        self.pixels += width as usize * height as usize + geometry.layers.ceil() as usize;
        if self.pixels > 2_097_152 {
            return Err(LIMIT);
        }
        let mut pixmap = tiny_skia::Pixmap::new(width, height).ok_or(LIMIT)?;
        let transform = tiny_skia::Transform::from_scale(sx, sy);
        resvg::render(&tree, transform, &mut pixmap.as_mut());
        let png = pixmap.encode_png().map_err(|_| UNSUPPORTED)?;
        let prefix = "data:image/png;base64,";
        let len = prefix.len() + png.len().div_ceil(3) * 4;
        self.bytes += len + size_of::<DrawOp>();
        if self.bytes > MAX_OUTPUT {
            return Err(LIMIT);
        }
        let mut src = String::with_capacity(len);
        src.push_str(prefix);
        STANDARD.encode_string(png, &mut src);
        scene.ops.push(DrawOp::Image {
            rect,
            src,
            opacity,
            radii: [0.; 4],
            object_fit: ImageFit::Fill,
            object_position: [0.5; 2],
            alt: "SVG".into(),
        });
        Ok(())
    }
}

pub(super) fn paint(
    node: &Node,
    rect: Rect,
    opacity: f32,
    scene: &mut SceneSnapshot,
    budget: &mut Budget,
) {
    if rect.valid()
        && rect.width > 0.
        && rect.height > 0.
        && let Err(reason) = budget.draw(node, rect, opacity, scene)
        && !scene.diagnostics.iter().any(|s| s == reason)
    {
        scene.diagnostics.push(reason.into());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Document;
    use gpui_html_protocol::{HtmlTheme, Viewport};

    fn render(content: &str) -> SceneSnapshot {
        let html = format!(r#"<svg width="40" height="20" viewBox="0 0 20 10">{content}</svg>"#);
        render_html(&html)
    }

    fn render_html(html: &str) -> SceneSnapshot {
        let view = Viewport::default();
        let theme = HtmlTheme::default();
        Document::new(html, &view, &theme)
            .unwrap()
            .render(Default::default(), &view, &theme)
            .unwrap()
    }

    #[test]
    fn author_box_overrides_svg_attributes_and_text_is_rasterized() {
        let scene = render_html(
            r#"<style>svg { width: 120px; height: 36px; opacity: 0.5 }</style>
            <svg width="10" height="10"><rect width="10" height="10" style="fill: red"/>
            <text x="12" y="22">A &amp; B</text></svg>"#,
        );
        let (rect, opacity, png) = scene
            .ops
            .iter()
            .find_map(|op| match op {
                DrawOp::Image {
                    rect, opacity, src, ..
                } => Some((rect, opacity, src.strip_prefix("data:image/png;base64,")?)),
                _ => None,
            })
            .unwrap_or_else(|| panic!("{:?}", scene.diagnostics));
        assert_eq!((rect.width, rect.height, *opacity), (120., 36., 0.5));
        let pixmap = tiny_skia::Pixmap::decode_png(&STANDARD.decode(png).unwrap()).unwrap();
        assert_eq!(pixmap.pixel(1, 1).unwrap().red(), 255);
        assert!(
            pixmap
                .pixels()
                .iter()
                .enumerate()
                .any(|(i, p)| i % 120 > 12 && p.alpha() > 0)
        );
    }

    #[test]
    fn solid_icon_preserves_viewbox_and_stroke() {
        let scene = render(r#"<path d="M1 1H9V8Z" fill="red" stroke="blue"/>"#);
        let paths: Vec<_> = scene
            .ops
            .iter()
            .filter_map(|op| match op {
                DrawOp::Path {
                    commands, color, ..
                } => Some((commands, *color)),
                _ => None,
            })
            .collect();
        assert_eq!(paths.len(), 2, "{:?}", scene.diagnostics);
        assert_eq!(paths[0].1, 0xff0000ff);
        assert_eq!(paths[1].1, 0x0000ffff);
        assert!(
            matches!(paths[0].0[..], [PathCmd::MoveTo(x, _), PathCmd::LineTo(end, _), ..] if end - x == 16.)
        );
    }

    #[test]
    fn gradient_becomes_a_local_png_at_display_size() {
        let scene = render(
            r#"<defs><linearGradient id="g">
            <stop stop-color="red"/><stop offset="1" stop-color="blue"/>
            </linearGradient></defs><rect width="20" height="10" fill="url(#g)"/>"#,
        );
        let src = scene
            .ops
            .iter()
            .find_map(|op| match op {
                DrawOp::Image { src, .. } => src.strip_prefix("data:image/png;base64,"),
                _ => None,
            })
            .unwrap_or_else(|| panic!("{:?}", scene.diagnostics));
        let pixmap = tiny_skia::Pixmap::decode_png(&STANDARD.decode(src).unwrap()).unwrap();
        assert_eq!((pixmap.width(), pixmap.height()), (40, 20));
        assert!(pixmap.pixel(0, 0).unwrap().red() > 240);
        assert!(pixmap.pixel(39, 0).unwrap().blue() > 240);
    }

    #[test]
    fn rejects_excessive_scene_work_and_large_intermediate_layers() {
        let icon = "<svg width='2' height='2'><rect width='2' height='2'/></svg>";
        let scene = render_html(&icon.repeat(257));
        assert_eq!(
            scene
                .ops
                .iter()
                .filter(|op| matches!(op, DrawOp::Path { .. }))
                .count(),
            256
        );
        assert!(scene.diagnostics.iter().any(|s| s == LIMIT));

        let scene = render("<g opacity='0.4'><rect width='4096' height='4096'/></g>");
        assert!(scene.diagnostics.iter().any(|s| s == LIMIT));
        assert!(
            !scene
                .ops
                .iter()
                .any(|op| matches!(op, DrawOp::Image { .. }))
        );
    }

    #[test]
    fn rejects_active_content_references_and_excessive_depth_before_emitting() {
        let nested = format!("{}{}", "<g>".repeat(25), "</g>".repeat(25));
        for (suffix, reason) in [
            ("<script>alert(1)</script>", UNSUPPORTED),
            ("<use href='#g'/>", UNSUPPORTED),
            ("<image href='local.png'/>", UNSUPPORTED),
            ("<filter/>", UNSUPPORTED),
            ("<path onload='x()'/>", UNSUPPORTED),
            ("<rect fill='url(https://example.org/paint)'/>", UNSUPPORTED),
            ("<rect style='fill:url(local.svg#x)'/>", UNSUPPORTED),
            (&nested, LIMIT),
        ] {
            let scene = render(&format!("<rect width='5' height='6'/>{suffix}"));
            assert!(
                scene.diagnostics.iter().any(|s| s == reason),
                "{suffix} {:?}",
                scene.diagnostics
            );
            assert!(
                !scene
                    .ops
                    .iter()
                    .any(|op| matches!(op, DrawOp::Path { .. } | DrawOp::Image { .. }))
            );
        }
    }
}
