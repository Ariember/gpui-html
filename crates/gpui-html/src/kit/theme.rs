use gpui_html_protocol::{Color, HtmlTheme};
use gpui_kit::{App, Hsla, component::ActiveTheme};

fn to_u32(color: Hsla) -> Color {
    color.to_rgb().into()
}

fn blend_opaque(base: Hsla, overlay: Hsla, factor: f32) -> Color {
    let b = base.to_rgb();
    let o = overlay.to_rgb();
    let t = factor.clamp(0., 1.);
    let mix = |a: f32, c: f32| ((a * (1. - t) + c * t).clamp(0., 1.) * 255.).round() as u8;
    u32::from_be_bytes([mix(b.r, o.r), mix(b.g, o.g), mix(b.b, o.b), 255])
}

pub(crate) fn snapshot(cx: &App, reader: bool, author_defaults: bool) -> HtmlTheme {
    let t = cx.theme();
    let dark = t.is_dark();

    // Neutral shadcn themes assign near-black/near-white to `t.link`, which makes
    // hyperlinks and code keywords indistinguishable from body text. Keep custom
    // chromatic link colors intact, and fall back to browser-blue (`t.blue`) when
    // the theme's link color is achromatic.
    let link = if t.link.s >= 0.08 {
        t.link
    } else if dark {
        t.blue_light
    } else {
        t.blue
    };

    // Derive elevated surface tones that match both Light and Dark themes with
    // clear contrast against `background` and `foreground`.
    let surface = if dark {
        blend_opaque(t.background, t.muted, 0.42)
    } else {
        blend_opaque(t.background, t.muted, 0.58)
    };
    let surface_alt = if dark {
        blend_opaque(t.background, t.muted, 0.85)
    } else {
        blend_opaque(t.background, t.secondary, 0.55)
    };

    let accent = if dark { t.green_light } else { t.green };
    let warn = if dark { t.yellow_light } else { t.yellow };
    let danger = if dark { t.red_light } else { t.red };

    let tint = if dark { 0.20 } else { 0.14 };
    let accent_bg = blend_opaque(t.background, accent, tint);
    let warn_bg = blend_opaque(t.background, warn, if dark { 0.18 } else { 0.16 });
    let danger_bg = blend_opaque(t.background, danger, tint);

    let focus = if t.ring.s >= 0.08 { t.ring } else { link };

    HtmlTheme {
        background: to_u32(t.background),
        foreground: to_u32(t.foreground),
        surface,
        surface_alt,
        muted: to_u32(t.muted_foreground),
        border: to_u32(t.border),
        link: to_u32(link),
        accent: to_u32(accent),
        accent_bg,
        warn: to_u32(warn),
        warn_bg,
        danger: to_u32(danger),
        danger_bg,
        selection: to_u32(t.selection),
        focus: to_u32(focus),
        font: t.font_family.to_string(),
        mono: t.mono_font_family.to_string(),
        dark,
        reader,
        author_defaults,
    }
}
