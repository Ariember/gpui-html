use crate::{
    blitz_adapter::{self, LayoutIndex, Policy},
    limits::{validate_dom, validate_html},
    recorder::RecordingBackend,
};
use blitz_html::HtmlDocument;
use gpui_html_protocol::{
    HtmlError, HtmlStageTimingsMs, HtmlTheme, SceneHeader, SceneSnapshot, Viewport,
};
use std::{
    ops::Range,
    sync::{Arc, atomic::Ordering},
    time::Instant,
};

/// Construct, mutate, render and drop on one document thread.
pub struct Document {
    html: HtmlDocument,
    device: (f32, f32),
    theme: HtmlTheme,
    epoch: u64,
    generation: Option<u64>,
    policy: Arc<Policy>,
    started: Instant,
    timings: HtmlStageTimingsMs,
    layout: Option<LayoutIndex>,
    pointer: Option<(gpui_html_protocol::NodeKey, bool)>,
}

fn validate_view(v: &Viewport) -> Result<(), HtmlError> {
    if [v.width, v.height, v.scale]
        .iter()
        .any(|n| !n.is_finite() || *n <= 0.)
        || !v.scroll_x.is_finite()
        || !v.scroll_y.is_finite()
        || !(0.5..=3.).contains(&v.zoom)
        || v.width > 65536.
        || v.height > 65536.
    {
        return Err(HtmlError::InvalidConfig("CSS viewport".into()));
    }
    Ok(())
}

impl Document {
    pub fn new(html: &str, view: &Viewport, theme: &HtmlTheme) -> Result<Self, HtmlError> {
        Self::new_with_resources(
            html,
            view,
            theme,
            |_, _, _| Err(HtmlError::ResourceDenied),
            |_| None,
        )
    }

    /// Resolve authorized author stylesheets and intrinsic image sizes on the
    /// document thread before first layout. No host callback is retained.
    pub fn new_with_resources(
        html: &str,
        view: &Viewport,
        theme: &HtmlTheme,
        stylesheet: impl FnMut(&str, &str, usize) -> Result<String, HtmlError>,
        image_size: impl FnMut(&str) -> Option<(u32, u32)>,
    ) -> Result<Self, HtmlError> {
        validate_view(view)?;
        validate_html(html)?;
        let started = Instant::now();
        let policy = Arc::new(Policy::default());
        policy.pointer_styles.store(
            html.contains(":hover") || html.contains(":active"),
            Ordering::Relaxed,
        );
        let config = blitz_adapter::config(view, theme, policy.clone());
        let mut html = HtmlDocument::from_html(html, config);
        // A raw text child has no element to which the closed-state CSS can
        // apply. Give it a transparent inline wrapper, without parsing markup.
        let direct_text: Vec<_> = html
            .tree()
            .iter()
            .filter_map(|(id, node)| {
                node.text_data()?;
                let parent = node.with(node.parent?);
                (parent.element_data()?.name.local.as_ref() == "details").then_some(id)
            })
            .collect();
        if !direct_text.is_empty() {
            use blitz_dom::{QualName, ns};
            let mut m = html.mutate();
            for id in direct_text {
                let span = m.create_element(QualName::new(None, ns!(html), "span".into()), vec![]);
                m.insert_nodes_before(id, &[span]);
                m.remove_node(id);
                m.append_children(span, &[id]);
            }
        }
        blitz_adapter::svg_dimensions(&mut html)?;
        blitz_adapter::resolve_resources(&mut html, &policy, stylesheet, image_size)?;
        let mut doc = Self {
            html,
            device: (view.width, view.height),
            theme: theme.clone(),
            epoch: 1,
            generation: None,
            policy,
            started,
            timings: HtmlStageTimingsMs {
                parse: Some(started.elapsed().as_millis() as u64),
                ..Default::default()
            },
            layout: None,
            pointer: None,
        };
        doc.resolve(view, theme)?;
        Ok(doc)
    }

