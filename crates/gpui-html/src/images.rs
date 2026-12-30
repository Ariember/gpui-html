//! Decode only requested image variants on the owner thread. The shared
//! reservation includes scratch space while a decode is in progress.
use crate::ResourceResolver;
use base64::{
    Engine as _, alphabet,
    engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig},
};
use gpui_html_protocol::*;
use image::{ImageFormat, ImageReader, imageops::FilterType};
use sha2::{Digest, Sha256};
use std::{
    borrow::Cow,
    collections::{HashMap, VecDeque},
    io::Cursor,
    sync::{Arc, Condvar, LazyLock, Mutex, Weak},
};

const MIB: usize = 1 << 20;
const MAX_PIXELS: u64 = 16_000_000;
const DATA_URI_BASE64: GeneralPurpose = GeneralPurpose::new(
    &alphabet::STANDARD,
    GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
);

static CACHE: LazyLock<(Mutex<Cache>, Condvar)> = LazyLock::new(Default::default);

#[derive(Default)]
struct Cache {
    items: VecDeque<(Stamp, ImageData)>,
    // A GPUI frame may still hold the previous scene when the worker releases
    // its tab. Share and charge those pixels without extending their lifetime.
    pinned: HashMap<ResourceId, Weak<Vec<u8>>>,
    inflight: HashMap<ResourceId, (Stamp, usize, usize)>,
    resident: usize,
    peak: usize,
    reserved: usize,
    scratch: usize,
}
impl Cache {
    fn trim(&mut self) {
        self.pinned.retain(|_, pixels| pixels.strong_count() > 0);
        for (_, image) in self.items.drain(..) {
            if Arc::strong_count(&image.rgba) > 1 {
                self.pinned.insert(image.id, Arc::downgrade(&image.rgba));
            }
        }
        self.resident = 0;
    }

    fn lookup(&mut self, owner: Stamp, id: &ResourceId) -> Option<ImageData> {
        let image = if let Some(i) = self.items.iter().position(|(_, im)| &im.id == id) {
            self.items.remove(i).unwrap().1
        } else {
            let rgba = self.pinned.remove(id)?.upgrade()?;
            self.resident += rgba.capacity();
            ImageData {
                id: id.clone(),
                rgba,
            }
        };
        self.items.push_back((owner, image.clone()));
        Some(image)
    }

    fn used(&self) -> usize {
        self.resident
            + self
                .pinned
                .values()
                .filter_map(Weak::upgrade)
                .map(|v| v.capacity())
                .sum::<usize>()
    }

    fn evict(&mut self, limit: usize) {
        self.pinned.retain(|_, pixels| pixels.strong_count() > 0);
        let pinned = self.used() - self.resident;
        while self.resident + pinned + self.reserved > limit {
            let Some(i) = self
                .items
                .iter()
                .position(|(_, v)| Arc::strong_count(&v.rgba) == 1)
            else {
                break;
            };
            self.resident -= self.items.remove(i).unwrap().1.rgba.capacity();
        }
    }

    fn pool(&self) -> HtmlPoolMetrics {
        let mut pool = HtmlPoolMetrics {
            used_bytes: self.resident as u64,
            reserved_bytes: self.reserved as u64,
            peak_bytes: self.peak as u64,
            ..Default::default()
        };
        for (_, value) in &self.items {
            // Do not count the LRU's own Arc as an external reference.
            let refs = Arc::strong_count(&value.rgba) - 1;
            pool.active_refs += refs;
            if refs == 0 {
                pool.evictable_bytes += value.rgba.capacity() as u64;
            }
        }
        for pixels in self.pinned.values().filter_map(Weak::upgrade) {
            pool.used_bytes += pixels.capacity() as u64;
            pool.active_refs += Arc::strong_count(&pixels) - 1;
        }
        pool
    }

    fn release(&mut self, id: &ResourceId) -> Stamp {
        let (owner, bytes, scratch) = self.inflight.remove(id).expect("decode reservation");
        self.reserved -= bytes;
        self.scratch -= scratch;
        CACHE.1.notify_all();
        owner
    }
}

pub(crate) fn trim() {
    CACHE.0.lock().unwrap().trim();
}

pub(crate) fn pool() -> (HtmlPoolMetrics, u64) {
    let cache = CACHE.0.lock().unwrap();
    (cache.pool(), cache.scratch as u64)
}

/// Live references are reported by their owning scenes. Unpinned entries
/// retain the last requesting owner until eviction.
pub(crate) fn cached_usage(session: u64, rows: &mut Vec<HtmlResourceUsage>) {
    let cache = CACHE.0.lock().unwrap();
    for &(stamp, ref image) in &cache.items {
        if stamp.session == session && Arc::strong_count(&image.rgba) == 1 {
            rows.push(HtmlResourceUsage {
                stamp,
                resource: HtmlResource::Decoded(image.id.clone()),
                bytes: image.rgba.capacity() as u64,
                reserved: false,
                evictable: true,
            });
        }
    }
    for (id, &(stamp, bytes, scratch)) in &cache.inflight {
        if stamp.session == session {
            for (resource, size) in [
                (HtmlResource::Decoded(id.clone()), bytes),
                (HtmlResource::Scratch(id.clone()), scratch),
            ] {
                rows.push(HtmlResourceUsage {
                    stamp,
                    resource,
                    bytes: size as u64,
                    reserved: true,
                    evictable: false,
                });
            }
        }
    }
}

struct Reservation(Option<ResourceId>);
impl Drop for Reservation {
    fn drop(&mut self) {
        if let Some(id) = self.0.take() {
            CACHE.0.lock().unwrap().release(&id);
        }
    }
}

struct LoadedImage {
    bytes: Vec<u8>,
    expected_format: Option<ImageFormat>,
}

fn is_allowed_format(format: ImageFormat) -> bool {
    matches!(
        format,
        ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP | ImageFormat::Gif
    )
}

