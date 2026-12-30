//! Visual row geometry, soft-wrap caret stops, viewport scrolling, hit-testing,
//! selection highlight rectangles, and IME candidate bounds for `Editor`.
use super::text::{DisplayMap, EditorStyle, clamp_grapheme, logical_lines};
use gpui_kit::{Bounds, LineLayout, Pixels, Point, ShapedLine, WrappedLine, point, px, size};
use std::ops::Range;

/// Horizontal breathing room reserved on the right edge so a 1px caret at the
/// end of a single-line field stays visible inside the content clip.
const CARET_RIGHT_MARGIN: f32 = 2.0;
const SCROLLBAR_WIDTH: f32 = 4.0;
const SCROLLBAR_MIN_THUMB: f32 = 16.0;

/// Disambiguates caret placement at a soft-wrap boundary where row `r` ends at
/// byte `b` and row `r + 1` begins at the same byte `b`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum CaretAffinity {
    /// Caret sits at the start of the lower wrapped row (default).
    #[default]
    Downstream,
    /// Caret sits at the end of the upper wrapped row (e.g. `End` or clicking past row end).
    Upstream,
}

/// One valid caret position inside a visual row.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct CaretStop {
    /// UTF-8 byte offset in `editor.value` (always on an extended grapheme boundary).
    pub real_byte: usize,
    /// Horizontal advance from the left edge of this visual row, in window pixels.
    pub x: f32,
}

/// One visual row produced by either a single-line `ShapedLine` or a soft-wrapped
/// segment of a multi-line `WrappedLine`.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct VisualRow {
    /// Range in `editor.value` (UTF-8 bytes) covered by this visual row (excluding `\n`).
    pub real_range: Range<usize>,
    /// Zero-based logical paragraph index (split on `\n`).
    pub logical_line: usize,
    /// Whether this row broke via soft wrapping (so the next row continues the same logical line).
    pub soft_wrapped: bool,
    /// Strictly ascending `real_byte` stops covering `real_range.start..=real_range.end`.
    pub stops: Vec<CaretStop>,
    /// Total visual width of this row in window pixels.
    pub width: f32,
}

impl VisualRow {
    pub fn x_for_byte(&self, real_byte: usize) -> f32 {
        match self.stops.binary_search_by_key(&real_byte, |s| s.real_byte) {
            Ok(i) => self.stops[i].x,
            Err(0) => self.stops.first().map_or(0.0, |s| s.x),
            Err(i) if i >= self.stops.len() => self.stops.last().map_or(self.width, |s| s.x),
            Err(i) => {
                let a = self.stops[i - 1];
                let b = self.stops[i];
                if b.real_byte == a.real_byte {
                    a.x
                } else {
                    let t = (real_byte - a.real_byte) as f32 / (b.real_byte - a.real_byte) as f32;
                    a.x + (b.x - a.x) * t
                }
            }
        }
    }

    pub fn closest_byte_for_x(&self, x: f32) -> (usize, CaretAffinity) {
        if self.stops.is_empty() {
            return (self.real_range.start, CaretAffinity::Downstream);
        }
        let first = self.stops[0];
        if x <= first.x {
            return (first.real_byte, CaretAffinity::Downstream);
        }
        let last = *self.stops.last().unwrap();
        if x >= last.x {
            let affinity = if self.soft_wrapped {
                CaretAffinity::Upstream
            } else {
                CaretAffinity::Downstream
            };
            return (last.real_byte, affinity);
        }

        let mut best = first;
        let mut best_dist = (x - first.x).abs();
        for &stop in &self.stops[1..] {
            let dist = (x - stop.x).abs();
            if dist < best_dist {
                best = stop;
                best_dist = dist;
            }
        }
        let affinity = if self.soft_wrapped && best.real_byte == last.real_byte {
            CaretAffinity::Upstream
        } else {
            CaretAffinity::Downstream
        };
        (best.real_byte, affinity)
    }
}

/// Linear-time lookup table over a `LineLayout`'s glyph `(byte_index, x)` pairs.
struct GlyphXIndex {
    entries: Vec<(usize, f32)>,
    width: f32,
}

