use gpui_html_protocol::HtmlTheme;
use gpui_kit::{App, component::ActiveTheme};

pub(crate) fn snapshot(cx: &App, reader: bool) -> HtmlTheme {
    let t = cx.theme();
    HtmlTheme {
        background: t.background.to_rgb().into(),
        foreground: t.foreground.to_rgb().into(),
        muted: t.muted_foreground.to_rgb().into(),
        border: t.border.to_rgb().into(),
        link: t.link.to_rgb().into(),
        selection: t.selection.to_rgb().into(),
        focus: t.ring.to_rgb().into(),
        font: t.font_family.to_string(),
        mono: t.mono_font_family.to_string(),
        dark: t.is_dark(),
        reader,
    }
}
