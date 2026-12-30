use base64::{Engine, engine::general_purpose::STANDARD};
use gpui_html_engine::{Document, RecordingBackend};
use gpui_html_protocol::{DrawOp, HtmlTheme, PathCmd, SceneHeader, SceneSnapshot, Viewport};
use resvg::tiny_skia;

fn render_html(html: &str) -> SceneSnapshot {
    let view = Viewport {
        width: 800.0,
        height: 600.0,
        ..Default::default()
    };
    let theme = HtmlTheme::default();
    let scene = Document::new(html, &view, &theme)
        .unwrap()
        .render(SceneHeader::default(), &view, &theme)
        .unwrap();
    assert_eq!(
        RecordingBackend::validate(&scene).unwrap(),
        scene.estimated_bytes
    );
    assert!(
        !scene
            .diagnostics
            .iter()
            .any(|d| d.contains("UnsupportedPaint")),
        "unexpected UnsupportedPaint: {:?}",
        scene.diagnostics
    );
    scene
}

fn decode_first_gradient_png(scene: &SceneSnapshot) -> (tiny_skia::Pixmap, [f32; 4], f32) {
    let (src, radii, opacity) = scene
        .ops
        .iter()
        .find_map(|op| match op {
            DrawOp::Image {
                src,
                radii,
                opacity,
                ..
            } => Some((
                src.strip_prefix("data:image/png;base64,")?,
                *radii,
                *opacity,
            )),
            _ => None,
        })
        .unwrap_or_else(|| panic!("expected gradient DrawOp::Image, ops={:?}", scene.ops));
    let png = STANDARD.decode(src).unwrap();
    let pixmap = tiny_skia::Pixmap::decode_png(&png).unwrap();
    (pixmap, radii, opacity)
}

fn sample_pixel(pixmap: &tiny_skia::Pixmap, rect_w: f32, rect_h: f32, x: f32, y: f32) -> [u8; 4] {
    let px = ((x / rect_w) * pixmap.width() as f32)
        .floor()
        .clamp(0.0, (pixmap.width() - 1) as f32) as u32;
    let py = ((y / rect_h) * pixmap.height() as f32)
        .floor()
        .clamp(0.0, (pixmap.height() - 1) as f32) as u32;
    let c = pixmap.pixel(px, py).unwrap().demultiply();
    [c.red(), c.green(), c.blue(), c.alpha()]
}

