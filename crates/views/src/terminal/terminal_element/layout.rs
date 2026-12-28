use crate::terminal::model::{
    Cell, Color, NamedColor, Range, TerminalBounds, TerminalColors, get_color_at_index,
    is_default_background_color, rgba_color,
};
use gpui::{
    App, Bounds, Hsla, Pixels, Point as GpuiPoint, ShapedLine, TextRun, Window, fill, point, px,
    size,
};

use super::LayoutState;

/// 高亮行的一个像素段（本地实现，替代 `editor::HighlightedRangeLine`）。
struct HighlightedRangeLine {
    start_x: Pixels,
    end_x: Pixels,
}

#[derive(Copy, Clone, Debug, Default)]
pub(super) struct LayoutPoint {
    pub(super) line: i32,
    pub(super) column: i32,
}

impl LayoutPoint {
    pub(super) fn new(line: i32, column: i32) -> Self {
        Self { line, column }
    }
}

/// A batched text run that combines multiple adjacent cells with the same style,
/// then shapes once into a cached [`ShapedTextRun`].
#[derive(Debug)]
pub(super) struct BatchedTextRun {
    pub(super) start_point: LayoutPoint,
    pub(super) text: String,
    pub(super) cell_count: usize,
    pub(super) style: TextRun,
}

impl BatchedTextRun {
    pub(super) fn new_from_char(start_point: LayoutPoint, c: char, style: TextRun) -> Self {
        let mut text = String::with_capacity(64);
        text.push(c);
        BatchedTextRun {
            start_point,
            text,
            cell_count: 1,
            style,
        }
    }

    pub(super) fn can_append(&self, other_style: &TextRun) -> bool {
        self.style.font == other_style.font
            && self.style.color == other_style.color
            && self.style.background_color == other_style.background_color
            && self.style.underline == other_style.underline
            && self.style.strikethrough == other_style.strikethrough
    }

    pub(super) fn append_char(&mut self, c: char) {
        self.append_char_internal(c, true);
    }

    pub(super) fn append_zero_width_chars(&mut self, chars: &[char]) {
        for &c in chars {
            self.append_char_internal(c, false);
        }
    }

    fn append_char_internal(&mut self, c: char, counts_cell: bool) {
        self.text.push(c);
        if counts_cell {
            self.cell_count += 1;
        }
        self.style.len += c.len_utf8();
    }

    pub(super) fn shape(
        self,
        font_size: Pixels,
        cell_width: Pixels,
        window: &mut Window,
    ) -> ShapedTextRun {
        let line = window.text_system().shape_line(
            self.text.into(),
            font_size,
            std::slice::from_ref(&self.style),
            Some(cell_width),
        );
        ShapedTextRun {
            start_point: self.start_point,
            line,
        }
    }
}

/// 预先整形并缓存的文本 run，`paint` 阶段零分配直接绘制。
pub(super) struct ShapedTextRun {
    start_point: LayoutPoint,
    line: ShapedLine,
}

impl ShapedTextRun {
    pub(super) fn paint(
        &self,
        origin: GpuiPoint<Pixels>,
        dimensions: &TerminalBounds,
        window: &mut Window,
        cx: &mut App,
    ) {
        let pos = GpuiPoint::new(
            origin.x + self.start_point.column as f32 * dimensions.cell_width,
            origin.y + self.start_point.line as f32 * dimensions.line_height,
        );

        if let Err(error) = self.line.paint(
            pos,
            dimensions.line_height,
            gpui::TextAlign::Left,
            None,
            window,
            cx,
        ) {
            log::error!("failed to paint text run: {error}");
        }
    }
}

/// Block element glyphs are painted on a subcell grid: each terminal cell is
/// divided into 8 columns (for eighth blocks) and 24 lines (LCM of the 8-way
/// splits of eighth blocks and the 3-way splits of sextants).
pub(super) const BLOCK_SUBCELL_COLUMNS: i32 = 8;
pub(super) const BLOCK_SUBCELL_LINES: i32 = 24;

#[derive(Clone, Debug)]
pub(super) struct BlockElementLayoutRect {
    pub(super) point: LayoutPoint,
    pub(super) num_of_columns: usize,
    pub(super) num_of_lines: usize,
    pub(super) color: Hsla,
}

impl BlockElementLayoutRect {
    pub(super) fn new(
        point: LayoutPoint,
        num_of_columns: usize,
        num_of_lines: usize,
        color: Hsla,
    ) -> Self {
        Self {
            point,
            num_of_columns,
            num_of_lines,
            color,
        }
    }

