//! 高性能终端渲染核心。
//!
//! 从 Zed 的 `crates/terminal_view/src/terminal_element.rs` 移植并精简而来：
//!
//! **保留的渲染功能**
//! - `layout_grid`：cell 网格 → 批量文本 run / 背景矩形 / 块字符矩形
//! - `BatchedTextRun`：连续同风格 cell 合并为一次整形、一次绘制
//! - `merge_background_regions`：背景矩形合并（减少 GPU quad 提交）
//! - 块字符 subcell 网格（8 列 × 24 行）：`█▀▄▌`、sextant、quadrant、shade、Powerline
//! - APCA 最小对比度调整（`ensure_minimum_contrast`）
//! - 光标渲染（Block / Underline / Bar / Hollow）与 IME 组合文本
//! - 选择 / 搜索高亮、视口裁剪（content_mask）、设备像素对齐
//!
//! **删除的 Zed 依赖**
//! - `editor`（CursorLayout / HighlightedRange / BlinkManager）
//! - `ui` / `theme` / `theme_settings` / `settings` / `workspace` / `project`
//!
//! **替代实现**
//! - 光标与高亮直接用 `window.paint_quad` 绘制
//! - APCA 对比度移植到 `crate::terminal::contrast`（仅依赖 gpui `Hsla`）
//! - 主题色使用 `crate::terminal::model::TerminalColors`（本地定义）

mod block_chars;
mod cursor;
mod input_handler;
mod layout;

use std::collections::HashMap;
use std::hash::{Hash as _, Hasher};
use std::mem;
use std::rc::Rc;
use std::sync::Arc;

use crate::terminal::model::{
    Cell, Color, CursorShape, IndexedCell, Modes, Range, Terminal, TerminalBounds, TerminalColors,
    is_app_chosen_exact_color, is_default_background_color,
};
use cursor::{CursorKind, CursorLayout, DisplayCursor};
use gpui::{
    App, Bounds, ContentMask, Context, DispatchPhase, Element, ElementId, Entity, FocusHandle,
    Font, FontFeatures, FontStyle, FontWeight, GlobalElementId, HighlightStyle, Hitbox, Hsla,
    InspectorElementId, InteractiveElement, Interactivity, LayoutId, Length, ModifiersChangedEvent,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point as GpuiPoint,
    ShapedLine, SharedString, StatefulInteractiveElement, StrikethroughStyle, TextRun, TextStyle,
    UnderlineStyle, WhiteSpace, Window, fill, hsla, point, px, relative, size,
};
use input_handler::TerminalInputHandler;
use layout::{
    BatchedTextRun, BlockElementLayoutRect, LayoutPoint, LayoutRect, ShapedTextRun,
    paint_highlighted_ranges,
};
pub use layout::{convert_color, is_blank};

use crate::terminal::{TerminalView, contrast::ensure_minimum_contrast};

/// 终端渲染设置（本地定义，替代 Zed 的 `TerminalSettings` + `ThemeSettings`）。
#[derive(Clone)]
pub struct TerminalRenderSettings {
    pub suggestions: crate::terminal::SuggestionSettings,
    pub font_family: SharedString,
    pub font_size: Pixels,
    pub font_weight: FontWeight,
    /// 行高 = 字号 × 该系数
    pub line_height_multiplier: f32,
    /// APCA 最小对比度（0 表示关闭）
    pub minimum_contrast: f32,
    pub cursor_shape: CursorShape,
    /// 聚焦时光标是否闪烁
    pub cursor_blinks: bool,
    pub colors: TerminalColors,
    /// 选择高亮色（半透明）
    pub selection_color: Hsla,
    /// 搜索匹配高亮色（半透明）
    pub search_match_color: Hsla,
    /// 超链接颜色
    pub link_color: Hsla,
}

impl Default for TerminalRenderSettings {
    fn default() -> Self {
        Self {
            suggestions: Default::default(),
            font_family: "JetBrainsMono Nerd Font".into(),
            font_size: px(15.0),
            font_weight: FontWeight::default(),
            line_height_multiplier: 1.3,
            minimum_contrast: 45.0,
            cursor_shape: CursorShape::Block,
            cursor_blinks: true,
            colors: TerminalColors::dark(),
            selection_color: hsla(0.6, 0.5, 0.55, 0.45),
            search_match_color: hsla(0.12, 0.9, 0.5, 0.35),
            link_color: hsla(0.58, 0.9, 0.62, 1.0),
        }
    }
}

type GridLayout = (
    Vec<LayoutRect>,
    Vec<ShapedTextRun>,
    Vec<BlockElementLayoutRect>,
);

const CONTRAST_CACHE_LIMIT: usize = 512;