impl GlyphXIndex {
    fn from_layout(layout: &LineLayout) -> Self {
        let mut entries = Vec::new();
        let mut sorted = true;
        let mut prev_idx = 0usize;
        for run in &layout.runs {
            for glyph in &run.glyphs {
                if !entries.is_empty() && glyph.index < prev_idx {
                    sorted = false;
                }
                prev_idx = glyph.index;
                entries.push((glyph.index, f32::from(glyph.position.x)));
            }
        }
        if !sorted {
            // Preserve first-occurrence ordering on ties to match `LineLayout::x_for_index`.
            entries.sort_by_key(|&(idx, _)| idx);
        }
        Self {
            entries,
            width: f32::from(layout.width),
        }
    }

    /// Returns `x` for the first glyph with `glyph.index >= local_byte`, or `self.width`.
    fn x_for(&self, local_byte: usize, cursor: &mut usize) -> f32 {
        while *cursor < self.entries.len() && self.entries[*cursor].0 < local_byte {
            *cursor += 1;
        }
        self.entries.get(*cursor).map_or(self.width, |&(_, x)| x)
    }

    fn x_for_single(&self, local_byte: usize) -> f32 {
        let idx = self.entries.partition_point(|&(b, _)| b < local_byte);
        self.entries.get(idx).map_or(self.width, |&(_, x)| x)
    }
}

/// One shaped logical paragraph (split on `\n`) ready for painting and row extraction.
pub(super) struct ShapedParagraph {
    pub real_range: Range<usize>,
    pub display_range: Range<usize>,
    pub line: Option<WrappedLine>,
}

/// Complete visual layout snapshot for one painted frame of an `Editor`.
#[derive(Clone, Debug)]
pub(super) struct VisualLayout {
    pub outer_bounds: Bounds<Pixels>,
    pub content_bounds: Bounds<Pixels>,
    pub zoom: f32,
    pub font_size: f32,
    pub line_height: f32,
    pub multiline: bool,
    /// Top Y coordinate (in window pixels) of visual row 0 before applying `scroll_y`.
    pub text_origin_y: f32,
    pub rows: Vec<VisualRow>,
}

impl VisualLayout {
    /// Builds a single-line layout from a shaped GPUI `ShapedLine` in $O(N)$ time.
    pub fn from_single_line(
        value: &str,
        map: &DisplayMap,
        line: &ShapedLine,
        style: EditorStyle,
        outer_bounds: Bounds<Pixels>,
        content_bounds: Bounds<Pixels>,
        zoom: f32,
    ) -> Self {
        let scale = EditorStyle::zoom_scale(zoom);
        let font_size = style.font_size * scale;
        let line_height = style.line_height_px(scale);
        let content_h = f32::from(content_bounds.size.height);
        let text_origin_y =
            f32::from(content_bounds.origin.y) + ((content_h - line_height) * 0.5).max(0.0);

        let glyph_x = GlyphXIndex::from_layout(line);
        let mut cursor = 0usize;
        let boundaries = map.paragraph_boundaries(value, 0..value.len());
        let mut stops = Vec::with_capacity(boundaries.len());
        for (real_b, disp_b) in boundaries {
            let x = glyph_x.x_for(disp_b, &mut cursor).max(0.0);
            stops.push(CaretStop {
                real_byte: real_b,
                x,
            });
        }
        let width = f32::from(line.width()).max(0.0);
        if let Some(last) = stops.last_mut() {
            last.x = width;
        }

        Self {
            outer_bounds,
            content_bounds,
            zoom: scale,
            font_size,
            line_height,
            multiline: false,
            text_origin_y,
            rows: vec![VisualRow {
                real_range: 0..value.len(),
                logical_line: 0,
                soft_wrapped: false,
                stops,
                width,
            }],
        }
    }

