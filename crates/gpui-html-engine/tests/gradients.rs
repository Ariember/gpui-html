use base64::{Engine, engine::general_purpose::STANDARD};
use gpui_html_engine::{Document, RecordingBackend};
use gpui_html_protocol::{DrawOp, HtmlTheme, SceneHeader, SceneSnapshot, Viewport};
use resvg::tiny_skia;

fn render_with_scale(html: &str, scale: f32) -> SceneSnapshot {
    let view = Viewport {
        width: 1200.0,
        height: 800.0,
        scale,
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
    scene
}

fn decode_gradient_images(scene: &SceneSnapshot) -> Vec<(tiny_skia::Pixmap, [f32; 4], f32)> {
    scene
        .ops
        .iter()
        .filter_map(|op| match op {
            DrawOp::Image {
                src,
                radii,
                opacity,
                ..
            } => {
                let b64 = src.strip_prefix("data:image/png;base64,")?;
                let png = STANDARD.decode(b64).ok()?;
                let pixmap = tiny_skia::Pixmap::decode_png(&png).ok()?;
                Some((pixmap, *radii, *opacity))
            }
            _ => None,
        })
        .collect()
}

fn sample_bilinear(pixmap: &tiny_skia::Pixmap, u: f32, v: f32) -> [f32; 4] {
    let w = pixmap.width() as f32;
    let h = pixmap.height() as f32;
    let fx = (u * w - 0.5).clamp(0.0, w - 1.0);
    let fy = (v * h - 0.5).clamp(0.0, h - 1.0);
    let x0 = fx.floor() as u32;
    let y0 = fy.floor() as u32;
    let x1 = (x0 + 1).min(pixmap.width() - 1);
    let y1 = (y0 + 1).min(pixmap.height() - 1);
    let wx = fx - x0 as f32;
    let wy = fy - y0 as f32;
    let at = |x, y| {
        let c = pixmap.pixel(x, y).unwrap().demultiply();
        [
            c.red() as f32,
            c.green() as f32,
            c.blue() as f32,
            c.alpha() as f32,
        ]
    };
    let c00 = at(x0, y0);
    let c10 = at(x1, y0);
    let c01 = at(x0, y1);
    let c11 = at(x1, y1);
    let mut out = [0.0; 4];
    for i in 0..4 {
        let top = c00[i] * (1.0 - wx) + c10[i] * wx;
        let bot = c01[i] * (1.0 - wx) + c11[i] * wx;
        out[i] = top * (1.0 - wy) + bot * wy;
    }
    out
}

#[test]
fn css1_gradients_preserve_aspect_budget_conic_apex_fidelity_and_linear_stops() {
    let html = r#"<!doctype html><meta charset="utf-8"><style>
      body { margin: 0; display: flex; gap: 32px; }
      .tile { width: 320px; height: 140px; border-radius: 24px; }
      .ellipse { background: radial-gradient(ellipse 160px 70px at center, #055, #7dc, #fff); }
      .linear { background: linear-gradient(31deg, #125 0%, #379 30%, #6ed 78%, #ffe 100%); }
      .conic { background: conic-gradient(from 45deg, #154, #fdc, #38a, #154); }
    </style><body>
      <div class="tile ellipse"></div>
      <div class="tile linear"></div>
      <div class="tile conic"></div>
    </body>"#;

    let scene = render_with_scale(html, 1.25);
    assert!(scene.diagnostics.is_empty(), "{:?}", scene.diagnostics);

    // 1. Linear gradient keeps exact 31deg angle and exact 4 stops.
    let (angle, stops) = scene
        .ops
        .iter()
        .find_map(|op| match op {
            DrawOp::LinearGradient { angle, stops, .. } => Some((*angle, stops.as_slice())),
            _ => None,
        })
        .expect("linear gradient draw op");
    assert!((angle - 31.0).abs() < 1e-3, "angle={angle}");
    assert_eq!(stops.len(), 4);
    assert!((stops[0].0 - 0.0).abs() < 1e-4 && stops[0].1 == 0x112255ff);
    assert!((stops[1].0 - 0.30).abs() < 1e-4 && stops[1].1 == 0x337799ff);
    assert!((stops[2].0 - 0.78).abs() < 1e-4 && stops[2].1 == 0x66eeddff);
    assert!((stops[3].0 - 1.0).abs() < 1e-4 && stops[3].1 == 0xffffeeff);

    // 2. Radial & conic textures use full 192px major-axis budget (192x128 = 24,576px,
    //    both even) instead of over-crushing X to 165x148.
    let imgs = decode_gradient_images(&scene);
    assert_eq!(imgs.len(), 2);
    for (px, radii, opacity) in &imgs {
        assert_eq!((px.width(), px.height()), (192, 128));
        assert!((px.width() as usize) * (px.height() as usize) <= 24_576);
        assert_eq!(*radii, [24.0; 4]);
        assert!((*opacity - 1.0).abs() < 1e-4);
    }

    // 3. Conic near-apex ring r in [5, 10) physical px stays sharp along the #fdc peak ray.
    let conic = &imgs[1].0;
    let c0 = [17.0_f32, 85.0, 68.0];
    let c1 = [255.0_f32, 221.0, 204.0];
    let c2 = [51.0_f32, 136.0, 170.0];
    let mut max_err = 0.0_f32;
    for py in 77..98 {
        for px in 190..211 {
            let dx = (px as f32 + 0.5) - 200.0;
            let dy = (py as f32 + 0.5) - 87.5;
            let r = dx.hypot(dy);
            if !(5.0..10.0).contains(&r) {
                continue;
            }
            let got = sample_bilinear(conic, (px as f32 + 0.5) / 400.0, (py as f32 + 0.5) / 175.0);
            let turn = (dx.atan2(-dy).to_degrees() - 45.0).rem_euclid(360.0) / 360.0;
            let want = if turn < 1.0 / 3.0 {
                let f = turn * 3.0;
                [0, 1, 2].map(|i| c0[i] + (c1[i] - c0[i]) * f)
            } else if turn < 2.0 / 3.0 {
                let f = (turn - 1.0 / 3.0) * 3.0;
                [0, 1, 2].map(|i| c1[i] + (c2[i] - c1[i]) * f)
            } else {
                let f = (turn - 2.0 / 3.0) * 3.0;
                [0, 1, 2].map(|i| c2[i] + (c0[i] - c2[i]) * f)
            };
            for ch in 0..3 {
                max_err = max_err.max((got[ch] - want[ch]).abs());
            }
        }
    }
    assert!(
        max_err < 12.0,
        "conic r=[5,10) peak error regressed (was 19.8 at 165x148): max_err={max_err:.2}"
    );
}

#[test]
fn steep_color_hints_hit_exact_midpoint_without_extra_stops() {
    for (hint_pct, target_t) in [(5, 0.05_f32), (95, 0.95_f32)] {
        let html = format!(
            r#"<body style="margin:0"><div style="width:200px;height:40px;
               background:linear-gradient(90deg, #ff0000, {hint_pct}%, #0000ff)"></div></body>"#
        );
        let scene = render_with_scale(&html, 1.0);
        let stops = scene
            .ops
            .iter()
            .find_map(|op| match op {
                DrawOp::LinearGradient { stops, .. } => Some(stops.as_slice()),
                _ => None,
            })
            .expect("hinted linear gradient");
        // Must stay at 2 endpoints + 4 interior samples = 6 stops (no draw cost expansion).
        assert_eq!(stops.len(), 6, "hint={hint_pct}% stops={stops:?}");
        let mid = stops
            .iter()
            .find(|&&(p, _)| (p - target_t).abs() < 1e-3)
            .unwrap_or_else(|| panic!("missing exact {hint_pct}% midpoint stop in {stops:?}"));
        let [r, g, b, a] = mid.1.to_be_bytes();
        assert!(
            (126..=130).contains(&r) && g == 0 && (126..=130).contains(&b) && a == 255,
            "hint={hint_pct}% midpoint should be 50/50 purple, got {:?}",
            [r, g, b, a]
        );
    }
}

#[test]
fn magic_corner_direction_out_of_order_stops_and_invisible_gradients() {
    // Wide-box `to bottom right` produces atan2(20, -1000) ≈ 178.85deg, not 180deg.
    let corner_scene = render_with_scale(
        r#"<body style="margin:0"><div style="width:1000px;height:20px;
           background:linear-gradient(to bottom right, #ff0000, #0000ff)"></div></body>"#,
        1.0,
    );
    let angle = corner_scene
        .ops
        .iter()
        .find_map(|op| match op {
            DrawOp::LinearGradient { angle, .. } => Some(*angle),
            _ => None,
        })
        .expect("corner linear gradient");
    let expected = 20.0_f32.atan2(-1000.0).to_degrees().rem_euclid(360.0);
    assert!(
        (angle - expected).abs() < 1e-2,
        "wide magic corner angle={angle}, expected={expected}"
    );

    // Out-of-order stop fixup: `red 40%, yellow, green 20%` clamps all three to 40%.
    let fixup_scene = render_with_scale(
        r#"<body style="margin:0"><div style="width:200px;height:40px;
           background:linear-gradient(90deg, #ff0000 40%, #ffff00, #00ff00 20%)"></div></body>"#,
        1.0,
    );
    let stops = fixup_scene
        .ops
        .iter()
        .find_map(|op| match op {
            DrawOp::LinearGradient { stops, .. } => Some(stops.as_slice()),
            _ => None,
        })
        .expect("fixup linear gradient");
    assert_eq!(stops.len(), 3);
    assert!(stops.iter().all(|&(p, _)| (p - 0.4).abs() < 1e-4));

    // Fully transparent linear, radial, and conic gradients skip emitting draw ops & PNGs.
    let invisible = render_with_scale(
        r#"<body style="margin:0">
           <div style="width:120px;height:60px;background:linear-gradient(90deg, rgba(255,0,0,0), rgba(0,0,255,0))"></div>
           <div style="width:120px;height:60px;background:radial-gradient(circle, transparent, rgba(0,255,0,0))"></div>
           <div style="width:120px;height:60px;background:conic-gradient(rgba(255,255,0,0), transparent)"></div>
           </body>"#,
        1.0,
    );
    assert!(
        !invisible
            .ops
            .iter()
            .any(|op| matches!(op, DrawOp::LinearGradient { .. } | DrawOp::Image { .. })),
        "all-transparent gradients should emit zero gradient ops: {:?}",
        invisible.ops
    );
}

#[test]
fn conic_out_of_range_stops_and_premultiplied_alpha_preserve_rgb() {
    // Out-of-range conic stops (-45deg to 45deg) interpolate cleanly through 0deg (50/50 purple at top).
    let scene = render_with_scale(
        r#"<body style="margin:0">
           <div style="width:120px;height:120px;
               background:conic-gradient(#ff0000 -45deg, #0000ff 45deg)"></div>
           <div style="width:120px;height:120px;
               background:conic-gradient(#ff0000 0deg, transparent 180deg, #ff0000 360deg)"></div>
           </body>"#,
        1.0,
    );
    let imgs = decode_gradient_images(&scene);
    assert_eq!(imgs.len(), 2);

    // Just clockwise of 12 o'clock (~4deg): -45deg..45deg is ~54% across, so purple (~46% red, ~54% blue).
    let cw = sample_bilinear(&imgs[0].0, 0.53, 0.15);
    assert!(
        (105.0..=130.0).contains(&cw[0])
            && cw[1] < 10.0
            && (125.0..=150.0).contains(&cw[2])
            && cw[3] > 250.0,
        "conic +4deg expected ~46/54 purple from -45deg..45deg stops, got {cw:?}"
    );
    // Just counter-clockwise of 12 o'clock (~356deg): past 45deg so clamped to pure blue.
    let ccw = sample_bilinear(&imgs[0].0, 0.47, 0.15);
    assert!(
        ccw[0] < 10.0 && ccw[1] < 10.0 && ccw[2] > 245.0 && ccw[3] > 250.0,
        "conic 356deg expected clamped blue, got {ccw:?}"
    );

    // At 3 o'clock (u=0.85, v=0.5 -> 90deg), red -> transparent midpoint keeps pure red RGB.
    let right = sample_bilinear(&imgs[1].0, 0.85, 0.5);
    assert!(
        right[0] > 235.0
            && right[1] < 10.0
            && right[2] < 10.0
            && (115.0..=140.0).contains(&right[3]),
        "conic premultiplied midpoint should keep pure red RGB, got {right:?}"
    );
}
