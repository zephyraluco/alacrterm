use gpui::{
    AbsoluteLength, App, Bounds, Hsla, Pixels, Point as GpuiPoint, TextRun, Window, fill, point,
    px, size,
};
use terminal::{
    Cell, Color, NamedColor, Range, TerminalBounds, TerminalColors, get_color_at_index,
    is_default_background_color, rgba_color,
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

/// A batched text run that combines multiple adjacent cells with the same style.
#[derive(Debug)]
pub(super) struct BatchedTextRun {
    pub(super) start_point: LayoutPoint,
    pub(super) text: String,
    pub(super) cell_count: usize,
    pub(super) style: TextRun,
    pub(super) font_size: AbsoluteLength,
}

impl BatchedTextRun {
    pub(super) fn new_from_char(
        start_point: LayoutPoint,
        c: char,
        style: TextRun,
        font_size: AbsoluteLength,
    ) -> Self {
        let mut text = String::with_capacity(100);
        text.push(c);
        BatchedTextRun {
            start_point,
            text,
            cell_count: 1,
            style,
            font_size,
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

        if let Err(error) = window
            .text_system()
            .shape_line(
                self.text.clone().into(),
                self.font_size.to_pixels(window.rem_size()),
                std::slice::from_ref(&self.style),
                Some(dimensions.cell_width),
            )
            .paint(
                pos,
                dimensions.line_height,
                gpui::TextAlign::Left,
                None,
                window,
                cx,
            )
        {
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
    pub(super) fn new(line: i32, col: i32, color: Hsla) -> Self {
        BackgroundRegion {
            start_line: line,
            start_col: col,
            end_line: line,
            end_col: col,
            color,
        }
    }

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

    fn can_merge_with(&self, other: &BackgroundRegion) -> bool {
        if self.color != other.color {
            return false;
        }

        if self.start_line == other.start_line && self.end_line == other.end_line {
            return self.end_col + 1 == other.start_col || other.end_col + 1 == self.start_col;
        }

        if self.start_col == other.start_col && self.end_col == other.end_col {
            return self.end_line + 1 == other.start_line || other.end_line + 1 == self.start_line;
        }

        false
    }

    fn merge_with(&mut self, other: &BackgroundRegion) {
        self.start_line = self.start_line.min(other.start_line);
        self.start_col = self.start_col.min(other.start_col);
        self.end_line = self.end_line.max(other.end_line);
        self.end_col = self.end_col.max(other.end_col);
    }
}

/// Merge grid regions to minimize the number of rectangles.
pub(super) fn merge_background_regions(regions: Vec<BackgroundRegion>) -> Vec<BackgroundRegion> {
    if regions.is_empty() {
        return regions;
    }

    let mut merged = regions;
    let mut changed = true;

    while changed {
        changed = false;
        let mut i = 0;

        while i < merged.len() {
            let mut j = i + 1;
            while j < merged.len() {
                if merged[i].can_merge_with(&merged[j]) {
                    let other = merged.remove(j);
                    merged[i].merge_with(&other);
                    changed = true;
                } else {
                    j += 1;
                }
            }
            i += 1;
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

    if unclamped_end_line < 0 || unclamped_start_line > layout.dimensions.num_lines() as i32 {
        return None;
    }

    let clamped_start_line = unclamped_start_line.max(0) as usize;
    let clamped_end_line = unclamped_end_line.min(layout.dimensions.num_lines() as i32) as usize;
    let start_y = origin.y + clamped_start_line as f32 * layout.dimensions.line_height;

    let mut highlighted_range_lines = Vec::new();
    for line in clamped_start_line..=clamped_end_line {
        let mut line_start = 0;
        let mut line_end = layout.dimensions.num_columns();

        if line == clamped_start_line && unclamped_start_line >= 0 {
            line_start = unclamped_start_column;
        }
        if line == clamped_end_line && unclamped_end_line <= layout.dimensions.num_lines() as i32 {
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