    /// Builds a multi-line soft-wrapped layout from shaped paragraphs in $O(N)$ time.
    pub fn from_wrapped_paragraphs(
        value: &str,
        map: &DisplayMap,
        paragraphs: &[ShapedParagraph],
        style: EditorStyle,
        outer_bounds: Bounds<Pixels>,
        content_bounds: Bounds<Pixels>,
        zoom: f32,
    ) -> Self {
        let scale = EditorStyle::zoom_scale(zoom);
        let font_size = style.font_size * scale;
        let line_height = style.line_height_px(scale);
        let text_origin_y = f32::from(content_bounds.origin.y);
        let mut rows = Vec::with_capacity(paragraphs.len().max(1));

        for (logical_line, para) in paragraphs.iter().enumerate() {
            let Some(wrapped) = &para.line else {
                rows.push(VisualRow {
                    real_range: para.real_range.clone(),
                    logical_line,
                    soft_wrapped: false,
                    stops: vec![CaretStop {
                        real_byte: para.real_range.start,
                        x: 0.0,
                    }],
                    width: 0.0,
                });
                continue;
            };

            let unwrapped = &wrapped.unwrapped_layout;
            let disp_len = para.display_range.len();
            let glyph_x = GlyphXIndex::from_layout(unwrapped);

            // Collect monotonic local display wrap offsets inside this paragraph.
            let mut break_offsets: Vec<usize> = Vec::with_capacity(wrapped.wrap_boundaries.len());
            let mut prev_local = 0usize;
            for wb in &wrapped.wrap_boundaries {
                let Some(run) = unwrapped.runs.get(wb.run_ix) else {
                    continue;
                };
                let Some(glyph) = run.glyphs.get(wb.glyph_ix) else {
                    continue;
                };
                let local = glyph.index.min(disp_len);
                if local > prev_local && local < disp_len {
                    // Align wrap break to a real grapheme boundary so caret stops
                    // remain valid UTF-8 grapheme boundaries in `value`.
                    let abs_disp = para.display_range.start + local;
                    let real_break = clamp_grapheme(value, map.display_to_real(abs_disp))
                        .clamp(para.real_range.start, para.real_range.end);
                    let aligned_local = map
                        .real_to_display(real_break)
                        .saturating_sub(para.display_range.start)
                        .min(disp_len);
                    if aligned_local > prev_local && aligned_local < disp_len {
                        break_offsets.push(aligned_local);
                        prev_local = aligned_local;
                    }
                }
            }

            let boundaries = map.paragraph_boundaries(value, para.real_range.clone());
            let mut bound_ptr = 0usize;
            let mut glyph_cursor = 0usize;
            let total_segments = break_offsets.len() + 1;

            for seg_idx in 0..total_segments {
                let local_start = if seg_idx == 0 {
                    0
                } else {
                    break_offsets[seg_idx - 1]
                };
                let local_end = if seg_idx < break_offsets.len() {
                    break_offsets[seg_idx]
                } else {
                    disp_len
                };
                let soft_wrapped = seg_idx + 1 < total_segments;

                let abs_disp_start = para.display_range.start + local_start;
                let abs_disp_end = para.display_range.start + local_end;
                let real_start = if seg_idx == 0 {
                    para.real_range.start
                } else {
                    clamp_grapheme(value, map.display_to_real(abs_disp_start))
                        .clamp(para.real_range.start, para.real_range.end)
                };
                let real_end = if !soft_wrapped {
                    para.real_range.end
                } else {
                    clamp_grapheme(value, map.display_to_real(abs_disp_end))
                        .clamp(real_start, para.real_range.end)
                };

                let row_start_x = glyph_x.x_for_single(local_start);
                let row_end_x = if soft_wrapped {
                    glyph_x.x_for_single(local_end)
                } else {
                    f32::from(unwrapped.width)
                };
                let row_width = (row_end_x - row_start_x).max(0.0);

                // Advance boundary pointer to `real_start`.
                while bound_ptr < boundaries.len() && boundaries[bound_ptr].0 < real_start {
                    bound_ptr += 1;
                }
                let mut stops = Vec::new();
                let mut scan = bound_ptr;
                while scan < boundaries.len() && boundaries[scan].0 <= real_end {
                    let (real_b, abs_disp_b) = boundaries[scan];
                    let local_b = abs_disp_b
                        .saturating_sub(para.display_range.start)
                        .min(disp_len);
                    let x = if real_b == real_start {
                        0.0
                    } else if real_b == real_end {
                        row_width
                    } else {
                        (glyph_x.x_for(local_b, &mut glyph_cursor) - row_start_x)
                            .clamp(0.0, row_width)
                    };
                    stops.push(CaretStop {
                        real_byte: real_b,
                        x,
                    });
                    scan += 1;
                }
                if stops.is_empty() {
                    stops.push(CaretStop {
                        real_byte: real_start,
                        x: 0.0,
                    });
                    if real_end > real_start {
                        stops.push(CaretStop {
                            real_byte: real_end,
                            x: row_width,
                        });
                    }
                }
                // Next wrapped segment starts at `real_end`, so back up one step.
                bound_ptr = scan.saturating_sub(1);

                rows.push(VisualRow {
                    real_range: real_start..real_end,
                    logical_line,
                    soft_wrapped,
                    stops,
                    width: row_width,
                });
            }
        }

        if rows.is_empty() {
            rows.push(VisualRow {
                real_range: 0..0,
                logical_line: 0,
                soft_wrapped: false,
                stops: vec![CaretStop {
                    real_byte: 0,
                    x: 0.0,
                }],
                width: 0.0,
            });
        }

        Self {
            outer_bounds,
            content_bounds,
            zoom: scale,
            font_size,
            line_height,
            multiline: true,
            text_origin_y,
            rows,
        }
    }

