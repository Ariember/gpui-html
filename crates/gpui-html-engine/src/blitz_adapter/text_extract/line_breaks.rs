//! Apply CSS constraints missing from Blitz 0.2's inline layout. Keep the
//! original text, brushes and shaping so selection and search stay in sync.
use super::{Node, TextBrush, inline};
use blitz_dom::BaseDocument;
use parley::{Alignment, AlignmentOptions, Layout, layout::BreakReason};
use std::collections::HashMap;
use style::{
    properties::generated::longhands::text_wrap_mode::computed_value::T as TextWrapMode,
    values::{computed::Overflow, specified::TextAlignKeyword},
};
use taffy::{BoxSizing, Dimension};

// Position of the first or last cluster inside an inline box, measured
// along the original text before line breaking. Padding belongs to that
// cluster even when it moves to a different line.
#[derive(Clone, Copy)]
struct Edge {
    start: f64,
    end: f64,
    padding: f64,
}

fn padded_edges(node: &Node, layout: &Layout<TextBrush>) -> Vec<Edge> {
    let width = node.unrounded_layout.content_box_width();
    let mut spans = HashMap::new();
    for style in layout.styles() {
        let mut cursor = Some(style.brush.id);
        while let Some(id) = cursor.filter(|&id| id != node.id) {
            let Some(span) = node.tree().get(id) else {
                break;
            };
            if let Some([_, right, _, left]) = inline::insets(span, width)
                && left + right > 0.
            {
                spans.insert(id, (left, right, None, None));
            }
            cursor = span.parent;
        }
    }
    if spans.is_empty() {
        return vec![];
    }
    let mut start = 0.;
    for line in layout.lines() {
        for run in line.runs() {
            if run.is_rtl() {
                return vec![];
            }
            for cluster in run.visual_clusters() {
                let end = start + f64::from(cluster.advance());
                if end <= start {
                    continue;
                }
                let mut cursor = Some(cluster.first_style().brush.id);
                while let Some(id) = cursor.filter(|&id| id != node.id) {
                    if let Some((left, right, first, last)) = spans.get_mut(&id) {
                        first.get_or_insert(Edge {
                            start,
                            end,
                            padding: f64::from(*left),
                        });
                        *last = Some(Edge {
                            start,
                            end,
                            padding: f64::from(*right),
                        });
                    }
                    cursor = node.tree().get(id).and_then(|n| n.parent);
                }
                start = end;
            }
        }
    }
    let mut edges: Vec<_> = spans
        .into_values()
        .flat_map(|(_, _, first, last)| [first, last])
        .flatten()
        .filter(|e| e.padding > 0.)
        .collect();
    edges.sort_by(|a, b| a.end.total_cmp(&b.end));
    let mut total = 0.;
    for e in &mut edges {
        total += e.padding;
        e.padding = total;
    }
    edges
}

enum Wrapping {
    NoWrap,
    Padded(Vec<Edge>),
}

impl Wrapping {
    fn apply(&self, layout: &mut Layout<TextBrush>, width: f32) {
        let Self::Padded(edges) = self else {
            layout.break_all_lines(None);
            return;
        };
        let prefix = |count: usize| {
            if count == 0 {
                0.
            } else {
                edges[count - 1].padding
            }
        };
        let mut breaker = layout.break_lines();
        let mut start = 0.;
        loop {
            // Only reserve edges that fit on this line. When an edge itself
            // won't fit, stop before its cluster and let Parley choose the
            // preceding legal break (including CJK and hyphen boundaries).
            let before = edges.partition_point(|e| e.end <= start + 0.001);
            let limit = start + prefix(before) + f64::from(width);
            let count = edges.partition_point(|e| e.end + e.padding <= limit);
            let mut available = limit - prefix(count) - start;
            if let Some(next) = edges.get(count) {
                available = available.min(next.start - start);
            }
            let Some((advance, _)) = breaker.break_next(available.max(0.) as f32) else {
                break;
            };
            start += f64::from(advance);
        }
        breaker.finish();
    }
}

