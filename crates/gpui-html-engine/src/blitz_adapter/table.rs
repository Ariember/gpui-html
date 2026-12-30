//! CSS table layout adapter over Blitz 0.2 / Taffy Grid.
//!
//! Blitz 0.2's built-in table builder ignores `<colgroup>`/`<col>` widths,
//! skips `table-layout: fixed` column sizing, ignores `border-collapse` border
//! widths and `border-spacing` during layout, wraps `white-space: nowrap` cell
//! text onto multiple lines (inflating row heights), and omits table-cell
//! `vertical-align` positioning.
//!
//! We run Blitz's style/construction/flush stages, then temporarily clear
//! `IS_TABLE_ROOT` so Taffy lays out each `<table>` directly via its `Grid`
//! styles prepared here, and restore `IS_TABLE_ROOT` and finalize collapsed
//! borders, unwrapped cell text, and vertical alignment afterwards.

mod borders;
mod limits;
use borders::{Borders, extract_border_edges};

use blitz_dom::{BaseDocument, LocalName, Node, node::NodeFlags};
use gpui_html_protocol::HtmlError;
use parley::{Alignment, AlignmentOptions, layout::BreakReason};
use style::{
    Atom,
    computed_values::table_layout::T as TableLayout,
    properties::generated::longhands::{
        background_clip::single_value::computed_value::T as BackgroundClip,
        background_origin::single_value::computed_value::T as BackgroundOrigin,
        border_collapse::computed_value::T as BorderCollapse,
        text_wrap_mode::computed_value::T as TextWrapMode,
    },
    values::{
        computed::{VerticalAlign, length_percentage::Unpacked as UnpackedLengthPercentage},
        generics::{box_::VerticalAlignKeyword, length::GenericSize},
        specified::{
            TextAlignKeyword,
            box_::{DisplayInside, DisplayOutside},
        },
    },
};
use taffy::{
    BoxSizing, CompactLength, Dimension, GridTemplateComponent, LengthPercentage, Line,
    MaxTrackSizingFunction, MinTrackSizingFunction, Rect as TaffyRect, Size as TaffySize,
    TrackSizingFunction, prelude::TaffyAuto, style_helpers,
};

const MAX_COLSPAN: usize = 1000;
const MAX_ROWSPAN: usize = 65534;

#[derive(Default)]
pub(crate) struct PreparedTables {
    tables: Vec<PreparedTable>,
}

struct PreparedTable {
    table_id: usize,
    num_rows: usize,
    v_gap: f32,
    collapsed: bool,
    table_paint_border: [f32; 4], // [top, right, bottom, left]
    cells: Vec<PreparedCell>,
    nowrap_inlines: Vec<(usize, Alignment)>,
}

struct PreparedCell {
    node_id: usize,
    row: usize,
    rowspan: usize,
    constrained_height: bool,
    nowrap_align: Option<Alignment>,
    nowrap_has_inline_boxes: bool,
    paint_border: Option<[f32; 4]>, // [top, right, bottom, left] when collapsed
}

#[derive(Clone, Copy)]
enum ColWidth {
    Auto,
    Length(f32),
    Percent(f32),
    Calc(Dimension),
}

struct CellPlacement {
    node_id: usize,
    row: usize,
    col: usize,
    rowspan: usize,
    colspan: usize,
}

/// Run Blitz style, box construction, and layout with CSS table sizing applied.
pub(crate) fn resolve_with_tables(
    doc: &mut BaseDocument,
    now: f64,
) -> Result<PreparedTables, HtmlError> {
    if doc.try_root_element().is_none() {
        return Ok(PreparedTables::default());
    }
    let root_id = doc.root_element().id;
    doc.resolve_stylist(now);
    let mut table_ids = limits::validated_tables(doc)?;
    doc.resolve_layout_children();
    doc.resolve_deferred_tasks();
    doc.flush_styles_to_layout(root_id);

    // Detached subtrees can retain construction flags from a previous frame.
    // Only lay out live tables that passed this frame's grid budget.
    table_ids.retain(|&id| {
        doc.get_node(id)
            .is_some_and(|node| node.flags.is_table_root())
    });
    if table_ids.is_empty() {
        doc.resolve_layout();
        return Ok(PreparedTables::default());
    }
    // Process outer tables before nested tables for deterministic layout/finish.
    table_ids.sort_by_key(|&id| node_depth(doc, id));

    let mut tables = Vec::with_capacity(table_ids.len());
    for table_id in table_ids {
        tables.push(prepare_table(doc, table_id));
    }

    doc.resolve_layout();

    // Rare second pass: if a `white-space: nowrap` cell with embedded inline boxes
    // (or non-length padding) still soft-wrapped onto >1 line, lock its unwrapped
    // height now that inline box dimensions are known and relayout once.
    let mut needs_relayout = false;
    let scale = doc.viewport().scale();
    for table in &mut tables {
        for cell in &mut table.cells {
            if !cell.nowrap_has_inline_boxes || cell.constrained_height {
                continue;
            }
            let Some(node) = doc.get_node_mut(cell.node_id) else {
                continue;
            };
            if !node.style.size.height.is_auto() {
                continue;
            }
            let wrapped = node
                .element_data()
                .and_then(|el| el.inline_layout_data.as_deref())
                .is_some_and(|il| {
                    il.layout.len() > 1
                        && il.layout.lines().any(|l| {
                            matches!(
                                l.break_reason(),
                                BreakReason::Regular | BreakReason::Emergency
                            )
                        })
                });
            if !wrapped {
                continue;
            }
            let bounds = node.unrounded_layout;
            let layout = &mut node
                .element_data_mut()
                .unwrap()
                .inline_layout_data
                .as_mut()
                .unwrap()
                .layout;
            layout.break_all_lines(None);
            let mut height = layout.height() / scale;
            if node.style.box_sizing == BoxSizing::BorderBox {
                height += bounds.size.height - bounds.content_box_height();
            }
            node.style.size.height = Dimension::length(height);
            cell.constrained_height = true;
            clear_ancestor_caches(doc, cell.node_id);
            needs_relayout = true;
        }
    }
    if needs_relayout {
        doc.resolve_layout();
    }

    Ok(PreparedTables { tables })
}

