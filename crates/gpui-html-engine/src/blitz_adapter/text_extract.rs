//! Parley's UTF-8 text, including its own whitespace collapsing, is the source
//! of truth for copy and search. Glyph ids never cross the rendering boundary.
use blitz_dom::{
    BaseDocument, Node,
    node::{ListItemLayoutPosition, Marker, TextBrush},
    util::ToColorColor,
};
use gpui_html_protocol::*;
use parley::{Layout, Line};
use std::{collections::HashMap, ops::Range, sync::Arc};
use style::properties::generated::longhands::visibility::computed_value::T as Visibility;
use style::values::computed::{
    Overflow, TextDecorationLine,
    font::{FontStyle, GenericFontFamily, SingleFontFamily},
};
use style::values::specified::ui::PointerEvents;
use unicode_segmentation::UnicodeSegmentation;

type Point = (f64, f64);
pub(super) type Origins = HashMap<(i64, i64), Vec<usize>>;
pub(super) fn origin_key((x, y): Point) -> (i64, i64) {
    // Recover exact paragraph groups after subtracting and re-adding scroll.
    ((x * 4096.).round() as i64, (y * 4096.).round() as i64)
}

pub(super) fn intersect(a: Rect, b: Rect) -> Option<Rect> {
    let x = a.x.max(b.x);
    let y = a.y.max(b.y);
    let width = (a.x + a.width).min(b.x + b.width) - x;
    let height = (a.y + a.height).min(b.y + b.height) - y;
    (a.valid() && b.valid() && width > 0. && height > 0.).then_some(Rect {
        x,
        y,
        width,
        height,
    })
}

#[derive(Clone, Copy)]
enum Kind {
    Paragraph,
    Control,
    Marker,
}

#[derive(Clone, Copy)]
struct Block {
    node: usize,
    origin: Point,
    clip: Rect,
    start: usize,
    kind: Kind,
}

#[derive(Clone, Copy)]
struct LineRef {
    block: usize,
    line: usize,
    top: f32,
    bottom: f32,
}

struct BoxRef {
    node: usize,
    rect: Rect,
    clip: Rect,
}

#[derive(Default)]
pub(crate) struct LayoutIndex {
    pub anchors: HashMap<String, f32>,
    text: Arc<str>,
    lines: Vec<LineRef>,
    blocks: Vec<Block>,
    boxes: Vec<BoxRef>,
    offsets: Vec<(usize, f32)>,
    width: f32,
    height: f32,
    max_line_height: f32,
    diagnostics: Vec<String>,
}

impl LayoutIndex {
    pub fn new(doc: &BaseDocument, view: &Viewport) -> Result<Self, HtmlError> {
        let mut index = Self {
            width: view.width,
            height: view.height,
            ..Default::default()
        };
        let mut text = String::new();
        let clip = Rect {
            x: 0.,
            y: 0.,
            width: f32::MAX,
            height: f32::MAX,
        };
        index.visit(doc.root_element(), (0., 0.), clip, &mut text)?;
        index.text = text.into();
        index.lines.sort_by(|a, b| a.top.total_cmp(&b.top));
        Ok(index)
    }

    fn diagnostic(&mut self, message: &str) {
        if !self.diagnostics.iter().any(|d| d == message) {
            self.diagnostics.push(message.into())
        }
    }

