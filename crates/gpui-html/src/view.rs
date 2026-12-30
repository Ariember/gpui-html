use crate::{
    HtmlSession, TabState,
    kit::{
        images::Images,
        input::{self, Interaction},
        paint::{self, GpuiBackend, Transform},
        selection, theme,
    },
};
use gpui_html_protocol::{HtmlTheme, SceneSnapshot, SemanticKind, TabId, Viewport};
use gpui_kit::{base::TextSelectionHandle, *};
use std::{
    cell::RefCell,
    rc::Rc,
    sync::{Arc, Weak},
    time::{Duration, Instant},
};

/// A lightweight description of one session tab in the existing Kit window.
pub struct HtmlView {
    tab: TabId,
    session: Entity<HtmlSession>,
    selectable: bool,
    style: StyleRefinement,
}

impl HtmlView {
    pub fn new(tab: TabId, session: Entity<HtmlSession>) -> Self {
        Self {
            tab,
            session,
            selectable: true,
            style: StyleRefinement::default(),
        }
    }

    pub fn selectable(mut self, enabled: bool) -> Self {
        self.selectable = enabled;
        self
    }
}

impl Styled for HtmlView {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

struct Local {
    last_layout: Option<(Size<Pixels>, f32, f32, HtmlTheme)>,
    prepared: Option<Prepared>,
    selection: TextSelectionHandle,
    interaction: Rc<RefCell<Interaction>>,
    images: Images,
}

#[derive(Clone, Copy, PartialEq)]
struct Projection {
    bounds: Bounds<Pixels>,
    clip: Bounds<Pixels>,
    transform: Transform,
    scale: f32,
    budget: usize,
}

struct Prepared {
    // Worker and script-host snapshots may share a header. Key by the immutable
    // allocation without keeping a retired scene or its decoded images alive.
    scene: Weak<SceneSnapshot>,
    projection: Projection,
    backend: Rc<GpuiBackend>,
}

impl Prepared {
    fn get_or_prepare(
        cache: &mut Option<Self>,
        scene: &Arc<SceneSnapshot>,
        projection: Projection,
        prepare: impl FnOnce() -> GpuiBackend,
    ) -> Rc<GpuiBackend> {
        if let Some(entry) = cache
            && entry.scene.as_ptr() == Arc::as_ptr(scene)
            && entry.projection == projection
        {
            return entry.backend.clone();
        }
        // Drop previous texture handles before reclaiming the atlas budget.
        *cache = None;
        let backend = Rc::new(prepare());
        *cache = Some(Self {
            scene: Arc::downgrade(scene),
            projection,
            backend: backend.clone(),
        });
        backend
    }
}

/// A single immutable scene and its projected UI state, held for one GPUI frame.
pub struct Frame {
    scale: f32,
    upload: Option<Duration>,
    status: Option<String>,
    preview: Option<Bounds<Pixels>>,
    scene: Option<Arc<SceneSnapshot>>,
    hit: Hitbox,
    theme: HtmlTheme,
    backend: Rc<GpuiBackend>,
    viewport: Viewport,
    transform: Transform,
    interaction: Rc<RefCell<Interaction>>,
}

impl Element for HtmlView {
    type RequestLayoutState = Div;
    type PrepaintState = Frame;

