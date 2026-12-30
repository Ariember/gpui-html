//! Non-interactive miniatures. Keep only small paint commands for the last
//! viewport, never the document text, selection index, DOM or full-size images.
use crate::*;
use std::{
    collections::VecDeque,
    sync::{Arc, LazyLock, Mutex},
};

const MAX_ENTRY: usize = 320 * 180 * 4;
static CACHE: LazyLock<Mutex<Cache>> = LazyLock::new(Default::default);
#[derive(Default)]
struct Cache {
    entries: VecDeque<(Stamp, Arc<SceneSnapshot>)>,
    peak: usize,
}

impl Cache {
    fn trim(&mut self, limit: usize) -> usize {
        let mut used = self
            .entries
            .iter()
            .map(|(_, s)| s.estimated_bytes)
            .sum::<usize>();
        while used > limit {
            let (_, entry) = self.entries.pop_front().expect("nonempty thumbnail pool");
            used -= entry.estimated_bytes;
        }
        used
    }

    fn save(&mut self, preview: SceneSnapshot, limit: usize) {
        let stamp = preview.header.stamp;
        self.entries
            .retain(|(s, _)| s.session != stamp.session || s.tab != stamp.tab);
        if preview.estimated_bytes > limit {
            self.trim(limit);
            return;
        }
        let remaining = self.trim(limit - preview.estimated_bytes);
        self.peak = self.peak.max(remaining + preview.estimated_bytes);
        self.entries.push_back((stamp, Arc::new(preview)));
    }

    fn pool(&self) -> HtmlPoolMetrics {
        let mut metrics = HtmlPoolMetrics {
            peak_bytes: self.peak as u64,
            ..Default::default()
        };
        for (_, scene) in &self.entries {
            let refs = Arc::strong_count(scene) - 1;
            metrics.used_bytes += scene.estimated_bytes as u64;
            metrics.active_refs += refs;
            if refs == 0 {
                metrics.evictable_bytes += scene.estimated_bytes as u64;
            }
        }
        metrics
    }
}

pub(crate) fn pool() -> HtmlPoolMetrics {
    CACHE.lock().unwrap().pool()
}

pub(crate) fn resource_usage(session: u64, rows: &mut Vec<HtmlResourceUsage>) {
    for (stamp, scene) in &CACHE.lock().unwrap().entries {
        if stamp.session == session {
            rows.push(HtmlResourceUsage {
                stamp: *stamp,
                resource: HtmlResource::Thumbnail {
                    sequence: scene.header.sequence,
                },
                bytes: scene.estimated_bytes as u64,
                reserved: false,
                evictable: Arc::strong_count(scene) == 1,
            });
        }
    }
}

pub(crate) fn trim(limit: usize) {
    CACHE.lock().unwrap().trim(limit);
}

pub(crate) fn remove(session: u64, tab: Option<TabId>) {
    CACHE
        .lock()
        .unwrap()
        .entries
        .retain(|(s, _)| s.session != session || tab.is_some_and(|t| s.tab != t));
}

pub(crate) fn get(stamp: Stamp) -> Option<Arc<SceneSnapshot>> {
    CACHE
        .lock()
        .unwrap()
        .entries
        .iter()
        .find(|(s, _)| {
            s.session == stamp.session
                && s.tab == stamp.tab
                && s.revision == stamp.revision
                && s.generation == stamp.generation
        })
        .map(|(_, scene)| scene.clone())
}

pub(crate) fn save(scene: &SceneSnapshot, view: Viewport, limit: usize) {
    if limit == 0 {
        return;
    }
    if let Some(preview) = miniature(scene, view) {
        CACHE.lock().unwrap().save(preview, limit);
    }
}

