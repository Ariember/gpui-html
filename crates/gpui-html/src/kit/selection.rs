//! One Kit participant per preview. Kit sees the painted glyph geometry,
//! while the copied range is always sliced from the engine's logical text.
use crate::HtmlSession;
use gpui_html_protocol::{
    TabId, TextDecorationStyle, TextRun as HtmlRun, TextShadow as HtmlTextShadow,
};
use gpui_kit::{
    base::{TextSelectionHandle, TextSelectionRegistration, TextSelectionRun},
    *,
};
use std::{ops::Range, sync::Arc};
use unicode_segmentation::{GraphemeCursor, UnicodeSegmentation};

fn is_grapheme_boundary(text: &str, byte: usize) -> bool {
    if byte == 0 || byte == text.len() {
        return true;
    }
    if byte > text.len() || !text.is_char_boundary(byte) {
        return false;
    }
    GraphemeCursor::new(byte, text.len(), true).is_boundary(text, 0) == Ok(true)
}

fn caret_boundary(text: &str, byte: usize) -> usize {
    let offset = text.floor_char_boundary(byte.min(text.len()));
    let mut cursor = GraphemeCursor::new(offset, text.len(), true);
    if cursor.is_boundary(text, 0) == Ok(true) {
        offset
    } else {
        // The complete run is available, including every byte of this cluster.
        cursor
            .prev_boundary(text, 0)
            .expect("complete text run")
            .unwrap_or(0)
    }
}

fn ceil_grapheme_boundary(text: &str, byte: usize) -> usize {
    let offset = text.ceil_char_boundary(byte.min(text.len()));
    let mut cursor = GraphemeCursor::new(offset, text.len(), true);
    if cursor.is_boundary(text, 0) == Ok(true) {
        offset
    } else {
        // The complete run is available, including every byte of this cluster.
        cursor
            .next_boundary(text, 0)
            .expect("complete text run")
            .unwrap_or(text.len())
    }
}

pub(crate) fn participant(
    tab: TabId,
    generation: Option<u64>,
    session: WeakEntity<HtmlSession>,
    cx: &mut App,
) -> TextSelectionHandle {
    let handle = TextSelectionHandle::new("", cx);
    handle.copy_with(
        move |cx| {
            let Some(session) = session.upgrade() else {
                return String::new();
            };
            let session = session.read(cx);
            session
                .scene(tab)
                .filter(|scene| Some(scene.header.stamp.generation) == generation)
                .and_then(|scene| scene.text.get(session.selection(tab)?).map(str::to_owned))
                .unwrap_or_default()
        },
        cx,
    );
    handle
}

#[derive(Default)]
pub(crate) struct Lines {
    pub runs: Vec<TextSelectionRun>,
    geometry: Vec<Geometry>,
    extras: Vec<RunExtras>,
}

struct Geometry {
    logical: Range<usize>,
    clip: Bounds<Pixels>,
    line: Arc<LineLayout>,
    spaced: Option<SpacedLayout>,
    rtl: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct SpacedStop {
    byte: usize,
    x: Pixels,
}

#[derive(Clone, Debug, PartialEq)]
struct PlannedCluster {
    range: Range<usize>,
    x_start: Pixels,
    x_end: Pixels,
}

#[derive(Clone, Debug, PartialEq)]
struct SpacedCluster {
    range: Range<usize>,
    x_start: Pixels,
    ink_width: Pixels,
}

#[derive(Clone, Debug, PartialEq)]
struct SpacedLayout {
    /// Caret stops at valid extended grapheme boundaries, strictly ascending by byte
    /// offset from `0` to `text.len()`, stored in window coordinates.
    stops: Vec<SpacedStop>,
    /// Painted grapheme-aligned slices partitioning `0..text.len()` in logical order.
    clusters: Vec<SpacedCluster>,
}

fn should_space_run(run: &HtmlRun, text: &str) -> bool {
    run.letter_spacing.is_finite()
        && run.letter_spacing.abs() > 0.05
        && !run.rtl
        && run.ellipsis_width.is_none()
        && run.clusters.len() >= 2
        && text.len() <= 256
}

fn plan_spaced_clusters(
    text: &str,
    raw_clusters: &[(usize, f32)],
    origin_x: Pixels,
    fallback_width: Pixels,
    scale: f32,
) -> Option<Vec<PlannedCluster>> {
    if text.is_empty() || raw_clusters.len() < 2 || !scale.is_finite() || scale <= 0. {
        return None;
    }

    let mut stops: Vec<SpacedStop> = Vec::with_capacity(raw_clusters.len());
    for &(raw_byte, x_css) in raw_clusters {
        if !x_css.is_finite() {
            continue;
        }
        // Trimming trailing `\n`/`\r` from `run.text` can leave the final Parley stop
        // past `text.len()`; clamping keeps the trailing grapheme instead of dropping it.
        let byte = raw_byte.min(text.len());
        if !is_grapheme_boundary(text, byte) {
            continue;
        }
        let x = origin_x + px(scale * x_css);
        if let Some(last) = stops.last() {
            if byte < last.byte {
                return None;
            }
            if byte == last.byte {
                continue;
            }
        }
        stops.push(SpacedStop { byte, x });
    }

    if stops.is_empty() {
        return None;
    }
    if stops[0].byte != 0 {
        stops.insert(
            0,
            SpacedStop {
                byte: 0,
                x: origin_x,
            },
        );
    }
    if let Some(&last) = stops.last()
        && last.byte < text.len()
    {
        let end_x = if f32::from(fallback_width).is_finite() {
            origin_x + fallback_width
        } else {
            last.x
        };
        stops.push(SpacedStop {
            byte: text.len(),
            x: end_x,
        });
    }
    if stops.len() < 2 {
        return None;
    }

    let planned: Vec<PlannedCluster> = stops
        .windows(2)
        .map(|pair| PlannedCluster {
            range: pair[0].byte..pair[1].byte,
            x_start: pair[0].x,
            x_end: pair[1].x,
        })
        .collect();
    (!planned.is_empty()).then_some(planned)
}

fn internal_glyph_x(runs: &[ShapedRun], rel_byte: usize) -> Option<Pixels> {
    runs.iter()
        .flat_map(|run| &run.glyphs)
        .find(|glyph| glyph.index == rel_byte)
        .map(|glyph| glyph.position.x)
}

impl SpacedLayout {
    fn from_shaped<'a>(
        text: &str,
        entries: impl IntoIterator<Item = (PlannedCluster, Pixels, &'a [ShapedRun])>,
    ) -> Option<Self> {
        let mut clusters = Vec::new();
        let mut stops = Vec::new();

        for (planned, ink_width, shaped_runs) in entries {
            let slice = text.get(planned.range.clone())?;
            if slice.is_empty() {
                continue;
            }
            if stops.is_empty() {
                stops.push(SpacedStop {
                    byte: planned.range.start,
                    x: planned.x_start,
                });
            }

            // If Parley grouped multiple graphemes into one visual cluster (e.g. a ligature),
            // expose every internal grapheme boundary so carets and selections stay aligned.
            let graphemes: Vec<usize> = slice.grapheme_indices(true).map(|(i, _)| i).collect();
            let count = graphemes.len();
            if count > 1 {
                let advance = planned.x_end - planned.x_start;
                for (g_idx, &rel_byte) in graphemes.iter().enumerate().skip(1) {
                    let x = if advance > px(0.) {
                        internal_glyph_x(shaped_runs, rel_byte)
                            .filter(|&gx| gx > px(0.) && gx < advance)
                            .map_or_else(
                                || planned.x_start + advance * (g_idx as f32 / count as f32),
                                |gx| planned.x_start + gx,
                            )
                    } else {
                        planned.x_start + advance * (g_idx as f32 / count as f32)
                    };
                    stops.push(SpacedStop {
                        byte: planned.range.start + rel_byte,
                        x,
                    });
                }
            }

            stops.push(SpacedStop {
                byte: planned.range.end,
                x: planned.x_end,
            });
            clusters.push(SpacedCluster {
                range: planned.range,
                x_start: planned.x_start,
                ink_width: ink_width.max(px(0.)),
            });
        }

        if clusters.is_empty() || stops.len() < 2 {
            return None;
        }
        Some(Self { stops, clusters })
    }

