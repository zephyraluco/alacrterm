//! macOS 系统顶部菜单栏（`NSMenu`）。
//!
//! macOS 不在窗口左上角绘制应用图标和汉堡菜单按钮，而是把应用级菜单选项放到系统顶部栏：
//!
//! - `Alacrterm`：检查更新、设置、系统「服务」、隐藏与退出；
//! - `文件`：新建本地终端、新建 SSH 会话、分屏与关闭当前会话；
//! - `视图`：命令面板、SFTP 文件管理器开关与字号调整。
//!
//! 菜单快捷键由 GPUI 自动从已安装的 keymap 匹配（因此 [`AppRoot::install_macos_menus`]
//! 必须在 [`crate::keymap::install`] 之后调用）。

#[cfg(target_os = "macos")]
use gpui::{App, Context, KeyBinding};
use gpui::{Menu, MenuItem, SystemMenuType, actions};

#[cfg(target_os = "macos")]
use crate::AppRoot;
use crate::actions as app_actions;

actions!(
    alacrterm,
    [
        Hide,
        HideOthers,
        ShowAll,
        Quit,
        // 占位动作：不注册任何监听器和快捷键，使 AppKit 的 `validateMenuItem:`
        // 对不可用项（例如无远端会话时的 SFTP 开关）返回 false 并置灰。
        UnavailableMenuAction,
    ]
);

/// 影响 macOS 顶部菜单栏内容的状态快照（仅在变化时重建菜单）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct MenuState {
    pub(crate) remote_active: bool,
    pub(crate) files_visible: bool,
    has_update: bool,
    update_disabled: bool,
}

/// 构造 macOS 系统顶部栏菜单结构。
pub(crate) fn build_menus(state: MenuState) -> Vec<Menu> {
    let update_label = if state.has_update {
        "查看更新…"
    } else {
        "检查更新…"
    };
    let files_item = if state.remote_active {
        let label = if state.files_visible {
            "隐藏 SFTP 文件管理器"
        } else {
            "显示 SFTP 文件管理器"
        };
        MenuItem::action(label, app_actions::ToggleFilesSidebar)
    } else {
        MenuItem::action("显示 SFTP 文件管理器", UnavailableMenuAction).disabled(true)
    };

    vec![
        Menu::new("Alacrterm").items([
            if state.update_disabled {
                MenuItem::action(update_label, UnavailableMenuAction).disabled(true)
            } else {
                MenuItem::action(update_label, app_actions::CheckForUpdates)
            },
            MenuItem::separator(),
            MenuItem::action("设置…", app_actions::OpenSettings),
            MenuItem::separator(),
            MenuItem::os_submenu("服务", SystemMenuType::Services),
            MenuItem::separator(),
            MenuItem::action("隐藏 Alacrterm", Hide),
            MenuItem::action("隐藏其他", HideOthers),
            MenuItem::action("全部显示", ShowAll),
            MenuItem::separator(),
            MenuItem::action("退出 Alacrterm", Quit),
        ]),
        Menu::new("文件").items([
            MenuItem::action(ui::commands::NEW_LOCAL.title, app_actions::NewLocalTerminal),
            MenuItem::action(ui::commands::NEW_SSH.title, app_actions::NewSessionDialog),
            MenuItem::separator(),
            MenuItem::action("向右分屏", app_actions::SplitSessionRight),
            MenuItem::action("向下分屏", app_actions::SplitSessionDown),
            MenuItem::separator(),
            MenuItem::action("关闭当前会话", app_actions::CloseActiveSession),
        ]),
        Menu::new("视图").items([
            MenuItem::action("命令面板…", app_actions::OpenCommandPalette),
            MenuItem::separator(),
            files_item,
            MenuItem::separator(),
            MenuItem::action("增大字号", app_actions::IncreaseFontSize),
            MenuItem::action("减小字号", app_actions::DecreaseFontSize),
            MenuItem::action("重置字号", app_actions::ResetFontSize),
        ]),
    ]
}

#[cfg(target_os = "macos")]
fn install_system_actions_and_bindings(cx: &mut App) {
    cx.on_action(|_: &Hide, cx| cx.hide());
    cx.on_action(|_: &HideOthers, cx| cx.hide_other_apps());
    cx.on_action(|_: &ShowAll, cx| cx.unhide_other_apps());
    cx.on_action(|_: &Quit, cx| cx.quit());

    cx.bind_keys([
        KeyBinding::new("cmd-h", Hide, None),
        KeyBinding::new("cmd-alt-h", HideOthers, None),
        KeyBinding::new("cmd-q", Quit, None),
    ]);
}

#[cfg(target_os = "macos")]
impl AppRoot {
    fn current_macos_menu_state(&self, cx: &App) -> MenuState {
        MenuState {
            remote_active: self.right_sidebar.read(cx).files_view_available(cx),
            files_visible: self.is_files_sidebar_visible(cx),
            has_update: crate::updates::model(cx).read(cx).phase.has_update(),
            update_disabled: !crate::updates::model(cx).read(cx).entry_enabled(),
        }
    }

