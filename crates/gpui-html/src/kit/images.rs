use gpui_html_protocol::{ImageData, ResourceId};
use gpui_kit::{RenderImage, Window};
use image::{Frame, RgbaImage};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

/// Lives in the window's retained element state. Only the variants actually
/// visible this frame keep an atlas entry, even when a tab stays warm.
#[derive(Default)]
pub(crate) struct Images {
    resident: HashMap<ResourceId, Arc<RenderImage>>,
}

impl Images {
    pub fn retain(&mut self, visible: &HashSet<ResourceId>, window: &mut Window) {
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

    pub fn upload(&mut self, image: &ImageData, budget: usize) -> Option<Arc<RenderImage>> {
        if let Some(texture) = self.resident.get(&image.id) {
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
        let mut data = image.rgba.as_ref().clone();
        for pixel in data.as_chunks_mut::<4>().0 {
            pixel.swap(0, 2);
        }
        let frame = Frame::new(RgbaImage::from_raw(width, height, data)?);
        let texture = Arc::new(RenderImage::new(vec![frame]));
        self.resident.insert(image.id.clone(), texture.clone());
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
        assert!(cache.upload(&image, 3).is_none());
        let first = cache.upload(&image, 4).unwrap();
        assert_eq!(first.as_bytes(0), Some([3, 2, 1, 4].as_slice()));
        assert!(Arc::ptr_eq(&first, &cache.upload(&image, 4).unwrap()));
        image.id.domain += 1;
        assert!(cache.upload(&image, 4).is_none());
        assert_eq!(cache.bytes(), 4);
    }
}
