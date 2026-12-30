//! All native layout uses scale 1. Window DPI and zoom belong to the host.
mod font_match;
mod paint_sink;
mod resources;
mod svg;
mod table;
mod text_extract;

use blitz_dom::{DocumentConfig, net::Resource, node::SpecialElementData};
use blitz_traits::{
    net::{BoxedHandler, NetProvider, Request},
    shell::{ColorScheme, Viewport as Device},
};
use gpui_html_protocol::{HtmlTheme, Viewport};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

pub(crate) use paint_sink::paint;
pub(crate) use resources::resolve_resources;
pub(crate) use table::{finish_tables, resolve_with_tables};
pub(crate) use text_extract::LayoutIndex;
pub(crate) use text_extract::reflow;

pub(crate) const DOCUMENT_BASE: &str = "gpui-html://preview/document/";

/// No network client, file system, navigation or default shell integration.
/// Image references are passed through as owned relative paths for host review.
#[derive(Default)]
pub(crate) struct Policy {
    pub denied: AtomicBool,
    pub pointer_styles: AtomicBool,
}
impl NetProvider<Resource> for Policy {
    fn fetch(&self, _doc_id: usize, request: Request, _handler: BoxedHandler<Resource>) {
        // The host validates inline image bytes, just like project images.
        // Never dispatch any of these requests to Blitz's resource handler.
        let inline_image = request.url.scheme() == "data"
            && request
                .url
                .path()
                .get(..6)
                .is_some_and(|p| p.eq_ignore_ascii_case("image/"));
        if !inline_image
            && (request.url.scheme() != "gpui-html" || request.url.host_str() != Some("preview"))
        {
            self.denied.store(true, Ordering::Relaxed);
        }
    }
}

pub(crate) fn device(view: &Viewport, theme: &HtmlTheme) -> Device {
    Device::new(
        view.width.ceil() as u32,
        view.height.ceil() as u32,
        1.0,
        if theme.dark {
            ColorScheme::Dark
        } else {
            ColorScheme::Light
        },
    )
}

pub(crate) fn config(view: &Viewport, theme: &HtmlTheme, policy: Arc<Policy>) -> DocumentConfig {
    DocumentConfig {
        viewport: Some(device(view, theme)),
        base_url: Some(DOCUMENT_BASE.into()),
        net_provider: Some(policy),
        ua_stylesheets: Some(vec![blitz_dom::DEFAULT_CSS.into(), css(theme)]),
        ..Default::default()
    }
}

