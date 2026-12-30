//! The gallery grants access to each fixture's own stylesheet. Keep that
//! choice here too: no general HTML-driven filesystem access during tests.
use gpui_html_engine::{Document, RecordingBackend, validate_html};
use gpui_html_protocol::{
    DrawOp, HtmlError, HtmlTheme, SceneHeader, SceneSnapshot, SemanticKind, Viewport,
};
use std::{fs, path::Path};

fn fixture(folder: &str, file: &str) -> String {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/html")
        .join(folder);
    let mut html = fs::read_to_string(dir.join(file)).unwrap();
    const LINK: &str = r#"<link rel="stylesheet" href="./styles.css">"#;
    if html.contains(LINK) {
        let css = fs::read_to_string(dir.join("styles.css")).unwrap();
        html = html.replace(LINK, &format!("<style>{css}</style>"));
    }
    html
}

fn viewport() -> Viewport {
    Viewport {
        width: 1280.,
        height: 720.,
        scale: 1.5,
        ..Default::default()
    }
}

fn read(folder: &str, file: &str) -> (Document, SceneSnapshot) {
    let theme = HtmlTheme::default();
    let view = viewport();
    let mut doc = Document::new(&fixture(folder, file), &view, &theme).unwrap();
    let scene = doc.render(SceneHeader::default(), &view, &theme).unwrap();
    assert!(!scene.title.is_empty(), "{folder}");
    assert!(!scene.runs.is_empty(), "{folder}");
    assert!(scene.coverage.height <= view.height * 1.5);
    assert!(
        scene.ops.iter().any(|op| matches!(op, DrawOp::TextRun(_))),
        "{folder}"
    );
    assert_eq!(
        scene.estimated_bytes,
        RecordingBackend::validate(&scene).unwrap()
    );
    (doc, scene)
}

#[test]
fn report_anchors_table_rows_and_responsive_cards() {
    let (report, scene) = read("01-report", "index.html");
    assert!(scene.text.contains("GPUI HTML"));
    assert!(report.anchor("#sec-10").unwrap() > report.anchor("sec-01").unwrap());
    assert!(
        scene
            .hits
            .iter()
            .any(|h| h.href.as_deref() == Some("#sec-01"))
    );
    let (mut table_doc, table) = read("02-table", "index.html");
    assert!(table.text.contains("R-001") && table.text.contains("R-200"));
    assert!(table.doc_height > table.coverage.height);
    let container = table
        .hits
        .iter()
        .find(|h| h.id == "table-scroll-container")
        .unwrap();
    let (_, last_row) = table_doc.find("R-200", 0).unwrap();
    assert!(last_row > table.coverage.height);
    assert!(!table.hits.iter().any(|h| h.id == "row-link-001"));
    let (left, top) = table_doc
        .scroll_nested(container.node, table.doc_width * 2., 0.)
        .unwrap();
    assert!(left > 0. && left < table.doc_width * 2.);
    assert_eq!(top, 0.);
    let end = table_doc
        .render(
            SceneHeader::default(),
            &Viewport {
                scroll_y: last_row,
                ..viewport()
            },
            &HtmlTheme::default(),
        )
        .unwrap();
    let link = end
        .hits
        .iter()
        .find(|h| h.id == "row-link-200")
        .expect("last-column link in final row");
    let x = link.rect.x + link.rect.width / 2.;
    let y = link.rect.y + link.rect.height / 2.;
    assert!(
        x >= 0.
            && x < end.viewport.width
            && y >= end.viewport.scroll_y
            && y < end.viewport.scroll_y + end.viewport.height
    );
    assert_eq!(
        end.hit(x, y).unwrap().href.as_deref(),
        Some("../06-interactive/static.html?row=200#status")
    );
    let (mut layout, wide) = read("03-layout", "index.html");
    assert!(layout.anchor("card-40").unwrap() > layout.anchor("card-01").unwrap());
    let narrow = layout
        .render(
            SceneHeader::default(),
            &Viewport {
                width: 520.,
                ..viewport()
            },
            &HtmlTheme::default(),
        )
        .unwrap();
    assert!(narrow.doc_height > wide.doc_height);
}