/// Restore `IS_TABLE_ROOT` and finalize collapsed cell borders, unwrapped text,
/// row-height stretching for nowrap cells, and vertical alignment.
pub(crate) fn finish_tables(doc: &mut BaseDocument, prepared: PreparedTables) {
    if prepared.tables.is_empty() {
        return;
    }
    let scale = doc.viewport().scale();

    for table in prepared.tables {
        if let Some(node) = doc.get_node_mut(table.table_id) {
            node.flags.insert(NodeFlags::IS_TABLE_ROOT);
        }
        if table.num_rows == 0 || table.cells.is_empty() {
            continue;
        }

        let (table_abs_x, table_abs_y) = cumulative_origin(doc, table.table_id);

        // Compute actual row heights from laid-out cells.
        let mut row_heights = vec![0.0_f32; table.num_rows];
        let mut row_tops = vec![None::<f32>; table.num_rows];
        for cell in &table.cells {
            let Some(node) = doc.get_node(cell.node_id) else {
                continue;
            };
            let ul = node.unrounded_layout;
            if row_tops[cell.row].is_none() {
                row_tops[cell.row] = Some(ul.location.y);
            }
            if cell.rowspan == 1 {
                row_heights[cell.row] = row_heights[cell.row].max(ul.size.height);
            }
        }
        // Fallback for rows that only contain rowspan > 1 cells.
        let table_inner_bottom = doc
            .get_node(table.table_id)
            .map(|n| {
                let ul = n.unrounded_layout;
                (ul.size.height - ul.border.bottom - ul.padding.bottom).max(0.0)
            })
            .unwrap_or(0.0);
        for r in 0..table.num_rows {
            if row_heights[r] <= 0.0
                && let Some(top) = row_tops[r]
            {
                let next_top = ((r + 1)..table.num_rows)
                    .find_map(|nr| row_tops[nr])
                    .map(|nt| nt - table.v_gap)
                    .unwrap_or(table_inner_bottom);
                row_heights[r] = (next_top - top).max(0.0);
            }
        }

        // Apply collapsed outer table border for paint_sink.
        if table.collapsed
            && let Some(tnode) = doc.get_node_mut(table.table_id)
        {
            tnode.final_layout.border = TaffyRect {
                top: table.table_paint_border[0],
                right: table.table_paint_border[1],
                bottom: table.table_paint_border[2],
                left: table.table_paint_border[3],
            };
        }

        // Re-break unwrapped inline-block descendants (e.g. status pills).
        for (inline_id, alignment) in table.nowrap_inlines {
            rebreak_nowrap_node(doc, inline_id, alignment, scale);
        }

        for cell in &table.cells {
            // 1. Stretch temporarily height-constrained nowrap cells to fill their row(s).
            if cell.constrained_height {
                let end_row = (cell.row + cell.rowspan).min(table.num_rows);
                let spanned_h: f32 = row_heights[cell.row..end_row].iter().sum::<f32>()
                    + table.v_gap * (end_row.saturating_sub(cell.row + 1) as f32);
                if let Some(node) = doc.get_node_mut(cell.node_id)
                    && spanned_h > node.unrounded_layout.size.height + 0.001
                {
                    let abs_y = table_abs_y + node.unrounded_layout.location.y;
                    node.unrounded_layout.size.height = spanned_h;
                    node.final_layout.size.height = (abs_y + spanned_h).round() - abs_y.round();
                }
            }

            // 2. Apply crisp collapsed border widths for painting & text extraction.
            if let Some(pb) = cell.paint_border
                && let Some(node) = doc.get_node_mut(cell.node_id)
            {
                node.final_layout.border = TaffyRect {
                    top: pb[0],
                    right: pb[1],
                    bottom: pb[2],
                    left: pb[3],
                };
            }

            // 3. Re-break `white-space: nowrap` cell text without soft wrapping.
            if let Some(alignment) = cell.nowrap_align {
                rebreak_nowrap_node(doc, cell.node_id, alignment, scale);
            }

            // 4. Apply CSS `vertical-align` (`middle` / `bottom`) within the cell.
            apply_cell_vertical_align(doc, cell.node_id, table_abs_x, table_abs_y, scale);
        }
    }
}

