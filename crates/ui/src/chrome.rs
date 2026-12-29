//! Shared chrome helpers for status bars and terminal/editor tabs.

use gpui::{
    App, CursorStyle, InteractiveElement as _, MouseButton, Pixels, Stateful, Styled as _, div,
    prelude::FluentBuilder as _, px,
};
use gpui_kit::component::{
    ActiveTheme as _, Sizable as _, TITLE_BAR_HEIGHT,
    button::{Button, ButtonVariants as _},
    h_flex,
    status_bar::StatusBar,
};

use crate::{IconName, ui_icon};

pub const STATUS_BAR_ITEM_HEIGHT: Pixels = px(22.);
const STATUS_BAR_PADDING: Pixels = px(4.);

pub fn new_status_bar() -> StatusBar {
    StatusBar::new().w_full().flex_none().py(STATUS_BAR_PADDING)
}

pub const TAB_BAR_HEIGHT: Pixels = TITLE_BAR_HEIGHT;
pub const TAB_WIDTH: Pixels = px(200.);
const TAB_PADDING_X: Pixels = px(8.);
const TAB_GAP: Pixels = px(6.);
/// 关闭按钮槽位（隐藏时占位）。
const TAB_CLOSE_SLOT: Pixels = crate::metrics::ICON_SIZE;

/// Shared presentation for terminal and editor tabs; behavior belongs to callers.
pub fn tab_frame(
    id: impl Into<gpui::ElementId>,
    index: usize,
    active: usize,
    cx: &App,
) -> Stateful<gpui::Div> {
    let selected = index == active;
    let muted = cx.theme().muted;
    h_flex()
        .id(id)
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .flex_none()
        .w(TAB_WIDTH)
        .h_full()
        .relative()
        .gap(TAB_GAP)
        .px(TAB_PADDING_X)
        .border_color(cx.theme().border)
        .when(index > 0 && index <= active, |this| this.border_l_1())
        .when(index >= active, |this| this.border_r_1())
        .when(selected, |this| {
            this.bg(cx.theme().tab_active)
                .text_color(cx.theme().tab_active_foreground)
        })
        .when(!selected, |this| {
            this.text_color(cx.theme().tab_foreground)
                .hover(move |style| style.bg(muted))
        })
        .cursor(CursorStyle::PointingHand)
}

pub fn tab_close_button(id: impl Into<gpui::ElementId>) -> Button {
    // Use the same ghost-button foreground and interaction colors as toolbars.
    Button::new(id)
        .ghost()
        .xsmall()
        .p_0()
        .size(TAB_CLOSE_SLOT)
        .rounded(px(3.))
        .icon(ui_icon(IconName::CloseSmall))
        .occlude()
}

pub fn tab_close_placeholder() -> gpui::Div {
    div().flex_none().size(TAB_CLOSE_SLOT)
}