#[test]
fn images_are_scoped_original_paths_at_150_percent_dpi() {
    let (mut doc, first) = read("04-images", "index.html");
    let names = [
        "img-01-architecture",
        "img-02-memory-budget",
        "img-03-pipeline",
        "img-04-typography",
        "img-05-dpi-grid",
        "img-06-tab-lifecycle",
        "img-broken",
    ];
    assert!(first.images.is_empty());
    for (index, name) in names.iter().enumerate() {
        let anchor = if index == 6 {
            "fig-broken".into()
        } else {
            format!("fig-{:02}-a", index + 1)
        };
        let view = Viewport {
            scroll_y: doc.anchor(&anchor).unwrap(),
            ..viewport()
        };
        let scene = doc
            .render(SceneHeader::default(), &view, &HtmlTheme::default())
            .unwrap();
        let path = format!("assets/{name}.png");
        let found = scene
            .ops
            .iter()
            .find_map(|op| match op {
                DrawOp::Image { rect, src, alt, .. } if src == &path => Some((*rect, alt)),
                _ => None,
            })
            .unwrap_or_else(|| panic!("missing {path} in {anchor}"));
        assert!(!found.1.is_empty());
        let (w, h) = if index == 6 {
            (640., 360.)
        } else {
            (960., 540.)
        };
        assert!(
            (found.0.width - w).abs() < 1. && (found.0.height - h).abs() < 1.,
            "{path}: {:?}",
            found.0
        );
    }
}

#[test]
fn long_code_search_and_static_interaction() {
    let (mut doc, scene) = read("05-code", "index.html");
    let needle = "NEEDLE_UNIQUE_ANCHOR_0742::SceneSnapshot::OK";
    let (range, y) = doc.find(needle, 0).unwrap();
    assert_eq!(&scene.text[range], needle);
    assert!(y > scene.coverage.height);
    let line = doc.anchor("#line-0742").unwrap();
    let visible = doc
        .render(
            SceneHeader::default(),
            &Viewport {
                scroll_y: line,
                ..viewport()
            },
            &HtmlTheme::default(),
        )
        .unwrap();
    assert!(visible.runs.iter().any(|r| r.text.contains("0742")));
    for file in ["index.html", "benchmark.html"] {
        let (_, page) = read("06-interactive", file);
        assert!(page.text.contains("静态预览"));
        assert!(!page.text.contains("addEventListener"));
        assert!(
            page.hits
                .iter()
                .any(|h| h.kind == SemanticKind::Button && h.id == "inc")
        );
    }
}

#[test]
fn all_six_fixtures_render_with_zero_unsupported_paint_and_dark_theme_surfaces() {
    for (folder, file) in [
        ("01-report", "index.html"),
        ("02-table", "index.html"),
        ("03-layout", "index.html"),
        ("04-images", "index.html"),
        ("05-code", "index.html"),
        ("06-interactive", "benchmark.html"),
    ] {
        let (_, scene) = read(folder, file);
        assert!(
            !scene
                .diagnostics
                .iter()
                .any(|d| d.contains("UnsupportedPaint")),
            "{folder} emitted UnsupportedPaint: {:?}",
            scene.diagnostics
        );
    }

    // Dark theme semantic `--gpui-surface` prevents white cards on dark background in 03-layout.
    let dark = HtmlTheme {
        dark: true,
        background: 0x0a0a0aff,
        foreground: 0xfafafaff,
        surface: 0x18181bff,
        surface_alt: 0x262626ff,
        border: 0x27272aff,
        link: 0x60a5faff,
        ..HtmlTheme::default()
    };
    let view = viewport();
    let mut doc = Document::new(&fixture("03-layout", "index.html"), &view, &dark).unwrap();
    let scene = doc.render(SceneHeader::default(), &view, &dark).unwrap();
    assert!(
        scene.ops.iter().any(|op| matches!(
            op,
            DrawOp::FillRect {
                color: 0x18181bff,
                ..
            }
        )),
        "dark mode cards should resolve --gpui-surface instead of light fallback"
    );
    assert!(
        !scene.ops.iter().any(|op| matches!(
            op,
            DrawOp::FillRect {
                color: 0xf6f8faff,
                ..
            }
        )),
        "dark mode must not fall back to light #f6f8fa cards"
    );
    assert!(
        scene
            .ops
            .iter()
            .any(|op| matches!(op, DrawOp::BoxShadow { inset: false, .. })),
        "03-layout cards should emit native BoxShadow ops"
    );
}

#[test]
fn cumulative_stylesheet_limit_includes_the_authorized_local_css() {
    let mut source = fixture("01-report", "index.html");
    source.push_str("<style>");
    source.push_str(&" ".repeat(1 << 20));
    source.push_str("</style>");
    assert!(
        matches!(validate_html(&source),Err(HtmlError::ParseLimit(s)) if s.starts_with("CSS bytes"))
    );
}
