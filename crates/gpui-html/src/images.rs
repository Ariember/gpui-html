//! Decode only requested image variants on the owner thread. The shared
//! reservation includes scratch space while a decode is in progress.
use crate::ResourceResolver;
use gpui_html_protocol::*;
use image::{ImageReader, imageops::FilterType};
use sha2::{Digest, Sha256};
use std::{
    collections::VecDeque,
    io::Cursor,
    sync::{Arc, Condvar, LazyLock, Mutex},
};
const MIB: usize = 1 << 20;
static CACHE: LazyLock<(Mutex<Cache>, Condvar)> = LazyLock::new(Default::default);
#[derive(Default)]
struct Cache {
    items: VecDeque<ImageData>,
    inflight: Vec<ResourceId>,
    used: usize,
    reserved: usize,
    scratch: usize,
}
impl Cache {
    fn evict(&mut self, limit: usize) {
        while self.used + self.reserved > limit {
            let Some(i) = self
                .items
                .iter()
                .position(|v| Arc::strong_count(&v.rgba) == 1)
            else {
                break;
            };
            self.used -= self.items.remove(i).unwrap().rgba.capacity();
        }
    }
}
pub(crate) fn trim() {
    CACHE.0.lock().unwrap().evict(0);
}
pub(crate) fn live_bytes() -> usize {
    CACHE.0.lock().unwrap().used
}

struct Reservation {
    id: ResourceId,
    bytes: usize,
    scratch: usize,
}
impl Drop for Reservation {
    fn drop(&mut self) {
        let mut c = CACHE.0.lock().unwrap();
        c.inflight.retain(|id| id != &self.id);
        c.reserved -= self.bytes;
        c.scratch -= self.scratch;
        CACHE.1.notify_all();
    }
}
fn decode(
    data: &[u8],
    domain: u64,
    rect: Rect,
    scale: f32,
    config: &HtmlConfig,
) -> Result<ImageData, HtmlError> {
    let invalid = || HtmlError::ResourceLimit("unsupported or corrupt image".into());
    let reader = || {
        ImageReader::new(Cursor::new(data))
            .with_guessed_format()
            .map_err(|_| invalid())
    };
    let (w, h) = reader()?.into_dimensions().map_err(|_| invalid())?;
    let pixels = u64::from(w) * u64::from(h);
    if pixels == 0 || pixels > 16_000_000 {
        return Err(HtmlError::ResourceLimit(format!("pixels: {pixels}")));
    }
    let ratio = (rect.width * scale / w as f32)
        .max(rect.height * scale / h as f32)
        .clamp(0., 1.);
    let width = ((w as f32 * ratio).ceil() as u32)
        .max(1)
        .next_multiple_of(32)
        .min(w);
    let height = ((h as f32 * width as f32 / w as f32).round() as u32)
        .max(1)
        .min(h);
    let bytes = width as usize * height as usize * 4;
    let scratch = pixels as usize * 4;
    let id = ResourceId {
        domain,
        digest: Sha256::digest(data).into(),
        width,
        height,
        generation: 0,
    };
    let budget = config.cache.images_mib * MIB;
    let temp = config.cache.scratch_mib * MIB;
    if scratch > temp || bytes > budget {
        return Err(HtmlError::ResourceLimit(format!(
            "image scratch {scratch}, decoded {bytes}"
        )));
    }
    let _guard = {
        let mut c = CACHE.0.lock().unwrap();
        loop {
            if let Some(i) = c.items.iter().position(|im| im.id == id) {
                let found = c.items.remove(i).unwrap();
                c.items.push_back(found.clone());
                return Ok(found);
            }
            if c.inflight.len() < config.resources.max_parallel_decodes
                && !c.inflight.contains(&id)
                && c.scratch + scratch <= temp
            {
                break;
            }
            c = CACHE.1.wait(c).unwrap();
        }
        c.evict(budget - bytes);
        if c.used + c.reserved + bytes > budget {
            return Err(HtmlError::ResourceLimit("image cache".into()));
        }
        c.inflight.push(id.clone());
        c.reserved += bytes;
        c.scratch += scratch;
        Reservation {
            id: id.clone(),
            bytes,
            scratch,
        }
    };
    let mut decoder = reader()?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(temp as u64);
    limits.max_image_width = Some(w);
    limits.max_image_height = Some(h);
    decoder.limits(limits);
    let decoded = decoder.decode().map_err(|_| invalid())?;
    let rgba = if width == w && height == h {
        decoded.into_rgba8()
    } else {
        decoded
            .resize_exact(width, height, FilterType::Triangle)
            .into_rgba8()
    };
    let value = ImageData {
        id,
        rgba: Arc::new(rgba.into_raw()),
    };
    let mut c = CACHE.0.lock().unwrap();
    c.used += value.rgba.capacity();
    c.items.push_back(value.clone());
    Ok(value)
}

pub(crate) fn populate(
    scene: &mut SceneSnapshot,
    domain: u64,
    base: &str,
    resolver: &dyn ResourceResolver,
    config: &HtmlConfig,
) {
    for op in &scene.ops {
        let DrawOp::Image { rect, src, .. } = op else {
            continue;
        };
        if scene.images.contains_key(src) {
            continue;
        }
        let result = if src.starts_with(['/', '\\']) || src.contains(':') || src.is_empty() {
            Err(HtmlError::ResourceDenied)
        } else {
            let path = if base.is_empty() {
                src.clone()
            } else {
                format!("{base}/{src}")
            };
            resolver.read(&path, MAX_RESOURCE).and_then(|bytes| {
                decode(
                    &bytes,
                    domain,
                    *rect,
                    scene.viewport.scale * scene.viewport.zoom,
                    config,
                )
            })
        };
        match result {
            Ok(image) => {
                scene.images.insert(src.clone(), image);
            }
            Err(e) => {
                let reason = e.to_string();
                if !scene.diagnostics.contains(&reason) {
                    scene.diagnostics.push(reason);
                }
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shared_variants_are_scoped() {
        let mut bytes = Cursor::new(Vec::new());
        image::RgbaImage::new(5, 2)
            .write_to(&mut bytes, image::ImageFormat::Png)
            .unwrap();
        let get = |domain| {
            decode(
                bytes.get_ref(),
                domain,
                Rect {
                    width: 5.,
                    height: 2.,
                    ..Default::default()
                },
                1.,
                &HtmlConfig::default(),
            )
            .unwrap()
        };
        let a = get(1);
        let b = get(1);
        let c = get(2);
        assert!(Arc::ptr_eq(&a.rgba, &b.rgba));
        assert_ne!(a.id, c.id);
        assert_eq!(a.rgba.len(), 40);
    }
}