#[test]
fn elliptical_radial_gradient_renders_true_ellipse_not_capsule_and_preserves_alpha() {
    // Hard-edged ellipse: rx = 90px, ry = 30px centered at (100, 40) inside 200x80 box.
    // A capsule of 180x60 (corner radius 30) includes (155, 14) because |dx|=55 <= 60 and |dy|=26 < 30,
    // whereas the true ellipse satisfies (55/90)^2 + (26/30)^2 = 1.125 > 1.0 (strictly outside!).
    let scene = render_html(
        r#"<body style="margin:0">
        <div style="width:200px;height:80px;border-radius:12px;opacity:0.5;
            background:radial-gradient(ellipse 90px 30px at 50% 50%, #ff0000 0% 99%, #0000ff 100%)"></div>
        </body>"#,
    );
    let image_count = scene
        .ops
        .iter()
        .filter(|op| matches!(op, DrawOp::Image { .. }))
        .count();
    assert_eq!(image_count, 1);

    let (pixmap, radii, opacity) = decode_first_gradient_png(&scene);
    assert_eq!(radii, [12.0; 4]);
    assert!((opacity - 0.5).abs() < 1e-3);
    assert!(pixmap.width() <= 192 && pixmap.height() <= 192);

    // Center, major-axis interior, and minor-axis interior are red.
    let center = sample_pixel(&pixmap, 200.0, 80.0, 100.0, 40.0);
    let major = sample_pixel(&pixmap, 200.0, 80.0, 180.0, 40.0);
    let minor = sample_pixel(&pixmap, 200.0, 80.0, 100.0, 16.0);
    for p in [center, major, minor] {
        assert!(
            p[0] > 240 && p[2] < 15 && p[3] == 255,
            "expected red, got {p:?}"
        );
    }
    // Point inside old pill/capsule but outside true ellipse MUST be blue.
    let outside_ellipse = sample_pixel(&pixmap, 200.0, 80.0, 155.0, 14.0);
    assert!(
        outside_ellipse[2] > 240 && outside_ellipse[0] < 15,
        "capsule regression: point (155, 14) outside true ellipse must be blue, got {outside_ellipse:?}"
    );

    // Premultiplied interpolation to transparent must stay bright red, not muddy dark red.
    let fade = render_html(
        r#"<body style="margin:0">
        <div style="width:120px;height:120px;
            background:radial-gradient(circle 60px at 50% 50%, #ff0000 0%, transparent 100%)"></div>
        </body>"#,
    );
    let (fade_px, _, _) = decode_first_gradient_png(&fade);
    let mid = sample_pixel(&fade_px, 120.0, 120.0, 90.0, 60.0);
    assert!(
        mid[0] > 220 && mid[1] < 15 && mid[2] < 15 && (110..=145).contains(&mid[3]),
        "premultiplied red->transparent midpoint should keep pure red RGB, got {mid:?}"
    );
}

#[test]
fn repeating_radial_and_conic_gradients_match_css_geometry() {
    let radial = render_html(
        r#"<body style="margin:0">
        <div style="width:120px;height:120px;
            background:repeating-radial-gradient(circle at 50% 50%, #ff0000 0px 10px, #0000ff 10px 20px)"></div>
        </body>"#,
    );
    let (rpx, _, _) = decode_first_gradient_png(&radial);
    for (r, expect_red) in [(5.0, true), (15.0, false), (25.0, true), (35.0, false)] {
        let p = sample_pixel(&rpx, 120.0, 120.0, 60.0 + r, 60.0);
        if expect_red {
            assert!(p[0] > 220 && p[2] < 35, "r={r} expected red, got {p:?}");
        } else {
            assert!(p[2] > 220 && p[0] < 35, "r={r} expected blue, got {p:?}");
        }
    }

    // Conic gradient starting at 90deg (3 o'clock), sweeping clockwise through 4 quadrants.
    let conic = render_html(
        r#"<body style="margin:0">
        <div style="width:120px;height:120px;border-radius:60px;
            background:conic-gradient(from 90deg at 50% 50%,
                #ff0000 0deg 90deg,
                #00ff00 90deg 180deg,
                #0000ff 180deg 270deg,
                #ffff00 270deg 360deg)"></div>
        </body>"#,
    );
    let (cpx, radii, _) = decode_first_gradient_png(&conic);
    assert_eq!(radii, [60.0; 4]);
    let br = sample_pixel(&cpx, 120.0, 120.0, 90.0, 90.0); // 135deg -> red
    let bl = sample_pixel(&cpx, 120.0, 120.0, 30.0, 90.0); // 225deg -> green
    let tl = sample_pixel(&cpx, 120.0, 120.0, 30.0, 30.0); // 315deg -> blue
    let tr = sample_pixel(&cpx, 120.0, 120.0, 90.0, 30.0); //  45deg -> yellow
    assert!(br[0] > 230 && br[1] < 20 && br[2] < 20, "br={br:?}");
    assert!(bl[1] > 230 && bl[0] < 20 && bl[2] < 20, "bl={bl:?}");
    assert!(tl[2] > 230 && tl[0] < 20 && tl[1] < 20, "tl={tl:?}");
    assert!(tr[0] > 230 && tr[1] > 230 && tr[2] < 20, "tr={tr:?}");

    // Repeating conic gradient alternates 30deg wedges.
    let rep_conic = render_html(
        r#"<body style="margin:0">
        <div style="width:120px;height:120px;
            background:repeating-conic-gradient(#ff0000 0deg 30deg, #0000ff 30deg 60deg)"></div>
        </body>"#,
    );
    let (rcpx, _, _) = decode_first_gradient_png(&rep_conic);
    for (deg, expect_red) in [
        (15.0_f32, true),
        (45.0, false),
        (75.0, true),
        (105.0, false),
    ] {
        let rad = deg.to_radians();
        let x = 60.0 + 40.0 * rad.sin();
        let y = 60.0 - 40.0 * rad.cos();
        let p = sample_pixel(&rcpx, 120.0, 120.0, x, y);
        if expect_red {
            assert!(p[0] > 220 && p[2] < 35, "deg={deg} expected red, got {p:?}");
        } else {
            assert!(
                p[2] > 220 && p[0] < 35,
                "deg={deg} expected blue, got {p:?}"
            );
        }
    }
}

#[test]
fn linear_gradient_honors_color_hints_out_of_range_stops_and_bounds_repeats() {
    // 1. Out-of-range stops (-50% to 150%) must preserve interpolated colors at 0% and 100%.
    let sliced = render_html(
        r#"<body style="margin:0">
        <div style="width:200px;height:40px;
            background:linear-gradient(90deg, #ff0000 -50%, #0000ff 150%)"></div>
        </body>"#,
    );
    let stops = sliced
        .ops
        .iter()
        .find_map(|op| match op {
            DrawOp::LinearGradient { stops, .. } => Some(stops.as_slice()),
            _ => None,
        })
        .expect("linear gradient op");
    assert_eq!(stops.len(), 2);
    let [r0, _, b0, _] = stops[0].1.to_be_bytes();
    let [r1, _, b1, _] = stops[1].1.to_be_bytes();
    assert!(
        (185..=200).contains(&r0) && (55..=72).contains(&b0),
        "start={:?}",
        stops[0]
    );
    assert!(
        (55..=72).contains(&r1) && (185..=200).contains(&b1),
        "end={:?}",
        stops[1]
    );

    // 2. Color interpolation hint at 20% shifts the 50/50 midpoint left of center.
    let hinted = render_html(
        r#"<body style="margin:0">
        <div style="width:200px;height:40px;
            background:linear-gradient(90deg, #ff0000, 20%, #0000ff)"></div>
        </body>"#,
    );
    let hstops = hinted
        .ops
        .iter()
        .find_map(|op| match op {
            DrawOp::LinearGradient { stops, .. } => Some(stops.as_slice()),
            _ => None,
        })
        .expect("hinted linear gradient op");
    assert!(hstops.len() > 2, "hint should bake curve stops: {hstops:?}");
    let at_20 = hstops
        .iter()
        .find(|&&(p, _)| (p - 0.2).abs() < 0.02)
        .expect("stop near 20%");
    let [hr, _, hb, _] = at_20.1.to_be_bytes();
    assert!(
        (115..=140).contains(&hr) && (115..=140).contains(&hb),
        "20% hint should reach ~50% blend at t=0.2, got {at_20:?}"
    );

    // 3. Repeating linear gradient with non-zero start offset stays monotonic and sliced at [0, 1].
    let offset_rep = render_html(
        r#"<body style="margin:0">
        <div style="width:200px;height:40px;
            background:repeating-linear-gradient(90deg, #ff0000 10%, #0000ff 40%)"></div>
        </body>"#,
    );
    let ostops = offset_rep
        .ops
        .iter()
        .find_map(|op| match op {
            DrawOp::LinearGradient { stops, .. } => Some(stops.as_slice()),
            _ => None,
        })
        .expect("offset repeating linear gradient");
    assert!(
        ostops.windows(2).all(|w| w[0].0 <= w[1].0 + 1e-5),
        "non-monotonic stops: {ostops:?}"
    );
    assert!(ostops.first().unwrap().0 <= 1e-4 && ostops.last().unwrap().0 >= 1.0 - 1e-4);
    let [or0, _, ob0, _] = ostops[0].1.to_be_bytes();
    assert!(
        (75..=95).contains(&or0) && (160..=180).contains(&ob0),
        "t=0 should sample 2/3 across wrapped [-20%, 10%] period, got {:?}",
        ostops[0]
    );

    // 4. Dense repeating linear gradient stays strictly capped and emits ResourceLimit.
    let dense = render_html(
        r#"<body style="margin:0">
        <div style="width:400px;height:400px;
            background:repeating-linear-gradient(45deg, #ff0000 0px 2px, #0000ff 2px 4px)"></div>
        </body>"#,
    );
    let dstops = dense
        .ops
        .iter()
        .find_map(|op| match op {
            DrawOp::LinearGradient { stops, .. } => Some(stops.as_slice()),
            _ => None,
        })
        .expect("bounded repeating linear gradient");
    assert!(dstops.len() <= 64, "stop explosion: {}", dstops.len());
    assert!(
        dense
            .diagnostics
            .iter()
            .any(|d| d == "ResourceLimit: CSS gradient"),
        "expected ResourceLimit diagnostic: {:?}",
        dense.diagnostics
    );
}

#[test]
fn gradient_flood_respects_per_frame_budget_and_deduplicates_identical_textures() {
    // 50 unique radial + conic gradients must hit the per-frame texture cap cleanly,
    // use true cubic-Bezier ellipse paths in fallback, and keep scene bytes bounded.
    let mut cards = String::from(r#"<body style="margin:0;display:flex;flex-wrap:wrap">"#);
    for i in 0..50u8 {
        let r = 40 + i.wrapping_mul(4);
        let g = 220u8.saturating_sub(i.wrapping_mul(3));
        if i % 2 == 0 {
            cards.push_str(&format!(
                r#"<div style="width:70px;height:40px;background:radial-gradient(ellipse, rgb({r},{g},200), #112233)"></div>"#
            ));
        } else {
            cards.push_str(&format!(
                r#"<div style="width:70px;height:40px;background:conic-gradient(from {deg}deg, rgb({r},{g},200), #112233)"></div>"#,
                deg = u32::from(i) * 5
            ));
        }
    }
    cards.push_str("</body>");
    let flooded = render_html(&cards);
    let images = flooded
        .ops
        .iter()
        .filter(|op| matches!(op, DrawOp::Image { .. }))
        .count();
    assert!(
        images <= 32,
        "unique gradient texture cap exceeded: {images}"
    );
    assert!(
        flooded.estimated_bytes < 1_500_000,
        "scene bytes exploded: {}",
        flooded.estimated_bytes
    );
    assert!(
        flooded.ops.len() < 300,
        "scene op explosion: {}",
        flooded.ops.len()
    );
    assert_eq!(
        flooded
            .diagnostics
            .iter()
            .filter(|d| d.as_str() == "ResourceLimit: CSS gradient")
            .count(),
        1,
        "ResourceLimit diagnostic should be emitted once: {:?}",
        flooded.diagnostics
    );
    assert!(
        flooded.ops.iter().any(|op| matches!(
            op,
            DrawOp::Path { commands, .. }
                if commands.iter().any(|cmd| matches!(cmd, PathCmd::CubicTo(..)))
        )),
        "over-budget radial fallback should use true cubic-Bezier ellipses"
    );

    // 20 identical radial gradients reuse one cached texture without hitting texture count cap.
    let repeated = format!(
        r#"<body style="margin:0;display:flex;flex-wrap:wrap">{}</body>"#,
        r#"<div style="width:60px;height:40px;background:radial-gradient(ellipse, #ff0000, #0000ff)"></div>"#
            .repeat(20)
    );
    let dedup = render_html(&repeated);
    let srcs: Vec<&str> = dedup
        .ops
        .iter()
        .filter_map(|op| match op {
            DrawOp::Image { src, .. } => Some(src.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(srcs.len(), 20);
    assert!(srcs.iter().all(|&s| s == srcs[0]));
    assert!(
        !dedup
            .diagnostics
            .iter()
            .any(|d| d == "ResourceLimit: CSS gradient"),
        "identical gradients should share cache without hitting cap: {:?}",
        dedup.diagnostics
    );
}

#[test]
fn restricted_css_effects_emit_specific_deduplicated_diagnostics() {
    let cases = [
        (
            r#"<div style="width:80px;height:40px;filter:blur(4px);background:#123456"></div>"#,
            "NeedsBrowser: CSS filter",
        ),
        (
            r#"<div style="width:80px;height:40px;backdrop-filter:blur(6px);background:rgba(255,255,255,0.5)"></div>"#,
            "NeedsBrowser: CSS backdrop-filter",
        ),
        (
            r#"<div style="width:80px;height:40px;mix-blend-mode:multiply;background:#ff0000"></div>"#,
            "NeedsBrowser: CSS mix-blend-mode",
        ),
        (
            r#"<div style="width:80px;height:40px;clip-path:circle(40%);background:#00ff00"></div>"#,
            "NeedsBrowser: CSS clip-path",
        ),
        (
            r#"<div style="position:absolute;width:80px;height:40px;clip:rect(0px,40px,40px,0px);background:#0000ff"></div>"#,
            "NeedsBrowser: CSS clip",
        ),
        (
            r#"<div style="width:80px;height:40px;mask-image:linear-gradient(#000, transparent);background:#ff00ff"></div>"#,
            "NeedsBrowser: CSS mask-image",
        ),
        (
            r#"<div style="opacity:0.5;background:#eef2f6"><p>Layered group</p></div>"#,
            "NeedsBrowser: CSS opacity group isolation",
        ),
        (
            r#"<p style="text-shadow:1px 2px 4px rgba(0,0,0,0.4)">Blurred shadow</p>"#,
            "NeedsBrowser: CSS text-shadow blur",
        ),
        (
            r#"<p>Inline <span style="filter:grayscale(1)">effect</span></p>"#,
            "NeedsBrowser: CSS filter",
        ),
        (
            r#"<div style="width:80px;height:40px;background:linear-gradient(oklch(0.65 0.25 30), oklch(0.55 0.22 260))"></div>"#,
            "NeedsBrowser: CSS gradient color-interpolation",
        ),
    ];

    for (snippet, expected) in cases {
        // Repeat the element multiple times to confirm diagnostics stay deduplicated.
        let html = format!(r#"<body style="margin:0">{snippet}{snippet}{snippet}</body>"#);
        let scene = render_html(&html);
        let count = scene
            .diagnostics
            .iter()
            .filter(|d| d.as_str() == expected)
            .count();
        assert_eq!(
            count, 1,
            "snippet `{snippet}` expected `{expected}` once, got {:?}",
            scene.diagnostics
        );
    }

    // Simple leaf opacity, crisp zero-blur text-shadow, and plain boxes emit no effect diagnostics.
    let clean = render_html(
        r#"<body style="margin:0">
        <div style="width:80px;height:40px;opacity:0.5;background:#123456"></div>
        <p style="text-shadow:1px 1px 0px rgba(0,0,0,0.4)">Crisp shadow</p>
        </body>"#,
    );
    assert!(
        clean.diagnostics.is_empty(),
        "unexpected diagnostics on clean elements: {:?}",
        clean.diagnostics
    );
}
