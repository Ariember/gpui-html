use gpui_html_engine::{
    Document, RecordingBackend, byte_to_utf16, grapheme_boundary, utf16_to_byte, validate_html,
};
use gpui_html_protocol::{
    DrawOp, HtmlError, HtmlTheme, MAX_HTML, Rect, SceneHeader, SceneSnapshot, SemanticKind,
    Viewport,
};
use std::sync::Arc;

fn frame(html: &str) -> SceneSnapshot {
    let view = Viewport::default();
    let theme = HtmlTheme::default();
    Document::new(html, &view, &theme)
        .unwrap()
        .render(SceneHeader::default(), &view, &theme)
        .unwrap()
}

#[test]
fn tokenizer_guards_input_before_layout() {
    let oversized = "x".repeat(MAX_HTML + 1);
    for bad in [
        oversized,
        "<div>".repeat(129),
        "<br>".repeat(50_001),
        format!("<style>{}</style>", " ".repeat(1_048_577)),
    ] {
        assert!(matches!(validate_html(&bad), Err(HtmlError::ParseLimit(_))));
    }
    validate_html(&format!(
        "<script>const s='{}'</script>ok",
        "<div>".repeat(500)
    ))
    .unwrap();
}

#[test]
fn copy_indices_are_utf8_grapheme_safe_and_ime_can_round_trip() {
    let s = "标e\u{301}🦀";
    for (i, _) in s.char_indices().chain(std::iter::once((s.len(), ' '))) {
        assert_eq!(utf16_to_byte(s, byte_to_utf16(s, i).unwrap()), Some(i));
    }
    assert_eq!(grapheme_boundary(s, 4), 3);
    assert_eq!(utf16_to_byte(s, 4), None);
    assert_eq!(byte_to_utf16(s, 2), None);
}

#[test]
fn recorder_rejects_invalid_and_unbalanced_frames() {
    let mut backend = RecordingBackend::default();
    backend.record(&frame("")).unwrap();
    let mut scene = SceneSnapshot::default();
    for op in [
        DrawOp::PopClip,
        DrawOp::PushClip(Rect::default()),
        DrawOp::TextRun(0),
        DrawOp::FillRect {
            rect: Rect {
                x: f32::NAN,
                ..Default::default()
            },
            color: 0,
            radius: 1.,
        },
    ] {
        scene.ops = vec![op];
        assert_eq!(backend.record(&scene), Err(HtmlError::UnsupportedPaint));
    }
}