fn prepare_table(doc: &mut BaseDocument, table_id: usize) -> PreparedTable {
    doc.get_node_mut(table_id)
        .unwrap()
        .flags
        .remove(NodeFlags::IS_TABLE_ROOT);

    let (is_fixed_layout, collapsed, h_gap, v_gap, table_borders) = {
        let tnode = doc.get_node(table_id).unwrap();
        let Some(style) = tnode.primary_styles() else {
            return PreparedTable {
                table_id,
                num_rows: 0,
                v_gap: 0.0,
                collapsed: false,
                table_paint_border: [0.0; 4],
                cells: Vec::new(),
                nowrap_inlines: Vec::new(),
            };
        };
        let is_fixed =
            style.clone_table_layout() == TableLayout::Fixed && !tnode.style.size.width.is_auto();
        let itable = style.get_inherited_table();
        let collapsed = itable.border_collapse == BorderCollapse::Collapse;
        let bs = &itable.border_spacing;
        let h_gap = if collapsed {
            0.0
        } else {
            bs.0.width.0.px().max(0.0)
        };
        let v_gap = if collapsed {
            0.0
        } else {
            bs.0.height.0.px().max(0.0)
        };
        let tb = extract_border_edges(&style);
        (is_fixed, collapsed, h_gap, v_gap, tb)
    };

    // 1. Collect `<colgroup>` / `<col>` widths and visual-ordered rows/cells.
    let mut col_specs: Vec<ColWidth> = Vec::new();
    let mut header_groups: Vec<usize> = Vec::new();
    let mut body_items: Vec<(usize, bool)> = Vec::new(); // (node_id, is_row_group)
    let mut footer_groups: Vec<usize> = Vec::new();

    collect_table_sections(
        doc,
        table_id,
        &mut col_specs,
        &mut header_groups,
        &mut body_items,
        &mut footer_groups,
    );

    let mut placements: Vec<CellPlacement> = Vec::new();
    let mut row_min_heights: Vec<f32> = Vec::new();
    let mut max_col_end = col_specs.len();

    let mut process_group = |rows: &[usize]| {
        let group_len = rows.len();
        let mut rowspan_rem: Vec<usize> = Vec::new();
        for (idx_in_group, &row_id) in rows.iter().enumerate() {
            let row_idx = row_min_heights.len();
            row_min_heights.push(row_explicit_min_height(doc, row_id));

            let cell_ids = collect_row_cells(doc, row_id);
            let mut col_idx = 0usize;
            for cell_id in cell_ids {
                while col_idx < rowspan_rem.len() && rowspan_rem[col_idx] > 0 {
                    col_idx += 1;
                }
                let (colspan, raw_rowspan) = cell_spans(doc, cell_id);
                let remaining_rows = group_len.saturating_sub(idx_in_group).max(1);
                let rowspan = if raw_rowspan == 0 {
                    remaining_rows
                } else {
                    raw_rowspan.min(remaining_rows)
                };
                let col_end = col_idx.saturating_add(colspan);
                if rowspan_rem.len() < col_end {
                    rowspan_rem.resize(col_end, 0);
                }
                for slot in &mut rowspan_rem[col_idx..col_end] {
                    *slot = rowspan;
                }
                max_col_end = max_col_end.max(col_end);
                placements.push(CellPlacement {
                    node_id: cell_id,
                    row: row_idx,
                    col: col_idx,
                    rowspan,
                    colspan,
                });
                col_idx = col_end;
            }
            for slot in &mut rowspan_rem {
                *slot = slot.saturating_sub(1);
            }
        }
    };

    for group_id in header_groups {
        let rows = collect_group_rows(doc, group_id);
        process_group(&rows);
    }
    let mut pending_bare_rows: Vec<usize> = Vec::new();
    for (id, is_group) in body_items {
        if is_group {
            if !pending_bare_rows.is_empty() {
                process_group(&pending_bare_rows);
                pending_bare_rows.clear();
            }
            let rows = collect_group_rows(doc, id);
            process_group(&rows);
        } else {
            pending_bare_rows.push(id);
        }
    }
    if !pending_bare_rows.is_empty() {
        process_group(&pending_bare_rows);
    }
    for group_id in footer_groups {
        let rows = collect_group_rows(doc, group_id);
        process_group(&rows);
    }

    let num_rows = row_min_heights.len();
    let num_cols = max_col_end;
    if num_rows == 0 || num_cols == 0 {
        if let Some(tnode) = doc.get_node_mut(table_id) {
            tnode.style.grid_template_columns.clear();
            tnode.style.grid_template_rows.clear();
            tnode.style.grid_auto_columns.clear();
            tnode.style.grid_auto_rows.clear();
        }
        return PreparedTable {
            table_id,
            num_rows: 0,
            v_gap,
            collapsed,
            table_paint_border: [0.0; 4],
            cells: Vec::new(),
            nowrap_inlines: Vec::new(),
        };
    }

    let Borders {
        layout: cell_layout_borders,
        paint: cell_paint_borders,
        outer: table_paint_border,
        perimeter,
    } = borders::resolve(
        doc,
        &placements,
        num_rows,
        num_cols,
        collapsed,
        table_borders,
    );

    // 3. Determine column widths from `<colgroup>`/`<col>` and cells.
    let mut col_widths = vec![ColWidth::Auto; num_cols];
    for (c, &w) in col_specs.iter().take(num_cols).enumerate() {
        col_widths[c] = w;
    }

    // First-row cells fill in any still-Auto columns (both fixed & auto layout).
    for (i, p) in placements.iter().enumerate() {
        if p.row != 0 {
            continue;
        }
        let Some(cell_w) = cell_column_width(doc, p.node_id, cell_layout_borders[i]) else {
            continue;
        };
        if p.colspan == 1 {
            if matches!(col_widths[p.col], ColWidth::Auto) {
                col_widths[p.col] = cell_w;
            }
        } else if is_fixed_layout {
            distribute_colspan_width(
                &mut col_widths[p.col..(p.col + p.colspan).min(num_cols)],
                cell_w,
                h_gap,
            );
        }
    }

    // Auto table layout also honors explicit lengths/percentages in later rows.
    if !is_fixed_layout {
        for (i, p) in placements.iter().enumerate() {
            if p.row == 0 || p.colspan != 1 {
                continue;
            }
            let Some(cell_w) = cell_column_width(doc, p.node_id, cell_layout_borders[i]) else {
                continue;
            };
            match (col_widths[p.col], cell_w) {
                (ColWidth::Auto, w) => col_widths[p.col] = w,
                (ColWidth::Length(cur), ColWidth::Length(new_len)) => {
                    col_widths[p.col] = ColWidth::Length(cur.max(new_len));
                }
                _ => {}
            }
        }
    }

    // 4. Configure each cell's Taffy Grid item style & pre-measure nowrap cells.
    let scale = doc.viewport().scale();
    let mut prepared_cells = Vec::with_capacity(placements.len());
    let mut nowrap_inlines: Vec<(usize, Alignment)> = Vec::new();

    for (i, p) in placements.iter().enumerate() {
        let layout_border = cell_layout_borders[i];

        // Pre-constrain nowrap inline-block children (e.g. badges/pills in cells).
        let child_ids: Vec<usize> = doc
            .get_node(p.node_id)
            .and_then(|n| n.layout_children.borrow().clone())
            .unwrap_or_default();
        for child_id in child_ids {
            if let Some(align) = prepare_nowrap_inline_box(doc, child_id, scale) {
                nowrap_inlines.push((child_id, align));
            }
        }

        let (nowrap_align, nowrap_has_inline_boxes, natural_nowrap_h) = {
            let node = doc.get_node_mut(p.node_id).unwrap();
            let align_and_wrap = node.primary_styles().and_then(|s| {
                (s.get_inherited_text().text_wrap_mode == TextWrapMode::Nowrap)
                    .then(|| map_text_align(s.clone_text_align()))
            });
            if let Some(align) = align_and_wrap
                && node.flags.is_inline_root()
                && let Some(il) = node
                    .element_data_mut()
                    .and_then(|el| el.inline_layout_data.as_mut())
            {
                if il.layout.inline_boxes().is_empty() {
                    il.layout.break_all_lines(None);
                    let h = il.layout.height() / scale;
                    (Some(align), false, Some(h))
                } else {
                    (Some(align), true, None)
                }
            } else {
                (None, false, None)
            }
        };

        let mut constrained_height = false;
        if let Some(node) = doc.get_node_mut(p.node_id) {
            node.style.grid_column = Line {
                start: style_helpers::line((p.col + 1) as i16),
                end: style_helpers::span(p.colspan as u16),
            };
            node.style.grid_row = Line {
                start: style_helpers::line((p.row + 1) as i16),
                end: style_helpers::span(p.rowspan as u16),
            };
            node.style.size.width = Dimension::AUTO;
            node.style.margin = TaffyRect::zero();
            node.style.align_self = None;
            node.style.justify_self = None;
            if is_fixed_layout {
                // Prevent UA `overflow: clip !important` from letting unbreakable
                // strings blow out fixed column widths.
                node.style.min_size.width = Dimension::length(0.0);
            }
            if let Some(lb) = layout_border {
                node.style.border = TaffyRect {
                    top: LengthPercentage::length(lb[0]),
                    right: LengthPercentage::length(lb[1]),
                    bottom: LengthPercentage::length(lb[2]),
                    left: LengthPercentage::length(lb[3]),
                };
            }

            // Lock single-line height on pure-text nowrap cells during layout so
            // Blitz's line breaker cannot inflate row height; finish_tables()
            // stretches the cell back up to its row's final height afterwards.
            if let Some(nat_h) = natural_nowrap_h
                && node.style.size.height.is_auto()
                && let Some(pad_v) = fixed_vertical_sum(node.style.padding)
                && let Some(bdr_v) = fixed_vertical_sum(node.style.border)
            {
                let h = if node.style.box_sizing == BoxSizing::BorderBox {
                    nat_h + pad_v + bdr_v
                } else {
                    nat_h
                };
                node.style.size.height = Dimension::length(h);
                constrained_height = true;
            }
            node.cache.clear();
        }

        prepared_cells.push(PreparedCell {
            node_id: p.node_id,
            row: p.row,
            rowspan: p.rowspan,
            constrained_height,
            nowrap_align,
            nowrap_has_inline_boxes,
            paint_border: cell_paint_borders[i],
        });
    }

    // 5. Build table grid container styles.
    let grid_cols = build_grid_columns(&col_widths, is_fixed_layout);
    let grid_rows: Vec<GridTemplateComponent<Atom>> = row_min_heights
        .iter()
        .map(|&min_h| {
            if min_h > 0.0 {
                style_helpers::minmax::<TrackSizingFunction>(
                    MinTrackSizingFunction::length(min_h),
                    MaxTrackSizingFunction::AUTO,
                )
                .into()
            } else {
                TrackSizingFunction::from(Dimension::AUTO).into()
            }
        })
        .collect();

    let fixed_length_sum = if is_fixed_layout {
        let sum: f32 = col_widths
            .iter()
            .filter_map(|w| match *w {
                ColWidth::Length(px) => Some(px),
                _ => None,
            })
            .sum();
        (sum > 0.0).then_some(sum)
    } else {
        None
    };

    if let Some(tnode) = doc.get_node_mut(table_id) {
        tnode.style.display = taffy::Display::Grid;
        tnode.style.grid_template_columns = grid_cols;
        tnode.style.grid_template_rows = grid_rows;
        tnode.style.grid_auto_columns.clear();
        tnode.style.grid_auto_rows.clear();
        tnode.style.align_items = None;
        tnode.style.justify_items = None;
        tnode.style.align_content = None;
        tnode.style.justify_content = None;

        if collapsed {
            tnode.style.gap = TaffySize::zero();
            // The grid starts at the centre of the outer collapsed stroke.
            // Cells already reserve the inner half in their own border box.
            tnode.style.border = TaffyRect::zero();
            tnode.style.padding = TaffyRect {
                top: LengthPercentage::length(perimeter[0]),
                right: LengthPercentage::length(perimeter[1]),
                bottom: LengthPercentage::length(perimeter[2]),
                left: LengthPercentage::length(perimeter[3]),
            };
        } else {
            tnode.style.gap = TaffySize {
                width: LengthPercentage::length(h_gap),
                height: LengthPercentage::length(v_gap),
            };
            if h_gap > 0.0 {
                add_length_if_fixed(&mut tnode.style.padding.left, h_gap);
                add_length_if_fixed(&mut tnode.style.padding.right, h_gap);
            }
            if v_gap > 0.0 {
                add_length_if_fixed(&mut tnode.style.padding.top, v_gap);
                add_length_if_fixed(&mut tnode.style.padding.bottom, v_gap);
            }
        }

        // In CSS fixed table layout, the table width is at least the sum of fixed
        // column widths plus horizontal spacing/borders.
        if let Some(sum_px) = fixed_length_sum {
            let gaps_h = h_gap * (num_cols.saturating_sub(1) as f32);
            let extra_h = if tnode.style.box_sizing == BoxSizing::BorderBox {
                fixed_horizontal_sum(tnode.style.padding).unwrap_or(0.0)
                    + fixed_horizontal_sum(tnode.style.border).unwrap_or(0.0)
            } else {
                0.0
            };
            let min_total = sum_px + gaps_h + extra_h;
            let cur_min = if tnode.style.min_size.width.tag() == CompactLength::LENGTH_TAG {
                tnode.style.min_size.width.value()
            } else {
                0.0
            };
            if tnode.style.min_size.width.is_auto() || min_total > cur_min {
                tnode.style.min_size.width = Dimension::length(min_total);
            }
        }
        tnode.cache.clear();
    }
    clear_ancestor_caches(doc, table_id);

    PreparedTable {
        table_id,
        num_rows,
        v_gap,
        collapsed,
        table_paint_border,
        cells: prepared_cells,
        nowrap_inlines,
    }
}

