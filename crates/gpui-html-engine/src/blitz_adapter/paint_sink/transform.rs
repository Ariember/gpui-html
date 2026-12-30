//! CSS affine transforms, shared by the paint and hit-testing traversals.
use super::{ComputedValues, DrawOp, Length, Rect, SceneSnapshot};
use euclid::{default::Transform2D, rect, vec2};

pub(crate) type Matrix = Transform2D<f32>;

pub(crate) fn resolve(
    style: &ComputedValues,
    border: Rect,
) -> Result<Option<Matrix>, &'static str> {
    let bx = style.get_box();
    if bx.transform.0.is_empty() {
        return Ok(None);
    }
    let (w, h) = (Length::new(border.width), Length::new(border.height));
    let reference = rect(Length::new(0.), Length::new(0.), w, h);
    let (m, has_3d) = bx
        .transform
        .to_transform_3d_matrix(Some(&reference))
        .map_err(|_| "UnsupportedPaint: unresolved CSS transform")?;
    // A 3D operation may still be an affine map of the z=0 plane. In
    // particular the z scale in scale3d() has no effect on its projection.
    if has_3d
        && ([m.m13, m.m14, m.m23, m.m24, m.m31, m.m32, m.m34, m.m43]
            .iter()
            .any(|v| v.abs() > 1e-6)
            || (m.m44 - 1.).abs() > 1e-6)
    {
        return Err("NeedsBrowser: non-planar CSS transform");
    }
    let origin = vec2(
        border.x + bx.transform_origin.horizontal.resolve(w).px(),
        border.y + bx.transform_origin.vertical.resolve(h).px(),
    );
    let m = Matrix::new(m.m11, m.m12, m.m21, m.m22, m.m41, m.m42);
    if m == Matrix::identity() {
        return Ok(None);
    }
    let m = m.pre_translate(-origin).then_translate(origin);
    if !m.to_array().iter().all(|v| v.is_finite()) {
        return Err("UnsupportedPaint: invalid CSS transform");
    }
    Ok(Some(m))
}

pub(crate) fn bounds(m: Matrix, r: Rect) -> Rect {
    let b = m.outer_transformed_rect(&rect(r.x, r.y, r.width, r.height));
    Rect {
        x: b.origin.x,
        y: b.origin.y,
        width: b.size.width,
        height: b.size.height,
    }
}

/// Only transformed elements need an entry. Dynamic offsets move the pivot
/// along with each element, independently of its ancestor scroll scopes.
pub(crate) struct Scope {
    pub local: Matrix,
    pub parent: Option<usize>,
    pub scroll_scope: Option<usize>,
    pub positioned_root: Option<usize>,
    pub initial: Matrix,
}

pub(crate) fn project(
    scopes: &[Scope],
    shifts: &[(f64, f64)],
    positions: &[(f32, f32)],
) -> Vec<Matrix> {
    let mut world = Vec::with_capacity(scopes.len());
    for s in scopes {
        let (sx, sy) = s.scroll_scope.map_or((0., 0.), |i| shifts[i]);
        let (px, py) = s.positioned_root.map_or((0., 0.), |i| positions[i]);
        let shift = vec2(sx as f32 + px, sy as f32 + py);
        let local = s.local.pre_translate(-shift).then_translate(shift);
        world.push(s.parent.map_or(local, |i| local.then(&world[i])));
    }
    world
}

/// Native quads support translation and positive scaling. Glyphs, images,
/// shadows and clips under a general affine map can only use the envelope.
pub(super) fn diagnose(scene: &mut SceneSnapshot) {
    let mut stack = Vec::new();
    let mut m = Matrix::identity();
    let mut complex = false;
    for op in &scene.ops {
        match op {
            DrawOp::PushTransform(t) => {
                stack.push((m, complex));
                m = Matrix::from_array(*t).then(&m);
                complex = m.m12.abs() > 1e-6 || m.m21.abs() > 1e-6 || m.m11 < 0. || m.m22 < 0.;
            }
            DrawOp::PopTransform => {
                if let Some(parent) = stack.pop() {
                    (m, complex) = parent;
                }
            }
            DrawOp::TextRun(_)
            | DrawOp::PlaceholderText { .. }
            | DrawOp::Image { .. }
            | DrawOp::BoxShadow { .. }
            | DrawOp::LinearGradient { .. }
            | DrawOp::PushRoundedClip(_)
            | DrawOp::PushClip(_)
                if complex =>
            {
                scene.diagnostics.push(
                    "NeedsBrowser: rotated/skewed text, images, gradients, shadows or clips use axis-aligned bounds".into(),
                );
                return;
            }
            _ => {}
        }
    }
}
