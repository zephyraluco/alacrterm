use crate::IconName;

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
