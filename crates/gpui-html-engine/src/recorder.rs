use gpui_html_protocol::{DrawOp, HtmlError, SceneSnapshot};

/// A headless recording of one replay. Snapshot validation runs on the owner
/// thread and needs neither a window nor GPUI's text system.
#[derive(Default)]
pub struct RecordingBackend {
    pub ops: Vec<DrawOp>,
}
impl RecordingBackend {
    pub fn record(&mut self, scene: &SceneSnapshot) -> Result<(), HtmlError> {
        Self::validate(scene)?;
        self.ops.clone_from(&scene.ops);
        Ok(())
    }

    /// Includes owned capacities and excludes image data, which the host
    /// accounts for separately by resource identity.
    pub fn validate(scene: &SceneSnapshot) -> Result<usize, HtmlError> {
        let mut stack = Vec::new();
        fn allocated<T>(v: &Vec<T>) -> usize {
            v.capacity() * size_of::<T>()
        }
        fn non_neg_quad(vals: &[f32; 4]) -> bool {
            vals.iter().all(|v| v.is_finite() && *v >= 0.)
        }
        let mut bytes = size_of::<SceneSnapshot>()
            + scene.text.len()
            + scene.title.capacity()
            + allocated(&scene.ops)
            + allocated(&scene.hits)
            + allocated(&scene.thumbs)
            + allocated(&scene.runs)
            + allocated(&scene.diagnostics)
            + scene
                .diagnostics
                .iter()
                .map(String::capacity)
                .sum::<usize>();
        if !scene.coverage.valid() || !scene.doc_width.is_finite() || !scene.doc_height.is_finite()
        {
            return Err(HtmlError::UnsupportedPaint);
        }
        for thumb in &scene.thumbs {
            if !thumb.rect.valid()
                || !thumb.clip.valid()
                || thumb.node.generation != scene.header.stamp.generation
                || !thumb.travel.is_finite()
                || thumb.travel <= 0.
                || !thumb.maximum.is_finite()
                || thumb.maximum <= 0.
                || !(0.0..=thumb.maximum).contains(&thumb.offset)
            {
                return Err(HtmlError::UnsupportedPaint);
            }
        }
        for h in &scene.hits {
            bytes += allocated(&h.rounded_clips);
            bytes +=
                allocated(&h.choices) + h.choices.iter().map(|c| c.label.capacity()).sum::<usize>();
            if !h.rect.valid()
                || h.rounded_clips.iter().any(|clip| !clip.valid())
                || !h.clip.valid()
                || h.inverse
                    .is_some_and(|(m, r)| !r.valid() || m.iter().any(|v| !v.is_finite()))
                || h.edit.as_ref().is_some_and(|e| {
                    !e.font_size.is_finite() || e.font_size < 0. || !non_neg_quad(&e.padding)
                })
                || h.node.generation != scene.header.stamp.generation
            {
                return Err(HtmlError::UnsupportedPaint);
            }
            bytes +=
                h.href.as_ref().map_or(0, String::capacity) + h.id.capacity() + h.label.capacity();
        }
        for r in &scene.runs {
            if !r.rect.valid()
                || !r.baseline.is_finite()
                || !r.size.is_finite()
                || r.size < 0.
                || !r.decoration_thickness.is_finite()
                || r.decoration_thickness < 0.
                || !r.underline_offset.is_finite()
                || !r.strikethrough_offset.is_finite()
                || !r.letter_spacing.is_finite()
                || r.ellipsis_width.is_some_and(|w| !w.is_finite() || w < 0.)
                || r.shadows.iter().any(|s| {
                    !s.offset_x.is_finite()
                        || !s.offset_y.is_finite()
                        || !s.blur.is_finite()
                        || s.blur < 0.
                })
                || scene.text.get(r.range.clone()) != Some(r.text.as_str())
                || r.clusters
                    .iter()
                    .any(|(offset, x)| !x.is_finite() || !r.text.is_char_boundary(*offset))
            {
                return Err(HtmlError::UnsupportedPaint);
            }
            bytes += r.family.capacity()
                + allocated(&r.fallbacks)
                + r.fallbacks.iter().map(String::capacity).sum::<usize>()
                + r.text.capacity()
                + allocated(&r.shadows)
                + allocated(&r.clusters);
        }
        for op in &scene.ops {
            let valid = match op {
                DrawOp::PushClip(rect) => {
                    stack.push(false);
                    rect.valid()
                }
                DrawOp::PushRoundedClip(clip) => {
                    stack.push(false);
                    clip.valid()
                }
                DrawOp::PopClip => stack.pop() == Some(false),
                DrawOp::PushTransform(m) => {
                    stack.push(true);
                    m.iter().all(|v| v.is_finite())
                }
                DrawOp::PopTransform => stack.pop() == Some(true),
                DrawOp::FillRect { rect, radii, .. } => rect.valid() && non_neg_quad(radii),
                DrawOp::LinearGradient {
                    rect,
                    angle,
                    stops,
                    radii,
                } => {
                    bytes += allocated(stops);
                    rect.valid()
                        && angle.is_finite()
                        && non_neg_quad(radii)
                        && stops.len() >= 2
                        && stops.iter().all(|(p, _)| p.is_finite())
                }
                DrawOp::Border {
                    rect,
                    widths,
                    radii,
                    ..
                } => rect.valid() && non_neg_quad(widths) && non_neg_quad(radii),
                DrawOp::BoxShadow {
                    rect,
                    radii,
                    offset_x,
                    offset_y,
                    blur,
                    spread,
                    ..
                } => {
                    rect.valid()
                        && non_neg_quad(radii)
                        && offset_x.is_finite()
                        && offset_y.is_finite()
                        && blur.is_finite()
                        && *blur >= 0.
                        && spread.is_finite()
                }
                DrawOp::Path {
                    commands,
                    stroke_width,
                    dash,
                    ..
                } => {
                    bytes += allocated(commands) + allocated(dash);
                    commands.iter().all(|c| c.valid())
                        && stroke_width.is_none_or(|w| w.is_finite() && w > 0.)
                        && dash.iter().all(|d| d.is_finite() && *d >= 0.)
                }
                DrawOp::TextRun(i) => *i < scene.runs.len(),
                DrawOp::PlaceholderText {
                    rect,
                    baseline,
                    text,
                    family,
                    fallbacks,
                    size,
                    ..
                } => {
                    bytes += text.capacity()
                        + family.capacity()
                        + allocated(fallbacks)
                        + fallbacks.iter().map(String::capacity).sum::<usize>();
                    rect.valid() && baseline.is_finite() && size.is_finite() && *size >= 0.
                }
                DrawOp::Image {
                    rect,
                    radii,
                    object_position,
                    opacity,
                    src,
                    alt,
                    ..
                } => {
                    bytes += src.capacity() + alt.capacity();
                    rect.valid()
                        && non_neg_quad(radii)
                        && object_position.iter().all(|v| v.is_finite())
                        && opacity.is_finite()
                        && (0.0..=1.0).contains(opacity)
                }
            };
            if !valid {
                return Err(HtmlError::UnsupportedPaint);
            }
        }
        if !stack.is_empty() {
            return Err(HtmlError::UnsupportedPaint);
        }
        Ok(bytes)
    }
}