fn build_grid_columns(col_widths: &[ColWidth], is_fixed: bool) -> Vec<GridTemplateComponent<Atom>> {
    if !is_fixed {
        return col_widths
            .iter()
            .map(|&w| match w {
                ColWidth::Auto => TrackSizingFunction::from(Dimension::AUTO).into(),
                ColWidth::Length(px) => TrackSizingFunction::from(Dimension::length(px)).into(),
                ColWidth::Percent(p) => TrackSizingFunction::from(Dimension::percent(p)).into(),
                ColWidth::Calc(dim) => TrackSizingFunction::from(dim).into(),
            })
            .collect();
    }

    let all_length =
        !col_widths.is_empty() && col_widths.iter().all(|w| matches!(w, ColWidth::Length(_)));
    let all_percent =
        !col_widths.is_empty() && col_widths.iter().all(|w| matches!(w, ColWidth::Percent(_)));

    col_widths
        .iter()
        .map(|&w| match w {
            ColWidth::Auto => style_helpers::minmax::<TrackSizingFunction>(
                MinTrackSizingFunction::length(0.0),
                MaxTrackSizingFunction::fr(1.0),
            )
            .into(),
            ColWidth::Length(px) if all_length => style_helpers::minmax::<TrackSizingFunction>(
                MinTrackSizingFunction::length(px),
                MaxTrackSizingFunction::fr(px.max(1.0)),
            )
            .into(),
            ColWidth::Length(px) => TrackSizingFunction::from(Dimension::length(px)).into(),
            ColWidth::Percent(p) if all_percent => style_helpers::minmax::<TrackSizingFunction>(
                MinTrackSizingFunction::percent(p),
                MaxTrackSizingFunction::fr(p.max(0.0001)),
            )
            .into(),
            ColWidth::Percent(p) => TrackSizingFunction::from(Dimension::percent(p)).into(),
            ColWidth::Calc(dim) => TrackSizingFunction::from(dim).into(),
        })
        .collect()
}

