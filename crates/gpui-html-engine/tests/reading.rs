use gpui_html_engine::Document;
use gpui_html_protocol::{HtmlError, SceneHeader, SceneSnapshot};

fn frame(doc: &mut Document) -> SceneSnapshot {
    doc.render(
        SceneHeader::default(),
        &Default::default(),
        &Default::default(),
    )
    .unwrap()
}

#[test]
fn summary_toggles_direct_text_and_blocks_and_revokes_previous_hit() {
    let mut doc=Document::new("<details><summary id=title>Header</summary>Raw body<p>Paragraph</p><summary id=other>Later</summary></details><p>Footer</p>", &Default::default(), &Default::default()).unwrap();
    let closed = frame(&mut doc);
    assert!(closed.text.contains("Header"));
    assert!(
        !closed.text.contains("Raw body") && !closed.text.contains("Paragraph"),
        "{}",
        closed.text
    );
    let key = closed
        .hits
        .iter()
        .find(|h| h.id == "title" && h.disclosure)
        .unwrap()
        .node;
    doc.toggle_details(key).unwrap();
    let opened = frame(&mut doc);
    assert!(
        opened.text.contains("Raw body") && opened.text.contains("Paragraph"),
        "{}",
        opened.text
    );
    assert_eq!(doc.toggle_details(key), Err(HtmlError::StaleReply));
    let other = opened.hits.iter().find(|h| h.id == "other").unwrap();
    assert!(!other.disclosure);
    assert_eq!(doc.toggle_details(other.node), Err(HtmlError::StaleReply));
    doc.toggle_details(opened.hits.iter().find(|h| h.disclosure).unwrap().node)
        .unwrap();
    assert_eq!(frame(&mut doc).text, closed.text);
}

#[test]
fn forms_describe_actual_input_style_and_option_order() {
    let mut doc=Document::new("<textarea id=q style='font-size:21px;padding:5px 10px'>hello\nworld</textarea><input type=password value=secret id=p><select id=s><option>One</option><optgroup disabled><option>Two</option></optgroup><option selected>Three</option></select><input type=checkbox id=c>", &Default::default(), &Default::default()).unwrap();
    let f = frame(&mut doc);
    let hit = |id| f.hits.iter().find(|h| h.id == id).unwrap();
    let field = hit("q").edit.as_ref().unwrap();
    assert!(field.multiline && !field.password);
    assert!(field.padding[1] >= 10. && field.padding[0] >= 5.);
    assert_eq!(field.font_size, 21.);
    assert_eq!(hit("q").label, "hello\nworld");
    assert!(hit("p").edit.as_ref().unwrap().password);
    assert!(hit("p").label.is_empty());
    assert!(!f.text.contains("secret"));
    assert!(hit("c").edit.is_none());
    assert_eq!(hit("s").choices.len(), 3);
    assert!(hit("s").choices[1].disabled);
    assert_eq!(hit("s").label, "Three");
}

#[test]
fn password_mask_is_case_insensitive_and_counts_graphemes() {
    let mut doc = Document::new(
        r#"<input id="p" type="PaSsWoRd" value="a&#x301;汉">"#,
        &Default::default(),
        &Default::default(),
    )
    .unwrap();
    let scene = frame(&mut doc);
    let hit = scene.hits.iter().find(|h| h.id == "p").unwrap();
    assert!(hit.edit.as_ref().unwrap().password);
    assert!(hit.label.is_empty());
    assert!(!scene.text.contains('汉'));
    assert!(scene.runs.iter().all(|run| !run.text.contains('汉')));
    assert!(scene.ops.iter().any(|op| matches!(
        op, gpui_html_protocol::DrawOp::PlaceholderText { text, .. } if text == "••"
    )));
}

#[test]
fn nested_thumb_follows_scroll_and_exposes_both_axes() {
    let mut doc=Document::new("<div style='overflow:auto;width:160px;height:80px'><div style='width:400px;height:500px'>Top</div></div>", &Default::default(), &Default::default()).unwrap();
    let before = frame(&mut doc);
    let thumb = before.thumbs.iter().find(|t| t.vertical).unwrap();
    assert_eq!(thumb.offset, 0.);
    assert_eq!(doc.scroll_nested(thumb.node, 40., 50.).unwrap(), (0., 0.));
    let after = frame(&mut doc);
    let updated = after.thumbs.iter().find(|t| t.vertical).unwrap();
    assert_eq!(updated.offset, 50.);
    assert!(updated.rect.y > thumb.rect.y);
    assert_eq!(
        after.thumbs.iter().find(|t| !t.vertical).unwrap().offset,
        40.
    );
}

#[test]
fn hover_active_and_exit_use_author_styles_and_keep_control_identity() {
    use gpui_html_protocol::DrawOp;
    let mut doc=Document::new("<style>button:hover{background:#f00}button:active{background:#0f0}</style><button id=test>Button</button>",&Default::default(),&Default::default()).unwrap();
    let s = frame(&mut doc);
    assert!(s.pointer_styles);
    let key = s.hits.iter().find(|h| h.id == "test").unwrap().node;
    let painted = |s: &SceneSnapshot, expected| {
        s.ops
            .iter()
            .any(|op| matches!(op,DrawOp::FillRect{color,..} if *color==expected))
    };
    doc.pointer_state(Some((key, false)));
    let hover = frame(&mut doc);
    assert!(painted(&hover, 0xff0000ff));
    doc.pointer_state(Some((key, true)));
    let active = frame(&mut doc);
    assert!(painted(&active, 0x00ff00ff));
    assert!(active.hits.iter().any(|h| h.node == key));
    doc.pointer_state(None);
    let end = frame(&mut doc);
    assert!(!painted(&end, 0xff0000ff) && !painted(&end, 0x00ff00ff));
}
