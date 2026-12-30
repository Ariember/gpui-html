use crate::{
    blitz_adapter::{self, LayoutIndex, Policy},
    limits::{validate_dom, validate_html},
    recorder::RecordingBackend,
};
use blitz_html::HtmlDocument;
use gpui_html_protocol::{HtmlError, HtmlTheme, SceneHeader, SceneSnapshot, Viewport};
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
    layout: Option<LayoutIndex>,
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
        validate_view(view)?;
        validate_html(html)?;
        let started = Instant::now();
        let policy = Arc::new(Policy::default());
        let config = blitz_adapter::config(view, theme, policy.clone());
        let html = HtmlDocument::from_html(html, config);
        let mut doc = Self {
            html,
            device: (view.width, view.height),
            theme: theme.clone(),
            epoch: 1,
            generation: None,
            policy,
            started,
            layout: None,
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
        self.layout.as_ref()?.find(query, after)
    }

    pub fn anchor(&self, id: &str) -> Option<f32> {
        self.layout
            .as_ref()?
            .anchors
            .get(id.strip_prefix('#').unwrap_or(id))
            .copied()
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
        if self.generation != Some(key.generation)
            || key.epoch != self.epoch
            || self.layout.is_none()
        {
            return Err(HtmlError::StaleReply);
        }
        if !(dx.is_finite() && dy.is_finite()) {
            return Err(HtmlError::InvalidConfig("scroll".into()));
        }
        let mut target = Some(key.id);
        let mut moved = false;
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
            if matches!(x, Overflow::Scroll | Overflow::Auto) {
                moved |= consume(
                    &mut n.scroll_offset.x,
                    &mut dx,
                    n.final_layout.scroll_width(),
                );
            }
            if matches!(y, Overflow::Scroll | Overflow::Auto) {
                moved |= consume(
                    &mut n.scroll_offset.y,
                    &mut dy,
                    n.final_layout.scroll_height(),
                );
            }
            if dx == 0. && dy == 0. {
                break;
            }
        }
        if moved {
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
            self.html.resolve(self.started.elapsed().as_secs_f64());
            self.layout = Some(LayoutIndex::new(&self.html, view)?);
        }
        Ok(())
    }

    pub fn render(
        &mut self,
        header: SceneHeader,
        view: &Viewport,
        theme: &HtmlTheme,
    ) -> Result<SceneSnapshot, HtmlError> {
        self.resolve(view, theme)?;
        let layout = self.layout.as_ref().expect("resolved layout");
        let (mut scene, paint_state) =
            layout.extract(&self.html, header, self.epoch, *view, theme)?;
        if self.policy.denied.load(Ordering::Relaxed) {
            scene
                .diagnostics
                .push("ResourceDenied: external resources".into());
        }
        blitz_adapter::paint(&self.html, &mut scene, layout, paint_state, theme)?;
        scene.estimated_bytes = RecordingBackend::validate(&scene)?;
        self.generation = Some(header.stamp.generation);
        Ok(scene)
    }
}