fn collect_table_sections(
    doc: &BaseDocument,
    container_id: usize,
    col_specs: &mut Vec<ColWidth>,
    header_groups: &mut Vec<usize>,
    body_items: &mut Vec<(usize, bool)>,
    footer_groups: &mut Vec<usize>,
) {
    let Some(node) = doc.get_node(container_id) else {
        return;
    };
    for &child_id in &node.children {
        let Some(child) = doc.get_node(child_id) else {
            continue;
        };
        if !child.is_element() {
            continue;
        }
        let Some(display) = child.primary_styles().map(|s| s.clone_display()) else {
            continue;
        };
        if display.outside() == DisplayOutside::None {
            continue;
        }
        match display.inside() {
            DisplayInside::Contents => {
                collect_table_sections(
                    doc,
                    child_id,
                    col_specs,
                    header_groups,
                    body_items,
                    footer_groups,
                );
            }
            DisplayInside::TableColumnGroup => {
                collect_colgroup(doc, child_id, col_specs);
            }
            DisplayInside::TableColumn => {
                let span = parse_span_attr(child);
                let width = col_width_from_node(child);
                push_repeated(col_specs, width, span);
            }
            DisplayInside::TableHeaderGroup => {
                if header_groups.is_empty() {
                    header_groups.push(child_id);
                } else {
                    body_items.push((child_id, true));
                }
            }
            DisplayInside::TableFooterGroup => {
                if footer_groups.is_empty() {
                    footer_groups.push(child_id);
                } else {
                    body_items.push((child_id, true));
                }
            }
            DisplayInside::TableRowGroup => {
                body_items.push((child_id, true));
            }
            DisplayInside::TableRow => {
                body_items.push((child_id, false));
            }
            _ => {}
        }
    }
}

