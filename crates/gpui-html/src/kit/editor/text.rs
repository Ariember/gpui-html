//! Text normalization, password grapheme masking, UTF-16 conversion, and
//! logical-line helpers for the native HTML input/textarea editor.
use gpui_html_protocol::EditStyle;
use gpui_kit::{Bounds, Pixels, point, px, size};
use std::ops::Range;
use unicode_segmentation::{GraphemeCursor, UnicodeSegmentation};

/// Hard ceiling matching the 64 KiB IPC control frame budget before JSON escaping.
pub(super) const MAX_INPUT_BYTES: usize = 64 * 1024;
pub(super) const DEFAULT_FONT_SIZE: f32 = 14.0;
pub(super) const DEFAULT_PADDING: [f32; 4] = [0.0, 4.0, 0.0, 4.0];
pub(super) const LINE_HEIGHT_RATIO: f32 = 1.3;
const MIN_FONT_SIZE: f32 = 6.0;
const MAX_FONT_SIZE: f32 = 128.0;
const MAX_PADDING: f32 = 512.0;
const MASK_CHAR: char = '•';

/// Sanitized editing configuration derived from `gpui_html_protocol::EditStyle`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct EditorStyle {
    pub multiline: bool,
    pub password: bool,
    pub font_size: f32,
    /// `[top, right, bottom, left]` in logical CSS pixels.
    pub padding: [f32; 4],
}

impl Default for EditorStyle {
    fn default() -> Self {
        Self {
            multiline: false,
            password: false,
            font_size: DEFAULT_FONT_SIZE,
            padding: DEFAULT_PADDING,
        }
    }
}

impl From<&EditStyle> for EditorStyle {
    fn from(style: &EditStyle) -> Self {
        Self::sanitize(
            style.multiline,
            style.password,
            style.font_size,
            style.padding,
        )
    }
}

impl EditorStyle {
    pub fn sanitize(multiline: bool, password: bool, font_size: f32, padding: [f32; 4]) -> Self {
        let font_size = if font_size.is_finite() && font_size > 0.0 {
            font_size.clamp(MIN_FONT_SIZE, MAX_FONT_SIZE)
        } else {
            DEFAULT_FONT_SIZE
        };
        let padding = padding.map(|p| {
            if p.is_finite() && p >= 0.0 {
                p.clamp(0.0, MAX_PADDING)
            } else {
                0.0
            }
        });
        Self {
            multiline,
            password,
            font_size,
            padding,
        }
    }

    pub fn zoom_scale(zoom: f32) -> f32 {
        if zoom.is_finite() && zoom > 0.0 {
            zoom.clamp(0.25, 4.0)
        } else {
            1.0
        }
    }

    pub fn font_size_px(self, zoom: f32) -> Pixels {
        px(self.font_size * Self::zoom_scale(zoom))
    }

    pub fn line_height_px(self, zoom: f32) -> f32 {
        (self.font_size * Self::zoom_scale(zoom) * LINE_HEIGHT_RATIO).max(1.0)
    }

    /// Computes the inner content box from the control's border-box bounds in window pixels.
    pub fn content_bounds(self, outer: Bounds<Pixels>, zoom: f32) -> Bounds<Pixels> {
        let scale = Self::zoom_scale(zoom);
        let pad_top = (self.padding[0] * scale).max(0.0);
        let pad_right = (self.padding[1] * scale).max(0.0);
        let pad_bottom = (self.padding[2] * scale).max(0.0);
        let pad_left = (self.padding[3] * scale).max(0.0);

        let outer_w = f32::from(outer.size.width).max(0.0);
        let outer_h = f32::from(outer.size.height).max(0.0);
        let left_inset = pad_left.min((outer_w - 1.0).max(0.0));
        let right_inset = pad_right.min((outer_w - left_inset - 1.0).max(0.0));
        let top_inset = pad_top.min((outer_h - 1.0).max(0.0));
        let bottom_inset = pad_bottom.min((outer_h - top_inset - 1.0).max(0.0));

        let width = (outer_w - left_inset - right_inset).max(1.0);
        let height = (outer_h - top_inset - bottom_inset).max(1.0);

        Bounds::new(
            point(
                px(f32::from(outer.origin.x) + left_inset),
                px(f32::from(outer.origin.y) + top_inset),
            ),
            size(px(width), px(height)),
        )
    }
}

