//! Parley's UTF-8 text, including its own whitespace collapsing, is the source
//! of truth for copy and search. Glyph ids never cross the rendering boundary.
use super::font_match::resolve_font_stack;
use blitz_dom::{
    BaseDocument, Node,
    node::{ListItemLayoutPosition, Marker, TextBrush},
    util::ToColorColor,
};
use gpui_html_protocol::*;
use parley::{Layout, Line};
use std::{
    collections::{HashMap, HashSet},
    ops::Range,
    sync::Arc,
};
use style::properties::generated::longhands::{
    font_variant_caps::computed_value::T as FontVariantCaps,
    position::computed_value::T as Position,
    text_decoration_style::computed_value::T as StyloTextDecorationStyle,
    text_wrap_mode::computed_value::T as TextWrapMode, visibility::computed_value::T as Visibility,
};
use style::values::computed::{
    CSSPixelLength, Length, Overflow, TextDecorationLine, font::FontStyle,
};
use style::values::generics::{color::GenericColor, image::GenericImage, position::GenericInset};
use style::values::specified::{
    BorderStyle,
    box_::{DisplayInside, DisplayOutside},
    text::TextOverflowSide,
    ui::PointerEvents,
};
use unicode_segmentation::UnicodeSegmentation;

type Point = (f64, f64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum BlockKind {
    Paragraph,
    Control,
    Marker,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct InlineDecorationBox {
    pub node_id: usize,
    pub rect: Rect,
    pub first_fragment: bool,
    pub last_fragment: bool,
}

#[derive(Default)]
pub(super) struct TextPaintGroup {
    pub inline_boxes: Vec<InlineDecorationBox>,
    pub runs: Vec<usize>,
}

type OffsetMap = HashMap<usize, (f32, f32)>;

pub(crate) struct PaintState {
    pub(super) groups: HashMap<(usize, BlockKind), TextPaintGroup>,
    pub(super) offsets: OffsetMap,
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

pub(super) fn union_rect(a: Option<Rect>, b: Rect) -> Option<Rect> {
    if !b.valid() {
        return a;
    }
    match a {
        None => Some(b),
        Some(a) => {
            let x = a.x.min(b.x);
            let y = a.y.min(b.y);
            let right = (a.x + a.width).max(b.x + b.width);
            let bottom = (a.y + a.height).max(b.y + b.height);
            Some(Rect {
                x,
                y,
                width: (right - x).max(0.),
                height: (bottom - y).max(0.),
            })
        }
    }
}

#[derive(Clone, Copy)]
struct PositionedNode {
    node_id: usize,
    flow_rect: Rect,
    cb_rect: Rect,
    is_fixed: bool,
    top: Option<f32>,
    right: Option<f32>,
    bottom: Option<f32>,
    left: Option<f32>,
}

#[derive(Clone, Copy)]
struct Block {
    node: usize,
    origin: Point,
    outer_clip: Rect,
    inner_clip: Rect,
    start: usize,
    kind: BlockKind,
    positioned_root: Option<usize>,
    ellipsis_right: Option<f32>,
    nowrap_ellipsis: bool,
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
    outer_clip: Rect,
    inner_clip: Rect,
    positioned_root: Option<usize>,
}

#[derive(Default)]
pub(crate) struct LayoutIndex {
    pub anchors: HashMap<String, f32>,
    text: Arc<str>,
    lines: Vec<LineRef>,
    positioned_lines: Vec<LineRef>,
    blocks: Vec<Block>,
    boxes: Vec<BoxRef>,
    positioned: Vec<PositionedNode>,
    offsets: Vec<(usize, f32)>,
    width: f32,
    height: f32,
    max_line_height: f32,
    diagnostics: Vec<String>,
    pub(super) subtree_bounds: HashMap<usize, Rect>,
    pub(super) has_positioned: HashSet<usize>,
}

impl LayoutIndex {
    pub fn new(doc: &BaseDocument, view: &Viewport) -> Result<Self, HtmlError> {
        let mut index = Self {
            width: view.width,
            height: view.height,
            ..Default::default()
        };
        let mut text = String::new();
        let infinite = Rect {
            x: 0.,
            y: 0.,
            width: f32::MAX,
            height: f32::MAX,
        };
        let viewport_rect = Rect {
            x: 0.,
            y: 0.,
            width: view.width,
            height: view.height,
        };
        index.visit(
            doc.root_element(),
            (0., 0.),
            infinite,
            infinite,
            viewport_rect,
            None,
            &mut text,
        )?;
        index.text = text.into();
        index.lines.sort_by(|a, b| a.top.total_cmp(&b.top));
        Ok(index)
    }

    fn diagnostic(&mut self, message: &str) {
        if !self.diagnostics.iter().any(|d| d == message) {
            self.diagnostics.push(message.into())
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn visit(
        &mut self,
        node: &Node,
        parent: Point,
        outer_clip: Rect,
        inner_clip: Rect,
        cb_rect: Rect,
        positioned_root: Option<usize>,
        text: &mut String,
    ) -> Result<(Option<Rect>, bool), HtmlError> {
        let Some(el) = node.element_data() else {
            return Ok((None, false));
        };
        let Some(style) = node.primary_styles() else {
            return Ok((None, false));
        };
        if matches!(node.style.display, taffy::Display::None)
            || style.get_effects().opacity <= 0.
            || (el.name.local.as_ref() == "input"
                && el.attr(blitz_dom::LocalName::from("type")) == Some("hidden"))
        {
            return Ok((None, false));
        }
        let self_visible = style.get_inherited_box().visibility == Visibility::Visible;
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
            return Ok((None, false));
        }

        let pos_kind = style.clone_position();
        let mut active_positioned = positioned_root;
        let mut subtree_has_positioned = false;
        let mut node_outer_clip = outer_clip;
        let mut node_inner_clip = inner_clip;
        if matches!(pos_kind, Position::Sticky | Position::Fixed) && positioned_root.is_none() {
            let pos = style.get_position();
            let resolve_inset =
                |inset: &GenericInset<_, style::values::computed::LengthPercentage>,
                 basis: f32|
                 -> Option<f32> {
                    match inset {
                        GenericInset::LengthPercentage(lp) => {
                            Some(lp.resolve(CSSPixelLength::new(basis)).px())
                        }
                        _ => None,
                    }
                };
            let idx = self.positioned.len();
            self.positioned.push(PositionedNode {
                node_id: node.id,
                flow_rect: rect,
                cb_rect,
                is_fixed: pos_kind == Position::Fixed,
                top: resolve_inset(&pos.top, cb_rect.height),
                right: resolve_inset(&pos.right, cb_rect.width),
                bottom: resolve_inset(&pos.bottom, cb_rect.height),
                left: resolve_inset(&pos.left, cb_rect.width),
            });
            active_positioned = Some(idx);
            subtree_has_positioned = true;
            // Freeze outer_clip at the positioned root; clips inside this subtree move with it.
            node_outer_clip = intersect(outer_clip, inner_clip).unwrap_or_default();
            node_inner_clip = Rect {
                x: 0.,
                y: 0.,
                width: f32::MAX,
                height: f32::MAX,
            };
        }
        let clip = intersect(node_outer_clip, node_inner_clip).unwrap_or_default();

        if self_visible {
            let right = (rect.x + rect.width).min(clip.x + clip.width);
            let bottom = (rect.y + rect.height).min(clip.y + clip.height);
            if right.is_finite() {
                self.width = self.width.max(right);
            }
            if bottom.is_finite() {
                self.height = self.height.max(bottom);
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
                    outer_clip: node_outer_clip,
                    inner_clip: node_inner_clip,
                    positioned_root: active_positioned,
                });
            }
        }

        let border = node.final_layout.border;
        let padding = node.final_layout.padding;
        let origin = (x - node.scroll_offset.x, y - node.scroll_offset.y);
        let content = (
            origin.0 + f64::from(border.left) + f64::from(padding.left),
            origin.1 + f64::from(border.top) + f64::from(padding.top),
        );
        let content_rect = Rect {
            x: rect.x + border.left + padding.left,
            y: rect.y + border.top + padding.top,
            width: (rect.width - border.left - border.right - padding.left - padding.right).max(0.),
            height: (rect.height - border.top - border.bottom - padding.top - padding.bottom)
                .max(0.),
        };
        let clips_overflow = style.clone_overflow_x() != Overflow::Visible
            || style.clone_overflow_y() != Overflow::Visible;
        let (child_outer_clip, child_inner_clip) = if clips_overflow {
            let inner = Rect {
                x: rect.x + border.left,
                y: rect.y + border.top,
                width: (rect.width - border.left - border.right).max(0.),
                height: (rect.height - border.top - border.bottom).max(0.),
            };
            if active_positioned.is_some() {
                (
                    node_outer_clip,
                    intersect(node_inner_clip, inner).unwrap_or_default(),
                )
            } else {
                (
                    intersect(node_outer_clip, inner).unwrap_or_default(),
                    node_inner_clip,
                )
            }
        } else {
            (node_outer_clip, node_inner_clip)
        };

        let text_overflow = &style.get_text().text_overflow;
        let has_ellipsis = style.clone_overflow_x() != Overflow::Visible
            && (matches!(text_overflow.first, TextOverflowSide::Ellipsis)
                || matches!(text_overflow.second, TextOverflowSide::Ellipsis));
        let nowrap_ellipsis =
            has_ellipsis && style.get_inherited_text().text_wrap_mode == TextWrapMode::Nowrap;
        let ellipsis_right = has_ellipsis.then_some(content_rect.x + content_rect.width);

        let mut block = Block {
            node: node.id,
            origin: content,
            outer_clip: child_outer_clip,
            inner_clip: child_inner_clip,
            start: 0,
            kind: BlockKind::Paragraph,
            positioned_root: active_positioned,
            ellipsis_right,
            nowrap_ellipsis,
        };

        let mut my_bounds = if self_visible { Some(rect) } else { None };
        // Expand visual subtree bounds for outset box-shadows and outlines so culling
        // never drops a shadow that extends slightly outside its element box.
        if self_visible {
            let mut pad_out: f32 = 0.0;
            for shadow in style.get_effects().box_shadow.0.iter() {
                if !shadow.inset {
                    let reach = shadow.spread.px().max(0.)
                        + shadow.base.blur.px().max(0.) * 2.0
                        + shadow.base.horizontal.px().abs()
                        + shadow.base.vertical.px().abs();
                    pad_out = pad_out.max(reach);
                }
            }
            let outline = style.get_outline();
            let out_w = outline.outline_width.to_f32_px();
            if out_w > 0. {
                pad_out = pad_out.max(out_w + outline.outline_offset.px().max(0.));
            }
            if pad_out > 0. {
                my_bounds = union_rect(
                    my_bounds,
                    Rect {
                        x: rect.x - pad_out,
                        y: rect.y - pad_out,
                        width: rect.width + pad_out * 2.,
                        height: rect.height + pad_out * 2.,
                    },
                );
            }
        }

        if self_visible {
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
                let marker_bounds = self.add_block(
                    node,
                    Block {
                        origin: pos,
                        kind: BlockKind::Marker,
                        ellipsis_right: None,
                        ..block
                    },
                    marker,
                    &prefix,
                    text,
                )?;
                if let Some(mb) = marker_bounds {
                    my_bounds = union_rect(my_bounds, mb);
                }
                if !text.ends_with(' ') {
                    text.push(' ');
                }
            }
            if let Some(p) = paragraph
                && let Some(pb) = self.add_block(node, block, &p.layout, &p.text, text)?
            {
                my_bounds = union_rect(my_bounds, pb);
            }
            if let Some(input) = el.text_input_data()
                && let Some(layout) = input.editor.try_layout()
                && el.attr(blitz_dom::LocalName::from("type")) != Some("password")
            {
                block.kind = BlockKind::Control;
                block.ellipsis_right = None;
                if let Some(cb) =
                    self.add_block(node, block, layout, input.editor.raw_text(), text)?
                {
                    my_bounds = union_rect(my_bounds, cb);
                }
            }
        }

        if let Some(children) = node.layout_children.borrow().as_ref() {
            for &child in children {
                let (child_bounds, child_pos) = self.visit(
                    node.with(child),
                    origin,
                    child_outer_clip,
                    child_inner_clip,
                    content_rect,
                    active_positioned,
                    text,
                )?;
                subtree_has_positioned |= child_pos;
                if !clips_overflow && let Some(cb) = child_bounds {
                    my_bounds = union_rect(my_bounds, cb);
                }
            }
        }
        if let Some(bounds) = my_bounds {
            self.subtree_bounds.insert(node.id, bounds);
        }
        if subtree_has_positioned {
            self.has_positioned.insert(node.id);
        }
        Ok((my_bounds, subtree_has_positioned))
    }

    fn add_block(
        &mut self,
        node: &Node,
        mut block: Block,
        layout: &Layout<TextBrush>,
        source: &str,
        text: &mut String,
    ) -> Result<Option<Rect>, HtmlError> {
        if source.is_empty() {
            return Ok(None);
        }
        if !text.is_empty()
            && !text.ends_with('\n')
            && !self
                .blocks
                .last()
                .is_some_and(|b| matches!(b.kind, BlockKind::Marker) && b.node == block.node)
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
        let mut bounds: Option<Rect> = None;
        for (line_idx, line) in layout.lines().enumerate() {
            let m = line.metrics();
            let top = block.origin.1 as f32 + m.min_coord;
            let bottom = block.origin.1 as f32 + m.max_coord;
            if !top.is_finite() || !bottom.is_finite() {
                continue;
            }
            if matches!(block.kind, BlockKind::Paragraph) {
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
            let line_left = block.origin.0 as f32 + m.offset;
            let line_right = line_left + m.advance;
            let block_clip = intersect(block.outer_clip, block.inner_clip).unwrap_or_default();
            self.width = self
                .width
                .max(line_right.min(block_clip.x + block_clip.width));
            self.height = self
                .height
                .max(bottom.min(block_clip.y + block_clip.height));
            bounds = union_rect(
                bounds,
                Rect {
                    x: line_left,
                    y: top,
                    width: m.advance.max(0.),
                    height: (bottom - top).max(0.),
                },
            );
            let line_ref = LineRef {
                block: index,
                line: line_idx,
                top,
                bottom,
            };
            if block.positioned_root.is_some() {
                self.positioned_lines.push(line_ref);
            } else {
                self.lines.push(line_ref);
            }
        }
        Ok(bounds)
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

    fn compute_positioned_offsets(&self, view: &Viewport) -> (Vec<(f32, f32)>, OffsetMap) {
        let mut by_idx = Vec::with_capacity(self.positioned.len());
        let mut by_node = HashMap::with_capacity(self.positioned.len());
        for p in &self.positioned {
            let (dx, dy) = if p.is_fixed {
                (view.scroll_x, view.scroll_y)
            } else {
                let mut dy = 0.0_f32;
                if let Some(t) = p.top {
                    let desired = (view.scroll_y + t).max(p.flow_rect.y);
                    let max_y =
                        (p.cb_rect.y + p.cb_rect.height - p.flow_rect.height).max(p.flow_rect.y);
                    dy = desired.min(max_y) - p.flow_rect.y;
                } else if let Some(b) = p.bottom {
                    let desired =
                        (view.scroll_y + view.height - b - p.flow_rect.height).min(p.flow_rect.y);
                    let min_y = p.cb_rect.y.min(p.flow_rect.y);
                    dy = desired.max(min_y) - p.flow_rect.y;
                }
                let mut dx = 0.0_f32;
                if let Some(l) = p.left {
                    let desired = (view.scroll_x + l).max(p.flow_rect.x);
                    let max_x =
                        (p.cb_rect.x + p.cb_rect.width - p.flow_rect.width).max(p.flow_rect.x);
                    dx = desired.min(max_x) - p.flow_rect.x;
                } else if let Some(r) = p.right {
                    let desired =
                        (view.scroll_x + view.width - r - p.flow_rect.width).min(p.flow_rect.x);
                    let min_x = p.cb_rect.x.min(p.flow_rect.x);
                    dx = desired.max(min_x) - p.flow_rect.x;
                }
                (dx, dy)
            };
            by_idx.push((dx, dy));
            if dx != 0. || dy != 0. {
                by_node.insert(p.node_id, (dx, dy));
            }
        }
        (by_idx, by_node)
    }

    pub fn extract(
        &self,
        doc: &BaseDocument,
        header: SceneHeader,
        epoch: u64,
        mut view: Viewport,
        theme: &HtmlTheme,
    ) -> Result<(SceneSnapshot, PaintState), HtmlError> {
        view.scroll_x = view.scroll_x.clamp(0., (self.width - view.width).max(0.));
        view.scroll_y = view.scroll_y.clamp(0., (self.height - view.height).max(0.));
        let y = (view.scroll_y - view.height * 0.5).max(0.);
        let bottom = (view.scroll_y + view.height * 1.5).min(self.height);
        let coverage = Rect {
            x: view.scroll_x,
            y,
            width: view.width,
            height: (bottom - y).max(0.),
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

        let (pos_offsets, node_offsets) = self.compute_positioned_offsets(&view);
        let mut groups: HashMap<(usize, BlockKind), TextPaintGroup> = HashMap::new();

        for item in &self.boxes {
            let (dx, dy) = item
                .positioned_root
                .map_or((0., 0.), |idx| pos_offsets[idx]);
            let shifted_rect = Rect {
                x: item.rect.x + dx,
                y: item.rect.y + dy,
                ..item.rect
            };
            let shifted_inner = if item.inner_clip.width == f32::MAX {
                item.inner_clip
            } else {
                Rect {
                    x: item.inner_clip.x + dx,
                    y: item.inner_clip.y + dy,
                    ..item.inner_clip
                }
            };
            let combined_clip = intersect(item.outer_clip, shifted_inner).unwrap_or_default();
            if let Some(clip) = intersect(coverage, combined_clip)
                && intersect(clip, shifted_rect).is_some()
            {
                hit(
                    &mut scene,
                    &doc.tree()[item.node],
                    shifted_rect,
                    clip,
                    epoch,
                    "",
                )?;
            }
        }

        let start = self
            .lines
            .partition_point(|line| line.top < y - self.max_line_height);
        let normal_iter = self.lines[start..]
            .iter()
            .take_while(|l| l.top < bottom)
            .filter(|l| l.bottom > y);

        for item in normal_iter.chain(self.positioned_lines.iter()) {
            let mut block = self.blocks[item.block];
            let (dx, dy) = block
                .positioned_root
                .map_or((0., 0.), |idx| pos_offsets[idx]);
            let top = item.top + dy;
            let line_bottom = item.bottom + dy;
            if top >= bottom || line_bottom <= y {
                continue;
            }
            block.origin.0 += f64::from(dx);
            block.origin.1 += f64::from(dy);
            let shifted_inner = if block.inner_clip.width == f32::MAX {
                block.inner_clip
            } else {
                Rect {
                    x: block.inner_clip.x + dx,
                    y: block.inner_clip.y + dy,
                    ..block.inner_clip
                }
            };
            let combined_clip = intersect(block.outer_clip, shifted_inner).unwrap_or_default();
            if let Some(er) = &mut block.ellipsis_right {
                *er += dx;
            }
            let Some(clip) = intersect(coverage, combined_clip) else {
                continue;
            };
            if clip.y >= line_bottom || clip.y + clip.height <= top {
                continue;
            }
            let node = &doc.tree()[block.node];
            let Some(el) = node.element_data() else {
                continue;
            };
            let layout = match block.kind {
                BlockKind::Paragraph => el.inline_layout_data.as_deref().map(|p| &p.layout),
                BlockKind::Control => el.text_input_data().and_then(|i| i.editor.try_layout()),
                BlockKind::Marker => el
                    .list_item_data
                    .as_deref()
                    .and_then(|i| match &i.position {
                        ListItemLayoutPosition::Outside(l) => Some(l.as_ref()),
                        _ => None,
                    }),
            };
            if let Some(layout_ref) = layout {
                let nowrap_wrapped = block.nowrap_ellipsis && layout_ref.len() > 1;
                if nowrap_wrapped && item.line > 0 {
                    continue;
                }
                if let Some(line) = layout_ref.get(item.line) {
                    let first = scene.runs.len();
                    let mut inline_boxes = Vec::new();
                    let mut extraction = ExtractLine {
                        doc,
                        theme,
                        block,
                        epoch,
                        clip,
                        scene: &mut scene,
                        inline_boxes: &mut inline_boxes,
                        force_ellipsis: nowrap_wrapped && item.line == 0,
                    };
                    extraction.append(line)?;
                    if scene.runs.len() > first || !inline_boxes.is_empty() {
                        let group = groups.entry((block.node, block.kind)).or_default();
                        group.inline_boxes.extend(inline_boxes);
                        group.runs.extend(first..scene.runs.len());
                    }
                }
            }
        }
        Ok((
            scene,
            PaintState {
                groups,
                offsets: node_offsets,
            },
        ))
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

/// Returns true if a pure inline element (`display: inline`, NOT an inline-block
/// or replaced element already painted by `paint_sink`) carries a visible box
/// decoration (background, border, or shadow).
fn inline_element_has_box_decoration(node: &Node) -> bool {
    let Some(el) = node.element_data() else {
        return false;
    };
    if matches!(
        el.name.local.as_ref(),
        "img" | "svg" | "input" | "textarea" | "button" | "select" | "br"
    ) {
        return false;
    }
    let Some(style) = node.primary_styles() else {
        return false;
    };
    let display = style.clone_display();
    if display.outside() != DisplayOutside::Inline || display.inside() != DisplayInside::Flow {
        return false;
    }
    let current = style.clone_color();
    let bg = style
        .get_background()
        .background_color
        .resolve_to_absolute(&current)
        .as_color_color();
    if bg.components[3] > 0. {
        return true;
    }
    if style
        .get_background()
        .background_image
        .0
        .iter()
        .any(|img| !matches!(img, GenericImage::None))
    {
        return true;
    }
    let b = style.get_border();
    let has_border =
        |s: BorderStyle, w: f32| !matches!(s, BorderStyle::None | BorderStyle::Hidden) && w > 0.;
    if has_border(b.border_top_style, b.border_top_width.to_f32_px())
        || has_border(b.border_right_style, b.border_right_width.to_f32_px())
        || has_border(b.border_bottom_style, b.border_bottom_width.to_f32_px())
        || has_border(b.border_left_style, b.border_left_width.to_f32_px())
    {
        return true;
    }
    !style.get_effects().box_shadow.0.is_empty()
}

struct ExtractLine<'a> {
    doc: &'a BaseDocument,
    theme: &'a HtmlTheme,
    block: Block,
    epoch: u64,
    clip: Rect,
    scene: &'a mut SceneSnapshot,
    inline_boxes: &'a mut Vec<InlineDecorationBox>,
    force_ellipsis: bool,
}

struct ActiveInlineSpan {
    node_id: usize,
    left: f32,
    right: f32,
    top: f32,
    bottom: f32,
}

impl ExtractLine<'_> {
    fn append(&mut self, line: Line<'_, TextBrush>) -> Result<(), HtmlError> {
        let m = line.metrics();
        let line_overflows_ellipsis = self.block.ellipsis_right.filter(|&limit| {
            let line_end = self.block.origin.0 as f32 + m.offset + m.advance;
            self.force_ellipsis || line_end > limit + 0.5
        });

        let line_first_run = self.scene.runs.len();
        let mut ellipsis_emitted = false;
        let mut active_inlines: Vec<ActiveInlineSpan> = Vec::new();
        let mut finished_inlines: Vec<ActiveInlineSpan> = Vec::new();

        for run in line.runs() {
            let Some(first) = run.visual_clusters().next() else {
                continue;
            };
            let run_metrics = run.metrics();
            let parley_font = run.font();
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
                    stops.reverse();
                }
                let mut carets = Vec::new();
                let mut graphemes = text.grapheme_indices(true).map(|(i, _)| i).peekable();
                for (byte, cx) in stops {
                    let offset = byte + self.block.start - range.start;
                    while graphemes.next_if(|i| *i < offset).is_some() {}
                    if graphemes.next_if_eq(&offset).is_some() {
                        carets.push((offset, cx - left));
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

                let baseline = self.block.origin.1 as f32 + m.baseline;
                let ascent = run_metrics.ascent.max(run.font_size() * 0.78);
                let descent = run_metrics.descent.max(run.font_size() * 0.20);

                // Track contiguous pure-inline decorated ancestor boxes on this line.
                if matches!(self.block.kind, BlockKind::Paragraph) {
                    let mut chain = Vec::new();
                    let mut cursor = Some(node.id);
                    while let Some(cid) = cursor.filter(|&cid| cid != self.block.node) {
                        let Some(cnode) = self.doc.get_node(cid) else {
                            break;
                        };
                        if inline_element_has_box_decoration(cnode) {
                            chain.push(cid);
                        }
                        cursor = cnode.parent;
                    }
                    chain.reverse(); // outermost -> innermost

                    // Close active spans no longer in the chain.
                    let mut i = 0;
                    while i < active_inlines.len() {
                        if !chain.contains(&active_inlines[i].node_id) {
                            finished_inlines.push(active_inlines.remove(i));
                        } else {
                            i += 1;
                        }
                    }
                    let span_top = baseline - ascent;
                    let span_bottom = baseline + descent;
                    for cid in chain {
                        if let Some(span) = active_inlines.iter_mut().find(|s| s.node_id == cid) {
                            span.left = span.left.min(left);
                            span.right = span.right.max(x);
                            span.top = span.top.min(span_top);
                            span.bottom = span.bottom.max(span_bottom);
                        } else {
                            active_inlines.push(ActiveInlineSpan {
                                node_id: cid,
                                left,
                                right: x,
                                top: span_top,
                                bottom: span_bottom,
                            });
                        }
                    }
                }

                let font = style.get_font();
                let (family, fallbacks) = resolve_font_stack(
                    Some(parley_font),
                    &font.font_family.families.list,
                    self.theme,
                );
                let current_color = style.clone_color();
                let color = super::paint_sink::rgba(current_color.as_color_color(), 1.);
                let text_style = style.get_text();
                let itext_style = style.get_inherited_text();
                let deco_line = text_style.text_decoration_line;
                let underline = deco_line.contains(TextDecorationLine::UNDERLINE);
                let strikethrough = deco_line.contains(TextDecorationLine::LINE_THROUGH);
                let overline = deco_line.contains(TextDecorationLine::OVERLINE);
                let decoration_color = if underline || strikethrough || overline {
                    let c = match text_style.text_decoration_color {
                        GenericColor::CurrentColor => current_color.as_color_color(),
                        ref other => other.resolve_to_absolute(&current_color).as_color_color(),
                    };
                    Some(super::paint_sink::rgba(c, 1.))
                } else {
                    None
                };
                let decoration_style = match text_style.text_decoration_style {
                    StyloTextDecorationStyle::Double => TextDecorationStyle::Double,
                    StyloTextDecorationStyle::Dotted => TextDecorationStyle::Dotted,
                    StyloTextDecorationStyle::Dashed => TextDecorationStyle::Dashed,
                    StyloTextDecorationStyle::Wavy => TextDecorationStyle::Wavy,
                    _ => TextDecorationStyle::Solid,
                };
                let decoration_thickness = run_metrics.underline_size.max(1.0);
                // Parley's underline_offset is negative below baseline; store positive below-baseline distance.
                let underline_offset =
                    (-run_metrics.underline_offset).clamp(1.0, (descent * 0.85).max(2.0));
                let strikethrough_offset = run_metrics
                    .strikethrough_offset
                    .clamp(run.font_size() * 0.22, ascent * 0.65);
                let small_caps = font.font_variant_caps != FontVariantCaps::Normal;
                let letter_spacing = itext_style
                    .letter_spacing
                    .0
                    .resolve(Length::new(run.font_size()))
                    .px();
                let shadows: Vec<TextShadow> = itext_style
                    .text_shadow
                    .0
                    .iter()
                    .map(|sh| {
                        let c = sh
                            .color
                            .resolve_to_absolute(&current_color)
                            .as_color_color();
                        TextShadow {
                            offset_x: sh.horizontal.px(),
                            offset_y: sh.vertical.px(),
                            blur: sh.blur.px().max(0.),
                            color: super::paint_sink::rgba(c, 1.),
                        }
                    })
                    .filter(|s| s.color & 255 != 0)
                    .collect();

                let ellipsis_width = if let Some(limit) = line_overflows_ellipsis {
                    if ellipsis_emitted || left >= limit {
                        continue;
                    }
                    if x > limit - 0.5 {
                        ellipsis_emitted = true;
                        Some((limit - left).max(0.))
                    } else {
                        None
                    }
                } else {
                    None
                };

                hit(self.scene, node, area, self.clip, self.epoch, &text)?;
                self.scene.runs.push(TextRun {
                    rect: area,
                    baseline,
                    text,
                    range,
                    family,
                    fallbacks,
                    size: run.font_size(),
                    weight: font.font_weight.value() as u16,
                    italic: font.font_style != FontStyle::NORMAL,
                    underline,
                    strikethrough,
                    overline,
                    decoration_color,
                    decoration_style,
                    decoration_thickness,
                    underline_offset,
                    strikethrough_offset,
                    small_caps,
                    letter_spacing,
                    ellipsis_width,
                    line_end: false,
                    shadows,
                    rtl: run.is_rtl(),
                    color,
                    clusters: carets,
                });
            }
        }

        if self.scene.runs.len() > line_first_run {
            let last_run = self.scene.runs.last_mut().unwrap();
            last_run.line_end = true;
            if self.force_ellipsis
                && !ellipsis_emitted
                && let Some(limit) = line_overflows_ellipsis
            {
                last_run.ellipsis_width = Some((limit - last_run.rect.x).max(0.));
            }
        }

        finished_inlines.extend(active_inlines);
        for span in finished_inlines {
            let Some(node) = self.doc.get_node(span.node_id) else {
                continue;
            };
            let Some(style) = node.primary_styles() else {
                continue;
            };
            let pad = style.get_padding();
            let b = style.get_border();
            let resolve_pad = |p: &style::values::computed::NonNegativeLengthPercentage| -> f32 {
                p.0.resolve(CSSPixelLength::new(self.clip.width))
                    .px()
                    .max(0.)
            };
            let pt = resolve_pad(&pad.padding_top).min(4.);
            let pb = resolve_pad(&pad.padding_bottom).min(4.);
            // Parley does not reserve horizontal advance for inline-element padding, so
            // clamp visual expansion gently to prevent overlapping neighboring letters.
            let pl = resolve_pad(&pad.padding_left).min(4.5);
            let pr = resolve_pad(&pad.padding_right).min(4.5);
            let bt = if matches!(b.border_top_style, BorderStyle::None | BorderStyle::Hidden) {
                0.
            } else {
                b.border_top_width.to_f32_px()
            };
            let br = if matches!(
                b.border_right_style,
                BorderStyle::None | BorderStyle::Hidden
            ) {
                0.
            } else {
                b.border_right_width.to_f32_px()
            };
            let bb = if matches!(
                b.border_bottom_style,
                BorderStyle::None | BorderStyle::Hidden
            ) {
                0.
            } else {
                b.border_bottom_width.to_f32_px()
            };
            let bl = if matches!(b.border_left_style, BorderStyle::None | BorderStyle::Hidden) {
                0.
            } else {
                b.border_left_width.to_f32_px()
            };

            let x = span.left - pl - bl;
            let y = span.top - pt - bt;
            let w = (span.right - span.left) + pl + pr + bl + br;
            let h = (span.bottom - span.top) + pt + pb + bt + bb;
            if w > 0. && h > 0. {
                self.inline_boxes.push(InlineDecorationBox {
                    node_id: span.node_id,
                    rect: Rect {
                        x,
                        y,
                        width: w,
                        height: h,
                    },
                    first_fragment: true,
                    last_fragment: true,
                });
            }
        }
        Ok(())
    }
}