fn parse_data_uri_mime(mime: &str) -> Option<ImageFormat> {
    if mime.eq_ignore_ascii_case("image/png") {
        Some(ImageFormat::Png)
    } else if mime.eq_ignore_ascii_case("image/jpeg") {
        Some(ImageFormat::Jpeg)
    } else if mime.eq_ignore_ascii_case("image/webp") {
        Some(ImageFormat::WebP)
    } else if mime.eq_ignore_ascii_case("image/gif") {
        Some(ImageFormat::Gif)
    } else {
        None
    }
}

fn strip_data_scheme(input: &str) -> Option<&str> {
    let bytes = input.as_bytes();
    if bytes.len() >= 5 && bytes[..5].eq_ignore_ascii_case(b"data:") {
        Some(&input[5..])
    } else {
        None
    }
}

fn decode_base64_bounded(payload: &str, limit: usize) -> Result<Vec<u8>, HtmlError> {
    // The enclosing HTML/CSS or IPC frame is already size-limited. Bound the
    // filtered input and decoded buffer independently, including unpadded data.
    let max_encoded = limit.div_ceil(3) * 4;
    let filtered: Cow<'_, [u8]> = if payload.as_bytes().iter().any(u8::is_ascii_whitespace) {
        Cow::Owned(
            payload
                .bytes()
                .filter(|b| !b.is_ascii_whitespace())
                .take(max_encoded + 1)
                .collect(),
        )
    } else {
        Cow::Borrowed(payload.as_bytes())
    };
    if filtered.len() > max_encoded {
        return Err(HtmlError::ResourceLimit(format!(
            "data URI exceeds {limit} bytes"
        )));
    }
    let mut bytes = vec![0; base64::decoded_len_estimate(filtered.len()).min(limit)];
    let len = DATA_URI_BASE64
        .decode_slice(&filtered, &mut bytes)
        .map_err(|_| HtmlError::ResourceLimit("invalid or oversized image data URI".into()))?;
    bytes.truncate(len);
    Ok(bytes)
}

fn parse_data_uri(uri: &str, limit: usize) -> Result<LoadedImage, HtmlError> {
    let rest = strip_data_scheme(uri).ok_or(HtmlError::ResourceDenied)?;
    let (meta, payload) = rest.split_once(',').ok_or(HtmlError::ResourceDenied)?;
    let (mime, encoding) = meta.split_once(';').ok_or(HtmlError::ResourceDenied)?;
    if !encoding.eq_ignore_ascii_case("base64") {
        return Err(HtmlError::ResourceDenied);
    }
    let expected = parse_data_uri_mime(mime).ok_or(HtmlError::ResourceDenied)?;
    let bytes = decode_base64_bounded(payload, limit)?;
    Ok(LoadedImage {
        bytes,
        expected_format: Some(expected),
    })
}

fn load_image(
    src: &str,
    base: &str,
    resolver: &dyn ResourceResolver,
) -> Result<LoadedImage, HtmlError> {
    let trimmed = src.trim_matches(|c: char| matches!(c, ' ' | '\t' | '\r' | '\n'));
    if strip_data_scheme(trimmed).is_some() {
        return parse_data_uri(trimmed, MAX_RESOURCE);
    }
    let src = trimmed.split(['?', '#']).next().unwrap_or_default();
    if src.is_empty() || src.starts_with(['/', '\\']) || src.contains(':') {
        return Err(HtmlError::ResourceDenied);
    }
    let path = if base.is_empty() {
        src.to_owned()
    } else {
        format!("{base}/{src}")
    };
    let bytes = resolver.read(&path, MAX_RESOURCE)?;
    if bytes.len() > MAX_RESOURCE {
        return Err(HtmlError::ResourceLimit(format!(
            "resource size {} bytes exceeds limit {MAX_RESOURCE} bytes",
            bytes.len()
        )));
    }
    Ok(LoadedImage {
        bytes,
        expected_format: None,
    })
}

fn inspect_image(
    data: &[u8],
    expected_format: Option<ImageFormat>,
) -> Result<(ImageFormat, u32, u32), HtmlError> {
    let invalid = || HtmlError::ResourceLimit("unsupported or corrupt image".into());
    if data.is_empty() {
        return Err(invalid());
    }
    if data.len() > MAX_RESOURCE {
        return Err(HtmlError::ResourceLimit(format!(
            "resource size {} bytes exceeds limit {MAX_RESOURCE} bytes",
            data.len()
        )));
    }
    let mut reader = ImageReader::new(Cursor::new(data))
        .with_guessed_format()
        .map_err(|_| invalid())?;
    let Some(format) = reader.format() else {
        return Err(invalid());
    };
    if !is_allowed_format(format) {
        return Err(invalid());
    }
    if let Some(expected) = expected_format
        && format != expected
    {
        return Err(HtmlError::ResourceLimit(
            "declared image format mismatch".into(),
        ));
    }
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(MAX_RESOURCE as u64);
    reader.limits(limits);
    // A GIF's logical screen size precedes its palette and frame records.
    // Check the pixel budget even if the frame stream is corrupt or absent.
    let (w, h) = if format == ImageFormat::Gif {
        let screen = data.get(6..13).ok_or_else(invalid)?;
        (
            u32::from(u16::from_le_bytes([screen[0], screen[1]])),
            u32::from(u16::from_le_bytes([screen[2], screen[3]])),
        )
    } else {
        reader.into_dimensions().map_err(|_| invalid())?
    };
    let pixels = u64::from(w) * u64::from(h);
    if pixels == 0 || pixels > MAX_PIXELS {
        return Err(HtmlError::ResourceLimit(format!("pixels: {pixels}")));
    }
    Ok((format, w, h))
}

/// Validates an image reference and reads its intrinsic dimensions from the file
/// header without decoding pixel data.
pub(crate) fn dimensions(
    src: &str,
    base: &str,
    resolver: &dyn ResourceResolver,
) -> Result<(u32, u32), HtmlError> {
    let loaded = load_image(src, base, resolver)?;
    let (_, width, height) = inspect_image(&loaded.bytes, loaded.expected_format)?;
    Ok((width, height))
}

