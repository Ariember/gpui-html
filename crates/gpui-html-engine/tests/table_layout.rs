//! Regression tests for fixed-layout HTML tables: `<colgroup>`/`<col>` widths,
//! `white-space: nowrap` single-line cells, collapsed-border row heights,
//! horizontal overflow scrolling, and scrolled link hit-testing.

use gpui_html_engine::{Document, RecordingBackend};
use gpui_html_protocol::{DrawOp, HtmlTheme, Rect, SceneHeader, SceneSnapshot, Viewport};
use std::{fs, path::Path};

fn render_html(html: &str, view: Viewport) -> (Document, SceneSnapshot) {
    let theme = HtmlTheme::default();
    let mut doc = Document::new(html, &view, &theme).unwrap();
    let scene = doc.render(SceneHeader::default(), &view, &theme).unwrap();
    assert_eq!(
        scene.estimated_bytes,
        RecordingBackend::validate(&scene).unwrap()
    );
    (doc, scene)
}

fn hit_rect(scene: &SceneSnapshot, id: &str) -> Rect {
    scene
        .hits
        .iter()
        .find(|h| h.id == id)
        .unwrap_or_else(|| panic!("missing hit target #{id}"))
        .rect
}

fn load_table_fixture() -> Option<String> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/html/02-table");
    if !dir.is_dir() {
        return None;
    }
    let html = fs::read_to_string(dir.join("index.html")).unwrap();
    let css = fs::read_to_string(dir.join("styles.css")).unwrap();
    Some(html.replace(
        r#"<link rel="stylesheet" href="./styles.css">"#,
        &format!("<style>{css}</style>"),
    ))
}

#[test]
fn fixed_layout_colgroup_px_span_and_auto_share_remaining_width() {
    let html = r#"
        <style>
            * { box-sizing: border-box; }
            body { margin: 0; font-size: 13px; line-height: 1.4; }
            table {
                width: 900px;
                table-layout: fixed;
                border-collapse: collapse;
            }
            th, td {
                border: 1px solid #d0d7de;
                padding: 6px 8px;
                white-space: nowrap;
                overflow: hidden;
                text-overflow: ellipsis;
            }
        </style>
        <table id="t">
            <colgroup>
                <col style="width: 120px;">
                <col span="2" style="width: 180px;">
                <col>
                <col>
            </colgroup>
            <thead>
                <tr>
                    <th id="h1">VERY_LONG_UNBREAKABLE_IDENTIFIER_IN_COL_1</th>
                    <th id="h2">Spanned Col 2 Title With Many Words</th>
                    <th id="h3">Spanned Col 3 Title With Many Words</th>
                    <th id="h4">Auto Share A</th>
                    <th id="h5">Auto Share B</th>
                </tr>
            </thead>
            <tbody>
                <tr>
                    <td id="r1c1">A</td>
                    <td id="r1c2">B</td>
                    <td id="r1c3">C</td>
                    <td id="r1c4">D</td>
                    <td id="r1c5">E</td>
                </tr>
            </tbody>
        </table>
    "#;
    let view = Viewport {
        width: 1200.,
        height: 400.,
        ..Default::default()
    };
    let (_, scene) = render_html(html, view);

    let table = hit_rect(&scene, "t");
    assert!(
        (table.width - 900.).abs() < 1.5,
        "fixed table width should stay 900px, got {:?}",
        table
    );

    let expected = [
        ("h1", "r1c1", 0.0_f32, 120.0_f32),
        ("h2", "r1c2", 120.0, 180.0),
        ("h3", "r1c3", 300.0, 180.0),
        ("h4", "r1c4", 480.0, 210.0),
        ("h5", "r1c5", 690.0, 210.0),
    ];
    for (head_id, body_id, rel_x, width) in expected {
        let h = hit_rect(&scene, head_id);
        let b = hit_rect(&scene, body_id);
        assert!(
            ((h.x - table.x) - rel_x).abs() < 1.5 && (h.width - width).abs() < 1.5,
            "{head_id} expected x={rel_x} w={width}, got rel_x={} rect={h:?}",
            h.x - table.x
        );
        assert!(
            (b.x - h.x).abs() < 0.5 && (b.width - h.width).abs() < 0.5,
            "{body_id} should align with {head_id}: {b:?} vs {h:?}"
        );
    }
}