fn collect_colgroup(doc: &BaseDocument, group_id: usize, col_specs: &mut Vec<ColWidth>) {
    let before = col_specs.len();
    collect_cols_in_group(doc, group_id, col_specs);
    if col_specs.len() == before
        && let Some(group) = doc.get_node(group_id)
    {
        let span = parse_span_attr(group);
        let width = col_width_from_node(group);
        push_repeated(col_specs, width, span);
    }
}

fn collect_cols_in_group(doc: &BaseDocument, container_id: usize, col_specs: &mut Vec<ColWidth>) {
    let Some(node) = doc.get_node(container_id) else {
        return;
    };
    for &child_id in &node.children {
        let Some(child) = doc.get_node(child_id) else {
            continue;
        };
        if !child.is_element() {
            continue;
        }
        let Some(display) = child.primary_styles().map(|s| s.clone_display()) else {
            continue;
        };
        if display.outside() == DisplayOutside::None {
            continue;
        }
        match display.inside() {
            DisplayInside::Contents => collect_cols_in_group(doc, child_id, col_specs),
            DisplayInside::TableColumn => {
                let span = parse_span_attr(child);
                let width = col_width_from_node(child);
                push_repeated(col_specs, width, span);
            }
            _ => {}
        }
    }
}

fn collect_group_rows(doc: &BaseDocument, group_id: usize) -> Vec<usize> {
    children_matching(doc, group_id, DisplayInside::TableRow)
}

fn collect_row_cells(doc: &BaseDocument, row_id: usize) -> Vec<usize> {
    children_matching(doc, row_id, DisplayInside::TableCell)
}

fn children_matching(doc: &BaseDocument, id: usize, kind: DisplayInside) -> Vec<usize> {
    fn visit(node: &Node, kind: DisplayInside, out: &mut Vec<usize>) {
        for &id in &node.children {
            let child = node.with(id);
            let Some(display) = child.primary_styles().map(|s| s.clone_display()) else {
                continue;
            };
            if !child.is_element() || display.outside() == DisplayOutside::None {
                continue;
            }
            match display.inside() {
                DisplayInside::Contents => visit(child, kind, out),
                actual if actual == kind => out.push(id),
                _ => {}
            }
        }
    }
    let mut result = Vec::new();
    visit(&doc.tree()[id], kind, &mut result);
    result
}

fn parse_span_attr(node: &Node) -> usize {
    node.element_data()
        .and_then(|el| el.attr(LocalName::from("span")))
        .and_then(|raw| raw.trim_ascii().parse::<usize>().ok())
        .filter(|&v| v > 0)
        .unwrap_or(1)
        .min(MAX_COLSPAN)
}

fn cell_spans(doc: &BaseDocument, cell_id: usize) -> (usize, usize) {
    let Some(el) = doc.get_node(cell_id).and_then(|n| n.element_data()) else {
        return (1, 1);
    };
    let colspan = el
        .attr(LocalName::from("colspan"))
        .and_then(|raw| raw.trim_ascii().parse::<usize>().ok())
        .filter(|&v| v > 0)
        .unwrap_or(1)
        .min(MAX_COLSPAN);
    let rowspan = el
        .attr(LocalName::from("rowspan"))
        .and_then(|raw| raw.trim_ascii().parse::<usize>().ok())
        .map(|v| v.min(MAX_ROWSPAN))
        .unwrap_or(1);
    (colspan, rowspan)
}

fn push_repeated(out: &mut Vec<ColWidth>, value: ColWidth, count: usize) {
    // Preserve one excess track so the preflight can report overflow.
    let remaining = (i16::MAX as usize + 1).saturating_sub(out.len());
    let n = count.min(remaining);
    out.resize(out.len() + n, value);
}

fn col_width_from_node(node: &Node) -> ColWidth {
    if let Some(style) = node.primary_styles() {
        let w = size_to_col_width(&style.get_position().width);
        if !matches!(w, ColWidth::Auto) {
            return w;
        }
    }
    // Fallback for `<colgroup width="...">` HTML attribute (Stylo maps `<col>`
    // but omits `<colgroup>` from presentational width hints).
    if let Some(raw) = node
        .element_data()
        .and_then(|el| el.attr(LocalName::from("width")))
    {
        return parse_html_width_attr(raw);
    }
    ColWidth::Auto
}

fn parse_html_width_attr(raw: &str) -> ColWidth {
    let s = raw.trim_ascii();
    if let Some(pct) = s.strip_suffix('%')
        && let Ok(v) = pct.trim_ascii().parse::<f32>()
        && v.is_finite()
        && v >= 0.0
    {
        return ColWidth::Percent(v / 100.0);
    }
    let num = s.strip_suffix("px").unwrap_or(s).trim_ascii();
    if let Ok(v) = num.parse::<f32>()
        && v.is_finite()
        && v >= 0.0
    {
        return ColWidth::Length(v);
    }
    ColWidth::Auto
}

fn size_to_col_width(
    size: &GenericSize<
        style::values::generics::NonNegative<style::values::computed::LengthPercentage>,
    >,
) -> ColWidth {
    match size {
        GenericSize::LengthPercentage(lp) => match lp.0.unpack() {
            UnpackedLengthPercentage::Length(len) => {
                let px = len.px();
                if px.is_finite() && px >= 0.0 {
                    ColWidth::Length(px)
                } else {
                    ColWidth::Auto
                }
            }
            UnpackedLengthPercentage::Percentage(pct) => {
                if pct.0.is_finite() && pct.0 >= 0.0 {
                    ColWidth::Percent(pct.0)
                } else {
                    ColWidth::Auto
                }
            }
            UnpackedLengthPercentage::Calc(calc_ptr) => {
                let dim = Dimension::calc(calc_ptr as *const _ as *const ());
                // The computed style owns the expression throughout layout.
                ColWidth::Calc(dim)
            }
        },
        _ => ColWidth::Auto,
    }
}