#[derive(Default)]
pub(in crate::terminal) struct GridCache {
    settings: Option<Arc<TerminalRenderSettings>>,
    generation: Option<u64>,
    link: Option<Range>,
    clip: Option<Bounds<Pixels>>,
    bounds: Option<Bounds<Pixels>>,
    cell_width: Option<Pixels>,
    rem_size: Option<Pixels>,
    scale_factor: Option<f32>,
    /// 当前可见行列表 `(display_line, row_relative_layout)`，同帧或同 generation 时直接复用。
    visible_rows: Rc<Vec<(i32, Rc<GridLayout>)>>,
    visible_hashes: Vec<u64>,
    /// 按行内容哈希索引的行级布局池（跨滚轮滚动与流式输出复用未变行）。
    row_pool: HashMap<u64, Vec<CachedRow>>,
    /// APCA 最小对比度配色缓存 `(fg_bits, bg_bits) -> 调整后前景色`。
    contrast_cache: HashMap<(u128, u128), Hsla>,
    cursor: Option<CachedCursorText>,
}
struct CachedRow {
    cells: Vec<(usize, Cell)>,
    row_link: Option<(usize, usize)>,
    layout: Rc<GridLayout>,
}
impl CachedRow {
    fn matches(&self, cells: &[IndexedCell], row_link: Option<(usize, usize)>) -> bool {
        self.row_link == row_link
            && self.cells.len() == cells.len()
            && self
                .cells
                .iter()
                .zip(cells)
                .all(|((col, cell), ic)| *col == ic.point.column && cell == &ic.cell)
    }
}
struct CachedCursorText {
    ch: char,
    font_size: Pixels,
    color: Hsla,
    line: Rc<ShapedLine>,
}

/// The information generated during layout that is necessary for painting.
pub struct LayoutState {
    hitbox: Hitbox,
    grids: Rc<Vec<(i32, Rc<GridLayout>)>>,
    relative_highlighted_ranges: Vec<(Range, Hsla)>,
    cursor: Option<CursorLayout>,
    ime_cursor_bounds: Option<Bounds<Pixels>>,
    background_color: Hsla,
    dimensions: TerminalBounds,
    mode: Modes,
    display_offset: usize,
    base_text_style: TextStyle,
}

/// The GPUI element that paints the terminal.
pub struct TerminalElement {
    terminal: Entity<Terminal>,
    terminal_view: Entity<TerminalView>,
    focus: FocusHandle,
    focused: bool,
    cursor_visible: bool,
    interactivity: Interactivity,
    settings: Arc<TerminalRenderSettings>,
}

impl InteractiveElement for TerminalElement {
    fn interactivity(&mut self) -> &mut Interactivity {
        &mut self.interactivity
    }
}

impl StatefulInteractiveElement for TerminalElement {}

impl TerminalElement {
    pub fn new(
        terminal: Entity<Terminal>,
        terminal_view: Entity<TerminalView>,
        focus: FocusHandle,
        focused: bool,
        cursor_visible: bool,
        settings: Arc<TerminalRenderSettings>,
    ) -> TerminalElement {
        TerminalElement {
            terminal,
            terminal_view,
            focused,
            focus: focus.clone(),
            cursor_visible,
            interactivity: Default::default(),
            settings,
        }
        .track_focus(&focus)
    }

    /// 把单行网格 cell 转换为行内相对坐标（`line = 0`）的三类图元：
    /// 背景矩形、预整形文本 run、块字符矩形。
    #[allow(clippy::too_many_arguments)]
    fn layout_row(
        cells: &[IndexedCell],
        text_style: &TextStyle,
        font_size_px: Pixels,
        cell_width: Pixels,
        hyperlink: Option<(HighlightStyle, (usize, usize))>,
        minimum_contrast: f32,
        colors: &TerminalColors,
        contrast_cache: &mut HashMap<(u128, u128), Hsla>,
        window: &mut Window,
    ) -> GridLayout {
        let estimated_runs = (cells.len() / 10).max(1);
        let mut shaped_runs = Vec::with_capacity(estimated_runs);
        let mut rects: Vec<LayoutRect> = Vec::new();
        let mut block_element_regions = Vec::new();
        let mut current_batch: Option<BatchedTextRun> = None;
        let mut previous_cell_had_extras = false;

        for ic in cells {
            let column = ic.point.column;
            let cell = &ic.cell;
            let mut fg = cell.foreground();
            let mut bg = cell.background();
            if cell.is_inverse() {
                mem::swap(&mut fg, &mut bg);
            }

            // Collect non-default background rects in a single O(N) pass.
            if !is_default_background_color(bg) {
                let color = convert_color(&bg, colors);
                let col = column as i32;

                if let Some(last_rect) = rects.last_mut()
                    && last_rect.color == color
                    && last_rect.point.column + last_rect.num_of_cells as i32 == col
                {
                    last_rect.num_of_cells += 1;
                } else {
                    rects.push(LayoutRect::new(LayoutPoint::new(0, col), 1, color));
                }
            }

            // Skip wide character spacers - they're just placeholders for the second cell of wide characters
            if cell.is_wide_char_spacer() {
                continue;
            }

            // Skip spaces that follow cells with extras (emoji variation sequences)
            if cell.character() == ' ' && previous_cell_had_extras {
                previous_cell_had_extras = false;
                continue;
            }
            previous_cell_had_extras = matches!(cell.zerowidth(), Some(chars) if !chars.is_empty());

            if !is_blank(cell) {
                let cell_style = TerminalElement::cell_style(
                    column,
                    cell,
                    (fg, bg),
                    colors,
                    text_style,
                    hyperlink,
                    minimum_contrast,
                    contrast_cache,
                );

                let cell_point = LayoutPoint::new(0, column as i32);
                if block_chars::collect_block_element_regions(
                    cell_point,
                    cell.character(),
                    cell_style.color,
                    &mut block_element_regions,
                ) {
                    if let Some(batch) = current_batch.take() {
                        shaped_runs.push(batch.shape(font_size_px, cell_width, window));
                    }
                    continue;
                }

                let zero_width_chars = cell.zerowidth();

                if let Some(ref mut batch) = current_batch {
                    if batch.can_append(&cell_style)
                        && batch.start_point.column + batch.cell_count as i32 == cell_point.column
                    {
                        batch.append_char(cell.character());
                        if let Some(chars) = zero_width_chars {
                            batch.append_zero_width_chars(chars);
                        }
                    } else {
                        let old_batch = current_batch.take().unwrap();
                        shaped_runs.push(old_batch.shape(font_size_px, cell_width, window));
                        let mut new_batch =
                            BatchedTextRun::new_from_char(cell_point, cell.character(), cell_style);
                        if let Some(chars) = zero_width_chars {
                            new_batch.append_zero_width_chars(chars);
                        }
                        current_batch = Some(new_batch);
                    }
                } else {
                    let mut new_batch =
                        BatchedTextRun::new_from_char(cell_point, cell.character(), cell_style);
                    if let Some(chars) = zero_width_chars {
                        new_batch.append_zero_width_chars(chars);
                    }
                    current_batch = Some(new_batch);
                }
            }
        }

        if let Some(batch) = current_batch {
            shaped_runs.push(batch.shape(font_size_px, cell_width, window));
        }

        let block_element_rects =
            block_chars::block_element_regions_to_rects(block_element_regions);

        (rects, shaped_runs, block_element_rects)
    }

