//! Menus are clipped to the preview panel. Never hand raw hrefs to the OS.
use super::*;
use crate::services::validate_link;

const ROW: f32 = 28.;
enum Action {
    Copy,
    All,
    Address(String),
    Browser(String),
    Select(NodeKey, usize),
}
struct Item {
    label: String,
    action: Option<Action>,
}
pub(super) struct Popup {
    stamp: crate::Stamp,
    bounds: Bounds<Pixels>,
    rows: Vec<Item>,
    first: usize,
    visible: usize,
    cursor: usize,
}

impl Popup {
    fn new(target: &Target, origin: Point<Pixels>, rows: Vec<Item>, cursor: usize) -> Self {
        let panel = target.hit.bounds.intersect(&target.hit.content_mask.bounds);
        let visible = rows
            .len()
            .min(10)
            .min((f32::from(panel.size.height) / ROW).floor().max(1.) as usize);
        let width = px(240.).min(panel.size.width);
        let height = px(ROW * visible as f32);
        let origin = point(
            origin.x.min(panel.right() - width).max(panel.left()),
            origin.y.min(panel.bottom() - height).max(panel.top()),
        );
        let first = cursor.saturating_sub(visible.saturating_sub(1));
        Self {
            stamp: target.scene.header.stamp,
            bounds: Bounds::new(origin, size(width, height)),
            rows,
            first,
            visible,
            cursor,
        }
    }
    fn row(&self, pos: Point<Pixels>) -> Option<usize> {
        if !self.bounds.contains(&pos) {
            return None;
        }
        let offset = (f32::from(pos.y - self.bounds.top()) / ROW) as usize;
        (offset < self.visible).then_some(self.first + offset)
    }
    fn step(&mut self, down: bool) {
        let count = self.rows.len();
        for _ in 0..count {
            self.cursor = (self.cursor + if down { 1 } else { count - 1 }) % count;
            if self.rows[self.cursor].action.is_some() {
                break;
            }
        }
        self.first = self
            .first
            .min(self.cursor)
            .max((self.cursor + 1).saturating_sub(self.visible));
    }
    fn paint(&self, colors: &HtmlTheme, window: &mut Window, cx: &mut App) {
        window.paint_quad(quad(
            self.bounds,
            Corners::all(px(5.)),
            rgba(colors.surface),
            Edges::all(px(1.)),
            rgba(colors.border),
            BorderStyle::Solid,
        ));
        window.with_content_mask(
            Some(ContentMask {
                bounds: self.bounds,
            }),
            |window| {
                for (i, item) in self
                    .rows
                    .iter()
                    .enumerate()
                    .skip(self.first)
                    .take(self.visible)
                {
                    let y = self.bounds.top() + px(ROW * (i - self.first) as f32);
                    let rect = Bounds::new(
                        point(self.bounds.left(), y),
                        size(self.bounds.size.width, px(ROW)),
                    );
                    if self.cursor == i && item.action.is_some() {
                        window.paint_quad(
                            fill(rect.dilate(px(-2.)), rgba(colors.selection)).corner_radii(px(3.)),
                        );
                    }
                    let mut run = window.text_style().to_run(item.label.len());
                    run.font = font(colors.font.clone());
                    run.color = rgba(if item.action.is_some() {
                        colors.foreground
                    } else {
                        colors.muted
                    })
                    .into();
                    let line = window.text_system().shape_line(
                        item.label.clone().into(),
                        px(13.),
                        &[run],
                        None,
                    );
                    if line
                        .paint(
                            point(rect.left() + px(9.), y),
                            px(ROW),
                            TextAlign::Left,
                            None,
                            window,
                            cx,
                        )
                        .is_err()
                    {
                        eprintln!("gpui-html: menu label paint failed");
                    }
                }
            },
        );
    }
}