    fn visual_x_span(&self) -> (Pixels, Pixels) {
        let mut stop_min = self.stops[0].x;
        let mut stop_max = stop_min;
        for stop in &self.stops[1..] {
            stop_min = stop_min.min(stop.x);
            stop_max = stop_max.max(stop.x);
        }
        if stop_max > stop_min {
            return (stop_min, stop_max);
        }

        let mut ink_min = self.clusters[0].x_start;
        let mut ink_max = ink_min + self.clusters[0].ink_width;
        for cluster in &self.clusters[1..] {
            ink_min = ink_min.min(cluster.x_start);
            ink_max = ink_max.max(cluster.x_start + cluster.ink_width);
        }
        if ink_max > ink_min {
            (ink_min, ink_max)
        } else {
            (stop_min, stop_max)
        }
    }

    fn closest_byte_for_x(&self, x: Pixels) -> usize {
        let mut min_stop = self.stops[0];
        let mut max_stop = self.stops[0];
        for &stop in &self.stops[1..] {
            if stop.x < min_stop.x {
                min_stop = stop;
            }
            if stop.x >= max_stop.x {
                max_stop = stop;
            }
        }
        if max_stop.x <= min_stop.x {
            let (ink_left, ink_right) = self.visual_x_span();
            if ink_right > ink_left {
                let first_byte = self.stops[0].byte;
                let last_byte = self.stops.last().map_or(first_byte, |s| s.byte);
                return if x <= ink_left + (ink_right - ink_left) * 0.5 {
                    first_byte
                } else {
                    last_byte
                };
            }
        }
        if x < min_stop.x {
            return min_stop.byte;
        }
        if x > max_stop.x {
            return max_stop.byte;
        }

        let mut best = self.stops[0];
        let mut best_dist = (x - best.x).abs();
        for &stop in &self.stops[1..] {
            let dist = (x - stop.x).abs();
            if dist < best_dist {
                best = stop;
                best_dist = dist;
            }
        }
        best.byte
    }

    fn x_for_byte(&self, byte: usize) -> Pixels {
        match self.stops.binary_search_by_key(&byte, |s| s.byte) {
            Ok(i) => self.stops[i].x,
            Err(0) => self.stops[0].x,
            Err(i) if i >= self.stops.len() => self.stops.last().map_or(self.stops[0].x, |s| s.x),
            Err(i) => {
                let a = self.stops[i - 1];
                let b = self.stops[i];
                let t = (byte - a.byte) as f32 / (b.byte - a.byte) as f32;
                a.x + (b.x - a.x) * t
            }
        }
    }

