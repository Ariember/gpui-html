//! Direct Blitz-DOM to GPUI-native SceneSnapshot painter.
//!
//! Reads resolved Stylo styles, Taffy geometry, and Parley text groups directly
//! from `BaseDocument`, mapping CSS backgrounds, rounded corners, border styles,
//! Gaussian box shadows, linear/radial gradients, table rows, inline boxes,
//! form controls, images (`object-fit`), and sticky/fixed positioning onto
//! GPUI's native GPU primitives with zero global locks and zero layer caps.
mod background;

use super::{
    font_match::resolve_font_stack,
    text_extract::{
        BlockKind, InlineDecorationBox, LayoutIndex, PaintState, intersect, union_rect,
    },
};
use blitz_dom::{BaseDocument, Node, node::NodeData, util::ToColorColor};
use gpui_html_protocol::{
    BorderLineStyle, Color as RgbaColor, DrawOp, HtmlError, HtmlTheme, ImageFit, PathCmd, Rect,
    SceneSnapshot,
};
use peniko::Color;
use style::properties::{
    ComputedValues,
    generated::longhands::{
        background_clip::single_value::computed_value::T as BackgroundClip,
        background_origin::single_value::computed_value::T as BackgroundOrigin,
        border_collapse::computed_value::T as BorderCollapse,
        object_fit::computed_value::T as ObjectFit, visibility::computed_value::T as Visibility,
    },
};
use style::values::{
    computed::{
        BackgroundSize, BorderCornerRadius, CSSPixelLength, Gradient as StyloGradient, Length,
        LineDirection, Overflow, font::FontStyle,
    },
    generics::{
        color::GenericColor,
        image::{
            EndingShape, GenericCircle, GenericEllipse, GenericEndingShape, GenericGradient,
            GenericGradientItem, GenericImage, GradientFlags, ShapeExtent,
        },
        length::GenericLengthPercentageOrAuto as Lpa,
    },
    specified::{
        BorderStyle, OutlineStyle,
        box_::DisplayInside,
        percentage::ToPercentage,
        position::{HorizontalPositionKeyword, VerticalPositionKeyword},
    },
};

pub(super) fn rgba(color: Color, alpha: f32) -> RgbaColor {
    let mut c = color.components;
    c[3] *= alpha;
    u32::from_be_bytes(c.map(|v| (v.clamp(0., 1.) * 255.).round() as u8))
}

fn scale_alpha(color: RgbaColor, opacity: f32) -> RgbaColor {
    if opacity >= 1.0 {
        return color;
    }
    let a = ((color & 255) as f32 * opacity.clamp(0., 1.)).round() as u32;
    (color & !255) | a.min(255)
}

fn lighten_color(color: RgbaColor, factor: f32) -> RgbaColor {
    let [r, g, b, a] = color.to_be_bytes();
    let mix = |v: u8| ((v as f32 + (255. - v as f32) * factor).clamp(0., 255.)).round() as u8;
    u32::from_be_bytes([mix(r), mix(g), mix(b), a])
}

fn darken_color(color: RgbaColor, factor: f32) -> RgbaColor {
    let [r, g, b, a] = color.to_be_bytes();
    let mix = |v: u8| ((v as f32 * (1. - factor)).clamp(0., 255.)).round() as u8;
    u32::from_be_bytes([mix(r), mix(g), mix(b), a])
}

fn resolve_radii(style: &ComputedValues, rect: Rect) -> [f32; 4] {
    let b = style.get_border();
    let rw = CSSPixelLength::new(rect.width.max(0.));
    let rh = CSSPixelLength::new(rect.height.max(0.));
    let resolve = |r: &BorderCornerRadius| -> (f32, f32) {
        (
            r.0.width.0.resolve(rw).px().max(0.),
            r.0.height.0.resolve(rh).px().max(0.),
        )
    };
    let tl = resolve(&b.border_top_left_radius);
    let tr = resolve(&b.border_top_right_radius);
    let br = resolve(&b.border_bottom_right_radius);
    let bl = resolve(&b.border_bottom_left_radius);

    // W3C CSS Backgrounds 3 §5.5 overlapping-corner reduction factor.
    let mut factor = 1.0_f32;
    for (sum, side) in [
        (tl.0 + tr.0, rect.width),
        (bl.0 + br.0, rect.width),
        (tl.1 + bl.1, rect.height),
        (tr.1 + br.1, rect.height),
    ] {
        if sum > 0. && side >= 0. {
            factor = factor.min(side / sum);
        }
    }
    [
        tl.0.min(tl.1) * factor,
        tr.0.min(tr.1) * factor,
        br.0.min(br.1) * factor,
        bl.0.min(bl.1) * factor,
    ]
}

fn shrink_radii(radii: [f32; 4], inset: [f32; 4]) -> [f32; 4] {
    // inset: [top, right, bottom, left]
    [
        (radii[0] - inset[0].max(inset[3])).max(0.),
        (radii[1] - inset[0].max(inset[1])).max(0.),
        (radii[2] - inset[2].max(inset[1])).max(0.),
        (radii[3] - inset[2].max(inset[3])).max(0.),
    ]
}

fn inset_rect(r: Rect, inset: [f32; 4]) -> Rect {
    // inset: [top, right, bottom, left]
    Rect {
        x: r.x + inset[3],
        y: r.y + inset[0],
        width: (r.width - inset[3] - inset[1]).max(0.),
        height: (r.height - inset[0] - inset[2]).max(0.),
    }
}

/// If a child box touches a clipped ancestor's rounded corner, clamp its corner
/// radius up to the ancestor's rounded-clip radius so overflow:hidden + border-radius
/// clips images and progress-bar fills cleanly on GPU.
fn inherit_rounded_clip(
    rect: Rect,
    mut radii: [f32; 4],
    rounded_clip: Option<(Rect, [f32; 4])>,
) -> [f32; 4] {
    let Some((cr, cradii)) = rounded_clip else {
        return radii;
    };
    if cradii.iter().all(|&r| r <= 0.) {
        return radii;
    }
    let eps = 1.5;
    let at_left = rect.x <= cr.x + eps;
    let at_top = rect.y <= cr.y + eps;
    let at_right = rect.x + rect.width >= cr.x + cr.width - eps;
    let at_bottom = rect.y + rect.height >= cr.y + cr.height - eps;
    if at_top && at_left {
        radii[0] = radii[0].max(cradii[0]);
    }
    if at_top && at_right {
        radii[1] = radii[1].max(cradii[1]);
    }
    if at_bottom && at_right {
        radii[2] = radii[2].max(cradii[2]);
    }
    if at_bottom && at_left {
        radii[3] = radii[3].max(cradii[3]);
    }
    radii
}

#[derive(Clone, Copy)]
struct TableCollapseCtx {
    table_origin: (f32, f32),
    cell_edges: bool,
}

#[derive(Clone, Copy)]
struct RoundedClip {
    rect: Rect,
    radii: [f32; 4],
}

enum BackgroundBox {
    Canvas,
    Block,
    Inline,
}

struct Painter<'a> {
    doc: &'a BaseDocument,
    scene: &'a mut SceneSnapshot,
    layout: &'a LayoutIndex,
    state: PaintState,
    theme: &'a HtmlTheme,
    clips: Vec<Rect>,
    rounded_clips: Vec<Option<RoundedClip>>,
    root_canvas_owner: Option<usize>,
    image_sizes: &'a mut dyn FnMut(&str) -> Option<(u32, u32)>,
    background_bytes: usize,
    svg_budget: super::svg::Budget,
}

pub(crate) fn paint(
    doc: &BaseDocument,
    scene: &mut SceneSnapshot,
    layout: &LayoutIndex,
    state: PaintState,
    theme: &HtmlTheme,
    image_sizes: &mut dyn FnMut(&str) -> Option<(u32, u32)>,
) -> Result<(), HtmlError> {
    let mut painter = Painter {
        doc,
        scene,
        layout,
        state,
        theme,
        clips: Vec::new(),
        rounded_clips: Vec::new(),
        root_canvas_owner: None,
        image_sizes,
        background_bytes: 0,
        svg_budget: Default::default(),
    };
    painter.paint_document();
    if !painter.clips.is_empty() {
        return Err(HtmlError::EngineError("Invalid clip stack".into()));
    }
    // Safety net: ensure every extracted TextRun is emitted exactly once even if
    // an unusual DOM structure skipped its owning block.
    if !painter.state.groups.is_empty() {
        let mut leftover: Vec<_> = painter.state.groups.drain().collect();
        leftover.sort_by_key(|((node_id, _), _)| *node_id);
        for (_, group) in leftover {
            for idx in group.runs {
                painter.scene.ops.push(DrawOp::TextRun(idx));
            }
        }
    }
    Ok(())
}

