use super::{
    editor::{Editor, NativeInput},
    paint::Transform,
    scroll::Thumb,
    selection::Lines,
};
use crate::HtmlSession;
use gpui_html_protocol::{
    HitRegion, HtmlTheme, NodeKey, SceneHeader, SceneSnapshot, SemanticKind, Viewport,
};
use gpui_kit::*;
use std::{cell::RefCell, rc::Rc, sync::Arc};
use unicode_segmentation::UnicodeSegmentation;

/// The text index inserts a newline between logical blocks, never for a soft wrap.
fn expand_click(text: &str, at: usize, clicks: usize) -> Option<std::ops::Range<usize>> {
    if clicks < 2 || !text.is_char_boundary(at) {
        return None;
    }
    let start = text[..at].rfind('\n').map_or(0, |i| i + 1);
    let end = text[at..].find('\n').map_or(text.len(), |i| at + i);
    if start == end {
        return None;
    }
    if clicks >= 3 {
        return Some(start..end);
    }
    // A caret on the right edge of a word can land just before whitespace.
    let mut previous = None;
    for (i, word) in text[start..end].split_word_bound_indices() {
        let range = start + i..start + i + word.len();
        if at < range.end {
            if at == range.start && word.trim().is_empty() && previous.is_some() {
                return previous;
            }
            return Some(range);
        }
        previous = Some(range);
    }
    previous
}

#[derive(Default)]
pub(crate) struct Interaction {
    press: Option<Press>,
    pub(super) focused: Option<NodeKey>,
    pub(super) editor: Option<Editor>,
}

struct Press {
    header: SceneHeader,
    viewport: Viewport,
    start: Point<Pixels>,
    node: Option<NodeKey>,
    anchor: Option<usize>,
    thumb: Option<(Thumb, Viewport)>,
    dragged: bool,
}

#[derive(Clone)]
pub(crate) struct Target {
    pub session: WeakEntity<HtmlSession>,
    pub state: Rc<RefCell<Interaction>>,
    pub scene: Arc<SceneSnapshot>,
    pub viewport: Viewport,
    pub lines: Rc<Lines>,
    pub selectable: bool,
    pub hit: Hitbox,
    pub transform: Transform,
}

impl Target {
    /// Closures are attached to the frame that established the hit regions.
    /// A replacement document never inherits an input, even at the same point.
    pub(super) fn current(&self, cx: &App) -> Option<Entity<HtmlSession>> {
        let session = self.session.upgrade()?;
        let header = self.scene.header;
        (session.read(cx).scene(header.stamp.tab)?.header == header).then_some(session)
    }

    fn hit_at(&self, position: Point<Pixels>) -> Option<&HitRegion> {
        let (x, y) = self.transform.inverse(position);
        self.scene.hit(x, y)
    }

    fn focused(&self) -> Option<&HitRegion> {
        let node = self.state.borrow().focused?;
        self.scene.hits.iter().find(|hit| hit.node == node)
    }

    fn controls(&self) -> impl Iterator<Item = &HitRegion> {
        let mut seen = std::collections::HashSet::new();
        self.scene.hits.iter().filter(move |hit| {
            matches!(
                hit.kind,
                SemanticKind::Button | SemanticKind::Input | SemanticKind::Link
            ) && self.hit.bounds.intersects(
                &self
                    .transform
                    .bounds(hit.rect)
                    .intersect(&self.transform.bounds(hit.clip)),
            ) && seen.insert(hit.node)
        })
    }

    fn move_focus(
        &self,
        next: Option<&HitRegion>,
        session: &mut HtmlSession,
        cx: &mut Context<HtmlSession>,
    ) {
        let tab = self.scene.header.stamp.tab;
        let mut state = self.state.borrow_mut();
        if state.focused == next.map(|hit| hit.node) {
            return;
        }
        if let Some(old) = state
            .focused
            .take()
            .filter(|old| self.scene.hits.iter().any(|hit| hit.node == *old))
            && session.is_interactive(tab)
        {
            if let Some(editor) = state.editor.take() {
                session.input(tab, old, "change".into(), editor.value, cx);
            }
            session.input(tab, old, "blur".into(), String::new(), cx);
        }
        state.editor = None;
        if let Some(hit) = next {
            state.focused = Some(hit.node);
            if session.is_interactive(tab) {
                if hit.kind == SemanticKind::Input {
                    state.editor = Some(Editor::new(&hit.label));
                }
                session.input(tab, hit.node, "focus".into(), String::new(), cx);
            }
        }
        cx.notify();
    }