fn decode(
    data: &[u8],
    expected_format: Option<ImageFormat>,
    domain: u64,
    owner: Stamp,
    rect: Rect,
    scale: f32,
    config: &HtmlConfig,
) -> Result<ImageData, HtmlError> {
    if config.resources.max_parallel_decodes == 0 {
        return Err(HtmlError::InvalidConfig(
            "max_parallel_decodes must be >= 1".into(),
        ));
    }
    let invalid = || HtmlError::ResourceLimit("unsupported or corrupt image".into());
    let (format, w, h) = inspect_image(data, expected_format)?;
    let pixels = u64::from(w) * u64::from(h);
    if !scale.is_finite() || scale <= 0. || !rect.valid() {
        return Err(HtmlError::UnsupportedPaint);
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
    let bytes = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| HtmlError::ResourceLimit("image decoded bytes overflow".into()))?;
    let scratch = usize::try_from(pixels)
        .ok()
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| HtmlError::ResourceLimit("image scratch bytes overflow".into()))?;
    let id = ResourceId {
        domain,
        digest: Sha256::digest(data).into(),
        width,
        height,
        generation: 0,
    };
    let budget = config.cache.images_mib.saturating_mul(MIB);
    let temp = config.cache.scratch_mib.saturating_mul(MIB);
    if scratch > temp || bytes > budget {
        return Err(HtmlError::ResourceLimit(format!(
            "image scratch {scratch}, decoded {bytes}"
        )));
    }
    let mut reservation = {
        let mut c = CACHE.0.lock().unwrap();
        loop {
            if let Some(found) = c.lookup(owner, &id) {
                return Ok(found);
            }
            if c.inflight.len() < config.resources.max_parallel_decodes
                && !c.inflight.contains_key(&id)
                && c.scratch.saturating_add(scratch) <= temp
            {
                break;
            }
            c = CACHE.1.wait(c).unwrap();
        }
        c.evict(budget - bytes);
        let used = c.used();
        if used.saturating_add(c.reserved).saturating_add(bytes) > budget {
            return Err(HtmlError::ResourceLimit("image cache".into()));
        }
        c.inflight.insert(id.clone(), (owner, bytes, scratch));
        c.reserved += bytes;
        c.scratch += scratch;
        c.peak = c.peak.max(used + c.reserved);
        Reservation(Some(id.clone()))
    };
    // Decode only the static first frame with the sniffed and validated format.
    let mut decoder = ImageReader::with_format(Cursor::new(data), format);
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
    // Atomically transfer the reservation. Observers never count both the
    // reservation and committed pixel allocation.
    let owner = c.release(&reservation.0.take().unwrap());
    c.resident += value.rgba.capacity();
    c.peak = c.peak.max(c.used() + c.reserved);
    c.items.push_back((owner, value.clone()));
    Ok(value)
}

fn collect_image_targets(ops: &[DrawOp]) -> Vec<(&str, Rect)> {
    let mut targets: Vec<(&str, Rect)> = Vec::new();
    let mut index: HashMap<&str, usize> = HashMap::new();
    let mut transforms: Vec<[f32; 4]> = vec![[1., 0., 0., 1.]];
    for op in ops {
        match op {
            DrawOp::PushTransform([a, b, c, d, _, _]) => {
                let &[m, n, p, q] = transforms.last().unwrap_or(&[1., 0., 0., 1.]);
                let next = [m * a + p * b, n * a + q * b, m * c + p * d, n * c + q * d];
                if next.iter().all(|v| v.is_finite()) {
                    transforms.push(next);
                } else {
                    transforms.push([m, n, p, q]);
                }
            }
            DrawOp::PopTransform => {
                if transforms.len() > 1 {
                    transforms.pop();
                }
            }
            DrawOp::Image { rect, src, .. } => {
                let w = if rect.width.is_finite() {
                    rect.width.max(0.)
                } else {
                    0.
                };
                let h = if rect.height.is_finite() {
                    rect.height.max(0.)
                } else {
                    0.
                };
                let &[a, b, c, d] = transforms.last().unwrap_or(&[1., 0., 0., 1.]);
                let tw = (a * w).abs() + (c * h).abs();
                let th = (b * w).abs() + (d * h).abs();
                let tw = if tw.is_finite() { tw } else { w };
                let th = if th.is_finite() { th } else { h };
                if let Some(&idx) = index.get(src.as_str()) {
                    let target = &mut targets[idx].1;
                    target.width = target.width.max(tw);
                    target.height = target.height.max(th);
                } else {
                    let idx = targets.len();
                    index.insert(src.as_str(), idx);
                    targets.push((
                        src.as_str(),
                        Rect {
                            width: tw,
                            height: th,
                            ..Default::default()
                        },
                    ));
                }
            }
            _ => {}
        }
    }
    targets
}