    /// Mutating the DOM must be followed by invalidate() before the next frame.
    pub fn html_mut(&mut self) -> &mut HtmlDocument {
        &mut self.html
    }
    pub fn blitz(&mut self) -> &mut blitz_dom::BaseDocument {
        &mut self.html
    }

    /// A script transaction invalidates both the hit targets and the text index.
    pub fn invalidate(&mut self) {
        self.layout = None;
        self.epoch += 1;
    }

    pub fn find(&self, query: &str, after: usize) -> Option<(Range<usize>, f32)> {
        self.layout.as_ref()?.find(&self.html, query, after)
    }

    pub fn anchor(&self, id: &str) -> Option<f32> {
        self.layout.as_ref()?.anchor(&self.html, id)
    }

    /// Restyle only on a change of target or button state. A style update
    /// keeps DOM identity intact so mouse-up can still match mouse-down.
    pub fn pointer_state(&mut self, next: Option<(gpui_html_protocol::NodeKey, bool)>) {
        if !self.policy.pointer_styles.load(Ordering::Relaxed) {
            return;
        }
        let next = next.filter(|(key, _)| {
            self.generation == Some(key.generation)
                && self
                    .html
                    .get_node(key.id)
                    .is_some_and(|n| n.flags.is_in_document())
        });
        if self.pointer == next {
            return;
        }
        for (state, enabled) in [(self.pointer, false), (next, true)] {
            let Some((key, pressed)) = state else {
                continue;
            };
            let mut cursor = Some(key.id);
            while let Some(id) = cursor {
                let Some(n) = self.html.get_node(id) else {
                    break;
                };
                cursor = n.parent;
                if n.element_data().is_none() {
                    continue;
                }
                self.html.snapshot_node_and(id, |n| {
                    if enabled {
                        n.hover();
                        if pressed {
                            n.active();
                        }
                    } else {
                        n.unhover();
                        n.unactive();
                    }
                });
            }
        }
        self.pointer = next;
        self.layout = None;
    }

    pub fn toggle_details(&mut self, key: gpui_html_protocol::NodeKey) -> Result<(), HtmlError> {
        use blitz_dom::{LocalName, QualName, ns};
        if self.generation != Some(key.generation) || key.epoch != self.epoch {
            return Err(HtmlError::StaleReply);
        }
        let owner = self
            .html
            .get_node(key.id)
            .and_then(blitz_adapter::summary_owner)
            .ok_or(HtmlError::StaleReply)?;
        let open = self.html.tree()[owner]
            .element_data()
            .is_some_and(|el| el.attr(LocalName::from("open")).is_some());
        let attr = QualName::new(None, ns!(), "open".into());
        if open {
            self.html.mutate().clear_attribute(owner, attr);
        } else {
            self.html.mutate().set_attribute(owner, attr, "");
        }
        self.invalidate();
        Ok(())
    }

    pub fn layout_epoch(&self) -> u64 {
        self.epoch
    }

