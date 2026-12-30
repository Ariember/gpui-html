use gpui_html_engine::Document;
use gpui_html_protocol::{DrawOp, HtmlTheme, SceneHeader, Viewport};

#[test]
fn author_defaults_use_css_fallbacks_and_follow_mode_switches() {
    let html = r#"<style>
        body { margin:0 }
        p { color:var(--gpui-fg, #123456); background:var(--gpui-surface, #fedcba);
            font-family:var(--gpui-font-sans, "Test Fallback", sans-serif) }
    </style><p>Sample</p><details><summary>Summary</summary><div>Hidden</div></details>"#;
    let view = Viewport::default();
    let author = HtmlTheme {
        author_defaults: true,
        ..Default::default()
    };
    let mut doc = Document::new(html, &view, &author).unwrap();
    for theme in [
        author.clone(),
        HtmlTheme {
            dark: true,
            foreground: 0xf1f2f3ff,
            ..author.clone()
        },
        HtmlTheme {
            reader: true,
            ..author.clone()
        },
        HtmlTheme::default(),
        author,
    ] {
        let scene = doc.render(SceneHeader::default(), &view, &theme).unwrap();
        let run = scene.runs.iter().find(|r| r.text == "Sample").unwrap();
        let original = theme.author_defaults && !theme.dark && !theme.reader;
        assert_eq!(
            run.color,
            if original {
                0x123456ff
            } else {
                theme.foreground
            }
        );
        assert_eq!(run.fallbacks.iter().any(|f| f == "Test Fallback"), original);
        assert_eq!(
            scene.ops.iter().any(|op| matches!(
                op,
                DrawOp::FillRect {
                    color: 0xfedcbaff,
                    ..
                }
            )),
            original
        );
        assert!(!scene.text.contains("Hidden"));
    }
}

#[test]
fn controls_keep_intrinsic_size_under_tall_body_leading_and_respect_author_overrides() {
    let view = Viewport::default();
    let theme = HtmlTheme {
        author_defaults: true,
        ..Default::default()
    };
    let html = r#"<style>
        body { line-height: 3 }
        input, button { box-sizing:border-box; padding:6px; border:1px solid; font-size:16px }
        input { min-width:260px }
        #explicit { width:350px; line-height:2 }
    </style><button id="button">Go</button><input id="field" type="text">
    <input id="explicit"><select id="select"><option>Alpha</option></select>"#;
    let scene = Document::new(html, &view, &theme)
        .unwrap()
        .render(SceneHeader::default(), &view, &theme)
        .unwrap();
    let rect = |id| scene.hits.iter().find(|h| h.id == id).unwrap().rect;
    assert!((rect("field").width - 260.).abs() < 1.);
    assert!((rect("button").height - 35.).abs() < 1.);
    assert!((rect("explicit").height - 46.).abs() < 1.);
    assert!((rect("explicit").width - 350.).abs() < 1.);
    assert!(rect("select").width >= 72. && rect("select").height >= 28.);
    assert!(scene.ops.iter().any(|op| matches!(op,
        DrawOp::PlaceholderText { text, .. } if text == "Alpha")));
}

#[test]
fn pre_keeps_long_lines_and_exposes_horizontal_scroll_without_moving_the_next_block() {
    let html = r#"<style>
        body { margin:0 }
        #pane { width:160px; overflow-x:auto }
        pre { margin:0; line-height:24px; font-size:16px }
    </style><div id="pane"><pre>start <b>many words inside a styled source line</b> end
second</pre></div><div id="after">After</div>"#;
    let theme = HtmlTheme::default();
    let view = Viewport::default();
    let mut doc = Document::new(html, &view, &theme).unwrap();
    let scene = doc.render(SceneHeader::default(), &view, &theme).unwrap();
    let (_, y) = doc.find("second", 0).unwrap();
    assert!((y - 24.).abs() < 1., "second line y={y}");
    let after = doc.anchor("after").unwrap();
    assert!((after - 48.).abs() < 1., "following block y={after}");
    let pane = scene.hits.iter().find(|h| h.id == "pane").unwrap();
    assert_eq!(doc.scroll_nested(pane.node, 80., 0.).unwrap(), (0., 0.));
    let moved = doc.render(SceneHeader::default(), &view, &theme).unwrap();
    assert_eq!(scene.text, moved.text);
    assert_eq!(doc.anchor("after"), Some(after));

    let wrapped = html.replace("pre {", "pre { white-space:pre-wrap;");
    let doc = Document::new(&wrapped, &view, &theme).unwrap();
    assert!(doc.anchor("after").unwrap() > after + 20.);
}
