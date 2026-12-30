//! Input composition is owned by the focused native view. Only the final
//! committed value is dispatched to the trusted helper's input listener.
use super::input::Target;
use crate::HtmlSession;
use gpui_html_protocol::{HtmlTheme, NodeKey, TabId};
use gpui_kit::*;
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;

pub(super) struct Editor {
    pub value: String,
    selected: Range<usize>,
    marked: Option<Range<usize>>,
}

fn byte_index(text: &str, utf16: usize) -> usize {
    let mut units = 0;
    for (i, c) in text.char_indices() {
        units += c.len_utf16();
        if units > utf16 {
            return i;
        }
    }
    text.len()
}

fn bytes(text: &str, range: Range<usize>) -> Range<usize> {
    byte_index(text, range.start)..byte_index(text, range.end.max(range.start))
}

fn utf16(text: &str, range: Range<usize>) -> Range<usize> {
    text[..range.start].encode_utf16().count()..text[..range.end].encode_utf16().count()
}

impl Editor {
    pub fn new(value: &str) -> Self {
        Self {
            value: value.to_owned(),
            selected: value.len()..value.len(),
            marked: None,
        }
    }

    fn replace(
        &mut self,
        requested: Option<Range<usize>>,
        text: &str,
        composition: bool,
        cursor: Option<Range<usize>>,
    ) {
        let range = requested
            .map(|r| bytes(&self.value, r))
            .or_else(|| self.marked.take())
            .unwrap_or_else(|| self.selected.clone());
        let start = range.start;
        let replacement = text.replace(['\r', '\n'], "");
        self.value.replace_range(range, &replacement);
        let end = start + replacement.len();
        self.selected = cursor
            .map(|r| {
                let sub = bytes(&replacement, r);
                start + sub.start..start + sub.end
            })
            .unwrap_or(end..end);
        self.marked = composition.then_some(start..end);
    }

    pub fn key(
        &mut self,
        key: &Keystroke,
        node: NodeKey,
        tab: TabId,
        session: &mut HtmlSession,
        window: &mut Window,
        cx: &mut Context<HtmlSession>,
    ) -> bool {
        if self.marked.is_some() {
            return false;
        }
        let prev = self.value[..self.selected.start]
            .grapheme_indices(true)
            .next_back()
            .map_or(0, |(i, _)| i);
        let next = self.selected.end
            + self.value[self.selected.end..]
                .graphemes(true)
                .next()
                .map_or(0, str::len);
        let mut input = false;
        match (key.modifiers.secondary(cx), key.key.as_str()) {
            (true, "a") => self.selected = 0..self.value.len(),
            (true, "c" | "x") if !self.selected.is_empty() => {
                cx.write_to_clipboard(ClipboardItem::new_string(
                    self.value[self.selected.clone()].to_owned(),
                ));
                if key.key == "x" {
                    self.replace(None, "", false, None);
                    input = true;
                }
            }
            (false, "left" | "right" | "home" | "end") => {
                let index = match key.key.as_str() {
                    "left" if !self.selected.is_empty() => self.selected.start,
                    "right" if !self.selected.is_empty() => self.selected.end,
                    "left" => prev,
                    "right" => next,
                    "home" => 0,
                    _ => self.value.len(),
                };
                self.selected = index..index;
            }
            (false, "backspace" | "delete") => {
                if self.selected.is_empty() {
                    if key.key == "backspace" {
                        self.selected.start = prev;
                    } else {
                        self.selected.end = next;
                    }
                }
                self.replace(None, "", false, None);
                input = true;
            }
            (false, "enter") => session.input(tab, node, "change".into(), self.value.clone(), cx),
            _ => return false,
        }
        if input {
            session.input(tab, node, "input".into(), self.value.clone(), cx);
            window.notify_text_input_changed(&session.focus_handle());
        } else {
            window.notify_text_selection_changed(&session.focus_handle());
        }
        cx.notify();
        true
    }
}

pub(super) struct NativeInput {
    target: Target,
    node: NodeKey,
    bounds: Bounds<Pixels>,
    line: ShapedLine,
    origin: Point<Pixels>,
}