    fn visit(
        &mut self,
        node: &Node,
        parent: Point,
        clip: Rect,
        text: &mut String,
    ) -> Result<(), HtmlError> {
        let Some(el) = node.element_data() else {
            return Ok(());
        };
        let Some(style) = node.primary_styles() else {
            return Ok(());
        };
        if matches!(node.style.display, taffy::Display::None)
            || style.get_inherited_box().visibility != Visibility::Visible
            || style.get_effects().opacity <= 0.
            || (el.name.local.as_ref() == "input"
                && el.attr(blitz_dom::LocalName::from("type")) == Some("hidden"))
        {
            return Ok(());
        }
        let l = node.unrounded_layout;
        let x = parent.0 + f64::from(l.location.x);
        let y = parent.1 + f64::from(l.location.y);
        let rect = Rect {
            x: x as f32,
            y: y as f32,
            width: l.size.width,
            height: l.size.height,
        };
        if !rect.valid() {
            self.diagnostic("UnsupportedPaint: invalid layout geometry");
            return Ok(());
        }
        let right = (rect.x + rect.width).min(clip.x + clip.width);
        let bottom = (rect.y + rect.height).min(clip.y + clip.height);
        if right.is_finite() {
            self.width = self.width.max(right)
        }
        if bottom.is_finite() {
            self.height = self.height.max(bottom)
        }
        if let Some(id) = el.attr(blitz_dom::LocalName::from("id")) {
            self.anchors.entry(id.into()).or_insert(rect.y);
        }
        if matches!(
            el.name.local.as_ref(),
            "video" | "audio" | "canvas" | "svg" | "iframe"
        ) {
            self.diagnostic("NeedsBrowser: embedded or vector content");
        }
        if el.name.local.as_ref() == "link"
            && el.attr(blitz_dom::LocalName::from("rel")) == Some("stylesheet")
        {
            self.diagnostic("ResourceDenied: external stylesheet");
        }

        let pointer = style.clone_pointer_events() != PointerEvents::None;
        if pointer
            && !node.is_anonymous()
            && (is_target(node)
                || el.attr(blitz_dom::LocalName::from("id")).is_some()
                || matches!(style.clone_overflow_x(), Overflow::Auto | Overflow::Scroll)
                || matches!(style.clone_overflow_y(), Overflow::Auto | Overflow::Scroll))
        {
            self.boxes.push(BoxRef {
                node: node.id,
                rect,
                clip,
            });
        }

        let border = node.final_layout.border;
        let padding = node.final_layout.padding;
        let origin = (x - node.scroll_offset.x, y - node.scroll_offset.y);
        let content = (
            origin.0 + f64::from(border.left) + f64::from(padding.left),
            origin.1 + f64::from(border.top) + f64::from(padding.top),
        );
        let clip = if style.clone_overflow_x() != Overflow::Visible
            || style.clone_overflow_y() != Overflow::Visible
        {
            let inner = Rect {
                x: rect.x + border.left,
                y: rect.y + border.top,
                width: rect.width - border.left - border.right,
                height: rect.height - border.top - border.bottom,
            };
            intersect(clip, inner).unwrap_or_default()
        } else {
            clip
        };
        let mut block = Block {
            node: node.id,
            origin: content,
            clip,
            start: 0,
            kind: Kind::Paragraph,
        };

        let paragraph = el
            .inline_layout_data
            .as_deref()
            .filter(|_| node.flags.is_inline_root());
        if let Some(item) = el.list_item_data.as_deref()
            && let ListItemLayoutPosition::Outside(marker) = &item.position
        {
            let (prefix, pad) = match &item.marker {
                Marker::String(s) => (s.clone(), 0.0),
                Marker::Char(ch) => (ch.to_string(), 8.0),
            };
            let baseline = paragraph
                .and_then(|p| p.layout.get(0))
                .zip(marker.get(0))
                .map_or(0., |(body, mark)| {
                    body.metrics().baseline - mark.metrics().baseline
                });
            let pos = (
                content.0 - f64::from(marker.full_width() + pad),
                content.1 + f64::from(baseline),
            );
            self.add_block(
                node,
                Block {
                    origin: pos,
                    kind: Kind::Marker,
                    ..block
                },
                marker,
                &prefix,
                text,
            )?;
            if !text.ends_with(' ') {
                text.push(' ');
            }
        }
        if let Some(p) = paragraph {
            self.add_block(node, block, &p.layout, &p.text, text)?;
        }
        if let Some(input) = el.text_input_data()
            && let Some(layout) = input.editor.try_layout()
            && el.attr(blitz_dom::LocalName::from("type")) != Some("password")
        {
            block.kind = Kind::Control;
            self.add_block(node, block, layout, input.editor.raw_text(), text)?;
        }
        if let Some(children) = node.layout_children.borrow().as_ref() {
            for &child in children {
                self.visit(node.with(child), origin, clip, text)?;
            }
        }
        Ok(())
    }

