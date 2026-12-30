//! Input composition is owned by the focused native view. Only the final
//! committed value is dispatched to the trusted helper's input listener.
mod layout;
mod text;

use self::{
    layout::{CaretAffinity, ShapedParagraph, VisualLayout, paragraph_ranges},
    text::{
        DisplayMap, EditorStyle, MAX_INPUT_BYTES, bytes, clamp_grapheme, expand_click_range,
        logical_line_bounds, logical_vertical_move, normalize_input_text, utf16,
    },
};
use super::input::Target;
use crate::HtmlSession;
use gpui_html_protocol::{
    EditStyle, HitRegion, HtmlError, HtmlTheme, NodeKey, SceneHeader, TabId, Viewport, ipc,
};
use gpui_kit::*;
use std::{ops::Range, sync::Arc};
use unicode_segmentation::{GraphemeCursor, UnicodeSegmentation};

/// Below this raw byte size, worst-case JSON escaping (`\u00xx`, 6x) plus fixed
/// `ipc::Render` headers is guaranteed to stay inside the 64 KiB control frame.
const FAST_IPC_SAFE_BYTES: usize = 8 * 1024;
const FALLBACK_PAGE_LINES: isize = 10;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DragMode {
    Char,
    Word,
    Line,
}

#[derive(Clone, Debug)]
struct DragState {
    mode: DragMode,
    anchor_range: Range<usize>,
}

/// First click/drag that focused an unfocused input before `NativeInput::install`
/// had shaped its initial `VisualLayout`.
#[derive(Clone, Copy, Debug)]
struct PendingPointer {
    down_pos: Point<Pixels>,
    click_count: usize,
    extend: bool,
    drag_pos: Option<Point<Pixels>>,
}

struct IpcContext {
    node: NodeKey,
    header: SceneHeader,
    viewport: Viewport,
    theme: HtmlTheme,
}

pub(super) struct Editor {
    pub value: String,
    pub modified: bool,
    selected: Range<usize>,
    reversed: bool,
    marked: Option<Range<usize>>,
    style: EditorStyle,
    affinity: CaretAffinity,
    /// Horizontal scroll offset in window pixels (used by single-line `<input>`).
    scroll_x: f32,
    /// Vertical scroll offset in window pixels (used by multi-line `<textarea>`).
    scroll_y: f32,
    /// Whether the next paint should minimally scroll to bring the caret into view.
    reveal_caret: bool,
    /// Preserved horizontal target during consecutive vertical moves (`Up`/`Down`/`PageUp`/`PageDown`).
    preferred_x: Option<f32>,
    /// Preserved grapheme column fallback when moving vertically before a visual layout exists.
    preferred_col: Option<usize>,
    drag: Option<DragState>,
    pending_pointer: Option<PendingPointer>,
    layout: Option<VisualLayout>,
}

impl Editor {
    #[cfg(test)]
    pub fn new(value: &str) -> Self {
        Self::with_editor_style(value, EditorStyle::default())
    }

    fn with_editor_style(value: &str, style: EditorStyle) -> Self {
        let value = if style.multiline {
            normalize_input_text(value, true)
        } else {
            value.to_owned()
        };
        let len = value.len();
        Self {
            value,
            modified: false,
            selected: len..len,
            reversed: false,
            marked: None,
            style,
            affinity: CaretAffinity::Downstream,
            scroll_x: 0.0,
            scroll_y: 0.0,
            reveal_caret: true,
            preferred_x: None,
            preferred_col: None,
            drag: None,
            pending_pointer: None,
            layout: None,
        }
    }

    pub fn with_style(value: &str, style: Option<&EditStyle>) -> Self {
        Self::with_editor_style(value, style.map(EditorStyle::from).unwrap_or_default())
    }

    pub fn from_hit(hit: &HitRegion) -> Self {
        Self::with_style(&hit.label, hit.edit.as_ref())
    }

    pub fn sync_style(&mut self, style: Option<&EditStyle>) {
        if let Some(style) = style {
            self.apply_editor_style(EditorStyle::from(style));
        }
    }

    fn apply_editor_style(&mut self, style: EditorStyle) {
        if self.style == style {
            return;
        }
        let became_multiline = !self.style.multiline && style.multiline;
        let mode_changed =
            self.style.multiline != style.multiline || self.style.password != style.password;
        self.style = style;
        if became_multiline && self.value.contains('\r') {
            self.value = normalize_input_text(&self.value, true);
            let start = clamp_grapheme(&self.value, self.selected.start);
            let end = clamp_grapheme(&self.value, self.selected.end).max(start);
            self.selected = start..end;
            self.marked = None;
        }
        if mode_changed {
            self.preferred_x = None;
            self.preferred_col = None;
            self.reveal_caret = true;
            if !style.multiline {
                self.scroll_y = 0.0;
            } else {
                self.scroll_x = 0.0;
            }
        }
    }

    #[cfg(test)]
    pub fn is_password(&self) -> bool {
        self.style.password
    }

    #[cfg(test)]
    pub fn is_multiline(&self) -> bool {
        self.style.multiline
    }

    fn caret(&self) -> usize {
        if self.reversed {
            self.selected.start
        } else {
            self.selected.end
        }
    }

    fn anchor(&self) -> usize {
        if self.reversed {
            self.selected.end
        } else {
            self.selected.start
        }
    }

    fn select(&mut self, anchor: usize, caret: usize) {
        self.selected = anchor.min(caret)..anchor.max(caret);
        self.reversed = caret < anchor;
        self.reveal_caret = true;
    }

    fn reveal_in_current_layout(&mut self) {
        let caret = self.caret();
        let affinity = self.affinity;
        if let Some(layout) = self.layout.as_ref() {
            layout.reveal_caret(caret, affinity, &mut self.scroll_x, &mut self.scroll_y);
        }
    }

    fn clear_vertical_memory(&mut self) {
        self.preferred_x = None;
        self.preferred_col = None;
    }

    /// Returns the text that may be placed on the clipboard for `Ctrl+C`/`Ctrl+X`.
    /// Password fields always return `None` to prevent sensitive data leakage.
    fn copyable_selection(&self) -> Option<String> {
        if self.style.password || self.selected.is_empty() {
            return None;
        }
        self.value.get(self.selected.clone()).map(str::to_owned)
    }

    /// Returns text for `InputHandler::text_for_range`. Password fields always
    /// withhold plaintext by returning `None`.
    fn text_for_ime_range(
        &self,
        range_utf16: Range<usize>,
        adjusted: &mut Option<Range<usize>>,
    ) -> Option<String> {
        if self.style.password {
            return None;
        }
        let range = bytes(&self.value, range_utf16);
        *adjusted = Some(utf16(&self.value, range.clone()));
        Some(self.value[range].to_owned())
    }