    /// Computes the cursor position based on the cursor point and terminal dimensions.
    fn cursor_position(
        cursor_point: DisplayCursor,
        size: TerminalBounds,
    ) -> Option<GpuiPoint<Pixels>> {
        if cursor_point.line < size.num_lines() as i32 {
            // When on pixel boundaries round the origin down
            Some(point(
                (cursor_point.col as f32 * size.cell_width()).floor(),
                (cursor_point.line as f32 * size.line_height()).floor(),
            ))
        } else {
            None
        }
    }

    /// Converts the Alacritty cell styles to GPUI text styles.
    #[allow(clippy::too_many_arguments)]
    fn cell_style(
        column: usize,
        cell: &Cell,
        (fg, bg): (Color, Color),
        colors: &TerminalColors,
        text_style: &TextStyle,
        hyperlink: Option<(HighlightStyle, (usize, usize))>,
        minimum_contrast: f32,
        contrast_cache: &mut HashMap<(u128, u128), Hsla>,
    ) -> TextRun {
        let skip_contrast = is_app_chosen_exact_color(fg);
        let mut fg = convert_color(&fg, colors);
        let bg = convert_color(&bg, colors);

        if !skip_contrast
            && minimum_contrast > 0.0
            && !block_chars::is_decorative_character(cell.character())
        {
            let key = (hsla_bits(fg), hsla_bits(bg));
            if let Some(&adjusted) = contrast_cache.get(&key) {
                fg = adjusted;
            } else {
                let adjusted = ensure_minimum_contrast(fg, bg, minimum_contrast);
                if contrast_cache.len() >= CONTRAST_CACHE_LIMIT {
                    contrast_cache.clear();
                }
                contrast_cache.insert(key, adjusted);
                fg = adjusted;
            }
        }

        // Use a dim multiplier that stays close to the existing Alacritty look.
        if cell.is_dim() {
            fg.a *= 0.7;
        }

        let underline =
            (cell.has_underline() || cell.hyperlink().is_some()).then(|| UnderlineStyle {
                color: Some(fg),
                thickness: Pixels::from(1.0),
                wavy: cell.has_undercurl(),
            });

        let strikethrough = cell.has_strikeout().then(|| StrikethroughStyle {
            color: Some(fg),
            thickness: Pixels::from(1.0),
        });

        let weight = if cell.is_bold() {
            FontWeight::BOLD
        } else {
            text_style.font_weight
        };

        let style = if cell.is_italic() {
            FontStyle::Italic
        } else {
            FontStyle::Normal
        };

        let mut result = TextRun {
            len: cell.character().len_utf8(),
            color: fg,
            background_color: None,
            font: Font {
                weight,
                style,
                ..text_style.font()
            },
            underline,
            strikethrough,
        };

        if let Some((style, (start_col, end_col))) = hyperlink
            && column >= start_col
            && column <= end_col
        {
            if let Some(underline) = style.underline {
                result.underline = Some(underline);
            }

            if let Some(color) = style.color {
                result.color = color;
            }
        }

        result
    }

    fn generic_button_handler<E>(
        connection: Entity<Terminal>,
        focus_handle: FocusHandle,
        steal_focus: bool,
        f: impl Fn(&mut Terminal, &E, &mut Context<Terminal>),
    ) -> impl Fn(&E, &mut Window, &mut App) {
        move |event, window, cx| {
            if steal_focus {
                window.focus(&focus_handle, cx);
            } else if !focus_handle.is_focused(window) {
                return;
            }
            connection.update(cx, |terminal, cx| {
                f(terminal, event, cx);

                cx.notify();
            })
        }
    }