pub(crate) fn reflow(doc: &mut BaseDocument) {
    let paragraphs: Vec<_> = doc
        .tree()
        .iter()
        .filter_map(|(id, node)| {
            if !node.flags.is_inline_root() {
                return None;
            }
            let el = node.element_data()?;
            let layout = &el.inline_layout_data.as_ref()?.layout;
            // Repositioning atomic children requires a separate box layout.
            // Grid-backed table cells are sized by the table adapter.
            if !layout.inline_boxes().is_empty() || matches!(el.name.local.as_ref(), "td" | "th") {
                return None;
            }
            let style = node.primary_styles()?;
            let wrapping = if style.get_inherited_text().text_wrap_mode == TextWrapMode::Nowrap {
                if !layout.lines().any(|l| {
                    matches!(
                        l.break_reason(),
                        BreakReason::Regular | BreakReason::Emergency
                    )
                }) {
                    return None;
                }
                Wrapping::NoWrap
            } else {
                let edges = padded_edges(node, layout);
                if edges.is_empty() || style.clone_text_align() == TextAlignKeyword::Justify {
                    return None;
                }
                Wrapping::Padded(edges)
            };
            let alignment = match style.clone_text_align() {
                TextAlignKeyword::Right | TextAlignKeyword::MozRight => Alignment::Right,
                TextAlignKeyword::Left | TextAlignKeyword::MozLeft => Alignment::Left,
                TextAlignKeyword::End => Alignment::End,
                TextAlignKeyword::Center | TextAlignKeyword::MozCenter => Alignment::Center,
                _ => Alignment::Start,
            };
            // A flex item sized to its text needs the extra edges in its
            // intrinsic width, before the parent distributes free space.
            let intrinsic = if let Wrapping::Padded(edges) = &wrapping
                && node.style.size.width.is_auto()
                && node.style.flex_basis.is_auto()
                && layout.len() == 1
                && node.layout_parent.get().is_some_and(|parent| {
                    let style = &node.with(parent).style;
                    style.display == taffy::Display::Flex
                        && matches!(
                            style.flex_direction,
                            taffy::FlexDirection::Row | taffy::FlexDirection::RowReverse
                        )
                }) {
                let width = layout.width() + edges.last()?.padding as f32;
                (width > node.unrounded_layout.content_box_width()).then_some(width)
            } else {
                None
            };
            Some((id, alignment, wrapping, intrinsic))
        })
        .collect();
    if paragraphs.is_empty() {
        return;
    }

    // One layout pass updates siblings and ancestor scroll heights together.
    // Styles are regenerated from Stylo on the next document resolve.
    let mut relayout = false;
    for &(id, _, ref wrapping, intrinsic) in &paragraphs {
        let node = doc.get_node_mut(id).unwrap();
        if let Some(mut width) = intrinsic {
            if node.style.box_sizing == BoxSizing::BorderBox {
                let bounds = node.unrounded_layout;
                width += bounds.size.width - bounds.content_box_width();
            }
            node.style.flex_basis = Dimension::length(width);
        } else if !node.style.size.height.is_auto() {
            continue;
        } else {
            let width = node.unrounded_layout.content_box_width();
            let layout = &mut node
                .element_data_mut()
                .unwrap()
                .inline_layout_data
                .as_mut()
                .unwrap()
                .layout;
            let old = layout.height();
            wrapping.apply(layout, width);
            let mut height = layout.height();
            if old == height {
                continue;
            }
            if node.style.box_sizing == BoxSizing::BorderBox {
                let bounds = node.unrounded_layout;
                height += bounds.size.height - bounds.content_box_height();
            }
            node.style.size.height = Dimension::length(height);
        }
        relayout = true;
        let mut cursor = Some(id);
        while let Some(current) = cursor {
            let ancestor = doc.get_node_mut(current).unwrap();
            ancestor.cache.clear();
            cursor = ancestor.layout_parent.get();
        }
    }
    if relayout {
        doc.resolve_layout();
    }
    for (id, alignment, wrapping, _) in paragraphs {
        let node = doc.get_node_mut(id).unwrap();
        let bounds = node.unrounded_layout;
        let layout = &mut node
            .element_data_mut()
            .unwrap()
            .inline_layout_data
            .as_mut()
            .unwrap()
            .layout;
        wrapping.apply(layout, bounds.content_box_width());
        layout.align(
            Some(bounds.content_box_width().max(0.)),
            alignment,
            AlignmentOptions {
                align_when_overflowing: true,
            },
        );

        if matches!(wrapping, Wrapping::Padded(_)) {
            continue;
        }
        // Propagate ink overflow only as far as the nearest clipping ancestor.
        let mut right = bounds.border.left + bounds.padding.left + layout.full_width();
        let mut cursor = Some(id);
        while let Some(current) = cursor {
            let ancestor = doc.get_node_mut(current).unwrap();
            let extent = &mut ancestor.final_layout.content_size.width;
            *extent = extent.max(right.ceil());
            if ancestor
                .primary_styles()
                .is_some_and(|s| s.clone_overflow_x() != Overflow::Visible)
            {
                break;
            }
            right += ancestor.unrounded_layout.location.x;
            cursor = ancestor.layout_parent.get();
        }
    }
}