impl Target {
    pub(super) fn open_select(&self, hit: &HitRegion, cx: &mut Context<HtmlSession>) {
        let bounds = self.transform.bounds(hit.rect);
        let rows = hit
            .choices
            .iter()
            .enumerate()
            .map(|(index, c)| Item {
                label: format!(
                    "{} {}",
                    if c.selected { "✓" } else { "  " },
                    c.label
                        .chars()
                        .take(160)
                        .collect::<String>()
                        .replace(['\n', '\r'], " ")
                ),
                action: (!c.disabled).then_some(Action::Select(hit.node, index)),
            })
            .collect();
        let cursor = hit
            .choices
            .iter()
            .position(|c| c.selected)
            .or_else(|| hit.choices.iter().position(|c| !c.disabled))
            .unwrap_or_default();
        self.state.borrow_mut().popup = Some(Popup::new(
            self,
            point(bounds.left(), bounds.bottom()),
            rows,
            cursor,
        ));
        cx.notify();
    }

    fn choose(&self, index: Option<usize>, cx: &mut App) {
        let Some(mut menu) = self.state.borrow_mut().popup.take() else {
            return;
        };
        let Some(session) = self.current(cx) else {
            return;
        };
        session.update(cx, |s, cx| {
            cx.notify();
            if self.scene.header.stamp != menu.stamp {
                return;
            }
            let tab = menu.stamp.tab;
            match index
                .and_then(|i| menu.rows.get_mut(i))
                .and_then(|r| r.action.take())
            {
                Some(Action::Copy) => s.copy(tab, cx),
                Some(Action::All) => s.select(tab, Some(0..self.scene.text.len()), cx),
                Some(Action::Address(url)) => cx.write_to_clipboard(ClipboardItem::new_string(url)),
                Some(Action::Browser(url)) => {
                    if let Err(e) = s.open_menu_link(tab, &url, cx) {
                        s.diagnose(tab, e, cx);
                    }
                }
                Some(Action::Select(node, i))
                    if self.scene.hits.iter().any(|h| {
                        h.node == node && h.choices.get(i).is_some_and(|c| !c.disabled)
                    }) =>
                {
                    s.input(tab, node, "select".into(), i.to_string(), cx);
                }
                _ => {}
            }
        });
    }

    pub(super) fn popup_down(
        &self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        let Some(session) = self.current(cx) else {
            return false;
        };
        if self.state.borrow().popup.is_some() {
            let index = self
                .state
                .borrow()
                .popup
                .as_ref()
                .and_then(|m| m.row(event.position));
            self.choose(index.filter(|_| event.button == MouseButton::Left), cx);
            if index.is_some() {
                cx.stop_propagation();
                return true;
            }
        }
        if event.button != MouseButton::Right || !self.hit.is_hovered(window) {
            return false;
        }
        let tab = self.scene.header.stamp.tab;
        let url = self
            .hit_at(event.position)
            .and_then(|h| h.href.as_deref())
            .and_then(|u| validate_link(u).ok());
        let copy = self.selectable && session.read(cx).selection(tab).is_some();
        let rows = vec![
            Item {
                label: "复制".into(),
                action: copy.then_some(Action::Copy),
            },
            Item {
                label: "全选".into(),
                action: self.selectable.then_some(Action::All),
            },
            Item {
                label: "复制链接地址".into(),
                action: url.clone().map(Action::Address),
            },
            Item {
                label: "用完整浏览器打开链接".into(),
                action: url.filter(|v| !v.starts_with('#')).map(Action::Browser),
            },
        ];
        session.read(cx).focus_handle().focus(window, cx);
        self.state.borrow_mut().popup =
            Some(Popup::new(self, event.position, rows, usize::from(!copy)));
        session.update(cx, |_, cx| cx.notify());
        cx.stop_propagation();
        true
    }
    pub(super) fn popup_key(&self, key: &str, cx: &mut App) -> bool {
        let Some(cursor) = self.state.borrow().popup.as_ref().map(|m| m.cursor) else {
            return false;
        };
        match key {
            "up" | "down" => {
                self.popup_scroll(if key == "down" { 1. } else { -1. }, cx);
            }
            "enter" | "space" => self.choose(Some(cursor), cx),
            "escape" | "tab" => self.choose(None, cx),
            _ => {}
        }
        true
    }
    pub(super) fn popup_scroll(&self, dy: f32, cx: &mut App) -> bool {
        let Some(session) = self.current(cx) else {
            return false;
        };
        let mut state = self.state.borrow_mut();
        let Some(menu) = &mut state.popup else {
            return false;
        };
        if dy != 0. {
            menu.step(dy > 0.);
        }
        session.update(cx, |_, cx| cx.notify());
        true
    }

