use gpui_html_engine::{Document, RecordingBackend};
use gpui_html_protocol::{DrawOp, HtmlError, HtmlTheme, SceneHeader, SceneSnapshot, Viewport};

fn render(body: &str) -> SceneSnapshot {
    let view = Viewport::default();
    let theme = HtmlTheme::default();
    Document::new(
        &format!("<style>body{{margin:0}}</style>{body}"),
        &view,
        &theme,
    )
    .unwrap()
    .render(SceneHeader::default(), &view, &theme)
    .unwrap()
}

#[test]
fn offset_links_and_images_are_clipped_by_the_ancestor_without_covering_its_background() {
    let s = render(
        r#"<div id="box" style="width:120px;height:80px;overflow:hidden;border-radius:32px;background:linear-gradient(red,blue)">
        <a href='#x' id="child" style="display:block;margin:3px 5px;width:95px;height:70px;background:lime">
          <img width=90 height=66 src="tile.png" style="display:block">
        </a></div>"#,
    );
    let idx = s
        .ops
        .iter()
        .position(|op| matches!(op,DrawOp::PushRoundedClip(c) if c.radii==[32.;4]))
        .unwrap();
    assert!(
        s.ops[..idx]
            .iter()
            .any(|op| matches!(op, DrawOp::LinearGradient { .. }))
    );
    assert!(s.ops[idx + 1..].iter().any(|op| matches!(
        op,
        DrawOp::FillRect {
            color: 0x00ff00ff,
            ..
        }
    )));
    assert!(
        s.ops[idx + 1..]
            .iter()
            .any(|op| matches!(op,DrawOp::Image{src,..} if src=="tile.png"))
    );
    let anchor = s.hits.iter().find(|h| h.id == "child").unwrap();
    assert!(anchor.rect.contains(6., 5.));
    assert!(!anchor.contains(6., 5.));
    assert!(s.hit(6., 5.).is_none());
    assert!(anchor.contains(32., 5.));
    assert!(s.hit(32., 5.).is_some());
    assert_eq!(s.estimated_bytes, RecordingBackend::validate(&s).unwrap());
}

#[test]
fn nested_clips_keep_both_corner_centres_and_account_for_border_insets() {
    let mut s = render(
        r#"<div style="overflow:hidden;width:120px;height:80px;border:4px solid red;border-radius:34px 0 0 0">
        <div style="overflow:hidden;width:110px;height:70px;border-radius:0 24px 0 0">
        <a id="link" href='#x' style="display:block;width:110px;height:70px;background:green"></a></div></div>"#,
    );
    let h = s.hits.iter().find(|h| h.id == "link").unwrap();
    assert_eq!(h.rounded_clips.len(), 2);
    assert!(
        h.rounded_clips
            .iter()
            .any(|c| c.radii == [30., 0., 0., 0.] && c.rect.x == 4.)
    );
    assert!(!h.contains(5., 5.));
    assert!(!h.contains(112., 5.));
    assert!(h.contains(40., 5.));
    s.hits
        .iter_mut()
        .find(|h| h.id == "link")
        .unwrap()
        .rounded_clips[0]
        .radii[1] = f32::NAN;
    assert_eq!(
        RecordingBackend::validate(&s),
        Err(HtmlError::UnsupportedPaint)
    );
}
