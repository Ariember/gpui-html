//! All native layout uses scale 1. Window DPI and zoom belong to the host.
mod font_match;
mod paint_sink;
mod text_extract;

use blitz_dom::{
    DocumentConfig,
    net::Resource,
    node::{CanvasData, SpecialElementData},
};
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
pub(crate) use text_extract::LayoutIndex;

/// No network client, file system, navigation or default shell integration.
/// Image references are passed through as owned relative paths for host review.
#[derive(Default)]
pub(crate) struct Policy {
    pub denied: AtomicBool,
}
impl NetProvider<Resource> for Policy {
    fn fetch(&self, _doc_id: usize, request: Request, _handler: BoxedHandler<Resource>) {
        if request.url.scheme() != "gpui-html" || request.url.host_str() != Some("preview") {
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
        base_url: Some("gpui-html://preview/".into()),
        net_provider: Some(policy),
        ua_stylesheets: Some(vec![blitz_dom::DEFAULT_CSS.into(), css(theme)]),
        ..Default::default()
    }
}

pub(crate) fn css(t: &HtmlTheme) -> String {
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
        /* Blitz 0.2 maps cells to grid items. Hidden gives these items a zero
           automatic minimum and can collapse the entire table. Clip keeps
           cell content bounded and preserves intrinsic row heights. */
        td, th {{ overflow: clip !important }}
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
            display: inline-block;
            min-width: 72px;
            min-height: 28px;
            background-color: var(--gpui-background);
            border: 1px solid var(--gpui-border);
            border-radius: 4px;
            padding: 4px 24px 4px 8px;
        }}
        select option, select optgroup {{ display: none }}
        button, input[type="submit"], input[type="reset"], input[type="button"] {{
            background-color: var(--gpui-surface);
            color: var(--gpui-foreground);
            border: 1px solid var(--gpui-border);
            border-radius: 4px;
            padding: 4px 12px;
        }}
        input[type="checkbox"], input[type="radio"] {{
            padding: 0;
            border: none;
            background-color: transparent;
        }}
        hr {{ border-color: var(--gpui-border) }}
        mark {{ background-color: var(--gpui-warn-bg); color: var(--gpui-foreground) }}
        img:not([width]), img:not([height]) {{ aspect-ratio: 2 / 1; min-width: 1px; min-height: 1px }}
        img:not([width]):not([height]) {{ width: 300px }}
        * {{ animation: none !important; transition: none !important }}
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
            el.special_data = if el.name.local.as_ref() == "img" {
                SpecialElementData::Canvas(CanvasData {
                    custom_paint_source_id: id as u64,
                })
            } else {
                SpecialElementData::None
            };
        }
    }
}