    fn add_block(
        &mut self,
        node: &Node,
        mut block: Block,
        layout: &Layout<TextBrush>,
        source: &str,
        text: &mut String,
    ) -> Result<(), HtmlError> {
        if source.is_empty() {
            return Ok(());
        }
        if !text.is_empty()
            && !text.ends_with('\n')
            && !self
                .blocks
                .last()
                .is_some_and(|b| matches!(b.kind, Kind::Marker) && b.node == block.node)
        {
            text.push('\n');
        }
        if text.len() + source.len() > MAX_HTML * 2 {
            return Err(HtmlError::ResourceLimit(
                "Rendered text exceeds 4 MiB".into(),
            ));
        }
        block.start = text.len();
        text.push_str(source);
        let index = self.blocks.len();
        self.blocks.push(block);
        for (line_idx, line) in layout.lines().enumerate() {
            let m = line.metrics();
            let top = block.origin.1 as f32 + m.min_coord;
            let bottom = block.origin.1 as f32 + m.max_coord;
            if !top.is_finite() || !bottom.is_finite() {
                continue;
            }
            // Inline elements such as <pre><span id="line-0742"> do not
            // have Taffy boxes. Map their first Parley line to an anchor.
            if matches!(block.kind, Kind::Paragraph) {
                for item in line.items() {
                    let parley::PositionedLayoutItem::GlyphRun(glyphs) = item else {
                        continue;
                    };
                    let mut cursor = Some(glyphs.style().brush.id);
                    while let Some(id) = cursor.filter(|&id| id != node.id) {
                        let Some(span) = node.tree().get(id) else {
                            break;
                        };
                        if let Some(anchor) = span
                            .element_data()
                            .and_then(|el| el.attr(blitz_dom::LocalName::from("id")))
                            && !self.anchors.contains_key(anchor)
                        {
                            self.anchors.insert(anchor.to_owned(), top);
                        }
                        cursor = span.parent;
                    }
                }
            }
            self.offsets
                .push((block.start + line.text_range().start, top));
            self.max_line_height = self.max_line_height.max(bottom - top);
            self.width = self.width.max(
                (block.origin.0 as f32 + m.offset + m.advance).min(block.clip.x + block.clip.width),
            );
            self.height = self
                .height
                .max(bottom.min(block.clip.y + block.clip.height));
            self.lines.push(LineRef {
                block: index,
                line: line_idx,
                top,
                bottom,
            });
        }
        Ok(())
    }

    pub fn find(&self, query: &str, after: usize) -> Option<(Range<usize>, f32)> {
        if query.is_empty() {
            return None;
        }
        let pos = after + self.text.get(after..)?.find(query)?;
        let index = self
            .offsets
            .partition_point(|(byte, _)| *byte <= pos)
            .saturating_sub(1);
        Some((pos..pos + query.len(), self.offsets.get(index)?.1))
    }