fn cell_column_width(
    doc: &BaseDocument,
    cell_id: usize,
    collapsed_border: Option<[f32; 4]>,
) -> Option<ColWidth> {
    let node = doc.get_node(cell_id)?;
    let w = node.style.size.width;
    match w.tag() {
        CompactLength::LENGTH_TAG => {
            let len = w.value();
            if !len.is_finite() || len < 0.0 {
                return None;
            }
            let pad_h = fixed_horizontal_sum(node.style.padding).unwrap_or(0.0);
            let bdr_h = match collapsed_border {
                Some(b) => b[1] + b[3],
                None => fixed_horizontal_sum(node.style.border).unwrap_or(0.0),
            };
            let track = if node.style.box_sizing == BoxSizing::BorderBox {
                len.max(pad_h + bdr_h)
            } else {
                len + pad_h + bdr_h
            };
            Some(ColWidth::Length(track))
        }
        CompactLength::PERCENT_TAG => {
            let p = w.value();
            (p.is_finite() && p >= 0.0).then_some(ColWidth::Percent(p))
        }
        CompactLength::CALC_TAG => Some(ColWidth::Calc(w)),
        _ => None,
    }
}

fn distribute_colspan_width(slice: &mut [ColWidth], width: ColWidth, h_gap: f32) {
    let auto_count = slice.iter().filter(|w| matches!(w, ColWidth::Auto)).count();
    if auto_count == 0 {
        return;
    }
    match width {
        ColWidth::Length(total) => {
            let fixed: f32 = slice
                .iter()
                .filter_map(|w| match *w {
                    ColWidth::Length(px) => Some(px),
                    _ => None,
                })
                .sum();
            let gaps = h_gap * (slice.len().saturating_sub(1) as f32);
            let rem = (total - fixed - gaps).max(0.0);
            let share = rem / (auto_count as f32);
            for slot in slice.iter_mut() {
                if matches!(slot, ColWidth::Auto) {
                    *slot = ColWidth::Length(share);
                }
            }
        }
        ColWidth::Percent(total) => {
            let fixed: f32 = slice
                .iter()
                .filter_map(|w| match *w {
                    ColWidth::Percent(p) => Some(p),
                    _ => None,
                })
                .sum();
            let rem = (total - fixed).max(0.0);
            let share = rem / (auto_count as f32);
            for slot in slice.iter_mut() {
                if matches!(slot, ColWidth::Auto) {
                    *slot = ColWidth::Percent(share);
                }
            }
        }
        ColWidth::Auto | ColWidth::Calc(_) => {}
    }
}

fn row_explicit_min_height(doc: &BaseDocument, row_id: usize) -> f32 {
    let Some(style) = doc.get_node(row_id).and_then(|n| n.primary_styles()) else {
        return 0.0;
    };
    let pos = style.get_position();
    let h = match &pos.height {
        GenericSize::LengthPercentage(lp) => match lp.0.unpack() {
            UnpackedLengthPercentage::Length(len) => len.px().max(0.0),
            _ => 0.0,
        },
        _ => 0.0,
    };
    let min_h = match &pos.min_height {
        GenericSize::LengthPercentage(lp) => match lp.0.unpack() {
            UnpackedLengthPercentage::Length(len) => len.px().max(0.0),
            _ => 0.0,
        },
        _ => 0.0,
    };
    h.max(min_h)
}

fn prepare_nowrap_inline_box(
    doc: &mut BaseDocument,
    node_id: usize,
    scale: f32,
) -> Option<Alignment> {
    let node = doc.get_node_mut(node_id)?;
    if !node.flags.is_inline_root() {
        return None;
    }
    let align = node.primary_styles().and_then(|s| {
        (s.get_inherited_text().text_wrap_mode == TextWrapMode::Nowrap)
            .then(|| map_text_align(s.clone_text_align()))
    })?;
    let il = node
        .element_data_mut()
        .and_then(|el| el.inline_layout_data.as_mut())?;
    if !il.layout.inline_boxes().is_empty() {
        return None;
    }
    il.layout.break_all_lines(None);
    let nat_h = il.layout.height() / scale;
    if node.style.size.height.is_auto()
        && let Some(pad_v) = fixed_vertical_sum(node.style.padding)
        && let Some(bdr_v) = fixed_vertical_sum(node.style.border)
    {
        let h = if node.style.box_sizing == BoxSizing::BorderBox {
            nat_h + pad_v + bdr_v
        } else {
            nat_h
        };
        node.style.size.height = Dimension::length(h);
        node.cache.clear();
    }
    Some(align)
}

fn rebreak_nowrap_node(doc: &mut BaseDocument, node_id: usize, alignment: Alignment, scale: f32) {
    let Some(node) = doc.get_node_mut(node_id) else {
        return;
    };
    if !node.flags.is_inline_root() {
        return;
    }
    let content_w = (node.unrounded_layout.size.width
        - node.unrounded_layout.border.left
        - node.unrounded_layout.border.right
        - node.final_layout.padding.left
        - node.final_layout.padding.right)
        .max(0.0);
    let Some(il) = node
        .element_data_mut()
        .and_then(|el| el.inline_layout_data.as_mut())
    else {
        return;
    };
    if !il.layout.inline_boxes().is_empty() {
        return;
    }
    il.layout.break_all_lines(None);
    il.layout.align(
        Some(content_w * scale),
        alignment,
        AlignmentOptions {
            align_when_overflowing: false,
        },
    );
}