    /// Consume positive CSS scroll deltas inside overflow containers. Only
    /// the remainder may change the host's authoritative document offset.
    pub fn scroll_nested(
        &mut self,
        key: gpui_html_protocol::NodeKey,
        mut dx: f32,
        mut dy: f32,
    ) -> Result<(f32, f32), HtmlError> {
        use style::values::computed::Overflow;
        if self.generation != Some(key.generation) || key.epoch != self.epoch {
            return Err(HtmlError::StaleReply);
        }
        let Some(layout) = self.layout.as_ref() else {
            return Err(HtmlError::StaleReply);
        };
        if !(dx.is_finite() && dy.is_finite()) {
            return Err(HtmlError::InvalidConfig("scroll".into()));
        }
        let mut target = Some(key.id);
        let mut needs_rebuild = false;
        while let Some(id) = target {
            let n = self.html.get_node_mut(id).ok_or(HtmlError::StaleReply)?;
            target = n.parent;
            if n.element_data()
                .is_some_and(|e| matches!(e.name.local.as_ref(), "body" | "html"))
            {
                break;
            }
            let Some((x, y)) = n
                .primary_styles()
                .map(|s| (s.clone_overflow_x(), s.clone_overflow_y()))
            else {
                continue;
            };
            let consume = |value: &mut f64, delta: &mut f32, limit: f32| {
                let old = *value;
                *value = (*value + f64::from(*delta)).clamp(0., f64::from(limit.max(0.)));
                *delta -= (*value - old) as f32;
                *value != old
            };
            let mut node_moved = false;
            if matches!(x, Overflow::Scroll | Overflow::Auto) {
                node_moved |= consume(
                    &mut n.scroll_offset.x,
                    &mut dx,
                    n.final_layout.scroll_width(),
                );
            }
            if matches!(y, Overflow::Scroll | Overflow::Auto) {
                node_moved |= consume(
                    &mut n.scroll_offset.y,
                    &mut dy,
                    n.final_layout.scroll_height(),
                );
            }
            if node_moved && !layout.tracks_scroll_node(id) {
                needs_rebuild = true;
            }
            if dx == 0. && dy == 0. {
                break;
            }
        }
        if needs_rebuild {
            let view = Viewport {
                width: self.device.0,
                height: self.device.1,
                ..Viewport::default()
            };
            self.layout = Some(LayoutIndex::new(&self.html, &view)?);
        }
        Ok((dx, dy))
    }

    /// Refresh the geometry before a semantic jump or search, without painting.
    pub fn resolve(&mut self, view: &Viewport, theme: &HtmlTheme) -> Result<(), HtmlError> {
        validate_view(view)?;
        let started = Instant::now();
        let device = (view.width, view.height);
        if self.theme != *theme || self.device != device {
            if self.theme != *theme {
                self.html
                    .remove_user_agent_stylesheet(&blitz_adapter::css(&self.theme));
                self.html
                    .add_user_agent_stylesheet(&blitz_adapter::css(theme));
                self.theme = theme.clone();
            }
            self.html.set_viewport(blitz_adapter::device(view, theme));
            self.device = device;
            self.layout = None;
        }
        if self.layout.is_none() {
            validate_dom(&self.html)?;
            blitz_adapter::route_images(&mut self.html);
            let tables = blitz_adapter::resolve_with_tables(
                &mut self.html,
                self.started.elapsed().as_secs_f64(),
            )?;
            blitz_adapter::reflow(&mut self.html);
            blitz_adapter::finish_tables(&mut self.html, tables);
            self.layout = Some(LayoutIndex::new(&self.html, view)?);
            self.timings.style_layout = Some(started.elapsed().as_millis() as u64);
        }
        Ok(())
    }

    pub fn render(
        &mut self,
        header: SceneHeader,
        view: &Viewport,
        theme: &HtmlTheme,
    ) -> Result<SceneSnapshot, HtmlError> {
        self.render_with_image_sizes(header, view, theme, &mut |_| None)
    }

    /// The host may supply bounded, cached image header lookups to size CSS
    /// background tiles. Rendering itself never opens a file or fetches a URL.
    pub fn render_with_image_sizes(
        &mut self,
        header: SceneHeader,
        view: &Viewport,
        theme: &HtmlTheme,
        sizes: &mut dyn FnMut(&str) -> Option<(u32, u32)>,
    ) -> Result<SceneSnapshot, HtmlError> {
        self.resolve(view, theme)?;
        let extract = Instant::now();
        let layout = self.layout.as_ref().expect("resolved layout");
        let (mut scene, paint_state) =
            layout.extract(&self.html, header, self.epoch, *view, theme)?;
        scene.pointer_styles = self.policy.pointer_styles.load(Ordering::Relaxed);
        if self.policy.denied.load(Ordering::Relaxed) {
            scene
                .diagnostics
                .push("ResourceDenied: external resources".into());
        }
        blitz_adapter::paint(&self.html, &mut scene, layout, paint_state, theme, sizes)?;
        scene.estimated_bytes = RecordingBackend::validate(&scene)?;
        // Reusing a document keeps its latest measured parse and layout costs.
        scene.timings = self.timings;
        scene.timings.extract = Some(extract.elapsed().as_millis() as u64);
        self.generation = Some(header.stamp.generation);
        Ok(scene)
    }
}

