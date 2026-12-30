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
    flow_scroll_scope: Option<usize>,
    cb_rect: Rect,
    cb_scroll_scope: Option<usize>,
    is_fixed: bool,
    top: Option<f32>,
    right: Option<f32>,
    bottom: Option<f32>,
    left: Option<f32>,
}

#[derive(Clone, Copy)]
struct ClipNode {
    parent: Option<usize>,
    rect: Rect,
    scroll_scope: Option<usize>,
    positioned_root: Option<usize>,
}

#[derive(Clone, Copy, Default)]
struct ScrollRange {
    min_x: f32,
    max_x: f32,
    min_y: f32,
    max_y: f32,
}

fn expand_for_scroll(rect: Rect, range: ScrollRange) -> Rect {
    Rect {
        x: rect.x - range.max_x,
        y: rect.y - range.max_y,
        width: rect.width + (range.max_x - range.min_x),
        height: rect.height + (range.max_y - range.min_y),
    }
}

struct ScrollScope {
    node_id: usize,
    parent: Option<usize>,
    lines: Vec<LineRef>,
    max_line_height: f32,
}

#[derive(Clone, Copy)]
struct AnchorPos {
    y: f32,
    scroll_scope: Option<usize>,
}

#[derive(Clone, Copy)]
struct Block {
    node: usize,
    origin: Point,
    clip: Option<usize>,
    scroll_scope: Option<usize>,
    ellipsis_scroll_scope: Option<usize>,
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
    clip: Option<usize>,
    scroll_scope: Option<usize>,
    positioned_root: Option<usize>,
}