    fn register_mouse_listeners(
        &mut self,
        mode: Modes,
        hitbox: &Hitbox,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus = self.focus.clone();
        let terminal = self.terminal.clone();
        let drag_button = self.terminal_view.read(cx).drag_button.clone();

        window.on_mouse_event({
            let drag_button = drag_button.clone();
            move |_: &MouseDownEvent, phase, _, _| {
                if phase == DispatchPhase::Capture {
                    drag_button.set(None);
                }
            }
        });

        self.interactivity.on_mouse_down(MouseButton::Left, {
            let terminal = terminal.clone();
            let focus = focus.clone();
            let drag_button = drag_button.clone();

            move |e, window, cx| {
                drag_button.set(Some(MouseButton::Left));
                window.focus(&focus, cx);

                terminal.update(cx, |terminal, cx| {
                    terminal.mouse_down(e, cx);
                    cx.notify();
                })
            }
        });

        window.on_mouse_event({
            let terminal = self.terminal.clone();
            let hitbox = hitbox.clone();
            let focus = focus.clone();
            let drag_button = drag_button.clone();
            move |e: &MouseMoveEvent, phase, window, cx| {
                if phase != DispatchPhase::Bubble {
                    return;
                }

                // 只有从本终端按下的手势才能拖选，不能接管从标题栏进入的拖动。
                if e.pressed_button.is_some()
                    && drag_button.get() == e.pressed_button
                    && !cx.has_active_drag()
                    && focus.is_focused(window)
                {
                    let hovered = hitbox.is_hovered(window);

                    terminal.update(cx, |terminal, cx| {
                        if terminal.selection_started() || hovered {
                            terminal.mouse_drag(e, hitbox.bounds, cx);
                            cx.notify();
                        }
                    })
                }

                if hitbox.is_hovered(window) {
                    terminal.update(cx, |terminal, cx| {
                        terminal.mouse_move(e, cx);
                    })
                }
            }
        });

        window.on_mouse_event({
            let drag_button = drag_button.clone();
            let terminal = terminal.clone();
            move |e: &MouseUpEvent, phase, _, cx| {
                if phase == DispatchPhase::Capture && drag_button.get() == Some(e.button) {
                    drag_button.set(None);
                    terminal.update(cx, |terminal, cx| {
                        terminal.mouse_up(e, cx);
                        // Release queues clipboard/link work that sync drains during prepaint.
                        cx.notify();
                    });
                }
            }
        });
        let middle_drag = drag_button.clone();
        let mouse_mode = mode.intersects(Modes::MOUSE_MODE);
        self.interactivity.on_mouse_down(
            MouseButton::Middle,
            TerminalElement::generic_button_handler(
                terminal.clone(),
                focus.clone(),
                true,
                move |terminal, e, cx| {
                    if mouse_mode {
                        middle_drag.set(Some(MouseButton::Middle));
                    }
                    terminal.mouse_down(e, cx);
                },
            ),
        );

        self.interactivity.on_scroll({
            let terminal_view = self.terminal_view.clone();
            move |e, _window, cx| {
                terminal_view.update(cx, |terminal_view, cx| {
                    terminal_view.scroll_wheel(e, cx);
                    cx.notify();
                });
            }
        });

        // Mouse mode handlers:
        // All mouse modes need the extra click handlers
        if mode.intersects(Modes::MOUSE_MODE) {
            let drag_start = drag_button;
            self.interactivity.on_mouse_down(
                MouseButton::Right,
                TerminalElement::generic_button_handler(
                    terminal,
                    focus,
                    true,
                    move |terminal, e, cx| {
                        drag_start.set(Some(MouseButton::Right));
                        terminal.mouse_down(e, cx);
                    },
                ),
            );
        }
    }
}

impl Element for TerminalElement {
    type RequestLayoutState = ();
    type PrepaintState = LayoutState;

    fn id(&self) -> Option<ElementId> {
        self.interactivity.element_id.clone()
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        // 独立终端：高度撑满父容器
        let height: Length = relative(1.).into();

        let layout_id = self.interactivity.request_layout(
            global_id,
            inspector_id,
            window,
            cx,
            |mut style, window, cx| {
                style.size.width = relative(1.).into();
                style.size.height = height;

                window.request_layout(style, None, cx)
            },
        );
        (layout_id, ())
    }