    /// Deterministic pure-math builder for unit tests without a live GPUI window.
    /// Wraps each grapheme with uniform `char_width` against `content_bounds.size.width`
    /// when `style.multiline` is true.
    #[cfg(test)]
    pub fn synthetic(
        value: &str,
        style: EditorStyle,
        outer_bounds: Bounds<Pixels>,
        zoom: f32,
        char_width: f32,
    ) -> Self {
        let scale = EditorStyle::zoom_scale(zoom);
        let content_bounds = style.content_bounds(outer_bounds, scale);
        let font_size = style.font_size * scale;
        let line_height = style.line_height_px(scale);
        let map = DisplayMap::build(value, style);
        let wrap_w = f32::from(content_bounds.size.width).max(char_width);

        if !style.multiline {
            let content_h = f32::from(content_bounds.size.height);
            let text_origin_y =
                f32::from(content_bounds.origin.y) + ((content_h - line_height) * 0.5).max(0.0);
            let bounds = map.paragraph_boundaries(value, 0..value.len());
            let mut stops = Vec::with_capacity(bounds.len());
            for (idx, &(real_b, _)) in bounds.iter().enumerate() {
                stops.push(CaretStop {
                    real_byte: real_b,
                    x: idx as f32 * char_width,
                });
            }
            let width = stops.last().map_or(0.0, |s| s.x);
            return Self {
                outer_bounds,
                content_bounds,
                zoom: scale,
                font_size,
                line_height,
                multiline: false,
                text_origin_y,
                rows: vec![VisualRow {
                    real_range: 0..value.len(),
                    logical_line: 0,
                    soft_wrapped: false,
                    stops,
                    width,
                }],
            };
        }

        let mut rows = Vec::new();
        for (logical_line, para) in logical_lines(value).into_iter().enumerate() {
            let bounds = map.paragraph_boundaries(value, para.clone());
            let graphemes = bounds.len().saturating_sub(1);
            if graphemes == 0 {
                rows.push(VisualRow {
                    real_range: para.clone(),
                    logical_line,
                    soft_wrapped: false,
                    stops: vec![CaretStop {
                        real_byte: para.start,
                        x: 0.0,
                    }],
                    width: 0.0,
                });
                continue;
            }
            let max_per_row = (wrap_w / char_width).floor().max(1.0) as usize;
            let mut start_g = 0usize;
            while start_g < graphemes {
                let end_g = (start_g + max_per_row).min(graphemes);
                let soft_wrapped = end_g < graphemes;
                let real_start = bounds[start_g].0;
                let real_end = bounds[end_g].0;
                let mut stops = Vec::with_capacity(end_g - start_g + 1);
                for (offset, &(real_byte, _)) in bounds[start_g..=end_g].iter().enumerate() {
                    stops.push(CaretStop {
                        real_byte,
                        x: offset as f32 * char_width,
                    });
                }
                let width = (end_g - start_g) as f32 * char_width;
                rows.push(VisualRow {
                    real_range: real_start..real_end,
                    logical_line,
                    soft_wrapped,
                    stops,
                    width,
                });
                start_g = end_g;
            }
        }

        Self {
            outer_bounds,
            content_bounds,
            zoom: scale,
            font_size,
            line_height,
            multiline: true,
            text_origin_y: f32::from(content_bounds.origin.y),
            rows,
        }
    }

    pub fn total_height(&self) -> f32 {
        self.rows.len() as f32 * self.line_height
    }

    pub fn max_scroll_x(&self) -> f32 {
        if self.multiline {
            return 0.0;
        }
        let content_w = f32::from(self.content_bounds.size.width);
        let row_w = self.rows.first().map_or(0.0, |r| r.width);
        (row_w + CARET_RIGHT_MARGIN - content_w).max(0.0)
    }