    fn id(&self) -> Option<ElementId> {
        Some(ElementId::NamedInteger(
            format!("html-{}", self.session.entity_id().as_u64()).into(),
            self.tab,
        ))
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Div) {
        let started = Instant::now();
        // Use Kit's native focus registration and tab order for this single
        // element. Its content never participates in the outer layout.
        let mut host = div()
            .track_focus(&self.session.read(cx).focus_handle())
            .key_context("HtmlPreview");
        *host.style() = std::mem::take(&mut self.style);
        let layout =
            host.interactivity()
                .request_layout(id, inspector, window, cx, |style, window, cx| {
                    window.request_layout(style, [], cx)
                });
        self.session.read(cx).record_ui_task(started);
        (layout, host)
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        host: &mut Div,
        window: &mut Window,
        cx: &mut App,
    ) -> Frame {
        let started = Instant::now();
        let tab = self.tab;
        let session = self.session.read(cx);
        let generation = session.generation(tab);
        let visible = matches!(
            session.state(tab),
            Some(TabState::Loading | TabState::Active)
        );
        let scene = session.scene(tab);
        let miniature = scene.is_none().then(|| session.thumbnail(tab)).flatten();
        let mut preview = None;
        let view = session.viewport(tab);
        let status = scene.is_none().then(|| {
            session.error(tab).map_or_else(
                || "正在排版…".to_owned(),
                |error| format!("预览失败 · {error}"),
            )
        });
        let theme = theme::snapshot(cx, session.reader(tab));
        let budget = session.gpu_budget();
        let has_selection = session.selection(tab).is_some();
        let scale = window.scale_factor();
        let viewport = scene
            .as_ref()
            .map_or(view, |s| session.display_viewport(tab, s));
        let transform = Transform::for_view(bounds, viewport);
        let clip = bounds.intersect(&window.content_mask().bounds);
        let hit = host.interactivity().prepaint(
            id,
            inspector,
            bounds,
            bounds.size,
            window,
            cx,
            |_, _, hit, window, _| {
                hit.unwrap_or_else(|| window.insert_hitbox(bounds, HitboxBehavior::Normal))
            },
        );

        // Replacement documents can reuse the tab ID between consecutive frames.
        // Their layout, edit buffer and Kit participant must start fresh.
        let state_id = match generation {
            Some(id) => ElementId::NamedInteger("html-state".into(), id),
            None => ElementId::Name("html-detached".into()),
        };
        let state = window.use_keyed_state(state_id, cx, |window, cx: &mut Context<Local>| {
            cx.on_release_in(window, |state, window, _| {
                state.images.retain(&Default::default(), window);
            })
            .detach();
            cx.observe(&self.session, |_, _, cx| cx.notify()).detach();
            Local {
                last_layout: None,
                prepared: None,
                selection: selection::participant(tab, generation, self.session.downgrade(), cx),
                interaction: Default::default(),
                images: Images::default(),
            }
        });
        state.update(cx, |state, cx| {
            let key = (bounds.size, scale, view.zoom, theme.clone());
            if !visible {
                state.last_layout = None;
            } else if !bounds.is_empty() && state.last_layout.as_ref() != Some(&key) {
                state.last_layout = Some(key);
                state.prepared = None;
                let session = self.session.downgrade();
                let colors = theme.clone();
                window.defer(cx, move |_, cx| {
                    if let Some(session) = session.upgrade()
                        && session.read(cx).generation(tab) == generation
                    {
                        session.update(cx, |s, cx| {
                            s.resize(
                                tab,
                                bounds.size.width.into(),
                                bounds.size.height.into(),
                                scale,
                                colors,
                                cx,
                            )
                        });
                    }
                });
            }
            let backend = if let Some(scene) = &scene {
                let projection = Projection {
                    bounds,
                    clip,
                    transform,
                    scale,
                    budget,
                };
                let backend =
                    Prepared::get_or_prepare(&mut state.prepared, scene, projection, || {
                        GpuiBackend::prepare(
                            scene,
                            transform,
                            clip,
                            &mut state.images,
                            budget,
                            window,
                            cx,
                        )
                    });
                if self.selectable {
                    if state.selection.has_local_selection(cx) != has_selection {
                        state.selection.set_local_selection(has_selection, cx);
                    }
                    let v = viewport;
                    let scroll = point(px(-v.scroll_x * v.zoom), px(-v.scroll_y * v.zoom));
                    backend
                        .lines
                        .register(&state.selection, hit.clone(), scroll, window, cx);
                }
                backend
            } else if let Some(small) = &miniature {
                // Loading-only. No selection registration, handlers, semantic
                // nodes or first-visible acknowledgement for a thumbnail.
                let mut v = small.viewport;
                v.zoom = v
                    .zoom
                    .min(f32::from(bounds.size.width) / v.width)
                    .min(f32::from(bounds.size.height) / v.height);
                let extent = size(px(v.width * v.zoom), px(v.height * v.zoom));
                let b = Bounds::new(
                    bounds.center() - point(extent.width / 2., extent.height / 2.),
                    extent,
                );
                preview = Some(b);
                let projection = Projection {
                    bounds: b,
                    clip: clip.intersect(&b),
                    transform: Transform::for_view(b, v),
                    scale,
                    budget,
                };
                Prepared::get_or_prepare(&mut state.prepared, small, projection, || {
                    GpuiBackend::prepare(
                        small,
                        projection.transform,
                        projection.clip,
                        &mut state.images,
                        budget,
                        window,
                        cx,
                    )
                })
            } else {
                state.prepared = None;
                state.images.retain(&Default::default(), window);
                Rc::default()
            };
            self.session.read(cx).record_ui_task(started);
            Frame {
                scale,
                upload: state.images.take_upload(),
                status,
                preview,
                scene,
                hit,
                theme,
                backend,
                viewport,
                transform,
                interaction: state.interaction.clone(),
            }
        })
    }