#[test]
fn fixed_layout_colgroup_percent_and_mixed_widths() {
    let html = r#"
        <style>
            * { box-sizing: border-box; }
            body { margin: 0; font-size: 13px; }
            table { width: 800px; table-layout: fixed; border-collapse: collapse; }
            td { border: 1px solid #d0d7de; padding: 6px; white-space: nowrap; overflow: hidden; }
        </style>
        <table id="t">
            <colgroup>
                <col style="width: 25%;">
                <col style="width: 160px;">
                <col>
            </colgroup>
            <tbody>
                <tr>
                    <td id="c1">Percent 25</td>
                    <td id="c2">Fixed 160</td>
                    <td id="c3">Remaining 440</td>
                </tr>
            </tbody>
        </table>
    "#;
    let view = Viewport {
        width: 1000.,
        height: 300.,
        ..Default::default()
    };
    let (_, scene) = render_html(html, view);

    let table = hit_rect(&scene, "t");
    let c1 = hit_rect(&scene, "c1");
    let c2 = hit_rect(&scene, "c2");
    let c3 = hit_rect(&scene, "c3");

    assert!((c1.width - 200.).abs() < 1.5, "c1={c1:?}");
    assert!((c2.width - 160.).abs() < 1.5, "c2={c2:?}");
    assert!((c3.width - 440.).abs() < 1.5, "c3={c3:?}");
    assert!(((c2.x - table.x) - 200.).abs() < 1.5);
    assert!(((c3.x - table.x) - 360.).abs() < 1.5);
}

#[test]
fn fixed_layout_nowrap_cells_keep_single_line_row_height_and_ellipsis() {
    let html = r#"
        <style>
            * { box-sizing: border-box; }
            body { margin: 0; font-size: 13px; line-height: 1.4; }
            table {
                width: 500px;
                table-layout: fixed;
                border-collapse: collapse;
            }
            th, td {
                border: 1px solid #d0d7de;
                padding: 8px 10px;
                white-space: nowrap;
                overflow: hidden;
                text-overflow: ellipsis;
            }
        </style>
        <table id="t">
            <colgroup>
                <col style="width: 150px;">
                <col style="width: 150px;">
                <col style="width: 200px;">
            </colgroup>
            <thead>
                <tr>
                    <th id="h1">序号与任务标识 (Row ID / Task Key Overflowing Header)</th>
                    <th id="h2">模块与场景完整路径名称 (Module &amp; Scenario Canonical Identifier)</th>
                    <th id="h3">私有提交增量采样值 (PrivateUsage Commit Delta, Bytes)</th>
                </tr>
            </thead>
            <tbody>
                <tr>
                    <td id="short1">R-001</td>
                    <td id="short2">ok</td>
                    <td id="short3">123</td>
                </tr>
                <tr>
                    <td id="long1">This long spaced label must stay on one single line without inflating row height</td>
                    <td id="long2">gpui-html-engine::selection::PlainTextExtractor::case-01</td>
                    <td id="long3">Another very long multi word cell value that overflows two hundred pixels</td>
                </tr>
            </tbody>
        </table>
    "#;
    let view = Viewport {
        width: 800.,
        height: 400.,
        ..Default::default()
    };
    let (_, scene) = render_html(html, view);

    let h1 = hit_rect(&scene, "h1");
    let short1 = hit_rect(&scene, "short1");
    let long1 = hit_rect(&scene, "long1");

    // 13px * 1.4 = 18.2px line + 16px padding + 1px collapsed border ~= 35.2px.
    // If nowrap wrapped onto 2 lines, height would jump to ~54px.
    assert!(
        h1.height >= 31.0 && h1.height <= 41.0,
        "nowrap header must stay single-line (~35px), got h1={h1:?}"
    );
    assert!(
        (long1.height - short1.height).abs() < 1.0,
        "overflowing nowrap row must match single-line row height: long={long1:?} short={short1:?}"
    );
    assert!(
        (h1.height - short1.height).abs() < 1.0,
        "header and body rows with identical line-height/padding should match: h1={h1:?} short1={short1:?}"
    );

    // Overflowing header cell should truncate with ellipsis on a single line inside its box.
    let h1_runs: Vec<_> = scene
        .runs
        .iter()
        .filter(|r| {
            r.rect.x >= h1.x - 1.0
                && r.rect.x < h1.x + h1.width
                && r.rect.y >= h1.y - 1.0
                && r.rect.y < h1.y + h1.height
        })
        .collect();
    assert!(!h1_runs.is_empty(), "expected text runs inside #h1");
    let first_y = h1_runs[0].rect.y;
    assert!(
        h1_runs.iter().all(|r| (r.rect.y - first_y).abs() < 1.5),
        "nowrap header must only emit one visual line: {h1_runs:?}"
    );
    assert!(
        h1_runs.iter().any(|r| {
            r.ellipsis_width
                .is_some_and(|w| w > 0.0 && r.rect.x + w <= h1.x + h1.width)
        }),
        "overflowing nowrap cell should set ellipsis_width within cell bounds: {h1_runs:?}"
    );
}

#[test]
fn fixed_layout_collapsed_borders_row_heights_and_cell_stretching() {
    let mut rows_html = String::new();
    for i in 1..=10 {
        rows_html.push_str(&format!(
            r#"<tr>
                <td id="r{i}c1">R-{i:03}</td>
                <td id="r{i}c2">gpui-html::table::row-{i:03}</td>
                <td id="r{i}c3"><span class="pill">Near Hysteresis {i:03}</span></td>
            </tr>"#
        ));
    }
    let html = format!(
        r#"
        <style>
            * {{ box-sizing: border-box; }}
            body {{ margin: 0; font-size: 13px; line-height: 1.65; }}
            table {{
                width: 640px;
                table-layout: fixed;
                border-collapse: collapse;
            }}
            th, td {{
                border: 1px solid #d0d7de;
                padding: 8px 10px;
                vertical-align: middle;
                white-space: nowrap;
                overflow: hidden;
                text-overflow: ellipsis;
            }}
            .pill {{
                display: inline-block;
                padding: 2px 8px;
                border: 1px solid #d0d7de;
                font-size: 12px;
            }}
        </style>
        <table id="t">
            <colgroup>
                <col style="width: 120px;">
                <col style="width: 260px;">
                <col style="width: 260px;">
            </colgroup>
            <tbody>{rows_html}</tbody>
        </table>
    "#
    );
    let view = Viewport {
        width: 900.,
        height: 800.,
        ..Default::default()
    };
    let (_, scene) = render_html(&html, view);

    let r1c1 = hit_rect(&scene, "r1c1");
    let r1c3 = hit_rect(&scene, "r1c3");
    let r2c1 = hit_rect(&scene, "r2c1");
    let r10c1 = hit_rect(&scene, "r10c1");

    // Sibling plain-text cell stretches to match the inline-block pill cell height.
    assert!(
        (r1c1.height - r1c3.height).abs() < 1.0,
        "plain cell should stretch to row height: plain={r1c1:?} pill={r1c3:?}"
    );
    // Pill row: ~19.8px line + 4px pill pad + 2px pill border + 16px td pad + 1px collapsed border ~= 42.8px.
    assert!(
        r1c1.height >= 39.0 && r1c1.height <= 45.0,
        "collapsed pill row height should be ~42.8px, got {r1c1:?}"
    );

    // Consecutive rows abut with no extra border-spacing gap and uniform pitch.
    let step = r2c1.y - r1c1.y;
    assert!(
        (step - r1c1.height).abs() < 1.0,
        "adjacent collapsed rows should abut cleanly: step={step} height={}",
        r1c1.height
    );
    let span_9 = r10c1.y - r1c1.y;
    assert!(
        (span_9 - step * 9.0).abs() < 3.0,
        "10 rows should not accumulate border drift: span_9={span_9} expected={}",
        step * 9.0
    );

    // Interior collapsed cells suppress duplicate top & left borders.
    assert!(
        scene.ops.iter().any(|op| matches!(
            op,
            DrawOp::Border { widths, .. }
                if widths[0] == 0.0 && widths[3] == 0.0 && widths[1] > 0.0 && widths[2] > 0.0
        )),
        "expected interior collapsed cell borders with top=0, left=0"
    );
}

#[test]
fn fixed_wide_table_horizontal_scroll_and_rightmost_link_hit() {
    let html = r##"
        <style>
            * { box-sizing: border-box; }
            body { margin: 0; font-size: 13px; line-height: 1.4; }
            #scroller {
                width: 100%;
                overflow-x: auto;
                border: 1px solid #d0d7de;
            }
            table {
                width: 2000px;
                min-width: 2000px;
                table-layout: fixed;
                border-collapse: collapse;
            }
            td {
                border: 1px solid #d0d7de;
                padding: 8px 10px;
                white-space: nowrap;
                overflow: hidden;
                text-overflow: ellipsis;
            }
        </style>
        <div id="scroller">
            <table id="wide">
                <colgroup>
                    <col style="width: 200px;">
                    <col style="width: 360px;">
                    <col style="width: 320px;">
                    <col style="width: 320px;">
                    <col style="width: 360px;">
                    <col style="width: 440px;">
                </colgroup>
                <tbody>
                    <tr>
                        <td id="c1"><a id="left-link" href="#left">L-01</a></td>
                        <td id="c2">Col 2 fixed 360</td>
                        <td id="c3">Col 3 fixed 320</td>
                        <td id="c4">Col 4 fixed 320</td>
                        <td id="c5">Col 5 fixed 360</td>
                        <td id="c6"><a id="right-link" href="#right">Right Target →</a></td>
                    </tr>
                </tbody>
            </table>
        </div>
    "##;
    let view = Viewport {
        width: 960.,
        height: 480.,
        ..Default::default()
    };
    let theme = HtmlTheme::default();
    let (mut doc, before) = render_html(html, view);

    // Before horizontal scroll: col 1..3 widths match colgroup, left link hits, right link is off-screen.
    let c1 = hit_rect(&before, "c1");
    let c2 = hit_rect(&before, "c2");
    let c3 = hit_rect(&before, "c3");
    assert!((c1.width - 200.).abs() < 1.5, "c1={c1:?}");
    assert!((c2.width - 360.).abs() < 1.5, "c2={c2:?}");
    assert!((c3.width - 320.).abs() < 1.5, "c3={c3:?}");

    let left_link = hit_rect(&before, "left-link");
    assert_eq!(
        before
            .hit(
                left_link.x + left_link.width * 0.5,
                left_link.y + left_link.height * 0.5
            )
            .and_then(|h| h.href.as_deref()),
        Some("#left")
    );
    assert!(
        !before.hits.iter().any(|h| h.id == "right-link"),
        "rightmost link should be clipped outside initial 960px viewport"
    );

    // Scroll the nested table container all the way to the right.
    let scroller = before
        .hits
        .iter()
        .find(|h| h.id == "scroller")
        .expect("scroller hit")
        .node;
    let (rem_x, rem_y) = doc.scroll_nested(scroller, 2000., 0.).unwrap();
    assert!(
        rem_x > 0. && rem_x < 2000.,
        "expected partial horizontal scroll consumption, rem_x={rem_x}"
    );
    assert_eq!(rem_y, 0.);

    let after = doc.render(SceneHeader::default(), &view, &theme).unwrap();
    assert_eq!(
        after.estimated_bytes,
        RecordingBackend::validate(&after).unwrap()
    );

    let right_link = hit_rect(&after, "right-link");
    let rx = right_link.x + right_link.width * 0.5;
    let ry = right_link.y + right_link.height * 0.5;
    assert!(
        rx >= 0. && rx < view.width && ry >= 0. && ry < view.height,
        "scrolled-in rightmost link should lie inside viewport: {right_link:?}"
    );
    assert_eq!(
        after.hit(rx, ry).and_then(|h| h.href.as_deref()),
        Some("#right")
    );
    assert!(
        !after.hits.iter().any(|h| h.id == "left-link"),
        "col-1 link should be scrolled out of view"
    );
}