    pub fn max_scroll_y(&self) -> f32 {
        if !self.multiline {
            return 0.0;
        }
        let content_h = f32::from(self.content_bounds.size.height);
        (self.total_height() - content_h).max(0.0)
    }

    pub fn visible_rows(&self) -> usize {
        if !self.multiline {
            return 1;
        }
        (f32::from(self.content_bounds.size.height) / self.line_height)
            .floor()
            .max(1.0) as usize
    }

    pub fn clamp_scroll(&self, scroll_x: &mut f32, scroll_y: &mut f32) {
        if !scroll_x.is_finite() {
            *scroll_x = 0.0;
        }
        if !scroll_y.is_finite() {
            *scroll_y = 0.0;
        }
        *scroll_x = scroll_x.clamp(0.0, self.max_scroll_x());
        *scroll_y = scroll_y.clamp(0.0, self.max_scroll_y());
    }

    /// Applies CSS-pixel wheel deltas (`dx_css`, `dy_css`). Returns `true` if
    /// the scroll offset actually changed.
    pub fn scroll_by(
        &self,
        dx_css: f32,
        dy_css: f32,
        scroll_x: &mut f32,
        scroll_y: &mut f32,
    ) -> bool {
        let old_x = *scroll_x;
        let old_y = *scroll_y;
        if self.multiline {
            if dy_css.is_finite() {
                *scroll_y += dy_css * self.zoom;
            }
        } else if dx_css.is_finite() {
            *scroll_x += dx_css * self.zoom;
        }
        self.clamp_scroll(scroll_x, scroll_y);
        (*scroll_x - old_x).abs() > 0.01 || (*scroll_y - old_y).abs() > 0.01
    }

    /// Finds the visual row index that owns `(real_byte, affinity)`.
    pub fn row_index_for_byte(&self, real_byte: usize, affinity: CaretAffinity) -> usize {
        for (idx, row) in self.rows.iter().enumerate() {
            if real_byte < row.real_range.start {
                return idx;
            }
            if real_byte < row.real_range.end {
                return idx;
            }
            if real_byte == row.real_range.end {
                if row.soft_wrapped
                    && affinity == CaretAffinity::Downstream
                    && idx + 1 < self.rows.len()
                {
                    return idx + 1;
                }
                return idx;
            }
        }
        self.rows.len().saturating_sub(1)
    }

    pub fn caret_position(&self, real_byte: usize, affinity: CaretAffinity) -> (usize, f32) {
        let row_idx = self.row_index_for_byte(real_byte, affinity);
        let x = self.rows[row_idx].x_for_byte(real_byte);
        (row_idx, x)
    }

    /// Adjusts `scroll_x` / `scroll_y` minimally so the caret stays visible inside
    /// `content_bounds`.
    pub fn reveal_caret(
        &self,
        real_byte: usize,
        affinity: CaretAffinity,
        scroll_x: &mut f32,
        scroll_y: &mut f32,
    ) {
        self.clamp_scroll(scroll_x, scroll_y);
        let (row_idx, caret_x) = self.caret_position(real_byte, affinity);
        if self.multiline {
            let content_h = f32::from(self.content_bounds.size.height);
            let row_top = row_idx as f32 * self.line_height;
            let row_bottom = row_top + self.line_height;
            if row_top < *scroll_y {
                *scroll_y = row_top;
            } else if row_bottom > *scroll_y + content_h {
                *scroll_y = row_bottom - content_h;
            }
            *scroll_x = 0.0;
        } else {
            let content_w = f32::from(self.content_bounds.size.width);
            if caret_x < *scroll_x {
                *scroll_x = caret_x;
            } else if caret_x + CARET_RIGHT_MARGIN > *scroll_x + content_w {
                *scroll_x = caret_x + CARET_RIGHT_MARGIN - content_w;
            }
            *scroll_y = 0.0;
        }
        self.clamp_scroll(scroll_x, scroll_y);
    }

    /// Maps a window-coordinate point to the nearest `(real_byte, affinity)`.
    pub fn hit_test(
        &self,
        pos: Point<Pixels>,
        scroll_x: f32,
        scroll_y: f32,
    ) -> (usize, CaretAffinity) {
        let local_x = f32::from(pos.x) - f32::from(self.content_bounds.origin.x) + scroll_x;
        let row_idx = if self.multiline {
            let doc_y = f32::from(pos.y) - self.text_origin_y + scroll_y;
            if doc_y <= 0.0 {
                0
            } else {
                ((doc_y / self.line_height).floor() as usize).min(self.rows.len().saturating_sub(1))
            }
        } else {
            0
        };
        self.rows[row_idx].closest_byte_for_x(local_x)
    }

