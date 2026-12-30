//! Blitz 0.2.4 creates Parley style spans for inline flow but reserves space
//! only for its inline boxes. Track the two outer edges of each pure span in
//! visual order and reserve them once, even with clipped or wrapped lines.
use super::{LayoutIndex, Node, TextBrush};
use parley::{Layout, layout::PositionedLayoutItem};
use style::values::{
    computed::{CSSPixelLength, NonNegativeLengthPercentage},
    generics::image::GenericImage,
    specified::{
        BorderStyle, TextAlignKeyword,
        box_::{DisplayInside, DisplayOutside},
    },
};

#[derive(Clone, Copy)]
pub(super) struct Edge {
    pub line: usize,
    pub segment: usize,
    pub x: f32,
}

pub(super) struct InlineExtent {
    pub start: Edge,
    pub end: Edge,
    pub insets: [f32; 4],
}

#[derive(Clone, Copy, Default)]
pub(super) struct LineSpacing {
    pub advance: f32,
    pub offset: f32,
}

pub(super) fn insets(node: &Node, containing_width: f32) -> Option<[f32; 4]> {
    let el = node.element_data()?;
    if matches!(
        el.name.local.as_ref(),
        "img" | "svg" | "input" | "textarea" | "button" | "select" | "br"
    ) {
        return None;
    }
    let style = node.primary_styles()?;
    let display = style.clone_display();
    if display.outside() != DisplayOutside::Inline || display.inside() != DisplayInside::Flow {
        return None;
    }
    let pad = style.get_padding();
    let b = style.get_border();
    let resolve = |p: &NonNegativeLengthPercentage| {
        p.0.resolve(CSSPixelLength::new(containing_width))
            .px()
            .max(0.)
    };
    let border = |s: BorderStyle, w: f32| {
        if matches!(s, BorderStyle::None | BorderStyle::Hidden) {
            0.
        } else {
            w
        }
    };
    let insets = [
        resolve(&pad.padding_top).min(4.)
            + border(b.border_top_style, b.border_top_width.to_f32_px()),
        resolve(&pad.padding_right)
            + border(b.border_right_style, b.border_right_width.to_f32_px()),
        resolve(&pad.padding_bottom).min(4.)
            + border(b.border_bottom_style, b.border_bottom_width.to_f32_px()),
        resolve(&pad.padding_left) + border(b.border_left_style, b.border_left_width.to_f32_px()),
    ];
    let bg = style.get_background();
    let decorated = insets.iter().any(|&width| width > 0.)
        || bg
            .background_color
            .resolve_to_absolute(&style.clone_color())
            .alpha
            > 0.
        || bg
            .background_image
            .0
            .iter()
            .any(|img| !matches!(img, GenericImage::None))
        || !style.get_effects().box_shadow.0.is_empty();
    decorated.then_some(insets)
}

impl LayoutIndex {
    /// Keep the upstream line breaks, but include edge space in alignment,
    /// horizontal overflow and the positions of adjacent atomic inline boxes.
    pub(super) fn space_inlines(
        &mut self,
        node: &Node,
        layout: &Layout<TextBrush>,
        block: usize,
        nodes: &[usize],
    ) -> f32 {
        let mut gaps = Vec::new();
        for &id in nodes {
            let extent = &self.inlines[&(block, id)];
            for (edge, width) in [
                (extent.start, extent.insets[3]),
                (extent.end, extent.insets[1]),
            ] {
                if width > 0. {
                    gaps.push((edge.line, edge.x, width));
                }
            }
        }
        if gaps.is_empty() {
            return 0.;
        }
        gaps.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));
        let factor = match node.primary_styles().map(|s| s.clone_text_align()) {
            Some(TextAlignKeyword::Right | TextAlignKeyword::MozRight) => 1.,
            Some(TextAlignKeyword::Center | TextAlignKeyword::MozCenter) => 0.5,
            Some(TextAlignKeyword::End) if !layout.is_rtl() => 1.,
            Some(TextAlignKeyword::Start) if layout.is_rtl() => 1.,
            _ => 0.,
        };
        let mut right = 0_f32;
        for group in gaps.chunk_by(|a, b| a.0 == b.0) {
            let index = group[0].0;
            let line = layout.get(index).expect("metrics for original line");
            let m = line.metrics();
            let advance = group.iter().map(|g| g.2).sum::<f32>();
            let offset = -(advance * factor).min(m.offset.max(0.));
            right = right.max(m.offset + m.advance + offset + advance);
            self.inline_spacing
                .insert((block, index), LineSpacing { advance, offset });
            if !layout.inline_boxes().is_empty() {
                let mut shift = offset;
                let mut edges = group.iter().peekable();
                for item in line.items() {
                    if let PositionedLayoutItem::InlineBox(item) = item
                        && item.width > 0.
                    {
                        while let Some(gap) = edges.next_if(|g| g.1 <= item.x + 0.01) {
                            shift += gap.2;
                        }
                        if shift != 0. {
                            self.inline_shifts.insert(item.id as usize, shift);
                        }
                    }
                }
            }
        }
        right
    }
}