    pub(super) fn hover(&self, pos: Point<Pixels>, window: &Window, cx: &mut App) {
        let Some(session) = self.current(cx) else {
            return;
        };
        let mut state = self.state.borrow_mut();
        if let Some(menu) = &mut state.popup {
            if let Some(i) = menu.row(pos)
                && i != menu.cursor
            {
                menu.cursor = i;
                session.update(cx, |_, cx| cx.notify());
            }
            return;
        }
        let hit = self
            .hit
            .is_hovered(window)
            .then(|| self.hit_at(pos))
            .flatten()
            .filter(|h| {
                !h.disabled
                    && matches!(
                        h.kind,
                        SemanticKind::Button | SemanticKind::Input | SemanticKind::Link
                    )
            });
        let node = hit.map(|h| h.node);
        if node == state.hovered {
            return;
        }
        state.hovered = node;
        let url = hit
            .and_then(|h| h.href.as_deref())
            .and_then(|u| validate_link(u).ok());
        session.update(cx, |s, cx| {
            s.pointer_state(
                self.scene.header.stamp.tab,
                node.map(|n| (n, state.press.as_ref().is_some_and(|p| p.node == Some(n)))),
            );
            if url != state.preview {
                state.preview = url.clone();
                s.preview_link(self.scene.header.stamp.tab, url, cx);
            }
            cx.notify();
        });
    }

    pub(super) fn paint_feedback(&self, colors: &HtmlTheme, window: &mut Window, cx: &mut App) {
        let mut state = self.state.borrow_mut();
        if !self.scene.pointer_styles
            && let Some(node) = state.hovered
            && let Some(hit) = self.scene.hits.iter().find(|h| h.node == node)
            && hit.edit.is_none()
        {
            let bounds = self
                .transform
                .bounds(hit.rect)
                .intersect(&self.transform.bounds(hit.clip));
            let mut tint = rgba(colors.focus);
            tint.a *= if state.press.as_ref().is_some_and(|p| p.node == Some(node)) {
                0.22
            } else {
                0.09
            };
            window.paint_quad(fill(bounds, tint).corner_radii(px(3.)));
        }
        if let Some(menu) = &state.popup {
            let live = self
                .current(cx)
                .is_some_and(|s| s.read(cx).focus_handle().is_focused(window));
            if menu.stamp != self.scene.header.stamp || !live {
                state.popup = None;
            } else {
                menu.paint(colors, window, cx);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Action, Bounds, Item, Popup, point, px, size};

    #[test]
    fn keyboard_navigation_skips_disabled_rows_and_scrolls_menu() {
        let mut popup = Popup {
            stamp: Default::default(),
            bounds: Bounds::new(point(px(2.), px(10.)), size(px(100.), px(56.))),
            rows: (0..4)
                .map(|i| Item {
                    label: i.to_string(),
                    action: (i != 1).then_some(Action::All),
                })
                .collect(),
            first: 0,
            visible: 2,
            cursor: 0,
        };
        popup.step(true);
        assert_eq!((popup.cursor, popup.first), (2, 1));
        assert_eq!(popup.row(point(px(50.), px(50.))), Some(2));
        assert_eq!(popup.row(point(px(0.), px(50.))), None);
        popup.step(false);
        assert_eq!((popup.cursor, popup.first), (0, 0));
        popup.step(false);
        assert_eq!((popup.cursor, popup.first), (3, 2));
    }
}