impl<'a> Painter<'a> {
    fn clip(&self) -> Rect {
        self.clips.last().copied().unwrap_or(self.scene.coverage)
    }

    fn active_rounded_clip(&self) -> Option<(Rect, [f32; 4])> {
        self.rounded_clips
            .iter()
            .rev()
            .find_map(|entry| entry.map(|rc| (rc.rect, rc.radii)))
    }

    fn visible(&self, rect: Rect) -> bool {
        intersect(self.clip(), rect).is_some()
    }

    fn push_clip(&mut self, rect: Rect, radii: [f32; 4]) -> bool {
        let clipped = intersect(self.clip(), rect).unwrap_or_default();
        self.clips.push(clipped);
        let rc = if radii.iter().any(|&r| r > 0.) {
            Some(RoundedClip { rect, radii })
        } else {
            None
        };
        self.rounded_clips.push(rc);
        let start_idx = self.scene.ops.len();
        self.scene.ops.push(DrawOp::PushClip(clipped));
        let _ = start_idx;
        true
    }

    fn pop_clip(&mut self, push_op_index: usize) {
        self.clips.pop();
        self.rounded_clips.pop();
        if self.scene.ops.len() == push_op_index + 1 {
            self.scene.ops.pop();
        } else {
            self.scene.ops.push(DrawOp::PopClip);
        }
    }

    fn paint_document(&mut self) {
        let root = self.doc.root_element();
        let cover = self.scene.coverage;
        let body_id = root.children.iter().copied().find(|&id| {
            self.doc
                .get_node(id)
                .and_then(|n| n.element_data())
                .is_some_and(|el| el.name.local.as_ref() == "body")
        });

        let has_canvas_bg = |node: &Node| -> bool {
            node.primary_styles().is_some_and(|s| {
                let current = s.clone_color();
                let bg = s.get_background();
                let solid = bg
                    .background_color
                    .resolve_to_absolute(&current)
                    .as_color_color();
                solid.components[3] > 0.
                    || bg
                        .background_image
                        .0
                        .iter()
                        .any(|i| !matches!(i, GenericImage::None))
            })
        };

        // W3C CSS Backgrounds 3 §2.11.2 canvas background propagation:
        // prefer `<html>`, otherwise propagate `<body>` to the whole canvas.
        let owner = if has_canvas_bg(root) {
            Some(root.id)
        } else {
            body_id.filter(|&id| self.doc.get_node(id).is_some_and(has_canvas_bg))
        };
        self.root_canvas_owner = owner;

        if let Some(owner_id) = owner
            && let Some(style) = self.doc.get_node(owner_id).and_then(|n| n.primary_styles())
        {
            self.paint_backgrounds(
                &style,
                cover,
                cover,
                cover,
                [0.; 4],
                1.0,
                BackgroundBox::Canvas,
            );
        } else {
            self.scene.ops.push(DrawOp::FillRect {
                rect: cover,
                color: self.theme.background,
                radii: [0.; 4],
            });
        }

        self.paint_node(root.id, (0.0, 0.0), 1.0, None);
    }

    fn paint_node(
        &mut self,
        node_id: usize,
        parent: (f64, f64),
        inherited_opacity: f32,
        table_ctx: Option<TableCollapseCtx>,
    ) {
        let node = &self.doc.tree()[node_id];
        match &node.data {
            NodeData::Element(_) | NodeData::AnonymousBlock(_) => {}
            _ => return,
        }
        let Some(el) = node.element_data() else {
            return;
        };
        let Some(style) = node.primary_styles() else {
            return;
        };
        if matches!(node.style.display, taffy::Display::None) {
            return;
        }
        if el.name.local.as_ref() == "input"
            && el.attr(blitz_dom::LocalName::from("type")) == Some("hidden")
        {
            return;
        }
        let opacity = inherited_opacity * style.get_effects().opacity.clamp(0., 1.);
        if opacity <= 0.0 {
            return;
        }

        let has_positioned = self.layout.has_positioned.contains(&node_id);
        let (stick_dx, stick_dy) = self
            .state
            .offsets
            .get(&node_id)
            .copied()
            .unwrap_or((0., 0.));

        let l = node.unrounded_layout;
        let x = parent.0 + f64::from(l.location.x) + f64::from(stick_dx);
        let y = parent.1 + f64::from(l.location.y) + f64::from(stick_dy);
        let border_box = Rect {
            x: x as f32,
            y: y as f32,
            width: l.size.width,
            height: l.size.height,
        };
        if !border_box.valid() {
            return;
        }

        let transform = compute_2d_transform(&style, border_box);

        // Fast viewport subtree culling using precomputed subtree bounds.
        if !has_positioned
            && stick_dx == 0.
            && stick_dy == 0.
            && transform.is_none()
            && let Some(&sub) = self.layout.subtree_bounds.get(&node_id)
            && !self.visible(sub)
        {
            return;
        }

        let self_visible = style.get_inherited_box().visibility == Visibility::Visible;
        let border = node.final_layout.border;
        let padding = node.final_layout.padding;
        let b_insets = [border.top, border.right, border.bottom, border.left];
        let p_insets = [padding.top, padding.right, padding.bottom, padding.left];
        let padding_box = inset_rect(border_box, b_insets);
        let content_box = inset_rect(padding_box, p_insets);
        let radii = resolve_radii(&style, border_box);
        let padding_radii = shrink_radii(radii, b_insets);

        let pushed_transform = if let Some(m) = transform {
            self.scene.ops.push(DrawOp::PushTransform(m));
            true
        } else {
            false
        };

        let is_root_canvas = self.root_canvas_owner == Some(node_id);

        if self_visible {
            // 1. Outset box-shadows (behind background, in reverse CSS order)
            self.paint_box_shadows(&style, border_box, radii, opacity, false);

            // 2. Backgrounds, skipping root canvas background already painted
            if !is_root_canvas {
                self.paint_backgrounds(
                    &style,
                    border_box,
                    padding_box,
                    content_box,
                    radii,
                    opacity,
                    BackgroundBox::Block,
                );
            }

            // 3. Inset box-shadows (above background, below border & content)
            self.paint_box_shadows(&style, padding_box, padding_radii, opacity, true);

            // 4. Table row groups (<thead>/<tbody>/<tfoot>) & rows (<tr>)
            if node.flags.is_table_root() {
                self.paint_table_rows(node_id, (x, y), opacity);
            }

            // 5. Element borders (with border-style & border-collapse support)
            self.paint_borders(&style, border_box, b_insets, radii, opacity, table_ctx);
        }

        // 6. Overflow clipping (NEVER force-clip merely because opacity < 1.0!)
        let ox = style.clone_overflow_x();
        let oy = style.clone_overflow_y();
        let clips_overflow = !matches!(ox, Overflow::Visible) || !matches!(oy, Overflow::Visible);
        let clip_push_index = if clips_overflow {
            let idx = self.scene.ops.len();
            self.push_clip(padding_box, padding_radii);
            Some(idx)
        } else {
            None
        };

        // 7. Scrolled content origin for children, images, controls, and text
        let child_origin = (x - node.scroll_offset.x, y - node.scroll_offset.y);

        if self_visible {
            // Replaced <img>
            if el.name.local.as_ref() == "img" {
                self.paint_image(&style, content_box, radii, opacity, el);
            } else if el.name.local.as_ref() == "svg" && self.visible(content_box) {
                super::svg::paint(node, content_box, opacity, self.scene, &mut self.svg_budget);
            }

            // Native form controls (checkbox, radio, placeholder, password, select)
            self.paint_form_control(node, &style, border_box, content_box, opacity);

            // Outside list marker
            self.emit_text_group(node_id, BlockKind::Marker, opacity);

            // Inline layout (inline decoration boxes + text runs)
            self.emit_text_group(node_id, BlockKind::Paragraph, opacity);

            // Text input editor text
            self.emit_text_group(node_id, BlockKind::Control, opacity);
        }

        // 8. Children in z-index paint order
        let child_table_ctx = if node.flags.is_table_root() {
            let collapsed = style.get_inherited_table().border_collapse == BorderCollapse::Collapse;
            Some(TableCollapseCtx {
                table_origin: (padding_box.x, padding_box.y),
                cell_edges: collapsed,
            })
        } else {
            None
        };

        if let Some(children) = node.paint_children.borrow().as_ref() {
            for &child_id in children {
                self.paint_node(child_id, child_origin, opacity, child_table_ctx);
            }
        }

        // 9. Subtle nested scrollbars for scrollable sub-containers (e.g. wide tables, code blocks)
        if self_visible
            && !matches!(el.name.local.as_ref(), "html" | "body")
            && (matches!(ox, Overflow::Auto | Overflow::Scroll)
                || matches!(oy, Overflow::Auto | Overflow::Scroll))
        {
            self.paint_nested_scrollbars(node, padding_box, ox, oy, opacity);
        }

        if let Some(idx) = clip_push_index {
            self.pop_clip(idx);
        }

        // 10. Outline (painted outside border-box after children)
        if self_visible {
            self.paint_outline(&style, border_box, radii, opacity);
        }

        if pushed_transform {
            self.scene.ops.push(DrawOp::PopTransform);
        }
    }

