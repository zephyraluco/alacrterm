use std::rc::Rc;

use crate::terminal::model::Point;
use gpui::{
    App, Bounds, Hsla, Pixels, Point as GpuiPoint, ShapedLine, Window, fill, point, px, size,
};

/// 光标形状（本地定义，替代 `editor::CursorLayout` 的光标类型）。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum CursorKind {
    Block,
    Underline,
    Bar,
    Hollow,
}

/// 光标绘制信息（本地实现，替代 Zed 的 `editor::CursorLayout`）。
pub(super) struct CursorLayout {
    pub(super) origin: GpuiPoint<Pixels>,
    pub(super) width: Pixels,
    pub(super) height: Pixels,
    pub(super) color: Hsla,
    pub(super) kind: CursorKind,
    /// Block 光标内显示的字符（缓存的整形行）
    pub(super) text: Option<Rc<ShapedLine>>,
}

impl CursorLayout {
    pub(super) fn paint(&self, origin: GpuiPoint<Pixels>, window: &mut Window, cx: &mut App) {
        let bounds = Bounds::new(origin + self.origin, size(self.width, self.height));
        match self.kind {
            CursorKind::Block => {
                window.paint_quad(fill(bounds, self.color));
                if let Some(text) = &self.text
                    && let Err(error) = text.paint(
                        bounds.origin,
                        self.height,
                        gpui::TextAlign::Left,
                        None,
                        window,
                        cx,
                    )
                {
                    log::error!("failed to paint cursor text: {error}");
                }
            }
            CursorKind::Underline => {
                let thickness = px(2.0);
                let y = bounds.origin.y + bounds.size.height - thickness;
                window.paint_quad(fill(
                    Bounds::new(
                        point(bounds.origin.x, y),
                        size(bounds.size.width, thickness),
                    ),
                    self.color,
                ));
            }
            CursorKind::Bar => {
                let width = px(2.0);
                window.paint_quad(fill(
                    Bounds::new(bounds.origin, size(width, bounds.size.height)),
                    self.color,
                ));
            }
            CursorKind::Hollow => {
                // 空心框：绘制四条边
                let t = px(1.0);
                let o = bounds.origin;
                let s = bounds.size;
                window.paint_quad(fill(Bounds::new(o, size(s.width, t)), self.color));
                window.paint_quad(fill(
                    Bounds::new(point(o.x, o.y + s.height - t), size(s.width, t)),
                    self.color,
                ));
                window.paint_quad(fill(Bounds::new(o, size(t, s.height)), self.color));
                window.paint_quad(fill(
                    Bounds::new(point(o.x + s.width - t, o.y), size(t, s.height)),
                    self.color,
                ));
            }
        }
    }
}

/// Helper struct for converting terminal cursor points to displayed cursor points.
#[derive(Copy, Clone)]
pub(super) struct DisplayCursor {
    pub(super) line: i32,
    pub(super) col: usize,
}

impl DisplayCursor {
    pub(super) fn from(cursor_point: Point, display_offset: usize) -> Self {
        Self {
            line: cursor_point.line + display_offset as i32,
            col: cursor_point.column,
        }
    }
}