pub(crate) fn populate(
    scene: &mut SceneSnapshot,
    domain: u64,
    base: &str,
    resolver: &dyn ResourceResolver,
    config: &HtmlConfig,
) {
    let scale = scene.viewport.scale * scene.viewport.zoom;
    for (src, rect) in collect_image_targets(&scene.ops) {
        if scene.images.contains_key(src) {
            continue;
        }
        let result = load_image(src, base, resolver).and_then(|loaded| {
            decode(
                &loaded.bytes,
                loaded.expected_format,
                domain,
                scene.header.stamp,
                rect,
                scale,
                config,
            )
        });
        match result {
            Ok(image) => {
                scene.images.insert(src.to_owned(), image);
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
    use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD};
    use image::{
        Frame, Rgb, RgbImage, Rgba, RgbaImage,
        codecs::{gif::GifEncoder, webp::WebPDecoder},
    };
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

    fn next_domain() -> u64 {
        static NEXT: AtomicU64 = AtomicU64::new(100);
        NEXT.fetch_add(1, Ordering::Relaxed)
    }

    struct MapResolver {
        files: HashMap<String, Vec<u8>>,
        reads: AtomicUsize,
        enforce_limit: bool,
    }

    impl MapResolver {
        fn new(files: impl IntoIterator<Item = (impl Into<String>, Vec<u8>)>) -> Self {
            Self {
                files: files.into_iter().map(|(k, v)| (k.into(), v)).collect(),
                reads: AtomicUsize::new(0),
                enforce_limit: true,
            }
        }

        fn without_limit_check(
            files: impl IntoIterator<Item = (impl Into<String>, Vec<u8>)>,
        ) -> Self {
            Self {
                enforce_limit: false,
                ..Self::new(files)
            }
        }

        fn reads(&self) -> usize {
            self.reads.load(Ordering::Relaxed)
        }
    }

    impl ResourceResolver for MapResolver {
        fn read(&self, path: &str, limit: usize) -> Result<Vec<u8>, HtmlError> {
            self.reads.fetch_add(1, Ordering::Relaxed);
            let bytes = self.files.get(path).ok_or(HtmlError::ResourceDenied)?;
            if self.enforce_limit && bytes.len() > limit {
                return Err(HtmlError::ResourceLimit(format!(
                    "resource size {} bytes exceeds limit {limit} bytes",
                    bytes.len()
                )));
            }
            Ok(bytes.clone())
        }
    }

    fn encode_png(w: u32, h: u32, pixel: [u8; 4]) -> Vec<u8> {
        let mut bytes = Cursor::new(Vec::new());
        RgbaImage::from_pixel(w, h, Rgba(pixel))
            .write_to(&mut bytes, ImageFormat::Png)
            .unwrap();
        bytes.into_inner()
    }

    fn encode_jpeg(w: u32, h: u32, pixel: [u8; 3]) -> Vec<u8> {
        let mut bytes = Cursor::new(Vec::new());
        RgbImage::from_pixel(w, h, Rgb(pixel))
            .write_to(&mut bytes, ImageFormat::Jpeg)
            .unwrap();
        bytes.into_inner()
    }

    fn encode_webp(w: u32, h: u32, pixel: [u8; 4]) -> Vec<u8> {
        let mut bytes = Cursor::new(Vec::new());
        RgbaImage::from_pixel(w, h, Rgba(pixel))
            .write_to(&mut bytes, ImageFormat::WebP)
            .unwrap();
        bytes.into_inner()
    }

    fn encode_gif(w: u32, h: u32, pixel: [u8; 4]) -> Vec<u8> {
        let mut bytes = Cursor::new(Vec::new());
        RgbaImage::from_pixel(w, h, Rgba(pixel))
            .write_to(&mut bytes, ImageFormat::Gif)
            .unwrap();
        bytes.into_inner()
    }

    fn encode_animated_gif(w: u32, h: u32, first: [u8; 4], second: [u8; 4]) -> Vec<u8> {
        let mut bytes = Vec::new();
        {
            let mut encoder = GifEncoder::new(&mut bytes);
            encoder
                .encode_frame(Frame::new(RgbaImage::from_pixel(w, h, Rgba(first))))
                .unwrap();
            encoder
                .encode_frame(Frame::new(RgbaImage::from_pixel(w, h, Rgba(second))))
                .unwrap();
        }
        bytes
    }

    fn encode_animated_webp(w: u32, h: u32, first: RgbaImage, second: RgbaImage) -> Vec<u8> {
        fn vp8l_chunk(img: &RgbaImage) -> Vec<u8> {
            let mut out = Cursor::new(Vec::new());
            img.write_to(&mut out, ImageFormat::WebP).unwrap();
            let raw = out.into_inner();
            assert_eq!(&raw[0..4], b"RIFF");
            assert_eq!(&raw[8..12], b"WEBP");
            assert_eq!(&raw[12..16], b"VP8L");
            raw[12..].to_vec()
        }

        fn push_le24(buf: &mut Vec<u8>, value: u32) {
            buf.push((value & 0xff) as u8);
            buf.push(((value >> 8) & 0xff) as u8);
            buf.push(((value >> 16) & 0xff) as u8);
        }

        fn push_chunk(buf: &mut Vec<u8>, fourcc: &[u8; 4], payload: &[u8]) {
            buf.extend_from_slice(fourcc);
            buf.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            buf.extend_from_slice(payload);
            if !payload.len().is_multiple_of(2) {
                buf.push(0);
            }
        }

        fn anmf_payload(w: u32, h: u32, vp8l: &[u8]) -> Vec<u8> {
            let mut payload = Vec::with_capacity(16 + vp8l.len());
            push_le24(&mut payload, 0);
            push_le24(&mut payload, 0);
            push_le24(&mut payload, w - 1);
            push_le24(&mut payload, h - 1);
            push_le24(&mut payload, 100);
            payload.push(0b0000_0010);
            payload.extend_from_slice(vp8l);
            assert!(payload.len() >= 32);
            payload
        }

        let mut chunks = Vec::new();
        let mut vp8x = Vec::with_capacity(10);
        vp8x.push(0b0001_0010); // alpha + animation
        vp8x.extend_from_slice(&[0, 0, 0]);
        push_le24(&mut vp8x, w - 1);
        push_le24(&mut vp8x, h - 1);
        push_chunk(&mut chunks, b"VP8X", &vp8x);
        push_chunk(&mut chunks, b"ANIM", &[0, 0, 0, 0, 0, 0]);
        push_chunk(
            &mut chunks,
            b"ANMF",
            &anmf_payload(w, h, &vp8l_chunk(&first)),
        );
        push_chunk(
            &mut chunks,
            b"ANMF",
            &anmf_payload(w, h, &vp8l_chunk(&second)),
        );

        let mut out = Vec::with_capacity(12 + chunks.len());
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&((4 + chunks.len()) as u32).to_le_bytes());
        out.extend_from_slice(b"WEBP");
        out.extend_from_slice(&chunks);
        out
    }

    fn gif_header_only(w: u16, h: u16) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(15);
        bytes.extend_from_slice(b"GIF89a");
        bytes.extend_from_slice(&w.to_le_bytes());
        bytes.extend_from_slice(&h.to_le_bytes());
        // Only the logical screen descriptor, no palette or frames.
        bytes.extend_from_slice(&[0, 0, 0]);
        bytes
    }

    fn data_uri(mime: &str, bytes: &[u8]) -> String {
        format!("data:{mime};base64,{}", STANDARD.encode(bytes))
    }

    fn image_op(src: impl Into<String>, width: f32, height: f32) -> DrawOp {
        DrawOp::Image {
            rect: Rect {
                x: 0.,
                y: 0.,
                width,
                height,
            },
            radii: [0.; 4],
            object_fit: ImageFit::Fill,
            object_position: [0.5, 0.5],
            opacity: 1.,
            src: src.into(),
            alt: String::new(),
        }
    }

    fn scene_with_ops(ops: Vec<DrawOp>, scale: f32, zoom: f32) -> SceneSnapshot {
        SceneSnapshot {
            viewport: Viewport {
                scale,
                zoom,
                ..Viewport::default()
            },
            ops,
            ..SceneSnapshot::default()
        }
    }

    #[test]
    fn shared_variants_are_scoped() {
        let mut bytes = Cursor::new(Vec::new());
        RgbaImage::new(5, 2)
            .write_to(&mut bytes, ImageFormat::Png)
            .unwrap();
        let get = |domain| {
            decode(
                bytes.get_ref(),
                None,
                domain,
                Stamp::default(),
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

    #[test]
    fn image_pool_counts_external_references_and_evictable_capacity() {
        let stamp = Stamp {
            session: 4,
            tab: 3,
            generation: 41,
            ..Default::default()
        };
        let image = ImageData {
            id: ResourceId {
                domain: 4,
                digest: [1; 32],
                width: 2,
                height: 2,
                generation: 0,
            },
            rgba: Arc::new(Vec::with_capacity(64)),
        };
        let bytes = image.rgba.capacity();
        let mut cache = Cache {
            items: VecDeque::from([(stamp, image.clone())]),
            resident: bytes,
            reserved: 8,
            peak: bytes + 8,
            ..Default::default()
        };
        let mut scene = SceneSnapshot::default();
        scene.header.stamp = stamp;
        scene.images.insert("a.png".into(), image.clone());
        scene.images.insert("b.png".into(), image);
        let mut rows = Vec::new();
        crate::budget::image_usage(&scene, &mut rows);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].bytes, bytes as u64);
        assert_eq!(rows[0].stamp, stamp);
        let metrics = cache.pool();
        assert_eq!(metrics.active_refs, 2);
        assert_eq!(metrics.used_bytes, bytes as u64);
        assert_eq!(metrics.reserved_bytes, 8);
        assert_eq!(metrics.evictable_bytes, 0);
        cache.evict(0);
        assert_eq!(cache.used(), bytes);
        drop(scene);
        assert_eq!(cache.pool().evictable_bytes, bytes as u64);
        cache.evict(0);
        assert_eq!(cache.pool().used_bytes, 0);
        assert_eq!(cache.pool().peak_bytes, (bytes + 8) as u64);
    }

    #[test]
    fn close_drops_last_pixels_after_the_ui_releases_its_frame() {
        let frame = ImageData {
            id: ResourceId {
                domain: 17,
                digest: [2; 32],
                width: 32,
                height: 32,
                generation: 0,
            },
            rgba: Arc::new(vec![0; 32 * 32 * 4]),
        };
        let bytes = frame.rgba.capacity();
        let id = frame.id.clone();
        let pixels = Arc::downgrade(&frame.rgba);
        let mut cache = Cache {
            items: VecDeque::from([(Stamp::default(), frame.clone())]),
            resident: bytes,
            ..Default::default()
        };

        // Worker release arrives before GPUI retires the mouse handlers
        // that reference the last frame. The bytes are still in use.
        cache.trim();
        assert_eq!(cache.pool().active_refs, 1);
        assert_eq!(cache.pool().used_bytes, bytes as u64);
        assert_eq!(cache.pool().evictable_bytes, 0);
        cache.evict(0);
        assert_eq!(cache.used(), bytes);

        let other = Stamp {
            session: 2,
            ..Default::default()
        };
        let reused = cache.lookup(other, &id).expect("same-domain reuse");
        assert!(Arc::ptr_eq(&reused.rgba, &frame.rgba));
        assert_eq!(cache.used(), bytes);
        assert_eq!(cache.pool().active_refs, 2);
        drop(frame);
        cache.trim();
        drop(reused);
        // Reclamation is synchronous with the final owner dropping its Arc.
        // No status read, cache trim, new decode or frame is required.
        assert!(pixels.upgrade().is_none());
        assert_eq!(cache.pool().used_bytes, 0);
        assert_eq!(cache.pool().active_refs, 0);
        assert!(cache.lookup(other, &id).is_none());
    }

    #[test]
    fn decodes_png_jpeg_webp_gif_files_and_data_uris() {
        let png = encode_png(4, 3, [12, 34, 56, 255]);
        let jpeg = encode_jpeg(6, 4, [240, 20, 10]);
        let webp = encode_webp(5, 4, [15, 200, 90, 255]);
        let gif = encode_gif(3, 5, [70, 80, 220, 255]);

        let resolver = MapResolver::new([
            ("sub/a.png", png.clone()),
            ("sub/b.jpg", jpeg.clone()),
            ("sub/c.webp", webp.clone()),
            ("sub/d.gif", gif.clone()),
        ]);

        let mut file_scene = scene_with_ops(
            vec![
                image_op("a.png", 4., 3.),
                image_op("b.jpg", 6., 4.),
                image_op("c.webp", 5., 4.),
                image_op("d.gif", 3., 5.),
            ],
            1.,
            1.,
        );
        populate(
            &mut file_scene,
            next_domain(),
            "sub",
            &resolver,
            &HtmlConfig::default(),
        );
        assert!(file_scene.diagnostics.is_empty());
        assert_eq!(file_scene.images.len(), 4);
        assert_eq!(resolver.reads(), 4);
        assert_eq!(
            &file_scene.images["a.png"].rgba[..4],
            [12, 34, 56, 255].as_slice()
        );
        assert!(file_scene.images["b.jpg"].rgba[0] > 200);
        assert!(file_scene.images["b.jpg"].rgba[1] < 50);
        assert_eq!(
            &file_scene.images["c.webp"].rgba[..4],
            [15, 200, 90, 255].as_slice()
        );
        assert_eq!(
            &file_scene.images["d.gif"].rgba[..4],
            [70, 80, 220, 255].as_slice()
        );

        let wrapped_png_b64 = STANDARD.encode(&png);
        let split = wrapped_png_b64.len() / 2;
        let wrapped_png_uri = format!(
            " DATA:IMAGE/PNG;BASE64,\n  {} \r\n\t{} ",
            &wrapped_png_b64[..split],
            &wrapped_png_b64[split..]
        );
        let unpadded_webp_uri = format!("data:image/webp;base64,{}", STANDARD_NO_PAD.encode(&webp));
        let jpeg_uri = data_uri("image/jpeg", &jpeg);
        let gif_uri = data_uri("image/gif", &gif);

        let deny_resolver = MapResolver::new(std::iter::empty::<(&str, Vec<u8>)>());
        let mut uri_scene = scene_with_ops(
            vec![
                image_op(wrapped_png_uri.clone(), 4., 3.),
                image_op(jpeg_uri.clone(), 6., 4.),
                image_op(unpadded_webp_uri.clone(), 5., 4.),
                image_op(gif_uri.clone(), 3., 5.),
            ],
            1.,
            1.,
        );
        populate(
            &mut uri_scene,
            next_domain(),
            "sub",
            &deny_resolver,
            &HtmlConfig::default(),
        );
        assert!(uri_scene.diagnostics.is_empty());
        assert_eq!(uri_scene.images.len(), 4);
        assert_eq!(deny_resolver.reads(), 0);
        assert_eq!(
            &uri_scene.images[&wrapped_png_uri].rgba[..4],
            [12, 34, 56, 255].as_slice()
        );
        assert!(uri_scene.images[&jpeg_uri].rgba[0] > 200);
        assert!(uri_scene.images[&jpeg_uri].rgba[1] < 50);
        assert_eq!(
            &uri_scene.images[&unpadded_webp_uri].rgba[..4],
            [15, 200, 90, 255].as_slice()
        );
        assert_eq!(
            &uri_scene.images[&gif_uri].rgba[..4],
            [70, 80, 220, 255].as_slice()
        );
    }

    #[test]
    fn rejects_disallowed_schemes_mimes_and_formats() {
        let png = encode_png(2, 2, [1, 2, 3, 255]);
        let png_b64 = STANDARD.encode(&png);
        let bmp = b"BM\x36\x00\x00\x00\x00\x00\x00\x00\x36\x00\x00\x00\x28\x00\x00\x00".to_vec();
        let resolver = MapResolver::new([("photo.bmp", bmp.clone())]);

        let denied_srcs = [
            "".to_owned(),
            "   ".to_owned(),
            "/etc/passwd".to_owned(),
            r"\server\share\a.png".to_owned(),
            r"C:\a.png".to_owned(),
            "http://example.com/a.png".to_owned(),
            "https://example.com/a.png".to_owned(),
            "file:///C:/a.png".to_owned(),
            "javascript:alert(1)".to_owned(),
            "blob:https://example.com/1".to_owned(),
            "data:".to_owned(),
            "data:image/png;base64".to_owned(),
            format!("data:image/png,{png_b64}"),
            format!("data:image/png;charset=utf-8;base64,{png_b64}"),
            format!("data:image/svg+xml;base64,{}", STANDARD.encode(b"<svg/>")),
            format!("data:image/bmp;base64,{}", STANDARD.encode(&bmp)),
            format!("data:image/x-icon;base64,{png_b64}"),
            format!("data:image/jpg;base64,{png_b64}"),
            format!("data:text/html;base64,{}", STANDARD.encode(b"<h1>x</h1>")),
            format!("\0data:image/png;base64,{png_b64}"),
        ];

        for src in &denied_srcs {
            assert_eq!(
                dimensions(src, "", &resolver),
                Err(HtmlError::ResourceDenied),
                "expected ResourceDenied for {src:?}"
            );
        }

        // Non-whitelisted binary format from local file must be rejected.
        assert!(matches!(
            dimensions("photo.bmp", "", &resolver),
            Err(HtmlError::ResourceLimit(_))
        ));

        let ops = denied_srcs
            .iter()
            .cloned()
            .chain(std::iter::once("photo.bmp".to_owned()))
            .map(|src| image_op(src, 16., 16.))
            .collect();
        let mut scene = scene_with_ops(ops, 1., 1.);
        populate(
            &mut scene,
            next_domain(),
            "",
            &resolver,
            &HtmlConfig::default(),
        );
        assert!(scene.images.is_empty());
        assert!(!scene.diagnostics.is_empty());
    }

    #[test]
    fn rejects_mismatched_declared_and_sniffed_format() {
        let png = encode_png(4, 4, [10, 20, 30, 255]);
        let jpeg = encode_jpeg(4, 4, [10, 20, 30]);
        let webp = encode_webp(4, 4, [10, 20, 30, 255]);
        let gif = encode_gif(4, 4, [10, 20, 30, 255]);
        let resolver = MapResolver::new(std::iter::empty::<(&str, Vec<u8>)>());

        let mismatched = [
            data_uri("image/png", &jpeg),
            data_uri("image/jpeg", &png),
            data_uri("image/webp", &gif),
            data_uri("image/gif", &webp),
            data_uri("image/png", b"not-an-image"),
            "data:image/png;base64,".to_owned(),
            "data:image/png;base64,!!!invalid!!!".to_owned(),
        ];

        for src in &mismatched {
            assert!(
                matches!(
                    dimensions(src, "", &resolver),
                    Err(HtmlError::ResourceLimit(_))
                ),
                "expected ResourceLimit for mismatched/corrupt {src:?}"
            );
        }

        let ops = mismatched
            .iter()
            .cloned()
            .map(|src| image_op(src, 8., 8.))
            .collect();
        let mut scene = scene_with_ops(ops, 1., 1.);
        populate(
            &mut scene,
            next_domain(),
            "",
            &resolver,
            &HtmlConfig::default(),
        );
        assert!(scene.images.is_empty());
        assert!(!scene.diagnostics.is_empty());
    }

    #[test]
    fn enforces_pre_decode_byte_pixel_and_scratch_limits() {
        // Exact boundary checks on bounded base64 decoder.
        assert_eq!(decode_base64_bounded("AAA=", 2).unwrap().len(), 2);
        assert_eq!(decode_base64_bounded("AAA", 2).unwrap().len(), 2);
        assert!(matches!(
            decode_base64_bounded("AAAA", 2),
            Err(HtmlError::ResourceLimit(_))
        ));
        assert!(matches!(
            decode_base64_bounded("AAAAAA==", 3),
            Err(HtmlError::ResourceLimit(_))
        ));

        // Oversized data URI (> MAX_RESOURCE) rejected before decoding.
        let resolver = MapResolver::new(std::iter::empty::<(&str, Vec<u8>)>());
        let over_limit_uri = format!(
            "data:image/png;base64,{}",
            "A".repeat(MAX_RESOURCE.div_ceil(3) * 4 + 4)
        );
        assert!(matches!(
            dimensions(&over_limit_uri, "", &resolver),
            Err(HtmlError::ResourceLimit(_))
        ));

        // Custom resolver returning > MAX_RESOURCE bytes is still rejected.
        let leaky_resolver =
            MapResolver::without_limit_check([("huge.png", vec![0u8; MAX_RESOURCE + 1])]);
        assert!(matches!(
            dimensions("huge.png", "", &leaky_resolver),
            Err(HtmlError::ResourceLimit(_))
        ));

        // > 16 MP pixel count in header rejected before decoding pixels.
        let giant_gif = gif_header_only(5000, 5000);
        let giant_resolver = MapResolver::new([("giant.gif", giant_gif)]);
        let err = dimensions("giant.gif", "", &giant_resolver).unwrap_err();
        assert!(
            matches!(&err, HtmlError::ResourceLimit(msg) if msg.contains("25000000")),
            "unexpected error: {err:?}"
        );
        let mut giant_scene = scene_with_ops(vec![image_op("giant.gif", 64., 64.)], 1., 1.);
        populate(
            &mut giant_scene,
            next_domain(),
            "",
            &giant_resolver,
            &HtmlConfig::default(),
        );
        assert!(giant_scene.images.is_empty());
        assert!(
            giant_scene
                .diagnostics
                .iter()
                .any(|d| d.contains("25000000"))
        );

        // Scratch budget enforced before decoding.
        let big_png = encode_png(600, 600, [10, 20, 30, 255]); // 1.44 MB scratch
        let mut tight = HtmlConfig::default();
        tight.cache.scratch_mib = 1; // 1 MiB scratch limit
        assert!(matches!(
            decode(
                &big_png,
                None,
                next_domain(),
                Stamp::default(),
                Rect {
                    width: 64.,
                    height: 64.,
                    ..Default::default()
                },
                1.,
                &tight,
            ),
            Err(HtmlError::ResourceLimit(_))
        ));
    }

    #[test]
    fn animated_gif_and_webp_decode_only_first_frame() {
        let anim_gif = encode_animated_gif(4, 4, [255, 0, 0, 255], [0, 0, 255, 255]);

        let mut first_webp = RgbaImage::new(8, 8);
        let mut second_webp = RgbaImage::new(8, 8);
        for y in 0..8 {
            for x in 0..8 {
                let delta = (x * 7 + y * 5) as u8;
                first_webp.put_pixel(x, y, Rgba([0, 255 - delta, delta, 255]));
                second_webp.put_pixel(x, y, Rgba([delta, 0, 255 - delta, 255]));
            }
        }
        let anim_webp = encode_animated_webp(8, 8, first_webp, second_webp);
        assert!(
            WebPDecoder::new(Cursor::new(&anim_webp))
                .unwrap()
                .has_animation()
        );

        let resolver = MapResolver::new([
            ("anim.gif", anim_gif.clone()),
            ("anim.webp", anim_webp.clone()),
        ]);
        let gif_uri = data_uri("image/gif", &anim_gif);
        let webp_uri = data_uri("image/webp", &anim_webp);

        let mut scene = scene_with_ops(
            vec![
                image_op("anim.gif", 4., 4.),
                image_op("anim.webp", 8., 8.),
                image_op(gif_uri.clone(), 4., 4.),
                image_op(webp_uri.clone(), 8., 8.),
            ],
            1.,
            1.,
        );
        populate(
            &mut scene,
            next_domain(),
            "",
            &resolver,
            &HtmlConfig::default(),
        );
        assert!(scene.diagnostics.is_empty());

        for key in ["anim.gif", gif_uri.as_str()] {
            let img = &scene.images[key];
            assert_eq!((img.id.width, img.id.height), (4, 4));
            assert_eq!(&img.rgba[..4], [255, 0, 0, 255].as_slice());
        }
        for key in ["anim.webp", webp_uri.as_str()] {
            let img = &scene.images[key];
            assert_eq!((img.id.width, img.id.height), (8, 8));
            assert_eq!(&img.rgba[..4], [0, 255, 0, 255].as_slice());
        }
    }

    #[test]
    fn same_src_uses_page_max_target_and_loads_once() {
        let hero = encode_png(400, 200, [40, 120, 200, 255]);
        let square = encode_png(400, 400, [200, 120, 40, 255]);
        let resolver = MapResolver::new([("hero.png", hero), ("square.png", square)]);

        // Thumbnail appears before large hero; mixed wide + tall uses for square;
        // transformed image scales target up.
        let mut scene = scene_with_ops(
            vec![
                image_op("hero.png", 40., 20.),
                image_op("hero.png", 320., 160.),
                image_op("hero.png", 80., 40.),
                image_op("square.png", 240., 40.),
                image_op("square.png", 40., 300.),
            ],
            1.,
            1.,
        );
        populate(
            &mut scene,
            next_domain(),
            "",
            &resolver,
            &HtmlConfig::default(),
        );
        assert!(scene.diagnostics.is_empty());
        assert_eq!(resolver.reads(), 2);
        assert_eq!(scene.images["hero.png"].id.width, 320);
        assert_eq!(scene.images["hero.png"].id.height, 160);
        // 300 rounds up to next multiple of 32 -> 320.
        assert_eq!(scene.images["square.png"].id.width, 320);
        assert_eq!(scene.images["square.png"].id.height, 320);

        // Scaled viewport and PushTransform both raise target variant dimensions.
        let mut scaled_scene = scene_with_ops(
            vec![
                DrawOp::PushTransform([2., 0., 0., 2., 0., 0.]),
                image_op("hero.png", 100., 50.),
                DrawOp::PopTransform,
            ],
            1.,
            1.,
        );
        populate(
            &mut scaled_scene,
            next_domain(),
            "",
            &resolver,
            &HtmlConfig::default(),
        );
        assert_eq!(scaled_scene.images["hero.png"].id.width, 224);
        assert_eq!(scaled_scene.images["hero.png"].id.height, 112);

        // Pre-populated scene.images entries are left untouched.
        let existing = scaled_scene.images["hero.png"].clone();
        let deny = MapResolver::new(std::iter::empty::<(&str, Vec<u8>)>());
        let mut preset_scene = scene_with_ops(vec![image_op("synthetic:1", 50., 50.)], 1., 1.);
        preset_scene.images.insert("synthetic:1".into(), existing);
        populate(
            &mut preset_scene,
            next_domain(),
            "",
            &deny,
            &HtmlConfig::default(),
        );
        assert!(preset_scene.diagnostics.is_empty());
        assert_eq!(deny.reads(), 0);
    }

    #[test]
    fn dimensions_reads_headers_without_decoding_pixels() {
        let png = encode_png(120, 80, [1, 2, 3, 255]);
        let jpeg = encode_jpeg(64, 48, [10, 20, 30]);
        let webp = encode_webp(96, 32, [4, 5, 6, 255]);
        let gif = encode_gif(33, 27, [7, 8, 9, 255]);

        // Corrupt PNG IDAT payload while keeping IHDR intact.
        let mut corrupt_png = png.clone();
        let idat_pos = corrupt_png
            .windows(4)
            .position(|w| w == b"IDAT")
            .expect("IDAT chunk");
        corrupt_png.truncate(idat_pos + 6);
        if let Some(last) = corrupt_png.last_mut() {
            *last ^= 0xff;
        }

        // GIF header without any frame pixel data.
        let header_only_gif = gif_header_only(120, 80);

        let resolver = MapResolver::new([
            ("dir/a.png", png.clone()),
            ("dir/b.jpg", jpeg.clone()),
            ("dir/c.webp", webp.clone()),
            ("dir/d.gif", gif.clone()),
            ("dir/corrupt.png", corrupt_png.clone()),
            ("dir/header.gif", header_only_gif.clone()),
        ]);

        assert_eq!(dimensions("a.png", "dir", &resolver), Ok((120, 80)));
        assert_eq!(dimensions("b.jpg", "dir", &resolver), Ok((64, 48)));
        assert_eq!(dimensions("c.webp", "dir", &resolver), Ok((96, 32)));
        assert_eq!(dimensions("d.gif", "dir", &resolver), Ok((33, 27)));
        assert_eq!(
            dimensions(&data_uri("image/png", &png), "dir", &resolver),
            Ok((120, 80))
        );
        assert_eq!(
            dimensions(&data_uri("image/jpeg", &jpeg), "dir", &resolver),
            Ok((64, 48))
        );
        assert_eq!(
            dimensions(&data_uri("image/webp", &webp), "dir", &resolver),
            Ok((96, 32))
        );
        assert_eq!(
            dimensions(&data_uri("image/gif", &gif), "dir", &resolver),
            Ok((33, 27))
        );

        // Header-only reads succeed even when pixel data is missing/corrupt,
        // whereas full pixel decode fails.
        assert_eq!(dimensions("corrupt.png", "dir", &resolver), Ok((120, 80)));
        assert_eq!(dimensions("header.gif", "dir", &resolver), Ok((120, 80)));
        assert!(matches!(
            decode(
                &corrupt_png,
                None,
                next_domain(),
                Stamp::default(),
                Rect {
                    width: 120.,
                    height: 80.,
                    ..Default::default()
                },
                1.,
                &HtmlConfig::default(),
            ),
            Err(HtmlError::ResourceLimit(_))
        ));
        assert!(matches!(
            decode(
                &header_only_gif,
                None,
                next_domain(),
                Stamp::default(),
                Rect {
                    width: 120.,
                    height: 80.,
                    ..Default::default()
                },
                1.,
                &HtmlConfig::default(),
            ),
            Err(HtmlError::ResourceLimit(_))
        ));
    }
}