fn miniature(scene: &SceneSnapshot, mut view: Viewport) -> Option<SceneSnapshot> {
    view.zoom = (320. / view.width).min(180. / view.height).min(1.);
    let mut small = SceneSnapshot {
        header: scene.header,
        viewport: view,
        coverage: scene.coverage,
        ..Default::default()
    };
    let visible = |r: Rect| {
        r.x + r.width > view.scroll_x
            && r.x < view.scroll_x + view.width
            && r.y + r.height > view.scroll_y
            && r.y < view.scroll_y + view.height
    };
    let mut image_bytes = 0;
    let mut text_bytes = 0;
    let mut depth = 0;
    // Large, complex backgrounds are omitted before copying any path data.
    for op in &scene.ops {
        if small.ops.len() >= 900 {
            break;
        }
        let command = match op {
            DrawOp::PushClip(_) | DrawOp::PushRoundedClip(_) | DrawOp::PushTransform(_) => {
                depth += 1;
                op.clone()
            }
            DrawOp::PopClip | DrawOp::PopTransform => {
                depth -= 1;
                op.clone()
            }
            DrawOp::FillRect { rect, .. } | DrawOp::Border { rect, .. } if visible(*rect) => {
                op.clone()
            }
            DrawOp::LinearGradient { rect, stops, .. } if visible(*rect) && stops.len() <= 8 => {
                op.clone()
            }
            DrawOp::TextRun(i) => {
                let run = scene.runs.get(*i)?;
                if !visible(run.rect)
                    || run.text.is_empty()
                    || text_bytes + run.text.len() + run.family.len() > 24 * 1024
                {
                    continue;
                }
                text_bytes += run.text.len() + run.family.len();
                DrawOp::PlaceholderText {
                    rect: run.rect,
                    baseline: run.baseline,
                    text: run.text.clone(),
                    family: run.family.clone(),
                    fallbacks: vec![],
                    size: run.size,
                    weight: run.weight,
                    italic: run.italic,
                    color: run.color,
                }
            }
            DrawOp::Image {
                rect,
                src,
                opacity,
                radii,
                object_fit,
                object_position,
                ..
            } if visible(*rect) => {
                let Some(data) = scene.images.get(src) else {
                    continue;
                };
                let img = &data.id;
                let w = (rect.width * view.zoom).round().clamp(1., 128.) as u32;
                let h = (rect.height * view.zoom).round().clamp(1., 72.) as u32;
                let len = w as usize * h as usize * 4;
                if img.width == 0 || img.height == 0 || image_bytes + len > 80 * 1024 {
                    continue;
                }
                let mut rgba = Vec::with_capacity(len);
                for y in 0..h {
                    for x in 0..w {
                        let p = ((y * img.height / h) as usize * img.width as usize
                            + (x * img.width / w) as usize)
                            * 4;
                        rgba.extend_from_slice(data.rgba.get(p..p + 4)?);
                    }
                }
                let key = small.images.len().to_string();
                image_bytes += len;
                small.images.insert(
                    key.clone(),
                    ImageData {
                        id: ResourceId {
                            width: w,
                            height: h,
                            ..img.clone()
                        },
                        rgba: Arc::new(rgba),
                    },
                );
                DrawOp::Image {
                    rect: *rect,
                    src: key,
                    alt: String::new(),
                    opacity: *opacity,
                    radii: *radii,
                    object_fit: *object_fit,
                    object_position: *object_position,
                }
            }
            _ => continue,
        };
        small.ops.push(command);
    }
    // Close any partial stack at the command limit.
    if depth > 0 {
        let mut open = Vec::new();
        for op in &small.ops {
            match op {
                DrawOp::PushClip(_) | DrawOp::PushRoundedClip(_) => open.push(DrawOp::PopClip),
                DrawOp::PushTransform(_) => open.push(DrawOp::PopTransform),
                DrawOp::PopClip | DrawOp::PopTransform => {
                    open.pop();
                }
                _ => {}
            }
        }
        small.ops.extend(open.into_iter().rev());
    }
    small.ops.shrink_to_fit();
    small.estimated_bytes = gpui_html_engine::RecordingBackend::validate(&small).ok()?
        + image_bytes
        + small.images.capacity() * (size_of::<(String, ImageData)>() + size_of::<Vec<u8>>() + 40);
    (!small.ops.is_empty() && small.estimated_bytes <= MAX_ENTRY).then_some(small)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preview_has_no_document_or_live_targets_and_is_fifo_bounded() {
        let view = Viewport::default();
        let mut d = gpui_html_engine::Document::new(
            "<a href='#here'>Visible</a>",
            &view,
            &Default::default(),
        )
        .unwrap();
        let scene = d
            .render(Default::default(), &view, &Default::default())
            .unwrap();
        let small = miniature(&scene, view).unwrap();
        assert!(
            small.viewport.width * small.viewport.zoom <= 320.01
                && small.viewport.height * small.viewport.zoom <= 180.01
        );
        assert!(small.hits.is_empty() && small.text.is_empty() && small.runs.is_empty());
        assert!(
            small.ops.iter().any(
                |op| matches!(op,DrawOp::PlaceholderText{text,..} if text.contains("Visible"))
            )
        );
        let mut cache = Cache::default();
        let limit = small.estimated_bytes;
        cache.save(small.clone(), limit);
        let mut second = small;
        second.header.stamp.tab = 2;
        cache.save(second, limit);
        assert_eq!(cache.entries.len(), 1);
        assert_eq!(cache.entries[0].0.tab, 2);
        assert_eq!(cache.pool().evictable_bytes, limit as u64);
        let displayed = cache.entries[0].1.clone();
        assert_eq!(cache.pool().evictable_bytes, 0);
        assert_eq!(cache.pool().active_refs, 1);
        drop(displayed);
        cache.trim(0);
        assert_eq!(cache.pool().used_bytes, 0);
        assert_eq!(cache.pool().peak_bytes, limit as u64);
    }
}
