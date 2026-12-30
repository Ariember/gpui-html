//! The worker owns the documents from creation to destruction. The UI only
//! replaces a description of what should still be alive, never a document.
use crate::{
    ResourceResolver,
    find::{Find, Matches},
    images,
    resources::{Deny, LayoutResources, stylesheets},
};
use gpui_html_engine::Document;
use gpui_html_protocol::{ipc::ScriptEvent, *};
use std::{
    collections::{HashMap, VecDeque},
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
    pub pointer: Option<(NodeKey, bool)>,
    pub epoch: u64,
}
#[derive(Clone)]
pub(crate) enum Jump {
    Scroll(NodeKey, f32, f32),
    Toggle(NodeKey),
    Find(Find),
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
    invalidate_static: bool,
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
    pub charge: Option<crate::budget::PendingScene>,
    pub found: Option<Result<Arc<Matches>, HtmlError>>,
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
        // A revoke and regrant can coalesce into a single wakeup. Never
        // allow a retained document to bypass the intervening revocation.
        q.invalidate_static |= q.state.config.resources.allows_project_files()
            != state.config.resources.allows_project_files();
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
    pub fn pending_images(&self, rows: &mut Vec<HtmlResourceUsage>) {
        let o = self.0.out.lock().unwrap();
        if let Some(Ok(scene)) = o.scene.as_ref().map(|reply| &reply.scene) {
            crate::budget::image_usage(scene, rows);
        }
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
    Static(Box<Document>, LayoutResources),
    #[cfg(feature = "script-client")]
    Script(Box<crate::transport::ScriptHost>, quota::Permit),
}
struct Owned {
    generation: u64,
    layout: u64,
    backend: Backend,
}

fn create(
    req: &Request,
    header: SceneHeader,
    cfg: &HtmlConfig,
    resolver: &dyn ResourceResolver,
) -> Result<Backend, HtmlError> {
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
    let mut resources = LayoutResources::default();
    let doc = Document::new_with_resources(
        &req.html,
        &req.view,
        &req.theme,
        stylesheets(&req.base, resolver),
        |src| resources.size(src, &req.base, resolver),
    )?;
    Ok(Backend::Static(Box::new(doc), resources))
}

fn render(
    owned: &mut Owned,
    r: &Request,
    header: SceneHeader,
    event: Option<ScriptEvent>,
    found: &mut Option<Result<Arc<Matches>, HtmlError>>,
    resolver: &dyn ResourceResolver,
) -> Result<SceneSnapshot, HtmlError> {
    let mut v = r.view;
    let target = if let Some(Jump::Find(search)) = &r.jump {
        *found = Some(search.scan().map(Arc::new));
        found
            .as_ref()
            .and_then(|m| m.as_ref().ok())
            .and_then(|m| m.current())
            .map(|range| (search.text[range.clone()].to_owned(), range.start))
    } else {
        None
    };
    match &mut owned.backend {
        Backend::Static(doc, resources) => {
            if event.is_some() {
                return Err(HtmlError::ScriptDenied);
            }
            doc.pointer_state(r.pointer);
            doc.resolve(&v, &r.theme)?;
            match &r.jump {
                Some(Jump::Scroll(key, dx, dy)) => {
                    let (x, y) = doc.scroll_nested(*key, *dx, *dy)?;
                    v.scroll_x = (v.scroll_x + x).max(0.);
                    v.scroll_y = (v.scroll_y + y).max(0.);
                }
                Some(Jump::Toggle(key)) => doc.toggle_details(*key)?,
                Some(Jump::Find(_)) => {
                    if let Some((q, start)) = &target
                        && let Some((range, y)) = doc.find(q, *start)
                        && range.start == *start
                    {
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
            let mut scene = doc.render_with_image_sizes(header, &v, &r.theme, &mut |src| {
                resources.size(src, &r.base, resolver)
            })?;
            if let Some(error) = &resources.image_error {
                scene.diagnostics.push(error.to_string());
            }
            Ok(scene)
        }
        #[cfg(feature = "script-client")]
        Backend::Script(host, _) => {
            host.pause(false)?;
            host.check_alive()?;
            let scroll = match r.jump {
                Some(Jump::Scroll(node, dx, dy)) => {
                    Some(gpui_html_protocol::ipc::NestedScroll { node, dx, dy })
                }
                _ => None,
            };
            host.render(gpui_html_protocol::ipc::Render {
                header,
                viewport: v,
                theme: r.theme.clone(),
                event,
                find: target,
                scroll,
                pointer: r.pointer,
                ack: None,
            })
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
        let (desired, releases, event, invalidate_static) = {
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
                std::mem::take(&mut q.invalidate_static),
            )
        };
        let timer_due = deadline.is_some_and(|d| d <= Instant::now());
        failed.retain(|(tab, generation), _| desired.retain.get(tab) == Some(generation));
        let active = desired.current.as_ref().map(|r| r.stamp.tab);
        live.retain(|tab, o| desired.retain.get(tab) == Some(&o.generation));
        // An existing static document retains linked styles and image metadata.
        // Rebuild it when host authority changes, including inactive warm tabs.
        let allowed = desired.config.resources.allows_project_files();
        if invalidate_static {
            live.retain(|_, o| !matches!(o.backend, Backend::Static(..)));
            last = None;
        }
        let resolver: &dyn ResourceResolver = if allowed { &*resolver } else { &Deny };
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
                        let backend = create(req, header, &desired.config, resolver)?;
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
                let mut scene = render(entry, req, header, event, &mut found, resolver)?;
                #[cfg(feature = "script-client")]
                if let Backend::Script(h, _) = &entry.backend {
                    deadline = h
                        .next_timer()
                        .map(|d| Instant::now() + d.max(std::time::Duration::from_millis(1)));
                }
                if !current(&state, req) {
                    return Err(HtmlError::StaleReply);
                }
                images::populate(&mut scene, domain, &req.base, resolver, &desired.config);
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
                charge: None,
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
        if let Some(mut rep) = reply {
            if (q.events.is_empty() || rep.scene.is_err())
                && q.state
                    .current
                    .as_ref()
                    .is_some_and(|r| r.stamp == rep.stamp && r.epoch == rep.epoch)
            {
                if o.scene.take().is_some() {
                    o.counters.dropped += 1;
                }
                if let Ok(scene) = &rep.scene {
                    rep.charge = Some(crate::budget::PendingScene::new(
                        scene,
                        desired.config.cache.scene_mib * MIB_BYTES,
                    ));
                }
                o.scene = Some(rep);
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
            pointer: None,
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

    #[derive(Default)]
    struct Files {
        contents: HashMap<&'static str, Vec<u8>>,
        reads: Mutex<Vec<(String, usize)>>,
    }
    impl ResourceResolver for Files {
        fn read(&self, path: &str, limit: usize) -> Result<Vec<u8>, HtmlError> {
            self.reads.lock().unwrap().push((path.into(), limit));
            let data = self.contents.get(path).ok_or(HtmlError::ResourceDenied)?;
            if data.len() > limit {
                return Err(HtmlError::ResourceLimit(
                    "stylesheet exceeds remaining budget".into(),
                ));
            }
            Ok(data.clone())
        }
    }
    fn png() -> Vec<u8> {
        let mut file = std::io::Cursor::new(Vec::new());
        image::RgbaImage::new(37, 19)
            .write_to(&mut file, image::ImageFormat::Png)
            .unwrap();
        file.into_inner()
    }

    #[test]
    fn coalesced_permission_changes_invalidate_static_resources() {
        let worker = Worker(Arc::new(Shared::default()));
        let mut state = desired(request(1, ""));
        state.config.resources.project_files = "deny".into();
        worker.update(state, None);
        worker.update(desired(request(1, "")), None);
        assert!(worker.0.inbox.lock().unwrap().invalidate_static);
    }

    #[test]
    fn case_insensitive_find_reveals_matching_text_beyond_coverage() {
        let (worker, rx) = Worker::start(Arc::new(Files::default()), 7).unwrap();
        let mut req = request(
            3,
            "<p>Report</p><div style='height:2400px'></div><p>REPORT</p>",
        );
        worker.update(desired(req.clone()), None);
        rx.recv_blocking().unwrap();
        let original = worker.drain().0.unwrap().scene.unwrap();
        let expected = original.text.rfind("REPORT").unwrap();
        req.jump = Some(Jump::Find(Find {
            text: original.text,
            query: "report".into(),
            previous: false,
            cursor: Some(6),
        }));
        req.epoch += 1;
        worker.update(desired(req), None);
        rx.recv_blocking().unwrap();
        let reply = worker.drain().0.unwrap();
        let hits = reply.found.unwrap().unwrap();
        assert_eq!(hits.ranges.len(), 2);
        assert_eq!(hits.current(), Some(expected..expected + 6));
        let scene = reply.scene.unwrap();
        assert!(scene.viewport.scroll_y > 1000.);
        assert!(scene.runs.iter().any(|r| r.text == "REPORT"));
    }

    #[test]
    fn linked_stylesheet_obeys_cascade_base_and_permission_changes() {
        let files = Arc::new(Files {
            contents: HashMap::from([
                (
                    "reports/css/cards.css",
                    br#"
                    /* </style><p>injected</p> */
                    p { color: #123456 }
                    b { color: #ff00ff }
                    div { width: 50px; height: 30px; background: url(tile.png) no-repeat }
                "#
                    .to_vec(),
                ),
                ("reports/css/tile.png", png()),
            ]),
            ..Default::default()
        });
        let (worker, rx) = Worker::start(files.clone(), 7).unwrap();
        let mut req = request(
            3,
            r#"
           <style>p { color: #ff00ff }</style>
           <!-- <link rel=stylesheet href="comment.css"> -->
           <link media="screen" rel='StyleSheet' href='css/car&#100;s.css?v=2#theme'>
           <style>b { color: #abcdef }</style>
           <p>first <b>second</b></p><div></div>"#,
        );
        req.base = "reports".into();
        let mut state = desired(req);
        let frame = |state| {
            worker.update(state, None);
            rx.recv_blocking().unwrap();
            worker.drain().0.unwrap().scene.unwrap()
        };
        let scene = frame(state.clone());
        assert!(!scene.text.contains("injected"));
        assert!(
            scene
                .runs
                .iter()
                .any(|r| r.text.contains("first") && r.color == 0x123456ff)
        );
        assert!(
            scene
                .runs
                .iter()
                .any(|r| r.text.contains("second") && r.color == 0xabcdefff)
        );
        assert!(
            scene.images.contains_key("css/tile.png"),
            "{:?}",
            scene.diagnostics
        );
        assert!(
            !scene
                .diagnostics
                .iter()
                .any(|d| d.contains("ResourceDenied"))
        );
        let reads = files.reads.lock().unwrap().len();
        state.config.resources.project_files = "deny".into();
        let denied = frame(state);
        assert!(!denied.runs.iter().any(|r| r.color == 0x123456ff));
        assert!(
            denied
                .diagnostics
                .iter()
                .any(|d| d.contains("ResourceDenied"))
        );
        assert!(denied.images.is_empty());
        assert_eq!(files.reads.lock().unwrap().len(), reads);
    }

    #[test]
    fn image_metadata_sets_intrinsic_size_and_respects_overrides() {
        let files = Arc::new(Files {
            contents: HashMap::from([("assets/photo.png", png())]),
            ..Default::default()
        });
        let (worker, rx) = Worker::start(files.clone(), 7).unwrap();
        let mut req = request(
            3,
            r#"
            <img src='photo.png'>
            <img src='photo.png' width='74'>
            <img src='photo.png' style='height:38px'>
            <img src='photo.png' width='44' height='28'>"#,
        );
        req.base = "assets".into();
        worker.update(desired(req), None);
        rx.recv_blocking().unwrap();
        let scene = worker.drain().0.unwrap().scene.unwrap();
        let sizes: Vec<_> = scene
            .ops
            .iter()
            .filter_map(|op| match op {
                DrawOp::Image { rect, .. } => Some((rect.width, rect.height)),
                _ => None,
            })
            .collect();
        assert_eq!(sizes, [(37., 19.), (74., 38.), (74., 38.), (44., 28.)]);
        assert!(scene.images.contains_key("photo.png"));
        // One metadata lookup, then one bounded read for the visible variant.
        assert_eq!(files.reads.lock().unwrap().len(), 2);
    }

    #[test]
    fn file_denial_still_allows_inline_pixels_without_host_reads() {
        use base64::{Engine, engine::general_purpose::STANDARD};
        let files = Arc::new(Files::default());
        let (worker, rx) = Worker::start(files.clone(), 17).unwrap();
        let src = format!("data:image/png;base64,{}", STANDARD.encode(png()));
        let mut request = desired(request(
            3,
            &format!("<img src='{src}'><img src='private.png'>"),
        ));
        request.config.resources.project_files = "deny".into();
        worker.update(request, None);
        rx.recv_blocking().unwrap();
        let scene = worker.drain().0.unwrap().scene.unwrap();
        assert!(files.reads.lock().unwrap().is_empty());
        assert_eq!(scene.images.len(), 1);
        assert!(scene.images.contains_key(&src));
        assert!(scene.ops.iter().any(|op| matches!(op,
            DrawOp::Image { src: reference, rect, .. } if reference == &src && rect.width == 37. && rect.height == 19.
        )));
        assert!(
            scene
                .diagnostics
                .iter()
                .any(|d| d.contains("ResourceDenied"))
        );
    }

    #[test]
    fn stylesheet_budget_counts_embedded_styles_attributes_and_prior_links() {
        let files = Files {
            contents: HashMap::from([("a.css", b"p{}".to_vec()), ("b.css", vec![b' '; 1 << 20])]),
            ..Default::default()
        };
        let req = request(
            1,
            r#"<style>i{}</style><link rel="stylesheet" href="a.css">
            <link rel="stylesheet" href="b.css"><b style="color:red">red</b>"#,
        );
        let result = create(&req, SceneHeader::default(), &HtmlConfig::default(), &files);
        assert!(matches!(result, Err(HtmlError::ResourceLimit(_))));
        assert_eq!(
            files.reads.lock().unwrap().as_slice(),
            [
                ("a.css".into(), (1 << 20) - 12),
                ("b.css".into(), (1 << 20) - 15),
            ]
        );
    }

    #[test]
    fn stylesheet_blocks_external_targets_and_escaped_imports() {
        let files = Files {
            contents: HashMap::from([(
                "bad.css",
                br#"@\69mport "https://invalid.example"; p{color:#123456}"#.to_vec(),
            )]),
            ..Default::default()
        };
        let mut load = stylesheets("", &files);
        for href in [
            "//server/a.css",
            "file:///a.css",
            "https://invalid.example",
            "/x.css",
            "bad.css",
        ] {
            assert_eq!(load(href, "", 4096), Err(HtmlError::ResourceDenied));
        }
        assert_eq!(
            files.reads.lock().unwrap().as_slice(),
            [("bad.css".into(), 4096)]
        );
    }
    #[test]
    fn reusing_tab_id_invalidates_queued_input() {
        let worker = Worker(Arc::new(Shared::default()));
        let mut r = request(1, "");
        r.script = true;
        let stamp = r.stamp;
        let click = ScriptEvent {
            meta: None,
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

#[cfg(test)]
mod corpus;