#[derive(Default)]
pub(crate) struct LayoutIndex {
    anchors: HashMap<String, AnchorPos>,
    text: Arc<str>,
    lines: Vec<LineRef>,
    positioned_lines: Vec<LineRef>,
    scroll_scopes: Vec<ScrollScope>,
    clips: Vec<ClipNode>,
    blocks: Vec<Block>,
    boxes: Vec<BoxRef>,
    positioned: Vec<PositionedNode>,
    offsets: Vec<(usize, f32, Option<usize>)>,
    inline_line_ranges: HashMap<(usize, usize), (usize, usize)>,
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
        let viewport_rect = Rect {
            x: 0.,
            y: 0.,
            width: view.width,
            height: view.height,
        };
        index.visit(
            doc.root_element(),
            (0., 0.),
            None,
            None,
            ScrollRange::default(),
            viewport_rect,
            None,
            None,
            &mut text,
        )?;
        index.text = text.into();
        index.lines.sort_by(|a, b| a.top.total_cmp(&b.top));
        for scope in &mut index.scroll_scopes {
            scope.lines.sort_by(|a, b| a.top.total_cmp(&b.top));
        }
        Ok(index)
    }

    pub fn tracks_scroll_node(&self, node_id: usize) -> bool {
        self.scroll_scopes.iter().any(|s| s.node_id == node_id)
    }

    fn diagnostic(&mut self, message: &str) {
        if !self.diagnostics.iter().any(|d| d == message) {
            self.diagnostics.push(message.into())
        }
    }

    fn push_clip_node(
        &mut self,
        parent: Option<usize>,
        rect: Rect,
        scroll_scope: Option<usize>,
        positioned_root: Option<usize>,
    ) -> usize {
        if let Some(id) = parent {
            let prev = self.clips[id];
            if prev.scroll_scope == scroll_scope && prev.positioned_root == positioned_root {
                let merged = intersect(prev.rect, rect).unwrap_or_default();
                let idx = self.clips.len();
                self.clips.push(ClipNode {
                    parent: prev.parent,
                    rect: merged,
                    scroll_scope,
                    positioned_root,
                });
                return idx;
            }
        }
        let idx = self.clips.len();
        self.clips.push(ClipNode {
            parent,
            rect,
            scroll_scope,
            positioned_root,
        });
        idx
    }

    fn clip_bounds_at_zero(&self, mut clip_id: Option<usize>) -> Rect {
        let mut acc = Rect {
            x: 0.,
            y: 0.,
            width: f32::MAX,
            height: f32::MAX,
        };
        while let Some(id) = clip_id {
            let c = self.clips[id];
            match intersect(acc, c.rect) {
                Some(next) => acc = next,
                None => return Rect::default(),
            }
            clip_id = c.parent;
        }
        acc
    }

    fn compute_scroll_shifts(&self, doc: &BaseDocument) -> Vec<(f64, f64)> {
        let mut shifts = Vec::with_capacity(self.scroll_scopes.len());
        for scope in &self.scroll_scopes {
            let (px, py) = scope.parent.map_or((0., 0.), |p| shifts[p]);
            let (sx, sy) = doc
                .get_node(scope.node_id)
                .map_or((0., 0.), |n| (n.scroll_offset.x, n.scroll_offset.y));
            shifts.push((px - sx, py - sy));
        }
        shifts
    }

    fn scroll_shift_for(&self, doc: &BaseDocument, mut scope: Option<usize>) -> (f64, f64) {
        let mut dx = 0.0_f64;
        let mut dy = 0.0_f64;
        while let Some(idx) = scope {
            let s = &self.scroll_scopes[idx];
            if let Some(n) = doc.get_node(s.node_id) {
                dx -= n.scroll_offset.x;
                dy -= n.scroll_offset.y;
            }
            scope = s.parent;
        }
        (dx, dy)
    }

    fn resolve_clip(
        &self,
        mut clip_id: Option<usize>,
        coverage: Rect,
        scroll_shifts: &[(f64, f64)],
        pos_offsets: &[(f32, f32)],
    ) -> Option<Rect> {
        if !coverage.valid() || coverage.width <= 0. || coverage.height <= 0. {
            return None;
        }
        let mut acc = coverage;
        while let Some(id) = clip_id {
            let c = self.clips[id];
            let (sx, sy) = c.scroll_scope.map_or((0., 0.), |s| scroll_shifts[s]);
            let (px, py) = c.positioned_root.map_or((0., 0.), |p| pos_offsets[p]);
            let shifted = Rect {
                x: (f64::from(c.rect.x) + sx) as f32 + px,
                y: (f64::from(c.rect.y) + sy) as f32 + py,
                ..c.rect
            };
            acc = intersect(acc, shifted)?;
            clip_id = c.parent;
        }
        Some(acc)
    }

    #[allow(clippy::too_many_arguments)]
    fn visit(
        &mut self,
        node: &Node,
        parent: Point,
        clip_id: Option<usize>,
        scroll_scope: Option<usize>,
        scroll_range: ScrollRange,
        cb_rect: Rect,
        cb_scroll_scope: Option<usize>,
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
                flow_scroll_scope: scroll_scope,
                cb_rect,
                cb_scroll_scope,
                is_fixed: pos_kind == Position::Fixed,
                top: resolve_inset(&pos.top, cb_rect.height),
                right: resolve_inset(&pos.right, cb_rect.width),
                bottom: resolve_inset(&pos.bottom, cb_rect.height),
                left: resolve_inset(&pos.left, cb_rect.width),
            });
            active_positioned = Some(idx);
            subtree_has_positioned = true;
        }
        let clip = self.clip_bounds_at_zero(clip_id);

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
                self.anchors.entry(id.into()).or_insert(AnchorPos {
                    y: rect.y,
                    scroll_scope,
                });
            }
            if matches!(
                el.name.local.as_ref(),
                "video" | "audio" | "canvas" | "iframe"
            ) {
                self.diagnostic("NeedsBrowser: embedded content");
            }
            if el.name.local.as_ref() == "link"
                && el.attr(blitz_dom::LocalName::from("rel")) == Some("stylesheet")
                && !matches!(
                    el.special_data,
                    blitz_dom::node::SpecialElementData::Stylesheet(_)
                )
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
                    clip: clip_id,
                    scroll_scope,
                    positioned_root: active_positioned,
                });
            }
        }

        let border = node.final_layout.border;
        let padding = node.final_layout.padding;
        let origin = (x, y);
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
        let ox = style.clone_overflow_x();
        let oy = style.clone_overflow_y();
        let clips_overflow = ox != Overflow::Visible || oy != Overflow::Visible;
        let child_clip = if clips_overflow {
            let inner = Rect {
                x: rect.x + border.left,
                y: rect.y + border.top,
                width: (rect.width - border.left - border.right).max(0.),
                height: (rect.height - border.top - border.bottom).max(0.),
            };
            Some(self.push_clip_node(clip_id, inner, scroll_scope, active_positioned))
        } else {
            clip_id
        };

        let is_root_el = matches!(el.name.local.as_ref(), "html" | "body");
        let finite_pos = |v: f32| if v.is_finite() && v > 0. { v } else { 0. };
        let scroll_x_limit = if !is_root_el && matches!(ox, Overflow::Scroll | Overflow::Auto) {
            finite_pos(node.final_layout.scroll_width())
        } else {
            0.
        };
        let scroll_y_limit = if !is_root_el && matches!(oy, Overflow::Scroll | Overflow::Auto) {
            finite_pos(node.final_layout.scroll_height())
        } else {
            0.
        };
        let cur_sx = if node.scroll_offset.x.is_finite() {
            node.scroll_offset.x as f32
        } else {
            0.
        };
        let cur_sy = if node.scroll_offset.y.is_finite() {
            node.scroll_offset.y as f32
        } else {
            0.
        };
        let has_scroll_scope =
            scroll_x_limit > 0. || scroll_y_limit > 0. || cur_sx != 0. || cur_sy != 0.;
        let (child_scroll_scope, child_scroll_range) = if has_scroll_scope {
            let idx = self.scroll_scopes.len();
            self.scroll_scopes.push(ScrollScope {
                node_id: node.id,
                parent: scroll_scope,
                lines: Vec::new(),
                max_line_height: 0.,
            });
            let pad_x = if scroll_x_limit > 0. || cur_sx != 0. {
                1.
            } else {
                0.
            };
            let pad_y = if scroll_y_limit > 0. || cur_sy != 0. {
                1.
            } else {
                0.
            };
            let next_range = ScrollRange {
                min_x: scroll_range.min_x + cur_sx.min(0.) - pad_x,
                max_x: scroll_range.max_x + scroll_x_limit.max(cur_sx).max(0.) + pad_x,
                min_y: scroll_range.min_y + cur_sy.min(0.) - pad_y,
                max_y: scroll_range.max_y + scroll_y_limit.max(cur_sy).max(0.) + pad_y,
            };
            (Some(idx), next_range)
        } else {
            (scroll_scope, scroll_range)
        };

        let text_overflow = &style.get_text().text_overflow;
        let has_ellipsis = ox != Overflow::Visible
            && (matches!(text_overflow.first, TextOverflowSide::Ellipsis)
                || matches!(text_overflow.second, TextOverflowSide::Ellipsis));
        let nowrap_ellipsis =
            has_ellipsis && style.get_inherited_text().text_wrap_mode == TextWrapMode::Nowrap;
        let ellipsis_right = has_ellipsis.then_some(content_rect.x + content_rect.width);

        let mut block = Block {
            node: node.id,
            origin: content,
            clip: child_clip,
            scroll_scope: child_scroll_scope,
            ellipsis_scroll_scope: scroll_scope,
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
                    child_clip,
                    child_scroll_scope,
                    child_scroll_range,
                    content_rect,
                    scroll_scope,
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
            let bounds_range = if clips_overflow {
                scroll_range
            } else {
                child_scroll_range
            };
            let expanded = expand_for_scroll(bounds, bounds_range);
            if expanded.valid() {
                self.subtree_bounds.insert(node.id, expanded);
            }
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
        let block_clip = self.clip_bounds_at_zero(block.clip);
        for (line_idx, line) in layout.lines().enumerate() {
            let m = line.metrics();
            let top = block.origin.1 as f32 + m.min_coord;
            let bottom = block.origin.1 as f32 + m.max_coord;
            if !top.is_finite() || !bottom.is_finite() {
                continue;
            }
            if matches!(block.kind, BlockKind::Paragraph) {
                let line_height = bottom - top;
                for run in line.runs() {
                    let mut clusters = run.visual_clusters().peekable();
                    while let Some(first) = clusters.next() {
                        let id = first.first_style().brush.id;
                        let mut range = first.text_range();
                        let mut advance = first.advance();
                        while let Some(c) = clusters.next_if(|c| c.first_style().brush.id == id) {
                            if !c.is_hard_line_break() {
                                let bytes = c.text_range();
                                range.start = range.start.min(bytes.start);
                                range.end = range.end.max(bytes.end);
                            }
                            advance += c.advance();
                        }
                        let slice = source.get(range).unwrap_or("");
                        let owner_has_style = node
                            .tree()
                            .get(id)
                            .unwrap_or(node)
                            .primary_styles()
                            .is_some();
                        let has_visible_text = owner_has_style
                            && line_height > 0.
                            && advance > 0.
                            && !slice.is_empty()
                            && slice != "\n";
                        let mut cursor = Some(id);
                        while let Some(cid) = cursor.filter(|&cid| cid != node.id) {
                            let Some(span) = node.tree().get(cid) else {
                                break;
                            };
                            if let Some(anchor) = span
                                .element_data()
                                .and_then(|el| el.attr(blitz_dom::LocalName::from("id")))
                                && !self.anchors.contains_key(anchor)
                            {
                                self.anchors.insert(
                                    anchor.to_owned(),
                                    AnchorPos {
                                        y: top,
                                        scroll_scope: block.scroll_scope,
                                    },
                                );
                            }
                            if has_visible_text && inline_element_has_box_decoration(span) {
                                self.inline_line_ranges
                                    .entry((index, cid))
                                    .and_modify(|(first_l, last_l)| {
                                        *first_l = (*first_l).min(line_idx);
                                        *last_l = (*last_l).max(line_idx);
                                    })
                                    .or_insert((line_idx, line_idx));
                            }
                            cursor = span.parent;
                        }
                    }
                }
            }
            self.offsets.push((
                block.start + line.text_range().start,
                top,
                block.scroll_scope,
            ));
            let line_left = block.origin.0 as f32 + m.offset;
            let line_right = line_left + m.advance;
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
            } else if let Some(scope_idx) = block.scroll_scope {
                let scope = &mut self.scroll_scopes[scope_idx];
                scope.max_line_height = scope.max_line_height.max(bottom - top);
                scope.lines.push(line_ref);
            } else {
                self.max_line_height = self.max_line_height.max(bottom - top);
                self.lines.push(line_ref);
            }
        }
        Ok(bounds)
    }

    pub fn anchor(&self, doc: &BaseDocument, id: &str) -> Option<f32> {
        let a = self.anchors.get(id.strip_prefix('#').unwrap_or(id))?;
        let (_, dy) = self.scroll_shift_for(doc, a.scroll_scope);
        Some((f64::from(a.y) + dy) as f32)
    }

    pub fn find(
        &self,
        doc: &BaseDocument,
        query: &str,
        after: usize,
    ) -> Option<(Range<usize>, f32)> {
        if query.is_empty() {
            return None;
        }
        let pos = after + self.text.get(after..)?.find(query)?;
        let index = self
            .offsets
            .partition_point(|(byte, _, _)| *byte <= pos)
            .saturating_sub(1);
        let &(_, top, scope) = self.offsets.get(index)?;
        let (_, dy) = self.scroll_shift_for(doc, scope);
        Some((pos..pos + query.len(), (f64::from(top) + dy) as f32))
    }

    fn compute_positioned_offsets(
        &self,
        view: &Viewport,
        scroll_shifts: &[(f64, f64)],
    ) -> (Vec<(f32, f32)>, OffsetMap) {
        let mut by_idx = Vec::with_capacity(self.positioned.len());
        let mut by_node = HashMap::with_capacity(self.positioned.len());
        for p in &self.positioned {
            let (dx, dy) = if p.is_fixed {
                (view.scroll_x, view.scroll_y)
            } else {
                let (fsx, fsy) = p.flow_scroll_scope.map_or((0., 0.), |s| scroll_shifts[s]);
                let (csx, csy) = p.cb_scroll_scope.map_or((0., 0.), |s| scroll_shifts[s]);
                let flow_x = (f64::from(p.flow_rect.x) + fsx) as f32;
                let flow_y = (f64::from(p.flow_rect.y) + fsy) as f32;
                let cb_x = (f64::from(p.cb_rect.x) + csx) as f32;
                let cb_y = (f64::from(p.cb_rect.y) + csy) as f32;
                let mut dy = 0.0_f32;
                if let Some(t) = p.top {
                    let desired = (view.scroll_y + t).max(flow_y);
                    let max_y = (cb_y + p.cb_rect.height - p.flow_rect.height).max(flow_y);
                    dy = desired.min(max_y) - flow_y;
                } else if let Some(b) = p.bottom {
                    let desired =
                        (view.scroll_y + view.height - b - p.flow_rect.height).min(flow_y);
                    let min_y = cb_y.min(flow_y);
                    dy = desired.max(min_y) - flow_y;
                }
                let mut dx = 0.0_f32;
                if let Some(l) = p.left {
                    let desired = (view.scroll_x + l).max(flow_x);
                    let max_x = (cb_x + p.cb_rect.width - p.flow_rect.width).max(flow_x);
                    dx = desired.min(max_x) - flow_x;
                } else if let Some(r) = p.right {
                    let desired = (view.scroll_x + view.width - r - p.flow_rect.width).min(flow_x);
                    let min_x = cb_x.min(flow_x);
                    dx = desired.max(min_x) - flow_x;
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

    #[allow(clippy::too_many_arguments)]
    fn extract_line_ref(
        &self,
        doc: &BaseDocument,
        theme: &HtmlTheme,
        epoch: u64,
        coverage: Rect,
        scroll_shifts: &[(f64, f64)],
        pos_offsets: &[(f32, f32)],
        item: LineRef,
        scene: &mut SceneSnapshot,
        groups: &mut HashMap<(usize, BlockKind), TextPaintGroup>,
    ) -> Result<(), HtmlError> {
        let mut block = self.blocks[item.block];
        let (sx, sy) = block
            .scroll_scope
            .map_or((0., 0.), |idx| scroll_shifts[idx]);
        let (esx, _) = block
            .ellipsis_scroll_scope
            .map_or((0., 0.), |idx| scroll_shifts[idx]);
        let (px, py) = block
            .positioned_root
            .map_or((0., 0.), |idx| pos_offsets[idx]);
        let top = (f64::from(item.top) + sy) as f32 + py;
        let line_bottom = (f64::from(item.bottom) + sy) as f32 + py;
        let y = coverage.y;
        let bottom = coverage.y + coverage.height;
        if top >= bottom || line_bottom <= y {
            return Ok(());
        }
        block.origin.0 += sx + f64::from(px);
        block.origin.1 += sy + f64::from(py);
        if let Some(er) = &mut block.ellipsis_right {
            *er = (f64::from(*er) + esx) as f32 + px;
        }
        let Some(clip) = self.resolve_clip(block.clip, coverage, scroll_shifts, pos_offsets) else {
            return Ok(());
        };
        if clip.y >= line_bottom || clip.y + clip.height <= top {
            return Ok(());
        }
        let node = &doc.tree()[block.node];
        let Some(el) = node.element_data() else {
            return Ok(());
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
                return Ok(());
            }
            if let Some(line) = layout_ref.get(item.line) {
                let first = scene.runs.len();
                let mut inline_boxes = Vec::new();
                let mut extraction = ExtractLine {
                    doc,
                    theme,
                    block,
                    block_index: item.block,
                    line_index: item.line,
                    inline_line_ranges: &self.inline_line_ranges,
                    epoch,
                    clip,
                    scene,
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
        Ok(())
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
            scroll_reusable: self.positioned.is_empty(),
            doc_width: self.width,
            doc_height: self.height,
            text: self.text.clone(),
            title,
            diagnostics: self.diagnostics.clone(),
            ..Default::default()
        };

        let scroll_shifts = self.compute_scroll_shifts(doc);
        let (pos_offsets, node_offsets) = self.compute_positioned_offsets(&view, &scroll_shifts);
        let mut groups: HashMap<(usize, BlockKind), TextPaintGroup> = HashMap::new();

        for item in &self.boxes {
            let (sx, sy) = item.scroll_scope.map_or((0., 0.), |idx| scroll_shifts[idx]);
            let (px, py) = item
                .positioned_root
                .map_or((0., 0.), |idx| pos_offsets[idx]);
            let shifted_rect = Rect {
                x: (f64::from(item.rect.x) + sx) as f32 + px,
                y: (f64::from(item.rect.y) + sy) as f32 + py,
                ..item.rect
            };
            if let Some(clip) = self.resolve_clip(item.clip, coverage, &scroll_shifts, &pos_offsets)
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
        for &item in self.lines[start..]
            .iter()
            .take_while(|l| l.top < bottom)
            .filter(|l| l.bottom > y)
        {
            self.extract_line_ref(
                doc,
                theme,
                epoch,
                coverage,
                &scroll_shifts,
                &pos_offsets,
                item,
                &mut scene,
                &mut groups,
            )?;
        }

        for (scope_idx, scope) in self.scroll_scopes.iter().enumerate() {
            if scope.lines.is_empty() {
                continue;
            }
            let sy = scroll_shifts[scope_idx].1 as f32;
            let local_y = y - sy;
            let local_bottom = bottom - sy;
            let start = scope
                .lines
                .partition_point(|line| line.top < local_y - scope.max_line_height - 1.0);
            for &item in scope.lines[start..]
                .iter()
                .take_while(|l| l.top < local_bottom + 1.0)
                .filter(|l| l.bottom > local_y - 1.0)
            {
                self.extract_line_ref(
                    doc,
                    theme,
                    epoch,
                    coverage,
                    &scroll_shifts,
                    &pos_offsets,
                    item,
                    &mut scene,
                    &mut groups,
                )?;
            }
        }

        for &item in &self.positioned_lines {
            self.extract_line_ref(
                doc,
                theme,
                epoch,
                coverage,
                &scroll_shifts,
                &pos_offsets,
                item,
                &mut scene,
                &mut groups,
            )?;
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

fn nested_scroll_target(mut node: &Node) -> bool {
    loop {
        if node
            .element_data()
            .is_some_and(|e| matches!(e.name.local.as_ref(), "body" | "html"))
        {
            return false;
        }
        if let Some(style) = node.primary_styles()
            && ((node.final_layout.scroll_width() > 0.
                && matches!(style.clone_overflow_x(), Overflow::Scroll | Overflow::Auto))
                || (node.final_layout.scroll_height() > 0.
                    && matches!(style.clone_overflow_y(), Overflow::Scroll | Overflow::Auto)))
        {
            return true;
        }
        let Some(parent) = node.parent else {
            return false;
        };
        node = node.with(parent);
    }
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
        nested_scroll: nested_scroll_target(target),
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
    block_index: usize,
    line_index: usize,
    inline_line_ranges: &'a HashMap<(usize, usize), (usize, usize)>,
    epoch: u64,
    clip: Rect,
    scene: &'a mut SceneSnapshot,
    inline_boxes: &'a mut Vec<InlineDecorationBox>,
    force_ellipsis: bool,
}

struct ActiveInlineSpan {
    node_id: usize,
    depth: usize,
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
                    for (depth, cid) in chain.into_iter().enumerate() {
                        if let Some(span) = active_inlines.iter_mut().find(|s| s.node_id == cid) {
                            span.left = span.left.min(left);
                            span.right = span.right.max(x);
                            span.top = span.top.min(span_top);
                            span.bottom = span.bottom.max(span_bottom);
                        } else {
                            active_inlines.push(ActiveInlineSpan {
                                node_id: cid,
                                depth,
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
        if finished_inlines.is_empty() {
            return Ok(());
        }
        finished_inlines.sort_by_key(|span| span.depth);
        let mut line_bounds: HashMap<usize, (usize, usize)> =
            HashMap::with_capacity(finished_inlines.len());
        for (idx, span) in finished_inlines.iter().enumerate() {
            line_bounds
                .entry(span.node_id)
                .and_modify(|(_, last_idx)| *last_idx = idx)
                .or_insert((idx, idx));
        }
        for (idx, span) in finished_inlines.iter().enumerate() {
            let (first_idx, last_idx) = line_bounds[&span.node_id];
            let (first_line, last_line) = self
                .inline_line_ranges
                .get(&(self.block_index, span.node_id))
                .copied()
                .unwrap_or((self.line_index, self.line_index));
            let first_fragment = self.line_index == first_line && idx == first_idx;
            let last_fragment = self.line_index == last_line && idx == last_idx;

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
            // Cross-line inline boxes only reserve horizontal padding/borders on end caps.
            let pl = if first_fragment {
                resolve_pad(&pad.padding_left).min(4.5)
            } else {
                0.
            };
            let pr = if last_fragment {
                resolve_pad(&pad.padding_right).min(4.5)
            } else {
                0.
            };
            let bt = if matches!(b.border_top_style, BorderStyle::None | BorderStyle::Hidden) {
                0.
            } else {
                b.border_top_width.to_f32_px()
            };
            let br = if !last_fragment
                || matches!(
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
            let bl = if !first_fragment
                || matches!(b.border_left_style, BorderStyle::None | BorderStyle::Hidden)
            {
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
                    first_fragment,
                    last_fragment,
                });
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use crate::{Document, RecordingBackend};
    use gpui_html_protocol::{DrawOp, HtmlTheme, Rect, SceneHeader, Viewport};
    use std::sync::Arc;

    #[test]
    fn multiline_inline_box_caps_only_first_and_last_fragments() {
        let html = r#"
            <style>
                body { margin: 0; }
                p { width: 110px; font-size: 14px; line-height: 1.5; }
                .wrapped {
                    background: #eef2f6;
                    border: 2px solid #d0d7de;
                    border-radius: 6px;
                    padding: 1px 4px;
                }
                .solo {
                    background: #dafbe1;
                    border: 2px solid #147a52;
                    border-radius: 5px;
                    padding: 1px 4px;
                }
            </style>
            <p>Start <span class="wrapped">alpha beta gamma delta epsilon zeta eta theta</span> end.</p>
            <p><span class="solo">one</span></p>
        "#;
        let view = Viewport {
            width: 400.,
            height: 400.,
            ..Default::default()
        };
        let theme = HtmlTheme::default();
        let mut doc = Document::new(html, &view, &theme).unwrap();
        let scene = doc.render(SceneHeader::default(), &view, &theme).unwrap();
        assert_eq!(
            RecordingBackend::validate(&scene).unwrap(),
            scene.estimated_bytes
        );

        let mut borders: Vec<(Rect, [f32; 4], [f32; 4])> = scene
            .ops
            .iter()
            .filter_map(|op| match op {
                DrawOp::Border {
                    rect,
                    color: 0xd0d7deff,
                    widths,
                    radii,
                    ..
                } => Some((*rect, *widths, *radii)),
                _ => None,
            })
            .collect();
        borders.sort_by(|a, b| a.0.y.total_cmp(&b.0.y));
        assert!(
            borders.len() >= 3,
            "expected >= 3 wrapped inline fragments, got {}",
            borders.len()
        );

        let mut fills: Vec<(Rect, [f32; 4])> = scene
            .ops
            .iter()
            .filter_map(|op| match op {
                DrawOp::FillRect {
                    rect,
                    color: 0xeef2f6ff,
                    radii,
                } => Some((*rect, *radii)),
                _ => None,
            })
            .collect();
        fills.sort_by(|a, b| a.0.y.total_cmp(&b.0.y));
        assert_eq!(fills.len(), borders.len());

        let (_, first_w, first_r) = borders[0];
        assert!(first_w[0] > 0. && first_w[2] > 0. && first_w[3] > 0. && first_w[1] == 0.);
        assert!(first_r[0] > 0. && first_r[3] > 0. && first_r[1] == 0. && first_r[2] == 0.);
        assert!(
            fills[0].1[0] > 0. && fills[0].1[3] > 0. && fills[0].1[1] == 0. && fills[0].1[2] == 0.
        );

        for ((_, mid_w, mid_r), (_, fill_r)) in borders[1..borders.len() - 1]
            .iter()
            .zip(&fills[1..fills.len() - 1])
        {
            assert!(mid_w[0] > 0. && mid_w[2] > 0. && mid_w[1] == 0. && mid_w[3] == 0.);
            assert_eq!(*mid_r, [0.; 4]);
            assert_eq!(*fill_r, [0.; 4]);
        }

        let last = borders.len() - 1;
        let (_, last_w, last_r) = borders[last];
        assert!(last_w[0] > 0. && last_w[2] > 0. && last_w[1] > 0. && last_w[3] == 0.);
        assert!(last_r[1] > 0. && last_r[2] > 0. && last_r[0] == 0. && last_r[3] == 0.);
        assert!(
            fills[last].1[1] > 0.
                && fills[last].1[2] > 0.
                && fills[last].1[0] == 0.
                && fills[last].1[3] == 0.
        );

        let solo_borders: Vec<([f32; 4], [f32; 4])> = scene
            .ops
            .iter()
            .filter_map(|op| match op {
                DrawOp::Border {
                    color: 0x147a52ff,
                    widths,
                    radii,
                    ..
                } => Some((*widths, *radii)),
                _ => None,
            })
            .collect();
        assert_eq!(solo_borders.len(), 1);
        assert!(solo_borders[0].0.iter().all(|&w| w > 0.));
        assert!(solo_borders[0].1.iter().all(|&r| r > 0.));
    }

    #[test]
    fn clipped_middle_fragment_stays_uncapped_during_nested_scroll() {
        let html = r#"
            <style>
                body { margin: 0; }
                #box { overflow: auto; width: 110px; height: 40px; }
                p { margin: 0; width: 100px; font-size: 14px; line-height: 40px; }
                .pill {
                    background: #eef2f6;
                    border: 2px solid #d0d7de;
                    border-radius: 6px;
                    padding: 1px 4px;
                }
            </style>
            <div id="box">
                <p><span class="pill">alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu nu xi omicron pi rho sigma</span></p>
            </div>
        "#;
        let view = Viewport {
            width: 300.,
            height: 200.,
            ..Default::default()
        };
        let theme = HtmlTheme::default();
        let mut doc = Document::new(html, &view, &theme).unwrap();
        let top_scene = doc.render(SceneHeader::default(), &view, &theme).unwrap();

        let top_borders: Vec<([f32; 4], [f32; 4])> = top_scene
            .ops
            .iter()
            .filter_map(|op| match op {
                DrawOp::Border {
                    color: 0xd0d7deff,
                    widths,
                    radii,
                    ..
                } => Some((*widths, *radii)),
                _ => None,
            })
            .collect();
        assert!(!top_borders.is_empty());
        assert!(
            top_borders[0].0[3] > 0.
                && top_borders[0].0[1] == 0.
                && top_borders[0].1[0] > 0.
                && top_borders[0].1[1] == 0.
        );

        let box_key = top_scene
            .hits
            .iter()
            .find(|h| h.id == "box")
            .expect("scrollable box hit")
            .node;
        assert_eq!(doc.scroll_nested(box_key, 0., 80.).unwrap(), (0., 0.));

        let mid_scene = doc.render(SceneHeader::default(), &view, &theme).unwrap();
        assert!(Arc::ptr_eq(&top_scene.text, &mid_scene.text));
        let mid_borders: Vec<([f32; 4], [f32; 4])> = mid_scene
            .ops
            .iter()
            .filter_map(|op| match op {
                DrawOp::Border {
                    color: 0xd0d7deff,
                    widths,
                    radii,
                    ..
                } => Some((*widths, *radii)),
                _ => None,
            })
            .collect();
        assert!(
            !mid_borders.is_empty(),
            "middle fragment should remain visible after scrolling"
        );
        for (widths, radii) in mid_borders {
            assert!(
                widths[0] > 0. && widths[2] > 0. && widths[1] == 0. && widths[3] == 0.,
                "middle fragment must not draw side borders when first/last lines are clipped: {widths:?}"
            );
            assert_eq!(radii, [0.; 4]);
        }
    }
}