#[cfg(test)]
mod tests {
    use super::Document;
    use crate::RecordingBackend;
    use gpui_html_protocol::{DrawOp, HtmlTheme, SceneHeader, Viewport};
    use std::sync::Arc;

    #[test]
    fn scene_carries_document_timings_without_claiming_host_work() {
        let view = Viewport::default();
        let theme = HtmlTheme::default();
        let mut doc = Document::new("<p>sample</p>", &view, &theme).unwrap();
        for _ in 0..2 {
            let scene = doc.render(SceneHeader::default(), &view, &theme).unwrap();
            assert!(scene.timings.parse.is_some());
            assert!(scene.timings.style_layout.is_some());
            assert!(scene.timings.extract.is_some());
            assert_eq!(scene.timings.upload, None);
            assert_eq!(scene.timings.paint, None);
            assert_eq!(scene.timings.first_visible, None);
            assert_eq!(scene.timings.ready_for_input, None);
        }
    }

    #[test]
    fn nested_scroll_reuses_layout_index_and_updates_clip_hit_and_paint() {
        let html = r##"
            <style>
                body { margin: 0; }
                #scroller { overflow: auto; width: 200px; height: 100px; }
                .spacer { height: 220px; }
                .clipper { overflow: hidden; width: 160px; height: 48px; }
                #deep-link { display: block; height: 40px; background: #147a52; color: #ffffff; }
            </style>
            <div id="scroller">
                <div class="spacer">top filler</div>
                <div class="clipper">
                    <a id="deep-link" href="#reached">Reached Link</a>
                </div>
                <div class="spacer">bottom filler</div>
            </div>
        "##;
        let view = Viewport {
            width: 400.,
            height: 300.,
            ..Default::default()
        };
        let theme = HtmlTheme::default();
        let mut doc = Document::new(html, &view, &theme).unwrap();
        let before = doc.render(SceneHeader::default(), &view, &theme).unwrap();
        assert!(!before.hits.iter().any(|h| h.id == "deep-link"));
        assert!(!before.runs.iter().any(|r| r.text.contains("Reached Link")));

        let scroller_key = before
            .hits
            .iter()
            .find(|h| h.id == "scroller")
            .expect("scroller hit")
            .node;
        assert_eq!(doc.scroll_nested(scroller_key, 0., 200.).unwrap(), (0., 0.));

        let after = doc.render(SceneHeader::default(), &view, &theme).unwrap();
        assert!(
            Arc::ptr_eq(&before.text, &after.text),
            "nested scroll should reuse LayoutIndex without rebuilding text"
        );
        assert_eq!(
            RecordingBackend::validate(&after).unwrap(),
            after.estimated_bytes
        );

        let link_hit = after
            .hits
            .iter()
            .find(|h| h.id == "deep-link")
            .expect("scrolled-in link hit");
        assert!(link_hit.rect.y >= 0. && link_hit.rect.y < 100.);
        assert!(link_hit.clip.y >= 0. && link_hit.clip.y + link_hit.clip.height <= 100.5);
        let cx = link_hit.rect.x + link_hit.rect.width * 0.5;
        let cy = link_hit.rect.y + link_hit.rect.height * 0.5;
        assert_eq!(
            after.hit(cx, cy).and_then(|h| h.href.as_deref()),
            Some("#reached")
        );

        let link_run = after
            .runs
            .iter()
            .find(|r| r.text.contains("Reached Link"))
            .expect("scrolled-in link text");
        assert!(link_run.rect.y >= 0. && link_run.rect.y < 100.);

        assert!(
            after.ops.iter().any(|op| matches!(
                op,
                DrawOp::FillRect { color: 0x147a52ff, rect, .. }
                    if (rect.y - link_hit.rect.y).abs() < 1.0
            )),
            "scrolled-in subtree must not be culled by stale subtree_bounds"
        );

        let anchor_y = doc.anchor("#deep-link").expect("scrolled anchor");
        let (_, found_y) = doc.find("Reached Link", 0).expect("scrolled find");
        assert!((anchor_y - link_hit.rect.y).abs() < 1.0);
        assert!((found_y - link_run.rect.y).abs() < 2.0);

        let link_rect = link_hit.rect;
        let link_clip = link_hit.clip;
        let run_rect = link_run.rect;
        doc.invalidate();
        let rebuilt = doc.render(SceneHeader::default(), &view, &theme).unwrap();
        let rebuilt_hit = rebuilt
            .hits
            .iter()
            .find(|h| h.id == "deep-link")
            .expect("rebuilt link hit");
        let rebuilt_run = rebuilt
            .runs
            .iter()
            .find(|r| r.text.contains("Reached Link"))
            .expect("rebuilt link text");
        assert!((rebuilt_hit.rect.x - link_rect.x).abs() < 0.5);
        assert!((rebuilt_hit.rect.y - link_rect.y).abs() < 0.5);
        assert!((rebuilt_hit.clip.x - link_clip.x).abs() < 0.5);
        assert!((rebuilt_hit.clip.y - link_clip.y).abs() < 0.5);
        assert!((rebuilt_hit.clip.height - link_clip.height).abs() < 0.5);
        assert!((rebuilt_run.rect.y - run_rect.y).abs() < 0.5);
    }

