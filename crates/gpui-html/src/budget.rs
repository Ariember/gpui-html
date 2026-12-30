use gpui_html_protocol::{HtmlError, HtmlPoolMetrics, Stamp};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::{Arc, LazyLock, Mutex, Weak},
};

#[derive(Default)]
struct Registry {
    sources: HashMap<(u64, [u8; 32]), Weak<str>>,
    scenes: HashMap<Stamp, usize>,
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
pub fn replace_scene(session: u64, next: Option<(Stamp, usize)>, limit: usize) -> bool {
    let mut g = GLOBAL.lock().unwrap();
    g.scenes.retain(|s, _| s.session != session);
    if let Some((stamp, size)) = next {
        g.scenes.insert(stamp, size);
    }
    let used = g.scenes.values().sum::<usize>();
    g.scene_peak = g.scene_peak.max(used);
    if used > limit {
        g.under_pressure = true;
    } else if used <= limit / 5 * 4 {
        g.under_pressure = false;
    }
    g.under_pressure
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
        HtmlPoolMetrics {
            used_bytes: g.scenes.values().sum::<usize>() as u64,
            peak_bytes: g.scene_peak as u64,
            active_refs: g.scenes.len(),
            ..Default::default()
        },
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