    /// Handles a left mouse press inside the focused editor at window position `pos`.
    /// - `click_count == 1`: moves caret to `pos` (or extends selection when `extend` is true).
    /// - `click_count == 2`: selects the word at `pos` (for password fields, selects all).
    /// - `click_count >= 3`: selects the logical line at `pos` (or all for single-line/password).
    pub fn mouse_down(&mut self, pos: Point<Pixels>, click_count: usize, extend: bool) -> bool {
        self.marked = None;
        self.clear_vertical_memory();
        if self.layout.is_none() {
            self.pending_pointer = Some(PendingPointer {
                down_pos: pos,
                click_count: click_count.max(1),
                extend,
                drag_pos: None,
            });
            return true;
        }
        self.apply_mouse_down(pos, click_count.max(1), extend);
        true
    }

    fn apply_mouse_down(&mut self, pos: Point<Pixels>, click_count: usize, extend: bool) {
        let Some(layout) = self.layout.as_ref() else {
            return;
        };
        let (byte, affinity) = layout.hit_test(pos, self.scroll_x, self.scroll_y);
        if click_count >= 2 && !extend {
            let expanded = expand_click_range(&self.value, byte, click_count, self.style)
                .unwrap_or(byte..byte);
            let mode = if click_count >= 3 {
                DragMode::Line
            } else {
                DragMode::Word
            };
            self.selected = expanded.clone();
            self.reversed = false;
            self.affinity = CaretAffinity::Downstream;
            self.drag = Some(DragState {
                mode,
                anchor_range: expanded,
            });
        } else {
            let anchor = if extend { self.anchor() } else { byte };
            self.select(anchor, byte);
            self.affinity = affinity;
            self.drag = Some(DragState {
                mode: DragMode::Char,
                anchor_range: anchor..anchor,
            });
        }
        self.reveal_caret = true;
        if let Some(layout) = self.layout.as_ref() {
            layout.reveal_caret(
                self.caret(),
                self.affinity,
                &mut self.scroll_x,
                &mut self.scroll_y,
            );
        }
    }

    /// Extends the active mouse drag selection to window position `pos`.
    /// Returns `true` if the selection changed or a pending drag was recorded.
    pub fn mouse_drag(&mut self, pos: Point<Pixels>) -> bool {
        if self.layout.is_none() {
            if let Some(pending) = &mut self.pending_pointer {
                pending.drag_pos = Some(pos);
                return true;
            }
            return false;
        }
        self.apply_mouse_drag(pos)
    }

    fn apply_mouse_drag(&mut self, pos: Point<Pixels>) -> bool {
        let Some(layout) = self.layout.as_ref() else {
            return false;
        };
        let old_selected = self.selected.clone();
        let old_reversed = self.reversed;
        let old_scroll = (self.scroll_x, self.scroll_y);
        let (byte, affinity) = layout.hit_test(pos, self.scroll_x, self.scroll_y);
        let drag = self.drag.clone().unwrap_or_else(|| {
            let anchor = self.anchor();
            DragState {
                mode: DragMode::Char,
                anchor_range: anchor..anchor,
            }
        });

        match drag.mode {
            DragMode::Char => {
                self.select(drag.anchor_range.start, byte);
                self.affinity = affinity;
            }
            DragMode::Word | DragMode::Line => {
                let clicks = if drag.mode == DragMode::Line { 3 } else { 2 };
                let current =
                    expand_click_range(&self.value, byte, clicks, self.style).unwrap_or(byte..byte);
                let start = drag.anchor_range.start.min(current.start);
                let end = drag.anchor_range.end.max(current.end);
                self.selected = start..end;
                self.reversed = current.start < drag.anchor_range.start;
                self.affinity = CaretAffinity::Downstream;
                self.reveal_caret = true;
            }
        }
        if let Some(layout) = self.layout.as_ref() {
            layout.reveal_caret(
                self.caret(),
                self.affinity,
                &mut self.scroll_x,
                &mut self.scroll_y,
            );
        }
        self.selected != old_selected
            || self.reversed != old_reversed
            || (self.scroll_x, self.scroll_y) != old_scroll
    }

    /// Finishes an active mouse drag gesture.
    pub fn mouse_up(&mut self) {
        self.drag = None;
    }

