use gpui_html_engine::Document;
use gpui_html_protocol::{DrawOp, HtmlTheme, Rect, SceneHeader, SceneSnapshot, Viewport};

fn scene(html: &str) -> SceneSnapshot {
    let theme = HtmlTheme::default();
    let view = Viewport::default();
    Document::new(
        &format!("<style>body{{margin:0;font-size:16px;line-height:32px}}</style>{html}"),
        &view,
        &theme,
    )
    .unwrap()
    .render(SceneHeader::default(), &view, &theme)
    .unwrap()
}

fn text(s: &SceneSnapshot, label: &str) -> Rect {
    s.runs.iter().find(|r| r.text == label).unwrap().rect
}

fn boxes(s: &SceneSnapshot, color: u32) -> Vec<Rect> {
    s.ops
        .iter()
        .filter_map(|op| match op {
            DrawOp::FillRect { rect, color: c, .. } if *c == color => Some(*rect),
            _ => None,
        })
        .collect()
}

fn near(a: f32, b: f32) {
    assert!((a - b).abs() < 0.1, "{a} != {b}");
}

#[test]
fn link_padding_moves_neighbors_and_maps_clicks_without_inserting_copy_text() {
    let s = scene(
        r#"abc<a id="pad" href='#x' style="padding:0 23px 0 17px; border:2px solid blue;background:red">tag</a>xyz"#,
    );
    let (a, b, c) = (text(&s, "abc"), text(&s, "tag"), text(&s, "xyz"));
    let fill = boxes(&s, 0xff0000ff)[0];
    near(fill.x, a.x + a.width);
    near(b.x - fill.x, 19.);
    near(fill.x + fill.width - b.x - b.width, 25.);
    near(c.x, fill.x + fill.width);
    assert_eq!(
        s.hit(fill.x + 1., fill.y + fill.height / 2.).unwrap().id,
        "pad"
    );
    assert_eq!(
        s.hit(c.x - 1., fill.y + fill.height / 2.).unwrap().id,
        "pad"
    );
    assert_eq!(s.text.as_ref(), "abctagxyz");
}

#[test]
fn nested_percent_padding_uses_containing_width_and_does_not_double_count_inline_blocks() {
    let s = scene(
        r#"<div style="width:400px">A<span style="padding:0 5%;background:red"><b style="padding:0 12px;background:blue">B</b></span><span id="chip" style="display:inline-block;padding:0 14px;background:lime">C</span>D</div>"#,
    );
    let (a, b, c, d) = (text(&s, "A"), text(&s, "B"), text(&s, "C"), text(&s, "D"));
    let (red, blue, green) = (
        boxes(&s, 0xff0000ff)[0],
        boxes(&s, 0x0000ffff)[0],
        boxes(&s, 0x00ff00ff)[0],
    );
    near(red.x, a.x + a.width);
    near(blue.x, red.x + 20.);
    near(b.x, blue.x + 12.);
    near(blue.width, b.width + 24.);
    near(red.width, blue.width + 40.);
    near(green.x, red.x + red.width);
    near(
        green.x,
        s.hits.iter().find(|h| h.id == "chip").unwrap().rect.x,
    );
    near(c.x, green.x + 14.);
    // Blitz ceilings the intrinsic inline-block content width in compute_inline_layout.
    near(green.width, c.width.ceil() + 28.);
    near(d.x, green.x + green.width);
}

#[test]
fn explicit_lines_open_and_close_once_and_transparent_padding_still_advances() {
    let s = scene(
        r#"<div style="width:300px"><span style="padding:0 17px;background:red">One<br>Two<br>Three</span><em style="padding:0 18px">Four</em>Five</div>"#,
    );
    let fill = boxes(&s, 0xff0000ff);
    assert_eq!(fill.len(), 3);
    let one = text(&s, "One");
    let two = text(&s, "Two");
    let three = text(&s, "Three");
    let four = text(&s, "Four");
    let five = text(&s, "Five");
    near(one.x, 17.);
    near(two.x, 0.);
    near(three.x, 0.);
    near(fill[0].width, one.width + 17.);
    near(fill[1].width, two.width);
    near(fill[2].width, three.width + 17.);
    near(four.x, three.width + 17. + 18.);
    near(five.x, four.x + four.width + 18.);
}

#[test]
fn right_alignment_keeps_full_padded_line_in_the_paragraph() {
    let s = scene(
        r#"<div style="text-align:right;width:300px"><span style="padding:0 30px;background:red">tag</span></div>"#,
    );
    let fill = boxes(&s, 0xff0000ff)[0];
    near(fill.x + fill.width, 300.);
    near(fill.width, text(&s, "tag").width + 60.);
}
