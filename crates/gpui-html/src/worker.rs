//! The worker owns the documents from creation to destruction. The UI only
//! replaces a description of what should still be alive, never a document.
use crate::{ResourceResolver, images};
use gpui_html_engine::Document;
use gpui_html_protocol::{ipc::ScriptEvent, *};
use std::{
    collections::{HashMap, VecDeque},
    ops::Range,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{Arc, Condvar, Mutex},
    time::Instant,
};

#[derive(Clone)]
pub(crate) struct Request {
    pub stamp: Stamp,
    pub view: Viewport,
    pub theme: HtmlTheme,
    pub html: Arc<str>,
    pub base: String,
    pub script: bool,
    pub jump: Option<Jump>,
    pub epoch: u64,
}
#[derive(Clone)]
pub(crate) enum Jump {
    Scroll(NodeKey, f32, f32),
    Find(String, usize),
    Anchor(String),
    Restore(String, f32, f32),
}

#[derive(Default, Clone)]
pub(crate) struct Desired {
    pub current: Option<Request>,
    pub retain: HashMap<TabId, u64>,
    pub config: HtmlConfig,
}
#[derive(Default)]
struct Inbox {
    state: Desired,
    dirty: bool,
    stop: bool,
    release: Vec<Stamp>,
    events: VecDeque<(Stamp, ScriptEvent)>,
}
#[derive(Default)]
pub(crate) struct Counters {
    pub docs: usize,
    pub scripts: usize,
    pub starts: u64,
    pub layouts: u64,
    pub dropped: u64,
    pub unsaved: bool,
}
pub(crate) struct Reply {
    pub stamp: Stamp,
    pub epoch: u64,
    pub scene: Result<SceneSnapshot, HtmlError>,
    pub found: Option<Range<usize>>,
}
#[derive(Default)]
pub(crate) struct Outbox {
    pub scene: Option<Reply>,
    pub released: Vec<Stamp>,
    pub counters: Counters,
}
#[derive(Default)]
struct Shared {
    inbox: Mutex<Inbox>,
    wake: Condvar,
    out: Mutex<Outbox>,
}
pub(crate) struct Worker(Arc<Shared>);

impl Worker {
    pub fn start(
        resolver: Arc<dyn ResourceResolver>,
        domain: u64,
    ) -> Result<(Self, async_channel::Receiver<()>), HtmlError> {
        let (tx, rx) = async_channel::bounded(1);
        let shared = Arc::new(Shared::default());
        let state = shared.clone();
        std::thread::Builder::new()
            .name("html-document".into())
            .stack_size(8 * 1024 * 1024)
            .spawn(move || run(state, tx, resolver, domain))
            .map_err(|_| HtmlError::WorkerClosed)?;
        Ok((Self(shared), rx))
    }
    pub fn update(&self, mut state: Desired, release: Option<Stamp>) {
        let mut q = self.0.inbox.lock().unwrap();
        let active = state.current.as_ref().map(|r| r.stamp);
        if q.dirty
            && let (Some(old), Some(new)) = (&q.state.current, &mut state.current)
            && old.stamp == new.stamp
            && old.epoch != new.epoch
            && let (Some(Jump::Scroll(key, x, y)), Some(Jump::Scroll(next, dx, dy))) =
                (&old.jump, &mut new.jump)
            && key == next
        {
            *dx += x;
            *dy += y;
        }
        let old = q.events.len();
        q.events.retain(|(s, _)| Some(*s) == active);
        {
            let mut o = self.0.out.lock().unwrap();
            o.counters.dropped += (old - q.events.len()) as u64;
            if o.scene.as_ref().is_some_and(|v| Some(v.stamp) != active) {
                o.scene = None;
                o.counters.dropped += 1;
            }
        }
        q.state = state;
        q.dirty = true;
        if let Some(s) = release {
            q.release.push(s);
        }
        self.0.wake.notify_one();
    }
    pub fn event(&self, stamp: Stamp, event: ScriptEvent) -> Result<(), HtmlError> {
        let mut q = self.0.inbox.lock().unwrap();
        if !q
            .state
            .current
            .as_ref()
            .is_some_and(|r| r.stamp == stamp && r.script)
            || event.node.generation != stamp.generation
        {
            return Err(HtmlError::StaleReply);
        }
        if q.events.len() >= 64 {
            return Err(HtmlError::Busy);
        }
        q.state.current.as_mut().unwrap().epoch += 1;
        q.events.push_back((stamp, event));
        self.0.wake.notify_one();
        Ok(())
    }
    pub fn drain(&self) -> (Option<Reply>, Vec<Stamp>) {
        let mut o = self.0.out.lock().unwrap();
        (o.scene.take(), std::mem::take(&mut o.released))
    }
    pub fn metrics(&self, m: &mut HtmlMetricsSnapshot) -> bool {
        let o = self.0.out.lock().unwrap();
        m.pending_scenes = usize::from(o.scene.is_some());
        m.warm_docs = o.counters.docs.saturating_sub(m.active_docs);
        m.js_runtimes = o.counters.scripts;
        m.helper_processes = o.counters.scripts;
        m.helper_starts = o.counters.starts;
        m.layouts = o.counters.layouts;
        m.stale_replies_dropped += o.counters.dropped;
        o.counters.unsaved
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        self.0.inbox.lock().unwrap().stop = true;
        self.0.wake.notify_one();
    }
}
#[cfg(feature = "script-client")]
mod quota {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static SESSIONS: AtomicUsize = AtomicUsize::new(0);
    pub struct Permit(());
    impl Permit {
        pub fn acquire(limit: usize) -> Result<Self, crate::HtmlError> {
            SESSIONS
                .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                    if n < limit { Some(n + 1) } else { None }
                })
                .map(|_| Self(()))
                .map_err(|_| crate::HtmlError::Busy)
        }
    }
    impl Drop for Permit {
        fn drop(&mut self) {
            SESSIONS.fetch_sub(1, Ordering::AcqRel);
        }
    }
    #[test]
    fn permit_outlives_a_single_window() {
        let one = Permit::acquire(1).unwrap();
        assert!(matches!(Permit::acquire(1), Err(crate::HtmlError::Busy)));
        drop(one);
        assert!(Permit::acquire(1).is_ok());
    }
}
enum Backend {
    Static(Box<Document>),
    #[cfg(feature = "script-client")]
    Script(Box<crate::transport::ScriptHost>, quota::Permit),
}
struct Owned {
    generation: u64,
    layout: u64,
    backend: Backend,
}

