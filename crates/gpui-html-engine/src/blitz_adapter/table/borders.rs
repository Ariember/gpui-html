//! Resolve collapsed edges once. Layout shares their width between adjacent
//! cells, while the winning side paints the full stroke.
use super::CellPlacement;
use blitz_dom::BaseDocument;
use style::values::specified::BorderStyle;

#[derive(Clone, Copy)]
pub(super) struct BorderEdge {
    style: BorderStyle,
    width: f32,
}

impl BorderEdge {
    const NONE: Self = Self {
        style: BorderStyle::None,
        width: 0.0,
    };

    fn from_side(style: BorderStyle, width: f32) -> Self {
        if matches!(style, BorderStyle::None) {
            Self::NONE
        } else if matches!(style, BorderStyle::Hidden) {
            Self { style, width: 0.0 }
        } else if width > 0.0 && width.is_finite() {
            Self { style, width }
        } else {
            Self::NONE
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EdgeOwner {
    None,
    Table,
    Cell(usize, u8), // (cell_index, side: 0=top, 1=right, 2=bottom, 3=left)
}

#[derive(Clone, Copy)]
struct ResolvedEdge {
    edge: BorderEdge,
    owner: EdgeOwner,
}

impl ResolvedEdge {
    const EMPTY: Self = Self {
        edge: BorderEdge::NONE,
        owner: EdgeOwner::None,
    };

    /// CSS 2.1 §17.6.2.1 border conflict resolution.
    /// When widths and styles tie, the existing winner is preserved (so callers
    /// register higher-precedence sources first: upper/left cell before
    /// lower/right cell, and cell before table).
    fn merge(&mut self, candidate: BorderEdge, owner: EdgeOwner) {
        if matches!(self.edge.style, BorderStyle::Hidden) {
            return;
        }
        if matches!(candidate.style, BorderStyle::Hidden) {
            self.edge = BorderEdge {
                style: BorderStyle::Hidden,
                width: 0.0,
            };
            self.owner = EdgeOwner::None;
            return;
        }
        if matches!(candidate.style, BorderStyle::None) || candidate.width <= 0.0 {
            return;
        }
        if matches!(self.edge.style, BorderStyle::None) || self.edge.width <= 0.0 {
            self.edge = candidate;
            self.owner = owner;
            return;
        }
        if candidate.width > self.edge.width + 0.001
            || (candidate.width - self.edge.width).abs() <= 0.001
                && border_style_priority(candidate.style) > border_style_priority(self.edge.style)
        {
            self.edge = candidate;
            self.owner = owner;
        }
    }

    fn resolved_width(self) -> f32 {
        if matches!(self.edge.style, BorderStyle::None | BorderStyle::Hidden) {
            0.0
        } else {
            self.edge.width
        }
    }
}

fn border_style_priority(style: BorderStyle) -> u8 {
    match style {
        BorderStyle::Double => 8,
        BorderStyle::Solid => 7,
        BorderStyle::Dashed => 6,
        BorderStyle::Dotted => 5,
        BorderStyle::Ridge => 4,
        BorderStyle::Outset => 3,
        BorderStyle::Groove => 2,
        BorderStyle::Inset => 1,
        BorderStyle::None | BorderStyle::Hidden => 0,
    }
}

pub(super) fn extract_border_edges(style: &style::properties::ComputedValues) -> [BorderEdge; 4] {
    let b = style.get_border();
    [
        BorderEdge::from_side(b.border_top_style, b.border_top_width.to_f32_px()),
        BorderEdge::from_side(b.border_right_style, b.border_right_width.to_f32_px()),
        BorderEdge::from_side(b.border_bottom_style, b.border_bottom_width.to_f32_px()),
        BorderEdge::from_side(b.border_left_style, b.border_left_width.to_f32_px()),
    ]
}

pub(super) struct Borders {
    pub layout: Vec<Option<[f32; 4]>>,
    pub paint: Vec<Option<[f32; 4]>>,
    pub outer: [f32; 4],
    pub perimeter: [f32; 4],
}

pub(super) fn resolve(
    doc: &BaseDocument,
    placements: &[CellPlacement],
    num_rows: usize,
    num_cols: usize,
    collapsed: bool,
    table_borders: [BorderEdge; 4],
) -> Borders {
    // 2. Resolve border-collapse edges if applicable.
    let mut cell_layout_borders: Vec<Option<[f32; 4]>> = vec![None; placements.len()];
    let mut cell_paint_borders: Vec<Option<[f32; 4]>> = vec![None; placements.len()];
    let mut perimeter = [0.0_f32; 4];
    let mut table_paint_border = [0.0_f32; 4];

    if collapsed {
        let mut h_edges = vec![vec![ResolvedEdge::EMPTY; num_cols]; num_rows + 1];
        let mut v_edges = vec![vec![ResolvedEdge::EMPTY; num_cols + 1]; num_rows];

        // Register cell borders: pass 1 registers bottom & right edges first so on
        // interior ties the upper / left cell wins (matching CSS & paint_sink).
        let cell_edges: Vec<[BorderEdge; 4]> = placements
            .iter()
            .map(|p| {
                doc.get_node(p.node_id)
                    .and_then(|n| n.primary_styles())
                    .map(|s| extract_border_edges(&s))
                    .unwrap_or([BorderEdge::NONE; 4])
            })
            .collect();

        for (i, p) in placements.iter().enumerate() {
            let e = cell_edges[i];
            let r_end = (p.row + p.rowspan).min(num_rows);
            let c_end = (p.col + p.colspan).min(num_cols);
            for edge in &mut h_edges[r_end][p.col..c_end] {
                edge.merge(e[2], EdgeOwner::Cell(i, 2));
            }
            for row in &mut v_edges[p.row..r_end] {
                row[c_end].merge(e[1], EdgeOwner::Cell(i, 1));
            }
        }
        for (i, p) in placements.iter().enumerate() {
            let e = cell_edges[i];
            let r_end = (p.row + p.rowspan).min(num_rows);
            let c_end = (p.col + p.colspan).min(num_cols);
            for edge in &mut h_edges[p.row][p.col..c_end] {
                edge.merge(e[0], EdgeOwner::Cell(i, 0));
            }
            for row in &mut v_edges[p.row..r_end] {
                row[p.col].merge(e[3], EdgeOwner::Cell(i, 3));
            }
        }
        // Merge table outer borders after cells so cells win on equal width+style
        // (CSS 2.1 §17.6.2.1), while strictly wider/higher-priority table borders win.
        for c in 0..num_cols {
            h_edges[0][c].merge(table_borders[0], EdgeOwner::Table);
            h_edges[num_rows][c].merge(table_borders[2], EdgeOwner::Table);
        }
        for row in &mut v_edges {
            row[0].merge(table_borders[3], EdgeOwner::Table);
            row[num_cols].merge(table_borders[1], EdgeOwner::Table);
        }

        // Compute table outer paint borders (only sides where table border won).
        for c in 0..num_cols {
            perimeter[0] = perimeter[0].max(h_edges[0][c].resolved_width() * 0.5);
            perimeter[2] = perimeter[2].max(h_edges[num_rows][c].resolved_width() * 0.5);
            if h_edges[0][c].owner == EdgeOwner::Table {
                table_paint_border[0] = table_paint_border[0].max(h_edges[0][c].resolved_width());
            }
            if h_edges[num_rows][c].owner == EdgeOwner::Table {
                table_paint_border[2] =
                    table_paint_border[2].max(h_edges[num_rows][c].resolved_width());
            }
        }
        for row in &mut v_edges {
            perimeter[1] = perimeter[1].max(row[num_cols].resolved_width() * 0.5);
            perimeter[3] = perimeter[3].max(row[0].resolved_width() * 0.5);
            if row[num_cols].owner == EdgeOwner::Table {
                table_paint_border[1] = table_paint_border[1].max(row[num_cols].resolved_width());
            }
            if row[0].owner == EdgeOwner::Table {
                table_paint_border[3] = table_paint_border[3].max(row[0].resolved_width());
            }
        }

        for (i, p) in placements.iter().enumerate() {
            let r_end = (p.row + p.rowspan).min(num_rows);
            let c_end = (p.col + p.colspan).min(num_cols);
            let mut l_top = 0.0_f32;
            let mut l_bot = 0.0_f32;
            let mut p_top = 0.0_f32;
            let mut p_bot = 0.0_f32;
            for c in p.col..c_end {
                let top = h_edges[p.row][c];
                l_top = l_top.max(top.resolved_width() * 0.5);
                if top.owner == EdgeOwner::Cell(i, 0) {
                    p_top = p_top.max(top.resolved_width());
                }
                let bot = h_edges[r_end][c];
                l_bot = l_bot.max(bot.resolved_width() * 0.5);
                if bot.owner == EdgeOwner::Cell(i, 2) {
                    p_bot = p_bot.max(bot.resolved_width());
                }
            }
            let mut l_left = 0.0_f32;
            let mut l_right = 0.0_f32;
            let mut p_left = 0.0_f32;
            let mut p_right = 0.0_f32;
            for row in &mut v_edges[p.row..r_end] {
                let left = row[p.col];
                l_left = l_left.max(left.resolved_width() * 0.5);
                if left.owner == EdgeOwner::Cell(i, 3) {
                    p_left = p_left.max(left.resolved_width());
                }
                let right = row[c_end];
                l_right = l_right.max(right.resolved_width() * 0.5);
                if right.owner == EdgeOwner::Cell(i, 1) {
                    p_right = p_right.max(right.resolved_width());
                }
            }
            cell_layout_borders[i] = Some([l_top, l_right, l_bot, l_left]);
            cell_paint_borders[i] = Some([p_top, p_right, p_bot, p_left]);
        }
    }

    Borders {
        layout: cell_layout_borders,
        paint: cell_paint_borders,
        outer: table_paint_border,
        perimeter,
    }
}
