use gpui_html_protocol::{
    HtmlError, HtmlPoolMetrics, HtmlResource, HtmlResourceUsage, SceneHeader, SceneSnapshot,
};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, LazyLock, Mutex, Weak},
};

#[derive(Default)]
struct Registry {
    sources: HashMap<(u64, [u8; 32]), Weak<str>>,
    scenes: HashMap<u64, (SceneHeader, usize)>,
    pending: HashMap<SceneHeader, usize>,
    source_peak: usize,
    scene_peak: usize,
    under_pressure: bool,
}
static GLOBAL: LazyLock<Mutex<Registry>> = LazyLock::new(Default::default);

pub fn source(
    domain: u64,
    text: Arc<str>,
    budget: usize,
) -> Result<(Arc<str>, [u8; 32]), HtmlError> {
    let key = (domain, Sha256::digest(text.as_bytes()).into());
    let mut g = GLOBAL.lock().unwrap();
    g.sources.retain(|_, v| v.strong_count() != 0);
    if let Some(existing) = g.sources.get(&key).and_then(Weak::upgrade) {
        return Ok((existing, key.1));
    }
    let total = text.len()
        + g.sources
            .values()
            .filter_map(Weak::upgrade)
            .map(|s| s.len())
            .sum::<usize>();
    if total > budget {
        return Err(HtmlError::ResourceLimit(format!(
            "source bytes {total} > {budget}"
        )));
    }
    g.sources.insert(key, Arc::downgrade(&text));
    g.source_peak = g.source_peak.max(total);
    Ok((text, key.1))
}
impl Registry {
    fn scene_pool(&self) -> HtmlPoolMetrics {
        HtmlPoolMetrics {
            reserved_bytes: self.pending.values().sum::<usize>() as u64,
            used_bytes: self.scenes.values().map(|(_, n)| *n).sum::<usize>() as u64,
            peak_bytes: self.scene_peak as u64,
            // Neither a published scene nor the next requested frame is a
            // disposable cache entry. Only supersession retires it.
            evictable_bytes: 0,
            active_refs: self.scenes.len(),
        }
    }
    fn update_pressure(&mut self, limit: usize) -> bool {
        let pool = self.scene_pool();
        let charge = (pool.used_bytes + pool.reserved_bytes) as usize;
        self.scene_peak = self.scene_peak.max(charge);
        if charge > limit {
            self.under_pressure = true;
        } else if charge <= limit / 5 * 4 {
            self.under_pressure = false;
        }
        self.under_pressure
    }
}

/// A pending frame owns its charge while queued and throughout validation on
/// the UI thread. Replacing a queued frame or rejecting a stale reply drops it.
pub(crate) struct PendingScene {
    header: SceneHeader,
    limit: usize,
    committed: bool,
}
impl PendingScene {
    pub fn new(scene: &SceneSnapshot, limit: usize) -> Self {
        let mut g = GLOBAL.lock().unwrap();
        g.pending.insert(scene.header, scene.estimated_bytes);
        g.update_pressure(limit);
        Self {
            header: scene.header,
            limit,
            committed: false,
        }
    }

    pub fn publish(mut self) -> bool {
        let mut g = GLOBAL.lock().unwrap();
        let bytes = g
            .pending
            .remove(&self.header)
            .expect("pending scene charge");
        g.scenes
            .insert(self.header.stamp.session, (self.header, bytes));
        self.committed = true;
        g.update_pressure(self.limit)
    }
}
impl Drop for PendingScene {
    fn drop(&mut self) {
        if !self.committed {
            let mut g = GLOBAL.lock().unwrap();
            g.pending.remove(&self.header);
            g.update_pressure(self.limit);
        }
    }
}

pub fn clear_scene(session: u64, limit: usize) {
    let mut g = GLOBAL.lock().unwrap();
    g.scenes.remove(&session);
    g.update_pressure(limit);
}