fn create(req: &Request, header: SceneHeader, cfg: &HtmlConfig) -> Result<Backend, HtmlError> {
    if req.script {
        #[cfg(feature = "script-client")]
        {
            let permit = quota::Permit::acquire(cfg.javascript.max_sessions)?;
            let host =
                crate::transport::ScriptHost::start(&req.html, header, &req.view, &req.theme, cfg)?;
            return Ok(Backend::Script(Box::new(host), permit));
        }
        #[cfg(not(feature = "script-client"))]
        {
            let _ = (header, cfg);
            return Err(HtmlError::ScriptUnavailable);
        }
    }
    Document::new(&req.html, &req.view, &req.theme)
        .map(Box::new)
        .map(Backend::Static)
}

fn render(
    owned: &mut Owned,
    r: &Request,
    header: SceneHeader,
    event: Option<ScriptEvent>,
    found: &mut Option<Range<usize>>,
) -> Result<SceneSnapshot, HtmlError> {
    let mut v = r.view;
    match &mut owned.backend {
        Backend::Static(doc) => {
            if event.is_some() {
                return Err(HtmlError::ScriptDenied);
            }
            doc.resolve(&v, &r.theme)?;
            match &r.jump {
                Some(Jump::Scroll(key, dx, dy)) => {
                    let (x, y) = doc.scroll_nested(*key, *dx, *dy)?;
                    v.scroll_x = (v.scroll_x + x).max(0.);
                    v.scroll_y = (v.scroll_y + y).max(0.);
                }
                Some(Jump::Find(q, after)) => {
                    if let Some((range, y)) = doc.find(q, *after).or_else(|| doc.find(q, 0)) {
                        *found = Some(range);
                        v.scroll_y = (y - 24.).max(0.);
                    }
                }
                Some(Jump::Anchor(id)) => {
                    if let Some(y) = doc.anchor(id) {
                        v.scroll_y = y.max(0.);
                    }
                }
                Some(Jump::Restore(id, delta, ratio)) => {
                    if let Some(y) = doc.anchor(id) {
                        v.scroll_y = (y + delta).max(0.);
                    } else if *ratio > 0. {
                        let first = doc.render(header, &v, &r.theme)?;
                        v.scroll_y = *ratio * (first.doc_height - v.height).max(0.);
                    }
                }
                None => {}
            }
            doc.render(header, &v, &r.theme)
        }
        #[cfg(feature = "script-client")]
        Backend::Script(host, _) => {
            host.pause(false)?;
            host.check_alive()?;
            host.render(header, &v, &r.theme, event)
        }
    }
}