    fn paint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        host: &mut Div,
        frame: &mut Frame,
        window: &mut Window,
        cx: &mut App,
    ) {
        if bounds.intersect(&frame.hit.content_mask.bounds).is_empty() {
            return;
        }
        let paint_started = Instant::now();
        host.interactivity().paint(
            id,
            inspector,
            bounds,
            Some(&frame.hit),
            window,
            cx,
            |_, window, cx| {
                window.with_content_mask(Some(ContentMask { bounds }), |window| {
                    window.paint_quad(fill(bounds, rgba(frame.theme.background)));
                    let Some(scene) = &frame.scene else {
                        if let Some(b) = frame.preview {
                            window.paint_quad(outline(
                                b.dilate(px(1.)),
                                rgba(frame.theme.border),
                                BorderStyle::Solid,
                            ));
                            window.with_content_mask(Some(ContentMask { bounds: b }), |window| {
                                frame.backend.paint(None, None, &frame.theme, window, cx);
                            });
                        } else if let Some(status) = &frame.status {
                            paint::placeholder(
                                bounds,
                                Corners::default(),
                                status,
                                &paint::Placeholder::new(255),
                                &frame.theme,
                                window,
                                cx,
                            );
                        }
                        return;
                    };
                    let header = scene.header;
                    let selected = self.session.read(cx).selection(self.tab);
                    let matches = self.session.read(cx).find_matches(self.tab);
                    frame
                        .backend
                        .paint(selected, matches.as_deref(), &frame.theme, window, cx);
                    let submitted = Instant::now();
                    let target = input::Target {
                        session: self.session.downgrade(),
                        state: frame.interaction.clone(),
                        scene: scene.clone(),
                        viewport: frame.viewport,
                        lines: frame.backend.lines.clone(),
                        selectable: self.selectable,
                        hit: frame.hit.clone(),
                        transform: frame.transform,
                    };
                    target.bind(&frame.theme, window, cx);
                    self.session.update(cx, |s, _| {
                        s.frame_submitted(header, paint_started, submitted, frame.upload.take());
                    });
                });
            },
        );
    }

    fn a11y_role(&self) -> Option<Role> {
        Some(Role::Document)
    }

    fn a11y_synthetic_children(&mut self, frame: &mut Frame, builder: &mut A11ySubtreeBuilder) {
        let Some(scene) = frame.scene.as_ref() else {
            return;
        };
        builder.parent_node().set_label(if scene.title.is_empty() {
            "HTML 预览"
        } else {
            scene.title.as_str()
        });
        // AccessKit receives physical bounds, just like GPUI's parent node.
        let device = |p: Pixels| f64::from(f32::from(p) * frame.scale);
        let clip = frame.hit.bounds.intersect(&frame.hit.content_mask.bounds);
        let mut controls = std::collections::HashSet::new();
        for (i, hit) in scene.hits.iter().enumerate() {
            let role = match hit.kind {
                SemanticKind::Link => Role::Link,
                SemanticKind::Button => Role::Button,
                SemanticKind::Image => Role::Image,
                SemanticKind::Input => Role::TextInput,
                SemanticKind::Text => Role::Label,
                SemanticKind::Other => continue,
            };
            let b = frame
                .transform
                .bounds(hit.rect)
                .intersect(&frame.transform.bounds(hit.clip))
                .intersect(&clip);
            if b.is_empty() {
                continue;
            }
            if role != Role::Label && !controls.insert(hit.node) {
                continue;
            }
            let mut node = accesskit::Node::new(role);
            let label = if hit.label.is_empty() {
                &hit.id
            } else {
                &hit.label
            };
            node.set_label(label.as_str());
            node.set_bounds(accesskit::Rect {
                x0: device(b.left()),
                y0: device(b.top()),
                x1: device(b.right()),
                y1: device(b.bottom()),
            });
            let id = builder.synthetic_node_id((hit.node, i));
            builder.push_child(id, node);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Arc, Bounds, GpuiBackend, Prepared, Projection, Rc, SceneSnapshot, Transform, Viewport,
        point, px, size,
    };

    #[test]
    fn unchanged_projection_reuses_prepared_lines_without_shaping_again() {
        let scene = Arc::new(SceneSnapshot::default());
        let bounds = Bounds::new(point(px(4.), px(6.)), size(px(800.), px(600.)));
        let projection = Projection {
            bounds,
            clip: bounds,
            transform: Transform::for_view(bounds, scene.viewport),
            scale: 1.,
            budget: 1024,
        };
        let mut cache = None;
        let first = Prepared::get_or_prepare(&mut cache, &scene, projection, GpuiBackend::default);
        let again = Prepared::get_or_prepare(&mut cache, &scene.clone(), projection, || {
            panic!("a selection repaint must not invoke prepare")
        });
        assert!(Rc::ptr_eq(&first, &again));
        assert!(Rc::ptr_eq(&first.lines, &again.lines));
        assert_eq!(Arc::strong_count(&scene), 1);

        let replacement = Arc::new(SceneSnapshot::default());
        assert_eq!(replacement.header, scene.header);
        let new =
            Prepared::get_or_prepare(&mut cache, &replacement, projection, GpuiBackend::default);
        assert!(!Rc::ptr_eq(&first, &new));

        let moved = Viewport {
            scroll_y: 12.,
            ..scene.viewport
        };
        for changed in [
            Projection {
                clip: bounds.dilate(px(-2.)),
                ..projection
            },
            Projection {
                bounds: bounds.dilate(px(2.)),
                ..projection
            },
            Projection {
                scale: 1.5,
                ..projection
            },
            Projection {
                transform: Transform::for_view(bounds, moved),
                ..projection
            },
            Projection {
                budget: 512,
                ..projection
            },
        ] {
            let original =
                Prepared::get_or_prepare(&mut cache, &scene, projection, GpuiBackend::default);
            let rebuilt =
                Prepared::get_or_prepare(&mut cache, &scene, changed, GpuiBackend::default);
            assert!(!Rc::ptr_eq(&original, &rebuilt));
        }
    }
}
