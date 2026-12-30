use blitz_dom::{BaseDocument, local_name, ns};
use gpui_html_engine::Document;
use gpui_html_protocol::Viewport;
use style::{
    properties::generated::longhands::position::computed_value::T as Position,
    values::{
        computed::Length,
        generics::transform::GenericTransformOperation,
        specified::box_::{DisplayInside, DisplayOutside},
    },
};

const MAX_FORCED_RELAYOUTS: usize = 64;

#[derive(Clone, Copy)]
struct Affine2D {
    a: f64,
    b: f64,
    c: f64,
    d: f64,
    e: f64,
    f: f64,
}

impl Affine2D {
    const IDENTITY: Self = Self {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 1.0,
        e: 0.0,
        f: 0.0,
    };

    fn mul(self, rhs: Self) -> Self {
        Self {
            a: self.a * rhs.a + self.c * rhs.b,
            b: self.b * rhs.a + self.d * rhs.b,
            c: self.a * rhs.c + self.c * rhs.d,
            d: self.b * rhs.c + self.d * rhs.d,
            e: self.a * rhs.e + self.c * rhs.f + self.e,
            f: self.b * rhs.e + self.d * rhs.f + self.f,
        }
    }

    fn translate(tx: f64, ty: f64) -> Self {
        Self {
            e: tx,
            f: ty,
            ..Self::IDENTITY
        }
    }

    fn scale(sx: f64, sy: f64) -> Self {
        Self {
            a: sx,
            d: sy,
            ..Self::IDENTITY
        }
    }

    fn rotate(rad: f64) -> Self {
        let (sin, cos) = rad.sin_cos();
        Self {
            a: cos,
            b: sin,
            c: -sin,
            d: cos,
            e: 0.0,
            f: 0.0,
        }
    }

    fn skew(rx: f64, ry: f64) -> Self {
        Self {
            b: ry.tan(),
            c: rx.tan(),
            ..Self::IDENTITY
        }
    }

    fn around_origin(self, ox: f64, oy: f64) -> Self {
        Self::translate(ox, oy)
            .mul(self)
            .mul(Self::translate(-ox, -oy))
    }

    fn apply(self, x: f64, y: f64) -> (f64, f64) {
        (
            self.a * x + self.c * y + self.e,
            self.b * x + self.d * y + self.f,
        )
    }

    fn outer_rect(self, r: [f32; 4]) -> [f32; 4] {
        let x0 = f64::from(r[0]);
        let y0 = f64::from(r[1]);
        let x1 = x0 + f64::from(r[2]);
        let y1 = y0 + f64::from(r[3]);
        let corners = [
            self.apply(x0, y0),
            self.apply(x1, y0),
            self.apply(x0, y1),
            self.apply(x1, y1),
        ];
        let min_x = corners.iter().map(|p| p.0).fold(f64::INFINITY, f64::min);
        let min_y = corners.iter().map(|p| p.1).fold(f64::INFINITY, f64::min);
        let max_x = corners
            .iter()
            .map(|p| p.0)
            .fold(f64::NEG_INFINITY, f64::max);
        let max_y = corners
            .iter()
            .map(|p| p.1)
            .fold(f64::NEG_INFINITY, f64::max);
        [
            min_x as f32,
            min_y as f32,
            (max_x - min_x).max(0.0) as f32,
            (max_y - min_y).max(0.0) as f32,
        ]
    }

    fn is_finite(self) -> bool {
        [self.a, self.b, self.c, self.d, self.e, self.f]
            .iter()
            .all(|v| v.is_finite())
    }
}