#[test]
fn malformed_html_css_and_static_script_are_handled_without_io() {
    let s = frame(
        r#"<title>双语</title><link rel="stylesheet" href="https://example.invalid/external.css">
        <style>strong{color:#147a52;font-weight:700}</style>
        <script>throw new Error("not active")</script>
        <p><strong>中英 test</strong> <a href="https://example.invalid/">资料</a>"#,
    );
    assert_eq!(s.title, "双语");
    assert!(s.diagnostics.iter().any(|d| d.contains("ResourceDenied")));
    assert!(!s.text.contains("not active"));
    assert!(
        s.runs
            .iter()
            .any(|r| r.text.contains("test") && r.weight >= 700 && r.color == 0x147a52ff)
    );
    let link = s
        .hits
        .iter()
        .find(|h| h.kind == SemanticKind::Link)
        .unwrap();
    let r = link.rect;
    assert_eq!(
        s.hit(r.x + r.width / 2., r.y + r.height / 2.)
            .unwrap()
            .href
            .as_deref(),
        Some("https://example.invalid/")
    );
    for i in 0..s.runs.len() {
        assert_eq!(
            s.ops
                .iter()
                .filter(|op| matches!(op,DrawOp::TextRun(index) if *index==i))
                .count(),
            1
        );
    }
}

#[test]
fn images_remain_resource_references_and_nested_clips_are_balanced() {
    let s = frame(
        r#"<section style="overflow:hidden;height:60px;width:180px">
        <img src="assets/card.png" width="160" height="90" alt="card">
        <button style="display:block" id="below">outside</button></section>"#,
    );
    assert!(s.images.is_empty());
    assert!(
        s.ops
            .iter()
            .any(|op| matches!(op, DrawOp::Image{rect,src,alt}
        if rect.width>0. && rect.height>0. && src=="assets/card.png" && alt=="card"))
    );
    assert!(!s.hits.iter().any(|h| h.id == "below"));
    assert!(s.ops.iter().any(|op| matches!(op, DrawOp::PushClip(_))));
    assert_eq!(RecordingBackend::validate(&s).unwrap(), s.estimated_bytes);
}

#[test]
fn scrolling_reuses_text_and_never_replays_the_entire_document() {
    let html = format!(
        "<pre id='src'>{}</pre>",
        (0..200)
            .map(|i| format!("fn row_{i}() {{}}  // 中文 e\u{301} 🦀\n"))
            .collect::<String>()
    );
    let mut view = Viewport {
        height: 220.,
        scale: 1.5,
        ..Default::default()
    };
    let theme = HtmlTheme::default();
    let mut doc = Document::new(&html, &view, &theme).unwrap();
    let first = doc.render(SceneHeader::default(), &view, &theme).unwrap();
    assert!(first.text.contains("row_199"));
    assert!(first.text.contains("{}  // 中文 e\u{301} 🦀"));
    assert!(first.doc_height > view.height * 2.);
    assert!(doc.anchor("src").is_some());
    let (range, y) = doc.find("row_175", 0).unwrap();
    assert_eq!(&first.text[range], "row_175");
    assert!(y > first.coverage.height);
    view.scroll_y = y;
    let next = doc.render(SceneHeader::default(), &view, &theme).unwrap();
    assert!(Arc::ptr_eq(&first.text, &next.text));
    assert!(next.coverage.height <= 2. * view.height + 0.1);
    assert!(next.runs.iter().any(|r| r.text.contains("row_175")));
    assert!(!next.runs.iter().any(|r| r.text.contains("row_0(")));
    view.scroll_y = 1_000_000.;
    let end = doc.render(SceneHeader::default(), &view, &theme).unwrap();
    assert!((end.viewport.scroll_y + view.height - end.doc_height).abs() < 0.1);
}

#[test]
fn invalidated_targets_cannot_scroll_a_new_dom() {
    let view = Viewport::default();
    let theme = HtmlTheme::default();
    let mut doc = Document::new("<button id='inc'>增加</button>", &view, &theme).unwrap();
    let s = doc.render(SceneHeader::default(), &view, &theme).unwrap();
    let key = s.hits.iter().find(|h| h.id == "inc").unwrap().node;
    doc.invalidate();
    doc.render(SceneHeader::default(), &view, &theme).unwrap();
    assert_eq!(doc.scroll_nested(key, 0., 10.), Err(HtmlError::StaleReply));
}

#[test]
fn wrapped_inline_ids_and_scrolling_use_the_same_coordinate_space() {
    let html = "<div id='box' style='overflow:auto;width:128px;height:46px'><div style='width:900px;height:400px'>wide</div></div><pre>first\n<span id='target'><b>目标</b></span>\nlast</pre>";
    let view = Viewport {
        scale: 1.5,
        zoom: 1.25,
        ..Default::default()
    };
    let theme = HtmlTheme::default();
    let mut doc = Document::new(html, &view, &theme).unwrap();
    let s = doc.render(SceneHeader::default(), &view, &theme).unwrap();
    let target = doc.anchor("#target").unwrap();
    let (_, found) = doc.find("目标", 0).unwrap();
    assert!((target - found).abs() < 0.1);
    let key = s.hits.iter().find(|h| h.id == "box").unwrap().node;
    assert_eq!(doc.scroll_nested(key, 45., 32.).unwrap(), (0., 0.));
    let (dx, dy) = doc.scroll_nested(key, 1000., 800.).unwrap();
    assert!(dx > 0. && dx < 1000. && dy > 0. && dy < 800.);
    let after = doc.render(SceneHeader::default(), &view, &theme).unwrap();
    assert_eq!(s.text, after.text);
    assert!(!after.runs.iter().any(|r| r.text == "wide"));
}

#[test]
fn table_layout_survives_theme_switch_and_dpi_is_not_applied_twice() {
    let view = Viewport::default();
    let theme = HtmlTheme::default();
    let html = "<table style='width:360px'><tr><td><b>一 One</b></td><td>two</td></tr></table>";
    let mut doc = Document::new(html, &view, &theme).unwrap();
    let first = doc.render(SceneHeader::default(), &view, &theme).unwrap();
    let view = Viewport { scale: 1.5, ..view };
    let dark = HtmlTheme {
        dark: true,
        foreground: 0xffffffff,
        background: 0x101010ff,
        ..theme
    };
    let next = doc.render(SceneHeader::default(), &view, &dark).unwrap();
    assert!(!first.runs.is_empty());
    assert_eq!(
        first.runs.iter().map(|r| r.rect).collect::<Vec<_>>(),
        next.runs.iter().map(|r| r.rect).collect::<Vec<_>>()
    );
    assert!(
        first
            .runs
            .iter()
            .zip(&next.runs)
            .any(|(old, new)| old.color != new.color)
    );
}

#[test]
fn simultaneous_documents_keep_independent_clip_stacks() {
    use std::sync::Barrier;
    let start = Barrier::new(4);
    std::thread::scope(|scope| {
        for id in 0..4 {
            let start = &start;
            scope.spawn(move || {
                let view=Viewport::default();
                let theme=HtmlTheme::default();
                let html=format!("<section style='overflow:hidden'><div style='overflow:hidden'><p>owner {id}</p></div></section>").repeat(15);
                let mut doc=Document::new(&html,&view,&theme).unwrap();
                start.wait();
                for sequence in 1..=12 {
                    let header=SceneHeader{sequence,..Default::default()};
                    let scene=doc.render(header,&view,&theme).unwrap();
                    assert!(scene.text.contains(&format!("owner {id}")));
                    assert!(scene.ops.iter().any(|op|matches!(op,DrawOp::PushClip(_))));
                    assert_eq!(RecordingBackend::validate(&scene).unwrap(),scene.estimated_bytes);
                }
            });
        }
    });
}