    pub fn bind(self, colors: &HtmlTheme, window: &mut Window, cx: &mut App) {
        let Some(session) = self.session.upgrade() else {
            return;
        };
        let focus = session.read(cx).focus_handle();
        let tab = self.scene.header.stamp.tab;
        let cursor = match self.hit_at(window.mouse_position()).map(|h| h.kind) {
            Some(SemanticKind::Link | SemanticKind::Button) => CursorStyle::PointingHand,
            Some(SemanticKind::Input | SemanticKind::Text) if self.selectable => CursorStyle::IBeam,
            _ => CursorStyle::Arrow,
        };
        window.set_cursor_style(cursor, &self.hit);
        if focus.is_focused(window) {
            let accent = rgba(colors.focus);
            let mut subtle = accent;
            subtle.a *= 0.35;
            window.paint_quad(outline(self.hit.bounds, subtle, BorderStyle::default()));
            if let Some(hit) = self.focused() {
                let bounds = self
                    .transform
                    .bounds(hit.rect)
                    .intersect(&self.transform.bounds(hit.clip));
                if !bounds.is_empty() {
                    let mut bg: Hsla = accent.into();
                    bg.a = 0.;
                    window.paint_quad(quad(
                        bounds.dilate(px(1.5)),
                        Corners::all(px(5.)),
                        bg,
                        Edges::all(px(2.)),
                        accent,
                        BorderStyle::Solid,
                    ));
                    if hit.kind == SemanticKind::Input && session.read(cx).is_interactive(tab) {
                        NativeInput::install(
                            self.clone(),
                            hit.node,
                            bounds,
                            &focus,
                            colors,
                            window,
                            cx,
                        );
                    }
                }
            }
        }
        for thumb in Thumb::visible(self.hit.bounds, &self.scene, self.viewport) {
            let mut tint = rgba(colors.muted);
            tint.a *= 0.55;
            window.paint_quad(fill(thumb.bounds, tint).corner_radii(px(4.)));
        }
        let target = self.clone();
        window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
            if phase.bubble() && event.button == MouseButton::Left && target.hit.is_hovered(window)
            {
                target.down(event, window, cx);
            }
        });
        let target = self.clone();
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
            if phase.bubble() && event.dragging() && target.hit.is_hovered(window) {
                target.drag(event.position, cx);
            }
        });
        let target = self.clone();
        window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
            if phase.bubble() && event.button == MouseButton::Left {
                target.up(event.position, window, cx);
            }
        });
        let target = self.clone();
        window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
            if phase.bubble()
                && target.hit.should_handle_scroll(window)
                && target.hit.is_hovered_at(event.position, window)
            {
                target.scroll(event, cx);
            }
        });
        let target = self.clone();
        let key_focus = focus.clone();
        window.on_key_event(move |event: &KeyDownEvent, phase, window, cx| {
            if phase.bubble() && key_focus.is_focused(window) && target.key(event, window, cx) {
                cx.stop_propagation();
                window.prevent_default();
            }
        });
        window.on_key_event(move |event: &KeyUpEvent, phase, window, cx| {
            if phase.bubble()
                && focus.is_focused(window)
                && let Some(session) = self.current(cx)
                && session.read(cx).is_interactive(tab)
                && let Some(hit) = self.focused()
            {
                session.update(cx, |s, cx| {
                    s.input(
                        tab,
                        hit.node,
                        "keyup".into(),
                        event.keystroke.key.clone(),
                        cx,
                    )
                });
            }
        });
    }

    fn down(&self, event: &MouseDownEvent, window: &mut Window, cx: &mut App) {
        let Some(session) = self.current(cx) else {
            return;
        };
        let tab = self.scene.header.stamp.tab;
        session.read(cx).focus_handle().focus(window, cx);
        let thumb = Thumb::visible(self.hit.bounds, &self.scene, self.viewport)
            .find(|t| t.bounds.dilate(px(2.)).contains(&event.position));
        let hit = self.hit_at(event.position);
        let anchor = self
            .selectable
            .then(|| self.lines.offset(event.position))
            .flatten();
        let expanded = anchor
            .filter(|_| hit.is_some_and(|h| h.kind == SemanticKind::Text))
            .and_then(|at| expand_click(&self.scene.text, at, event.click_count));
        self.state.borrow_mut().press = Some(Press {
            header: self.scene.header,
            viewport: self.viewport,
            start: event.position,
            node: hit.map(|h| h.node),
            anchor,
            thumb: thumb.map(|t| (t, self.viewport)),
            dragged: expanded.is_some(),
        });
        if thumb.is_none() {
            session.update(cx, |s, cx| {
                self.move_focus(
                    hit.filter(|h| {
                        matches!(
                            h.kind,
                            SemanticKind::Button | SemanticKind::Input | SemanticKind::Link
                        )
                    }),
                    s,
                    cx,
                );
                if self.selectable {
                    s.select(tab, expanded, cx);
                }
            });
        }
        cx.stop_propagation();
    }

    fn drag(&self, pos: Point<Pixels>, cx: &mut App) {
        let Some(session) = self.current(cx) else {
            return;
        };
        let mut state = self.state.borrow_mut();
        let Some(press) = &mut state.press else {
            return;
        };
        if press.header.stamp != self.scene.header.stamp {
            return;
        }
        let tab = press.header.stamp.tab;
        if let Some((thumb, v)) = press.thumb {
            let (x, y) = thumb.drag(press.start, v, pos);
            session.update(cx, |s, cx| s.scroll_to(tab, x, y, cx));
        } else {
            if (press.start.x - pos.x).abs() + (press.start.y - pos.y).abs() < px(3.) {
                return;
            }
            press.dragged = true;
            if let (Some(a), Some(b)) = (press.anchor, self.lines.offset(pos)) {
                let range = a.min(b)..a.max(b);
                if self.scene.text.get(range.clone()).is_some() {
                    session.update(cx, |s, cx| {
                        s.select(tab, (!range.is_empty()).then_some(range), cx)
                    });
                }
            }
        }
        cx.stop_propagation();
    }

    fn up(&self, pos: Point<Pixels>, window: &Window, cx: &mut App) {
        let Some(press) = self.state.borrow_mut().press.take() else {
            return;
        };
        if press.header.stamp != self.scene.header.stamp
            || press.header.scroll_epoch != self.scene.header.scroll_epoch
            || press.viewport != self.viewport
            || press.thumb.is_some()
            || press.dragged
            || !self.hit.is_hovered(window)
        {
            return;
        }
        if let Some(hit) = self.hit_at(pos)
            && Some(hit.node) == press.node
            && let Some(session) = self.current(cx)
        {
            let header = self.scene.header;
            session.update(cx, |s, cx| {
                s.click(header.stamp.tab, header, hit.clone(), cx)
            });
            cx.stop_propagation();
        }
    }

    fn scroll(&self, event: &ScrollEvent, cx: &mut App) {
        let Some(session) = self.current(cx) else {
            return;
        };
        let tab = self.scene.header.stamp.tab;
        let v = session.read(cx).viewport(tab);
        let delta = event.delta.pixel_delta(px(32.));
        let mut dx = -f32::from(delta.x) / v.zoom;
        let mut dy = -f32::from(delta.y) / v.zoom;
        if event.modifiers.shift && dx == 0. {
            std::mem::swap(&mut dx, &mut dy);
        }
        if !session.read(cx).is_interactive(tab)
            && let Some(hit) = self.hit_at(event.position)
            && hit.nested_scroll
        {
            session.update(cx, |s, cx| s.scroll_nested(tab, hit.node, dx, dy, cx));
        } else {
            let x = (v.scroll_x + dx).clamp(0., (self.scene.doc_width - v.width).max(0.));
            let y = (v.scroll_y + dy).clamp(0., (self.scene.doc_height - v.height).max(0.));
            if x == v.scroll_x && y == v.scroll_y {
                return;
            }
            session.update(cx, |s, cx| s.scroll_to(tab, x, y, cx));
        }
        cx.stop_propagation();
    }

    fn key(&self, event: &KeyDownEvent, window: &mut Window, cx: &mut App) -> bool {
        let Some(session) = self.current(cx) else {
            return false;
        };
        let header = self.scene.header;
        let tab = header.stamp.tab;
        let key = event.keystroke.key.as_str();
        let modifiers = event.keystroke.modifiers;
        let primary = modifiers.secondary(cx);
        if modifiers.alt || event.prefer_character_input {
            return false;
        }
        session.update(cx, |s, cx| {
            let v = s.viewport(tab);
            if key == "tab" {
                let current = self.state.borrow().focused;
                let mut controls: Vec<_> = self.controls().collect();
                if modifiers.shift {
                    controls.reverse();
                }
                let index = controls
                    .iter()
                    .position(|h| Some(h.node) == current)
                    .map_or(0, |i| i + 1);
                let next = controls.get(index).copied();
                self.move_focus(next, s, cx);
                return next.is_some();
            }
            if let Some(hit) = self.focused() {
                if key == "escape" {
                    self.move_focus(None, s, cx);
                    return true;
                }
                if s.is_interactive(tab) {
                    s.input(tab, hit.node, "keydown".into(), key.to_owned(), cx);
                    if let Some(editor) = &mut self.state.borrow_mut().editor {
                        return editor.key(&event.keystroke, hit.node, tab, s, window, cx);
                    }
                }
                if matches!(key, "enter" | "space") {
                    s.click(tab, header, hit.clone(), cx);
                    return true;
                }
            }
            match (primary, key) {
                (true, "c") if self.selectable && s.selection(tab).is_some() => s.copy(tab, cx),
                (true, "a") if self.selectable => s.select(tab, Some(0..self.scene.text.len()), cx),
                (true, "f") => s.request_find(tab, cx),
                (true, "=" | "+" | "-" | "0") => {
                    let ratio = match key {
                        "-" => v.zoom - 0.1,
                        "0" => 1.,
                        _ => v.zoom + 0.1,
                    };
                    return s.set_zoom(tab, ratio.clamp(0.5, 3.), cx).is_ok();
                }
                (false, "escape") if s.selection(tab).is_some() => s.select(tab, None, cx),
                (
                    false,
                    "pageup" | "pagedown" | "home" | "end" | "up" | "down" | "left" | "right"
                    | "space",
                ) => {
                    let (mut x, mut y) = (v.scroll_x, v.scroll_y);
                    match key {
                        "up" => y -= 40.,
                        "down" => y += 40.,
                        "left" => x -= 40.,
                        "right" => x += 40.,
                        "home" => y = 0.,
                        "end" => y = self.scene.doc_height,
                        "pageup" => y -= v.height * 0.9,
                        _ => y += v.height * 0.9,
                    }
                    s.scroll_to(tab, x, y, cx);
                }
                _ => return false,
            }
            true
        })
    }
}

#[cfg(test)]
mod tests {
    use super::expand_click;

    #[test]
    fn multiple_clicks_preserve_graphemes_and_logical_paragraphs() {
        let text = "first\nété e\u{301}clat 👩‍💻\nlast";
        let pos = text.find("clat").unwrap();
        assert_eq!(expand_click(text, pos, 1), None);
        assert_eq!(&text[expand_click(text, pos, 2).unwrap()], "e\u{301}clat");
        assert_eq!(
            &text[expand_click(text, pos + 4, 2).unwrap()],
            "e\u{301}clat"
        );
        assert_eq!(
            &text[expand_click(text, pos, 3).unwrap()],
            "été e\u{301}clat 👩‍💻"
        );
        assert_eq!(&text[expand_click(text, text.len(), 2).unwrap()], "last");
    }
}