    fn prepaint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let settings = self.settings.clone();
        self.interactivity.prepaint(
            global_id,
            inspector_id,
            bounds,
            bounds.size,
            window,
            cx,
            |_, _, hitbox, window, cx| {
                let hitbox = hitbox.unwrap();
                let colors = settings.colors.clone();
                let font_size = settings.font_size;
                let scale_factor = window.scale_factor().max(1.0);
                let raw_line_height = f32::from(font_size) * settings.line_height_multiplier;
                let (line_height, snapped_height, padding) =
                    snapped_grid_metrics(bounds.size.height, raw_line_height, scale_factor);

                let text_style = TextStyle {
                    font_family: settings.font_family.clone(),
                    font_features: FontFeatures::disable_ligatures(),
                    font_weight: settings.font_weight,
                    font_fallbacks: None,
                    font_size: font_size.into(),
                    font_style: FontStyle::Normal,
                    line_height: line_height.into(),
                    background_color: Some(colors.terminal_background),
                    white_space: WhiteSpace::Normal,
                    // These are going to be overridden per-cell
                    color: colors.terminal_foreground,
                    ..Default::default()
                };

                let text_system = window.text_system();
                let font_id = text_system.resolve_font(&text_style.font());
                let cell_width = text_system.advance(font_id, font_size, 'm').unwrap().width;

                let mut grid_size = bounds.size;
                // https://github.com/zed-industries/zed/issues/2750
                // 1 列宽时渲染 🦀 会让 alacritty 出错（上游同样在视图层钳制）
                if grid_size.width < cell_width * 2.0 {
                    grid_size.width = cell_width * 2.0;
                }
                let mut origin = bounds.origin;

                // 独立终端：行高与可用高度按设备像素对齐；「底部锚定」时把不足一行的
                // padding 加在网格**顶部**，否则顶端固定（同 zed 上游 prepaint，那边
                // 整段包在 `TerminalMode::Standalone` 里）。锚定条件见下：ALT_SCREEN，
                // 或停在最新内容且视口最后一行被占用 —— 后者不能省，否则短内容时余量
                // 会随窗口高度上下移动。见 `docs/architecture.md`「终端运行与渲染」。
                {
                    let should_anchor_to_bottom = {
                        let content = self.terminal.read(cx).last_content();
                        content.mode.contains(Modes::ALT_SCREEN)
                            || (content.scrolled_to_bottom && content.bottom_row_occupied)
                    };

                    grid_size.height = snapped_height;
                    if should_anchor_to_bottom {
                        origin.y += padding;
                    }
                }

                // Snap to device pixels to avoid subpixel jitter while resizing.
                // Terminal rendering is grid-based; allowing fractional origins can cause the
                // glyph rasterization to shift between frames, which looks like flicker.
                let snap_px = |value: Pixels| {
                    Pixels::from((f32::from(value) * scale_factor).floor() / scale_factor)
                };
                origin.x = snap_px(origin.x);
                origin.y = snap_px(origin.y);

                let dimensions = TerminalBounds::new(
                    line_height,
                    cell_width,
                    Bounds {
                        origin,
                        size: grid_size,
                    },
                );

                let background_color = colors.terminal_background;

                self.terminal.update(cx, |terminal, cx| {
                    terminal.set_size(dimensions);
                    terminal.sync(window, cx);
                });

                let link_style = HighlightStyle {
                    color: Some(settings.link_color),
                    font_weight: Some(settings.font_weight),
                    font_style: None,
                    background_color: None,
                    underline: Some(UnderlineStyle {
                        thickness: px(1.0),
                        color: Some(settings.link_color),
                        wavy: false,
                    }),
                    strikethrough: None,
                    fade_out: None,
                };

                let terminal_ref = self.terminal.read(cx);
                let generation = terminal_ref.content_generation();
                let content = terminal_ref.last_content();
                let mode = content.mode;
                let display_offset = content.display_offset;
                let cursor = content.cursor;
                let cursor_char = content.cursor_char;
                let selection = content.selection;
                let last_hovered_word = content.last_hovered_word.clone();

                let matches = visible_matches(
                    &terminal_ref.matches,
                    display_offset,
                    dimensions.num_lines(),
                );
                let mut relative_highlighted_ranges =
                    Vec::with_capacity(matches.len() + usize::from(selection.is_some()));
                for search_match in matches {
                    relative_highlighted_ranges.push((*search_match, settings.search_match_color));
                }
                if let Some(selection) = selection {
                    relative_highlighted_ranges
                        .push((selection.point_range(), settings.selection_color));
                }

                // Calculate the intersection of the terminal's bounds with the current
                // content mask (the visible viewport after all parent clipping).
                // This allows us to only render cells that are actually visible.
                let content_bounds = dimensions.bounds;
                let visible_bounds = window.content_mask().bounds;
                let intersection = visible_bounds.intersect(&content_bounds);
                let rem_size = window.rem_size();
                let font_size_px = text_style.font_size.to_pixels(rem_size);

                // If the terminal is entirely outside the viewport, skip all cell processing.
                let view = self.terminal_view.read(cx);
                let mut cache = view.grid_cache.borrow_mut();
                if !cache
                    .settings
                    .as_ref()
                    .is_some_and(|old| Arc::ptr_eq(old, &settings))
                    || cache.cell_width != Some(cell_width)
                    || cache.rem_size != Some(rem_size)
                    || cache.scale_factor != Some(scale_factor)
                {
                    *cache = GridCache {
                        settings: Some(settings.clone()),
                        cell_width: Some(cell_width),
                        rem_size: Some(rem_size),
                        scale_factor: Some(scale_factor),
                        ..Default::default()
                    };
                }
                let hovered_link = last_hovered_word.as_ref().map(|word| word.word_match);
                let grids: Rc<Vec<(i32, Rc<GridLayout>)>> = if cache.generation == Some(generation)
                    && cache.link == hovered_link
                    && cache.clip == Some(intersection)
                    && cache.bounds == Some(content_bounds)
                {
                    cache.visible_rows.clone()
                } else {
                    let mut old_pool = std::mem::take(&mut cache.row_pool);
                    let mut new_pool: HashMap<u64, Vec<CachedRow>> =
                        HashMap::with_capacity(old_pool.len());
                    let mut visible_rows = Vec::new();
                    let mut hashes = Vec::new();
                    let consecutive = cache.generation == Some(generation.wrapping_sub(1))
                        && cache.link == hovered_link;
                    if intersection.size.height > px(0.) && intersection.size.width > px(0.) {
                        let line_height_px = f32::from(line_height);
                        let first =
                            (f32::from((intersection.top() - content_bounds.top()).max(px(0.)))
                                / line_height_px) as usize;
                        let count = (f32::from(intersection.size.height) / line_height_px).ceil()
                            as usize
                            + 1;
                        let groups = content.cells.chunk_by(|a, b| a.point.line == b.point.line);
                        for (index, cells) in groups.enumerate().skip(first).take(count) {
                            let row_link = cells.first().and_then(|first| {
                                row_link_columns(first.point.line, hovered_link.as_ref())
                            });
                            let previous = visible_rows.len();
                            let unchanged = consecutive
                                && content.dirty_rows.as_ref().and_then(|rows| rows.get(index))
                                    == Some(&false)
                                && cache
                                    .visible_rows
                                    .get(previous)
                                    .is_some_and(|(line, _)| *line == index as i32);
                            let hash = if unchanged {
                                cache.visible_hashes[previous]
                            } else {
                                hash_row(cells, row_link)
                            };
                            hashes.push(hash);
                            let matches = |r: &CachedRow| {
                                if unchanged {
                                    Rc::ptr_eq(&r.layout, &cache.visible_rows[previous].1)
                                } else {
                                    r.matches(cells, row_link)
                                }
                            };
                            let layout = if let Some(hit) = new_pool
                                .get(&hash)
                                .and_then(|bucket| bucket.iter().find(|r| matches(r)))
                            {
                                hit.layout.clone()
                            } else if let Some(reused) =
                                old_pool.get_mut(&hash).and_then(|bucket| {
                                    bucket
                                        .iter()
                                        .position(matches)
                                        .map(|pos| bucket.swap_remove(pos))
                                })
                            {
                                let layout = reused.layout.clone();
                                new_pool.entry(hash).or_default().push(reused);
                                layout
                            } else {
                                let layout = Rc::new(Self::layout_row(
                                    cells,
                                    &text_style,
                                    font_size_px,
                                    cell_width,
                                    row_link.map(|span| (link_style, span)),
                                    settings.minimum_contrast,
                                    &colors,
                                    &mut cache.contrast_cache,
                                    window,
                                ));
                                new_pool.entry(hash).or_default().push(CachedRow {
                                    cells: cells
                                        .iter()
                                        .map(|ic| (ic.point.column, ic.cell.clone()))
                                        .collect(),
                                    row_link,
                                    layout: layout.clone(),
                                });
                                layout
                            };
                            visible_rows.push((index as i32, layout));
                        }
                    }
                    cache.row_pool = new_pool;
                    cache.visible_rows = Rc::new(visible_rows);
                    cache.visible_hashes = hashes;
                    cache.generation = Some(generation);
                    cache.link = hovered_link;
                    cache.clip = Some(intersection);
                    cache.bounds = Some(content_bounds);
                    cache.visible_rows.clone()
                };

                // Layout cursor. Rectangle is used for IME, so we should lay it out even
                // if we don't end up showing it.
                let cursor_point = DisplayCursor::from(cursor.point, display_offset);
                let cursor_text = if let Some(cached) = cache.cursor.as_ref().filter(|cached| {
                    cached.ch == cursor_char
                        && cached.font_size == font_size
                        && cached.color == colors.terminal_background
                }) {
                    cached.line.clone()
                } else {
                    let mut buf = [0u8; 4];
                    let text = cursor_char.encode_utf8(&mut buf);
                    let line = Rc::new(window.text_system().shape_line(
                        SharedString::from(text.to_owned()),
                        font_size,
                        &[TextRun {
                            len: text.len(),
                            font: text_style.font(),
                            color: colors.terminal_background,
                            ..Default::default()
                        }],
                        None,
                    ));
                    cache.cursor = Some(CachedCursorText {
                        ch: cursor_char,
                        font_size,
                        color: colors.terminal_background,
                        line: line.clone(),
                    });
                    line
                };
                drop(cache);

                // For whitespace, use cell width to avoid cursor stretching.
                // For other characters, use the larger of shaped width and cell width
                // to properly cover wide characters like emojis.
                let cursor_width = if cursor_char.is_whitespace() {
                    dimensions.cell_width()
                } else {
                    cursor_text.width.max(dimensions.cell_width())
                };

                let ime_cursor_bounds = TerminalElement::cursor_position(cursor_point, dimensions)
                    .map(|cursor_position| Bounds {
                        origin: cursor_position,
                        size: size(cursor_width.ceil(), dimensions.line_height),
                    });

                let cursor = if let CursorShape::Hidden = cursor.shape {
                    None
                } else {
                    let focused = self.focused;
                    ime_cursor_bounds.map(move |bounds| {
                        let (kind, text) = match cursor.shape {
                            CursorShape::Block if !focused => (CursorKind::Hollow, None),
                            CursorShape::Block => (CursorKind::Block, Some(cursor_text)),
                            CursorShape::Underline if !focused => (CursorKind::Hollow, None),
                            CursorShape::Underline => (CursorKind::Underline, None),
                            CursorShape::Bar if !focused => (CursorKind::Hollow, None),
                            CursorShape::Bar => (CursorKind::Bar, None),
                            CursorShape::HollowBlock => (CursorKind::Hollow, None),
                            CursorShape::Hidden => unreachable!(),
                        };

                        CursorLayout {
                            origin: bounds.origin,
                            width: bounds.size.width,
                            height: bounds.size.height,
                            color: colors.terminal_foreground,
                            kind,
                            text,
                        }
                    })
                };

                LayoutState {
                    hitbox,
                    grids,
                    cursor,
                    ime_cursor_bounds,
                    background_color,
                    dimensions,
                    relative_highlighted_ranges,
                    mode,
                    display_offset,
                    base_text_style: text_style,
                }
            },
        )
    }

    fn paint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        layout: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            window.paint_quad(fill(bounds, layout.background_color));
            let origin = layout.dimensions.bounds.origin;
            let scale_factor = window.scale_factor();
            let snap_px = |value: Pixels| {
                Pixels::from((f32::from(value) * scale_factor).floor() / scale_factor)
            };
            let origin = point(snap_px(origin.x), snap_px(origin.y));

            let marked_text_cloned: Option<String> = {
                let ime_state = &self.terminal_view.read(cx).ime_state;
                ime_state.as_ref().map(|state| state.marked_text.clone())
            };

            let terminal_input_handler = TerminalInputHandler {
                terminal_view: self.terminal_view.clone(),
                cursor_bounds: layout.ime_cursor_bounds.map(|bounds| bounds + origin),
            };

            self.register_mouse_listeners(layout.mode, &layout.hitbox, window, cx);

            // 悬停在超链接上时显示手型光标
            let hovered_link = window.modifiers().secondary(cx)
                && bounds.contains(&window.mouse_position())
                && self
                    .terminal
                    .read(cx)
                    .last_content()
                    .last_hovered_word
                    .is_some();
            if hovered_link {
                window.set_cursor_style(gpui::CursorStyle::PointingHand, &layout.hitbox);
            } else {
                window.set_cursor_style(gpui::CursorStyle::IBeam, &layout.hitbox);
            }

            let original_cursor = layout.cursor.take();
            self.interactivity.paint(
                global_id,
                inspector_id,
                bounds,
                Some(&layout.hitbox),
                window,
                cx,
                |_, window, cx| {
                    window.handle_input(&self.focus, terminal_input_handler, cx);

                    window.on_key_event({
                        let this = self.terminal.clone();
                        move |event: &ModifiersChangedEvent, phase, window, cx| {
                            if phase != DispatchPhase::Bubble {
                                return;
                            }

                            this.update(cx, |term, cx| {
                                term.try_modifiers_change(&event.modifiers, window, cx)
                            });
                        }
                    });

                    let row_origin = |display_line: i32| {
                        point(
                            origin.x,
                            origin.y + display_line as f32 * layout.dimensions.line_height,
                        )
                    };

                    // 1. 背景矩形（cell 非默认背景）
                    for (display_line, grid) in layout.grids.iter() {
                        let ro = row_origin(*display_line);
                        for rect in &grid.0 {
                            rect.paint(ro, &layout.dimensions, window);
                        }
                    }

                    // 2. 选择 / 搜索高亮
                    paint_highlighted_ranges(
                        &layout.relative_highlighted_ranges,
                        layout,
                        origin,
                        window,
                    );

                    // 3. 批量文本 run
                    for (display_line, grid) in layout.grids.iter() {
                        let ro = row_origin(*display_line);
                        for batch in &grid.1 {
                            batch.paint(ro, &layout.dimensions, window, cx);
                        }
                    }

                    // 4. 块字符矩形（subcell 网格）
                    for (display_line, grid) in layout.grids.iter() {
                        let ro = row_origin(*display_line);
                        for block_element_rect in &grid.2 {
                            block_element_rect.paint(ro, &layout.dimensions, window);
                        }
                    }

                    // 5. IME 组合文本
                    if let Some(text_to_mark) = &marked_text_cloned
                        && !text_to_mark.is_empty()
                        && let Some(ime_bounds) = layout.ime_cursor_bounds
                    {
                        let ime_position = (ime_bounds + origin).origin;
                        let mut ime_style = layout.base_text_style.clone();
                        ime_style.underline = Some(UnderlineStyle {
                            color: Some(ime_style.color),
                            thickness: px(1.0),
                            wavy: false,
                        });

                        let shaped_line = window.text_system().shape_line(
                            text_to_mark.clone().into(),
                            ime_style.font_size.to_pixels(window.rem_size()),
                            &[TextRun {
                                len: text_to_mark.len(),
                                font: ime_style.font(),
                                color: ime_style.color,
                                underline: ime_style.underline,
                                ..Default::default()
                            }],
                            None,
                        );

                        // Paint background to cover terminal text behind marked text
                        let ime_background_bounds = Bounds::new(
                            ime_position,
                            size(shaped_line.width, layout.dimensions.line_height),
                        );
                        window.paint_quad(fill(ime_background_bounds, layout.background_color));

                        if let Err(error) = shaped_line.paint(
                            ime_position,
                            layout.dimensions.line_height,
                            gpui::TextAlign::Left,
                            None,
                            window,
                            cx,
                        ) {
                            log::error!("failed to paint ime text: {error}");
                        }
                    }

                    // 6. 光标
                    if self.cursor_visible
                        && marked_text_cloned.is_none()
                        && let Some(cursor) = original_cursor
                    {
                        cursor.paint(origin, window, cx);
                    }
                },
            );
        });
    }
}