    fn emit_text_group(&mut self, node_id: usize, kind: BlockKind, opacity: f32) {
        let Some(group) = self.state.groups.remove(&(node_id, kind)) else {
            return;
        };
        for inline_box in group.inline_boxes {
            self.paint_inline_box(inline_box, opacity);
        }
        for idx in group.runs {
            if let Some(run) = self.scene.runs.get_mut(idx)
                && opacity < 1.0
            {
                run.color = scale_alpha(run.color, opacity);
                if let Some(dc) = &mut run.decoration_color {
                    *dc = scale_alpha(*dc, opacity);
                }
                for sh in &mut run.shadows {
                    sh.color = scale_alpha(sh.color, opacity);
                }
            }
            self.scene.ops.push(DrawOp::TextRun(idx));
        }
    }

    fn paint_inline_box(&mut self, ibox: InlineDecorationBox, opacity: f32) {
        let Some(node) = self.doc.get_node(ibox.node_id) else {
            return;
        };
        let Some(style) = node.primary_styles() else {
            return;
        };
        if !self.visible(ibox.rect) {
            return;
        }
        let b = style.get_border();
        let bw = |s: BorderStyle, w: f32| {
            if matches!(s, BorderStyle::None | BorderStyle::Hidden) {
                0.
            } else {
                w
            }
        };
        let widths = [
            bw(b.border_top_style, b.border_top_width.to_f32_px()),
            if ibox.last_fragment {
                bw(b.border_right_style, b.border_right_width.to_f32_px())
            } else {
                0.
            },
            bw(b.border_bottom_style, b.border_bottom_width.to_f32_px()),
            if ibox.first_fragment {
                bw(b.border_left_style, b.border_left_width.to_f32_px())
            } else {
                0.
            },
        ];
        let mut radii = resolve_radii(&style, ibox.rect);
        if !ibox.first_fragment {
            radii[0] = 0.;
            radii[3] = 0.;
        }
        if !ibox.last_fragment {
            radii[1] = 0.;
            radii[2] = 0.;
        }
        let padding_box = inset_rect(ibox.rect, widths);
        self.paint_box_shadows(&style, ibox.rect, radii, opacity, false);
        self.paint_backgrounds(
            &style,
            ibox.rect,
            padding_box,
            padding_box,
            radii,
            opacity,
            BackgroundBox::Inline,
        );
        self.paint_borders(&style, ibox.rect, widths, radii, opacity, None);
    }