impl NativeInput {
    pub fn install(
        target: Target,
        node: NodeKey,
        bounds: Bounds<Pixels>,
        focus: &FocusHandle,
        theme: &HtmlTheme,
        window: &mut Window,
        cx: &mut App,
    ) {
        let (line, origin) = {
            let state = target.state.borrow();
            let Some(editor) = &state.editor else { return };
            let mut run = window.text_style().to_run(editor.value.len());
            run.font = font(theme.font.clone());
            run.color = rgba(theme.foreground).into();
            let line = window.text_system().shape_line(
                editor.value.replace(['\r', '\n'], " ").into(),
                px(14. * target.scene.viewport.zoom),
                &[run],
                None,
            );
            let caret = line.x_for_index(editor.selected.end);
            let x = (bounds.left() + px(4.)).min(bounds.right() - caret - px(3.));
            let origin = point(x, bounds.top());
            window.with_content_mask(Some(ContentMask { bounds }), |window| {
                window.paint_quad(fill(bounds, rgba(theme.background)));
                let left = |i| origin.x + line.x_for_index(i);
                if !editor.selected.is_empty() {
                    window.paint_quad(fill(
                        Bounds::from_corners(
                            point(left(editor.selected.start), bounds.top()),
                            point(left(editor.selected.end), bounds.bottom()),
                        ),
                        rgba(theme.selection),
                    ));
                }
                if line
                    .paint(
                        origin,
                        bounds.size.height,
                        TextAlign::Left,
                        None,
                        window,
                        cx,
                    )
                    .is_err()
                {
                    eprintln!("gpui-html: input text paint failed");
                }
                if let Some(mark) = &editor.marked {
                    window.paint_quad(fill(
                        Bounds::from_corners(
                            point(left(mark.start), bounds.bottom() - px(2.)),
                            point(left(mark.end), bounds.bottom() - px(1.)),
                        ),
                        rgba(theme.focus),
                    ));
                }
                window.paint_quad(fill(
                    Bounds::new(
                        point(x + caret, bounds.top() + px(3.)),
                        size(px(1.), (bounds.size.height - px(6.)).max(px(1.))),
                    ),
                    rgba(theme.foreground),
                ));
            });
            (line, origin)
        };
        window.handle_input(
            focus,
            Self {
                target,
                node,
                bounds,
                line,
                origin,
            },
            cx,
        );
    }

    fn update(
        &self,
        range: Option<Range<usize>>,
        text: &str,
        compose: bool,
        selection: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some(session) = self.target.current(cx) else {
            return;
        };
        let mut state = self.target.state.borrow_mut();
        if state.focused != Some(self.node) {
            return;
        }
        let Some(editor) = &mut state.editor else {
            return;
        };
        editor.replace(range, text, compose, selection);
        session.update(cx, |s, cx| {
            if !compose {
                s.input(
                    self.target.scene.header.stamp.tab,
                    self.node,
                    "input".into(),
                    editor.value.clone(),
                    cx,
                );
            }
            window.notify_text_input_changed(&s.focus_handle());
            cx.notify();
        });
    }
}

impl InputHandler for NativeInput {
    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut App,
    ) -> Option<UTF16Selection> {
        let state = self.target.state.borrow();
        let editor = state.editor.as_ref()?;
        Some(UTF16Selection {
            range: utf16(&editor.value, editor.selected.clone()),
            reversed: false,
        })
    }
    fn marked_text_range(&mut self, _: &mut Window, _: &mut App) -> Option<Range<usize>> {
        let state = self.target.state.borrow();
        let editor = state.editor.as_ref()?;
        Some(utf16(&editor.value, editor.marked.clone()?))
    }
    fn text_for_range(
        &mut self,
        r: Range<usize>,
        adjusted: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut App,
    ) -> Option<String> {
        let state = self.target.state.borrow();
        let text = &state.editor.as_ref()?.value;
        let range = bytes(text, r);
        *adjusted = Some(utf16(text, range.clone()));
        Some(text[range].to_owned())
    }
    fn replace_text_in_range(
        &mut self,
        r: Option<Range<usize>>,
        text: &str,
        w: &mut Window,
        cx: &mut App,
    ) {
        self.update(r, text, false, None, w, cx);
    }
    fn replace_and_mark_text_in_range(
        &mut self,
        r: Option<Range<usize>>,
        text: &str,
        cursor: Option<Range<usize>>,
        w: &mut Window,
        cx: &mut App,
    ) {
        self.update(r, text, true, cursor, w, cx);
    }
    fn unmark_text(&mut self, w: &mut Window, cx: &mut App) {
        let marked = self
            .target
            .state
            .borrow()
            .editor
            .as_ref()
            .and_then(|e| e.marked.as_ref().map(|r| e.value[r.clone()].to_owned()));
        if let Some(text) = marked {
            self.update(None, &text, false, None, w, cx);
        }
    }
    fn bounds_for_range(
        &mut self,
        r: Range<usize>,
        _: &mut Window,
        _: &mut App,
    ) -> Option<Bounds<Pixels>> {
        let range = bytes(&self.line.text, r);
        let start = self.line.x_for_index(range.start);
        let width = (self.line.x_for_index(range.end) - start).max(px(1.));
        Some(Bounds::new(
            self.origin + point(start, px(0.)),
            size(width, self.bounds.size.height),
        ))
    }
    fn character_index_for_point(
        &mut self,
        position: Point<Pixels>,
        _: &mut Window,
        _: &mut App,
    ) -> Option<usize> {
        let offset = self.line.closest_index_for_x(position.x - self.origin.x);
        self.line
            .text
            .get(..offset)
            .map(|s| s.encode_utf16().count())
    }
    fn prefers_ime_for_printable_keys(&mut self, _: &mut Window, _: &mut App) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::{Editor, bytes, utf16};

    #[test]
    fn composition_replaces_marked_text_without_splitting_surrogates() {
        let mut field = Editor::new("X🙂");
        assert_eq!(bytes(&field.value, 2..3), 1..5);
        field.replace(None, "zhong", true, None);
        field.replace(None, "中", true, Some(1..1));
        assert_eq!(field.value, "X🙂中");
        assert_eq!(utf16(&field.value, field.selected.clone()), 4..4);
        field.replace(None, "中文", false, None);
        assert_eq!(field.value, "X🙂中文");
        assert!(field.marked.is_none());
    }
}
