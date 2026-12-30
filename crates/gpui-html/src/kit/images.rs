use gpui_html_protocol::{ImageData, ResourceId};
use gpui_kit::{RenderImage, Window};
use image::{Frame, RgbaImage};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::{Duration, Instant},
};

/// Lives in the window's retained element state. Only the variants actually
/// visible this frame keep an atlas entry, even when a tab stays warm.
#[derive(Default)]
pub(crate) struct Images {
    resident: HashMap<(ResourceId, u8), Arc<RenderImage>>,
    upload: Option<Duration>,
}

pub(crate) fn texture_alpha(opacity: f32) -> u8 {
    (opacity.clamp(0., 1.) * 255.).round() as u8
}

pub(crate) fn scale_alpha(alpha: u8, opacity: u8) -> u8 {
    ((u16::from(alpha) * u16::from(opacity) + 127) / 255) as u8
}

impl Images {
    /// CPU-side staging of newly uploaded images. Reusing an atlas entry
    /// schedules no upload and leaves this measurement absent.
    pub fn take_upload(&mut self) -> Option<Duration> {
        self.upload.take()
    }

    pub fn retain(&mut self, visible: &HashSet<(ResourceId, u8)>, window: &mut Window) {
        self.resident.retain(|id, image| {
            if visible.contains(id) {
                return true;
            }
            if window.drop_image(image.clone()).is_err() {
                eprintln!("gpui-html: texture release failed");
            }
            false
        });
    }

    pub fn upload(
        &mut self,
        image: &ImageData,
        opacity: u8,
        budget: usize,
    ) -> Option<Arc<RenderImage>> {
        let key = (image.id.clone(), opacity);
        if let Some(texture) = self.resident.get(&key) {
            return Some(texture.clone());
        }
        let (width, height) = (image.id.width, image.id.height);
        let len = (width as usize)
            .checked_mul(height as usize)?
            .checked_mul(4)?;
        if len == 0 || len != image.rgba.len() || len > budget.saturating_sub(self.bytes()) {
            return None;
        }
        // Worker has already validated and decoded the target-sized variant.
        // GPUI stores its atlas input as BGRA, without premultiplication.
        let started = Instant::now();
        let mut data = image.rgba.as_ref().clone();
        for pixel in data.as_chunks_mut::<4>().0 {
            pixel.swap(0, 2);
            pixel[3] = scale_alpha(pixel[3], opacity);
        }
        let frame = Frame::new(RgbaImage::from_raw(width, height, data)?);
        let texture = Arc::new(RenderImage::new(vec![frame]));
        self.resident.insert(key, texture.clone());
        *self.upload.get_or_insert(Duration::ZERO) += started.elapsed();
        Some(texture)
    }

    pub fn bytes(&self) -> usize {
        self.resident
            .values()
            .filter_map(|image| image.as_bytes(0))
            .map(<[u8]>::len)
            .sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variants_use_one_atlas_id_and_are_charged_before_copying() {
        let mut cache = Images::default();
        let mut image = ImageData {
            id: ResourceId {
                domain: 1,
                digest: [1; 32],
                width: 1,
                height: 1,
                generation: 1,
            },
            rgba: Arc::new(vec![1, 2, 3, 4]),
        };
        assert!(cache.upload(&image, 255, 3).is_none());
        assert_eq!(cache.take_upload(), None);
        let first = cache.upload(&image, 255, 4).unwrap();
        assert!(cache.take_upload().is_some());
        assert_eq!(first.as_bytes(0), Some([3, 2, 1, 4].as_slice()));
        assert!(Arc::ptr_eq(&first, &cache.upload(&image, 255, 4).unwrap()));
        assert_eq!(cache.take_upload(), None);
        image.id.domain += 1;
        assert!(cache.upload(&image, 255, 4).is_none());
        assert_eq!(cache.bytes(), 4);
    }

    #[test]
    fn opacity_variants_scale_source_alpha_reuse_atlas_entries_and_respect_budget() {
        let mut cache = Images::default();
        let image = ImageData {
            id: ResourceId {
                domain: 1,
                digest: [1; 32],
                width: 3,
                height: 1,
                generation: 1,
            },
            rgba: Arc::new(vec![1, 2, 3, 255, 4, 5, 6, 128, 7, 8, 9, 0]),
        };
        let opaque = cache.upload(&image, texture_alpha(1.), 12).unwrap();
        assert!(cache.upload(&image, texture_alpha(0.5), 23).is_none());
        let half = cache.upload(&image, texture_alpha(0.5), 24).unwrap();
        assert!(!Arc::ptr_eq(&opaque, &half));
        assert_eq!(
            half.as_bytes(0),
            Some([3, 2, 1, 128, 6, 5, 4, 64, 9, 8, 7, 0].as_slice())
        );
        assert_eq!(opaque.as_bytes(0).unwrap()[3], 255);
        assert_eq!(image.rgba[3], 255);
        assert!(Arc::ptr_eq(
            &half,
            &cache.upload(&image, texture_alpha(0.501), 24).unwrap()
        ));
        assert_eq!(cache.bytes(), 24);
        assert_eq!(texture_alpha(0.), 0);
    }
}
