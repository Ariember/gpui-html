use gpui_html_engine::Document;
use gpui_html_protocol::{DrawOp, HtmlTheme, SceneHeader, SceneSnapshot, Viewport};

fn scene(body: &str) -> SceneSnapshot {
    let view = Viewport::default();
    let theme = HtmlTheme::default();
    Document::new(
        &format!("<style>body {{margin:0}}</style>{body}"),
        &view,
        &theme,
    )
    .unwrap()
    .render(SceneHeader::default(), &view, &theme)
    .unwrap()
}

#[test]
fn transformed_hit_uses_local_rect_instead_of_enclosing_box() {
    let s = scene(
        r#"<a href='#x' id="skew" style="display:block; width:80px;height:40px;
        background:red;transform-origin:0 0;transform:skewX(45deg)"></a>"#,
    );
    let target = s.hits.iter().find(|h| h.id == "skew").unwrap();
    assert!((target.rect.width - 120.).abs() < 0.1);
    assert!(target.rect.contains(5., 30.));
    assert!(s.hit(5., 30.).is_none());
    assert_eq!(s.hit(105., 30.).unwrap().id, "skew");
    assert_eq!(s.hit(15., 5.).unwrap().id, "skew");
    assert!(s.hit(100., 5.).is_none());
}

#[test]
fn percentage_3d_translation_and_scale_compose_in_css_order() {
    let s = scene(
        r#"<div style="width:200px;height:80px;transform:translate3d(50%,25%,0)">
        <div id="inner" style="width:40px;height:20px;transform-origin:100% 100%;
            transform:scale3d(2,2,3);background:red"></div>
        </div>"#,
    );
    let t = s.hits.iter().find(|h| h.id == "inner").unwrap();
    assert!(
        (t.rect.x - 60.).abs() < 0.1 && t.rect.y.abs() < 0.1,
        "{t:?}"
    );
    assert_eq!(s.hit(65., 2.).unwrap().id, "inner");
    assert!(s.hit(5., 5.).is_none());
    assert_eq!(
        s.ops
            .iter()
            .filter(|op| matches!(op, DrawOp::PushTransform(_)))
            .count(),
        2
    );
    assert!(s.diagnostics.iter().all(|v| !v.contains("non-planar")));
}

#[test]
fn translated_subtree_survives_untransformed_culling_and_ancestor_clip() {
    let s = scene(
        r#"<div style="width:60px;height:42px;overflow:hidden">
        <div style="height:1300px"></div>
        <div><a id="revealed" style="display:block;width:120px;height:40px;
            transform:translateY(-1300px);background:red">visible</a></div></div>"#,
    );
    assert!(s.runs.iter().any(|r| r.text == "visible"));
    assert!(s.ops.iter().any(|op| matches!(
        op,
        DrawOp::FillRect {
            color: 0xff0000ff,
            ..
        }
    )));
    assert_eq!(s.hit(10., 30.).unwrap().id, "revealed");
    assert!(s.hit(80., 30.).is_none());
}

#[test]
fn rotation_pivot_follows_nested_scroll_and_issues_text_diagnostic() {
    let theme = HtmlTheme::default();
    let view = Viewport::default();
    let mut doc = Document::new(
        r#"<style>body {margin:0}</style>
        <div id="scroller" style="height:100px;width:200px;overflow:auto">
          <div style="height:125px"></div>
          <div id="item" style="margin-left:60px;width:40px;height:20px;transform-origin:0 0;
             transform:rotate(90deg);background:red">Hi</div>
          <div style="height:400px"></div>
        </div>"#,
        &view,
        &theme,
    )
    .unwrap();
    let render = |doc: &mut Document| doc.render(SceneHeader::default(), &view, &theme).unwrap();
    let initial = render(&mut doc);
    assert!(!initial.hits.iter().any(|h| h.id == "item"));
    let key = initial
        .hits
        .iter()
        .find(|h| h.id == "scroller")
        .unwrap()
        .node;
    doc.scroll_nested(key, 0., 100.).unwrap();
    let moved = render(&mut doc);
    assert!(
        moved
            .diagnostics
            .iter()
            .any(|v| v.contains("rotated/skewed text"))
    );
    let t = moved.hits.iter().find(|h| h.id == "item").unwrap();
    assert!(
        (t.rect.y - 25.).abs() < 0.1 && (t.rect.x - 40.).abs() < 0.1,
        "{t:?}"
    );
    assert_eq!(moved.hit(45., 60.).unwrap().id, "item");
    assert_ne!(moved.hit(90., 27.).unwrap().id, "item");
    let [a, b, c, d, e, f] = moved
        .ops
        .iter()
        .find_map(|op| match op {
            DrawOp::PushTransform(m) => Some(*m),
            _ => None,
        })
        .unwrap();
    assert!((a * 60. + c * 25. + e - 60.).abs() < 0.1);
    assert!((b * 60. + d * 25. + f - 25.).abs() < 0.1);
}

#[test]
fn singular_transform_is_not_clickable_and_non_planar_is_diagnosed() {
    let s = scene(
        r#"<div id="flat" style="width:40px;height:30px;transform:scale(0);background:red">
       <button>gone</button></div>
       <div style="width:40px;height:30px;transform:rotateX(35deg)">fallback</div>"#,
    );
    assert!(!s.hits.iter().any(|h| h.id == "flat"));
    assert!(s.hit(1., 1.).is_none());
    assert!(s.diagnostics.iter().any(|v| v.contains("non-planar")));
    assert!(!s.ops.iter().any(|op| matches!(
        op,
        DrawOp::FillRect {
            color: 0xff0000ff,
            ..
        }
    )));
}
