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
use unicode_segmentation::GraphemeCursor;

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
    rtl: bool,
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
        let painted = layout.bounds();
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
            let sh_run = TextRun {
                len: text.len(),
                font: text_font.clone(),
                color: sh_hsla,
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let shaped = window
                .text_system()
                .shape_line(text.clone(), font_size, &[sh_run], None);
            shadows.push((
                point(
                    bounds.left() + px(scale * offset_x),
                    top + px(scale * offset_y),
                ),
                shaped,
            ));
        }

        let thickness = px((scale * run.decoration_thickness.max(1.0)).max(1.0));
        let underline_offset = px(scale * run.underline_offset.max(1.0));
        let strikethrough_offset = px(scale * run.strikethrough_offset.max(run.size * 0.25));

        // When explicit CSS letter-spacing is applied, place each grapheme cluster
        // at Parley's exact pre-computed horizontal offset so tracking matches browsers.
        let mut spaced_glyphs = Vec::new();
        let mut visual_width = line.width;
        if run.letter_spacing.abs() > 0.05
            && !run.rtl
            && run.ellipsis_width.is_none()
            && run.clusters.len() >= 2
            && text.len() <= 256
        {
            for pair in run.clusters.windows(2) {
                let (s_byte, x_css) = pair[0];
                let (e_byte, _) = pair[1];
                if s_byte < e_byte
                    && let Some(cluster) = text.get(s_byte..e_byte)
                {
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
                    spaced_glyphs.push((point(bounds.left() + px(scale * x_css), top), shaped));
                }
            }
            if !spaced_glyphs.is_empty() {
                visual_width = bounds.size.width.max(line.width);
            }
        }

        // Trim trailing collapsible space width on line-ending runs so wrapped
        // links do not draw an underline tail sticking out into whitespace.
        let mut deco_width = if !spaced_glyphs.is_empty() {
            visual_width
        } else if run.line_end && !run.rtl {
            let trimmed_len = text.trim_end_matches([' ', '\t']).len();
            if trimmed_len < text.len() {
                line.x_for_index(trimmed_len)
            } else {
                line.width
            }
        } else {
            line.width
        };
        if deco_width < px(0.) {
            deco_width = px(0.);
        }

        // Browser-style `text-decoration-skip-ink: auto`: exclude Latin descenders
        // (g, j, p, q, y) from solid/wavy underlines so lines never slash through ink.
        let mut underline_exclusions = Vec::new();
        if run.underline
            && !run.rtl
            && spaced_glyphs.is_empty()
            && matches!(
                run.decoration_style,
                TextDecorationStyle::Solid | TextDecorationStyle::Wavy
            )
        {
            let pad = px((scale * 0.75).max(0.5));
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

        let index = self.runs.len();
        self.runs.push(
            TextSelectionRun::new(text, layout, painted)
                .with_document_order(run.range.start as u64),
        );
        self.geometry.push(Geometry {
            logical: run.range.clone(),
            clip,
            line: line.clone(),
            rtl: run.rtl,
        });
        self.extras.push(RunExtras {
            baseline,
            left: bounds.left(),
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
        let relative = position.x - run.bounds().left();
        let idx = if g.rtl && relative <= px(0.) {
            run.text().len()
        } else if g.rtl && relative >= g.line.width {
            0
        } else {
            g.line.closest_index_for_x(relative)
        };
        let idx = caret_boundary(run.text(), idx);
        Some(g.logical.start.saturating_add(idx).min(g.logical.end))
    }

    pub fn highlight(&self, index: usize, range: &Range<usize>) -> Option<Bounds<Pixels>> {
        let g = &self.geometry[index];
        let from = range.start.max(g.logical.start);
        let to = range.end.min(g.logical.end);
        if from >= to {
            return None;
        }
        let run = &self.runs[index];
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
        let (x1, x2) = (at(from), at(to));
        Some(
            Bounds::from_corners(
                point(x1.min(x2), g.clip.top()),
                point(x1.max(x2), g.clip.bottom()),
            )
            .intersect(&g.clip),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::caret_boundary;

    #[test]
    fn pointer_cannot_split_an_accent_or_emoji_sequence() {
        let text = "中A\u{301}👩‍💻";
        assert_eq!(caret_boundary(text, 2), 0);
        assert_eq!(caret_boundary(text, 4), 3);
        assert_eq!(caret_boundary(text, 10), 6);
        assert_eq!(caret_boundary(text, text.len()), text.len());
    }
}
