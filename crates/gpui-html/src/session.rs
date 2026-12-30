use crate::{
    ipc::ScriptEvent,
    worker::{Desired, Jump, Reply, Request, Worker},
    *,
};
use gpui_kit::{
    AppContext, ClipboardItem, Context, Entity, EventEmitter, FocusHandle, Task, WeakEntity,
};
use std::{
    cell::Cell,
    collections::{HashMap, HashSet, VecDeque},
    ops::Range,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

static NEXT: AtomicU64 = AtomicU64::new(1);
fn unique() -> u64 {
    NEXT.fetch_add(1, Ordering::Relaxed)
}

pub trait BrowserDelegate: Send + Sync {
    fn open(&self, stamp: Stamp, url: &str) -> Result<(), HtmlError>;
}
pub trait PermissionBroker: Send + Sync {
    fn allows(&self, workspace: u64, stamp: Stamp, digest: [u8; 32]) -> bool;
}
#[derive(Clone)]
pub struct HtmlServices {
    pub resolver: Arc<dyn ResourceResolver>,
    pub workspace: u64,
    pub browser: Option<Arc<dyn BrowserDelegate>>,
    pub permissions: Option<Arc<dyn PermissionBroker>>,
}
impl HtmlServices {
    pub fn new(resolver: Arc<dyn ResourceResolver>) -> Self {
        Self {
            resolver,
            workspace: unique(),
            browser: None,
            permissions: None,
        }
    }
}
pub enum HtmlSource {
    Inline(Arc<str>),
    ProjectFile(String),
    Snapshot([u8; 32], Arc<str>),
}
impl HtmlSource {
    /// Resolve files before posting the immutable source to the UI.
    pub fn resolve(self, resolver: &dyn ResourceResolver) -> Result<Arc<str>, HtmlError> {
        match self {
            Self::Inline(s) => Ok(s),
            Self::ProjectFile(path) => String::from_utf8(resolver.read(&path, MAX_HTML)?)
                .map(Arc::from)
                .map_err(|_| HtmlError::EngineError("HTML must be UTF-8".into())),
            Self::Snapshot(hash, s) => {
                use sha2::{Digest, Sha256};
                if s.len() > MAX_HTML || hash != <[u8; 32]>::from(Sha256::digest(s.as_bytes())) {
                    return Err(HtmlError::StaleReply);
                }
                Ok(s)
            }
        }
    }
}
#[derive(Default, Clone)]
pub struct OpenOptions {
    pub base: String,
    pub revision: u64,
    pub streaming: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TabState {
    Cold,
    Loading,
    Active,
    Warm,
    PausedScript,
}
#[derive(Clone, Debug)]
pub enum EventKind {
    Ready,
    Released,
    LinkRequested(String),
    /// A validated link under the pointer, cleared on pointer exit.
    LinkHovered(Option<String>),
    TitleChanged(String),
    ScriptStateChanged(bool),
    SelectionChanged,
    Diagnostic(HtmlError),
    FindRequested,
    NeedsBrowser,
    ResourceDenied,
}
#[derive(Clone, Debug)]
pub struct HtmlEvent {
    pub stamp: Stamp,
    pub kind: EventKind,
}
/// Not clonable. Issued only by native host code and consumed by one request.
pub struct ScriptGrant {
    workspace: u64,
    stamp: Stamp,
    digest: [u8; 32],
}
impl ScriptGrant {
    fn matches(&self, workspace: u64, stamp: Stamp, digest: [u8; 32]) -> bool {
        self.stamp == stamp && self.workspace == workspace && self.digest == digest
    }
}
struct Tab {
    req: Request,
    digest: [u8; 32],
    state: TabState,
    selection: Option<Range<usize>>,
    error: Option<HtmlError>,
    title: String,
    streaming: bool,
    expiry: Option<Task<()>>,
    stream: Option<Task<()>>,
    restore: Option<Jump>,
    dirty_input: bool,
}
impl Tab {
    fn reset(&mut self) {
        thumbnail::remove(self.req.stamp.session, Some(self.req.stamp.tab));
        self.req.stamp.generation = unique();
        self.req.pointer = None;
        self.req.script = false;
        self.dirty_input = false;
        self.req.jump = None;
        self.selection = None;
        self.restore = None;
        self.error = None;
    }
}

/// Reuse only the same static layout. Fixed/sticky elements and pinned
/// scrollbar cues have viewport-dependent geometry in the owner snapshot.
fn projected_view(req: &Request, scene: &SceneSnapshot) -> Option<Viewport> {
    let v = req.view;
    let c = scene.coverage;
    (scene.scroll_reusable
        && !req.script
        && req.stamp == scene.header.stamp
        && v.scroll_x >= c.x
        && v.scroll_x + v.width <= c.x + c.width
        && v.scroll_y >= c.y
        && v.scroll_y + v.height <= c.y + c.height)
        .then_some(v)
}

#[derive(Debug, PartialEq, Eq)]
enum ScrollAction {
    Unchanged,
    Repaint,
    Render,
}

fn update_scroll(req: &mut Request, scene: Option<&SceneSnapshot>, x: f32, y: f32) -> ScrollAction {
    let v = req.view;
    let (x, y) = scene.map_or((x.max(0.), y.max(0.)), |scene| {
        (
            x.clamp(0., (scene.doc_width - v.width).max(0.)),
            y.clamp(0., (scene.doc_height - v.height).max(0.)),
        )
    });
    if (v.scroll_x, v.scroll_y) == (x, y) {
        return ScrollAction::Unchanged;
    }
    req.view.scroll_x = x;
    req.view.scroll_y = y;
    // Don't leave an older in-flight jump or refill free to overwrite the
    // latest wheel position. The worker coalesces these requests by epoch.
    if let Some(scene) = scene
        && req.epoch == scene.header.scroll_epoch
        && req.jump.is_none()
        && projected_view(req, scene).is_some()
    {
        let c = scene.coverage;
        let bottom = c.y + c.height;
        let margin = v.height * 0.25;
        let near_top = c.y > 0. && y - c.y < margin;
        let near_bottom = bottom < scene.doc_height && bottom - (y + v.height) < margin;
        if !near_top && !near_bottom {
            return ScrollAction::Repaint;
        }
    }
    req.jump = None;
    req.epoch += 1;
    ScrollAction::Render
}

pub struct HtmlSession {
    id: u64,
    author_defaults: bool,
    config: HtmlConfig,
    services: HtmlServices,
    focus: FocusHandle,
    tabs: HashMap<TabId, Tab>,
    active: Option<TabId>,
    warm: VecDeque<TabId>,
    closing: HashSet<Stamp>,
    panels: Vec<WeakEntity<HtmlSession>>,
    worker: Option<Worker>,
    scene: Option<Arc<SceneSnapshot>>,
    matches: Option<Arc<find::Matches>>,
    painted: Option<SceneHeader>,
    activated: Option<Instant>,
    longest_ui_task_ms: Cell<Option<u64>>,
    metrics: HtmlMetricsSnapshot,
}
impl EventEmitter<HtmlEvent> for HtmlSession {}
impl Drop for HtmlSession {
    fn drop(&mut self) {
        thumbnail::remove(self.id, None);
        budget::clear_scene(self.id, self.config.cache.scene_mib * MIB_BYTES);
    }
}
impl HtmlSession {
    pub fn new(config: HtmlConfig, services: HtmlServices, cx: &mut Context<Self>) -> Self {
        Self {
            id: unique(),
            author_defaults: false,
            config,
            services,
            focus: cx.focus_handle().tab_stop(true),
            tabs: Default::default(),
            warm: Default::default(),
            closing: Default::default(),
            panels: Vec::new(),
            active: None,
            worker: None,
            scene: None,
            matches: None,
            painted: None,
            activated: None,
            longest_ui_task_ms: Cell::default(),
            metrics: Default::default(),
        }
    }
    /// Use the page's own CSS fallbacks in light document mode. Dark and
    /// reader modes still receive the host's theme and font variables.
    pub fn with_author_defaults(mut self, enabled: bool) -> Self {
        self.author_defaults = enabled;
        self
    }

    pub(crate) fn theme(&self, id: TabId, cx: &gpui_kit::App) -> HtmlTheme {
        kit::theme::snapshot(cx, self.reader(id), self.author_defaults)
    }

    pub(crate) fn generation(&self, id: TabId) -> Option<u64> {
        Some(self.tabs.get(&id)?.req.stamp.generation)
    }
    pub fn focus_handle(&self) -> FocusHandle {
        self.focus.clone()
    }
    pub fn scene(&self, id: TabId) -> Option<Arc<SceneSnapshot>> {
        self.scene
            .as_ref()
            .filter(|s| s.header.stamp.tab == id)
            .cloned()
    }
    pub fn viewport(&self, id: TabId) -> Viewport {
        self.tabs.get(&id).map(|t| t.req.view).unwrap_or_default()
    }
    pub(crate) fn display_viewport(&self, id: TabId, scene: &SceneSnapshot) -> Viewport {
        self.tabs
            .get(&id)
            .and_then(|t| projected_view(&t.req, scene))
            .unwrap_or(scene.viewport)
    }
    pub fn selection(&self, id: TabId) -> Option<Range<usize>> {
        self.tabs.get(&id)?.selection.clone()
    }
    pub fn state(&self, id: TabId) -> Option<TabState> {
        Some(self.tabs.get(&id)?.state)
    }
    pub fn source(&self, id: TabId) -> Option<Arc<str>> {
        Some(self.tabs.get(&id)?.req.html.clone())
    }
    pub fn error(&self, id: TabId) -> Option<HtmlError> {
        self.tabs.get(&id)?.error.clone()
    }
    pub fn is_interactive(&self, id: TabId) -> bool {
        self.tabs.get(&id).is_some_and(|t| t.req.script)
    }
    pub fn reader(&self, id: TabId) -> bool {
        self.tabs.get(&id).is_some_and(|t| t.req.theme.reader)
    }
    pub(crate) fn thumbnail(&self, id: TabId) -> Option<Arc<SceneSnapshot>> {
        let tab = self.tabs.get(&id)?;
        if self.active != Some(id)
            || tab.req.script
            || tab.state != TabState::Loading
            || tab.error.is_some()
        {
            return None;
        }
        thumbnail::get(tab.req.stamp)
    }

    pub fn gpu_budget(&self) -> usize {
        self.config.cache.gpu_mib * MIB_BYTES
    }
    pub fn pending_releases(&self) -> usize {
        self.closing.len()
    }
    pub fn is_painted(&self, id: TabId) -> bool {
        self.painted.is_some_and(|h| {
            self.active == Some(id)
                && self
                    .tabs
                    .get(&id)
                    .is_some_and(|t| t.req.stamp == h.stamp && t.req.epoch == h.scroll_epoch)
        })
    }
    pub fn painted(&mut self, id: TabId, h: SceneHeader) {
        if self.scene(id).is_some_and(|s| s.header == h) {
            self.painted = Some(h);
            self.metrics.paints += 1;
        }
    }
    pub(crate) fn record_ui_task(&self, started: Instant) {
        let elapsed = started.elapsed().as_millis() as u64;
        self.longest_ui_task_ms
            .set(self.longest_ui_task_ms.get().max(Some(elapsed)));
    }
    pub(crate) fn frame_submitted(
        &mut self,
        header: SceneHeader,
        paint_started: Instant,
        submitted: Instant,
        upload: Option<Duration>,
    ) {
        self.record_ui_task(paint_started);
        if self.scene.as_ref().is_none_or(|s| s.header != header) {
            return;
        }
        let id = header.stamp.tab;
        self.painted(id, header);
        if !self.is_painted(id) {
            return;
        }
        let timings = &mut self.metrics.timings;
        timings.paint = Some(submitted.duration_since(paint_started).as_millis() as u64);
        if let Some(upload) = upload {
            timings.upload = Some(upload.as_millis() as u64);
        }
        // Timestamps denote GPUI command submission and installed input
        // handlers. The GPU's physical presentation time is not available.
        if let Some(start) = self.activated.take() {
            self.metrics.activation_frame = Some(self.metrics.frames);
            timings.first_visible = Some(submitted.duration_since(start).as_millis() as u64);
            timings.ready_for_input = Some(start.elapsed().as_millis() as u64);
        }
    }
    pub fn metrics(&self) -> HtmlMetricsSnapshot {
        let mut m = self.metrics.clone();
        if let Some(scene) = &self.scene {
            let v = scene.viewport;
            m.device_scale_milli = Some((v.scale * 1000.).round() as u32);
            m.viewport_physical_px = Some([
                (v.width * v.zoom * v.scale).round() as u32,
                (v.height * v.zoom * v.scale).round() as u32,
            ]);
        }
        m.active_docs = usize::from(self.scene.is_some());
        if let Some(w) = &self.worker {
            w.metrics(&mut m);
        }
        m.cold_tabs = self
            .tabs
            .values()
            .filter(|t| t.state == TabState::Cold)
            .count();
        let (sources, scenes) = self.global_pools();
        let (decoded, scratch_reserved_bytes) = images::pool();
        m.decoded_live_bytes = Some(decoded.used_bytes);
        m.longest_ui_task_ms = self.longest_ui_task_ms.get();
        m.pools = Some(HtmlPoolSnapshot {
            sources,
            scenes,
            decoded,
            thumbnails: thumbnail::pool(),
            scratch_reserved_bytes,
        });
        m.scene_live_bytes = Some(self.scene.as_ref().map_or(0, |s| s.estimated_bytes as u64));
        m
    }
    pub fn global_pools(&self) -> (HtmlPoolMetrics, HtmlPoolMetrics) {
        budget::pools()
    }
    /// On-demand owner references. Deduplicate shared source and image IDs
    /// across tabs before summing. Pool totals already charge them once.
    pub fn resource_usage(&self) -> Vec<HtmlResourceUsage> {
        let mut rows: Vec<_> = self
            .tabs
            .values()
            .map(|tab| HtmlResourceUsage {
                stamp: tab.req.stamp,
                resource: HtmlResource::Source {
                    domain: self.services.workspace,
                    digest: tab.digest,
                },
                bytes: tab.req.html.len() as u64,
                reserved: false,
                evictable: false,
            })
            .collect();
        budget::scene_usage(self.id, &mut rows);
        if let Some(scene) = &self.scene {
            budget::image_usage(scene, &mut rows);
        }
        if let Some(worker) = &self.worker {
            worker.pending_images(&mut rows);
        }
        images::cached_usage(self.id, &mut rows);
        thumbnail::resource_usage(self.id, &mut rows);
        rows
    }
    fn start(&mut self, cx: &mut Context<Self>) -> Result<(), HtmlError> {
        if self.worker.is_some() {
            return Ok(());
        }
        let (worker, rx) = Worker::start(self.services.resolver.clone(), self.services.workspace)?;
        self.worker = Some(worker);
        cx.spawn(async move |this, cx| {
            while rx.recv().await.is_ok() {
                if this
                    .update(cx, |s, cx| {
                        let started = Instant::now();
                        s.receive(cx);
                        s.record_ui_task(started);
                    })
                    .is_err()
                {
                    return;
                }
            }
            let _ = this.update(cx, |s, cx| {
                s.worker = None;
                if let Some(id) = s.active {
                    s.diagnose(id, HtmlError::WorkerClosed, cx);
                }
            });
        })
        .detach();
        Ok(())
    }
    fn emit(&self, id: TabId, kind: EventKind, cx: &mut Context<Self>) {
        if let Some(t) = self.tabs.get(&id) {
            cx.emit(HtmlEvent {
                stamp: t.req.stamp,
                kind,
            });
        }
    }
    pub(crate) fn diagnose(&mut self, id: TabId, e: HtmlError, cx: &mut Context<Self>) {
        if let Some(t) = self.tabs.get_mut(&id) {
            t.error = Some(e.clone());
        }
        self.emit(id, EventKind::Diagnostic(e), cx);
        cx.notify();
    }
    fn clear(&mut self) {
        self.scene = None;
        self.matches = None;
        self.painted = None;
        self.activated = self.active.map(|_| Instant::now());
        self.metrics.timings = Default::default();
        self.metrics.activation_frame = None;
        budget::clear_scene(self.id, self.config.cache.scene_mib * MIB_BYTES);
    }
    fn sync(&self, release: Option<Stamp>) {
        if let Some(w) = &self.worker {
            let current = self
                .active
                .and_then(|id| self.tabs.get(&id))
                .filter(|t| t.stream.is_none())
                .map(|t| t.req.clone());
            let retain = self
                .warm
                .iter()
                .copied()
                .chain(self.active)
                .filter_map(|id| self.tabs.get(&id).map(|t| (id, t.req.stamp.generation)))
                .collect();
            w.update(
                Desired {
                    current,
                    retain,
                    config: self.config.clone(),
                },
                release,
            );
        }
    }
    fn receive(&mut self, cx: &mut Context<Self>) {
        let Some(w) = &self.worker else { return };
        let (reply, released) = w.drain();
        for stamp in released {
            if self.closing.remove(&stamp) {
                cx.emit(HtmlEvent {
                    stamp,
                    kind: EventKind::Released,
                });
            }
        }
        let Some(Reply {
            stamp,
            epoch,
            scene,
            charge,
            found,
        }) = reply
        else {
            cx.notify();
            return;
        };
        let id = stamp.tab;
        if self.active != Some(id)
            || self
                .tabs
                .get(&id)
                .is_none_or(|t| t.req.stamp != stamp || t.req.epoch != epoch)
        {
            self.metrics.stale_replies_dropped += 1;
            return;
        }
        let scene = match scene {
            Ok(s) => s,
            Err(e) => {
                if self.is_interactive(id) {
                    self.static_mode(id, cx);
                } else {
                    self.clear();
                    if let Some(t) = self.tabs.get_mut(&id) {
                        t.state = TabState::Cold;
                    }
                }
                self.diagnose(id, e, cx);
                return;
            }
        };
        if scene.header.stamp != stamp
            || scene.header.resource_epoch != stamp.generation
            || scene.header.scroll_epoch != epoch
            || self
                .scene
                .as_ref()
                .is_some_and(|old| old.header.sequence >= scene.header.sequence)
        {
            self.metrics.stale_replies_dropped += 1;
            return;
        }
        let t = self.tabs.get_mut(&id).unwrap();
        let ready = t.state != TabState::Active;
        t.state = TabState::Active;
        t.req.view = scene.viewport;
        let mut find_error = None;
        if let Some(Jump::Find(search)) = &t.req.jump {
            self.matches = match found {
                Some(Ok(m)) if search.text == scene.text => Some(m),
                Some(Err(e)) => {
                    find_error = Some(e);
                    None
                }
                _ => None,
            };
            t.selection = self.matches.as_ref().and_then(|m| m.current());
        } else if self.matches.is_some() && self.scene.as_ref().is_none_or(|s| s.text != scene.text)
        {
            self.matches = None;
            t.selection = None;
        }
        t.req.jump = None;
        let title_changed = t.title != scene.title;
        t.title.clone_from(&scene.title);
        let script = t.req.script;
        if let Some(e) = find_error {
            self.emit(id, EventKind::Diagnostic(e), cx);
        }
        if title_changed {
            self.emit(id, EventKind::TitleChanged(scene.title.clone()), cx);
        }
        if scene
            .diagnostics
            .iter()
            .any(|d| d.starts_with("ResourceDenied"))
        {
            self.emit(id, EventKind::ResourceDenied, cx);
        }
        let pressure = charge
            .expect("accepted worker scene has a reservation")
            .publish();
        self.metrics.timings = HtmlStageTimingsMs {
            parse: scene.timings.parse,
            style_layout: scene.timings.style_layout,
            extract: scene.timings.extract,
            upload: self.metrics.timings.upload,
            first_visible: self.metrics.timings.first_visible,
            ready_for_input: self.metrics.timings.ready_for_input,
            ..Default::default()
        };
        thumbnail::remove(self.id, Some(id));
        self.scene = Some(Arc::new(scene));
        self.metrics.frames += 1;
        if pressure {
            self.diagnose(id, HtmlError::ResourceLimit("scene budget".into()), cx);
            if self.warm.iter().any(|id| !self.tabs[id].dirty_input) {
                self.trim(cx);
            }
        }
        if ready {
            self.emit(id, EventKind::Ready, cx);
            if script {
                self.emit(id, EventKind::ScriptStateChanged(true), cx);
            }
        }
        cx.notify();
    }
    fn snapshot(&self, source: HtmlSource) -> Result<(Arc<str>, [u8; 32]), HtmlError> {
        if matches!(source, HtmlSource::ProjectFile(_))
            && !self.config.resources.allows_project_files()
        {
            return Err(HtmlError::ResourceDenied);
        }
        let html = source.resolve(&*self.services.resolver)?;
        if html.len() > MAX_HTML {
            return Err(HtmlError::ParseLimit(format!(
                "HTML bytes {} > {MAX_HTML}",
                html.len()
            )));
        }
        budget::source(
            self.services.workspace,
            html,
            self.config.cache.source_mib * MIB_BYTES,
        )
    }
    pub fn open(
        &mut self,
        id: TabId,
        source: HtmlSource,
        options: OpenOptions,
        cx: &mut Context<Self>,
    ) -> Result<(), HtmlError> {
        self.config.validate()?;
        if self.tabs.contains_key(&id) {
            return Err(HtmlError::DuplicateTab);
        }
        let (html, digest) = self.snapshot(source)?;
        let stamp = Stamp {
            session: self.id,
            tab: id,
            generation: unique(),
            revision: options.revision,
            layout: 1,
        };
        let req = Request {
            stamp,
            html,
            base: options.base,
            script: false,
            view: Default::default(),
            theme: HtmlTheme {
                author_defaults: self.author_defaults,
                ..Default::default()
            },
            jump: None,
            pointer: None,
            epoch: 0,
        };
        self.tabs.insert(
            id,
            Tab {
                req,
                digest,
                state: TabState::Cold,
                selection: None,
                error: None,
                title: String::new(),
                streaming: options.streaming,
                expiry: None,
                stream: None,
                restore: None,
                dirty_input: false,
            },
        );
        cx.notify();
        Ok(())
    }
    fn evict(&mut self, id: TabId) {
        self.warm.retain(|&tab| tab != id);
        if let Some(t) = self.tabs.get_mut(&id) {
            if t.req.script {
                t.reset();
            }
            t.state = TabState::Cold;
            t.expiry = None;
        }
    }
    fn trim_to(&mut self, max: usize) {
        while self.warm.len() > max {
            let next = self
                .warm
                .iter()
                .copied()
                .find(|&id| !self.is_interactive(id))
                .or_else(|| {
                    self.warm
                        .iter()
                        .copied()
                        .find(|id| !self.tabs[id].dirty_input)
                });
            let Some(id) = next else { break };
            self.evict(id);
        }
    }
    fn hide(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.active.take() else { return };
        let t = self.tabs.get_mut(&id).unwrap();
        if let Some(scene) = &self.scene {
            let v = projected_view(&t.req, scene).unwrap_or(scene.viewport);
            if !t.req.script && !t.streaming && scene.header.stamp == t.req.stamp {
                thumbnail::save(scene, v, self.config.cache.thumbnails_mib * MIB_BYTES);
            }
            let ratio = v.scroll_y / (scene.doc_height - v.height).max(1.);
            let anchor = scene
                .hits
                .iter()
                .filter(|h| !h.id.is_empty() && h.rect.y <= v.scroll_y)
                .max_by(|a, b| a.rect.y.total_cmp(&b.rect.y));
            t.restore = Some(Jump::Restore(
                anchor.map(|h| h.id.clone()).unwrap_or_default(),
                anchor.map_or(0., |h| v.scroll_y - h.rect.y),
                ratio,
            ));
        }
        t.req.pointer = None;
        if t.state == TabState::Active {
            let timeout = if t.req.script {
                t.state = TabState::PausedScript;
                self.config.javascript.paused_ttl_ms
            } else {
                t.state = TabState::Warm;
                self.config.warm_ttl_ms
            };
            let stamp = t.req.stamp;
            let timer = cx
                .background_executor()
                .timer(Duration::from_millis(timeout));
            t.expiry = Some(cx.spawn(async move |this, cx| {
                timer.await;
                let _ = this.update(cx, |s, cx| {
                    if s.warm.contains(&id)
                        && s.tabs
                            .get(&id)
                            .is_some_and(|t| t.req.stamp == stamp && !t.dirty_input)
                    {
                        s.evict(id);
                        s.sync(None);
                        cx.notify();
                    }
                });
            }));
            self.warm.push_back(id);
            self.trim_to(self.config.max_warm_tabs);
        } else {
            self.evict(id);
        }
        self.clear();
    }
    pub fn activate(&mut self, id: TabId, cx: &mut Context<Self>) -> Result<(), HtmlError> {
        if !self.tabs.contains_key(&id) {
            return Err(HtmlError::UnknownTab);
        }
        if self.active == Some(id) {
            return Ok(());
        }
        let activated = Instant::now();
        self.start(cx)?;
        self.warm.retain(|&v| v != id);
        self.hide(cx);
        let t = self.tabs.get_mut(&id).unwrap();
        t.expiry = None;
        if t.state == TabState::Cold {
            t.req.jump = t.restore.take();
        }
        t.state = TabState::Loading;
        t.req.epoch += 1;
        self.active = Some(id);
        self.activated = Some(activated);
        self.sync(None);
        cx.notify();
        Ok(())
    }
    /// Open a static snapshot in an independent panel. The caller owns the
    /// returned entity. Dropping it returns the visible slot. Neither a live
    /// script authorization nor unsaved form data crosses the split.
    pub fn split(&mut self, id: TabId, cx: &mut Context<Self>) -> Result<Entity<Self>, HtmlError> {
        let tab = self.tabs.get(&id).ok_or(HtmlError::UnknownTab)?;
        self.panels.retain(|p| p.upgrade().is_some());
        if self.panels.len() + 1 >= self.config.max_visible_tabs {
            return Err(HtmlError::ResourceLimit("visible panels".into()));
        }
        let mut cfg = self.config.clone();
        cfg.max_visible_tabs = 1;
        cfg.max_warm_tabs = 0;
        let services = self.services.clone();
        let panel =
            cx.new(|cx| Self::new(cfg, services, cx).with_author_defaults(self.author_defaults));
        let options = OpenOptions {
            base: tab.req.base.clone(),
            revision: tab.req.stamp.revision,
            streaming: tab.streaming,
        };
        let source = HtmlSource::Inline(tab.req.html.clone());
        panel.update(cx, |s, cx| {
            s.open(id, source, options, cx)?;
            s.activate(id, cx)
        })?;
        self.panels.push(panel.downgrade());
        Ok(panel)
    }

    pub fn set_visible(
        &mut self,
        id: TabId,
        visible: bool,
        cx: &mut Context<Self>,
    ) -> Result<(), HtmlError> {
        if visible {
            return self.activate(id, cx);
        }
        if self.active == Some(id) {
            self.hide(cx);
            self.sync(None);
            cx.notify();
        }
        Ok(())
    }
    pub fn close(&mut self, id: TabId, cx: &mut Context<Self>) -> Result<(), HtmlError> {
        if self.tabs.contains_key(&id) && self.closing.len() >= 128 {
            return Err(HtmlError::Busy);
        }
        let Some(t) = self.tabs.remove(&id) else {
            return Ok(());
        };
        thumbnail::remove(self.id, Some(id));
        self.warm.retain(|tab| *tab != id);
        if self.active == Some(id) {
            self.active = None;
            self.clear();
        }
        let stamp = t.req.stamp;
        if self.worker.is_some() {
            self.closing.insert(stamp);
            self.sync(Some(stamp));
        } else {
            cx.emit(HtmlEvent {
                stamp,
                kind: EventKind::Released,
            });
        }
        cx.notify();
        Ok(())
    }

    pub fn update_source(
        &mut self,
        id: TabId,
        revision: u64,
        source: HtmlSource,
        cx: &mut Context<Self>,
    ) -> Result<(), HtmlError> {
        self.update_stream(id, revision, source, true, cx)
    }
    pub fn update_stream(
        &mut self,
        id: TabId,
        revision: u64,
        source: HtmlSource,
        finished: bool,
        cx: &mut Context<Self>,
    ) -> Result<(), HtmlError> {
        if self
            .tabs
            .get(&id)
            .ok_or(HtmlError::UnknownTab)?
            .req
            .stamp
            .revision
            >= revision
        {
            return Err(HtmlError::StaleReply);
        }
        let (html, digest) = self.snapshot(source)?;
        let t = self.tabs.get_mut(&id).unwrap();
        t.reset();
        t.req.stamp.revision = revision;
        t.req.html = html;
        t.digest = digest;
        t.streaming = !finished;
        if finished {
            t.stream = None;
        } else if t.stream.is_none() {
            let timer = cx
                .background_executor()
                .timer(Duration::from_millis(self.config.stream_coalesce_ms));
            t.stream = Some(cx.spawn(async move |this, cx| {
                timer.await;
                let _ = this.update(cx, |s, cx| {
                    if let Some(t) = s.tabs.get_mut(&id) {
                        t.stream = None;
                    }
                    if s.active == Some(id) {
                        s.sync(None);
                        cx.notify();
                    }
                });
            }));
        }
        if self.active == Some(id) {
            t.state = TabState::Loading;
            self.clear();
        } else {
            self.evict(id);
        }
        self.sync(None);
        cx.notify();
        Ok(())
    }
    pub fn refresh(&mut self, id: TabId, cx: &mut Context<Self>) -> Result<(), HtmlError> {
        let t = self.tabs.get_mut(&id).ok_or(HtmlError::UnknownTab)?;
        t.reset();
        t.stream = None;
        if self.active == Some(id) {
            t.state = TabState::Loading;
            self.clear();
        } else {
            self.evict(id);
        }
        self.sync(None);
        cx.notify();
        Ok(())
    }
    pub fn grant(&self, id: TabId) -> Result<ScriptGrant, HtmlError> {
        let t = self.tabs.get(&id).ok_or(HtmlError::UnknownTab)?;
        if self.active != Some(id)
            || t.streaming
            || t.req.script
            || t.state != TabState::Active
            || !self.config.javascript.allows_explicit_activation()
        {
            return Err(HtmlError::ScriptDenied);
        }
        Ok(ScriptGrant {
            workspace: self.services.workspace,
            stamp: t.req.stamp,
            digest: t.digest,
        })
    }
    pub fn request_interactive(
        &mut self,
        id: TabId,
        grant: ScriptGrant,
        cx: &mut Context<Self>,
    ) -> Result<(), HtmlError> {
        if !cfg!(feature = "script-client") {
            return Err(HtmlError::ScriptUnavailable);
        }
        let expected = self.grant(id)?;
        if !grant.matches(expected.workspace, expected.stamp, expected.digest)
            || self
                .services
                .permissions
                .as_ref()
                .is_some_and(|p| !p.allows(grant.workspace, grant.stamp, grant.digest))
        {
            return Err(HtmlError::ScriptDenied);
        }
        if self.tabs.values().filter(|t| t.req.script).count()
            >= self.config.javascript.max_sessions
        {
            return Err(HtmlError::Busy);
        }
        let t = self.tabs.get_mut(&id).unwrap();
        t.reset();
        t.req.script = true;
        t.state = TabState::Loading;
        self.clear();
        self.sync(None);
        cx.notify();
        Ok(())
    }
    fn static_mode(&mut self, id: TabId, cx: &mut Context<Self>) {
        if let Some(t) = self.tabs.get_mut(&id) {
            t.reset();
            if self.active == Some(id) {
                t.state = TabState::Loading;
                self.clear();
            } else {
                self.evict(id);
            }
            self.sync(None);
            self.emit(id, EventKind::ScriptStateChanged(false), cx);
            cx.notify();
        }
    }
    pub fn return_to_static(&mut self, id: TabId, cx: &mut Context<Self>) -> Result<(), HtmlError> {
        if !self.tabs.contains_key(&id) {
            return Err(HtmlError::UnknownTab);
        }
        if self.is_interactive(id) {
            self.static_mode(id, cx);
        }
        Ok(())
    }
    pub fn trim(&mut self, cx: &mut Context<Self>) {
        thumbnail::remove(self.id, None);
        thumbnail::trim(self.config.cache.thumbnails_mib * MIB_BYTES);
        images::trim();
        self.trim_to(0);
        self.sync(None);
        cx.notify();
    }
    pub fn configure(&mut self, next: HtmlConfig, cx: &mut Context<Self>) -> Result<(), HtmlError> {
        next.validate()?;
        let impact = self.config.change_impact(&next);
        self.panels.retain(|p| p.upgrade().is_some());
        if self.panels.len() >= next.max_visible_tabs {
            return Err(HtmlError::Busy);
        }
        for panel in self.panels.iter().filter_map(WeakEntity::upgrade) {
            let mut child = next.clone();
            child.max_visible_tabs = 1;
            child.max_warm_tabs = 0;
            panel.update(cx, |s, cx| s.configure(child, cx))?;
        }
        let project_files_changed =
            self.config.resources.allows_project_files() != next.resources.allows_project_files();
        if project_files_changed || next.cache.thumbnails_mib != self.config.cache.thumbnails_mib {
            thumbnail::remove(self.id, None);
        }
        self.config = next;
        if impact.revokes_scripts || impact.revokes_project_files || impact.revokes_remote_resources
        {
            let revoke: Vec<_> = self
                .tabs
                .iter()
                .filter(|(_, t)| t.req.script)
                .map(|(&id, _)| id)
                .collect();
            for id in revoke {
                self.static_mode(id, cx);
            }
        }
        if impact.revokes_scripts || project_files_changed || impact.revokes_remote_resources {
            if let Some(id) = self.active {
                self.tabs.get_mut(&id).unwrap().req.epoch += 1;
            }
            self.clear();
        }
        if impact.requires_trim {
            thumbnail::trim(self.config.cache.thumbnails_mib * MIB_BYTES);
            images::trim();
        }
        self.trim_to(self.config.max_warm_tabs);
        self.sync(None);
        cx.notify();
        Ok(())
    }
    fn layout(&mut self, id: TabId, cx: &mut Context<Self>) {
        let t = self.tabs.get_mut(&id).unwrap();
        t.req.stamp.layout += 1;
        if self.active == Some(id) {
            self.sync(None);
            cx.notify();
        }
    }
    pub fn resize(
        &mut self,
        id: TabId,
        width: f32,
        height: f32,
        scale: f32,
        theme: HtmlTheme,
        cx: &mut Context<Self>,
    ) {
        if self.active != Some(id)
            || ![width, height, scale]
                .iter()
                .all(|v| v.is_finite() && *v > 0.)
        {
            return;
        }
        let t = self.tabs.get_mut(&id).unwrap();
        let v = t.req.view;
        let view = Viewport {
            width: width / v.zoom,
            height: height / v.zoom,
            scale,
            ..v
        };
        if view == v && theme == t.req.theme {
            return;
        }
        t.req.view = view;
        t.req.theme = theme;
        self.layout(id, cx);
    }
    pub fn set_zoom(
        &mut self,
        id: TabId,
        ratio: f32,
        cx: &mut Context<Self>,
    ) -> Result<(), HtmlError> {
        if !(0.5..=3.).contains(&ratio) {
            return Err(HtmlError::InvalidConfig("zoom".into()));
        }
        let v = &mut self
            .tabs
            .get_mut(&id)
            .ok_or(HtmlError::UnknownTab)?
            .req
            .view;
        if v.zoom != ratio {
            v.width *= v.zoom / ratio;
            v.height *= v.zoom / ratio;
            v.zoom = ratio;
            self.layout(id, cx);
        }
        Ok(())
    }
    pub fn set_reader(
        &mut self,
        id: TabId,
        reader: bool,
        cx: &mut Context<Self>,
    ) -> Result<(), HtmlError> {
        let t = self.tabs.get_mut(&id).ok_or(HtmlError::UnknownTab)?;
        if reader != t.req.theme.reader {
            t.req.theme.reader = reader;
            self.layout(id, cx);
        }
        Ok(())
    }
    fn jump(&mut self, id: TabId, jump: Option<Jump>, cx: &mut Context<Self>) {
        if self.active != Some(id) {
            return;
        }
        let r = &mut self.tabs.get_mut(&id).unwrap().req;
        r.jump = jump;
        r.epoch += 1;
        self.sync(None);
        cx.notify();
    }
    pub fn scroll_to(&mut self, id: TabId, x: f32, y: f32, cx: &mut Context<Self>) {
        if self.active != Some(id) || !x.is_finite() || !y.is_finite() {
            return;
        }
        let req = &mut self.tabs.get_mut(&id).unwrap().req;
        match update_scroll(req, self.scene.as_deref(), x, y) {
            ScrollAction::Unchanged => return,
            ScrollAction::Repaint => {}
            ScrollAction::Render => self.sync(None),
        }
        self.painted = None;
        cx.notify();
    }
    pub fn scroll_nested(
        &mut self,
        id: TabId,
        key: NodeKey,
        dx: f32,
        dy: f32,
        cx: &mut Context<Self>,
    ) {
        if !dx.is_finite()
            || !dy.is_finite()
            || !self
                .scene(id)
                .is_some_and(|s| s.hits.iter().any(|h| h.node == key))
        {
            return;
        }
        self.jump(id, Some(Jump::Scroll(key, dx, dy)), cx);
    }
    pub fn find(
        &mut self,
        id: TabId,
        query: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), HtmlError> {
        self.find_in_direction(id, query, false, cx)
    }
    pub fn find_in_direction(
        &mut self,
        id: TabId,
        query: &str,
        previous: bool,
        cx: &mut Context<Self>,
    ) -> Result<(), HtmlError> {
        if self.active != Some(id) {
            return Err(HtmlError::UnknownTab);
        }
        if query.len() > 4096 {
            return Err(HtmlError::ResourceLimit("find query > 4096 bytes".into()));
        }
        if query.is_empty() {
            self.matches = None;
            if matches!(self.tabs[&id].req.jump, Some(Jump::Find(_))) {
                self.jump(id, None, cx);
            }
            self.select(id, None, cx);
            cx.notify();
        } else {
            let text = self.scene.as_ref().ok_or(HtmlError::Busy)?.text.clone();
            let cursor = self
                .matches
                .as_ref()
                .filter(|m| m.query == query)
                .and_then(|m| m.current())
                .map(|r| if previous { r.start } else { r.end });
            let search = find::Find {
                text,
                query: query.to_owned(),
                previous,
                cursor,
            };
            self.jump(id, Some(Jump::Find(search)), cx);
        }
        Ok(())
    }
    /// One-based active match and total count, or (0, 0) without a match.
    pub fn find_count(&self, id: TabId) -> (usize, usize) {
        self.find_matches(id)
            .filter(|m| !m.ranges.is_empty())
            .map_or((0, 0), |m| (m.index + 1, m.ranges.len()))
    }
    pub(crate) fn find_matches(&self, id: TabId) -> Option<Arc<find::Matches>> {
        self.matches.clone().filter(|_| self.active == Some(id))
    }
    pub(crate) fn pointer_state(&mut self, id: TabId, next: Option<(NodeKey, bool)>) {
        if self.active != Some(id) || self.scene.as_ref().is_none_or(|s| !s.pointer_styles) {
            return;
        }
        let req = &mut self.tabs.get_mut(&id).unwrap().req;
        if req.pointer == next {
            return;
        }
        req.pointer = next;
        if req.jump.is_none() {
            req.epoch += 1;
            self.sync(None);
        }
    }

    pub(crate) fn preview_link(&self, id: TabId, url: Option<String>, cx: &mut Context<Self>) {
        self.emit(id, EventKind::LinkHovered(url), cx);
    }

    pub fn request_find(&self, id: TabId, cx: &mut Context<Self>) {
        self.emit(id, EventKind::FindRequested, cx);
    }
    pub fn select(&mut self, id: TabId, range: Option<Range<usize>>, cx: &mut Context<Self>) {
        if self.active != Some(id)
            || range.as_ref().is_some_and(|r| {
                self.scene
                    .as_ref()
                    .is_none_or(|s| s.text.get(r.clone()).is_none())
            })
        {
            return;
        }
        let t = self.tabs.get_mut(&id).unwrap();
        if t.selection != range {
            t.selection = range;
            self.emit(id, EventKind::SelectionChanged, cx);
            cx.notify();
        }
    }
    pub fn copy(&self, id: TabId, cx: &mut Context<Self>) {
        if let Some(s) = self.scene(id)
            && let Some(range) = self.selection(id)
            && let Some(text) = s.text.get(range)
            && !text.is_empty()
        {
            cx.write_to_clipboard(ClipboardItem::new_string(text.to_string()));
        }
    }
    pub fn click(
        &mut self,
        id: TabId,
        header: SceneHeader,
        hit: HitRegion,
        cx: &mut Context<Self>,
    ) {
        if self
            .scene(id)
            .is_none_or(|s| s.header != header || !s.hits.contains(&hit))
            || self.tabs[&id].req.stamp != header.stamp
        {
            return;
        }
        if hit.disabled {
            return;
        }
        if hit.disclosure && !self.is_interactive(id) {
            self.jump(id, Some(Jump::Toggle(hit.node)), cx);
        } else if let Some(href) = hit.href {
            match services::validate_link(&href) {
                Ok(url) if url.starts_with('#') => self.jump(id, Some(Jump::Anchor(url)), cx),
                Ok(url) => self.emit(id, EventKind::LinkRequested(url), cx),
                Err(e) => self.diagnose(id, e, cx),
            }
        } else if self.is_interactive(id) {
            self.input(id, hit.node, "click".into(), String::new(), cx);
        }
    }
    // The context menu is an explicit user click. A host without a direct
    // browser delegate handles the same validated URL event as a link click.
    pub(crate) fn open_menu_link(
        &self,
        id: TabId,
        href: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), HtmlError> {
        if self.services.browser.is_some() {
            return self.open_browser(id, href, cx);
        }
        let url = services::validate_link(href)?;
        if url.starts_with('#') {
            return Err(HtmlError::ResourceDenied);
        }
        self.emit(id, EventKind::LinkRequested(url), cx);
        Ok(())
    }

    pub fn open_browser(
        &self,
        id: TabId,
        href: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), HtmlError> {
        let stamp = self.tabs.get(&id).ok_or(HtmlError::UnknownTab)?.req.stamp;
        let url = services::validate_link(href)?;
        if url.starts_with('#') {
            return Err(HtmlError::ResourceDenied);
        }
        if let Some(browser) = &self.services.browser {
            browser.open(stamp, &url)
        } else {
            self.emit(id, EventKind::NeedsBrowser, cx);
            Err(HtmlError::NeedsBrowser)
        }
    }
    pub fn input(
        &mut self,
        id: TabId,
        node: NodeKey,
        kind: String,
        value: String,
        cx: &mut Context<Self>,
    ) {
        self.dispatch(
            id,
            ScriptEvent {
                node,
                kind,
                value,
                meta: None,
            },
            cx,
        );
    }
    pub(crate) fn dispatch(&mut self, id: TabId, event: ScriptEvent, cx: &mut Context<Self>) {
        if !self.is_interactive(id)
            || self.scene(id).is_none_or(|s| {
                s.header.stamp != self.tabs[&id].req.stamp
                    || !s.hits.iter().any(|h| h.node == event.node && !h.disabled)
            })
        {
            return;
        }
        let t = self.tabs.get_mut(&id).unwrap();
        let dirty = matches!(event.kind.as_str(), "input" | "select");
        let res = self
            .worker
            .as_ref()
            .ok_or(HtmlError::WorkerClosed)
            .and_then(|w| w.event(t.req.stamp, event));
        match res {
            Ok(()) => {
                t.dirty_input |= dirty;
                t.req.epoch += 1;
                self.painted = None;
            }
            Err(e) => self.diagnose(id, e, cx),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scroll_fixture(extra: &str) -> (Request, SceneSnapshot) {
        let req = Request {
            stamp: Stamp::default(),
            view: Viewport::default(),
            theme: HtmlTheme::default(),
            html: format!("<main style='height:3000px'>{extra}<p>ordinary text</p></main>").into(),
            base: String::new(),
            script: false,
            jump: None,
            pointer: None,
            epoch: 0,
        };
        let scene = gpui_html_engine::Document::new(&req.html, &req.view, &req.theme)
            .unwrap()
            .render(SceneHeader::default(), &req.view, &req.theme)
            .unwrap();
        (req, scene)
    }

    #[test]
    fn ordinary_wheel_steps_repaint_without_worker_until_refill_margin() {
        let (mut req, scene) = scroll_fixture("");
        let text = scene
            .hits
            .iter()
            .find(|h| h.label.contains("ordinary"))
            .unwrap();
        assert!(!text.nested_scroll);
        for y in [10., 30., 90., 150.] {
            assert_eq!(
                update_scroll(&mut req, Some(&scene), 0., y),
                ScrollAction::Repaint
            );
            assert_eq!(projected_view(&req, &scene).unwrap().scroll_y, y);
            assert_eq!(req.epoch, 0);
        }
        assert_eq!(
            update_scroll(&mut req, Some(&scene), 0., 151.),
            ScrollAction::Render
        );
        assert_eq!(req.epoch, 1);
        assert_eq!(projected_view(&req, &scene).unwrap().scroll_y, 151.);
        // Changing direction before the refill completes must cancel its older offset.
        assert_eq!(
            update_scroll(&mut req, Some(&scene), 0., 20.),
            ScrollAction::Render
        );
        assert_eq!(req.epoch, 2);
        assert_eq!(
            update_scroll(&mut req, Some(&scene), 0., 400.),
            ScrollAction::Render
        );
        assert!(projected_view(&req, &scene).is_none());
    }

    #[test]
    fn viewport_dependent_layout_and_nested_wheels_stay_on_the_owner() {
        for position in ["sticky", "fixed"] {
            let (mut req, scene) = scroll_fixture(&format!(
                "<div style='position:{position};top:0'>header</div>"
            ));
            assert_eq!(
                update_scroll(&mut req, Some(&scene), 0., 10.),
                ScrollAction::Render
            );
            assert!(projected_view(&req, &scene).is_none());
        }
        let (mut req, scene) = scroll_fixture(
            "<div style='overflow:auto;height:40px'><div style='height:400px'>nested</div></div>",
        );
        assert!(
            scene
                .hits
                .iter()
                .any(|h| h.label == "nested" && h.nested_scroll)
        );
        req.script = true;
        assert_eq!(
            update_scroll(&mut req, Some(&scene), 0., 10.),
            ScrollAction::Render
        );
        req.script = false;
        req.stamp.layout += 1;
        assert!(projected_view(&req, &scene).is_none());
    }

    #[test]
    fn grants_never_survive_reopen_source_change_or_workspace_switch() {
        let stamp = Stamp {
            generation: 5,
            revision: 3,
            ..Stamp::default()
        };
        let grant = ScriptGrant {
            stamp,
            workspace: 7,
            digest: [1; 32],
        };
        assert!(grant.matches(7, stamp, [1; 32]));
        assert!(!grant.matches(
            7,
            Stamp {
                generation: 6,
                ..stamp
            },
            [1; 32]
        ));
        assert!(!grant.matches(
            7,
            Stamp {
                revision: 4,
                ..stamp
            },
            [1; 32]
        ));
        assert!(!grant.matches(8, stamp, [1; 32]));
        assert!(!grant.matches(7, stamp, [2; 32]));
    }
}