pub fn scene_usage(session: u64, rows: &mut Vec<HtmlResourceUsage>) {
    let g = GLOBAL.lock().unwrap();
    let mut push = |header: SceneHeader, bytes, reserved| {
        rows.push(HtmlResourceUsage {
            stamp: header.stamp,
            resource: HtmlResource::Scene {
                sequence: header.sequence,
            },
            bytes: bytes as u64,
            reserved,
            evictable: false,
        });
    };
    if let Some(&(header, bytes)) = g.scenes.get(&session) {
        push(header, bytes, false);
    }
    for (&header, &bytes) in &g.pending {
        if header.stamp.session == session {
            push(header, bytes, true);
        }
    }
}

pub fn image_usage(scene: &SceneSnapshot, rows: &mut Vec<HtmlResourceUsage>) {
    let mut seen = HashSet::new();
    for value in scene.images.values() {
        if seen.insert(&value.id) {
            rows.push(HtmlResourceUsage {
                stamp: scene.header.stamp,
                resource: HtmlResource::Decoded(value.id.clone()),
                bytes: value.rgba.capacity() as u64,
                reserved: false,
                evictable: false,
            });
        }
    }
}

pub fn pools() -> (HtmlPoolMetrics, HtmlPoolMetrics) {
    let g = GLOBAL.lock().unwrap();
    (
        HtmlPoolMetrics {
            used_bytes: g
                .sources
                .values()
                .filter_map(Weak::upgrade)
                .map(|s| s.len() as u64)
                .sum(),
            peak_bytes: g.source_peak as u64,
            active_refs: g.sources.values().map(Weak::strong_count).sum(),
            ..Default::default()
        },
        g.scene_pool(),
    )
}

#[test]
fn same_content_is_shared_only_inside_its_domain() {
    let (a, _) = source(123, "hello".into(), usize::MAX).unwrap();
    let (b, _) = source(123, "hello".into(), usize::MAX).unwrap();
    let (c, _) = source(456, "hello".into(), usize::MAX).unwrap();
    assert!(Arc::ptr_eq(&a, &b));
    assert!(!Arc::ptr_eq(&a, &c));
}

#[test]
fn pending_charges_follow_publish_replacement_and_close() {
    const OWNER: u64 = 0xaff0_1010;
    let stamp = gpui_html_protocol::Stamp {
        session: OWNER,
        tab: 9,
        generation: 123,
        ..Default::default()
    };
    let frame = |sequence, estimated_bytes| SceneSnapshot {
        header: SceneHeader {
            stamp,
            sequence,
            ..Default::default()
        },
        estimated_bytes,
        ..Default::default()
    };
    let usage = || {
        let mut rows = Vec::new();
        scene_usage(OWNER, &mut rows);
        rows
    };
    let pending = PendingScene::new(&frame(1, 100), usize::MAX);
    assert_eq!(usage()[0].stamp, stamp);
    assert!(usage()[0].reserved);
    assert!(pools().1.reserved_bytes >= 100);
    pending.publish();
    assert!(!usage()[0].reserved);
    let stale = PendingScene::new(&frame(2, 200), usize::MAX);
    assert_eq!(usage().len(), 2);
    drop(stale);
    assert_eq!(usage().len(), 1);
    PendingScene::new(&frame(3, 10), usize::MAX).publish();
    assert_eq!(usage().len(), 1);
    assert_eq!(usage()[0].resource, HtmlResource::Scene { sequence: 3 });
    assert_eq!(usage()[0].bytes, 10);
    clear_scene(OWNER, usize::MAX);
    assert!(usage().is_empty());
}

#[test]
fn pressure_counts_the_next_frame_and_keeps_hysteresis() {
    let mut registry = Registry::default();
    let h = SceneHeader::default();
    registry.scenes.insert(1, (h, 90));
    registry.pending.insert(h, 11);
    assert!(registry.update_pressure(100));
    registry.pending.clear();
    assert!(registry.update_pressure(100));
    registry.scenes.insert(1, (h, 80));
    assert!(!registry.update_pressure(100));
    let pool = registry.scene_pool();
    assert_eq!(pool.peak_bytes, 101);
    assert_eq!(pool.used_bytes, 80);
    assert_eq!(pool.reserved_bytes, 0);
}