    /// 注册 macOS 系统应用菜单动作、快捷键并安装顶部菜单栏。
    ///
    /// 必须在 [`crate::keymap::install`] 之后调用，以便菜单项自动附带 keymap 中的快捷键提示。
    pub fn install_macos_menus(&mut self, cx: &mut Context<Self>) {
        install_system_actions_and_bindings(cx);
        cx.observe(&crate::updates::model(cx), |root, _, cx| {
            root.sync_macos_menus(cx)
        })
        .detach();
        let state = self.current_macos_menu_state(cx);
        self.macos_menu_state = Some(state);
        cx.set_menus(build_menus(state));
    }

    /// 更新状态或侧栏状态变化时同步 macOS 顶部菜单栏。
    pub(crate) fn sync_macos_menus(&mut self, cx: &mut Context<Self>) {
        let Some(previous) = self.macos_menu_state else {
            return;
        };
        let next = self.current_macos_menu_state(cx);
        if next != previous {
            self.macos_menu_state = Some(next);
            cx.set_menus(build_menus(next));
        }
    }
}

#[cfg(test)]
mod tests {
    use gpui::{Action as _, MenuItem};

    use super::{MenuState, UnavailableMenuAction, build_menus};
    use crate::actions::{
        CheckForUpdates, NewLocalTerminal, NewSessionDialog, OpenSettings, ToggleFilesSidebar,
    };

    fn find_action_item<'a>(
        menus: &'a [gpui::Menu],
        menu_name: &str,
        item_name: &str,
    ) -> Option<(&'a dyn gpui::Action, bool)> {
        let menu = menus.iter().find(|menu| menu.name.as_ref() == menu_name)?;
        menu.items.iter().find_map(|item| match item {
            MenuItem::Action {
                name,
                action,
                disabled,
                ..
            } if name.as_ref() == item_name => Some((action.as_ref(), *disabled)),
            _ => None,
        })
    }

    #[test]
    fn macos_menu_bar_contains_all_app_menu_entries() {
        let unavailable = build_menus(MenuState {
            update_disabled: true,
            ..Default::default()
        });
        assert!(
            find_action_item(&unavailable, "Alacrterm", "检查更新…")
                .unwrap()
                .1
        );
        let available = build_menus(MenuState {
            has_update: true,
            ..Default::default()
        });
        let (view, disabled) = find_action_item(&available, "Alacrterm", "查看更新…").unwrap();
        assert_eq!(view.name(), CheckForUpdates.name());
        assert!(!disabled);
        let menus = build_menus(MenuState::default());
        let names: Vec<&str> = menus.iter().map(|menu| menu.name.as_ref()).collect();
        assert_eq!(names, vec!["Alacrterm", "文件", "视图"]);

        let (check_updates, disabled) =
            find_action_item(&menus, "Alacrterm", "检查更新…").expect("missing 检查更新");
        assert_eq!(check_updates.name(), CheckForUpdates.name());
        assert!(!disabled);

        let (settings, disabled) =
            find_action_item(&menus, "Alacrterm", "设置…").expect("missing 设置");
        assert_eq!(settings.name(), OpenSettings.name());
        assert!(!disabled);

        let (new_local, disabled) =
            find_action_item(&menus, "文件", "新建本地终端").expect("missing 新建本地终端");
        assert_eq!(new_local.name(), NewLocalTerminal.name());
        assert!(!disabled);

        let (new_ssh, disabled) =
            find_action_item(&menus, "文件", "新建 SSH 会话").expect("missing 新建 SSH 会话");
        assert_eq!(new_ssh.name(), NewSessionDialog.name());
        assert!(!disabled);
    }

    #[test]
    fn sftp_menu_item_is_disabled_when_no_remote_session_is_active() {
        let menus = build_menus(MenuState {
            remote_active: false,
            files_visible: false,
            ..Default::default()
        });

        let (action, disabled) = find_action_item(&menus, "视图", "显示 SFTP 文件管理器")
            .expect("missing SFTP menu item");
        assert!(disabled);
        assert_eq!(action.name(), UnavailableMenuAction.name());
    }

    #[test]
    fn sftp_menu_item_tracks_visibility_when_remote_session_is_active() {
        let hidden = build_menus(MenuState {
            remote_active: true,
            files_visible: false,
            ..Default::default()
        });
        let (action, disabled) = find_action_item(&hidden, "视图", "显示 SFTP 文件管理器")
            .expect("missing show SFTP item");
        assert!(!disabled);
        assert_eq!(action.name(), ToggleFilesSidebar.name());

        let shown = build_menus(MenuState {
            remote_active: true,
            files_visible: true,
            ..Default::default()
        });
        let (action, disabled) = find_action_item(&shown, "视图", "隐藏 SFTP 文件管理器")
            .expect("missing hide SFTP item");
        assert!(!disabled);
        assert_eq!(action.name(), ToggleFilesSidebar.name());
    }
}