    pub fn extract(
        &self,
        doc: &BaseDocument,
        header: SceneHeader,
        epoch: u64,
        mut view: Viewport,
        theme: &HtmlTheme,
    ) -> Result<(SceneSnapshot, Origins), HtmlError> {
        view.scroll_x = view.scroll_x.clamp(0., (self.width - view.width).max(0.));
        view.scroll_y = view.scroll_y.clamp(0., (self.height - view.height).max(0.));
        let y = (view.scroll_y - view.height * 0.5).max(0.);
        let bottom = (view.scroll_y + view.height * 1.5).min(self.height);
        let coverage = Rect {
            x: view.scroll_x,
            y,
            width: view.width,
            height: bottom - y,
        };
        let title = doc
            .find_title_node()
            .map(|n| n.text_content().chars().take(512).collect())
            .unwrap_or_default();
        let mut scene = SceneSnapshot {
            header,
            viewport: view,
            coverage,
            doc_width: self.width,
            doc_height: self.height,
            text: self.text.clone(),
            title,
            diagnostics: self.diagnostics.clone(),
            ..Default::default()
        };
        let mut origins = Origins::new();
        for item in &self.boxes {
            if let Some(clip) = intersect(coverage, item.clip)
                && intersect(clip, item.rect).is_some()
            {
                hit(
                    &mut scene,
                    &doc.tree()[item.node],
                    item.rect,
                    clip,
                    epoch,
                    "",
                )?;
            }
        }
        let start = self
            .lines
            .partition_point(|line| line.top < y - self.max_line_height);
        for item in self.lines[start..]
            .iter()
            .take_while(|l| l.top < bottom)
            .filter(|l| l.bottom > y)
        {
            let block = self.blocks[item.block];
            let Some(clip) = intersect(coverage, block.clip) else {
                continue;
            };
            if clip.y >= item.bottom || clip.y + clip.height <= item.top {
                continue;
            }
            let node = &doc.tree()[block.node];
            let Some(el) = node.element_data() else {
                continue;
            };
            let layout = match block.kind {
                Kind::Paragraph => el.inline_layout_data.as_deref().map(|p| &p.layout),
                Kind::Control => el.text_input_data().and_then(|i| i.editor.try_layout()),
                Kind::Marker => el
                    .list_item_data
                    .as_deref()
                    .and_then(|i| match &i.position {
                        ListItemLayoutPosition::Outside(l) => Some(l.as_ref()),
                        _ => None,
                    }),
            };
            if let Some(line) = layout.and_then(|layout| layout.get(item.line)) {
                let first = scene.runs.len();
                let mut extraction = ExtractLine {
                    doc,
                    theme,
                    block,
                    epoch,
                    clip,
                    scene: &mut scene,
                };
                extraction.append(line)?;
                if scene.runs.len() > first {
                    origins
                        .entry(origin_key(block.origin))
                        .or_default()
                        .extend(first..scene.runs.len());
                }
            }
        }
        Ok((scene, origins))
    }
}

fn is_target(node: &Node) -> bool {
    node.element_data().is_some_and(|el| {
        matches!(
            el.name.local.as_ref(),
            "a" | "button" | "input" | "textarea" | "img" | "select"
        )
    })
}

fn hit(
    scene: &mut SceneSnapshot,
    node: &Node,
    rect: Rect,
    clip: Rect,
    epoch: u64,
    text: &str,
) -> Result<(), HtmlError> {
    if node
        .primary_styles()
        .is_some_and(|s| s.clone_pointer_events() == PointerEvents::None)
    {
        return Ok(());
    }
    let mut target = node;
    while !is_target(target) {
        let Some(parent) = target.parent else {
            target = node;
            break;
        };
        target = target.with(parent);
    }
    let Some(el) = target.element_data() else {
        return Ok(());
    };
    let kind = match el.name.local.as_ref() {
        "a" => SemanticKind::Link,
        "button" => SemanticKind::Button,
        "img" => SemanticKind::Image,
        "input" | "textarea" | "select" => SemanticKind::Input,
        _ if !text.is_empty() => SemanticKind::Text,
        _ => SemanticKind::Other,
    };
    let label = match kind {
        SemanticKind::Input if el.attr(blitz_dom::LocalName::from("type")) == Some("password") => {
            String::new()
        }
        SemanticKind::Input => el
            .attr(blitz_dom::LocalName::from("value"))
            .unwrap_or_default()
            .to_owned(),
        SemanticKind::Image => el
            .attr(blitz_dom::LocalName::from("alt"))
            .unwrap_or_default()
            .to_owned(),
        SemanticKind::Link | SemanticKind::Button => el
            .attr(blitz_dom::LocalName::from("aria-label"))
            .map(str::to_owned)
            .unwrap_or_else(|| {
                if text.is_empty() {
                    target.text_content()
                } else {
                    text.to_owned()
                }
            }),
        _ => text.chars().take(256).collect(),
    };
    // A single large href / aria-label can cover thousands of styled spans.
    // Bound duplication before cloning it again into each visible hit region.
    let href = el.attr(blitz_dom::LocalName::from("href"));
    let id = el
        .attr(blitz_dom::LocalName::from("id"))
        .unwrap_or_default();
    scene.estimated_bytes +=
        size_of::<HitRegion>() + id.len() + href.map_or(0, str::len) + label.capacity();
    if scene.estimated_bytes > 4 * 1024 * 1024 {
        return Err(HtmlError::ResourceLimit(format!(
            "visible hit data: {} bytes",
            scene.estimated_bytes
        )));
    }
    scene.hits.push(HitRegion {
        node: NodeKey {
            generation: scene.header.stamp.generation,
            id: target.id,
            epoch,
        },
        rect,
        clip,
        kind,
        href: href.map(str::to_owned),
        id: id.to_owned(),
        label,
    });
    Ok(())
}