    /// Handles wheel scroll inside the focused editor (`dx_css`, `dy_css` in logical CSS pixels).
    /// Returns `true` when the editor consumed the delta, or `false` when already at its edge.
    pub fn scroll(&mut self, dx_css: f32, dy_css: f32) -> bool {
        let Some(layout) = self.layout.as_ref() else {
            return false;
        };
        let moved = layout.scroll_by(dx_css, dy_css, &mut self.scroll_x, &mut self.scroll_y);
        if moved {
            self.reveal_caret = false;
        }
        moved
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

    fn vertical_step(&mut self, delta_rows: isize, extend: bool) -> (usize, CaretAffinity) {
        let from = if !extend && !self.selected.is_empty() {
            if delta_rows < 0 {
                self.selected.start
            } else {
                self.selected.end
            }
        } else {
            self.caret()
        };
        if let Some(layout) = self.layout.as_ref() {
            let (next, affinity, pref_x) =
                layout.vertical_move(from, self.affinity, delta_rows, self.preferred_x);
            self.preferred_x = Some(pref_x);
            self.preferred_col = None;
            return (next, affinity);
        }
        let (next, col) = logical_vertical_move(&self.value, from, delta_rows, self.preferred_col);
        self.preferred_col = Some(col);
        (next, CaretAffinity::Downstream)
    }

    fn navigate(&mut self, key: &str, by_word: bool, extend: bool) {
        let anchor = self.anchor();
        let collapse = !extend && !by_word && !self.selected.is_empty();
        let (next, affinity) = match key {
            "left" if collapse => {
                self.clear_vertical_memory();
                (self.selected.start, CaretAffinity::Downstream)
            }
            "right" if collapse => {
                self.clear_vertical_memory();
                (self.selected.end, CaretAffinity::Downstream)
            }
            "left" | "right" => {
                self.clear_vertical_memory();
                (
                    self.step(key == "right", by_word),
                    CaretAffinity::Downstream,
                )
            }
            "home" => {
                self.clear_vertical_memory();
                if !self.style.multiline || by_word {
                    (0, CaretAffinity::Downstream)
                } else if let Some(layout) = self.layout.as_ref() {
                    layout.visual_home(self.caret(), self.affinity)
                } else {
                    (
                        logical_line_bounds(&self.value, self.caret()).start,
                        CaretAffinity::Downstream,
                    )
                }
            }
            "end" => {
                self.clear_vertical_memory();
                if !self.style.multiline || by_word {
                    (self.value.len(), CaretAffinity::Downstream)
                } else if let Some(layout) = self.layout.as_ref() {
                    layout.visual_end(self.caret(), self.affinity)
                } else {
                    (
                        logical_line_bounds(&self.value, self.caret()).end,
                        CaretAffinity::Downstream,
                    )
                }
            }
            "up" => {
                if !self.style.multiline {
                    self.clear_vertical_memory();
                    (0, CaretAffinity::Downstream)
                } else {
                    self.vertical_step(-1, extend)
                }
            }
            "down" => {
                if !self.style.multiline {
                    self.clear_vertical_memory();
                    (self.value.len(), CaretAffinity::Downstream)
                } else {
                    self.vertical_step(1, extend)
                }
            }
            "pageup" | "pagedown" => {
                let rows = self
                    .layout
                    .as_ref()
                    .map_or(FALLBACK_PAGE_LINES, |l| l.visible_rows().max(1) as isize);
                let delta = if key == "pageup" { -rows } else { rows };
                self.vertical_step(delta, extend)
            }
            _ => unreachable!(),
        };
        self.affinity = affinity;
        self.select(if extend { anchor } else { next }, next);
        self.reveal_in_current_layout();
    }

    fn validate_ipc_value(value: &str, ipc: &IpcContext) -> Result<(), HtmlError> {
        let request = ipc::Render {
            header: SceneHeader {
                sequence: u64::MAX,
                scroll_epoch: u64::MAX,
                ..ipc.header
            },
            viewport: ipc.viewport,
            theme: ipc.theme.clone(),
            event: Some(ipc::ScriptEvent {
                meta: None,
                node: ipc.node,
                kind: "change".into(),
                value: value.to_owned(),
            }),
            find: None,
            scroll: None,
            pointer: None,
            ack: Some(u64::MAX),
        };
        // A later "change" must fit too, even if the immediate "input" fits.
        let envelope = ipc::Envelope {
            session: ipc.header.stamp.session,
            stamp: ipc.header.stamp,
            sequence: ipc.header.sequence,
        };
        ipc::Frame::json(envelope, ipc::Kind::Render, &request).map(|_| ())
    }

    fn paste(
        &mut self,
        text: String,
        node: NodeKey,
        header: SceneHeader,
        viewport: Viewport,
        theme: HtmlTheme,
    ) -> Result<bool, HtmlError> {
        let text = normalize_input_text(&text, self.style.multiline);
        if text.is_empty() {
            return Ok(false);
        }
        // Reject oversized text before copying. The actual wire limit also
        // includes JSON escaping, style, viewport, and the changing counters.
        let next_bytes = (self.value.len() - self.selected.len()).saturating_add(text.len());
        if next_bytes > MAX_INPUT_BYTES {
            return Err(HtmlError::ResourceLimit(format!(
                "input bytes {next_bytes} > {MAX_INPUT_BYTES}"
            )));
        }
        let caret = self.selected.start + text.len();
        let mut value = self.value.clone();
        value.replace_range(self.selected.clone(), &text);
        let ipc = IpcContext {
            node,
            header,
            viewport,
            theme,
        };
        Self::validate_ipc_value(&value, &ipc)?;
        self.value = value;
        self.marked = None;
        self.affinity = CaretAffinity::Downstream;
        self.clear_vertical_memory();
        self.select(caret, caret);
        Ok(true)
    }

    fn try_replace(
        &mut self,
        requested: Option<Range<usize>>,
        text: &str,
        composition: bool,
        cursor: Option<Range<usize>>,
    ) -> Result<bool, HtmlError> {
        let range = requested
            .map(|r| bytes(&self.value, r))
            .or_else(|| self.marked.clone())
            .unwrap_or_else(|| self.selected.clone());
        let replacement = normalize_input_text(text, self.style.multiline);
        let next_bytes = (self.value.len() - range.len()).saturating_add(replacement.len());
        if next_bytes > MAX_INPUT_BYTES {
            return Err(HtmlError::ResourceLimit(format!(
                "input bytes {next_bytes} > {MAX_INPUT_BYTES}"
            )));
        }
        self.apply_normalized_replace(range, &replacement, composition, cursor);
        Ok(true)
    }

    fn try_replace_with_ipc(
        &mut self,
        requested: Option<Range<usize>>,
        text: &str,
        composition: bool,
        cursor: Option<Range<usize>>,
        ipc: &IpcContext,
    ) -> Result<bool, HtmlError> {
        let range = requested
            .map(|r| bytes(&self.value, r))
            .or_else(|| self.marked.clone())
            .unwrap_or_else(|| self.selected.clone());
        let replacement = normalize_input_text(text, self.style.multiline);
        let next_bytes = (self.value.len() - range.len()).saturating_add(replacement.len());
        if next_bytes > MAX_INPUT_BYTES {
            return Err(HtmlError::ResourceLimit(format!(
                "input bytes {next_bytes} > {MAX_INPUT_BYTES}"
            )));
        }
        if !composition && next_bytes > FAST_IPC_SAFE_BYTES {
            let mut candidate = self.value.clone();
            candidate.replace_range(range.clone(), &replacement);
            Self::validate_ipc_value(&candidate, ipc)?;
        }
        self.apply_normalized_replace(range, &replacement, composition, cursor);
        Ok(true)
    }

    fn apply_normalized_replace(
        &mut self,
        range: Range<usize>,
        replacement: &str,
        composition: bool,
        cursor: Option<Range<usize>>,
    ) {
        let start = range.start;
        if !composition
            && (self.marked.is_some() || self.value.get(range.clone()) != Some(replacement))
        {
            self.modified = true;
        }
        self.value.replace_range(range, replacement);
        let end = start + replacement.len();
        self.selected = cursor
            .map(|r| {
                let sub = bytes(replacement, r);
                start + sub.start..start + sub.end
            })
            .unwrap_or(end..end);
        self.reversed = false;
        self.marked = composition.then_some(start..end);
        self.affinity = CaretAffinity::Downstream;
        self.reveal_caret = true;
        self.clear_vertical_memory();
    }

    fn replace(
        &mut self,
        requested: Option<Range<usize>>,
        text: &str,
        composition: bool,
        cursor: Option<Range<usize>>,
    ) {
        let _ = self.try_replace(requested, text, composition, cursor);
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
            (true, "a") => {
                self.clear_vertical_memory();
                self.affinity = CaretAffinity::Downstream;
                self.select(0, self.value.len());
                self.reveal_in_current_layout();
            }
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
            (true, "c" | "x") => {
                // Password fields block copy and cut without leaking or mutating text.
                if self.style.password {
                    return true;
                }
                if let Some(copied) = self.copyable_selection() {
                    cx.write_to_clipboard(ClipboardItem::new_string(copied));
                    if key.key == "x" {
                        self.replace(None, "", false, None);
                        input = true;
                    }
                } else {
                    return false;
                }
            }
            (by_word, "left" | "right" | "home" | "end" | "up" | "down") => {
                self.navigate(&key.key, by_word, key.modifiers.shift);
            }
            (false, "pageup" | "pagedown") if self.style.multiline => {
                self.navigate(&key.key, false, key.modifiers.shift);
            }
            (by_word, "backspace" | "delete") => {
                if self.selected.is_empty() {
                    let target = self.step(key.key == "delete", by_word);
                    self.select(self.caret(), target);
                }
                if !self.selected.is_empty() {
                    self.replace(None, "", false, None);
                    input = true;
                }
            }
            (false, "enter") => {
                if self.style.multiline {
                    if let Some(scene) = session.scene(tab) {
                        let ipc = IpcContext {
                            node,
                            header: scene.header,
                            viewport: session.viewport(tab),
                            theme: super::theme::snapshot(cx, session.reader(tab)),
                        };
                        match self.try_replace_with_ipc(None, "\n", false, None, &ipc) {
                            Ok(changed) => input = changed,
                            Err(error) => session.diagnose(tab, error, cx),
                        }
                    } else {
                        match self.try_replace(None, "\n", false, None) {
                            Ok(changed) => input = changed,
                            Err(error) => session.diagnose(tab, error, cx),
                        }
                    }
                } else if self.modified {
                    session.input(tab, node, "change".into(), self.value.clone(), cx);
                    self.modified = false;
                }
            }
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

fn editor_font(theme: &HtmlTheme) -> Font {
    let mut text_font = font(theme.font.clone());
    text_font.fallbacks = Some(FontFallbacks(Arc::new(vec![
        "Microsoft YaHei UI".into(),
        "Segoe UI".into(),
    ])));
    text_font
}

fn text_run(len: usize, theme: &HtmlTheme) -> gpui_kit::TextRun {
    gpui_kit::TextRun {
        len,
        font: editor_font(theme),
        color: rgba(theme.foreground).into(),
        background_color: None,
        underline: None,
        strikethrough: None,
    }
}

pub(super) struct NativeInput {
    target: Target,
    node: NodeKey,
    layout: VisualLayout,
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
        let Some(layout) = Self::prepare_and_paint(&target, node, bounds, theme, window, cx) else {
            return;
        };
        window.handle_input(
            focus,
            Self {
                target,
                node,
                layout,
            },
            cx,
        );
    }

    fn prepare_and_paint(
        target: &Target,
        node: NodeKey,
        bounds: Bounds<Pixels>,
        theme: &HtmlTheme,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<VisualLayout> {
        let hit = target.scene.hits.iter().find(|h| h.node == node);
        let full_bounds = hit
            .map(|h| target.transform.bounds(h.rect))
            .filter(|b| !b.is_empty())
            .unwrap_or(bounds);
        let zoom = EditorStyle::zoom_scale(target.viewport.zoom);

        let mut state = target.state.borrow_mut();
        let editor = state.editor.as_mut()?;
        if let Some(hit) = hit {
            editor.sync_style(hit.edit.as_ref());
        }

        let style = editor.style;
        let content_bounds = style.content_bounds(full_bounds, zoom);
        let font_size = style.font_size_px(zoom);
        let line_height = px(style.line_height_px(zoom));
        let map = DisplayMap::build(&editor.value, style);

        let (single_line, paragraphs, layout) = if style.multiline {
            let wrap_w = content_bounds.size.width.max(px(1.0));
            let ranges = paragraph_ranges(&editor.value, &map);
            let mut paragraphs = Vec::with_capacity(ranges.len());
            for (real_range, display_range) in ranges {
                let slice = &map.display[display_range.clone()];
                let shaped = if slice.is_empty() {
                    None
                } else {
                    let run = text_run(slice.len(), theme);
                    match window.text_system().shape_text(
                        SharedString::new(slice),
                        font_size,
                        &[run],
                        Some(wrap_w),
                        None,
                    ) {
                        Ok(mut lines) => lines.pop(),
                        Err(_) => {
                            eprintln!("gpui-html: textarea text shaping failed");
                            None
                        }
                    }
                };
                paragraphs.push(ShapedParagraph {
                    real_range,
                    display_range,
                    line: shaped,
                });
            }
            let layout = VisualLayout::from_wrapped_paragraphs(
                &editor.value,
                &map,
                &paragraphs,
                style,
                full_bounds,
                content_bounds,
                zoom,
            );
            (None, paragraphs, layout)
        } else {
            let run = text_run(map.display.len(), theme);
            let shaped = window.text_system().shape_line(
                map.display.clone().into(),
                font_size,
                &[run],
                None,
            );
            let layout = VisualLayout::from_single_line(
                &editor.value,
                &map,
                &shaped,
                style,
                full_bounds,
                content_bounds,
                zoom,
            );
            (Some(shaped), Vec::new(), layout)
        };

        editor.layout = Some(layout.clone());
        if let Some(pending) = editor.pending_pointer.take() {
            editor.apply_mouse_down(pending.down_pos, pending.click_count, pending.extend);
            if let Some(drag_pos) = pending.drag_pos {
                editor.apply_mouse_drag(drag_pos);
            }
        }
        if editor.reveal_caret {
            layout.reveal_caret(
                editor.caret(),
                editor.affinity,
                &mut editor.scroll_x,
                &mut editor.scroll_y,
            );
            editor.reveal_caret = false;
        } else {
            layout.clamp_scroll(&mut editor.scroll_x, &mut editor.scroll_y);
        }

        let scroll_x = editor.scroll_x;
        let scroll_y = editor.scroll_y;
        let selected = editor.selected.clone();
        let marked = editor.marked.clone();
        let caret = editor.caret();
        let affinity = editor.affinity;

        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            window.paint_quad(fill(bounds, rgba(theme.background)));

            // Clip text, selection, and caret to the CSS content box (with 1.5px right
            // slack inside `bounds` so an end-of-line caret stays visible).
            let text_clip = bounds.intersect(&Bounds::new(
                content_bounds.origin,
                size(
                    content_bounds.size.width + px(1.5),
                    content_bounds.size.height,
                ),
            ));
            window.with_content_mask(Some(ContentMask { bounds: text_clip }), |window| {
                for rect in layout.range_rects(selected, scroll_x, scroll_y, style.multiline) {
                    window.paint_quad(fill(rect, rgba(theme.selection)));
                }

                if let Some(line) = &single_line {
                    let origin = point(
                        content_bounds.origin.x - px(scroll_x),
                        px(layout.text_origin_y),
                    );
                    if line
                        .paint(origin, line_height, TextAlign::Left, None, window, cx)
                        .is_err()
                    {
                        eprintln!("gpui-html: input text paint failed");
                    }
                } else {
                    let wrap_w = content_bounds.size.width.max(px(1.0));
                    let clip_top = f32::from(content_bounds.origin.y);
                    let clip_bottom = f32::from(content_bounds.bottom());
                    let mut row_cursor = 0usize;
                    for (logical_line, para) in paragraphs.iter().enumerate() {
                        let start_row = row_cursor;
                        while row_cursor < layout.rows.len()
                            && layout.rows[row_cursor].logical_line == logical_line
                        {
                            row_cursor += 1;
                        }
                        let row_count = (row_cursor - start_row).max(1);
                        let para_y = layout.row_top_y(start_row, scroll_y);
                        let para_h = row_count as f32 * layout.line_height;
                        if para_y + para_h < clip_top {
                            continue;
                        }
                        if para_y > clip_bottom {
                            break;
                        }
                        if let Some(line) = &para.line {
                            let origin = point(content_bounds.origin.x, px(para_y));
                            if line
                                .paint(
                                    origin,
                                    line_height,
                                    TextAlign::Left,
                                    Some(Bounds::new(origin, size(wrap_w, px(para_h)))),
                                    window,
                                    cx,
                                )
                                .is_err()
                            {
                                eprintln!("gpui-html: textarea text paint failed");
                            }
                        }
                    }
                }

                if let Some(mark) = marked {
                    for rect in layout.range_rects(mark, scroll_x, scroll_y, false) {
                        window.paint_quad(fill(
                            Bounds::new(
                                point(rect.origin.x, rect.bottom() - px(2.0)),
                                size(rect.size.width, px(1.5)),
                            ),
                            rgba(theme.focus),
                        ));
                    }
                }

                let raw_caret = layout.caret_rect(caret, affinity, scroll_x, scroll_y);
                let inset = if raw_caret.size.height > px(4.0) {
                    px(1.0)
                } else {
                    px(0.0)
                };
                let caret_bounds = Bounds::new(
                    point(raw_caret.origin.x, raw_caret.origin.y + inset),
                    size(px(1.0), (raw_caret.size.height - inset * 2.0).max(px(1.0))),
                );
                window.paint_quad(fill(caret_bounds, rgba(theme.foreground)));
            });

            if let Some(thumb) = layout.scrollbar_thumb(scroll_y) {
                let mut tint = rgba(theme.muted);
                tint.a *= 0.45;
                window.paint_quad(fill(thumb, tint).corner_radii(px(2.0)));
            }
        });

        Some(layout)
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
        let tab = self.target.scene.header.stamp.tab;
        let header = self.target.scene.header;
        let viewport = session.read(cx).viewport(tab);
        let theme = super::theme::snapshot(cx, session.read(cx).reader(tab));
        let mut state = self.target.state.borrow_mut();
        if state.focused != Some(self.node) {
            return;
        }
        let Some(editor) = &mut state.editor else {
            return;
        };
        let ipc = IpcContext {
            node: self.node,
            header,
            viewport,
            theme,
        };
        let result = editor.try_replace_with_ipc(range, text, compose, selection, &ipc);
        let value = editor.value.clone();
        drop(state);

        session.update(cx, |s, cx| {
            match result {
                Ok(_) => {
                    if !compose {
                        s.input(tab, self.node, "input".into(), value, cx);
                    }
                    window.notify_text_input_changed(&s.focus_handle());
                }
                Err(error) => s.diagnose(tab, error, cx),
            }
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
        let editor = state.editor.as_ref()?;
        editor.text_for_ime_range(r, adjusted)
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

    fn paste(&mut self, item: ClipboardItem, window: &mut Window, cx: &mut App) {
        let Some(text) = item.text() else {
            return;
        };
        let Some(session) = self.target.current(cx) else {
            return;
        };
        let tab = self.target.scene.header.stamp.tab;
        let header = self.target.scene.header;
        let viewport = session.read(cx).viewport(tab);
        let theme = super::theme::snapshot(cx, session.read(cx).reader(tab));
        let mut state = self.target.state.borrow_mut();
        if state.focused != Some(self.node) {
            return;
        }
        let Some(editor) = &mut state.editor else {
            return;
        };
        let result = editor.paste(text, self.node, header, viewport, theme);
        let value = editor.value.clone();
        drop(state);

        session.update(cx, |s, cx| {
            match result {
                Ok(true) => {
                    s.input(tab, self.node, "input".into(), value, cx);
                    window.notify_text_input_changed(&s.focus_handle());
                }
                Ok(false) => {}
                Err(error) => s.diagnose(tab, error, cx),
            }
            cx.notify();
        });
    }

    fn bounds_for_range(
        &mut self,
        r: Range<usize>,
        _: &mut Window,
        _: &mut App,
    ) -> Option<Bounds<Pixels>> {
        let state = self.target.state.borrow();
        let editor = state.editor.as_ref()?;
        let layout = editor.layout.as_ref().unwrap_or(&self.layout);
        let range = bytes(&editor.value, r);
        Some(layout.ime_bounds_for_range(range, editor.affinity, editor.scroll_x, editor.scroll_y))
    }

    fn selection_bounds_for_range(
        &mut self,
        r: Range<usize>,
        _: &mut Window,
        _: &mut App,
    ) -> Vec<Bounds<Pixels>> {
        let state = self.target.state.borrow();
        let Some(editor) = state.editor.as_ref() else {
            return Vec::new();
        };
        let layout = editor.layout.as_ref().unwrap_or(&self.layout);
        let range = bytes(&editor.value, r);
        layout.range_rects(
            range,
            editor.scroll_x,
            editor.scroll_y,
            editor.style.multiline,
        )
    }

    fn character_index_for_point(
        &mut self,
        position: Point<Pixels>,
        _: &mut Window,
        _: &mut App,
    ) -> Option<usize> {
        let state = self.target.state.borrow();
        let editor = state.editor.as_ref()?;
        let layout = editor.layout.as_ref().unwrap_or(&self.layout);
        let (real_byte, _) = layout.hit_test(position, editor.scroll_x, editor.scroll_y);
        editor
            .value
            .get(..real_byte)
            .map(|s| s.encode_utf16().count())
    }

    fn set_selected_text_range(
        &mut self,
        range_utf16: Range<usize>,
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
        let range = bytes(&editor.value, range_utf16);
        let start = clamp_grapheme(&editor.value, range.start);
        let end = clamp_grapheme(&editor.value, range.end).max(start);
        editor.marked = None;
        editor.affinity = CaretAffinity::Downstream;
        editor.clear_vertical_memory();
        editor.select(start, end);
        drop(state);

        session.update(cx, |s, cx| {
            window.notify_text_selection_changed(&s.focus_handle());
            cx.notify();
        });
    }

    fn element_bounds(&mut self, _: &mut Window, _: &mut App) -> Option<Bounds<Pixels>> {
        let state = self.target.state.borrow();
        let layout = state
            .editor
            .as_ref()
            .and_then(|e| e.layout.as_ref())
            .unwrap_or(&self.layout);
        Some(layout.outer_bounds)
    }

    fn text_length_utf16(&mut self, _: &mut Window, _: &mut App) -> Option<usize> {
        let state = self.target.state.borrow();
        Some(state.editor.as_ref()?.value.encode_utf16().count())
    }

    fn prefers_ime_for_printable_keys(&mut self, _: &mut Window, _: &mut App) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::{
        CaretAffinity, DisplayMap, Editor, EditorStyle, MAX_INPUT_BYTES, VisualLayout, bytes, utf16,
    };
    use gpui_html_protocol::{EditStyle, HitRegion, HtmlError};
    use gpui_kit::{Bounds, point, px, size};

    fn attach_layout(
        editor: &mut Editor,
        bounds: Bounds<gpui_kit::Pixels>,
        zoom: f32,
        char_w: f32,
    ) {
        let layout = VisualLayout::synthetic(&editor.value, editor.style, bounds, zoom, char_w);
        editor.layout = Some(layout.clone());
        if let Some(pending) = editor.pending_pointer.take() {
            editor.apply_mouse_down(pending.down_pos, pending.click_count, pending.extend);
            if let Some(drag_pos) = pending.drag_pos {
                editor.apply_mouse_drag(drag_pos);
            }
        }
        if editor.reveal_caret {
            layout.reveal_caret(
                editor.caret(),
                editor.affinity,
                &mut editor.scroll_x,
                &mut editor.scroll_y,
            );
            editor.reveal_caret = false;
        } else {
            layout.clamp_scroll(&mut editor.scroll_x, &mut editor.scroll_y);
        }
    }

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

    #[test]
    fn multiline_textarea_preserves_newlines_normalizes_crlf_and_enforces_limit() {
        let style = EditorStyle::sanitize(true, false, 16.0, [6.0, 8.0, 6.0, 8.0]);
        let mut field = Editor::with_editor_style("first\r\nsecond\rthird", style);
        assert_eq!(field.value, "first\nsecond\nthird");
        assert!(field.is_multiline());

        field.navigate("home", false, false);
        assert_eq!(&field.value[field.caret()..], "third");
        field.replace(None, "\n", false, None);
        assert_eq!(field.value, "first\nsecond\n\nthird");

        let paste = |field: &mut Editor, text: String| {
            field.paste(
                text,
                Default::default(),
                Default::default(),
                Default::default(),
                Default::default(),
            )
        };
        assert_eq!(paste(&mut field, "A\r\nB\rC".into()), Ok(true));
        assert_eq!(field.value, "first\nsecond\n\nA\nB\nCthird");

        let before = field.value.clone();
        assert!(matches!(
            field.try_replace(None, &"x".repeat(MAX_INPUT_BYTES + 1), false, None),
            Err(HtmlError::ResourceLimit(_))
        ));
        assert_eq!(field.value, before);
    }

    #[test]
    fn multiline_vertical_navigation_and_line_scrolling_preserve_column_and_chain_at_edges() {
        let style = EditorStyle::sanitize(true, false, 20.0, [4.0, 4.0, 4.0, 4.0]);
        // content box = 100 x 52 (line_height = 26 -> 2 visible rows)
        // char_w = 10 -> 10 chars per visual row; row 0 wraps "abcdefghijkl" into "abcdefghij" + "kl"
        let bounds = Bounds::new(point(px(10.0), px(20.0)), size(px(108.0), px(60.0)));
        let mut field = Editor::with_editor_style("abcdefghijkl\n12\nline3\nline4\nline5", style);
        attach_layout(&mut field, bounds, 1.0, 10.0);

        let layout = field.layout.as_ref().unwrap();
        // Rows: 0="abcdefghij"(soft), 1="kl", 2="12", 3="line3", 4="line4", 5="line5"
        assert_eq!(layout.rows.len(), 6);
        assert!(layout.rows[0].soft_wrapped);
        assert!(!layout.rows[1].soft_wrapped);
        // Caret starts at end (row 5), so initial scroll_y reveals the bottom two rows.
        assert!((field.scroll_y - (6.0 * 26.0 - 52.0)).abs() < 0.01);
        assert!(layout.scrollbar_thumb(field.scroll_y).is_some());

        // Move up to row 0: Ctrl+Home jumps to start and scrolls back to top.
        field.navigate("home", true, false);
        attach_layout(&mut field, bounds, 1.0, 10.0);
        assert_eq!(field.caret(), 0);
        assert_eq!(field.scroll_y, 0.0);

        // Move right 4 chars ("abcd|efghij"), then Down across wrapped row "kl" (len 2)
        // and short line "12" (len 2), then onto "line3" -> preferred_x recovers column 4!
        for _ in 0..4 {
            field.navigate("right", false, false);
        }
        assert_eq!(field.caret(), 4);
        field.navigate("down", false, false);
        assert_eq!(&field.value[field.caret()..field.caret() + 1], "\n"); // end of "kl"
        field.navigate("down", false, false);
        assert_eq!(&field.value[field.caret()..field.caret() + 1], "\n"); // end of "12"
        field.navigate("down", false, false);
        assert_eq!(&field.value[field.caret()..field.caret() + 1], "3"); // "line|3" (col 4!)

        // Reveal scrolls down to keep row 3 visible.
        attach_layout(&mut field, bounds, 1.0, 10.0);
        assert!((field.scroll_y - (4.0 * 26.0 - 52.0)).abs() < 0.01);

        // Visual End on soft-wrapped row 0 keeps Upstream affinity.
        field.navigate("home", true, false);
        field.navigate("end", false, false);
        assert_eq!(field.caret(), 10);
        assert_eq!(field.affinity, CaretAffinity::Upstream);

        // Wheel scroll moves viewport without snapping back to caret and stops at edges.
        assert!(field.scroll(0.0, 40.0));
        assert!((field.scroll_y - 40.0).abs() < 0.01);
        attach_layout(&mut field, bounds, 1.0, 10.0);
        assert!((field.scroll_y - 40.0).abs() < 0.01);
        assert!(field.scroll(0.0, -1000.0));
        assert_eq!(field.scroll_y, 0.0);
        // At top edge, wheel up returns false so outer page can scroll.
        assert!(!field.scroll(0.0, -20.0));
    }

    #[test]
    fn focus_and_composition_alone_do_not_commit_empty_values() {
        let mut editor = Editor::new("");
        assert!(!editor.modified);
        editor.replace(None, "文", true, None);
        assert!(!editor.modified);
        editor.replace(None, "文", false, None);
        assert!(editor.modified);
    }

    #[test]
    fn password_masks_graphemes_blocks_copy_cut_and_withholds_ime_text() {
        let style = EditorStyle::sanitize(false, true, 14.0, [0.0, 4.0, 0.0, 4.0]);
        let mut field = Editor::with_editor_style("A🙂e\u{301}中", style);
        assert!(field.is_password());

        let map = DisplayMap::build(&field.value, style);
        assert_eq!(map.display, "••••");
        // Grapheme boundaries in "A🙂e\u{301}中": 0, 1, 5, 8, 11.
        for (i, real_b) in [0usize, 1, 5, 8, 11].into_iter().enumerate() {
            let disp_b = i * '•'.len_utf8();
            assert_eq!(map.real_to_display(real_b), disp_b);
            assert_eq!(map.display_to_real(disp_b), real_b);
        }

        // Select all: copyable_selection and text_for_ime_range MUST withhold plaintext.
        field.select(0, field.value.len());
        assert_eq!(field.copyable_selection(), None);
        let mut adjusted = None;
        assert_eq!(field.text_for_ime_range(0..4, &mut adjusted), None);
        assert_eq!(adjusted, None);

        // Clicking between masked bullets maps to exact real grapheme boundaries and
        // double-clicking selects the entire password without leaking word boundaries.
        let bounds = Bounds::new(point(px(20.0), px(40.0)), size(px(200.0), px(30.0)));
        attach_layout(&mut field, bounds, 1.0, 10.0);
        // Content left is 20 + 4 = 24; 2nd bullet ends at x = 24 + 20 = 44 -> byte 5 ("A🙂|é中").
        field.mouse_down(point(px(44.0), px(55.0)), 1, false);
        assert_eq!(field.caret(), 5);
        assert_eq!(utf16(&field.value, field.selected.clone()), 3..3);

        // IME bounds_for_range for UTF-16 offset 3 ("A🙂|") lands at x = 44.
        let ime = field.layout.as_ref().unwrap().ime_bounds_for_range(
            bytes(&field.value, 3..3),
            field.affinity,
            field.scroll_x,
            field.scroll_y,
        );
        assert!((f32::from(ime.origin.x) - 44.0).abs() < 0.01);

        // Double click on password selects all, even if password contains spaces.
        let mut spaced = Editor::with_editor_style("pass word secret", style);
        attach_layout(&mut spaced, bounds, 1.0, 10.0);
        spaced.mouse_down(point(px(30.0), px(55.0)), 2, false);
        assert_eq!(spaced.selected, 0..spaced.value.len());
    }

    #[test]
    fn node_font_size_padding_zoom_and_mouse_click_drag_and_ime_bounds_align() {
        let style = EditorStyle::sanitize(false, false, 20.0, [6.0, 12.0, 6.0, 16.0]);
        let bounds = Bounds::new(point(px(100.0), px(200.0)), size(px(160.0), px(50.0)));
        let zoom = 1.25;
        let mut field = Editor::with_editor_style("hello world", style);

        // Pending first-click before initial layout resolves on attach_layout!
        // content_bounds.left = 100 + 16 * 1.25 = 120; char_w = 10 -> x = 140 lands at byte 2 ("he|llo").
        assert!(field.mouse_down(point(px(140.0), px(225.0)), 1, false));
        assert!(field.mouse_drag(point(px(180.0), px(225.0)))); // x = 180 -> byte 6 ("hello |")
        attach_layout(&mut field, bounds, zoom, 10.0);
        assert_eq!(&field.value[field.selected.clone()], "llo ");
        assert!(!field.reversed);

        // Check zoomed font_size, line_height, padding, and IME bounds.
        let layout = field.layout.as_ref().unwrap();
        assert!((f32::from(layout.content_bounds.origin.x) - 120.0).abs() < 0.01);
        assert!((f32::from(layout.content_bounds.origin.y) - 207.5).abs() < 0.01);
        assert!((layout.font_size - 25.0).abs() < 0.01);
        assert!((layout.line_height - 32.5).abs() < 0.01);

        // Backward drag from byte 6 to byte 1 selects "ello " with reversed = true.
        field.mouse_down(point(px(180.0), px(225.0)), 1, false);
        assert!(field.mouse_drag(point(px(130.0), px(225.0))));
        assert_eq!(&field.value[field.selected.clone()], "ello ");
        assert!(field.reversed);
        field.mouse_up();

        // Double click selects word "world"; Shift-click extends from anchor.
        field.mouse_down(point(px(200.0), px(225.0)), 2, false);
        assert_eq!(&field.value[field.selected.clone()], "world");
        field.mouse_up();

        // Shift-click at byte 2 extends selection backward from anchor (6) to 2.
        field.mouse_down(point(px(140.0), px(225.0)), 1, true);
        assert_eq!(&field.value[field.selected.clone()], "llo ");
        assert!(field.reversed);

        // Sanitizer clamps NaN / negative / extreme style values safely.
        let dirty =
            EditorStyle::sanitize(false, false, f32::NAN, [-5.0, f32::INFINITY, 9999.0, 3.0]);
        assert_eq!(dirty.font_size, 14.0);
        assert_eq!(dirty.padding, [0.0, 0.0, 512.0, 3.0]);
    }

    #[test]
    fn multiline_mouse_selection_and_ime_bounds_follow_scroll_and_empty_lines() {
        let style = EditorStyle::sanitize(true, false, 16.0, [8.0, 8.0, 8.0, 8.0]);
        // content_bounds = (58, 108) size (120 x 50); line_height = 20.8
        let bounds = Bounds::new(point(px(50.0), px(100.0)), size(px(136.0), px(66.0)));
        let mut field = Editor::with_editor_style("alpha\n\nbeta\ngamma\ndelta", style);
        attach_layout(&mut field, bounds, 1.0, 10.0);

        // Scroll to top then scroll down by 1 row (20.8px).
        field.navigate("home", true, false);
        attach_layout(&mut field, bounds, 1.0, 10.0);
        assert!(field.scroll(0.0, 20.8));

        // Now row 1 (empty line) is at y = 108, row 2 ("beta") is at y = 128.8.
        // Click at (58 + 20, 128.8 + 5) -> row 2 col 2 ("be|ta").
        field.mouse_down(point(px(78.0), px(134.0)), 1, false);
        assert_eq!(&field.value[field.caret()..field.caret() + 2], "ta");

        // Drag up to row 0 col 3 ("alp|ha") -> auto-scrolls up to reveal row 0.
        assert!(field.mouse_drag(point(px(88.0), px(95.0))));
        assert_eq!(&field.value[field.selected.clone()], "ha\n\nbe");
        assert!(field.reversed);
        assert_eq!(field.scroll_y, 0.0);

        // Selection rects cover row 0, empty row 1 (newline indicator), and row 2.
        let layout = field.layout.as_ref().unwrap();
        let rects =
            layout.range_rects(field.selected.clone(), field.scroll_x, field.scroll_y, true);
        assert_eq!(rects.len(), 3);
        assert!(f32::from(rects[1].size.width) >= 4.0);

        // IME bounds on row 2 ("beta") reflect padded x, row y, and line_height.
        let beta_start = field.value.find("beta").unwrap();
        let ime = layout.ime_bounds_for_range(
            beta_start + 2..beta_start + 2,
            CaretAffinity::Downstream,
            field.scroll_x,
            field.scroll_y,
        );
        assert!((f32::from(ime.origin.x) - 78.0).abs() < 0.01);
        assert!((f32::from(ime.origin.y) - (108.0 + 2.0 * 20.8)).abs() < 0.01);
        assert!((f32::from(ime.size.height) - 20.8).abs() < 0.01);

        // Triple click selects the logical paragraph ("beta") only.
        field.mouse_down(point(px(68.0), px(108.0 + 2.0 * 20.8 + 4.0)), 3, false);
        assert_eq!(&field.value[field.selected.clone()], "beta");

        // Off-screen rows clamp IME anchor cleanly inside content_bounds.
        let layout = field.layout.as_ref().unwrap();
        let delta_start = field.value.find("delta").unwrap();
        let off_below = layout.ime_bounds_for_range(
            delta_start..delta_start,
            CaretAffinity::Downstream,
            field.scroll_x,
            field.scroll_y,
        );
        assert!(f32::from(off_below.origin.y) >= f32::from(layout.content_bounds.origin.y));
        assert!(
            f32::from(off_below.origin.y) + f32::from(off_below.size.height)
                <= f32::from(layout.content_bounds.bottom()) + 0.01
        );
    }

    #[test]
    fn single_line_horizontal_scroll_reveals_caret_and_drags_across_overflow() {
        let style = EditorStyle::sanitize(false, false, 14.0, [0.0, 4.0, 0.0, 4.0]);
        // content width = 50px, text = 12 chars * 10px = 120px
        let bounds = Bounds::new(point(px(10.0), px(10.0)), size(px(58.0), px(28.0)));
        let mut field = Editor::with_editor_style("0123456789ab", style);
        attach_layout(&mut field, bounds, 1.0, 10.0);

        // Caret at end (x = 120): scroll_x = 120 + 2 - 50 = 72.
        assert!((field.scroll_x - 72.0).abs() < 0.01);

        // Home reveals caret at x = 0 -> scroll_x = 0.
        field.navigate("home", false, false);
        attach_layout(&mut field, bounds, 1.0, 10.0);
        assert_eq!(field.scroll_x, 0.0);

        // Click at char 2 (x = 14 + 20 = 34) and drag past right edge (x = 14 + 80 = 94)
        // selects "234567" and scrolls horizontally to reveal caret at x = 80.
        field.mouse_down(point(px(34.0), px(24.0)), 1, false);
        assert!(field.mouse_drag(point(px(94.0), px(24.0))));
        assert_eq!(&field.value[field.selected.clone()], "234567");
        assert!((field.scroll_x - (80.0 + 2.0 - 50.0)).abs() < 0.01);
    }

    #[test]
    fn hit_region_edit_style_configures_multiline_password_font_size_and_padding() {
        let hit = HitRegion {
            label: "row1\r\nrow2".into(),
            edit: Some(EditStyle {
                multiline: true,
                password: false,
                font_size: 18.0,
                padding: [5.0, 10.0, 7.0, 12.0],
            }),
            ..Default::default()
        };
        let mut field = Editor::from_hit(&hit);
        assert!(field.is_multiline());
        assert!(!field.is_password());
        assert_eq!(field.value, "row1\nrow2");
        assert_eq!(field.style.font_size, 18.0);
        assert_eq!(field.style.padding, [5.0, 10.0, 7.0, 12.0]);

        // Late sync_style switches an Editor::new instance to password mode and updates metrics.
        let pw_style = EditStyle {
            multiline: false,
            password: true,
            font_size: 22.0,
            padding: [4.0, 8.0, 4.0, 14.0],
        };
        let mut late = Editor::new("secret");
        late.sync_style(Some(&pw_style));
        assert!(late.is_password());
        assert!(!late.is_multiline());
        assert_eq!(late.style.font_size, 22.0);
        assert_eq!(late.style.padding, [4.0, 8.0, 4.0, 14.0]);
        late.select(0, late.value.len());
        assert_eq!(late.copyable_selection(), None);

        // Syncing Editor::new("a\r\nb") into multiline normalizes CRLF safely.
        let mut late_ml = Editor::new("a\r\nb");
        late_ml.sync_style(hit.edit.as_ref());
        assert!(late_ml.is_multiline());
        assert_eq!(late_ml.value, "a\nb");
        assert!(late_ml.value.is_char_boundary(late_ml.caret()));

        // Existing single-line style sync preserves layout invariants.
        field.sync_style(Some(&pw_style));
        assert!(!field.is_multiline());
        assert_eq!(field.scroll_y, 0.0);
    }

    #[test]
    fn multiline_page_keys_shift_vertical_selection_and_pre_layout_fallback_work() {
        let style = EditorStyle::sanitize(true, false, 14.0, [4.0, 4.0, 4.0, 4.0]);
        let mut field = Editor::with_editor_style("one\ntwo\nthree\nfour\nfive", style);

        // Pre-layout vertical fallback (before VisualLayout is attached) preserves grapheme col.
        field.navigate("home", true, false);
        field.navigate("right", false, false);
        field.navigate("right", false, false);
        assert_eq!(field.caret(), 2); // "on|e"
        field.navigate("down", false, true); // Shift+Down selects across newline to "tw|o"
        assert_eq!(&field.value[field.selected.clone()], "e\ntw");
        assert!(!field.reversed);
        field.navigate("down", false, true); // Shift+Down to "th|ree"
        assert_eq!(&field.value[field.selected.clone()], "e\ntwo\nth");
        field.navigate("up", false, false); // collapse & move up from selection start
        assert_eq!(field.caret(), 0);

        // With layout (2 visible rows), PageDown/PageUp step by visible_rows and scroll.
        // line_height = 14 * 1.3 = 18.2; content height = 38 -> 2 visible rows.
        let bounds = Bounds::new(point(px(0.0), px(0.0)), size(px(120.0), px(46.0)));
        attach_layout(&mut field, bounds, 1.0, 8.0);
        field.navigate("pagedown", false, false);
        assert_eq!(&field.value[field.caret()..field.caret() + 5], "three");
        field.navigate("pagedown", false, false);
        assert_eq!(&field.value[field.caret()..], "five");
        assert!(field.scroll_y > 0.0);
        field.navigate("pageup", false, false);
        assert_eq!(&field.value[field.caret()..field.caret() + 5], "three");
    }
}