    fn paint_box_shadows(
        &mut self,
        style: &ComputedValues,
        rect: Rect,
        radii: [f32; 4],
        opacity: f32,
        inset: bool,
    ) {
        let shadows = &style.get_effects().box_shadow.0;
        if shadows.is_empty() {
            return;
        }
        let current = style.clone_color();
        // CSS draws shadows back-to-front (last declared shadow underneath).
        for shadow in shadows.iter().rev() {
            if shadow.inset != inset {
                continue;
            }
            let c = shadow
                .base
                .color
                .resolve_to_absolute(&current)
                .as_color_color();
            let color = rgba(c, opacity);
            if color & 255 == 0 {
                continue;
            }
            let offset_x = shadow.base.horizontal.px();
            let offset_y = shadow.base.vertical.px();
            let blur = shadow.base.blur.px().max(0.);
            let spread = shadow.spread.px();
            let reach = spread.max(0.) + blur * 2.0;
            let bounds = Rect {
                x: rect.x + offset_x - reach,
                y: rect.y + offset_y - reach,
                width: (rect.width + reach * 2.).max(0.),
                height: (rect.height + reach * 2.).max(0.),
            };
            if !self.visible(bounds) && !self.visible(rect) {
                continue;
            }
            self.scene.ops.push(DrawOp::BoxShadow {
                rect,
                radii,
                offset_x,
                offset_y,
                blur,
                spread,
                color,
                inset,
            });
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_backgrounds(
        &mut self,
        style: &ComputedValues,
        border_box: Rect,
        padding_box: Rect,
        content_box: Rect,
        border_radii: [f32; 4],
        opacity: f32,
        target: BackgroundBox,
    ) {
        let bg = style.get_background();
        let current = style.clone_color();
        let b_insets = [
            (padding_box.y - border_box.y).max(0.),
            ((border_box.x + border_box.width) - (padding_box.x + padding_box.width)).max(0.),
            ((border_box.y + border_box.height) - (padding_box.y + padding_box.height)).max(0.),
            (padding_box.x - border_box.x).max(0.),
        ];
        let p_insets = [
            (content_box.y - padding_box.y).max(0.),
            ((padding_box.x + padding_box.width) - (content_box.x + content_box.width)).max(0.),
            ((padding_box.y + padding_box.height) - (content_box.y + content_box.height)).max(0.),
            (content_box.x - padding_box.x).max(0.),
        ];
        let active_rc = self.active_rounded_clip();
        let clip_rect_and_radii = |clip: BackgroundClip| -> (Rect, [f32; 4]) {
            let (r, rad) = match clip {
                BackgroundClip::BorderBox => (border_box, border_radii),
                BackgroundClip::PaddingBox => (padding_box, shrink_radii(border_radii, b_insets)),
                BackgroundClip::ContentBox => (
                    content_box,
                    shrink_radii(shrink_radii(border_radii, b_insets), p_insets),
                ),
            };
            let rad = if matches!(target, BackgroundBox::Block) {
                inherit_rounded_clip(r, rad, active_rc)
            } else {
                rad
            };
            (r, rad)
        };

        // 1. Solid background-color (clips to the bottom-most background-clip layer)
        let last_idx = bg.background_image.0.len().saturating_sub(1);
        let solid_clip = bg.background_clip.0[last_idx % bg.background_clip.0.len()];
        let (solid_rect, solid_radii) = clip_rect_and_radii(solid_clip);
        let solid_color = rgba(
            bg.background_color
                .resolve_to_absolute(&current)
                .as_color_color(),
            opacity,
        );
        if solid_color & 255 != 0
            && self.visible(solid_rect)
            && solid_rect.width > 0.
            && solid_rect.height > 0.
        {
            self.scene.ops.push(DrawOp::FillRect {
                rect: solid_rect,
                color: solid_color,
                radii: solid_radii,
            });
        }

        // 2. Background layers, painted back-to-front.
        for (idx, layer) in bg.background_image.0.iter().enumerate().rev() {
            let clip_mode = bg.background_clip.0[idx % bg.background_clip.0.len()];
            let origin_mode = bg.background_origin.0[idx % bg.background_origin.0.len()];
            let (clip_rect, clip_radii) = clip_rect_and_radii(clip_mode);
            if !self.visible(clip_rect) || clip_rect.width <= 0. || clip_rect.height <= 0. {
                continue;
            }
            let origin_rect = match origin_mode {
                BackgroundOrigin::BorderBox => border_box,
                BackgroundOrigin::PaddingBox => padding_box,
                BackgroundOrigin::ContentBox => content_box,
            };
            if let GenericImage::Url(url) = layer {
                // Canvas tiling starts at the document origin, independent of
                // which prefetch band is currently being extracted.
                let origin = if matches!(target, BackgroundBox::Canvas) {
                    Rect {
                        width: self.scene.viewport.width,
                        height: self.scene.viewport.height,
                        ..Rect::default()
                    }
                } else {
                    origin_rect
                };
                self.paint_background_url(
                    style,
                    idx,
                    url.url().map(|u| u.as_str()),
                    background::Layer {
                        origin,
                        clip: clip_rect,
                        radii: clip_radii,
                        opacity,
                    },
                );
                continue;
            }
            let GenericImage::Gradient(grad) = layer else {
                continue;
            };
            let bg_size = &bg.background_size.0[idx % bg.background_size.0.len()];
            let fills_origin = matches!(
                bg_size,
                BackgroundSize::Cover
                    | BackgroundSize::Contain
                    | BackgroundSize::ExplicitSize {
                        width: Lpa::Auto,
                        height: Lpa::Auto,
                    }
            );
            let (tile_w, tile_h) = match bg_size {
                BackgroundSize::ExplicitSize { width, height } => {
                    let w = match width {
                        Lpa::LengthPercentage(lp) => {
                            lp.0.resolve(Length::new(origin_rect.width)).px()
                        }
                        Lpa::Auto => origin_rect.width,
                    };
                    let h = match height {
                        Lpa::LengthPercentage(lp) => {
                            lp.0.resolve(Length::new(origin_rect.height)).px()
                        }
                        Lpa::Auto => origin_rect.height,
                    };
                    (w.max(0.), h.max(0.))
                }
                BackgroundSize::Cover | BackgroundSize::Contain => {
                    (origin_rect.width, origin_rect.height)
                }
            };
            let pos_x = bg.background_position_x.0[idx % bg.background_position_x.0.len()]
                .resolve(Length::new(origin_rect.width - tile_w))
                .px();
            let pos_y = bg.background_position_y.0[idx % bg.background_position_y.0.len()]
                .resolve(Length::new(origin_rect.height - tile_h))
                .px();
            let tile_rect = Rect {
                x: origin_rect.x + pos_x,
                y: origin_rect.y + pos_y,
                width: tile_w,
                height: tile_h,
            };
            let same_box = (fills_origin && pos_x.abs() < 0.5 && pos_y.abs() < 0.5)
                || ((tile_rect.x - clip_rect.x).abs() < 0.5
                    && (tile_rect.y - clip_rect.y).abs() < 0.5
                    && (tile_rect.width - clip_rect.width).abs() < 0.5
                    && (tile_rect.height - clip_rect.height).abs() < 0.5);
            if same_box {
                self.paint_gradient(grad, clip_rect, clip_radii, &current, opacity);
            } else {
                let tile_radii =
                    inherit_rounded_clip(tile_rect, [0.; 4], Some((clip_rect, clip_radii)));
                let push_idx = self.scene.ops.len();
                self.push_clip(clip_rect, clip_radii);
                self.paint_gradient(grad, tile_rect, tile_radii, &current, opacity);
                self.pop_clip(push_idx);
            }
        }
    }

    fn paint_gradient(
        &mut self,
        grad: &StyloGradient,
        rect: Rect,
        radii: [f32; 4],
        current: &style::color::AbsoluteColor,
        opacity: f32,
    ) {
        if rect.width <= 0. || rect.height <= 0. {
            return;
        }
        match grad {
            GenericGradient::Linear {
                direction,
                items,
                flags,
                ..
            } => {
                let angle_deg = match direction {
                    LineDirection::Angle(a) => a.degrees().rem_euclid(360.),
                    LineDirection::Horizontal(HorizontalPositionKeyword::Right) => 90.,
                    LineDirection::Horizontal(HorizontalPositionKeyword::Left) => 270.,
                    LineDirection::Vertical(VerticalPositionKeyword::Bottom) => 180.,
                    LineDirection::Vertical(VerticalPositionKeyword::Top) => 0.,
                    LineDirection::Corner(h, v) => {
                        // W3C CSS Images 3 §3.2.1 magic corner direction
                        let sx = match h {
                            HorizontalPositionKeyword::Right => rect.height,
                            HorizontalPositionKeyword::Left => -rect.height,
                        };
                        let sy = match v {
                            VerticalPositionKeyword::Bottom => rect.width,
                            VerticalPositionKeyword::Top => -rect.width,
                        };
                        sx.atan2(-sy).to_degrees().rem_euclid(360.)
                    }
                };
                let rad = angle_deg.to_radians();
                let grad_len =
                    (rect.width * rad.sin().abs() + rect.height * rad.cos().abs()).max(1.);
                let repeating = flags.contains(GradientFlags::REPEATING);
                let stops = resolve_gradient_stops(items, grad_len, current, opacity, repeating);
                if stops.len() >= 2 {
                    self.scene.ops.push(DrawOp::LinearGradient {
                        rect,
                        angle: angle_deg,
                        stops,
                        radii,
                    });
                } else if let Some(&(_, c)) = stops.first() {
                    self.scene.ops.push(DrawOp::FillRect {
                        rect,
                        color: c,
                        radii,
                    });
                }
            }
            GenericGradient::Radial {
                shape,
                position,
                items,
                flags,
                ..
            } => {
                let cx = position
                    .horizontal
                    .resolve(CSSPixelLength::new(rect.width))
                    .px();
                let cy = position
                    .vertical
                    .resolve(CSSPixelLength::new(rect.height))
                    .px();
                let (rx, ry) = resolve_radial_extents(shape, rect.width, rect.height, cx, cy);
                let repeating = flags.contains(GradientFlags::REPEATING);
                let stops =
                    resolve_gradient_stops(items, rx.max(ry).max(1.), current, opacity, repeating);
                if stops.is_empty() {
                    return;
                }
                let outer_color = stops.last().unwrap().1;
                self.scene.ops.push(DrawOp::FillRect {
                    rect,
                    color: outer_color,
                    radii,
                });
                if stops.len() >= 2 && rx > 0.5 && ry > 0.5 {
                    let push_idx = self.scene.ops.len();
                    self.push_clip(rect, radii);
                    // Smooth layered concentric ellipses from outside -> center
                    let steps = 20usize;
                    for i in (0..steps).rev() {
                        let t = (i as f32 + 0.5) / steps as f32;
                        let color = sample_stops(&stops, t);
                        if color & 255 == 0 {
                            continue;
                        }
                        let ew = rx * t * 2.;
                        let eh = ry * t * 2.;
                        let r = (ew.min(eh) * 0.5).max(0.);
                        self.scene.ops.push(DrawOp::FillRect {
                            rect: Rect {
                                x: rect.x + cx - ew * 0.5,
                                y: rect.y + cy - eh * 0.5,
                                width: ew,
                                height: eh,
                            },
                            color,
                            radii: [r; 4],
                        });
                    }
                    self.pop_clip(push_idx);
                }
            }
            GenericGradient::Conic { items, .. } => {
                // Approximate conic gradient with its first resolved color stop cleanly clipped.
                if let Some(first_color) = items.iter().find_map(|item| match item {
                    GenericGradientItem::SimpleColorStop(c)
                    | GenericGradientItem::ComplexColorStop { color: c, .. } => Some(rgba(
                        c.resolve_to_absolute(current).as_color_color(),
                        opacity,
                    )),
                    _ => None,
                }) {
                    self.scene.ops.push(DrawOp::FillRect {
                        rect,
                        color: first_color,
                        radii,
                    });
                }
            }
        }
    }

    /// Paint `<thead>`/`<tbody>`/`<tfoot>` and `<tr>` backgrounds & borders underneath cells.
    /// `blitz-dom 0.2` omits row/group nodes from `table.paint_children`, so walking DOM
    /// table rows here restores CSS zebra striping (`tbody tr:nth-child(even)`) and row styling.
    fn paint_table_rows(&mut self, table_id: usize, table_origin: (f64, f64), opacity: f32) {
        let children: Vec<usize> = self.doc.tree()[table_id].children.clone();
        for child_id in children {
            let Some(child) = self.doc.get_node(child_id) else {
                continue;
            };
            let Some(style) = child.primary_styles() else {
                continue;
            };
            match style.clone_display().inside() {
                DisplayInside::TableRowGroup
                | DisplayInside::TableHeaderGroup
                | DisplayInside::TableFooterGroup => {
                    let row_ids: Vec<usize> = child.children.clone();
                    let mut group_rect: Option<Rect> = None;
                    let mut row_rects: Vec<(usize, Rect)> = Vec::with_capacity(row_ids.len());
                    for row_id in row_ids {
                        if let Some(r) = self.table_row_rect(row_id, table_origin) {
                            group_rect = union_rect(group_rect, r);
                            row_rects.push((row_id, r));
                        }
                    }
                    if let Some(gr) = group_rect
                        && self.visible(gr)
                    {
                        self.paint_table_band_box(&style, gr, opacity);
                    }
                    for (row_id, rr) in row_rects {
                        if self.visible(rr)
                            && let Some(rstyle) =
                                self.doc.get_node(row_id).and_then(|n| n.primary_styles())
                        {
                            self.paint_table_band_box(&rstyle, rr, opacity);
                        }
                    }
                }
                DisplayInside::TableRow => {
                    if let Some(rr) = self.table_row_rect(child_id, table_origin)
                        && self.visible(rr)
                    {
                        self.paint_table_band_box(&style, rr, opacity);
                    }
                }
                _ => {}
            }
        }
    }

    fn table_row_rect(&self, row_id: usize, table_origin: (f64, f64)) -> Option<Rect> {
        let row = self.doc.get_node(row_id)?;
        let mut rect: Option<Rect> = None;
        for &cell_id in &row.children {
            let Some(cell) = self.doc.get_node(cell_id) else {
                continue;
            };
            if matches!(cell.style.display, taffy::Display::None) {
                continue;
            }
            let l = cell.unrounded_layout;
            if l.size.width <= 0. && l.size.height <= 0. {
                continue;
            }
            rect = union_rect(
                rect,
                Rect {
                    x: (table_origin.0 + f64::from(l.location.x)) as f32,
                    y: (table_origin.1 + f64::from(l.location.y)) as f32,
                    width: l.size.width,
                    height: l.size.height,
                },
            );
        }
        rect
    }

    fn paint_table_band_box(&mut self, style: &ComputedValues, rect: Rect, opacity: f32) {
        if style.get_inherited_box().visibility != Visibility::Visible {
            return;
        }
        let op = opacity * style.get_effects().opacity.clamp(0., 1.);
        if op <= 0. {
            return;
        }
        self.paint_backgrounds(style, rect, rect, rect, [0.; 4], op, BackgroundBox::Block);
        let b = style.get_border();
        let bw = |s: BorderStyle, w: f32| {
            if matches!(s, BorderStyle::None | BorderStyle::Hidden) {
                0.
            } else {
                w
            }
        };
        let widths = [
            bw(b.border_top_style, b.border_top_width.to_f32_px()),
            bw(b.border_right_style, b.border_right_width.to_f32_px()),
            bw(b.border_bottom_style, b.border_bottom_width.to_f32_px()),
            bw(b.border_left_style, b.border_left_width.to_f32_px()),
        ];
        if widths.iter().any(|&w| w > 0.) {
            self.paint_borders(style, rect, widths, [0.; 4], op, None);
        }
    }

    fn paint_borders(
        &mut self,
        style: &ComputedValues,
        rect: Rect,
        mut widths: [f32; 4],
        radii: [f32; 4],
        opacity: f32,
        table_ctx: Option<TableCollapseCtx>,
    ) {
        if !self.visible(rect) || rect.width <= 0. && rect.height <= 0. {
            return;
        }
        let b = style.get_border();
        let styles = [
            b.border_top_style,
            b.border_right_style,
            b.border_bottom_style,
            b.border_left_style,
        ];
        for i in 0..4 {
            if matches!(styles[i], BorderStyle::None | BorderStyle::Hidden) {
                widths[i] = 0.;
            }
        }
        // In `border-collapse: collapse` tables, adjacent cells abut directly in
        // Taffy's grid. Suppressing duplicate interior top/left edges when opposite
        // edges are also bordered turns 2px doubled lines into crisp 1px hairlines.
        if let Some(ctx) = table_ctx
            && ctx.cell_edges
        {
            if rect.y > ctx.table_origin.1 + 0.5
                && widths[0] > 0.
                && widths[2] > 0.
                && widths[0] <= 1.5
            {
                widths[0] = 0.;
            }
            if rect.x > ctx.table_origin.0 + 0.5
                && widths[3] > 0.
                && widths[1] > 0.
                && widths[3] <= 1.5
            {
                widths[3] = 0.;
            }
        }
        if widths.iter().all(|&w| w <= 0.) {
            return;
        }
        let current = style.clone_color();
        let colors = [
            rgba(
                b.border_top_color
                    .resolve_to_absolute(&current)
                    .as_color_color(),
                opacity,
            ),
            rgba(
                b.border_right_color
                    .resolve_to_absolute(&current)
                    .as_color_color(),
                opacity,
            ),
            rgba(
                b.border_bottom_color
                    .resolve_to_absolute(&current)
                    .as_color_color(),
                opacity,
            ),
            rgba(
                b.border_left_color
                    .resolve_to_absolute(&current)
                    .as_color_color(),
                opacity,
            ),
        ];
        for i in 0..4 {
            if colors[i] & 255 == 0 {
                widths[i] = 0.;
            }
        }
        let active: Vec<usize> = (0..4).filter(|&i| widths[i] > 0.).collect();
        if active.is_empty() {
            return;
        }

        let first = active[0];
        let uniform_color = active.iter().all(|&i| colors[i] == colors[first]);
        let uniform_style = active.iter().all(|&i| styles[i] == styles[first]);

        if uniform_color && uniform_style {
            match styles[first] {
                BorderStyle::Solid => {
                    self.scene.ops.push(DrawOp::Border {
                        rect,
                        color: colors[first],
                        widths,
                        radii,
                        style: BorderLineStyle::Solid,
                    });
                    return;
                }
                BorderStyle::Dashed => {
                    self.scene.ops.push(DrawOp::Border {
                        rect,
                        color: colors[first],
                        widths,
                        radii,
                        style: BorderLineStyle::Dashed,
                    });
                    return;
                }
                BorderStyle::Dotted => {
                    self.scene.ops.push(DrawOp::Border {
                        rect,
                        color: colors[first],
                        widths,
                        radii,
                        style: BorderLineStyle::Dotted,
                    });
                    return;
                }
                BorderStyle::Double => {
                    self.scene.ops.push(DrawOp::Border {
                        rect,
                        color: colors[first],
                        widths,
                        radii,
                        style: BorderLineStyle::Double,
                    });
                    return;
                }
                BorderStyle::Inset
                | BorderStyle::Outset
                | BorderStyle::Groove
                | BorderStyle::Ridge => {
                    self.paint_3d_border(rect, widths, radii, colors[first], styles[first]);
                    return;
                }
                BorderStyle::None | BorderStyle::Hidden => return,
            }
        }

        // Mixed per-side colors or styles.
        // If only a single side is non-zero (very common: border-bottom / border-left),
        // emit one crisp GPU SDF Border quad!
        if active.len() == 1 {
            let line_style = map_border_line_style(styles[first]);
            self.scene.ops.push(DrawOp::Border {
                rect,
                color: colors[first],
                widths,
                radii,
                style: line_style,
            });
            return;
        }

        // Rounded multi-color / mixed-style borders (e.g. callout cards with a
        // thick accent border-left and 1px muted borders elsewhere): group sides
        // by `(color, style)` and emit GPU SDF rounded `Border` quads sorted from
        // thinnest to thickest so accent edges layer cleanly on top.
        if radii.iter().any(|&r| r > 0.5) {
            let mut groups: Vec<(RgbaColor, BorderLineStyle, [f32; 4], f32)> = Vec::new();
            for i in active {
                let ls = map_border_line_style(styles[i]);
                if let Some(entry) = groups.iter_mut().find(|g| g.0 == colors[i] && g.1 == ls) {
                    entry.2[i] = widths[i];
                    entry.3 = entry.3.max(widths[i]);
                } else {
                    let mut w = [0.; 4];
                    w[i] = widths[i];
                    groups.push((colors[i], ls, w, widths[i]));
                }
            }
            groups.sort_by(|a, b| a.3.total_cmp(&b.3));
            for (color, style, w, _) in groups {
                self.scene.ops.push(DrawOp::Border {
                    rect,
                    color,
                    widths: w,
                    radii,
                    style,
                });
            }
            return;
        }

        // Sharp-corner mixed per-side borders: draw exact mitered trapezoids
        // (supports CSS border triangles & multi-colored rectangular borders).
        let x0 = rect.x;
        let y0 = rect.y;
        let x1 = rect.x + rect.width;
        let y1 = rect.y + rect.height;
        let ix0 = (x0 + widths[3]).min(x1);
        let iy0 = (y0 + widths[0]).min(y1);
        let ix1 = (x1 - widths[1]).max(x0);
        let iy1 = (y1 - widths[2]).max(y0);

        let side_polys: [[(f32, f32); 4]; 4] = [
            [(x0, y0), (x1, y0), (ix1, iy0), (ix0, iy0)], // Top
            [(x1, y0), (x1, y1), (ix1, iy1), (ix1, iy0)], // Right
            [(x1, y1), (x0, y1), (ix0, iy1), (ix1, iy1)], // Bottom
            [(x0, y1), (x0, y0), (ix0, iy0), (ix0, iy1)], // Left
        ];
        for i in active {
            match styles[i] {
                BorderStyle::Dashed | BorderStyle::Dotted | BorderStyle::Double => {
                    let mut single = [0.; 4];
                    single[i] = widths[i];
                    self.scene.ops.push(DrawOp::Border {
                        rect,
                        color: colors[i],
                        widths: single,
                        radii,
                        style: map_border_line_style(styles[i]),
                    });
                }
                _ => {
                    let pts = side_polys[i];
                    self.scene.ops.push(DrawOp::Path {
                        commands: vec![
                            PathCmd::MoveTo(pts[0].0, pts[0].1),
                            PathCmd::LineTo(pts[1].0, pts[1].1),
                            PathCmd::LineTo(pts[2].0, pts[2].1),
                            PathCmd::LineTo(pts[3].0, pts[3].1),
                            PathCmd::Close,
                        ],
                        color: colors[i],
                        stroke_width: None,
                        dash: Vec::new(),
                    });
                }
            }
        }
    }

    fn paint_3d_border(
        &mut self,
        rect: Rect,
        widths: [f32; 4],
        radii: [f32; 4],
        base: RgbaColor,
        style: BorderStyle,
    ) {
        let light = lighten_color(base, 0.35);
        let dark = darken_color(base, 0.35);
        let (tl_outer, br_outer) = match style {
            BorderStyle::Inset | BorderStyle::Groove => (dark, light),
            _ => (light, dark),
        };
        let is_split = matches!(style, BorderStyle::Groove | BorderStyle::Ridge);
        if is_split && widths.iter().any(|&w| w >= 2.) {
            let half = widths.map(|w| w * 0.5);
            self.paint_two_tone_border(rect, half, radii, tl_outer, br_outer);
            let inner = inset_rect(rect, half);
            let inner_radii = shrink_radii(radii, half);
            self.paint_two_tone_border(inner, half, inner_radii, br_outer, tl_outer);
        } else {
            self.paint_two_tone_border(rect, widths, radii, tl_outer, br_outer);
        }
    }

    fn paint_two_tone_border(
        &mut self,
        rect: Rect,
        widths: [f32; 4],
        radii: [f32; 4],
        tl_color: RgbaColor,
        br_color: RgbaColor,
    ) {
        if widths[0] > 0. || widths[3] > 0. {
            self.scene.ops.push(DrawOp::Border {
                rect,
                color: tl_color,
                widths: [widths[0], 0., 0., widths[3]],
                radii,
                style: BorderLineStyle::Solid,
            });
        }
        if widths[1] > 0. || widths[2] > 0. {
            self.scene.ops.push(DrawOp::Border {
                rect,
                color: br_color,
                widths: [0., widths[1], widths[2], 0.],
                radii,
                style: BorderLineStyle::Solid,
            });
        }
    }

    fn paint_outline(
        &mut self,
        style: &ComputedValues,
        border_box: Rect,
        radii: [f32; 4],
        opacity: f32,
    ) {
        let outline = style.get_outline();
        let line_style = match outline.outline_style {
            OutlineStyle::Auto => return,
            OutlineStyle::BorderStyle(BorderStyle::None | BorderStyle::Hidden) => return,
            OutlineStyle::BorderStyle(bs) => map_border_line_style(bs),
        };
        let width = outline.outline_width.to_f32_px();
        if width <= 0. {
            return;
        }
        let current = style.clone_color();
        let color = rgba(
            outline
                .outline_color
                .resolve_to_absolute(&current)
                .as_color_color(),
            opacity,
        );
        if color & 255 == 0 {
            return;
        }
        let offset = outline.outline_offset.px();
        let expand = offset + width;
        let rect = Rect {
            x: border_box.x - expand,
            y: border_box.y - expand,
            width: (border_box.width + expand * 2.).max(0.),
            height: (border_box.height + expand * 2.).max(0.),
        };
        if !self.visible(rect) {
            return;
        }
        let out_radii = radii.map(|r| if r > 0. { (r + expand).max(0.) } else { 0. });
        self.scene.ops.push(DrawOp::Border {
            rect,
            color,
            widths: [width; 4],
            radii: out_radii,
            style: line_style,
        });
    }

    fn paint_image(
        &mut self,
        style: &ComputedValues,
        content_box: Rect,
        border_radii: [f32; 4],
        opacity: f32,
        el: &blitz_dom::ElementData,
    ) {
        if !self.visible(content_box) || content_box.width <= 0. || content_box.height <= 0. {
            return;
        }
        let object_fit = match style.clone_object_fit() {
            ObjectFit::Fill => ImageFit::Fill,
            ObjectFit::Contain => ImageFit::Contain,
            ObjectFit::Cover => ImageFit::Cover,
            ObjectFit::None => ImageFit::None,
            ObjectFit::ScaleDown => ImageFit::ScaleDown,
        };
        let obj_pos = style.clone_object_position();
        let pos_x = obj_pos.horizontal.resolve(CSSPixelLength::new(100.)).px() / 100.;
        let pos_y = obj_pos.vertical.resolve(CSSPixelLength::new(100.)).px() / 100.;
        let radii = inherit_rounded_clip(content_box, border_radii, self.active_rounded_clip());
        self.scene.ops.push(DrawOp::Image {
            rect: content_box,
            radii,
            object_fit,
            object_position: [pos_x.clamp(0., 1.), pos_y.clamp(0., 1.)],
            opacity,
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

    fn paint_form_control(
        &mut self,
        node: &Node,
        style: &ComputedValues,
        border_box: Rect,
        content_box: Rect,
        opacity: f32,
    ) {
        let Some(el) = node.element_data() else {
            return;
        };
        let tag = el.name.local.as_ref();
        if tag == "input" {
            let input_type = el
                .attr(blitz_dom::LocalName::from("type"))
                .unwrap_or("text");
            let disabled = el.attr(blitz_dom::LocalName::from("disabled")).is_some();
            match input_type {
                "checkbox" => {
                    let checked = el.checkbox_input_checked().unwrap_or(false);
                    let accent = if disabled {
                        scale_alpha(self.theme.muted, opacity)
                    } else {
                        scale_alpha(self.theme.focus, opacity)
                    };
                    let dim = border_box.width.min(border_box.height).max(12.);
                    let box_rect = Rect {
                        x: border_box.x + (border_box.width - dim) * 0.5,
                        y: border_box.y + (border_box.height - dim) * 0.5,
                        width: dim,
                        height: dim,
                    };
                    let r = (dim * 0.2).clamp(2., 4.);
                    if checked {
                        self.scene.ops.push(DrawOp::FillRect {
                            rect: box_rect,
                            color: accent,
                            radii: [r; 4],
                        });
                        // Crisp vector stroked checkmark
                        let x = box_rect.x;
                        let y = box_rect.y;
                        let s = dim;
                        self.scene.ops.push(DrawOp::Path {
                            commands: vec![
                                PathCmd::MoveTo(x + s * 0.22, y + s * 0.52),
                                PathCmd::LineTo(x + s * 0.42, y + s * 0.72),
                                PathCmd::LineTo(x + s * 0.78, y + s * 0.28),
                            ],
                            color: scale_alpha(0xffffffff, opacity),
                            stroke_width: Some((s * 0.14).max(1.5)),
                            dash: Vec::new(),
                        });
                    } else {
                        self.scene.ops.push(DrawOp::FillRect {
                            rect: box_rect,
                            color: scale_alpha(self.theme.background, opacity),
                            radii: [r; 4],
                        });
                        self.scene.ops.push(DrawOp::Border {
                            rect: box_rect,
                            color: scale_alpha(self.theme.border, opacity),
                            widths: [1.25; 4],
                            radii: [r; 4],
                            style: BorderLineStyle::Solid,
                        });
                    }
                    return;
                }
                "radio" => {
                    let checked = el.checkbox_input_checked().unwrap_or(false);
                    let accent = if disabled {
                        scale_alpha(self.theme.muted, opacity)
                    } else {
                        scale_alpha(self.theme.focus, opacity)
                    };
                    let dim = border_box.width.min(border_box.height).max(12.);
                    let outer = Rect {
                        x: border_box.x + (border_box.width - dim) * 0.5,
                        y: border_box.y + (border_box.height - dim) * 0.5,
                        width: dim,
                        height: dim,
                    };
                    let r = dim * 0.5;
                    self.scene.ops.push(DrawOp::FillRect {
                        rect: outer,
                        color: scale_alpha(self.theme.background, opacity),
                        radii: [r; 4],
                    });
                    self.scene.ops.push(DrawOp::Border {
                        rect: outer,
                        color: if checked {
                            accent
                        } else {
                            scale_alpha(self.theme.border, opacity)
                        },
                        widths: [if checked { 1.5 } else { 1.25 }; 4],
                        radii: [r; 4],
                        style: BorderLineStyle::Solid,
                    });
                    if checked {
                        let dot_d = dim * 0.48;
                        let dot = Rect {
                            x: outer.x + (dim - dot_d) * 0.5,
                            y: outer.y + (dim - dot_d) * 0.5,
                            width: dot_d,
                            height: dot_d,
                        };
                        self.scene.ops.push(DrawOp::FillRect {
                            rect: dot,
                            color: accent,
                            radii: [dot_d * 0.5; 4],
                        });
                    }
                    return;
                }
                "password" => {
                    let val_len = el
                        .text_input_data()
                        .map(|d| d.editor.raw_text().chars().count())
                        .or_else(|| {
                            el.attr(blitz_dom::LocalName::from("value"))
                                .map(|v| v.chars().count())
                        })
                        .unwrap_or(0);
                    if val_len > 0 {
                        let dots = "•".repeat(val_len.min(128));
                        let color = rgba(style.clone_color().as_color_color(), opacity);
                        self.emit_placeholder_text(style, content_box, dots, color, true);
                        return;
                    }
                }
                "button" | "submit" | "reset" | "range" | "color" | "file" => return,
                _ => {}
            }
            // Empty text input with placeholder attribute
            let is_empty = el
                .text_input_data()
                .map(|d| d.editor.raw_text().is_empty())
                .unwrap_or_else(|| {
                    el.attr(blitz_dom::LocalName::from("value"))
                        .unwrap_or_default()
                        .is_empty()
                });
            if is_empty
                && let Some(ph) = el.attr(blitz_dom::LocalName::from("placeholder"))
                && !ph.is_empty()
            {
                let color = scale_alpha(self.theme.muted, opacity * 0.78);
                self.emit_placeholder_text(style, content_box, ph.to_owned(), color, true);
            }
        } else if tag == "textarea" {
            let is_empty = el
                .text_input_data()
                .map(|d| d.editor.raw_text().is_empty())
                .unwrap_or(true);
            if is_empty
                && let Some(ph) = el.attr(blitz_dom::LocalName::from("placeholder"))
                && !ph.is_empty()
            {
                let color = scale_alpha(self.theme.muted, opacity * 0.78);
                self.emit_placeholder_text(style, content_box, ph.to_owned(), color, false);
            }
        } else if tag == "select" {
            let selected_label = self.find_select_label(node);
            if !selected_label.is_empty() {
                let color = rgba(style.clone_color().as_color_color(), opacity);
                self.emit_placeholder_text(style, content_box, selected_label, color, true);
            }
            // Crisp dropdown chevron on the right edge of the control
            if border_box.width >= 20. && border_box.height >= 10. {
                let cx = border_box.x + border_box.width - 12.;
                let cy = border_box.y + border_box.height * 0.5;
                self.scene.ops.push(DrawOp::Path {
                    commands: vec![
                        PathCmd::MoveTo(cx - 3.5, cy - 1.5),
                        PathCmd::LineTo(cx, cy + 2.0),
                        PathCmd::LineTo(cx + 3.5, cy - 1.5),
                    ],
                    color: scale_alpha(self.theme.muted, opacity),
                    stroke_width: Some(1.4),
                    dash: Vec::new(),
                });
            }
        }
    }

    fn find_select_label(&self, select: &Node) -> String {
        let mut first_opt: Option<String> = None;
        for &cid in &select.children {
            let Some(child) = self.doc.get_node(cid) else {
                continue;
            };
            let Some(el) = child.element_data() else {
                continue;
            };
            if el.name.local.as_ref() == "option" {
                let text = child.text_content().trim().to_owned();
                if el.attr(blitz_dom::LocalName::from("selected")).is_some() {
                    return text;
                }
                if first_opt.is_none() {
                    first_opt = Some(text);
                }
            }
        }
        first_opt.unwrap_or_default()
    }

    fn emit_placeholder_text(
        &mut self,
        style: &ComputedValues,
        content_box: Rect,
        text: String,
        color: RgbaColor,
        vertically_center: bool,
    ) {
        if text.is_empty() || content_box.width <= 0. || content_box.height <= 0. {
            return;
        }
        let font = style.get_font();
        let size = font.font_size.used_size.0.px().clamp(8., 128.);
        let (family, fallbacks) =
            resolve_font_stack(None, &font.font_family.families.list, self.theme);
        let line_h = (size * 1.3).min(content_box.height.max(size));
        let y = if vertically_center {
            content_box.y + ((content_box.height - line_h) * 0.5).max(0.)
        } else {
            content_box.y
        };
        let rect = Rect {
            x: content_box.x,
            y,
            width: content_box.width,
            height: line_h,
        };
        if !self.visible(rect) {
            return;
        }
        self.scene.ops.push(DrawOp::PlaceholderText {
            rect,
            baseline: y + line_h * 0.78,
            text,
            family,
            fallbacks,
            size,
            weight: font.font_weight.value() as u16,
            italic: font.font_style != FontStyle::NORMAL,
            color,
        });
    }

    fn paint_nested_scrollbars(
        &mut self,
        node: &Node,
        padding_box: Rect,
        ox: Overflow,
        oy: Overflow,
        opacity: f32,
    ) {
        let thumb_color = scale_alpha(self.theme.muted, opacity * 0.42);
        let scroll_w = node.final_layout.scroll_width();
        if matches!(ox, Overflow::Auto | Overflow::Scroll)
            && scroll_w > 1.
            && padding_box.width > 40.
        {
            let total = padding_box.width + scroll_w;
            let track = padding_box.width - 8.;
            let len = (track * padding_box.width / total).clamp(24., track);
            let frac = (node.scroll_offset.x as f32 / scroll_w).clamp(0., 1.);
            let x = padding_box.x + 4. + (track - len) * frac;
            // Pin the horizontal scroll cue inside the visible viewport when a
            // scrollable container (such as a 200-row wide table) extends far below the fold.
            self.scene.scroll_reusable = false;
            let vp_bottom = self.scene.viewport.scroll_y + self.scene.viewport.height - 10.;
            let natural_y = padding_box.y + padding_box.height - 7.;
            let y = natural_y.min(vp_bottom);
            if y >= padding_box.y + 24. {
                let r = Rect {
                    x,
                    y,
                    width: len,
                    height: 5.,
                };
                if self.visible(r) {
                    self.scene.ops.push(DrawOp::FillRect {
                        rect: r,
                        color: thumb_color,
                        radii: [2.5; 4],
                    });
                }
            }
        }
        let scroll_h = node.final_layout.scroll_height();
        if matches!(oy, Overflow::Auto | Overflow::Scroll)
            && scroll_h > 1.
            && padding_box.height > 40.
        {
            let total = padding_box.height + scroll_h;
            let track = padding_box.height - 8.;
            let len = (track * padding_box.height / total).clamp(24., track);
            let frac = (node.scroll_offset.y as f32 / scroll_h).clamp(0., 1.);
            let x = padding_box.x + padding_box.width - 6.;
            let y = padding_box.y + 4. + (track - len) * frac;
            let r = Rect {
                x,
                y,
                width: 4.,
                height: len,
            };
            if self.visible(r) {
                self.scene.ops.push(DrawOp::FillRect {
                    rect: r,
                    color: thumb_color,
                    radii: [2.; 4],
                });
            }
        }
    }
}

fn map_border_line_style(style: BorderStyle) -> BorderLineStyle {
    match style {
        BorderStyle::Dashed => BorderLineStyle::Dashed,
        BorderStyle::Dotted => BorderLineStyle::Dotted,
        BorderStyle::Double => BorderLineStyle::Double,
        _ => BorderLineStyle::Solid,
    }
}

fn compute_2d_transform(style: &ComputedValues, border_box: Rect) -> Option<[f32; 6]> {
    let bx = style.get_box();
    let (m, has_3d) = bx.transform.to_transform_3d_matrix(None).ok()?;
    if has_3d {
        return None;
    }
    let is_identity = (m.m11 - 1.).abs() < 1e-5
        && m.m12.abs() < 1e-5
        && m.m21.abs() < 1e-5
        && (m.m22 - 1.).abs() < 1e-5
        && m.m41.abs() < 1e-5
        && m.m42.abs() < 1e-5;
    if is_identity {
        return None;
    }
    // Resolve transform-origin relative to border-box (width for X, height for Y!).
    let ox = border_box.x
        + bx.transform_origin
            .horizontal
            .resolve(CSSPixelLength::new(border_box.width))
            .px();
    let oy = border_box.y
        + bx.transform_origin
            .vertical
            .resolve(CSSPixelLength::new(border_box.height))
            .px();
    // T(ox, oy) * M * T(-ox, -oy)
    let a = m.m11;
    let b = m.m12;
    let c = m.m21;
    let d = m.m22;
    let e = m.m41 + ox - (a * ox + c * oy);
    let f = m.m42 + oy - (b * ox + d * oy);
    let coeffs = [a, b, c, d, e, f];
    coeffs.iter().all(|v| v.is_finite()).then_some(coeffs)
}

fn resolve_gradient_stops(
    items: &[GenericGradientItem<
        GenericColor<style::values::computed::Percentage>,
        style::values::computed::LengthPercentage,
    >],
    grad_len: f32,
    current: &style::color::AbsoluteColor,
    opacity: f32,
    repeating: bool,
) -> Vec<(f32, RgbaColor)> {
    let mut raw: Vec<(Option<f32>, RgbaColor)> = Vec::with_capacity(items.len());
    for item in items {
        match item {
            GenericGradientItem::SimpleColorStop(c) => {
                raw.push((
                    None,
                    rgba(c.resolve_to_absolute(current).as_color_color(), opacity),
                ));
            }
            GenericGradientItem::ComplexColorStop { color, position } => {
                let off = position
                    .to_percentage_of(CSSPixelLength::new(grad_len))
                    .map(|p| p.to_percentage());
                raw.push((
                    off,
                    rgba(color.resolve_to_absolute(current).as_color_color(), opacity),
                ));
            }
            GenericGradientItem::InterpolationHint(_) => {}
        }
    }
    if raw.is_empty() {
        return Vec::new();
    }
    if raw.len() == 1 {
        let c = raw[0].1;
        return vec![(0., c), (1., c)];
    }
    // W3C CSS Images 3 §3.4.3 color stop fixup:
    if raw[0].0.is_none() {
        raw[0].0 = Some(0.0);
    }
    if raw.last().unwrap().0.is_none() {
        raw.last_mut().unwrap().0 = Some(1.0);
    }
    // Enforce non-decreasing explicit positions before filling gaps.
    let mut max_so_far = f32::NEG_INFINITY;
    for (pos, _) in &mut raw {
        if let Some(p) = pos {
            if *p < max_so_far {
                *p = max_so_far;
            } else {
                max_so_far = *p;
            }
        }
    }
    // Linearly interpolate runs of `None` positions.
    let mut i = 0;
    while i < raw.len() {
        if raw[i].0.is_some() {
            i += 1;
            continue;
        }
        let start = i - 1;
        let mut end = i + 1;
        while end < raw.len() && raw[end].0.is_none() {
            end += 1;
        }
        let p0 = raw[start].0.unwrap_or(0.0);
        let p1 = raw[end].0.unwrap_or(1.0);
        let span = (end - start) as f32;
        for k in 1..(end - start) {
            raw[start + k].0 = Some(p0 + (p1 - p0) * (k as f32 / span));
        }
        i = end;
    }

    let mut resolved: Vec<(f32, RgbaColor)> = raw
        .into_iter()
        .map(|(p, c)| (p.unwrap_or(0.0), c))
        .collect();

    if repeating && resolved.len() >= 2 {
        let first = resolved.first().unwrap().0;
        let last = resolved.last().unwrap().0;
        let period = last - first;
        if period > 1e-4 && period < 0.999 {
            let mut tiled = Vec::new();
            let start_k = ((0.0 - first) / period).floor() as i32;
            let end_k = (((1.0 - first) / period).ceil() as i32).min(start_k + 16);
            for k in start_k..=end_k {
                let shift = k as f32 * period;
                for &(p, c) in &resolved {
                    let pos = p + shift;
                    if (-period..=1.0 + period).contains(&pos) {
                        tiled.push((pos.clamp(0., 1.), c));
                    }
                }
            }
            if tiled.len() >= 2 {
                resolved = tiled;
            }
        }
    }

    for (p, _) in &mut resolved {
        *p = p.clamp(0., 1.);
    }
    resolved
}

fn resolve_radial_extents(
    shape: &EndingShape<
        style::values::generics::NonNegative<CSSPixelLength>,
        style::values::generics::NonNegative<style::values::computed::LengthPercentage>,
    >,
    w: f32,
    h: f32,
    cx: f32,
    cy: f32,
) -> (f32, f32) {
    let dx_near = cx.abs().min((w - cx).abs());
    let dy_near = cy.abs().min((h - cy).abs());
    let dx_far = cx.abs().max((w - cx).abs());
    let dy_far = cy.abs().max((h - cy).abs());
    match shape {
        GenericEndingShape::Circle(circle) => {
            let r = match circle {
                GenericCircle::Radius(r) => r.0.px(),
                GenericCircle::Extent(ShapeExtent::ClosestSide) => dx_near.min(dy_near),
                GenericCircle::Extent(ShapeExtent::FarthestSide) => dx_far.max(dy_far),
                GenericCircle::Extent(ShapeExtent::ClosestCorner) => dx_near.hypot(dy_near),
                _ => dx_far.hypot(dy_far),
            };
            (r, r)
        }
        GenericEndingShape::Ellipse(ellipse) => match ellipse {
            GenericEllipse::Radii(rx, ry) => (
                rx.0.resolve(CSSPixelLength::new(w)).px(),
                ry.0.resolve(CSSPixelLength::new(h)).px(),
            ),
            GenericEllipse::Extent(ShapeExtent::ClosestSide) => (dx_near, dy_near),
            GenericEllipse::Extent(ShapeExtent::FarthestSide) => (dx_far, dy_far),
            GenericEllipse::Extent(ShapeExtent::ClosestCorner) => (
                dx_near * std::f32::consts::SQRT_2,
                dy_near * std::f32::consts::SQRT_2,
            ),
            _ => (
                dx_far * std::f32::consts::SQRT_2,
                dy_far * std::f32::consts::SQRT_2,
            ),
        },
    }
}

fn sample_stops(stops: &[(f32, RgbaColor)], t: f32) -> RgbaColor {
    if t <= stops[0].0 {
        return stops[0].1;
    }
    for pair in stops.windows(2) {
        let (p0, c0) = pair[0];
        let (p1, c1) = pair[1];
        if t <= p1 {
            let frac = if (p1 - p0).abs() < 1e-6 {
                1.
            } else {
                ((t - p0) / (p1 - p0)).clamp(0., 1.)
            };
            let a = c0.to_be_bytes();
            let b = c1.to_be_bytes();
            let lerp = |i: usize| {
                ((a[i] as f32 * (1. - frac) + b[i] as f32 * frac).clamp(0., 255.)).round() as u8
            };
            return u32::from_be_bytes([lerp(0), lerp(1), lerp(2), lerp(3)]);
        }
    }
    stops.last().unwrap().1
}