    pub(super) fn paint(
        &self,
        origin: GpuiPoint<Pixels>,
        dimensions: &TerminalBounds,
        window: &mut Window,
    ) {
        let subcell_width = dimensions.cell_width / BLOCK_SUBCELL_COLUMNS as f32;
        let subcell_height = dimensions.line_height / BLOCK_SUBCELL_LINES as f32;
        let position = point(
            origin.x + self.point.column as f32 * subcell_width,
            origin.y + self.point.line as f32 * subcell_height,
        );
        let size = size(
            subcell_width * self.num_of_columns as f32,
            subcell_height * self.num_of_lines as f32,
        );

        window.paint_quad(fill(Bounds::new(position, size), self.color));
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct LayoutRect {
    pub(super) point: LayoutPoint,
    pub(super) num_of_cells: usize,
    pub(super) color: Hsla,
}

impl LayoutRect {
    pub(super) fn new(point: LayoutPoint, num_of_cells: usize, color: Hsla) -> LayoutRect {
        LayoutRect {
            point,
            num_of_cells,
            color,
        }
    }

    pub(super) fn paint(
        &self,
        origin: GpuiPoint<Pixels>,
        dimensions: &TerminalBounds,
        window: &mut Window,
    ) {
        let position = {
            let layout_point = self.point;
            point(
                (origin.x + layout_point.column as f32 * dimensions.cell_width).floor(),
                origin.y + layout_point.line as f32 * dimensions.line_height,
            )
        };
        let size = point(
            (dimensions.cell_width * self.num_of_cells as f32).ceil(),
            dimensions.line_height,
        )
        .into();

        window.paint_quad(fill(Bounds::new(position, size), self.color));
    }
}

/// Represents a rectangular region with a specific color on a logical grid.
#[derive(Debug, Clone)]
pub(super) struct BackgroundRegion {
    pub(super) start_line: i32,
    pub(super) start_col: i32,
    pub(super) end_line: i32,
    pub(super) end_col: i32,
    pub(super) color: Hsla,
}

impl BackgroundRegion {
    pub(super) fn with_extents(
        start_line: i32,
        start_col: i32,
        end_line: i32,
        end_col: i32,
        color: Hsla,
    ) -> Self {
        BackgroundRegion {
            start_line,
            start_col,
            end_line,
            end_col,
            color,
        }
    }
}

fn hsla_key(color: Hsla) -> (u32, u32, u32, u32) {
    (
        color.h.to_bits(),
        color.s.to_bits(),
        color.l.to_bits(),
        color.a.to_bits(),
    )
}

/// Merge adjacent grid regions in O(N log N) using a horizontal sweep followed by a vertical sweep.
pub(super) fn merge_background_regions(
    mut regions: Vec<BackgroundRegion>,
) -> Vec<BackgroundRegion> {
    if regions.len() <= 1 {
        return regions;
    }

    // Pass 1: merge horizontally adjacent regions sharing the same row span and color.
    regions.sort_unstable_by_key(|r| (hsla_key(r.color), r.start_line, r.end_line, r.start_col));
    let mut horizontal: Vec<BackgroundRegion> = Vec::with_capacity(regions.len());
    for region in regions {
        if let Some(last) = horizontal.last_mut()
            && last.color == region.color
            && last.start_line == region.start_line
            && last.end_line == region.end_line
            && last.end_col + 1 == region.start_col
        {
            last.end_col = region.end_col;
        } else {
            horizontal.push(region);
        }
    }

    if horizontal.len() <= 1 {
        return horizontal;
    }

    // Pass 2: merge vertically adjacent regions sharing the same column span and color.
    horizontal.sort_unstable_by_key(|r| (hsla_key(r.color), r.start_col, r.end_col, r.start_line));
    let mut merged: Vec<BackgroundRegion> = Vec::with_capacity(horizontal.len());
    for region in horizontal {
        if let Some(last) = merged.last_mut()
            && last.color == region.color
            && last.start_col == region.start_col
            && last.end_col == region.end_col
            && last.end_line + 1 == region.start_line
        {
            last.end_line = region.end_line;
        } else {
            merged.push(region);
        }
    }

    merged
}

/// 把高亮范围转换为逐行像素段并绘制（替代 Zed 的 `editor::HighlightedRange`）。
pub(super) fn paint_highlighted_ranges(
    ranges: &[(Range, Hsla)],
    layout: &LayoutState,
    origin: GpuiPoint<Pixels>,
    window: &mut Window,
) {
    for (range, color) in ranges {
        let Some((start_y, lines)) = to_highlighted_range_lines(range, layout, origin) else {
            continue;
        };
        for (index, line) in lines.iter().enumerate() {
            let width = line.end_x - line.start_x;
            if width <= px(0.) {
                continue;
            }
            let y = start_y + index as f32 * layout.dimensions.line_height;
            window.paint_quad(fill(
                Bounds::new(
                    point(line.start_x, y),
                    size(width, layout.dimensions.line_height),
                ),
                *color,
            ));
        }
    }
}

/// 把 (start, end) 范围转换为视口内的逐行像素段。
fn to_highlighted_range_lines(
    range: &Range,
    layout: &LayoutState,
    origin: GpuiPoint<Pixels>,
) -> Option<(Pixels, Vec<HighlightedRangeLine>)> {
    let display_offset = i32::try_from(layout.display_offset).unwrap_or(i32::MAX);
    let unclamped_start_line = range.start().line.saturating_add(display_offset);
    let unclamped_start_column = range.start().column;
    let unclamped_end_line = range.end().line.saturating_add(display_offset);
    let unclamped_end_column = range.end().column;

    let last_line = layout.dimensions.num_lines().saturating_sub(1) as i32;
    if unclamped_end_line < 0 || unclamped_start_line > last_line {
        return None;
    }

    let clamped_start_line = unclamped_start_line.max(0) as usize;
    let clamped_end_line = unclamped_end_line.min(last_line) as usize;
    let start_y = origin.y + clamped_start_line as f32 * layout.dimensions.line_height;

    let mut highlighted_range_lines = Vec::new();
    for line in clamped_start_line..=clamped_end_line {
        let mut line_start = 0;
        let mut line_end = layout.dimensions.num_columns();

        if line == clamped_start_line && unclamped_start_line >= 0 {
            line_start = unclamped_start_column;
        }
        if line == clamped_end_line && unclamped_end_line <= last_line {
            line_end = unclamped_end_column + 1;
        }

        highlighted_range_lines.push(HighlightedRangeLine {
            start_x: origin.x + line_start as f32 * layout.dimensions.cell_width,
            end_x: origin.x + line_end as f32 * layout.dimensions.cell_width,
        });
    }

    Some((start_y, highlighted_range_lines))
}

/// Converts a 2, 8, or 24 bit color ANSI color to the GPUI equivalent.
pub fn convert_color(fg: &Color, colors: &TerminalColors) -> Hsla {
    match fg {
        Color::Named(named) => named_color(*named, colors),
        Color::Spec(rgb) => rgba_color(rgb.r, rgb.g, rgb.b),
        Color::Indexed(i) => get_color_at_index(*i as usize, colors),
    }
}

fn named_color(named: NamedColor, colors: &TerminalColors) -> Hsla {
    use NamedColor::*;
    match named {
        Black => colors.terminal_ansi_black,
        Red => colors.terminal_ansi_red,
        Green => colors.terminal_ansi_green,
        Yellow => colors.terminal_ansi_yellow,
        Blue => colors.terminal_ansi_blue,
        Magenta => colors.terminal_ansi_magenta,
        Cyan => colors.terminal_ansi_cyan,
        White => colors.terminal_ansi_white,
        BrightBlack => colors.terminal_ansi_bright_black,
        BrightRed => colors.terminal_ansi_bright_red,
        BrightGreen => colors.terminal_ansi_bright_green,
        BrightYellow => colors.terminal_ansi_bright_yellow,
        BrightBlue => colors.terminal_ansi_bright_blue,
        BrightMagenta => colors.terminal_ansi_bright_magenta,
        BrightCyan => colors.terminal_ansi_bright_cyan,
        BrightWhite => colors.terminal_ansi_bright_white,
        DimBlack => colors.terminal_ansi_dim_black,
        DimRed => colors.terminal_ansi_dim_red,
        DimGreen => colors.terminal_ansi_dim_green,
        DimYellow => colors.terminal_ansi_dim_yellow,
        DimBlue => colors.terminal_ansi_dim_blue,
        DimMagenta => colors.terminal_ansi_dim_magenta,
        DimCyan => colors.terminal_ansi_dim_cyan,
        DimWhite => colors.terminal_ansi_dim_white,
        Foreground => colors.terminal_foreground,
        Background => colors.terminal_background,
        Cursor => colors.terminal_foreground,
        BrightForeground => colors.terminal_bright_foreground,
        DimForeground => colors.terminal_foreground,
    }
}

/// 判断 cell 是否为“空白”（空格 + 默认背景 + 无样式）。
pub fn is_blank(cell: &Cell) -> bool {
    if cell.character() != ' ' {
        return false;
    }

    if !is_default_background_color(cell.background()) {
        return false;
    }

    if cell.hyperlink().is_some() {
        return false;
    }

    if cell.has_visible_style_modifier() {
        return false;
    }

    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::hsla;

    #[test]
    fn merge_background_regions_merges_horizontal_then_vertical_in_two_passes() {
        let red = hsla(0.0, 1.0, 0.5, 1.0);
        let blue = hsla(0.6, 1.0, 0.5, 1.0);
        let regions = vec![
            // 2x2 block of red subcells (out of order)
            BackgroundRegion::with_extents(1, 1, 1, 1, red),
            BackgroundRegion::with_extents(0, 0, 0, 0, red),
            BackgroundRegion::with_extents(0, 1, 0, 1, red),
            BackgroundRegion::with_extents(1, 0, 1, 0, red),
            // Separate blue cell adjacent to red must not merge
            BackgroundRegion::with_extents(0, 2, 0, 2, blue),
        ];

        let merged = merge_background_regions(regions);
        assert_eq!(merged.len(), 2);
        assert!(merged.iter().any(|r| {
            r.color == red
                && r.start_line == 0
                && r.end_line == 1
                && r.start_col == 0
                && r.end_col == 1
        }));
        assert!(merged.iter().any(|r| {
            r.color == blue
                && r.start_line == 0
                && r.end_line == 0
                && r.start_col == 2
                && r.end_col == 2
        }));
    }
}
