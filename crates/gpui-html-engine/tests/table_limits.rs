use blitz_dom::{QualName, ns};
use gpui_html_engine::Document;
use gpui_html_protocol::{HtmlError, HtmlTheme, Viewport};

fn parse(html: &str) -> Result<Document, HtmlError> {
    Document::new(html, &Viewport::default(), &HtmlTheme::default())
}

fn assert_limit(html: &str, reason: &str) {
    let err = parse(html).err().expect("oversized table accepted");
    assert!(
        matches!(&err, HtmlError::ResourceLimit(message) if message.contains(reason)),
        "{err:?}"
    );
}

#[test]
fn checks_upstream_raw_spans_and_css_table_boxes_before_construction() {
    assert_limit(
        "<table><tr><td colspan=65535></td><td></td></tr></table>",
        "columns",
    );
    assert_limit(
        r#"<div style="display:table"><div style="display:table-row">
           <div style="display:table-cell" colspan="20000"></div>
           <div style="display:table-cell" colspan="13000"></div>
           </div></div>"#,
        "columns",
    );
    parse("<table><tr><td style='display:none' colspan=65535></td><td>ok</td></tr></table>")
        .unwrap();
    assert_limit(
        &format!("<table>{}</table>", "<tr></tr>".repeat(32768)),
        "rows",
    );
}

#[test]
fn grid_budget_counts_sparse_rows_col_hints_and_rowspan_displacement() {
    let empty = "<tr></tr>".repeat(131);
    assert_limit(
        &format!("<table><colgroup><col span=1000></colgroup><tr><td>one</td></tr>{empty}</table>"),
        "grid slots",
    );
    let tail = "<tr></tr>".repeat(64);
    assert_limit(
        &format!(
            "<table><tbody><tr><td colspan=1000 rowspan=0></td></tr>
                  <tr><td colspan=1000></td></tr>{tail}</tbody></table>"
        ),
        "grid slots",
    );
}

#[test]
fn grid_budget_sums_per_table_areas_and_resets_spans_between_groups() {
    let wide = "<table><tr><td colspan=1000>wide</td></tr></table>";
    let tall = format!("<table>{}</table>", "<tr><td>n</td></tr>".repeat(132));
    parse(&format!("{wide}{tall}")).unwrap();

    let group = format!(
        "<tbody><tr><td colspan=1000 rowspan=0></td></tr>{}</tbody>",
        "<tr></tr>".repeat(65)
    );
    let table = format!("<table>{group}</table>");
    assert_limit(&format!("{table}{table}"), "grid slots");
    parse(&format!(
        "<table><tbody><tr><td colspan=1000 rowspan=0></td></tr></tbody>{group}</table>"
    ))
    .unwrap();
}

#[test]
fn invalidation_rechecks_live_attributes_before_layout() {
    let mut doc = parse("<table><tr><td id='cell'>one</td><td>two</td></tr></table>").unwrap();
    let cell = doc.blitz().get_element_by_id("cell").unwrap();
    doc.blitz()
        .mutate()
        .set_attribute(cell, QualName::new(None, ns!(), "colspan".into()), "65535");
    doc.invalidate();
    assert!(matches!(
        doc.resolve(&Viewport::default(), &HtmlTheme::default()),
        Err(HtmlError::ResourceLimit(_))
    ));
}

#[test]
fn detached_table_is_rechecked_only_when_reinserted() {
    let mut doc = parse(
        "<div id='host'>visible<table id='table'><tr><td id='cell'>removed</td></tr></table></div>",
    )
    .unwrap();
    let host = doc.blitz().get_element_by_id("host").unwrap();
    let table = doc.blitz().get_element_by_id("table").unwrap();
    let cell = doc.blitz().get_element_by_id("cell").unwrap();
    doc.blitz().mutate().remove_node(table);
    doc.blitz()
        .mutate()
        .set_attribute(cell, QualName::new(None, ns!(), "colspan".into()), "65535");
    doc.invalidate();
    let view = Viewport::default();
    let theme = HtmlTheme::default();
    let scene = doc.render(Default::default(), &view, &theme).unwrap();
    assert!(scene.text.contains("visible") && !scene.text.contains("removed"));
    doc.blitz().mutate().append_children(host, &[table]);
    doc.invalidate();
    assert!(matches!(
        doc.resolve(&view, &theme),
        Err(HtmlError::ResourceLimit(reason)) if reason.contains("columns")
    ));
}

#[test]
fn unsupported_first_row_mixed_width_returns_a_diagnostic() {
    let result = parse("<table><tr><td style='width:calc(50% - 10px)'>mixed</td></tr></table>");
    assert!(matches!(result, Err(HtmlError::EngineError(reason)) if reason.contains("width")));
}

#[test]
fn column_hints_count_across_groups_and_fail_before_truncation() {
    let columns = "<col span=1000>".repeat(33);
    assert_limit(
        &format!("<table>{columns}<tr><td>x</td></tr></table>"),
        "column hints",
    );
}