/// Compute the viewport-relative CSS border-box `[x, y, width, height]` for `id`.
/// Forces a bounded synchronous layout pass only when DOM mutations invalidated
/// layout since the last resolve.
pub(super) fn bounding_rect(
    document: &mut Document,
    layout_dirty: &mut bool,
    forced_relayouts: &mut usize,
    viewport: &Viewport,
    id: usize,
) -> Result<[f32; 4], &'static str> {
    if *layout_dirty {
        if *forced_relayouts >= MAX_FORCED_RELAYOUTS {
            return Err("DOM layout budget");
        }
        *forced_relayouts += 1;
        document.blitz().resolve(0.0);
        *layout_dirty = false;
    }

    let doc = document.blitz();
    let node = doc.get_node(id).ok_or("Stale node")?;
    if !node.flags.is_in_document() || is_hidden(doc, id) {
        return Ok([0.0, 0.0, 0.0, 0.0]);
    }

    let layout_box = is_layout_box(doc, id);
    let mut rect = if layout_box {
        let (x, y) = border_box_doc_origin(doc, id);
        let size = node.unrounded_layout.size;
        [x as f32, y as f32, size.width, size.height]
    } else {
        inline_bounding_rect(doc, id).unwrap_or([0.0, 0.0, 0.0, 0.0])
    };

    let has_box = rect[2] > 0.0 || rect[3] > 0.0 || layout_box;
    if has_box {
        if let Some(transform) = cumulative_transform(doc, id) {
            rect = transform.outer_rect(rect);
        }
        if !is_in_fixed_subtree(doc, id) {
            rect[0] -= viewport.scroll_x.max(0.0);
            rect[1] -= viewport.scroll_y.max(0.0);
        }
    }

    for v in &mut rect {
        if !v.is_finite() {
            *v = 0.0;
        }
    }
    Ok(rect)
}

fn resolve_local_transform(doc: &BaseDocument, node_id: usize) -> Option<Affine2D> {
    if !is_layout_box(doc, node_id) {
        return None;
    }
    let node = doc.get_node(node_id)?;
    let styles = node.primary_styles()?;
    let bx = styles.get_box();
    if bx.transform.0.is_empty() {
        return None;
    }
    let size = node.unrounded_layout.size;
    let w = Length::new(size.width);
    let h = Length::new(size.height);
    let mut local = Affine2D::IDENTITY;
    for op in bx.transform.0.iter() {
        let step = match op {
            GenericTransformOperation::Matrix(m) => Affine2D {
                a: f64::from(m.a),
                b: f64::from(m.b),
                c: f64::from(m.c),
                d: f64::from(m.d),
                e: f64::from(m.e),
                f: f64::from(m.f),
            },
            GenericTransformOperation::Matrix3D(m) => {
                let non_planar = [m.m13, m.m14, m.m23, m.m24, m.m31, m.m32, m.m34, m.m43]
                    .iter()
                    .any(|v| v.abs() > 1e-6)
                    || (m.m44 - 1.0).abs() > 1e-6;
                if non_planar {
                    return None;
                }
                Affine2D {
                    a: f64::from(m.m11),
                    b: f64::from(m.m12),
                    c: f64::from(m.m21),
                    d: f64::from(m.m22),
                    e: f64::from(m.m41),
                    f: f64::from(m.m42),
                }
            }
            GenericTransformOperation::Translate(x, y) => {
                Affine2D::translate(f64::from(x.resolve(w).px()), f64::from(y.resolve(h).px()))
            }
            GenericTransformOperation::TranslateX(x) => {
                Affine2D::translate(f64::from(x.resolve(w).px()), 0.0)
            }
            GenericTransformOperation::TranslateY(y) => {
                Affine2D::translate(0.0, f64::from(y.resolve(h).px()))
            }
            GenericTransformOperation::TranslateZ(z) => {
                if z.px().abs() > 1e-6 {
                    return None;
                }
                Affine2D::IDENTITY
            }
            GenericTransformOperation::Translate3D(x, y, z) => {
                if z.px().abs() > 1e-6 {
                    return None;
                }
                Affine2D::translate(f64::from(x.resolve(w).px()), f64::from(y.resolve(h).px()))
            }
            GenericTransformOperation::Scale(sx, sy) => {
                Affine2D::scale(f64::from(*sx), f64::from(*sy))
            }
            GenericTransformOperation::ScaleX(sx) => Affine2D::scale(f64::from(*sx), 1.0),
            GenericTransformOperation::ScaleY(sy) => Affine2D::scale(1.0, f64::from(*sy)),
            GenericTransformOperation::ScaleZ(_) => Affine2D::IDENTITY,
            GenericTransformOperation::Scale3D(sx, sy, _) => {
                Affine2D::scale(f64::from(*sx), f64::from(*sy))
            }
            GenericTransformOperation::Rotate(a) | GenericTransformOperation::RotateZ(a) => {
                Affine2D::rotate(f64::from(a.radians()))
            }
            GenericTransformOperation::Skew(ax, ay) => {
                Affine2D::skew(f64::from(ax.radians()), f64::from(ay.radians()))
            }
            GenericTransformOperation::SkewX(ax) => Affine2D::skew(f64::from(ax.radians()), 0.0),
            GenericTransformOperation::SkewY(ay) => Affine2D::skew(0.0, f64::from(ay.radians())),
            _ => return None,
        };
        local = local.mul(step);
    }
    let (bx_x, bx_y) = border_box_doc_origin(doc, node_id);
    let ox = bx_x + f64::from(bx.transform_origin.horizontal.resolve(w).px());
    let oy = bx_y + f64::from(bx.transform_origin.vertical.resolve(h).px());
    let world = local.around_origin(ox, oy);
    world.is_finite().then_some(world)
}