// RegexIter yields sorted non-overlapping ranges. Keep matches crossing either edge.
fn visible_matches(matches: &[Range], offset: usize, lines: usize) -> &[Range] {
    if lines == 0 {
        return &[];
    }
    let top = -i32::try_from(offset).unwrap_or(i32::MAX);
    let bottom = top.saturating_add(i32::try_from(lines - 1).unwrap_or(i32::MAX));
    let start = matches.partition_point(|m| m.end().line < top);
    let remaining = &matches[start..];
    &remaining[..remaining.partition_point(|m| m.start().line <= bottom)]
}

/// 计算当前行命中的悬停超链接列范围（行内相对，脱离绝对行号）。
fn row_link_columns(line: i32, range: Option<&Range>) -> Option<(usize, usize)> {
    let range = range?;
    let start = range.start();
    let end = range.end();
    if line < start.line || line > end.line {
        return None;
    }
    let start_col = if line == start.line { start.column } else { 0 };
    let end_col = if line == end.line {
        end.column
    } else {
        usize::MAX
    };
    Some((start_col, end_col))
}

#[inline]
fn hsla_bits(color: Hsla) -> u128 {
    (u128::from(color.h.to_bits()) << 96)
        | (u128::from(color.s.to_bits()) << 64)
        | (u128::from(color.l.to_bits()) << 32)
        | u128::from(color.a.to_bits())
}

