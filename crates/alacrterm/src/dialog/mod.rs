//! 应用里的对话框（`Window::open_dialog` 浮层）：一个对话框一个文件。

pub(crate) mod auth_prompt;
mod connection;
mod folder;
pub(crate) mod host_key;

pub(crate) mod update;

use gpui::{App, Div, ParentElement as _, Styled as _, div};
use gpui_kit::component::{ActiveTheme as _, h_flex, v_flex};

fn field_label(text: impl Into<gpui::SharedString>, cx: &App) -> Div {
    div()
        .text_sm()
        .text_color(cx.theme().muted_foreground)
        .child(text.into())
}

fn detail_panel(cx: &App) -> Div {
    v_flex()
        .w_full()
        .min_w_0()
        .gap_2()
        .p_3()
        .rounded_md()
        .border_1()
        .border_color(cx.theme().border)
        .bg(cx.theme().muted.opacity(0.4))
        .text_sm()
}

fn detail_row(label: &'static str, value: String, cx: &App) -> Div {
    h_flex()
        .gap_3()
        .items_center()
        .child(field_label(label, cx).flex_shrink_0())
        .child(div().min_w_0().child(value))
}