fn cumulative_transform(doc: &BaseDocument, id: usize) -> Option<Affine2D> {
    let mut chain = Vec::new();
    let mut current = Some(id);
    while let Some(cid) = current {
        chain.push(cid);
        current = doc.get_node(cid).and_then(|n| n.parent);
    }
    let mut combined: Option<Affine2D> = None;
    for &nid in chain.iter().rev() {
        if let Some(local) = resolve_local_transform(doc, nid) {
            combined = Some(match combined {
                Some(acc) => acc.mul(local),
                None => local,
            });
        }
    }
    combined
}

fn is_hidden(doc: &BaseDocument, id: usize) -> bool {
    let mut current = Some(id);
    let mut first = true;
    while let Some(cid) = current {
        let Some(node) = doc.get_node(cid) else {
            return true;
        };
        if !node.flags.is_in_document() {
            return true;
        }
        if let Some(el) = node.element_data()
            && el.name.ns == ns!(html)
            && el.name.local == local_name!("input")
            && el
                .attr(local_name!("type"))
                .is_some_and(|t| t.eq_ignore_ascii_case("hidden"))
        {
            return true;
        }
        if node.is_element() {
            let Some(styles) = node.primary_styles() else {
                return true;
            };
            let display = styles.clone_display();
            if display.outside() == DisplayOutside::None
                && (first || display.inside() == DisplayInside::None)
            {
                return true;
            }
        }
        first = false;
        current = node.parent;
    }
    false
}

fn is_in_fixed_subtree(doc: &BaseDocument, id: usize) -> bool {
    let mut current = Some(id);
    while let Some(cid) = current {
        let Some(node) = doc.get_node(cid) else {
            break;
        };
        if node
            .primary_styles()
            .is_some_and(|s| s.clone_position() == Position::Fixed)
        {
            return true;
        }
        current = node.parent;
    }
    false
}

fn is_layout_box(doc: &BaseDocument, id: usize) -> bool {
    if id == doc.root_element().id {
        return true;
    }
    doc.get_node(id)
        .and_then(|n| n.layout_parent.get())
        .and_then(|pid| doc.get_node(pid))
        .and_then(|p| {
            p.layout_children
                .borrow()
                .as_ref()
                .map(|ch| ch.contains(&id))
        })
        .unwrap_or(false)
}

/// Border-box origin in document CSS pixels, subtracting ancestor scroll offsets
/// without subtracting the element's own scroll offset.
fn border_box_doc_origin(doc: &BaseDocument, id: usize) -> (f64, f64) {
    let Some(node) = doc.get_node(id) else {
        return (0.0, 0.0);
    };
    let mut x = f64::from(node.unrounded_layout.location.x);
    let mut y = f64::from(node.unrounded_layout.location.y);
    let mut parent = node.layout_parent.get();
    while let Some(pid) = parent {
        let Some(p) = doc.get_node(pid) else {
            break;
        };
        x += f64::from(p.unrounded_layout.location.x) - p.scroll_offset.x;
        y += f64::from(p.unrounded_layout.location.y) - p.scroll_offset.y;
        parent = p.layout_parent.get();
    }
    (x, y)
}