struct FnvHasher(u64);

impl Default for FnvHasher {
    fn default() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }
}

impl Hasher for FnvHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.0 ^= u64::from(byte);
            self.0 = self.0.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
}

/// 仅对列号、单元格视觉属性与行内链接范围哈希（排除绝对行号），使滚动平移后的行可命中缓存。
fn hash_row(cells: &[IndexedCell], row_link: Option<(usize, usize)>) -> u64 {
    let mut hasher = FnvHasher::default();
    cells.len().hash(&mut hasher);
    row_link.hash(&mut hasher);
    for ic in cells {
        ic.point.column.hash(&mut hasher);
        ic.cell.hash_visual(&mut hasher);
    }
    hasher.finish()
}

/// 将行高和网格总高度按设备像素对齐，确保 `TerminalBounds::num_lines() * line_height == snapped_height`
/// 且剩余底部留白严格小于一行，避免出现整行空白无法选中的现象。
fn snapped_grid_metrics(
    available_height: Pixels,
    raw_line_height: f32,
    scale_factor: f32,
) -> (Pixels, Pixels, Pixels) {
    let scale = scale_factor.max(1.0);
    let line_height_device_px = (raw_line_height * scale).round().max(1.0) as i32;
    let available_height_device_px = (f32::from(available_height) * scale).floor().max(0.0) as i32;

    let rows = ((available_height_device_px / line_height_device_px) as usize).max(1);
    let snapped_height_device_px = (rows as i32) * line_height_device_px;
    let padding_device_px = (available_height_device_px - snapped_height_device_px).max(0);

    (
        px(line_height_device_px as f32 / scale),
        px(snapped_height_device_px as f32 / scale),
        px(padding_device_px as f32 / scale),
    )
}

