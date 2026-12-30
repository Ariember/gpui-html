use gpui_html_engine::Document;
use gpui_html_protocol::{DrawOp, HtmlTheme, SceneHeader, SceneSnapshot, Viewport};

fn viewport() -> Viewport {
    Viewport {
        width: 400.,
        height: 200.,
        ..Viewport::default()
    }
}

fn assert_bar(scene: &SceneSnapshot, x: f32, y: f32) {
    let rect = scene
        .ops
        .iter()
        .find_map(|op| match op {
            DrawOp::FillRect {
                rect,
                color: 0x123456ff,
                ..
            } => Some(*rect),
            _ => None,
        })
        .expect("sticky background");
    assert!(
        (rect.x - x).abs() < 0.1 && (rect.y - y).abs() < 0.1,
        "{rect:?} vs {x}, {y}"
    );
    let text = scene.runs.iter().find(|r| r.text == "Sticky").unwrap();
    // Font ascent and leading may extend above the CSS line box.
    assert!(
        (text.rect.x - x).abs() < 0.1 && (y..y + rect.height).contains(&text.baseline),
        "{text:?}"
    );
    let glyph = scene.hit(x + 1., y + 1.).expect("sticky text hit");
    assert_eq!(glyph.id, "bar");
    let hit = scene.hit(x + 60., y + 30.).expect("sticky box hit");
    assert_eq!(hit.id, "bar");
    assert!(
        (hit.rect.x - x).abs() < 0.1 && (hit.rect.y - y).abs() < 0.1,
        "{hit:?}"
    );
}

#[test]
fn sticky_insets_are_thresholds_and_stop_at_the_containing_block() {
    let html = r#"<style>
        body { margin:0; height:1200px; width:1200px }
        section { padding:20px 30px; height:500px; width:600px }
        #bar { position:sticky; top:8px; left:12px; width:100px; height:40px; background:#123456 }
    </style><section><div id="bar">Sticky</div></section>"#;
    let theme = HtmlTheme::default();
    let mut view = viewport();
    let mut doc = Document::new(html, &view, &theme).unwrap();
    for (scroll_x, scroll_y, x, y) in [
        (0., 0., 30., 20.),
        (5., 5., 30., 20.),
        (100., 150., 112., 158.),
        (525., 475., 530., 480.),
    ] {
        view.scroll_x = scroll_x;
        view.scroll_y = scroll_y;
        assert_bar(
            &doc.render(SceneHeader::default(), &view, &theme).unwrap(),
            x,
            y,
        );
    }
    assert_eq!(doc.anchor("bar"), Some(20.));
}

#[test]
fn sticky_end_insets_release_at_the_original_position() {
    let html = r#"<style>
        body { margin:0; width:1000px; height:1000px; display:flex;
               justify-content:center; align-items:center }
        #bar { position:sticky; bottom:10px; right:15px;
               width:100px; height:40px; background:#123456 }
    </style><div id="bar">Sticky</div>"#;
    let theme = HtmlTheme::default();
    let mut view = viewport();
    let mut doc = Document::new(html, &view, &theme).unwrap();
    assert_bar(
        &doc.render(SceneHeader::default(), &view, &theme).unwrap(),
        285.,
        150.,
    );
    view.scroll_x = 200.;
    view.scroll_y = 400.;
    assert_bar(
        &doc.render(SceneHeader::default(), &view, &theme).unwrap(),
        450.,
        480.,
    );
}

#[test]
fn sticky_percentage_uses_the_scrollport_instead_of_parent_height() {
    let html = r#"<style>
        body { margin:0 }
        section { padding-top:40px; height:800px }
        #bar { position:sticky; top:10%; height:40px; background:#123456 }
    </style><section><div id="bar">Sticky</div></section>"#;
    let theme = HtmlTheme::default();
    let mut view = viewport();
    let mut doc = Document::new(html, &view, &theme).unwrap();
    assert_bar(
        &doc.render(SceneHeader::default(), &view, &theme).unwrap(),
        0.,
        40.,
    );
    view.scroll_y = 100.;
    assert_bar(
        &doc.render(SceneHeader::default(), &view, &theme).unwrap(),
        0.,
        120.,
    );
}

#[test]
fn inner_scrollport_moves_sticky_content_relative_to_its_own_edge() {
    let html = r#"<style>
        body { margin:0; padding-top:50px }
        section { overflow:auto; height:100px; border:2px solid }
        article { padding-top:30px; height:600px }
        #bar { position:sticky; top:10%; height:40px; background:#123456 }
    </style><section id="scroll"><article><div id="bar">Sticky</div></article></section>"#;
    let theme = HtmlTheme::default();
    let view = viewport();
    let mut doc = Document::new(html, &view, &theme).unwrap();
    let initial = doc.render(SceneHeader::default(), &view, &theme).unwrap();
    assert_bar(&initial, 2., 82.);
    let scroller = initial.hits.iter().find(|h| h.id == "scroll").unwrap();
    assert_eq!(
        doc.scroll_nested(scroller.node, 0., 150.).unwrap(),
        (0., 0.)
    );
    assert_bar(
        &doc.render(SceneHeader::default(), &view, &theme).unwrap(),
        2.,
        62.,
    );
}
