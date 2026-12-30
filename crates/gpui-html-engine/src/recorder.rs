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
        let mut bytes = size_of::<SceneSnapshot>()
            + scene.text.len()
            + scene.title.capacity()
            + allocated(&scene.ops)
            + allocated(&scene.hits)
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
        for h in &scene.hits {
            if !h.rect.valid()
                || !h.clip.valid()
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
                || scene.text.get(r.range.clone()) != Some(r.text.as_str())
                || r.clusters
                    .iter()
                    .any(|(offset, x)| !x.is_finite() || !r.text.is_char_boundary(*offset))
            {
                return Err(HtmlError::UnsupportedPaint);
            }
            bytes += r.family.capacity() + r.text.capacity() + allocated(&r.clusters);
        }
        for op in &scene.ops {
            let valid = match op {
                DrawOp::PushClip(rect) => {
                    stack.push(false);
                    rect.valid()
                }
                DrawOp::PopClip => stack.pop() == Some(false),
                DrawOp::PushTransform(m) => {
                    stack.push(true);
                    m.iter().all(|v| v.is_finite())
                }
                DrawOp::PopTransform => stack.pop() == Some(true),
                DrawOp::FillRect { rect, radius, .. } => {
                    rect.valid() && radius.is_finite() && *radius >= 0.
                }
                DrawOp::Border {
                    rect,
                    radius,
                    width,
                    ..
                } => {
                    rect.valid()
                        && radius.is_finite()
                        && *radius >= 0.
                        && width.is_finite()
                        && *width >= 0.
                }
                DrawOp::Image { rect, src, alt } => {
                    bytes += src.capacity() + alt.capacity();
                    rect.valid()
                }
                DrawOp::Path { points, .. } => {
                    bytes += allocated(points);
                    points.iter().all(|(x, y)| x.is_finite() && y.is_finite())
                }
                DrawOp::TextRun(i) => *i < scene.runs.len(),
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
