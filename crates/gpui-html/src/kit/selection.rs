//! One Kit participant per preview. Kit sees the painted glyph geometry,
//! while the copied range is always sliced from the engine's logical text.
use crate::HtmlSession;
use gpui_html_protocol::{TabId, TextRun as HtmlRun};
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
}

struct Geometry {
    logical: Range<usize>,
    clip: Bounds<Pixels>,
    line: Arc<LineLayout>,
    rtl: bool,
}

impl Lines {
    /// The only GPUI text layout is an unwrapped fragment of an existing
    /// Blitz line. The measured ascent adjusts its origin to preserve baseline.
    pub fn shape(
        &mut self,
        run: &HtmlRun,
        bounds: Bounds<Pixels>,
        baseline: Pixels,
        clip: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<usize> {
        if run.text.is_empty() || run.rect.height <= 0. || !run.size.is_finite() || run.size <= 0. {
            return None;
        }
        let text: SharedString = run.text.trim_end_matches(['\n', '\r']).to_owned().into();
        if text.is_empty() {
            return None;
        }
        let font_size = (bounds.size.height * (run.size / run.rect.height)).clamp(px(1.), px(512.));
        let mut text_font = font(run.family.clone());
        text_font.weight = FontWeight(f32::from(run.weight).clamp(1., 1000.));
        if run.italic {
            text_font.style = FontStyle::Italic;
        }
        let style = TextStyleRefinement {
            font_size: Some(font_size.into()),
            line_height: Some(bounds.size.height.max(px(1.)).into()),
            white_space: Some(WhiteSpace::Nowrap),
            text_align: Some(TextAlign::Left),
            ..Default::default()
        };
        let styled = StyledText::new(text.clone()).with_runs(vec![TextRun {
            len: text.len(),
            font: text_font,
            color: rgba(run.color).into(),
            background_color: None,
            underline: run.underline.then_some(UnderlineStyle {
                thickness: px(1.),
                color: None,
                wavy: false,
            }),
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
        let top = baseline - (layout.line_height() + line.ascent - line.descent) / 2.;
        element.prepaint_at(point(bounds.left(), top), window, cx);
        let painted = layout.bounds();
        let clip = clip.intersect(&painted);
        if clip.is_empty() {
            return None;
        }
        let index = self.runs.len();
        self.runs.push(
            TextSelectionRun::new(text, layout, painted)
                .with_document_order(run.range.start as u64),
        );
        self.geometry.push(Geometry {
            logical: run.range.clone(),
            clip,
            line,
            rtl: run.rtl,
        });
        Some(index)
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