    #[test]
    fn multi_level_nested_scroll_and_sticky_follow_ancestor_offsets() {
        let html = r#"
            <style>
                body { margin: 0; }
                #outer { overflow: auto; width: 260px; height: 140px; }
                .outer-spacer { height: 180px; }
                #inner { overflow: auto; width: 220px; height: 100px; }
                .inner-spacer { height: 180px; }
                #nested-btn { display: block; height: 32px; background: #cf222e; color: #ffffff; }
                #sticky-scroller { overflow: auto; width: 240px; height: 140px; }
                .sticky-wrap { width: 700px; height: 600px; }
                .sticky-lead { height: 120px; }
                #sticky-bar {
                    position: sticky;
                    top: 8px;
                    margin-left: 160px;
                    width: 120px;
                    height: 32px;
                    background: #123456;
                    color: #ffffff;
                }
            </style>
            <div id="sticky-scroller">
                <div class="sticky-wrap">
                    <div class="sticky-lead">lead</div>
                    <div id="sticky-bar">Sticky Bar</div>
                </div>
            </div>
            <div id="outer">
                <div class="outer-spacer">outer top</div>
                <div id="inner">
                    <div class="inner-spacer">inner top</div>
                    <button id="nested-btn">Nested Button</button>
                    <div class="inner-spacer">inner bottom</div>
                </div>
                <div class="outer-spacer">outer bottom</div>
            </div>
        "#;
        let view = Viewport {
            width: 500.,
            height: 400.,
            ..Default::default()
        };
        let theme = HtmlTheme::default();
        let mut doc = Document::new(html, &view, &theme).unwrap();
        let initial = doc.render(SceneHeader::default(), &view, &theme).unwrap();
        assert!(!initial.hits.iter().any(|h| h.id == "nested-btn"));

        let sticky_scroller = initial
            .hits
            .iter()
            .find(|h| h.id == "sticky-scroller")
            .expect("sticky scroller")
            .node;
        assert_eq!(
            doc.scroll_nested(sticky_scroller, 100., 200.).unwrap(),
            (0., 0.)
        );

        let outer = initial
            .hits
            .iter()
            .find(|h| h.id == "outer")
            .expect("outer scroller")
            .node;
        assert_eq!(doc.scroll_nested(outer, 0., 180.).unwrap(), (0., 0.));
        let after_outer = doc.render(SceneHeader::default(), &view, &theme).unwrap();
        assert!(Arc::ptr_eq(&initial.text, &after_outer.text));

