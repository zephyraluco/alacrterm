//! 侧边栏顶部的面板标题。

use gpui::{
    AnyElement, Context, InteractiveElement as _, IntoElement, ParentElement as _, Styled as _, div,
};
use gpui_kit::component::{ActiveTheme as _, h_flex};

use super::row::ellipsis_label;
use super::{FileManagerPanel, PANEL_HEADER_HEIGHT};

impl FileManagerPanel {
    /// 本栏顶部的标题栏。
    pub(super) fn render_header(&self, cx: &mut Context<Self>) -> AnyElement {
        h_flex()
            .id("sidebar-header")
            .h(PANEL_HEADER_HEIGHT)
            .w_full()
            .items_center()
            .overflow_hidden()
            .rounded(cx.theme().radius)
            .text_xs()
            .text_color(cx.theme().sidebar_foreground)
            .child(
                div()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .items_center()
                    .child(ellipsis_label("文件管理器".into())),
            )
            .into_any_element()
    }
}
