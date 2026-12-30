//! Input composition is owned by the focused native view. Only the final
//! committed value is dispatched to the trusted helper's input listener.
use super::input::Target;
use crate::HtmlSession;
use gpui_html_protocol::{HtmlError, HtmlTheme, NodeKey, SceneHeader, TabId, Viewport, ipc};
use gpui_kit::*;
use std::ops::Range;
use unicode_segmentation::{GraphemeCursor, UnicodeSegmentation};

pub(super) struct Editor {
    pub value: String,
    selected: Range<usize>,
    reversed: bool,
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
            reversed: false,
            marked: None,
        }
    }

    fn caret(&self) -> usize {
        if self.reversed {
            self.selected.start
        } else {
            self.selected.end
        }
    }

    fn select(&mut self, anchor: usize, caret: usize) {
        self.selected = anchor.min(caret)..anchor.max(caret);
        self.reversed = caret < anchor;
    }

    fn step(&self, forward: bool, by_word: bool) -> usize {
        let index = self.caret();
        let text = self.value.as_str();
        if by_word {
            let mut words = text.unicode_word_indices();
            let target = if forward {
                words.find(|&(i, _)| i > index)
            } else {
                words.rfind(|&(i, _)| i < index)
            };
            return target.map_or(if forward { text.len() } else { 0 }, |(i, _)| i);
        }
        let mut cursor = GraphemeCursor::new(index, text.len(), true);
        let boundary = if forward {
            cursor.next_boundary(text, 0)
        } else {
            cursor.prev_boundary(text, 0)
        };
        boundary
            .expect("complete text supplied to grapheme cursor")
            .unwrap_or(index)
    }

    fn navigate(&mut self, key: &str, by_word: bool, extend: bool) {
        let anchor = if self.reversed {
            self.selected.end
        } else {
            self.selected.start
        };
        let collapse = !extend && !by_word && !self.selected.is_empty();
        let next = match key {
            "left" if collapse => self.selected.start,
            "right" if collapse => self.selected.end,
            "left" | "right" => self.step(key == "right", by_word),
            "home" | "up" => 0,
            "end" | "down" => self.value.len(),
            _ => unreachable!(),
        };
        self.select(if extend { anchor } else { next }, next);
    }

    fn paste(
        &mut self,
        mut text: String,
        node: NodeKey,
        header: SceneHeader,
        viewport: Viewport,
        theme: HtmlTheme,
    ) -> Result<bool, HtmlError> {
        text.retain(|c| !matches!(c, '\r' | '\n'));
        if text.is_empty() {
            return Ok(false);
        }
        // Reject oversized text before copying. The actual wire limit also
        // includes JSON escaping, style, viewport, and the changing counters.
        let bytes = (self.value.len() - self.selected.len()).saturating_add(text.len());
        if bytes > 64 * 1024 {
            return Err(HtmlError::ResourceLimit(format!(
                "input bytes {bytes} > 65536"
            )));
        }
        let caret = self.selected.start + text.len();
        let mut value = self.value.clone();
        value.replace_range(self.selected.clone(), &text);
        let request = ipc::Render {
            header: SceneHeader {
                sequence: u64::MAX,
                scroll_epoch: u64::MAX,
                ..header
            },
            viewport,
            theme,
            event: Some(ipc::ScriptEvent {
                node,
                kind: "change".into(),
                value,
            }),
            find: None,
            ack: Some(u64::MAX),
        };
        // A later "change" must fit too, even if the immediate "input" fits.
        let envelope = ipc::Envelope {
            session: header.stamp.session,
            stamp: header.stamp,
            sequence: header.sequence,
        };
        ipc::Frame::json(envelope, ipc::Kind::Render, &request)?;
        self.value = request.event.unwrap().value;
        self.select(caret, caret);
        Ok(true)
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
        self.reversed = false;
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
        let mut input = false;
        match (key.modifiers.secondary(cx), key.key.as_str()) {
            (true, "a") => self.select(0, self.value.len()),
            (true, "v") => {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text())
                    && let Some(scene) = session.scene(tab)
                {
                    match self.paste(
                        text,
                        node,
                        scene.header,
                        session.viewport(tab),
                        super::theme::snapshot(cx, session.reader(tab)),
                    ) {
                        Ok(changed) => input = changed,
                        Err(error) => session.diagnose(tab, error, cx),
                    }
                }
            }
            (true, "c" | "x") if !self.selected.is_empty() => {
                cx.write_to_clipboard(ClipboardItem::new_string(
                    self.value[self.selected.clone()].to_owned(),
                ));
                if key.key == "x" {
                    self.replace(None, "", false, None);
                    input = true;
                }
            }
            (by_word, "left" | "right" | "home" | "end" | "up" | "down") => {
                self.navigate(&key.key, by_word, key.modifiers.shift);
            }
            (false, "backspace" | "delete") => {
                if self.selected.is_empty() {
                    self.select(self.caret(), self.step(key.key == "delete", false));
                }
                if !self.selected.is_empty() {
                    self.replace(None, "", false, None);
                    input = true;
                }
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
            let caret = line.x_for_index(editor.caret());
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
            reversed: editor.reversed,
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
    use gpui_html_protocol::HtmlError;

    #[test]
    fn shift_arrows_move_the_caret_across_the_fixed_anchor() {
        let mut field = Editor::new("e\u{301}👩‍💻中");
        field.navigate("left", false, false);
        let anchor = field.caret();
        field.navigate("left", false, true);
        assert!(field.reversed);
        assert_eq!(&field.value[field.selected.clone()], "👩‍💻");
        assert_eq!(utf16(&field.value, field.selected.clone()), 2..7);
        field.navigate("left", false, true);
        assert_eq!(field.selected, 0..anchor);
        field.navigate("right", false, true);
        field.navigate("right", false, true);
        assert_eq!(field.selected, anchor..anchor);
        field.navigate("right", false, true);
        assert!(!field.reversed);
        assert_eq!(&field.value[field.selected.clone()], "中");
        field.navigate("left", false, false);
        assert_eq!(field.selected, anchor..anchor);
        field.navigate("home", false, true);
        assert_eq!(field.caret(), 0);
        field.navigate("end", true, true);
        assert_eq!(field.selected, anchor..field.value.len());
    }

    #[test]
    fn word_navigation_extends_and_replaces_a_reversed_selection_with_ime_text() {
        let mut field = Editor::new("one  café three");
        field.navigate("left", true, false);
        assert_eq!(&field.value[field.caret()..], "three");
        field.navigate("left", true, true);
        assert_eq!(&field.value[field.selected.clone()], "café ");
        field.navigate("right", true, true);
        assert!(field.selected.is_empty());
        field.navigate("left", true, true);
        field.replace(None, "ni", true, Some(1..1));
        assert_eq!(field.marked, Some(5..7));
        assert!(!field.reversed);
        assert_eq!(field.caret(), 6);
        field.replace(None, "你", false, None);
        assert_eq!(field.value, "one  你three");
        assert_eq!(field.caret(), "one  你".len());
    }

    #[test]
    fn paste_uses_single_line_text_and_rejects_oversized_escaped_ipc_atomically() {
        let mut field = Editor::new("A🙂Z");
        field.navigate("left", false, false);
        field.navigate("left", false, true);
        let paste = |field: &mut Editor, text| {
            field.paste(
                text,
                Default::default(),
                Default::default(),
                Default::default(),
                Default::default(),
            )
        };
        assert_eq!(paste(&mut field, "\r\n".into()), Ok(false));
        assert!(matches!(
            paste(&mut field, "\"".repeat(33_000)),
            Err(HtmlError::ResourceLimit(_))
        ));
        assert_eq!(field.value, "A🙂Z");
        assert_eq!(field.selected, 1..5);
        assert!(field.reversed);
        assert_eq!(paste(&mut field, "中\r\n文".into()), Ok(true));
        assert_eq!(field.value, "A中文Z");
        assert_eq!(field.caret(), "A中文".len());
        assert!(field.selected.is_empty());
        assert!(!field.reversed);
    }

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