        let inner = after_outer
            .hits
            .iter()
            .find(|h| h.id == "inner")
            .expect("scrolled-in inner scroller")
            .node;
        assert_eq!(doc.scroll_nested(inner, 0., 170.).unwrap(), (0., 0.));

        let scrolled = doc.render(SceneHeader::default(), &view, &theme).unwrap();
        assert!(Arc::ptr_eq(&initial.text, &scrolled.text));
        assert_eq!(
            RecordingBackend::validate(&scrolled).unwrap(),
            scrolled.estimated_bytes
        );

        // Sticky bar inside #sticky-scroller shifted horizontally by -100 and stuck at y = 8.
        let sticky_hit = scrolled
            .hits
            .iter()
            .find(|h| h.id == "sticky-bar")
            .expect("sticky bar hit");
        assert!(
            (sticky_hit.rect.x - 60.).abs() < 1.5 && (sticky_hit.rect.y - 8.).abs() < 1.5,
            "unexpected sticky bar rect: {:?}",
            sticky_hit.rect
        );
        let sticky_run = scrolled
            .runs
            .iter()
            .find(|r| r.text.contains("Sticky Bar"))
            .expect("sticky bar text");
        assert!(
            (sticky_run.rect.x - sticky_hit.rect.x).abs() < 2.0
                && sticky_run.rect.y >= 8. - 1.
                && sticky_run.rect.y < 40.,
            "sticky text should stay aligned with sticky box: {:?} vs {:?}",
            sticky_run.rect,
            sticky_hit.rect
        );
        assert!(
            scrolled.ops.iter().any(|op| matches!(
                op,
                DrawOp::FillRect { color: 0x123456ff, rect, .. }
                    if (rect.x - sticky_hit.rect.x).abs() < 1.0
                        && (rect.y - sticky_hit.rect.y).abs() < 1.0
            )),
            "painted sticky box should match hit rect"
        );

        // Button inside #outer -> #inner became visible, clipped, painted, and clickable.
        let btn_hit = scrolled
            .hits
            .iter()
            .find(|h| h.id == "nested-btn")
            .expect("double-scrolled button hit");
        let bx = btn_hit.rect.x + btn_hit.rect.width * 0.5;
        let by = btn_hit.rect.y + btn_hit.rect.height * 0.5;
        assert_eq!(
            scrolled.hit(bx, by).map(|h| h.id.as_str()),
            Some("nested-btn")
        );
        assert!(
            scrolled.ops.iter().any(|op| matches!(
                op,
                DrawOp::FillRect { color: 0xcf222eff, rect, .. }
                    if (rect.y - btn_hit.rect.y).abs() < 1.0
            )),
            "double-scrolled button background must be painted"
        );

        let sticky_rect = sticky_hit.rect;
        let btn_rect = btn_hit.rect;
        let btn_clip = btn_hit.clip;
        doc.invalidate();
        let rebuilt = doc.render(SceneHeader::default(), &view, &theme).unwrap();
        let rebuilt_sticky = rebuilt
            .hits
            .iter()
            .find(|h| h.id == "sticky-bar")
            .expect("rebuilt sticky hit");
        let rebuilt_btn = rebuilt
            .hits
            .iter()
            .find(|h| h.id == "nested-btn")
            .expect("rebuilt button hit");
        assert!((rebuilt_sticky.rect.x - sticky_rect.x).abs() < 0.5);
        assert!((rebuilt_sticky.rect.y - sticky_rect.y).abs() < 0.5);
        assert!((rebuilt_btn.rect.x - btn_rect.x).abs() < 0.5);
        assert!((rebuilt_btn.rect.y - btn_rect.y).abs() < 0.5);
        assert!((rebuilt_btn.clip.y - btn_clip.y).abs() < 0.5);
        assert!((rebuilt_btn.clip.height - btn_clip.height).abs() < 0.5);
    }
}
