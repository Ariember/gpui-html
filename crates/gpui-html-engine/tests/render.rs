use gpui_html_engine::{
    Document, RecordingBackend, byte_to_utf16, grapheme_boundary, utf16_to_byte, validate_html,
};
use gpui_html_protocol::{
    BorderLineStyle, DrawOp, HtmlError, HtmlTheme, ImageFit, MAX_HTML, Rect, SceneHeader,
    SceneSnapshot, SemanticKind, TextDecorationStyle, Viewport,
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
            radii: [1.; 4],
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
            .any(|op| matches!(op, DrawOp::Image{rect,src,alt,..}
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

#[test]
fn native_box_shadows_gradients_and_border_styles_emit_without_degradation() {
    let html = r#"
        <div id="card" style="
            width: 240px; height: 100px;
            border-radius: 12px 8px 6px 4px;
            box-shadow: 0 4px 14px rgba(15, 23, 42, 0.12), inset 0 1px 2px rgba(0, 0, 0, 0.08);
            background: linear-gradient(135deg, #2563eb 0%, #9333ea 50%, #ec4899 100%);
            border: 2px dashed #dc2626;
        ">Card</div>
        <div style="width: 120px; height: 40px; border: 3px double #147a52; border-radius: 6px"></div>
        <div style="width: 120px; height: 40px; border: 2px dotted #0969da"></div>
        <div style="width: 140px; height: 40px; border: 1px solid #d0d7de; border-left: 4px solid #0969da; border-radius: 8px"></div>
    "#;
    let s = frame(html);
    assert!(
        !s.diagnostics.iter().any(|d| d.contains("UnsupportedPaint")),
        "unexpected degradation: {:?}",
        s.diagnostics
    );

    let outset_shadows: Vec<_> = s
        .ops
        .iter()
        .filter(|op| matches!(op, DrawOp::BoxShadow { inset: false, blur, .. } if (*blur - 14.).abs() < 0.1))
        .collect();
    let inset_shadows: Vec<_> = s
        .ops
        .iter()
        .filter(|op| matches!(op, DrawOp::BoxShadow { inset: true, blur, .. } if (*blur - 2.).abs() < 0.1))
        .collect();
    assert_eq!(outset_shadows.len(), 1);
    assert_eq!(inset_shadows.len(), 1);

    assert!(s.ops.iter().any(|op| matches!(
        op,
        DrawOp::LinearGradient { angle, stops, radii, .. }
            if (*angle - 135.).abs() < 0.5
                && stops.len() == 3
                && (radii[0] - 12.).abs() < 0.1
                && (radii[3] - 4.).abs() < 0.1
    )));
    assert!(s.ops.iter().any(|op| matches!(
        op,
        DrawOp::Border {
            style: BorderLineStyle::Dashed,
            color: 0xdc2626ff,
            ..
        }
    )));
    assert!(s.ops.iter().any(|op| matches!(
        op,
        DrawOp::Border {
            style: BorderLineStyle::Double,
            color: 0x147a52ff,
            ..
        }
    )));
    assert!(s.ops.iter().any(|op| matches!(
        op,
        DrawOp::Border {
            style: BorderLineStyle::Dotted,
            color: 0x0969daff,
            ..
        }
    )));
    // Rounded callout card emits both the 1px muted border and 4px left accent border with radius 8.
    assert!(s.ops.iter().any(|op| matches!(
        op,
        DrawOp::Border { color: 0x0969daff, widths, radii, .. }
            if (widths[3] - 4.).abs() < 0.1 && (radii[0] - 8.).abs() < 0.1
    )));
}

#[test]
fn inline_code_boxes_table_zebra_rows_and_collapsed_borders_render_natively() {
    let html = r#"
        <style>
            code { background: #eef2f6; border: 1px solid #d0d7de; border-radius: 4px; padding: 1px 5px; }
            table { border-collapse: collapse; width: 320px; }
            tbody tr:nth-child(even) { background: #f6f8fa; }
            td { border: 1px solid #d0d7de; padding: 6px; }
        </style>
        <p>Use <code>SceneSnapshot</code> here.</p>
        <table>
            <tbody>
                <tr><td>A1</td><td>B1</td></tr>
                <tr><td>A2</td><td>B2</td></tr>
            </tbody>
        </table>
    "#;
    let s = frame(html);

    // Inline <code> pill background is emitted BEFORE its TextRun.
    let code_bg_idx = s
        .ops
        .iter()
        .position(
            |op| matches!(op, DrawOp::FillRect { color: 0xeef2f6ff, radii, .. } if radii[0] > 0.),
        )
        .expect("inline <code> rounded pill background");
    let code_run_idx = s
        .runs
        .iter()
        .position(|r| r.text.contains("SceneSnapshot"))
        .expect("code text run");
    let code_text_op_idx = s
        .ops
        .iter()
        .position(|op| matches!(op, DrawOp::TextRun(i) if *i == code_run_idx))
        .unwrap();
    assert!(code_bg_idx < code_text_op_idx);

    // Even <tr> zebra stripe background spans the full row width.
    assert!(s.ops.iter().any(|op| matches!(
        op,
        DrawOp::FillRect { rect, color: 0xf6f8faff, .. } if rect.width > 200.
    )));

    // Interior collapsed cell (row 2, col 2) suppresses its duplicate top & left borders.
    assert!(s.ops.iter().any(|op| matches!(
        op,
        DrawOp::Border { widths, .. } if widths[0] == 0. && widths[3] == 0. && widths[1] > 0. && widths[2] > 0.
    )));
}

#[test]
fn text_decorations_fallbacks_ellipsis_and_form_controls_match_browser_semantics() {
    let html = r#"
        <style>
            .trunc { width: 80px; overflow: hidden; white-space: nowrap; text-overflow: ellipsis; }
            .deco {
                text-decoration: underline line-through overline wavy #cf222e;
                text-shadow: 1px 2px 3px rgba(0, 0, 0, 0.25);
                letter-spacing: 1.5px;
                font-variant-caps: small-caps;
            }
        </style>
        <p><a href="https://example.invalid">link</a> <span class="deco">Styled</span></p>
        <p class="trunc">This very long text definitely overflows eighty pixels</p>
        <p class="trunc">SUPER_LONG_UNBREAKABLE_TOKEN_OVERFLOWING_EIGHTY_PIXELS</p>
        <input type="text" value="" placeholder="请输入关键词">
        <input type="checkbox" checked>
        <input type="radio" checked>
        <select><option selected>中文选项</option></select>
    "#;
    let s = frame(html);

    // Link underline is represented once on TextRun, NOT duplicated as a FillRect stroke.
    let link_run = s.runs.iter().find(|r| r.text == "link").unwrap();
    assert!(link_run.underline);
    assert!(!link_run.fallbacks.is_empty());

    let deco_run = s.runs.iter().find(|r| r.text == "Styled").unwrap();
    assert!(deco_run.underline && deco_run.strikethrough && deco_run.overline);
    assert_eq!(deco_run.decoration_style, TextDecorationStyle::Wavy);
    assert_eq!(deco_run.decoration_color, Some(0xcf222eff));
    assert_eq!(deco_run.shadows.len(), 1);
    assert!(deco_run.small_caps);
    assert!((deco_run.letter_spacing - 1.5).abs() < 0.05);

    // Ellipsis run keeps full logical copy text while providing visual truncation width.
    let trunc_run = s
        .runs
        .iter()
        .find(|r| r.text.starts_with("This very"))
        .unwrap();
    assert!(trunc_run.ellipsis_width.is_some());
    let token_run = s
        .runs
        .iter()
        .find(|r| r.text.starts_with("SUPER_LONG_UNBREAKABLE"))
        .unwrap();
    assert!(token_run.ellipsis_width.is_some());
    assert!(s.text.contains("definitely overflows eighty pixels"));

    // Placeholder & select label emit PlaceholderText without polluting selectable document text.
    assert!(s.ops.iter().any(|op| matches!(
        op,
        DrawOp::PlaceholderText { text, .. } if text == "请输入关键词"
    )));
    assert!(s.ops.iter().any(|op| matches!(
        op,
        DrawOp::PlaceholderText { text, .. } if text == "中文选项"
    )));
    assert!(!s.text.contains("请输入关键词"));

    // Checked checkbox emits a stroked checkmark path (NOT a filled square!).
    assert!(s.ops.iter().any(|op| matches!(
        op,
        DrawOp::Path { stroke_width: Some(w), commands, .. } if *w > 0. && commands.len() == 3
    )));
}

#[test]
fn sticky_positioning_image_object_fit_and_unclipped_opacity_work_cleanly() {
    let html = r#"
        <style>
            .wrap { height: 2000px; }
            .bar { position: sticky; top: 8px; height: 40px; background: #123456; }
            .frame { width: 200px; height: 100px; border-radius: 10px; overflow: hidden; }
            .frame img { width: 200px; height: 100px; object-fit: contain; object-position: 25% 75%; }
            .faded { opacity: 0.5; overflow: visible; }
        </style>
        <div class="wrap">
            <div id="bar" class="bar">Sticky Banner</div>
            <div class="frame"><img src="assets/demo.png" width="400" height="200" alt="demo"></div>
            <div class="faded"><p>Half opaque</p></div>
        </div>
    "#;
    let theme = HtmlTheme::default();
    let mut view = Viewport {
        width: 800.,
        height: 400.,
        ..Default::default()
    };
    let mut doc = Document::new(html, &view, &theme).unwrap();
    let top_scene = doc.render(SceneHeader::default(), &view, &theme).unwrap();

    // Image preserves object-fit, object-position, and inherits rounded clip from `.frame`.
    assert!(top_scene.ops.iter().any(|op| matches!(
        op,
        DrawOp::Image {
            object_fit: ImageFit::Contain,
            object_position,
            radii,
            ..
        } if (object_position[0] - 0.25).abs() < 0.02
            && (object_position[1] - 0.75).abs() < 0.02
            && (radii[0] - 10.).abs() < 0.1
    )));

    // Faded text receives 50% alpha without forcing an extra clip on `.faded`.
    let faded = top_scene
        .runs
        .iter()
        .find(|r| r.text == "Half opaque")
        .unwrap();
    assert!((faded.color & 255) > 100 && (faded.color & 255) < 145);

    // Scroll down 500px: sticky banner must move down to y = 508px (scroll_y + top).
    view.scroll_y = 500.;
    let scrolled = doc.render(SceneHeader::default(), &view, &theme).unwrap();
    let bar_hit = scrolled.hits.iter().find(|h| h.id == "bar").unwrap();
    assert!(
        (bar_hit.rect.y - 508.).abs() < 1.0,
        "sticky bar should stick at 508px, got {}",
        bar_hit.rect.y
    );
    let bar_run = scrolled
        .runs
        .iter()
        .find(|r| r.text == "Sticky Banner")
        .unwrap();
    assert!(
        (bar_run.rect.y - 508.).abs() < 3.0 && bar_run.baseline >= 508. && bar_run.baseline <= 548.,
        "sticky text should stay inside 508..548px bar, got rect={:?} baseline={}",
        bar_run.rect,
        bar_run.baseline
    );
}

#[test]
fn bilingual_ellipsis_marks_only_one_run_and_marks_line_end() {
    let html = r#"
        <style>
            .hdr { width: 150px; overflow: hidden; white-space: nowrap; text-overflow: ellipsis; }
        </style>
        <div class="hdr">温恢复 P95 切换耗时 (Warm Restore P95 Latency, ms)</div>
    "#;
    let s = frame(html);
    let ellipsis_runs: Vec<_> = s
        .runs
        .iter()
        .filter(|r| r.ellipsis_width.is_some())
        .collect();
    assert_eq!(
        ellipsis_runs.len(),
        1,
        "only the final/crossing run should carry ellipsis_width, got {:?}",
        s.runs
            .iter()
            .map(|r| (&r.text, r.ellipsis_width))
            .collect::<Vec<_>>()
    );
    assert!(s.runs.last().unwrap().line_end);
}