struct ExtractLine<'a> {
    doc: &'a BaseDocument,
    theme: &'a HtmlTheme,
    block: Block,
    epoch: u64,
    clip: Rect,
    scene: &'a mut SceneSnapshot,
}

impl ExtractLine<'_> {
    fn append(&mut self, line: Line<'_, TextBrush>) -> Result<(), HtmlError> {
        let m = line.metrics();
        for run in line.runs() {
            // Only the first visual cluster needs a Parley positional lookup.
            // Subsequent advances already include spacing and justification.
            let Some(first) = run.visual_clusters().next() else {
                continue;
            };
            let mut x = self.block.origin.0 as f32 + first.visual_offset().unwrap_or(m.offset);
            let mut clusters = run.visual_clusters().peekable();
            while let Some(first) = clusters.next() {
                let id = first.first_style().brush.id;
                let mut range = first.text_range();
                let left = x;
                let mut stops = vec![(
                    range.start,
                    if run.is_rtl() { x + first.advance() } else { x },
                )];
                x += first.advance();
                while let Some(c) = clusters.next_if(|c| c.first_style().brush.id == id) {
                    let bytes = c.text_range();
                    if !c.is_hard_line_break() {
                        stops.push((bytes.start, if run.is_rtl() { x + c.advance() } else { x }));
                        range.start = range.start.min(bytes.start);
                        range.end = range.end.max(bytes.end);
                    }
                    x += c.advance();
                }
                let area = Rect {
                    x: left,
                    y: self.block.origin.1 as f32 + m.min_coord,
                    width: x - left,
                    height: m.max_coord - m.min_coord,
                };
                if intersect(area, self.clip).is_none() {
                    continue;
                }
                let range = (self.block.start + range.start)..(self.block.start + range.end);
                let Some(source) = self.scene.text.get(range.clone()) else {
                    return Err(HtmlError::EngineError("Invalid Parley UTF-8 range".into()));
                };
                if source.is_empty() || source == "\n" {
                    continue;
                }
                let text = source.to_owned();
                if run.is_rtl() {
                    stops.reverse()
                }
                let mut carets = Vec::new();
                let mut graphemes = text.grapheme_indices(true).map(|(i, _)| i).peekable();
                for (byte, cx) in stops {
                    let offset = byte + self.block.start - range.start;
                    while graphemes.next_if(|i| *i < offset).is_some() {}
                    if graphemes.next_if_eq(&offset).is_some() {
                        carets.push((offset, cx - left))
                    }
                }
                carets.push((text.len(), if run.is_rtl() { 0. } else { area.width }));
                let node = self
                    .doc
                    .get_node(id)
                    .unwrap_or_else(|| &self.doc.tree()[self.block.node]);
                let Some(style) = node.primary_styles() else {
                    continue;
                };
                let font = style.get_font();
                let family = match font.font_family.families.list.first() {
                    Some(SingleFontFamily::FamilyName(n)) => n.name.to_string(),
                    Some(SingleFontFamily::Generic(GenericFontFamily::Monospace)) => {
                        self.theme.mono.clone()
                    }
                    Some(SingleFontFamily::Generic(GenericFontFamily::Serif)) => {
                        "Times New Roman".into()
                    }
                    _ => self.theme.font.clone(),
                };
                let color = super::paint_sink::rgba(style.clone_color().as_color_color(), 1.);
                let underline = style
                    .get_text()
                    .text_decoration_line
                    .contains(TextDecorationLine::UNDERLINE);
                hit(self.scene, node, area, self.clip, self.epoch, &text)?;
                self.scene.runs.push(TextRun {
                    rect: area,
                    baseline: self.block.origin.1 as f32 + m.baseline,
                    text,
                    range,
                    family,
                    size: run.font_size(),
                    weight: font.font_weight.value() as u16,
                    italic: font.font_style != FontStyle::NORMAL,
                    underline,
                    rtl: run.is_rtl(),
                    color,
                    clusters: carets,
                });
            }
        }
        Ok(())
    }
}