pub(super) fn byte_index(text: &str, utf16: usize) -> usize {
    let mut units = 0;
    for (i, c) in text.char_indices() {
        units += c.len_utf16();
        if units > utf16 {
            return i;
        }
    }
    text.len()
}

pub(super) fn bytes(text: &str, range: Range<usize>) -> Range<usize> {
    byte_index(text, range.start)..byte_index(text, range.end.max(range.start))
}

pub(super) fn utf16(text: &str, range: Range<usize>) -> Range<usize> {
    let start = text.floor_char_boundary(range.start.min(text.len()));
    let end = text
        .floor_char_boundary(range.end.min(text.len()))
        .max(start);
    text[..start].encode_utf16().count()..text[..end].encode_utf16().count()
}

pub(super) fn clamp_grapheme(text: &str, byte: usize) -> usize {
    let offset = text.floor_char_boundary(byte.min(text.len()));
    if offset == 0 || offset == text.len() {
        return offset;
    }
    let mut cursor = GraphemeCursor::new(offset, text.len(), true);
    if cursor.is_boundary(text, 0) == Ok(true) {
        offset
    } else {
        cursor
            .prev_boundary(text, 0)
            .expect("complete text supplied to grapheme cursor")
            .unwrap_or(0)
    }
}

/// Normalizes line endings according to control mode:
/// - `multiline == true`: CRLF (`\r\n`) and lone CR (`\r`) become LF (`\n`).
/// - `multiline == false`: all `\r` and `\n` are stripped.
pub(super) fn normalize_input_text(text: &str, multiline: bool) -> String {
    if !multiline {
        return text.replace(['\r', '\n'], "");
    }
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            out.push('\n');
        } else {
            out.push(c);
        }
    }
    out
}

/// Bidirectional grapheme-boundary mapping between the real logical `value` and
/// the visual `display` string shaped by GPUI.
///
/// In password mode every extended grapheme cluster (except `\n` if multiline)
/// maps 1-to-1 to `'•'`, ensuring clicking, dragging, selection, and IME bounds
/// never split multi-byte UTF-8 characters, surrogate pairs, or combining clusters.
#[derive(Clone, Debug)]
pub(super) struct DisplayMap {
    pub display: String,
    password: bool,
    /// Sorted `(real_byte, display_byte)` pairs for every grapheme boundary,
    /// including `(value.len(), display.len())`. Empty when `!password` (identity).
    boundaries: Vec<(usize, usize)>,
}

impl DisplayMap {
    pub fn build(value: &str, style: EditorStyle) -> Self {
        if !style.password {
            let display = if style.multiline {
                value.to_owned()
            } else {
                // Replacing ASCII `\r`/`\n` (1 byte) with `' '` (1 byte) keeps
                // byte offsets identical to `value`.
                value.replace(['\r', '\n'], " ")
            };
            return Self {
                display,
                password: false,
                boundaries: Vec::new(),
            };
        }

        let mut display = String::with_capacity(value.len().saturating_mul(MASK_CHAR.len_utf8()));
        let mut boundaries = Vec::new();
        for (real_idx, grapheme) in value.grapheme_indices(true) {
            boundaries.push((real_idx, display.len()));
            if style.multiline && grapheme == "\n" {
                display.push('\n');
            } else {
                display.push(MASK_CHAR);
            }
        }
        boundaries.push((value.len(), display.len()));
        Self {
            display,
            password: true,
            boundaries,
        }
    }

    pub fn real_to_display(&self, real_byte: usize) -> usize {
        if !self.password {
            return real_byte.min(self.display.len());
        }
        match self
            .boundaries
            .binary_search_by_key(&real_byte, |&(r, _)| r)
        {
            Ok(i) => self.boundaries[i].1,
            Err(0) => 0,
            Err(i) => self.boundaries[i - 1].1,
        }
    }

    pub fn display_to_real(&self, display_byte: usize) -> usize {
        if !self.password {
            return display_byte.min(self.display.len());
        }
        match self
            .boundaries
            .binary_search_by_key(&display_byte, |&(_, d)| d)
        {
            Ok(i) => self.boundaries[i].0,
            Err(0) => 0,
            Err(i) => self.boundaries[i - 1].0,
        }
    }

