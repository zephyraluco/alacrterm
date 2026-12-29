use crate::{IconName, ui_icon};
use gpui::{App, Styled as _, div, px};
use gpui_kit::component::{
    ActiveTheme as _, Sizable as _,
    button::{Button, ButtonVariants as _},
};

pub fn tool_button(id: &'static str, icon: IconName, tooltip: &'static str) -> Button {
    Button::new(id)
        .ghost()
        .xsmall()
        .icon(ui_icon(icon))
        .tooltip(tooltip)
        .tooltip_placement(gpui_kit::component::Placement::Top)
}

pub fn separator(cx: &App) -> gpui::Div {
    div()
        .flex_none()
        .w(px(1.))
        .h(px(14.))
        .mx_1()
        .bg(cx.theme().border)
}
