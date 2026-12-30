//! Validate the live, styled DOM before Blitz constructs table boxes. Its
//! numeric limits and placement rules differ from our rowspan-aware grid.
use super::{
    ColWidth, DisplayInside, DisplayOutside, cell_spans, collect_group_rows, collect_row_cells,
    collect_table_sections, size_to_col_width,
};
use blitz_dom::{BaseDocument, LocalName, Node};
use gpui_html_protocol::HtmlError;

const MAX_TRACKS: usize = i16::MAX as usize;
// Two collapsed-border edge arrays cost about 8 MiB at this many slots.
const MAX_SLOTS: usize = 131_072;

pub(super) fn validated_tables(doc: &BaseDocument) -> Result<Vec<usize>, HtmlError> {
    let mut remaining = MAX_SLOTS;
    let mut tables = Vec::new();
    for (id, node) in doc.tree() {
        if !node.is_element() || !node.flags.is_in_document() {
            continue;
        }
        let Some(display) = node.primary_styles().map(|s| s.clone_display()) else {
            continue;
        };
        if display.inside() != DisplayInside::Table || display.outside() == DisplayOutside::None {
            continue;
        }
        check_blitz_tracks(node, &mut 0, &mut 0)?;
        remaining -= grid_slots(doc, id, remaining)?;
        tables.push(id);
    }
    Ok(tables)
}

// Blitz 0.2.4 collect_table_cells walks arbitrary nested row groups and
// contents, counting raw u16 colspans *before* HTML span limits are applied.
fn check_blitz_tracks(node: &Node, row: &mut usize, col: &mut usize) -> Result<(), HtmlError> {
    for &id in &node.children {
        let child = node.with(id);
        let Some(style) = child.primary_styles() else {
            continue;
        };
        let display = style.clone_display();
        if display.outside() == DisplayOutside::None {
            continue;
        }
        match display.inside() {
            DisplayInside::TableRow => {
                *row += 1;
                if *row > MAX_TRACKS {
                    return Err(HtmlError::ResourceLimit("table rows".into()));
                }
                *col = 0;
            }
            DisplayInside::TableRowGroup
            | DisplayInside::TableHeaderGroup
            | DisplayInside::TableFooterGroup
            | DisplayInside::Contents => {}
            DisplayInside::TableCell => {
                *col += usize::from(
                    child
                        .attr(LocalName::from("colspan"))
                        .and_then(|s| s.parse::<u16>().ok())
                        .unwrap_or(1),
                );
                if *col > MAX_TRACKS {
                    return Err(HtmlError::ResourceLimit("table columns".into()));
                }
                // Blitz's first-row width match has no calc() arm.
                if *row == 1
                    && matches!(
                        size_to_col_width(&style.get_position().width),
                        ColWidth::Calc(_)
                    )
                {
                    return Err(HtmlError::EngineError(
                        "unsupported first-row table cell width calculation".into(),
                    ));
                }
                continue;
            }
            _ => continue,
        }
        check_blitz_tracks(child, row, col)?;
    }
    Ok(())
}

fn grid_slots(doc: &BaseDocument, id: usize, remaining: usize) -> Result<usize, HtmlError> {
    let (mut cols, mut headers, mut body, mut footers) = (vec![], vec![], vec![], vec![]);
    collect_table_sections(doc, id, &mut cols, &mut headers, &mut body, &mut footers);
    let mut width = cols.len();
    if width > MAX_TRACKS {
        return Err(HtmlError::ResourceLimit("table column hints".into()));
    }
    let mut height = 0;
    // Record the first free row per column. Groups are independent: even a
    // rowspan of zero (through the end of a group) cannot displace the next.
    let mut occupied = Vec::new();
    let mut add_row = |row_id, occupied: &mut Vec<usize>| -> Result<(), HtmlError> {
        let mut col = 0;
        for cell in collect_row_cells(doc, row_id) {
            while col < occupied.len() && occupied[col] > height {
                col += 1;
            }
            let (span, rows) = cell_spans(doc, cell);
            let end = col + span;
            if end > MAX_TRACKS {
                return Err(HtmlError::ResourceLimit(
                    "table columns after rowspan".into(),
                ));
            }
            if end > occupied.len() {
                occupied.resize(end, 0);
            }
            occupied[col..end].fill(if rows == 0 { usize::MAX } else { height + rows });
            col = end;
        }
        width = width.max(col);
        height += 1;
        if width * height > remaining {
            return Err(HtmlError::ResourceLimit("document table grid slots".into()));
        }
        Ok(())
    };
    for (id, is_group) in headers
        .into_iter()
        .map(|id| (id, true))
        .chain(body)
        .chain(footers.into_iter().map(|id| (id, true)))
    {
        if is_group {
            occupied.clear();
            for row_id in collect_group_rows(doc, id) {
                add_row(row_id, &mut occupied)?;
            }
            occupied.clear();
        } else {
            add_row(id, &mut occupied)?;
        }
    }
    Ok(width * height)
}
