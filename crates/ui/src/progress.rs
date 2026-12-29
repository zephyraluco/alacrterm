use gpui::App;
use gpui_kit::component::ActiveTheme as _;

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
