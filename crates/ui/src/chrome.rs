//! Shared chrome helpers for status bars and terminal/editor tabs.

use gpui::{
    App, CursorStyle, InteractiveElement as _, MouseButton, ParentElement as _, Pixels, Stateful,
    Styled as _, div, prelude::FluentBuilder as _, px,
};
use gpui_kit::component::{
    ActiveTheme as _, Sizable as _, TITLE_BAR_HEIGHT,
    button::{Button, ButtonVariants as _},
    empty::{Empty, EmptyDescription, EmptyHeader, EmptyMedia, EmptyMediaVariant, EmptyTitle},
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
const TAB_CLOSE_SLOT: Pixels = ICON_SIZE;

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

/// Shared command names and icons across the welcome page, menus and palette.
pub struct CommandLabel {
    pub title: &'static str,
    pub icon: IconName,
}
pub const NEW_LOCAL: CommandLabel = CommandLabel {
    title: "新建本地终端",
    icon: IconName::SquareTerminal,
};
pub const NEW_SSH: CommandLabel = CommandLabel {
    title: "新建 SSH 会话",
    icon: IconName::Plus,
};
pub const SETTINGS: CommandLabel = CommandLabel {
    title: "打开设置",
    icon: IconName::Settings,
};
pub const UPDATE_ICON: IconName = IconName::CircleArrowUp;
pub const ROW_HEIGHT: Pixels = px(28.);
pub const ICON_SIZE: Pixels = px(16.);

pub fn tool_button(id: &'static str, icon: IconName, tooltip: &'static str) -> Button {
    Button::new(id)
        .ghost()
        .xsmall()
        .icon(ui_icon(icon))
        .tooltip(tooltip)
        .tooltip_placement(gpui_kit::component::Placement::Top)
}

pub fn task_color(removal: bool, cx: &App) -> gpui::Hsla {
    let dark = cx.theme().mode.is_dark();
    gpui::rgb(match (removal, dark) {
        (true, true) => 0xf87171,
        (true, false) => 0xdc2626,
        (false, true) => 0x4ade80,
        (false, false) => 0x15803d,
    })
    .into()
}

/// 视图内容为空时的占位(gpui-kit [`Empty`])。
pub fn empty_state(
    icon: IconName,
    title: &'static str,
    description: Option<&'static str>,
) -> Empty {
    let header = EmptyHeader::new()
        .media(
            EmptyMedia::new()
                .with_variant(EmptyMediaVariant::Icon)
                .child(ui_icon(icon)),
        )
        .title(EmptyTitle::new().child(title));
    let header = match description {
        Some(text) => header.description(EmptyDescription::new().child(text)),
        None => header,
    };

    Empty::new().flex_none().p_3().header(header)
}