    /// Moves visually by `delta_rows` rows, keeping `preferred_x` across shorter rows.
    /// Returns `(next_real_byte, next_affinity, preferred_x)`.
    pub fn vertical_move(
        &self,
        real_byte: usize,
        affinity: CaretAffinity,
        delta_rows: isize,
        preferred_x: Option<f32>,
    ) -> (usize, CaretAffinity, f32) {
        let (row_idx, cur_x) = self.caret_position(real_byte, affinity);
        let target_x = preferred_x.unwrap_or(cur_x);
        let next_idx = row_idx as isize + delta_rows;
        if next_idx < 0 {
            let first_byte = self.rows.first().map_or(0, |r| r.real_range.start);
            return (first_byte, CaretAffinity::Downstream, target_x);
        }
        if next_idx as usize >= self.rows.len() {
            let last_byte = self.rows.last().map_or(0, |r| r.real_range.end);
            return (last_byte, CaretAffinity::Downstream, target_x);
        }
        let (next_byte, next_aff) = self.rows[next_idx as usize].closest_byte_for_x(target_x);
        (next_byte, next_aff, target_x)
    }

    pub fn visual_home(&self, real_byte: usize, affinity: CaretAffinity) -> (usize, CaretAffinity) {
        let row_idx = self.row_index_for_byte(real_byte, affinity);
        (
            self.rows[row_idx].real_range.start,
            CaretAffinity::Downstream,
        )
    }

    pub fn visual_end(&self, real_byte: usize, affinity: CaretAffinity) -> (usize, CaretAffinity) {
        let row_idx = self.row_index_for_byte(real_byte, affinity);
        let row = &self.rows[row_idx];
        let aff = if row.soft_wrapped {
            CaretAffinity::Upstream
        } else {
            CaretAffinity::Downstream
        };
        (row.real_range.end, aff)
    }

    pub fn row_top_y(&self, row_idx: usize, scroll_y: f32) -> f32 {
        self.text_origin_y + row_idx as f32 * self.line_height - scroll_y
    }

    /// Caret rectangle in window coordinates (1px wide, `line_height` tall).
    pub fn caret_rect(
        &self,
        real_byte: usize,
        affinity: CaretAffinity,
        scroll_x: f32,
        scroll_y: f32,
    ) -> Bounds<Pixels> {
        let (row_idx, caret_x) = self.caret_position(real_byte, affinity);
        let x = f32::from(self.content_bounds.origin.x) + caret_x - scroll_x;
        let y = self.row_top_y(row_idx, scroll_y);
        let h = self.line_height.max(1.0);
        Bounds::new(point(px(x), px(y)), size(px(1.0), px(h)))
    }

    /// Returns visible highlight rectangles in window coordinates for `range`
    /// (used for selection highlights, IME underlines, and `selection_bounds_for_range`).
    pub fn range_rects(
        &self,
        range: Range<usize>,
        scroll_x: f32,
        scroll_y: f32,
        include_newline_indicator: bool,
    ) -> Vec<Bounds<Pixels>> {
        if range.is_empty() {
            return Vec::new();
        }
        let origin_x = f32::from(self.content_bounds.origin.x);
        let clip_top = f32::from(self.content_bounds.origin.y);
        let clip_bottom = f32::from(self.content_bounds.bottom());
        let newline_w = if include_newline_indicator {
            (self.font_size * 0.35).max(4.0)
        } else {
            0.0
        };

        let mut rects = Vec::new();
        for (row_idx, row) in self.rows.iter().enumerate() {
            let y = self.row_top_y(row_idx, scroll_y);
            if y + self.line_height < clip_top {
                continue;
            }
            if y > clip_bottom {
                break;
            }
            if range.end < row.real_range.start {
                break;
            }
            if range.start > row.real_range.end {
                continue;
            }
            // Non-empty selection ending right at the start of a row does not highlight this row.
            if range.end == row.real_range.start {
                continue;
            }
            // Selection starting at the end of a non-empty row only highlights if it includes `\n`.
            let includes_newline = !row.soft_wrapped && range.end > row.real_range.end;
            if range.start == row.real_range.end && !includes_newline {
                continue;
            }

            let seg_start = range.start.max(row.real_range.start);
            let seg_end = range.end.min(row.real_range.end);
            let x0 = origin_x + row.x_for_byte(seg_start) - scroll_x;
            let mut x1 = origin_x + row.x_for_byte(seg_end) - scroll_x;
            if includes_newline {
                x1 += newline_w;
            }
            let w = (x1 - x0).max(0.0);
            if w > 0.0 {
                rects.push(Bounds::new(
                    point(px(x0), px(y)),
                    size(px(w), px(self.line_height)),
                ));
            }
        }
        rects
    }