#[test]
fn fixture_02_table_matches_colgroup_widths_row_heights_and_scroll_hit() {
    let Some(html) = load_table_fixture() else {
        return;
    };
    let view = Viewport {
        width: 1920.,
        height: 1080.,
        scale: 1.25,
        ..Default::default()
    };
    let light = HtmlTheme::default();
    let (mut doc, scene) = render_html(&html, view);

    let table = hit_rect(&scene, "metrics-table");
    assert!(
        (table.width - 2560.).abs() < 2.0,
        "02-table total width should be 2560px, got {table:?}"
    );

    // Inspect row-0 (`thead`) cell border rects to verify exact colgroup widths and header height.
    let mut header_cells: Vec<Rect> = scene
        .ops
        .iter()
        .filter_map(|op| match *op {
            DrawOp::Border { rect, .. }
                if (rect.y - table.y).abs() < 2.0
                    && rect.height > 20.0
                    && rect.height < 80.0
                    && rect.width >= 150.0
                    && rect.width <= 500.0 =>
            {
                Some(rect)
            }
            _ => None,
        })
        .collect();
    header_cells.sort_by(|a, b| a.x.total_cmp(&b.x));
    assert!(
        header_cells.len() >= 6,
        "expected at least 6 visible header cells at 1920px, got {}",
        header_cells.len()
    );

    let expected_cols = [
        (0.0_f32, 220.0_f32),
        (220.0, 420.0),
        (640.0, 320.0),
        (960.0, 300.0),
        (1260.0, 280.0),
        (1540.0, 280.0),
    ];
    for (idx, &(exp_x, exp_w)) in expected_cols.iter().enumerate() {
        let cell = header_cells[idx];
        assert!(
            ((cell.x - table.x) - exp_x).abs() < 2.0 && (cell.width - exp_w).abs() < 2.0,
            "col {} expected x={exp_x} w={exp_w}, got rel_x={} w={}",
            idx + 1,
            cell.x - table.x,
            cell.width
        );
    }

    // Header row should remain single-line (~35.2px), never wrapping to ~54px.
    let header_h = header_cells[0].height;
    assert!(
        (header_h - 35.2).abs() < 1.0,
        "02-table header row height should be ~35.2px, got {header_h}"
    );

    // Body rows should fit 20+ rows cleanly in the 1920x1080 first viewport.
    let anchor_001 = hit_rect(&scene, "row-anchor-001");
    let anchor_002 = hit_rect(&scene, "row-anchor-002");
    let anchor_020 = hit_rect(&scene, "row-anchor-020");
    let row_pitch = anchor_002.y - anchor_001.y;
    assert!(
        (row_pitch - 42.8).abs() < 1.0,
        "02-table body row pitch should be ~42.8px, got {row_pitch}"
    );
    assert!(
        anchor_020.y + anchor_020.height < view.height,
        "row 20 should fit inside 1080px first viewport: {anchor_020:?}"
    );

    // Horizontal scroll reveals col 8 link for row 1 and hits the expected relative URL.
    let scroller = scene
        .hits
        .iter()
        .find(|h| h.id == "table-scroll-container")
        .expect("table-scroll-container hit")
        .node;
    let (rem_x, rem_y) = doc.scroll_nested(scroller, 2560., 0.).unwrap();
    assert!(rem_x > 0. && rem_x < 2560. && rem_y == 0.);
    let scrolled = doc.render(SceneHeader::default(), &view, &light).unwrap();
    let link_001 = hit_rect(&scrolled, "row-link-001");
    let lx = link_001.x + link_001.width * 0.5;
    let ly = link_001.y + link_001.height * 0.5;
    assert_eq!(
        scrolled.hit(lx, ly).and_then(|h| h.href.as_deref()),
        Some("../01-report/index.html?row=001#sec-01")
    );

    // Theme switch preserves table width and row geometry.
    let dark = HtmlTheme {
        dark: true,
        background: 0x0d1117ff,
        foreground: 0xe6edf3ff,
        surface: 0x161b22ff,
        border: 0x30363dff,
        ..light
    };
    let dark_scene = doc.render(SceneHeader::default(), &view, &dark).unwrap();
    let dark_table = hit_rect(&dark_scene, "metrics-table");
    let dark_link_001 = hit_rect(&dark_scene, "row-link-001");
    assert!((dark_table.width - table.width).abs() < 0.5);
    assert!((dark_link_001.y - link_001.y).abs() < 0.5);
}

#[test]
fn collapsed_border_owned_by_right_hand_cell_is_not_discarded() {
    let (_, scene) = render_html(
        r#"<table style="border-collapse:collapse"><tr><td>A</td>
        <td style="border:1px solid #123456">B</td></tr></table>"#,
        Viewport::default(),
    );
    assert!(scene.ops.iter().any(|op| matches!(op,
        DrawOp::Border { color: 0x123456ff, widths, .. } if widths[3] == 1.)));
}

#[test]
fn collapsed_cells_share_stroke_width_even_when_only_one_paints_it() {
    let (_, scene) = render_html(
        r#"<style>body {margin:0} table {border-collapse:collapse;table-layout:fixed;width:204px}
        td {padding:0;border:4px solid black}</style>
        <table><tr><td>A</td><td>B</td></tr></table>"#,
        Viewport::default(),
    );
    let x = |label| scene.runs.iter().find(|r| r.text == label).unwrap().rect.x;
    assert!((x("A") - 4.).abs() < 0.1);
    assert!((x("B") - 104.).abs() < 0.1);
}