    fn x_range_for_bytes(&self, text: &str, range: Range<usize>) -> Option<(Pixels, Pixels)> {
        let clamped_from = range.start.min(text.len());
        let clamped_to = range.end.min(text.len());
        if clamped_from >= clamped_to {
            return None;
        }
        let start = caret_boundary(text, clamped_from);
        let end = ceil_grapheme_boundary(text, clamped_to);
        if start >= end {
            return None;
        }

        let i_start = self
            .stops
            .binary_search_by_key(&start, |s| s.byte)
            .unwrap_or_else(|i| i.saturating_sub(1));
        let i_end = self
            .stops
            .binary_search_by_key(&end, |s| s.byte)
            .unwrap_or_else(|i| i.min(self.stops.len() - 1));

        let (mut lo, mut hi) = if i_start <= i_end {
            let mut lo = self.stops[i_start].x;
            let mut hi = lo;
            for stop in &self.stops[i_start..=i_end] {
                lo = lo.min(stop.x);
                hi = hi.max(stop.x);
            }
            (lo, hi)
        } else {
            let x1 = self.x_for_byte(start);
            let x2 = self.x_for_byte(end);
            (x1.min(x2), x1.max(x2))
        };

        if hi <= lo {
            let mut found = false;
            for cluster in &self.clusters {
                if cluster.range.end > start
                    && cluster.range.start < end
                    && cluster.ink_width > px(0.)
                {
                    let c_lo = cluster.x_start;
                    let c_hi = cluster.x_start + cluster.ink_width;
                    if !found {
                        lo = c_lo;
                        hi = c_hi;
                        found = true;
                    } else {
                        lo = lo.min(c_lo);
                        hi = hi.max(c_hi);
                    }
                }
            }
        }

        (hi > lo).then_some((lo, hi))
    }
}

struct RunExtras {
    baseline: Pixels,
    left: Pixels,
    deco_width: Pixels,
    ascent: Pixels,
    underline: bool,
    strikethrough: bool,
    overline: bool,
    decoration_color: u32,
    decoration_style: TextDecorationStyle,
    decoration_thickness: Pixels,
    underline_offset: Pixels,
    strikethrough_offset: Pixels,
    underline_exclusions: Vec<Range<Pixels>>,
    shadows: Vec<(Point<Pixels>, ShapedLine)>,
    spaced_glyphs: Vec<(Point<Pixels>, ShapedLine)>,
    top: Pixels,
    line_height: Pixels,
}

fn build_font(run: &HtmlRun) -> Font {
    let mut text_font = font(run.family.clone());
    text_font.weight = FontWeight(f32::from(run.weight).clamp(1., 1000.));
    if run.italic {
        text_font.style = FontStyle::Italic;
    }
    if !run.fallbacks.is_empty() {
        text_font.fallbacks = Some(FontFallbacks(Arc::new(run.fallbacks.clone())));
    }
    if run.small_caps {
        text_font.features = FontFeatures(Arc::new(vec![("smcp".into(), 1)]));
    }
    text_font
}

fn paint_styled_line(
    origin: Point<Pixels>,
    width: Pixels,
    thickness: Pixels,
    color: Hsla,
    style: TextDecorationStyle,
    exclusions: &[Range<Pixels>],
    window: &mut Window,
) {
    if width <= px(0.) || thickness <= px(0.) {
        return;
    }
    match style {
        TextDecorationStyle::Solid | TextDecorationStyle::Wavy => {
            let ustyle = UnderlineStyle {
                thickness,
                color: Some(color),
                wavy: style == TextDecorationStyle::Wavy,
            };
            if exclusions.is_empty() {
                window.paint_underline(origin, width, &ustyle);
            } else {
                let sf = window.scale_factor();
                let scaled: Vec<Range<ScaledPixels>> = exclusions
                    .iter()
                    .map(|r| r.start.scale(sf)..r.end.scale(sf))
                    .collect();
                window.paint_underline_with_exclusions(origin, width, &ustyle, &scaled);
            }
        }
        TextDecorationStyle::Double => {
            let gap = (thickness * 1.6).max(px(2.));
            let style = UnderlineStyle {
                thickness,
                color: Some(color),
                wavy: false,
            };
            window.paint_underline(origin, width, &style);
            window.paint_underline(origin + point(px(0.), gap), width, &style);
        }
        TextDecorationStyle::Dotted | TextDecorationStyle::Dashed => {
            let w = f32::from(thickness).max(1.);
            let dash = if style == TextDecorationStyle::Dotted {
                [px(0.01), px((w * 2.2).max(2.5))]
            } else {
                [px((w * 3.0).max(3.5)), px((w * 2.0).max(2.5))]
            };
            let cap = if style == TextDecorationStyle::Dotted {
                LineCap::Round
            } else {
                LineCap::Butt
            };
            let mut builder = PathBuilder::stroke(px(w))
                .with_style(PathStyle::Stroke(StrokeOptions {
                    line_width: w,
                    line_cap: cap,
                    line_join: LineJoin::Round,
                    miter_limit: 4.0,
                }))
                .dash_array(&dash);
            let y = origin.y + px(w * 0.5);
            builder.move_to(point(origin.x, y));
            builder.line_to(point(origin.x + width, y));
            if let Ok(path) = builder.build() {
                window.paint_path(path, color);
            }
        }
    }
}

fn truncate_with_ellipsis(
    text: &str,
    max_width: Pixels,
    font_size: Pixels,
    text_font: &Font,
    color: Hsla,
    window: &Window,
) -> Option<SharedString> {
    let ellipsis = "…";
    let e_run = TextRun {
        len: ellipsis.len(),
        font: text_font.clone(),
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let e_width = window
        .text_system()
        .shape_line(ellipsis.into(), font_size, &[e_run], None)
        .width();
    if max_width <= e_width {
        return Some(ellipsis.into());
    }
    let avail = max_width - e_width;
    let full_run = TextRun {
        len: text.len(),
        font: text_font.clone(),
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let full =
        window
            .text_system()
            .shape_line(text.to_owned().into(), font_size, &[full_run], None);
    if full.width() <= avail {
        let prefix = text.trim_end();
        return Some(format!("{prefix}{ellipsis}").into());
    }
    let mut cut = full.index_for_x(avail).unwrap_or(text.len());
    cut = caret_boundary(text, cut);
    let prefix = text[..cut].trim_end();
    Some(format!("{prefix}{ellipsis}").into())
}

impl Lines {
    /// The only GPUI text layout is an unwrapped fragment of an existing
    /// Blitz line. The measured ascent adjusts its origin to preserve baseline.
    #[allow(clippy::too_many_arguments)]
    pub fn shape(
        &mut self,
        run: &HtmlRun,
        bounds: Bounds<Pixels>,
        baseline: Pixels,
        scale: f32,
        clip: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<usize> {
        if run.text.is_empty() || run.rect.height <= 0. || !run.size.is_finite() || run.size <= 0. {
            return None;
        }
        let raw = run.text.trim_end_matches(['\n', '\r']);
        if raw.is_empty() {
            return None;
        }
        let font_size = px((scale * run.size).clamp(1., 512.));
        let text_font = build_font(run);
        let color: Hsla = rgba(run.color).into();

        // Visually apply `text-overflow: ellipsis` when requested without mutating
        // logical copy/search text in `scene.text`.
        let text: SharedString = if let Some(limit_css) = run.ellipsis_width {
            let max_w = px((scale * limit_css).max(0.));
            truncate_with_ellipsis(raw, max_w, font_size, &text_font, color, window)
                .unwrap_or_else(|| raw.to_owned().into())
        } else {
            raw.to_owned().into()
        };

        let style = TextStyleRefinement {
            font_size: Some(font_size.into()),
            line_height: Some(bounds.size.height.max(px(1.)).into()),
            white_space: Some(WhiteSpace::Nowrap),
            text_align: Some(TextAlign::Left),
            ..Default::default()
        };
        // Decorations are painted once in `paint_run` with exact CSS font metrics
        // (eliminating double-underlines and supporting wavy/dashed/dotted/double/overline).
        let styled = StyledText::new(text.clone()).with_runs(vec![TextRun {
            len: text.len(),
            font: text_font.clone(),
            color,
            background_color: None,
            underline: None,
            strikethrough: None,
        }]);
        let layout = styled.layout().clone();
        let mut element = styled.into_any_element();
        window.with_text_style(Some(style), |window| {
            element.layout_as_root(
                size(AvailableSpace::MaxContent, AvailableSpace::MaxContent),
                window,
                cx,
            );
        });
        let line = layout.line_layout_for_index(0)?.unwrapped_layout.clone();
        let line_height = layout.line_height();
        let top = baseline - (line_height + line.ascent - line.descent) / 2.;
        element.prepaint_at(point(bounds.left(), top), window, cx);

        // When explicit CSS letter-spacing is applied, place each grapheme cluster
        // at Parley's exact pre-computed horizontal offset so tracking matches browsers,
        // and reuse the exact same cluster coordinates for bounds, hit-testing and highlights.
        let mut spaced_glyphs = Vec::new();
        let mut spaced_layout = None;
        if should_space_run(run, &text)
            && let Some(planned) = plan_spaced_clusters(
                &text,
                &run.clusters,
                bounds.left(),
                bounds.size.width,
                scale,
            )
        {
            let mut shaped_lines = Vec::with_capacity(planned.len());
            for item in planned {
                let cluster = &text[item.range.clone()];
                let c_run = TextRun {
                    len: cluster.len(),
                    font: text_font.clone(),
                    color,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                let shaped = window.text_system().shape_line(
                    cluster.to_owned().into(),
                    font_size,
                    &[c_run],
                    None,
                );
                shaped_lines.push((item, shaped));
            }
            if let Some(spaced) = SpacedLayout::from_shaped(
                &text,
                shaped_lines
                    .iter()
                    .map(|(item, shaped)| (item.clone(), shaped.width(), shaped.runs.as_slice())),
            ) {
                spaced_glyphs = shaped_lines
                    .into_iter()
                    .map(|(item, shaped)| (point(item.x_start, top), shaped))
                    .collect();
                spaced_layout = Some(spaced);
            }
        }

        let painted = if let Some(spaced) = &spaced_layout {
            let base = layout.bounds();
            let (left, right) = spaced.visual_x_span();
            Bounds::from_corners(point(left, base.top()), point(right, base.bottom()))
        } else {
            layout.bounds()
        };
        let clip = clip.intersect(&painted);
        if clip.is_empty() {
            return None;
        }

        // Pre-shape CSS text-shadows (if any) in back-to-front order.
        let mut shadows = Vec::with_capacity(run.shadows.len());
        for &HtmlTextShadow {
            offset_x,
            offset_y,
            blur,
            color: sh_color,
        } in run.shadows.iter().rev()
        {
            if sh_color & 255 == 0 {
                continue;
            }
            let mut sh_hsla: Hsla = rgba(sh_color).into();
            // Soften alpha gently when blur > 0 to approximate Gaussian text-shadow diffusion.
            if blur > 0. {
                sh_hsla.a *= (1.0 / (1.0 + blur * 0.12)).clamp(0.25, 0.9);
            }
            let sh_offset = point(px(scale * offset_x), px(scale * offset_y));
            if let Some(spaced) = &spaced_layout {
                for cluster in &spaced.clusters {
                    let slice = &text[cluster.range.clone()];
                    let sh_run = TextRun {
                        len: slice.len(),
                        font: text_font.clone(),
                        color: sh_hsla,
                        background_color: None,
                        underline: None,
                        strikethrough: None,
                    };
                    let shaped = window.text_system().shape_line(
                        slice.to_owned().into(),
                        font_size,
                        &[sh_run],
                        None,
                    );
                    shadows.push((point(cluster.x_start, top) + sh_offset, shaped));
                }
            } else {
                let sh_run = TextRun {
                    len: text.len(),
                    font: text_font.clone(),
                    color: sh_hsla,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                let shaped =
                    window
                        .text_system()
                        .shape_line(text.clone(), font_size, &[sh_run], None);
                shadows.push((point(bounds.left(), top) + sh_offset, shaped));
            }
        }

        let thickness = px((scale * run.decoration_thickness.max(1.0)).max(1.0));
        let underline_offset = px(scale * run.underline_offset.max(1.0));
        let strikethrough_offset = px(scale * run.strikethrough_offset.max(run.size * 0.25));

        // Trim trailing collapsible space width on line-ending runs so wrapped
        // links do not draw an underline tail sticking out into whitespace.
        let (deco_left, mut deco_width) = if let Some(spaced) = &spaced_layout {
            let (vis_left, vis_right) = spaced.visual_x_span();
            let end_x = if run.line_end && !run.rtl {
                let trimmed_len = text.trim_end_matches([' ', '\t']).len();
                if trimmed_len < text.len() {
                    spaced.x_for_byte(trimmed_len)
                } else {
                    vis_right
                }
            } else {
                vis_right
            };
            (vis_left, end_x - vis_left)
        } else if run.line_end && !run.rtl {
            let trimmed_len = text.trim_end_matches([' ', '\t']).len();
            let width = if trimmed_len < text.len() {
                line.x_for_index(trimmed_len)
            } else {
                line.width
            };
            (bounds.left(), width)
        } else {
            (bounds.left(), line.width)
        };
        if deco_width < px(0.) {
            deco_width = px(0.);
        }

        // Browser-style `text-decoration-skip-ink: auto`: exclude Latin descenders
        // (g, j, p, q, y) from solid/wavy underlines so lines never slash through ink.
        let mut underline_exclusions = Vec::new();
        if run.underline
            && !run.rtl
            && matches!(
                run.decoration_style,
                TextDecorationStyle::Solid | TextDecorationStyle::Wavy
            )
        {
            let pad = px((scale * 0.75).max(0.5));
            if let Some(spaced) = &spaced_layout {
                for cluster in &spaced.clusters {
                    let slice = &text[cluster.range.clone()];
                    if slice
                        .chars()
                        .any(|ch| matches!(ch, 'g' | 'j' | 'p' | 'q' | 'y'))
                        && cluster.ink_width > px(0.)
                    {
                        let x0 = cluster.x_start - pad;
                        let x1 = cluster.x_start + cluster.ink_width + pad;
                        if x1 > x0 {
                            underline_exclusions.push(x0..x1);
                        }
                    }
                }
            } else {
                for (byte_idx, ch) in text.char_indices() {
                    if matches!(ch, 'g' | 'j' | 'p' | 'q' | 'y') {
                        let x0 = bounds.left() + line.x_for_index(byte_idx) - pad;
                        let x1 = bounds.left() + line.x_for_index(byte_idx + ch.len_utf8()) + pad;
                        if x1 > x0 {
                            underline_exclusions.push(x0..x1);
                        }
                    }
                }
            }
        }

        let index = self.runs.len();
        self.runs.push(
            TextSelectionRun::new(text, layout, painted)
                .with_document_order(run.range.start as u64),
        );
        self.geometry.push(Geometry {
            logical: run.range.clone(),
            clip,
            line: line.clone(),
            spaced: spaced_layout,
            rtl: run.rtl,
        });
        self.extras.push(RunExtras {
            baseline,
            left: deco_left,
            deco_width,
            ascent: line.ascent,
            underline: run.underline,
            strikethrough: run.strikethrough,
            overline: run.overline,
            decoration_color: run.decoration_color.unwrap_or(run.color),
            decoration_style: run.decoration_style,
            decoration_thickness: thickness,
            underline_offset,
            strikethrough_offset,
            underline_exclusions,
            shadows,
            spaced_glyphs,
            top,
            line_height,
        });
        Some(index)
    }

    pub fn paint_run(&self, index: usize, window: &mut Window, cx: &mut App) {
        let extra = &self.extras[index];
        for (origin, shadow_line) in &extra.shadows {
            let _ = shadow_line.paint(
                *origin,
                extra.line_height,
                TextAlign::Left,
                None,
                window,
                cx,
            );
        }
        if !extra.spaced_glyphs.is_empty() {
            for (origin, cluster_line) in &extra.spaced_glyphs {
                let _ = cluster_line.paint(
                    *origin,
                    extra.line_height,
                    TextAlign::Left,
                    None,
                    window,
                    cx,
                );
            }
        } else if self.runs[index]
            .layout()
            .paint_foreground(window, cx)
            .is_err()
        {
            eprintln!("gpui-html: text paint failed");
        }
        let deco_color: Hsla = rgba(extra.decoration_color).into();
        if extra.underline {
            paint_styled_line(
                point(extra.left, extra.baseline + extra.underline_offset),
                extra.deco_width,
                extra.decoration_thickness,
                deco_color,
                extra.decoration_style,
                &extra.underline_exclusions,
                window,
            );
        }
        if extra.strikethrough {
            paint_styled_line(
                point(extra.left, extra.baseline - extra.strikethrough_offset),
                extra.deco_width,
                extra.decoration_thickness,
                deco_color,
                extra.decoration_style,
                &[],
                window,
            );
        }
        if extra.overline {
            paint_styled_line(
                point(extra.left, (extra.baseline - extra.ascent).max(extra.top)),
                extra.deco_width,
                extra.decoration_thickness,
                deco_color,
                extra.decoration_style,
                &[],
                window,
            );
        }
    }

    pub fn register(
        &self,
        handle: &TextSelectionHandle,
        hit: Hitbox,
        scroll: Point<Pixels>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let bounds = hit.bounds;
        let registration = TextSelectionRegistration::new(hit, bounds)
            .with_rendered_element(handle, window, cx)
            .with_scroll_offset(scroll)
            .with_text_bounds(self.geometry.iter().map(|g| g.clip).collect());
        handle.register(registration, window, cx);
        handle.update_runs(&self.runs, cx);
    }

    pub fn offset(&self, position: Point<Pixels>) -> Option<usize> {
        let (g, run) = self.geometry.iter().zip(&self.runs).min_by_key(|(g, _)| {
            let dx = (position.x - position.x.clamp(g.clip.left(), g.clip.right())).abs();
            let dy = (position.y - position.y.clamp(g.clip.top(), g.clip.bottom())).abs();
            (dy, dx)
        })?;
        let idx = if let Some(spaced) = &g.spaced {
            spaced.closest_byte_for_x(position.x)
        } else {
            let relative = position.x - run.bounds().left();
            if g.rtl && relative <= px(0.) {
                run.text().len()
            } else if g.rtl && relative >= g.line.width {
                0
            } else {
                g.line.closest_index_for_x(relative)
            }
        };
        let idx = caret_boundary(run.text(), idx);
        Some(g.logical.start.saturating_add(idx).min(g.logical.end))
    }

    pub fn logical_range(&self, index: usize) -> &Range<usize> {
        &self.geometry[index].logical
    }

    pub fn highlight(&self, index: usize, range: &Range<usize>) -> Option<Bounds<Pixels>> {
        let g = &self.geometry[index];
        let from = range.start.max(g.logical.start);
        let to = range.end.min(g.logical.end);
        if from >= to {
            return None;
        }
        let run = &self.runs[index];
        let (x1, x2) = if let Some(spaced) = &g.spaced {
            let local = (from - g.logical.start)..(to - g.logical.start);
            spaced.x_range_for_bytes(run.text(), local)?
        } else {
            let at = |offset: usize| {
                let index = offset - g.logical.start;
                let offset = if !g.rtl {
                    g.line.x_for_index(index)
                } else if index == 0 {
                    g.line.width
                } else if index >= run.text().len() {
                    px(0.)
                } else {
                    g.line
                        .runs
                        .iter()
                        .flat_map(|r| &r.glyphs)
                        .filter(|glyph| glyph.index < index)
                        .max_by_key(|glyph| glyph.index)
                        .map_or(px(0.), |glyph| glyph.position.x)
                };
                run.bounds().left() + offset
            };
            (at(from), at(to))
        };
        let rect = Bounds::from_corners(
            point(x1.min(x2), g.clip.top()),
            point(x1.max(x2), g.clip.bottom()),
        )
        .intersect(&g.clip);
        (!rect.is_empty()).then_some(rect)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Geometry, Lines, PlannedCluster, RunExtras, SpacedLayout, caret_boundary,
        ceil_grapheme_boundary, plan_spaced_clusters, should_space_run,
    };
    use gpui_html_protocol::{TextDecorationStyle, TextRun as HtmlRun};
    use gpui_kit::{
        Bounds, FontId, GlyphId, LineLayout, Pixels, Point, ShapedGlyph, ShapedGlyphs, ShapedRun,
        TextLayout, base::TextSelectionRun, point, px, size,
    };
    use std::{ops::Range, sync::Arc};

    fn unspaced_line(text: &str, glyph_positions: &[(usize, f32)], width: f32) -> Arc<LineLayout> {
        let glyphs = glyph_positions
            .iter()
            .map(|&(index, x)| ShapedGlyph {
                id: GlyphId(index as u32),
                position: point(px(x), px(0.)),
                index,
                is_emoji: false,
            })
            .collect();
        Arc::new(LineLayout {
            font_size: px(16.),
            width: px(width),
            ascent: px(12.),
            descent: px(4.),
            runs: vec![ShapedRun {
                font_id: FontId(0),
                glyphs: ShapedGlyphs::from_vec(glyphs),
            }],
            len: text.len(),
        })
    }

    fn dummy_extras(left: Pixels, width: Pixels, top: Pixels, height: Pixels) -> RunExtras {
        RunExtras {
            baseline: top + px(12.),
            left,
            deco_width: width,
            ascent: px(12.),
            underline: false,
            strikethrough: false,
            overline: false,
            decoration_color: 0xffffffff,
            decoration_style: TextDecorationStyle::Solid,
            decoration_thickness: px(1.),
            underline_offset: px(2.),
            strikethrough_offset: px(4.),
            underline_exclusions: Vec::new(),
            shadows: Vec::new(),
            spaced_glyphs: Vec::new(),
            top,
            line_height: height,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn push_spaced_run(
        lines: &mut Lines,
        raw_text: &str,
        logical: Range<usize>,
        clusters_css: &[(usize, f32)],
        origin_x: f32,
        top: f32,
        height: f32,
        scale: f32,
        fallback_width: f32,
        unspaced: Arc<LineLayout>,
        cluster_ink_widths: &[f32],
        cluster_runs: &[Vec<ShapedRun>],
        viewport_clip: Bounds<Pixels>,
    ) -> Option<(usize, Vec<PlannedCluster>)> {
        let text = raw_text.trim_end_matches(['\n', '\r']);
        let planned =
            plan_spaced_clusters(text, clusters_css, px(origin_x), px(fallback_width), scale)?;
        let spaced = SpacedLayout::from_shaped(
            text,
            planned.iter().enumerate().map(|(i, item)| {
                let ink = cluster_ink_widths.get(i).copied().unwrap_or(8.);
                let runs = cluster_runs.get(i).map_or(&[][..], Vec::as_slice);
                (item.clone(), px(ink), runs)
            }),
        )?;
        let (vis_left, vis_right) = spaced.visual_x_span();
        let painted =
            Bounds::from_corners(point(vis_left, px(top)), point(vis_right, px(top + height)));
        let clip = viewport_clip.intersect(&painted);
        if clip.is_empty() {
            return None;
        }
        let idx = lines.runs.len();
        lines.runs.push(
            TextSelectionRun::new(text.to_owned(), TextLayout::default(), painted)
                .with_document_order(logical.start as u64),
        );
        lines.geometry.push(Geometry {
            logical,
            clip,
            line: unspaced,
            spaced: Some(spaced),
            rtl: false,
        });
        lines.extras.push(dummy_extras(
            vis_left,
            vis_right - vis_left,
            px(top),
            px(height),
        ));
        Some((idx, planned))
    }

    fn push_unspaced_run(
        lines: &mut Lines,
        text: &str,
        logical: Range<usize>,
        origin: Point<Pixels>,
        height: Pixels,
        line: Arc<LineLayout>,
        viewport_clip: Bounds<Pixels>,
    ) -> usize {
        let painted = Bounds::new(origin, size(line.width, height));
        let clip = viewport_clip.intersect(&painted);
        let idx = lines.runs.len();
        lines.runs.push(
            TextSelectionRun::new(text.to_owned(), TextLayout::default(), painted)
                .with_document_order(logical.start as u64),
        );
        lines.geometry.push(Geometry {
            logical,
            clip,
            line: line.clone(),
            spaced: None,
            rtl: false,
        });
        lines
            .extras
            .push(dummy_extras(origin.x, line.width, origin.y, height));
        idx
    }

    fn assert_px_eq(actual: Pixels, expected: f32) {
        let got = f32::from(actual);
        let diff = (got - expected).abs();
        assert!(
            diff < 1e-3,
            "expected {expected}px, got {got}px (diff {diff})"
        );
    }

    #[test]
    fn pointer_cannot_split_an_accent_or_emoji_sequence() {
        let text = "中A\u{301}👩‍💻";
        assert_eq!(caret_boundary(text, 2), 0);
        assert_eq!(caret_boundary(text, 4), 3);
        assert_eq!(caret_boundary(text, 10), 6);
        assert_eq!(caret_boundary(text, text.len()), text.len());

        assert_eq!(ceil_grapheme_boundary(text, 0), 0);
        assert_eq!(ceil_grapheme_boundary(text, 1), 3);
        assert_eq!(ceil_grapheme_boundary(text, 4), 6);
        assert_eq!(ceil_grapheme_boundary(text, 7), text.len());
        assert_eq!(ceil_grapheme_boundary(text, text.len() + 5), text.len());
    }

    #[test]
    fn spaced_ascii_painted_origins_match_caret_hits_and_highlights_under_zoom() {
        let mut lines = Lines::default();
        let clip = Bounds::new(point(px(0.), px(0.)), size(px(600.), px(200.)));
        // Unspaced width is intentionally much narrower (30px) than spaced width (135px at 1.5x).
        let unspaced = unspaced_line("ABC", &[(0, 0.), (1, 10.), (2, 20.)], 30.);
        let clusters_css = [(0, 0.), (1, 30.), (2, 60.), (3, 90.)];
        let (idx, planned) = push_spaced_run(
            &mut lines,
            "ABC",
            10..13,
            &clusters_css,
            100.,
            20.,
            24.,
            1.5,
            135.,
            unspaced,
            &[15., 15., 15.],
            &[],
            clip,
        )
        .expect("spaced run");

        // Painted cluster origins in window px: 100, 145, 190, end 235.
        assert_eq!(planned.len(), 3);
        assert_px_eq(planned[0].x_start, 100.);
        assert_px_eq(planned[1].x_start, 145.);
        assert_px_eq(planned[2].x_start, 190.);
        assert_px_eq(planned[2].x_end, 235.);

        // Boundary probes: before left, inside each cluster, exact midpoint tie, past right.
        let y = px(32.);
        assert_eq!(lines.offset(point(px(50.), y)), Some(10));
        assert_eq!(lines.offset(point(px(100.), y)), Some(10));
        assert_eq!(lines.offset(point(px(122.), y)), Some(10));
        assert_eq!(lines.offset(point(px(122.5), y)), Some(10));
        assert_eq!(lines.offset(point(px(123.), y)), Some(11));
        assert_eq!(lines.offset(point(px(145.), y)), Some(11));
        assert_eq!(lines.offset(point(px(167.), y)), Some(11));
        assert_eq!(lines.offset(point(px(168.), y)), Some(12));
        assert_eq!(lines.offset(point(px(212.), y)), Some(12));
        assert_eq!(lines.offset(point(px(213.), y)), Some(13));
        assert_eq!(lines.offset(point(px(400.), y)), Some(13));

        // Dragging from left half of 'B' to right half of 'C' must highlight [145, 235],
        // never clipped to the unspaced 30px layout (100..130).
        let anchor = lines.offset(point(px(150.), y)).unwrap();
        let cursor = lines.offset(point(px(225.), y)).unwrap();
        assert_eq!(anchor..cursor, 11..13);
        let hl = lines.highlight(idx, &(anchor..cursor)).expect("highlight");
        assert_px_eq(hl.left(), 145.);
        assert_px_eq(hl.right(), 235.);

        // Single-character highlights align exactly with painted cluster origins.
        for (i, cluster) in planned.iter().enumerate() {
            let single = lines.highlight(idx, &(10 + i..11 + i)).expect("single");
            assert_eq!(single.left(), cluster.x_start);
            assert_eq!(single.right(), cluster.x_end);
        }
    }

    #[test]
    fn spaced_multibyte_and_combining_graphemes_stay_intact_across_hit_and_selection() {
        let mut lines = Lines::default();
        let clip = Bounds::new(point(px(0.), px(0.)), size(px(800.), px(200.)));
        let text = "中A\u{301}e\u{301}\u{327}👩‍💻🇨🇳👍🏽";
        // Byte boundaries: "中" 0..3, "Á" 3..6, "ȩ́" 6..11, "👩‍💻" 11..22, "🇨🇳" 22..30, "👍🏽" 30..38.
        let expected_bounds = [0usize, 3, 6, 11, 22, 30, 38];
        assert_eq!(text.len(), 38);

        // Intentionally inject interior byte stops inside UTF-8 and combining sequences to ensure
        // normalization never splits a painted cluster or caret stop.
        let raw_clusters = [
            (0, 0.),
            (1, 5.),    // mid UTF-8 of "中" -> ignored
            (3, 30.),   // "A\u{301}"
            (4, 38.),   // between 'A' and '\u{301}' -> ignored
            (6, 56.),   // "e\u{301}\u{327}"
            (9, 64.),   // between combining marks -> ignored
            (11, 84.),  // "👩‍💻"
            (15, 92.),  // after woman emoji before ZWJ -> ignored
            (18, 96.),  // after ZWJ before laptop -> ignored
            (22, 120.), // "🇨🇳"
            (26, 132.), // between regional indicators -> ignored
            (30, 152.), // "👍🏽"
            (34, 162.), // before skin-tone modifier -> ignored
            (38, 184.),
        ];
        let unspaced = unspaced_line(text, &[(0, 0.), (3, 14.), (6, 24.)], 60.);
        let base = 200usize;
        let (idx, planned) = push_spaced_run(
            &mut lines,
            text,
            base..base + text.len(),
            &raw_clusters,
            20.,
            10.,
            20.,
            1.0,
            184.,
            unspaced,
            &[18., 12., 12., 22., 20., 20.],
            &[],
            clip,
        )
        .expect("spaced combining run");

        // Every planned painted slice is an exact, unbroken extended grapheme cluster.
        assert_eq!(planned.len(), 6);
        let expected_xs = [20., 50., 76., 104., 140., 172., 204.];
        for (i, cluster) in planned.iter().enumerate() {
            assert_eq!(cluster.range, expected_bounds[i]..expected_bounds[i + 1]);
            assert_px_eq(cluster.x_start, expected_xs[i]);
            assert_px_eq(cluster.x_end, expected_xs[i + 1]);
        }

        // Dense horizontal sweep: hit-testing never lands inside any multi-byte or combining unit.
        let y = px(20.);
        for step in 0..=240 {
            let x = px(step as f32);
            let off = lines.offset(point(x, y)).expect("offset");
            let local = off - base;
            assert!(
                expected_bounds.contains(&local),
                "offset {off} (local {local}) at x={step} split a grapheme"
            );
        }

        // Spot-check left/right halves of combining accent and ZWJ emoji.
        assert_eq!(lines.offset(point(px(62.), y)), Some(base + 3)); // left half of "Á" [50, 76]
        assert_eq!(lines.offset(point(px(64.), y)), Some(base + 6)); // right half of "Á" [50, 76]
        assert_eq!(lines.offset(point(px(121.), y)), Some(base + 11)); // left half of "👩‍💻" [104, 140]
        assert_eq!(lines.offset(point(px(123.), y)), Some(base + 22)); // right half of "👩‍💻" [104, 140]

        // Programmatic range splitting a combining grapheme (e.g. searching "A" in "A\u{301}",
        // bytes 3..4) must highlight the entire grapheme [50, 76] rather than collapsing to empty.
        let partial_accent = lines.highlight(idx, &(base + 3..base + 4)).expect("accent");
        assert_px_eq(partial_accent.left(), 50.);
        assert_px_eq(partial_accent.right(), 76.);

        let partial_zwj = lines.highlight(idx, &(base + 15..base + 18)).expect("zwj");
        assert_px_eq(partial_zwj.left(), 104.);
        assert_px_eq(partial_zwj.right(), 140.);

        let cross_multibyte = lines.highlight(idx, &(base + 1..base + 26)).expect("cross");
        assert_px_eq(cross_multibyte.left(), 20.);
        assert_px_eq(cross_multibyte.right(), 172.);
    }

    #[test]
    fn trailing_newline_trimming_preserves_last_spaced_grapheme() {
        let mut lines = Lines::default();
        let clip = Bounds::new(point(px(0.), px(0.)), size(px(400.), px(100.)));
        // Parley omits hard-break stop and emits final stop at raw len 5 ("中B\n").
        let raw_text = "中B\n";
        let clusters_css = [(0, 0.), (3, 24.), (5, 42.)];
        let unspaced = unspaced_line("中B", &[(0, 0.), (3, 14.)], 22.);
        let (idx, planned) = push_spaced_run(
            &mut lines,
            raw_text,
            20..25,
            &clusters_css,
            10.,
            10.,
            20.,
            1.0,
            42.,
            unspaced,
            &[16., 10.],
            &[],
            clip,
        )
        .expect("trimmed newline run");

        // "B" (3..4) must NOT be dropped even though raw stop was 5 > trimmed len 4.
        assert_eq!(planned.len(), 2);
        assert_eq!(planned[0].range, 0..3);
        assert_eq!(planned[1].range, 3..4);
        assert_px_eq(planned[1].x_start, 34.);
        assert_px_eq(planned[1].x_end, 52.);

        assert_eq!(lines.offset(point(px(48.), px(20.))), Some(24));
        let full = lines.highlight(idx, &(20..25)).expect("full highlight");
        assert_px_eq(full.left(), 10.);
        assert_px_eq(full.right(), 52.);
        // Selecting only the trimmed trailing '\n' produces no highlight rect.
        assert_eq!(lines.highlight(idx, &(24..25)), None);

        // Duplicate clamped stop from "\r\n" keeps the first stop at trimmed end (42.0, not 45.0).
        let crlf_planned = plan_spaced_clusters(
            "中B",
            &[(0, 0.), (3, 24.), (4, 42.), (6, 45.)],
            px(10.),
            px(45.),
            1.0,
        )
        .expect("crlf plan");
        assert_eq!(crlf_planned.len(), 2);
        assert_px_eq(crlf_planned[1].x_end, 52.);
    }

    #[test]
    fn spaced_run_bounds_fix_multirun_hit_testing_and_horizontal_clipping() {
        let mut lines = Lines::default();
        let full_clip = Bounds::new(point(px(0.), px(0.)), size(px(400.), px(100.)));
        // Run 0: "HELLO" unspaced width=50 (10..60), spaced width=100 (10..110).
        let unspaced_hello = unspaced_line(
            "HELLO",
            &[(0, 0.), (1, 10.), (2, 20.), (3, 30.), (4, 40.)],
            50.,
        );
        let (r0, _) = push_spaced_run(
            &mut lines,
            "HELLO",
            0..5,
            &[(0, 0.), (1, 20.), (2, 40.), (3, 60.), (4, 80.), (5, 100.)],
            10.,
            10.,
            20.,
            1.0,
            100.,
            unspaced_hello,
            &[10., 10., 10., 10., 10.],
            &[],
            full_clip,
        )
        .expect("run 0");
        // Run 1: "WORLD" immediately follows at x=110..160.
        let unspaced_world = unspaced_line(
            "WORLD",
            &[(0, 0.), (1, 10.), (2, 20.), (3, 30.), (4, 40.)],
            50.,
        );
        let r1 = push_unspaced_run(
            &mut lines,
            "WORLD",
            5..10,
            point(px(110.), px(10.)),
            px(20.),
            unspaced_world,
            full_clip,
        );

        // Clicking at x=95 (inside 'O' of "HELLO", past unspaced 60px) must hit Run 0, not Run 1.
        assert_eq!(lines.offset(point(px(95.), px(20.))), Some(4));
        assert_eq!(lines.offset(point(px(105.), px(20.))), Some(5));
        assert_eq!(lines.offset(point(px(114.), px(20.))), Some(5));
        assert_eq!(lines.offset(point(px(117.), px(20.))), Some(6));

        // Cross-run highlight across "LO" + "WO" is seamless at x=110.
        let h0 = lines.highlight(r0, &(3..7)).expect("h0");
        let h1 = lines.highlight(r1, &(3..7)).expect("h1");
        assert_px_eq(h0.left(), 70.);
        assert_px_eq(h0.right(), 110.);
        assert_px_eq(h1.left(), 110.);
        assert_px_eq(h1.right(), 130.);

        // Horizontal scroll clip [70..200] is completely past unspaced right edge (60px),
        // yet the visible spaced tail "LO" [70..110] must survive, hit-test, and highlight.
        let mut clipped = Lines::default();
        let scroll_clip = Bounds::new(point(px(70.), px(0.)), size(px(130.), px(100.)));
        let (cr0, _) = push_spaced_run(
            &mut clipped,
            "HELLO",
            0..5,
            &[(0, 0.), (1, 20.), (2, 40.), (3, 60.), (4, 80.), (5, 100.)],
            10.,
            10.,
            20.,
            1.0,
            100.,
            unspaced_line(
                "HELLO",
                &[(0, 0.), (1, 10.), (2, 20.), (3, 30.), (4, 40.)],
                50.,
            ),
            &[10., 10., 10., 10., 10.],
            &[],
            scroll_clip,
        )
        .expect("clipped spaced run must remain visible");
        assert_eq!(clipped.offset(point(px(95.), px(20.))), Some(4));
        // Off-screen prefix "HE" (10..50) is clipped out completely -> None.
        assert_eq!(clipped.highlight(cr0, &(0..2)), None);
        // Partially visible "LLO" (50..110) clips cleanly to [70..110].
        let vis = clipped.highlight(cr0, &(2..5)).expect("visible tail");
        assert_px_eq(vis.left(), 70.);
        assert_px_eq(vis.right(), 110.);
    }

    #[test]
    fn negative_non_monotonic_and_zero_advance_letter_spacing_remain_consistent() {
        let clip = Bounds::new(point(px(0.), px(0.)), size(px(300.), px(100.)));

        // Non-monotonic negative spacing ("WiW": 'i' moves backwards from 9 to 8).
        let mut lines = Lines::default();
        let (idx, _) = push_spaced_run(
            &mut lines,
            "WiW",
            0..3,
            &[(0, 0.), (1, 9.), (2, 8.), (3, 17.)],
            20.,
            10.,
            20.,
            1.0,
            17.,
            unspaced_line("WiW", &[(0, 0.), (1, 14.), (2, 18.)], 32.),
            &[14., 4., 14.],
            &[],
            clip,
        )
        .expect("non-monotonic run");
        // Painted clip shrinks to spaced 17px (20..37), not unspaced 32px (20..52).
        assert_px_eq(lines.geometry[idx].clip.left(), 20.);
        assert_px_eq(lines.geometry[idx].clip.right(), 37.);
        assert_eq!(lines.offset(point(px(10.), px(20.))), Some(0));
        assert_eq!(lines.offset(point(px(28.), px(20.))), Some(2));
        assert_eq!(lines.offset(point(px(29.), px(20.))), Some(1));
        assert_eq!(lines.offset(point(px(35.), px(20.))), Some(3));
        assert_eq!(lines.offset(point(px(60.), px(20.))), Some(3));
        // Selecting "Wi" (0..2) spans the full horizontal union [20..29], not stopping short at 28.
        let wi = lines.highlight(idx, &(0..2)).expect("Wi");
        assert_px_eq(wi.left(), 20.);
        assert_px_eq(wi.right(), 29.);

        // Zero-advance single multi-byte cluster falls back to painted ink bounds [20..36].
        let mut zero_lines = Lines::default();
        let (zidx, _) = push_spaced_run(
            &mut zero_lines,
            "中",
            0..3,
            &[(0, 0.), (3, 0.)],
            20.,
            10.,
            20.,
            1.0,
            0.,
            unspaced_line("中", &[(0, 0.)], 16.),
            &[16.],
            &[],
            clip,
        )
        .expect("zero-advance cluster should survive via ink bounds");
        assert_eq!(zero_lines.offset(point(px(24.), px(20.))), Some(0));
        assert_eq!(zero_lines.offset(point(px(32.), px(20.))), Some(3));
        let zhl = zero_lines
            .highlight(zidx, &(0..3))
            .expect("zero-advance hl");
        assert_px_eq(zhl.left(), 20.);
        assert_px_eq(zhl.right(), 36.);
    }

    #[test]
    fn merged_multigrapheme_clusters_expose_internal_grapheme_stops() {
        let clip = Bounds::new(point(px(0.), px(0.)), size(px(300.), px(100.)));

        // Ligature "fi" merged into a single Parley cluster with 1 glyph at index 0 -> midpoint 12px.
        let mut lig_lines = Lines::default();
        let lig_glyphs = vec![ShapedRun {
            font_id: FontId(0),
            glyphs: ShapedGlyphs::from_vec(vec![ShapedGlyph {
                id: GlyphId(1),
                position: point(px(0.), px(0.)),
                index: 0,
                is_emoji: false,
            }]),
        }];
        let (lig_idx, _) = push_spaced_run(
            &mut lig_lines,
            "fi",
            0..2,
            &[(0, 0.), (2, 24.)],
            10.,
            10.,
            20.,
            1.0,
            24.,
            unspaced_line("fi", &[(0, 0.)], 10.),
            &[10.],
            &[lig_glyphs],
            clip,
        )
        .expect("ligature");
        assert_eq!(lig_lines.offset(point(px(15.), px(20.))), Some(0));
        assert_eq!(lig_lines.offset(point(px(21.), px(20.))), Some(1));
        assert_eq!(lig_lines.offset(point(px(29.), px(20.))), Some(2));
        let f_hl = lig_lines.highlight(lig_idx, &(0..1)).expect("f");
        let i_hl = lig_lines.highlight(lig_idx, &(1..2)).expect("i");
        assert_px_eq(f_hl.left(), 10.);
        assert_px_eq(f_hl.right(), 22.);
        assert_px_eq(i_hl.left(), 22.);
        assert_px_eq(i_hl.right(), 34.);

        // Unsplit multi-glyph cluster "ab" with painted 'b' at rel x=9px -> internal stop at 19px.
        let mut split_lines = Lines::default();
        let two_glyphs = vec![ShapedRun {
            font_id: FontId(0),
            glyphs: ShapedGlyphs::from_vec(vec![
                ShapedGlyph {
                    id: GlyphId(1),
                    position: point(px(0.), px(0.)),
                    index: 0,
                    is_emoji: false,
                },
                ShapedGlyph {
                    id: GlyphId(2),
                    position: point(px(9.), px(0.)),
                    index: 1,
                    is_emoji: false,
                },
            ]),
        }];
        let (split_idx, _) = push_spaced_run(
            &mut split_lines,
            "ab",
            0..2,
            &[(0, 0.), (2, 24.)],
            10.,
            10.,
            20.,
            1.0,
            24.,
            unspaced_line("ab", &[(0, 0.), (1, 9.)], 16.),
            &[16.],
            &[two_glyphs],
            clip,
        )
        .expect("two glyphs");
        let a_hl = split_lines.highlight(split_idx, &(0..1)).expect("a");
        let b_hl = split_lines.highlight(split_idx, &(1..2)).expect("b");
        assert_px_eq(a_hl.left(), 10.);
        assert_px_eq(a_hl.right(), 19.);
        assert_px_eq(b_hl.left(), 19.);
        assert_px_eq(b_hl.right(), 34.);
    }

    #[test]
    fn spacing_gate_and_malformed_cluster_guards_fall_back_safely() {
        let mut run = HtmlRun {
            letter_spacing: 2.0,
            clusters: vec![(0, 0.), (1, 12.)],
            ..Default::default()
        };
        assert!(should_space_run(&run, "A"));

        run.letter_spacing = 0.04;
        assert!(!should_space_run(&run, "A"));
        run.letter_spacing = f32::NAN;
        assert!(!should_space_run(&run, "A"));
        run.letter_spacing = -1.5;
        assert!(should_space_run(&run, "A"));

        run.rtl = true;
        assert!(!should_space_run(&run, "A"));
        run.rtl = false;
        run.ellipsis_width = Some(50.);
        assert!(!should_space_run(&run, "A"));
        run.ellipsis_width = None;
        assert!(!should_space_run(&run, &"a".repeat(257)));

        // Reversed byte offsets or non-finite coordinates reject spaced planning cleanly.
        assert!(
            plan_spaced_clusters("AB", &[(0, 0.), (2, 20.), (1, 10.)], px(0.), px(20.), 1.0)
                .is_none()
        );
        assert!(
            plan_spaced_clusters(
                "AB",
                &[(0, f32::NAN), (2, f32::INFINITY)],
                px(0.),
                px(20.),
                1.0
            )
            .is_none()
        );
        assert!(plan_spaced_clusters("AB", &[(0, 0.), (2, 20.)], px(0.), px(20.), 0.0).is_none());
    }
}