    /// Computes IME candidate-window anchor rectangle in window coordinates for
    /// `range` (clamped inside `content_bounds` so off-screen carets still anchor cleanly).
    pub fn ime_bounds_for_range(
        &self,
        range: Range<usize>,
        affinity: CaretAffinity,
        scroll_x: f32,
        scroll_y: f32,
    ) -> Bounds<Pixels> {
        let origin_x = f32::from(self.content_bounds.origin.x);
        let start_affinity = if range.start < range.end {
            CaretAffinity::Downstream
        } else {
            affinity
        };
        let row_idx = self.row_index_for_byte(range.start, start_affinity);
        let row = &self.rows[row_idx];
        let raw_x = origin_x + row.x_for_byte(range.start) - scroll_x;
        let raw_end_x = if range.end > range.start {
            origin_x + row.x_for_byte(range.end.min(row.real_range.end)) - scroll_x
        } else {
            raw_x
        };
        let raw_y = self.row_top_y(row_idx, scroll_y);

        let min_x = f32::from(self.content_bounds.origin.x);
        let max_x = f32::from(self.content_bounds.right());
        let min_y = f32::from(self.content_bounds.origin.y);
        let content_bottom = f32::from(self.content_bounds.bottom());
        let max_y = (content_bottom - self.line_height).max(min_y);

        let x = raw_x.clamp(min_x, max_x);
        let end_x = raw_end_x.clamp(x, max_x);
        let y = if raw_y < min_y {
            min_y
        } else if raw_y >= content_bottom {
            max_y
        } else {
            raw_y
        };
        let width = (end_x - x).max(1.0);
        Bounds::new(
            point(px(x), px(y)),
            size(px(width), px(self.line_height.max(1.0))),
        )
    }

    /// Subtle right-edge scrollbar thumb for vertically overflowing multiline textareas.
    pub fn scrollbar_thumb(&self, scroll_y: f32) -> Option<Bounds<Pixels>> {
        if !self.multiline {
            return None;
        }
        let max_scroll = self.max_scroll_y();
        if max_scroll <= 0.5 {
            return None;
        }
        let total_h = self.total_height();
        let outer_h = f32::from(self.outer_bounds.size.height);
        let track_margin = 3.0;
        let track_h = outer_h - track_margin * 2.0;
        if track_h <= SCROLLBAR_MIN_THUMB {
            return None;
        }
        let visible_h = f32::from(self.content_bounds.size.height);
        let thumb_h = (track_h * (visible_h / total_h)).clamp(SCROLLBAR_MIN_THUMB, track_h);
        let ratio = (scroll_y / max_scroll).clamp(0.0, 1.0);
        let thumb_y =
            f32::from(self.outer_bounds.origin.y) + track_margin + (track_h - thumb_h) * ratio;
        let thumb_x = (f32::from(self.outer_bounds.right()) - SCROLLBAR_WIDTH - 2.0)
            .max(f32::from(self.outer_bounds.origin.x));
        Some(Bounds::new(
            point(px(thumb_x), px(thumb_y)),
            size(px(SCROLLBAR_WIDTH), px(thumb_h)),
        ))
    }
}

/// Splits `value` into `(real_range, display_range)` pairs for each logical paragraph.
pub(super) fn paragraph_ranges(value: &str, map: &DisplayMap) -> Vec<(Range<usize>, Range<usize>)> {
    logical_lines(value)
        .into_iter()
        .map(|real_range| {
            let disp_start = map.real_to_display(real_range.start);
            let disp_end = map.real_to_display(real_range.end);
            (real_range, disp_start..disp_end)
        })
        .collect()
}
