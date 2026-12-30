//! Deduplicated diagnostics for restricted CSS visual effects whose native
//! GPU rendering is approximated or unsupported.
use blitz_dom::{BaseDocument, Node, util::ToColorColor};
use gpui_html_protocol::SceneSnapshot;
use style::{
    computed_values::mix_blend_mode::T as MixBlendMode,
    properties::{
        ComputedValues, generated::longhands::visibility::computed_value::T as Visibility,
    },
    values::{
        generics::{basic_shape::GenericClipPath, image::GenericImage},
        specified::{BorderStyle, box_::DisplayOutside},
    },
};

pub(super) const DIAG_FILTER: &str = "NeedsBrowser: CSS filter";
pub(super) const DIAG_BACKDROP_FILTER: &str = "NeedsBrowser: CSS backdrop-filter";
pub(super) const DIAG_MIX_BLEND_MODE: &str = "NeedsBrowser: CSS mix-blend-mode";
pub(super) const DIAG_CLIP_PATH: &str = "NeedsBrowser: CSS clip-path";
pub(super) const DIAG_CLIP: &str = "NeedsBrowser: CSS clip";
pub(super) const DIAG_MASK_IMAGE: &str = "NeedsBrowser: CSS mask-image";
pub(super) const DIAG_OPACITY_GROUP: &str = "NeedsBrowser: CSS opacity group isolation";
pub(super) const DIAG_TEXT_SHADOW_BLUR: &str = "NeedsBrowser: CSS text-shadow blur";
pub(super) const DIAG_GRADIENT_COLOR_SPACE: &str = "NeedsBrowser: CSS gradient color-interpolation";
pub(super) const DIAG_GRADIENT_LIMIT: &str = "ResourceLimit: CSS gradient";

const MAX_INLINE_EFFECT_NODES: usize = 64;

pub(super) fn push_diagnostic(scene: &mut SceneSnapshot, message: &str) {
    if !scene.diagnostics.iter().any(|d| d == message) {
        scene.diagnostics.push(message.into());
    }
}

pub(super) fn diagnose_text_shadow_blur(scene: &mut SceneSnapshot) {
    push_diagnostic(scene, DIAG_TEXT_SHADOW_BLUR);
}

pub(super) fn diagnose_node(
    doc: &BaseDocument,
    node: &Node,
    style: &ComputedValues,
    scene: &mut SceneSnapshot,
) {
    diagnose_element_effects(doc, node, style, scene);
    if node.flags.is_inline_root() {
        diagnose_inline_descendants(doc, node, scene);
    }
}

fn diagnose_element_effects(
    doc: &BaseDocument,
    node: &Node,
    style: &ComputedValues,
    scene: &mut SceneSnapshot,
) {
    let effects = style.get_effects();
    if !effects.filter.0.is_empty() {
        push_diagnostic(scene, DIAG_FILTER);
    }
    if !effects.backdrop_filter.0.is_empty() {
        push_diagnostic(scene, DIAG_BACKDROP_FILTER);
    }
    if effects.mix_blend_mode != MixBlendMode::Normal {
        push_diagnostic(scene, DIAG_MIX_BLEND_MODE);
    }
    if !effects.clip.is_auto() {
        push_diagnostic(scene, DIAG_CLIP);
    }
    let svg = style.get_svg();
    if !matches!(svg.clip_path, GenericClipPath::None) {
        push_diagnostic(scene, DIAG_CLIP_PATH);
    }
    if svg
        .mask_image
        .0
        .iter()
        .any(|img| !matches!(img, GenericImage::None))
    {
        push_diagnostic(scene, DIAG_MASK_IMAGE);
    }
    let op = effects.opacity;
    if op > 0.0 && op < 1.0 && needs_opacity_group_isolation(doc, node, style) {
        push_diagnostic(scene, DIAG_OPACITY_GROUP);
    }
}