fn is_descendant_or_self(
    doc: &BaseDocument,
    mut node_id: usize,
    ancestor_id: usize,
    stop_at: usize,
) -> bool {
    loop {
        if node_id == ancestor_id {
            return true;
        }
        if node_id == stop_at {
            return false;
        }
        let Some(parent) = doc.get_node(node_id).and_then(|n| n.parent) else {
            return false;
        };
        node_id = parent;
    }
}

fn find_inline_root(doc: &BaseDocument, id: usize) -> Option<usize> {
    if let Some(lp) = doc.get_node(id).and_then(|n| n.layout_parent.get())
        && doc.get_node(lp).is_some_and(|n| {
            n.flags.is_inline_root()
                && n.element_data()
                    .is_some_and(|e| e.inline_layout_data.is_some())
        })
    {
        return Some(lp);
    }
    let mut current = doc.get_node(id)?.parent;
    while let Some(cid) = current {
        let node = doc.get_node(cid)?;
        if node.flags.is_inline_root()
            && node
                .element_data()
                .is_some_and(|e| e.inline_layout_data.is_some())
        {
            return Some(cid);
        }
        current = node.parent;
    }
    None
}

fn inline_bounding_rect(doc: &BaseDocument, id: usize) -> Option<[f32; 4]> {
    let root_id = find_inline_root(doc, id)?;
    let root = doc.get_node(root_id)?;
    let inline_layout = root.element_data()?.inline_layout_data.as_deref()?;
    let (rx, ry) = border_box_doc_origin(doc, root_id);
    let border = root.final_layout.border;
    let padding = root.final_layout.padding;
    let origin_x = rx + f64::from(border.left) + f64::from(padding.left) - root.scroll_offset.x;
    let origin_y = ry + f64::from(border.top) + f64::from(padding.top) - root.scroll_offset.y;

    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    let mut include = |x0: f64, y0: f64, x1: f64, y1: f64| {
        if x1 > x0 && y1 > y0 {
            min_x = min_x.min(x0);
            min_y = min_y.min(y0);
            max_x = max_x.max(x1);
            max_y = max_y.max(y1);
        }
    };

    for line in inline_layout.layout.lines() {
        let metrics = line.metrics();
        let top = origin_y + f64::from(metrics.min_coord);
        let bottom = origin_y + f64::from(metrics.max_coord);
        for run in line.runs() {
            let mut clusters = run.visual_clusters();
            let Some(first) = clusters.next() else {
                continue;
            };
            let Some(mut x) = first.visual_offset().map(|v| origin_x + f64::from(v)) else {
                continue;
            };
            for cluster in std::iter::once(first).chain(clusters) {
                let adv = f64::from(cluster.advance());
                let owner = cluster.first_style().brush.id;
                if is_descendant_or_self(doc, owner, id, root_id) {
                    include(x, top, x + adv, bottom);
                }
                x += adv;
            }
        }
    }

    for ibox in inline_layout.layout.inline_boxes() {
        let owner = ibox.id as usize;
        if is_descendant_or_self(doc, owner, id, root_id)
            && let Some(node) = doc.get_node(owner)
        {
            let (x0, y0) = border_box_doc_origin(doc, owner);
            let size = node.unrounded_layout.size;
            include(
                x0,
                y0,
                x0 + f64::from(size.width),
                y0 + f64::from(size.height),
            );
        }
    }

    if min_x.is_finite() {
        Some([
            min_x as f32,
            min_y as f32,
            (max_x - min_x).max(0.0) as f32,
            (max_y - min_y).max(0.0) as f32,
        ])
    } else {
        None
    }
}