#[cfg(test)]
mod grid_metrics_tests {
    use super::*;

    #[test]
    fn visible_search_includes_wrapped_matches_on_both_edges() {
        let range = |a, b| {
            Range::new(
                crate::terminal::model::Point::new(a, 0),
                crate::terminal::model::Point::new(b, 1),
            )
        };
        let matches = [
            range(-9, -8),
            range(-7, -5),
            range(-4, -4),
            range(-3, 0),
            range(1, 2),
        ];
        assert_eq!(visible_matches(&matches, 5, 3), &matches[1..4]);
        assert!(visible_matches(&matches, 100, 3).is_empty());
        assert!(visible_matches(&matches, 0, 0).is_empty());
        assert_eq!(visible_matches(&matches, 0, 1), &matches[3..4]);
    }

    #[test]
    fn snapped_grid_never_leaves_a_full_unselectable_row_at_bottom() {
        for scale in [1.0_f32, 1.25, 1.5, 1.75, 2.0] {
            for available in [200.0_f32, 593.0, 600.0, 720.0, 1000.0] {
                let (line_height, snapped_height, padding) =
                    snapped_grid_metrics(px(available), 15.0 * 1.3, scale);
                let bounds = TerminalBounds::new(
                    line_height,
                    px(9.0),
                    Bounds {
                        origin: point(px(0.), px(0.)),
                        size: size(px(800.), snapped_height),
                    },
                );
                let painted_height = bounds.num_lines() as f32 * f32::from(line_height);
                assert!(
                    (painted_height - f32::from(snapped_height)).abs() < 0.01,
                    "scale={scale}, available={available}: painted={painted_height}, snapped={snapped_height:?}"
                );
                let bottom_gap = available - painted_height;
                assert!(
                    bottom_gap < f32::from(line_height),
                    "scale={scale}, available={available}: bottom_gap={bottom_gap} >= line_height={line_height:?}"
                );
                assert!(f32::from(padding) < f32::from(line_height));
            }
        }
    }

    #[test]
    fn row_hash_ignores_line_shift_and_row_link_columns_tracks_wrapped_ranges() {
        use crate::terminal::model::Point;

        let make_row = |line: i32| {
            (0..4)
                .map(|column| IndexedCell {
                    point: Point::new(line, column),
                    cell: Cell::default(),
                })
                .collect::<Vec<_>>()
        };

        let row_at_5 = make_row(5);
        let row_at_4 = make_row(4);
        assert_eq!(hash_row(&row_at_5, None), hash_row(&row_at_4, None));
        assert_ne!(hash_row(&row_at_5, None), hash_row(&row_at_5, Some((1, 3))));

        let single = Range::new(Point::new(2, 5), Point::new(2, 12));
        assert_eq!(row_link_columns(1, Some(&single)), None);
        assert_eq!(row_link_columns(2, Some(&single)), Some((5, 12)));
        assert_eq!(row_link_columns(3, Some(&single)), None);

        let wrapped = Range::new(Point::new(2, 10), Point::new(4, 3));
        assert_eq!(row_link_columns(2, Some(&wrapped)), Some((10, usize::MAX)));
        assert_eq!(row_link_columns(3, Some(&wrapped)), Some((0, usize::MAX)));
        assert_eq!(row_link_columns(4, Some(&wrapped)), Some((0, 3)));
    }
}