pub(crate) fn css(t: &HtmlTheme) -> String {
    // These rules implement the adapter's layout and interaction contract
    // independently of whether the host supplies presentation defaults.
    const BASE: &str = r#"
        /* Blitz maps cells to grid items. Hidden collapses their automatic minimum. */
        td, th { overflow: clip !important }
        select {
            display: inline-block;
            min-width: 72px;
            min-height: 28px;
            padding: 4px 24px 4px 8px;
        }
        select option, select optgroup { display: none }
        details:not([open]) > :not(summary:first-of-type) { display: none !important }
        details > summary:first-of-type { display: block; cursor: pointer }
        input[type="checkbox"], input[type="radio"] {
            padding: 0;
            border: none;
            background-color: transparent;
        }
        svg { display: inline-block; width: 300px; height: 150px; overflow: hidden }
        svg > * { display: none !important }
        * { animation: none !important; transition: none !important }
    "#;
    if t.author_defaults && !t.reader && !t.dark {
        // Controls have their own line box in browsers. Use the same line
        // height as the native editor. Blitz otherwise uses a fixed 300px
        // text field irrespective of font or the HTML default size (20).
        return format!(
            r#"{BASE}
            button, input, select, textarea {{ line-height: 1.3 }}
            input:not([type]):not([size]), input[type="text"]:not([size]),
            input[type="password"]:not([size]), input[type="email"]:not([size]) {{
                width: 20ch;
            }}
            select {{ border: 1px solid #767676; background: white }}
        "#
        );
    }
    fn font(name: &str) -> String {
        name.chars()
            .filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_'))
            .take(128)
            .collect()
    }
    let mut sheet = format!(
        r#"
        :root {{
            --gpui-background: #{:08x}; --gpui-foreground: #{:08x};
            --gpui-surface: #{:08x}; --gpui-surface-alt: #{:08x};
            --gpui-muted: #{:08x}; --gpui-border: #{:08x};
            --gpui-link: #{:08x};
            --gpui-accent: #{:08x}; --gpui-accent-bg: #{:08x};
            --gpui-warn: #{:08x}; --gpui-warn-bg: #{:08x};
            --gpui-danger: #{:08x}; --gpui-danger-bg: #{:08x};
            --gpui-selection: #{:08x}; --gpui-focus: #{:08x};
            --gpui-font: "{}", "Segoe UI", "Microsoft YaHei UI", sans-serif;
            --gpui-mono: "{}", "Cascadia Mono", Consolas, "Microsoft YaHei UI", monospace;
            --gpui-bg: var(--gpui-background); --gpui-fg: var(--gpui-foreground);
            --gpui-font-sans: var(--gpui-font); --gpui-font-mono: var(--gpui-mono);
            background-color: var(--gpui-background); color: var(--gpui-foreground);
            font-family: var(--gpui-font);
        }}
        a[href] {{ color: var(--gpui-link); text-decoration: underline }}
        pre, code, kbd, samp {{ font-family: var(--gpui-mono) }}
        input, button, textarea, select {{
            font-family: var(--gpui-font);
            color: var(--gpui-foreground);
        }}
        input, textarea {{
            background-color: var(--gpui-background);
            border: 1px solid var(--gpui-border);
            border-radius: 4px;
            padding: 4px 8px;
        }}
        select {{
            background-color: var(--gpui-background);
            border: 1px solid var(--gpui-border);
            border-radius: 4px;
        }}
        button, input[type="submit"], input[type="reset"], input[type="button"] {{
            background-color: var(--gpui-surface);
            color: var(--gpui-foreground);
            border: 1px solid var(--gpui-border);
            border-radius: 4px;
            padding: 4px 12px;
        }}
        hr {{ border-color: var(--gpui-border) }}
        mark {{ background-color: var(--gpui-warn-bg); color: var(--gpui-foreground) }}
        {BASE}
    "#,
        t.background,
        t.foreground,
        t.surface,
        t.surface_alt,
        t.muted,
        t.border,
        t.link,
        t.accent,
        t.accent_bg,
        t.warn,
        t.warn_bg,
        t.danger,
        t.danger_bg,
        t.selection,
        t.focus,
        font(&t.font),
        font(&t.mono)
    );
    if t.reader {
        sheet.push_str(r#"
            :root, body { background: var(--gpui-background) !important }
            body {
                margin: 1.5em auto !important;
                max-width: 72ch !important;
                padding: 0 1.25em !important;
                font-size: 18px !important;
                line-height: 1.7 !important;
            }
            body, body * {
                color: var(--gpui-foreground) !important;
                font-family: var(--gpui-font) !important;
                line-height: 1.7 !important;
            }
            body * { background-color: transparent !important; box-shadow: none !important }
            body a[href] { color: var(--gpui-link) !important }
            body pre, body code {
                font-family: var(--gpui-mono) !important;
                background-color: var(--gpui-surface) !important;
                border-radius: 4px !important;
            }
            body pre { padding: 12px 16px !important; border: 1px solid var(--gpui-border) !important }
            body code { padding: 1px 5px !important }
            body blockquote {
                border-left: 3px solid var(--gpui-border) !important;
                padding-left: 14px !important;
                color: var(--gpui-muted) !important;
            }
            body th, body td { border-color: var(--gpui-border) !important }
            body thead th { background-color: var(--gpui-surface) !important }
        "#);
    }
    sheet
}

/// Without Blitz's SVG loader, its HTML layout ignores SVG presentation
/// attributes. Apply only numeric presentation hints at UA priority so author
/// CSS can still resize the outer box. Never interpolate arbitrary CSS.
pub(crate) fn svg_dimensions(
    doc: &mut blitz_dom::BaseDocument,
) -> Result<(), gpui_html_protocol::HtmlError> {
    use std::{collections::BTreeSet, fmt::Write};
    let mut hints = BTreeSet::new();
    for (_, node) in doc.tree() {
        let Some(el) = node
            .element_data()
            .filter(|el| el.name.local.as_ref() == "svg")
        else {
            continue;
        };
        for name in ["width", "height"] {
            let Some(raw) = el.attr(blitz_dom::LocalName::from(name)) else {
                continue;
            };
            let value = raw.trim_ascii();
            let (digits, unit) = if let Some(pct) = value.strip_suffix('%') {
                (pct, "%")
            } else {
                (value.strip_suffix("px").unwrap_or(value), "px")
            };
            if raw.len() <= 32
                && !raw.contains(['\r', '\n', '\x0c'])
                && digits
                    .parse::<f32>()
                    .is_ok_and(|v| (0.0..=65536.).contains(&v))
            {
                hints.insert((name, raw, digits, unit));
                if hints.len() > 1024 {
                    return Err(gpui_html_protocol::HtmlError::ResourceLimit(
                        "SVG size attributes".into(),
                    ));
                }
            }
        }
    }
    if !hints.is_empty() {
        let mut css = String::new();
        for (name, raw, digits, unit) in hints {
            writeln!(css, r#"svg[{name}="{raw}"] {{ {name}: {digits}{unit} }}"#).unwrap();
        }
        doc.add_user_agent_stylesheet(&css);
    }
    Ok(())
}

// Keep Blitz's replaced-box sizing consistent without feeding Blitz decoded pixels
// or granting it I/O. Image decoding stays owned by the host worker.
pub(crate) fn route_images(doc: &mut blitz_dom::BaseDocument) {
    let ids: Vec<_> = doc
        .tree()
        .iter()
        .filter(|(_, n)| {
            n.element_data()
                .is_some_and(|el| matches!(el.name.local.as_ref(), "img" | "canvas"))
        })
        .map(|(i, _)| i)
        .collect();
    for id in ids {
        if let Some(el) = doc.get_node_mut(id).and_then(|n| n.element_data_mut()) {
            // A page's <canvas src="..."> must not select a custom source
            // by guessing the numeric id of a different image.
            if el.name.local.as_ref() == "canvas" {
                el.special_data = SpecialElementData::None;
            } else if el.raster_image_data().is_none() {
                // Unavailable and script-created images use the default
                // replaced-element size. CSS and explicit attributes still win.
                el.special_data = resources::image_metadata(300, 150);
            }
        }
    }
}

/// Only the first direct summary child is the disclosure control.
pub(crate) fn summary_owner(node: &blitz_dom::Node) -> Option<usize> {
    let parent = node.with(node.parent?);
    if parent.element_data()?.name.local.as_ref() != "details" {
        return None;
    }
    let first = parent.children.iter().copied().find(|id| {
        node.with(*id)
            .element_data()
            .is_some_and(|e| e.name.local.as_ref() == "summary")
    })?;
    (first == node.id).then_some(parent.id)
}