fn run(
    state: Arc<Shared>,
    tx: async_channel::Sender<()>,
    resolver: Arc<dyn ResourceResolver>,
    domain: u64,
) {
    let mut live: HashMap<TabId, Owned> = HashMap::new();
    let mut last = None;
    let mut sequence = 0;
    let mut failed: HashMap<(TabId, u64), HtmlError> = HashMap::new();
    let mut deadline: Option<Instant> = None;
    loop {
        let (desired, releases, event) = {
            let mut q = state.inbox.lock().unwrap();
            while !q.stop && !q.dirty && q.events.is_empty() {
                if let Some(d) = deadline {
                    let Some(wait) = d.checked_duration_since(Instant::now()) else {
                        break;
                    };
                    q = state.wake.wait_timeout(q, wait).unwrap().0;
                } else {
                    q = state.wake.wait(q).unwrap();
                }
            }
            if q.stop {
                break;
            }
            q.dirty = false;
            (
                q.state.clone(),
                std::mem::take(&mut q.release),
                q.events.pop_front().map(|(_, e)| e),
            )
        };
        let timer_due = deadline.is_some_and(|d| d <= Instant::now());
        failed.retain(|(tab, generation), _| desired.retain.get(tab) == Some(generation));
        let active = desired.current.as_ref().map(|r| r.stamp.tab);
        live.retain(|tab, o| desired.retain.get(tab) == Some(&o.generation));
        #[cfg(feature = "script-client")]
        live.retain(|tab, owned| {
            if Some(*tab) != active
                && let Backend::Script(h, _) = &mut owned.backend
                && let Err(e) = h.pause(true)
            {
                failed.insert((*tab, owned.generation), e);
                return false;
            }
            true
        });
        if active.is_none() || !releases.is_empty() {
            images::trim();
        }
        let mut counts = Counters::default();
        let key = desired.current.as_ref().map(|r| (r.stamp, r.epoch));
        let redraw = last != key
            || event.is_some()
            || timer_due
            || desired.current.as_ref().is_some_and(|r| r.script);
        last = key;
        if redraw {
            deadline = None;
        }
        let reply = desired.current.as_ref().filter(|_| redraw).map(|req| {
            let stamp = req.stamp;
            let mut found = None;
            sequence += 1;
            let header = SceneHeader {
                stamp,
                sequence,
                scroll_epoch: req.epoch,
                resource_epoch: stamp.generation,
            };
            let scene = catch_unwind(AssertUnwindSafe(|| {
                if !current(&state, req) {
                    return Err(HtmlError::StaleReply);
                }
                if let Some(e) = failed.get(&(stamp.tab, stamp.generation)) {
                    return Err(e.clone());
                }
                let entry = match live.entry(stamp.tab) {
                    std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
                    std::collections::hash_map::Entry::Vacant(e) => {
                        let backend = create(req, header, &desired.config)?;
                        #[cfg(all(windows, feature = "script-client"))]
                        if let Backend::Script(h, _) = &backend {
                            let weak = Arc::downgrade(&state);
                            h.on_exit(move || {
                                if let Some(s) = weak.upgrade() {
                                    let mut q = s.inbox.lock().unwrap();
                                    if q.state.retain.get(&stamp.tab) == Some(&stamp.generation) {
                                        q.dirty = true;
                                        s.wake.notify_one();
                                    }
                                }
                            })?;
                        }
                        counts.starts += u64::from(req.script);
                        counts.layouts += 1;
                        e.insert(Owned {
                            generation: stamp.generation,
                            layout: stamp.layout,
                            backend,
                        })
                    }
                };
                if entry.layout != stamp.layout {
                    entry.layout = stamp.layout;
                    counts.layouts += 1;
                }
                let mut scene = render(entry, req, header, event, &mut found)?;
                #[cfg(feature = "script-client")]
                if let Backend::Script(h, _) = &entry.backend {
                    deadline = h
                        .next_timer()
                        .map(|d| Instant::now() + d.max(std::time::Duration::from_millis(1)));
                }
                if !current(&state, req) {
                    return Err(HtmlError::StaleReply);
                }
                if desired.config.resources.allows_project_files() {
                    images::populate(&mut scene, domain, &req.base, &*resolver, &desired.config);
                } else if scene
                    .ops
                    .iter()
                    .any(|op| matches!(op, DrawOp::Image { .. }))
                {
                    scene.diagnostics.push("ResourceDenied".into());
                }
                Ok(scene)
            }))
            .unwrap_or_else(|_| Err(HtmlError::EngineError("document worker panicked".into())));
            if let Err(e) = &scene
                && *e != HtmlError::StaleReply
            {
                live.remove(&stamp.tab);
                deadline = None;
                if req.script {
                    failed.insert((stamp.tab, stamp.generation), e.clone());
                }
            }
            Reply {
                stamp,
                epoch: req.epoch,
                scene,
                found,
            }
        });
        counts.docs = live.len();
        #[cfg(feature = "script-client")]
        for owned in live.values() {
            if let Backend::Script(h, _) = &owned.backend {
                counts.scripts += 1;
                counts.unsaved |= h.has_unsaved_input();
            }
        }
        let mut q = state.inbox.lock().unwrap();
        if let Some(rep) = &reply
            && let Ok(scene) = &rep.scene
            && let Some(r) = &mut q.state.current
            && r.stamp == rep.stamp
            && r.epoch == rep.epoch
        {
            r.jump = None;
            r.view = scene.viewport;
        }
        let mut o = state.out.lock().unwrap();
        counts.layouts += o.counters.layouts;
        counts.starts += o.counters.starts;
        counts.dropped = o.counters.dropped;
        o.counters = counts;
        o.released.extend(releases);
        if let Some(rep) = reply {
            if (q.events.is_empty() || rep.scene.is_err())
                && q.state
                    .current
                    .as_ref()
                    .is_some_and(|r| r.stamp == rep.stamp && r.epoch == rep.epoch)
            {
                if o.scene.replace(rep).is_some() {
                    o.counters.dropped += 1;
                }
            } else {
                o.counters.dropped += 1;
            }
        }
        drop(o);
        drop(q);
        match tx.try_send(()) {
            Ok(()) | Err(async_channel::TrySendError::Full(())) => {}
            Err(async_channel::TrySendError::Closed(())) => break,
        }
    }
}
fn current(state: &Shared, req: &Request) -> bool {
    let q = state.inbox.lock().unwrap();
    !q.stop
        && q.state
            .current
            .as_ref()
            .is_some_and(|r| r.stamp == req.stamp && r.epoch == req.epoch)
}
#[cfg(test)]
mod tests {
    use super::*;
    struct Deny;
    impl ResourceResolver for Deny {
        fn read(&self, _: &str, _: usize) -> Result<Vec<u8>, HtmlError> {
            Err(HtmlError::ResourceDenied)
        }
    }
    fn request(generation: u64, html: &str) -> Request {
        Request {
            stamp: Stamp {
                session: 7,
                tab: 1,
                generation,
                ..Default::default()
            },
            view: Viewport::default(),
            theme: HtmlTheme::default(),
            html: html.into(),
            base: String::new(),
            script: false,
            jump: None,
            epoch: 0,
        }
    }
    fn desired(r: Request) -> Desired {
        Desired {
            retain: HashMap::from([(1, r.stamp.generation)]),
            current: Some(r),
            ..Default::default()
        }
    }
    #[test]
    fn reusing_tab_id_invalidates_queued_input() {
        let worker = Worker(Arc::new(Shared::default()));
        let mut r = request(1, "");
        r.script = true;
        let stamp = r.stamp;
        let click = ScriptEvent {
            node: NodeKey {
                generation: 1,
                ..Default::default()
            },
            kind: "click".into(),
            value: String::new(),
        };
        worker.update(desired(r), None);
        for _ in 0..64 {
            worker.event(stamp, click.clone()).unwrap();
        }
        assert_eq!(worker.event(stamp, click.clone()), Err(HtmlError::Busy));
        worker.update(desired(request(2, "")), Some(stamp));
        assert_eq!(worker.event(stamp, click), Err(HtmlError::StaleReply));
        let q = worker.0.inbox.lock().unwrap();
        assert!(q.events.is_empty());
        assert_eq!(q.release, [stamp]);
    }
    #[test]
    fn slow_consumer_gets_only_latest_snapshot_and_release() {
        let (worker, rx) = Worker::start(Arc::new(Deny), 9).unwrap();
        let first = request(4, "<p>first</p>");
        let old = first.stamp;
        worker.update(desired(first), None);
        rx.recv_blocking().unwrap();
        let next = request(5, "<p>second</p><script>throw Error()</script>");
        let stamp = next.stamp;
        worker.update(desired(next), Some(old));
        rx.recv_blocking().unwrap();
        let (reply, released) = worker.drain();
        assert_eq!(released, [old]);
        let scene = reply.unwrap().scene.unwrap();
        assert_eq!(scene.header.stamp, stamp);
        assert!(scene.text.contains("second"));
        let mut m = HtmlMetricsSnapshot::default();
        worker.metrics(&mut m);
        assert_eq!(m.pending_scenes, 0);
        assert!(m.stale_replies_dropped >= 1);
        assert_eq!(m.helper_starts, 0);
        worker.update(Desired::default(), Some(stamp));
        rx.recv_blocking().unwrap();
        assert_eq!(worker.drain().1, [stamp]);
        worker.metrics(&mut m);
        assert_eq!(m.warm_docs, 0);
    }
}