fn diagnose_inline_descendants(doc: &BaseDocument, root: &Node, scene: &mut SceneSnapshot) {
    let mut stack: Vec<usize> = root.children.iter().rev().copied().collect();
    let mut visited = 0usize;
    while let Some(id) = stack.pop() {
        if visited >= MAX_INLINE_EFFECT_NODES {
            break;
        }
        let Some(child) = doc.get_node(id) else {
            continue;
        };
        if child.element_data().is_none() || matches!(child.style.display, taffy::Display::None) {
            continue;
        }
        let Some(style) = child.primary_styles() else {
            continue;
        };
        // Non-inline / atomic inline boxes (inline-block, img, svg, etc.) are
        // painted and diagnosed by `paint_node` directly.
        if style.clone_display().outside() != DisplayOutside::Inline
            || child.flags.is_inline_root()
            || !child
                .paint_children
                .borrow()
                .as_ref()
                .is_none_or(Vec::is_empty)
        {
            continue;
        }
        if style.get_effects().opacity <= 0.0 {
            continue;
        }
        visited += 1;
        diagnose_element_effects(doc, child, &style, scene);
        for &grandchild in child.children.iter().rev() {
            stack.push(grandchild);
        }
    }
}

fn has_own_box_paint(style: &ComputedValues) -> bool {
    if style.get_inherited_box().visibility != Visibility::Visible {
        return false;
    }
    let current = style.clone_color();
    let bg = style.get_background();
    if bg
        .background_color
        .resolve_to_absolute(&current)
        .as_color_color()
        .components[3]
        > 0.0
    {
        return true;
    }
    if bg
        .background_image
        .0
        .iter()
        .any(|img| !matches!(img, GenericImage::None))
    {
        return true;
    }
    if !style.get_effects().box_shadow.0.is_empty() {
        return true;
    }
    let b = style.get_border();
    let side_visible = |st: BorderStyle, w: f32, c: &style::values::computed::Color| {
        !matches!(st, BorderStyle::None | BorderStyle::Hidden)
            && w > 0.0
            && c.resolve_to_absolute(&current).as_color_color().components[3] > 0.0
    };
    side_visible(
        b.border_top_style,
        b.border_top_width.to_f32_px(),
        &b.border_top_color,
    ) || side_visible(
        b.border_right_style,
        b.border_right_width.to_f32_px(),
        &b.border_right_color,
    ) || side_visible(
        b.border_bottom_style,
        b.border_bottom_width.to_f32_px(),
        &b.border_bottom_color,
    ) || side_visible(
        b.border_left_style,
        b.border_left_width.to_f32_px(),
        &b.border_left_color,
    )
}

/// Per-node alpha multiplication is exact for a single leaf element, but diverges
/// from isolated CSS group compositing whenever a translucent element combines its
/// own box paint with content/children or contains multiple visible child layers.
fn needs_opacity_group_isolation(doc: &BaseDocument, node: &Node, style: &ComputedValues) -> bool {
    let mut layers = usize::from(has_own_box_paint(style));
    let mut saw_text = false;
    for &cid in &node.children {
        let Some(child) = doc.get_node(cid) else {
            continue;
        };
        if let Some(text) = child.text_data() {
            if !text.content.trim().is_empty() && !saw_text {
                saw_text = true;
                layers += 1;
            }
        } else if let Some(el) = child.element_data() {
            if matches!(child.style.display, taffy::Display::None) {
                continue;
            }
            if let Some(cstyle) = child.primary_styles() {
                if cstyle.get_effects().opacity <= 0.0 {
                    continue;
                }
                let replaced = matches!(
                    el.name.local.as_ref(),
                    "img" | "svg" | "input" | "textarea" | "select"
                );
                let has_content =
                    replaced || has_own_box_paint(&cstyle) || !child.children.is_empty();
                if has_content {
                    layers += 1;
                }
            }
        }
        if layers >= 2 {
            return true;
        }
    }
    false
}