    /// Iterates `(real_byte, display_byte)` for every grapheme boundary inside a
    /// real paragraph range `real_start..=real_end` (inclusive of both endpoints).
    pub fn paragraph_boundaries(
        &self,
        value: &str,
        real_range: Range<usize>,
    ) -> Vec<(usize, usize)> {
        if !self.password {
            let slice = &value[real_range.clone()];
            let mut out = Vec::with_capacity(slice.len().min(64) + 1);
            for (rel, _) in slice.grapheme_indices(true) {
                let b = real_range.start + rel;
                out.push((b, b));
            }
            out.push((real_range.end, real_range.end));
            return out;
        }
        let lo = self
            .boundaries
            .partition_point(|&(r, _)| r < real_range.start);
        let hi = self
            .boundaries
            .partition_point(|&(r, _)| r <= real_range.end);
        self.boundaries[lo..hi].to_vec()
    }
}

/// Splits `text` into logical line byte ranges separated by `'\n'`.
/// Always yields at least one range (an empty string yields `[0..0]`, and a
/// trailing `'\n'` yields a trailing empty line at `len..len`).
pub(super) fn logical_lines(text: &str) -> Vec<Range<usize>> {
    let mut lines = Vec::new();
    let mut start = 0;
    for (idx, b) in text.bytes().enumerate() {
        if b == b'\n' {
            lines.push(start..idx);
            start = idx + 1;
        }
    }
    lines.push(start..text.len());
    lines
}

/// Returns `(line_start, line_end)` of the logical line containing `byte`.
pub(super) fn logical_line_bounds(text: &str, byte: usize) -> Range<usize> {
    let at = text.floor_char_boundary(byte.min(text.len()));
    let start = text[..at].rfind('\n').map_or(0, |i| i + 1);
    let end = text[at..].find('\n').map_or(text.len(), |i| at + i);
    start..end
}

/// Moves vertically by `delta_lines` logical lines (used when no visual wrapped
/// layout has been built yet), preserving extended-grapheme column.
/// Returns `(next_byte, preferred_grapheme_col)`.
pub(super) fn logical_vertical_move(
    text: &str,
    byte: usize,
    delta_lines: isize,
    preferred_col: Option<usize>,
) -> (usize, usize) {
    let lines = logical_lines(text);
    let at = clamp_grapheme(text, byte);
    let cur_idx = lines
        .iter()
        .position(|r| at >= r.start && at <= r.end)
        .unwrap_or(0);
    let cur_line = &lines[cur_idx];
    let col = preferred_col.unwrap_or_else(|| text[cur_line.start..at].graphemes(true).count());

    let target_idx = cur_idx as isize + delta_lines;
    if target_idx < 0 {
        return (0, col);
    }
    if target_idx as usize >= lines.len() {
        return (text.len(), col);
    }
    let target = &lines[target_idx as usize];
    let slice = &text[target.clone()];
    let rel = slice
        .grapheme_indices(true)
        .nth(col)
        .map_or(slice.len(), |(i, _)| i);
    (target.start + rel, col)
}

/// Expands a double-click (word) or triple-click (line/paragraph) inside the editor.
/// For password fields, double/triple clicks select the entire field so word
/// boundaries are never revealed.
pub(super) fn expand_click_range(
    text: &str,
    at: usize,
    clicks: usize,
    style: EditorStyle,
) -> Option<Range<usize>> {
    if clicks < 2 || text.is_empty() {
        return None;
    }
    if style.password {
        return Some(0..text.len());
    }
    let at = clamp_grapheme(text, at);
    let line = if style.multiline {
        logical_line_bounds(text, at)
    } else {
        0..text.len()
    };
    if line.is_empty() {
        return Some(line);
    }
    if clicks >= 3 {
        return Some(line);
    }
    let mut previous = None;
    for (i, word) in text[line.clone()].split_word_bound_indices() {
        let range = line.start + i..line.start + i + word.len();
        if at < range.end {
            if at == range.start && word.trim().is_empty() && previous.is_some() {
                return previous;
            }
            return Some(range);
        }
        previous = Some(range);
    }
    previous.or(Some(line))
}