fn apply_cell_vertical_align(
    doc: &mut BaseDocument,
    cell_id: usize,
    _table_abs_x: f32,
    table_abs_y: f32,
    scale: f32,
) {
    let (va, can_adjust_padding, cell_y, cell_h, b_top, b_bot, p_top, p_bot, content_h, children) = {
        let Some(cell) = doc.get_node(cell_id) else {
            return;
        };
        let Some(style) = cell.primary_styles() else {
            return;
        };
        let va = match style.clone_vertical_align() {
            VerticalAlign::Keyword(VerticalAlignKeyword::Middle) => 0.5_f32,
            VerticalAlign::Keyword(VerticalAlignKeyword::Bottom) => 1.0_f32,
            _ => return,
        };
        let bg = style.get_background();
        let uses_content_box_bg = bg
            .background_clip
            .0
            .iter()
            .any(|c| matches!(c, BackgroundClip::ContentBox))
            || bg
                .background_origin
                .0
                .iter()
                .any(|o| matches!(o, BackgroundOrigin::ContentBox));
        let b = cell.unrounded_layout.border;
        let p = cell.final_layout.padding;
        let ul = cell.unrounded_layout;

        let children = cell.layout_children.borrow().clone().unwrap_or_default();
        let content_h = if cell.flags.is_inline_root() {
            cell.element_data()
                .and_then(|el| el.inline_layout_data.as_deref())
                .map(|il| il.layout.height() / scale)
                .unwrap_or(0.0)
        } else {
            let mut min_y = f32::INFINITY;
            let mut max_y = 0.0_f32;
            for &cid in &children {
                if let Some(ch) = doc.get_node(cid)
                    && !matches!(ch.style.display, taffy::Display::None)
                {
                    let cul = ch.unrounded_layout;
                    min_y = min_y.min(cul.location.y);
                    max_y = max_y.max(cul.location.y + cul.size.height);
                }
            }
            if min_y.is_finite() {
                (max_y - min_y).max(0.0)
            } else {
                0.0
            }
        };
        (
            va,
            !uses_content_box_bg,
            ul.location.y,
            ul.size.height,
            b.top,
            b.bottom,
            p.top,
            p.bottom,
            content_h,
            children,
        )
    };

    if content_h <= 0.0 || !can_adjust_padding {
        return;
    }
    let avail_h = (cell_h - b_top - b_bot - p_top - p_bot).max(0.0);
    let extra = avail_h - content_h;
    if extra <= 0.25 {
        return;
    }
    let shift = extra * va;
    if let Some(cell) = doc.get_node_mut(cell_id) {
        cell.final_layout.padding.top += shift;
    }
    let cell_abs_y = table_abs_y + cell_y;
    for child_id in children {
        if let Some(child) = doc.get_node_mut(child_id) {
            child.unrounded_layout.location.y += shift;
            child.final_layout.location.y =
                (cell_abs_y + child.unrounded_layout.location.y).round() - cell_abs_y.round();
        }
    }
}

fn map_text_align(align: TextAlignKeyword) -> Alignment {
    match align {
        TextAlignKeyword::Right | TextAlignKeyword::MozRight => Alignment::Right,
        TextAlignKeyword::Left | TextAlignKeyword::MozLeft => Alignment::Left,
        TextAlignKeyword::End => Alignment::End,
        TextAlignKeyword::Center | TextAlignKeyword::MozCenter => Alignment::Center,
        TextAlignKeyword::Justify => Alignment::Justify,
        TextAlignKeyword::Start => Alignment::Start,
    }
}

fn fixed_vertical_sum(rect: TaffyRect<LengthPercentage>) -> Option<f32> {
    let top = rect.top.into_raw();
    let bottom = rect.bottom.into_raw();
    if top.tag() == CompactLength::LENGTH_TAG && bottom.tag() == CompactLength::LENGTH_TAG {
        Some(top.value() + bottom.value())
    } else {
        None
    }
}

fn fixed_horizontal_sum(rect: TaffyRect<LengthPercentage>) -> Option<f32> {
    let left = rect.left.into_raw();
    let right = rect.right.into_raw();
    if left.tag() == CompactLength::LENGTH_TAG && right.tag() == CompactLength::LENGTH_TAG {
        Some(left.value() + right.value())
    } else {
        None
    }
}

fn add_length_if_fixed(lp: &mut LengthPercentage, delta: f32) {
    let raw = lp.into_raw();
    if raw.tag() == CompactLength::LENGTH_TAG {
        *lp = LengthPercentage::length(raw.value() + delta);
    }
}

fn node_depth(doc: &BaseDocument, mut id: usize) -> usize {
    let mut depth = 0;
    while let Some(parent) = doc.get_node(id).and_then(|n| n.parent) {
        depth += 1;
        id = parent;
    }
    depth
}

fn cumulative_origin(doc: &BaseDocument, mut id: usize) -> (f32, f32) {
    let mut x = 0.0_f32;
    let mut y = 0.0_f32;
    while let Some(node) = doc.get_node(id) {
        x += node.unrounded_layout.location.x;
        y += node.unrounded_layout.location.y;
        let Some(parent) = node.layout_parent.get() else {
            break;
        };
        id = parent;
    }
    (x, y)
}

fn clear_ancestor_caches(doc: &mut BaseDocument, start_id: usize) {
    let mut cursor = Some(start_id);
    while let Some(id) = cursor {
        let Some(node) = doc.get_node_mut(id) else {
            break;
        };
        node.cache.clear();
        cursor = node.layout_parent.get();
    }
}
