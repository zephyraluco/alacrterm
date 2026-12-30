//! 库根：根视图 [`AppRoot`] 与应用外壳的全部模块都在这里；`main.rs` 只保留启动流程。
//!
//! 每个子模块都用 `impl AppRoot` 把方法挂到根视图上，它们靠 `crate::AppRoot` /
//! `crate::…` 互相引用，因此根视图必须是**库 crate** 的根模块（crate 根的私有成员
//! 对整个 crate 可见，子模块不用逐个加 `pub(crate)`）。
//!
//! 集成测试在 `tests/`，其中 X11 集成测试通过 `x11` 模块访问应用侧的 WayX 策略桥。
//!
//! `main.rs` 保留启动流程，引用本库导出的 `app_config` / `keymap` / `updates` /
//! `exit_coordinator` 与 `AppRoot`。

mod actions;
pub mod app_config;
mod command_palette;
mod dialog;
pub mod exit_coordinator;
pub mod keymap;
#[cfg(any(target_os = "macos", test))]
mod macos_menu;
mod pane_layout;
mod resource_registry;
mod sessions;
mod settings_window;
mod system_fonts;
use views::monitor as system_monitor;
mod tab_bar;
mod terminal_panel;
pub mod updates;
mod wayx_control;
mod welcome;
mod workspace;
use workspace::ActiveContext;
pub mod x11;

use std::sync::Arc;

use command_palette::CommandPalette;
#[cfg(not(target_os = "macos"))]
use gpui::Anchor;
use gpui::{
    AnyElement, App, AppContext as _, AsyncApp, Context, Entity, FocusHandle, Focusable as _,
    InteractiveElement as _, IntoElement, MouseButton, MouseDownEvent, ParentElement as _, Pixels,
    Render, Styled as _, Subscription, WeakEntity, Window, WindowHandle, div,
    prelude::FluentBuilder as _, px,
};
#[cfg(not(target_os = "macos"))]
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{
    ActiveTheme as _, Placement, Root, Selectable as _, Sizable as _, TitleBar, WindowExt as _,
    button::{Button, ButtonVariants as _},
    dock::{DockArea, DockEvent, TabGroup},
    h_flex,
    notification::Notification,
    resizable::{h_resizable, resizable_panel},
    v_flex,
};
use sessions::SessionsState;
use tab_bar::{TerminalDockSkin, TerminalTabBar};
use terminal_panel::TabPane;
use views::files::{FileManagerPanel, FilesCallbacks, FilesState, TransferDone, TransferManager};

/// 应用根视图（只存共享状态）。
///
/// 定义在库根：各子模块用 `impl AppRoot` 挂方法。字段保持私有（crate 根对全 crate 可见）。
pub struct AppRoot {
    system_monitor: Entity<system_monitor::SystemMonitor>,
    _system_monitor_sub: Subscription,
    /// 所有标签页（每页内部自己分屏）。
    tabs: Vec<Entity<TabPane>>,
    /// 当前标签页下标。
    active: usize,
    /// 内嵌在终端容器右侧的文件管理器面板。
    right_sidebar: Entity<FileManagerPanel>,
    _right_sidebar_sub: Subscription,
    /// 「会话」视图状态。
    sessions: Entity<SessionsState>,
    _sessions_sub: Subscription,
    /// 「文件管理器」视图状态。
    files: Entity<FilesState>,
    _transfers: Entity<TransferManager>,
    _transfer_completion_sub: Subscription,
    closing: bool,
    /// 终端会话的 dock。
    dock: Entity<DockArea>,
    _dock_sub: Subscription,
    zoom_tab_bar: TerminalTabBar,
    /// dock 布局变化订阅。
    dock_layout_sub: Option<Subscription>,
    /// 下一个新建会话的标签组（用一次即清空）。
    pending_session_group: Option<WeakEntity<TabGroup>>,
    /// 设置窗口句柄。
    settings_window: Option<WindowHandle<Root>>,
    /// 文件预览窗口句柄(一个窗口装多个标签,见 [`crate::editor_window`])。
    editor_window: Option<WindowHandle<Root>>,
    /// 顶部标题栏 Command Center 命令与会话面板。
    command_palette: Entity<CommandPalette>,
    _command_palette_sub: Subscription,
    /// 「背景」焦点。
    background_focus: FocusHandle,
    /// 上一次已经应用过的活动上下文（见 [`AppRoot::sync_active_context`]）。
    last_context: Option<ActiveContext>,
    /// 已经安排了一次延后的上下文同步（合并同一帧内的多次触发）。
    context_sync_scheduled: bool,
    wayx_status: platform::WayxStatus,
    _wayx_watch: gpui::Task<()>,
    _palette_watch: Subscription,
    #[cfg(target_os = "macos")]
    macos_menu_state: Option<macos_menu::MenuState>,
}

impl AppRoot {
    /// 打开标题栏 Command Center 搜索与命令面板。
    pub(crate) fn open_command_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Opening refreshes items by reading AppRoot. Release its update lease first.
        let palette = self.command_palette.clone();
        window.defer(cx, move |window, cx| {
            palette.update(cx, |palette, cx| palette.open(window, cx));
        });
    }

    /// 将焦点归还给当前活动终端（没有打开终端时回到窗口背景焦点）。
    pub(crate) fn focus_active_terminal(&self, window: &mut Window, cx: &mut App) {
        if let Some(tab) = self.tabs.get(self.active) {
            let focus = tab.read(cx).focus_handle(cx);
            window.focus(&focus, cx);
        } else {
            window.focus(&self.background_focus, cx);
        }
    }

    /// 点击终端之外时把焦点从终端拿走。
    fn on_background_mouse_down(
        &mut self,
        _: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let terminal_focused = self
            .tabs
            .iter()
            .any(|tab| tab.read(cx).is_focused(window, cx));
        if terminal_focused {
            window.focus(&self.background_focus, cx);
        }
    }

    /// 建根视图（`main.rs` 的启动流程调用）。
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let dock = Self::build_dock(window, cx);
        let dock_sub = cx.observe(&dock, |_, _, cx| cx.notify());
        let palette_watch = cx.observe_global::<app_config::ColorSchemeRegistry>(|_, cx| {
            app_config::refresh_color_scheme(cx);
            cx.refresh_windows();
        });
        cx.observe_global::<app_config::Settings>(|root, cx| {
            let render = app_config::settings(cx).render.clone();
            root.apply_render_settings(render, cx);
            cx.refresh_windows();
        })
        .detach();
        let sessions = cx.new(|cx: &mut Context<SessionsState>| {
            cx.on_release(|state, _| state.flush_metadata()).detach();
            SessionsState::new()
        });
        let sessions_sub = cx.observe(&sessions, |_, _, cx| cx.notify());
        let app_root = cx.weak_entity();
        let transfers = cx.new(|_| TransferManager::default());
        let transfer_completion_sub = cx.subscribe(&transfers, |root: &mut Self, _, event, cx| {
            if root.closing {
                return;
            }
            if event.result.is_ok() {
                match &event.done {
                    TransferDone::OpenFile(file) => {
                        let file = file.clone();
                        let root = cx.weak_entity();
                        cx.defer(move |cx| {
                            let _ = root.update(cx, |root, cx| root.open_downloaded_file(file, cx));
                        });
                    }
                    TransferDone::Nothing => {}
                }
            }
            root.files.update(cx, |files, cx| {
                files.on_transfer_done(
                    event.session,
                    event.label.clone(),
                    &event.result,
                    event.refresh.clone(),
                    cx,
                )
            });
        });
        let sync_root = app_root.clone();
        let notify_root = app_root.clone();
        let files_callbacks = FilesCallbacks {
            on_sync: Arc::new(move |cx| {
                let _ = sync_root.update(cx, |root, cx| root.schedule_context_sync(cx));
            }),
            on_notify: Arc::new(move |note, cx| {
                let _ = notify_root.update(cx, |root, cx| root.notify(note, cx));
            }),
            allocate_preview: Arc::new(|name, cx| {
                views::editor::preview_cache::PreviewCache::global(cx).allocate(name)
            }),
        };
        let files = cx.new(|cx| FilesState::new(window, files_callbacks, transfers.clone(), cx));
        let command_palette = cx.new(|cx| CommandPalette::new(app_root, window, cx));
        let command_palette_sub = cx.observe(&command_palette, |_, _, cx| cx.notify());
        let right_sidebar = cx.new(|cx| FileManagerPanel::new(files.clone(), cx));
        let right_sidebar_sub = cx.observe(&right_sidebar, |root, _, cx| {
            root.on_right_sidebar_changed(cx);
            cx.notify();
        });

        platform::start_wayx();
        let wayx_watch = cx.spawn(async move |root, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(200))
                    .await;
                let status = platform::wayx_status();
                if root
                    .update(cx, |root, cx| {
                        if root.wayx_status != status {
                            root.wayx_status = status;
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        });
        let system_monitor = cx.new(system_monitor::SystemMonitor::new);
        let system_monitor_sub = cx.subscribe(
            &system_monitor,
            |root: &mut Self, _, event: &system_monitor::SystemIdentified, cx| {
                let mut identified_session = None;
                for tab in &root.tabs {
                    let matched = tab.update(cx, |tab, cx| {
                        tab.set_system_icon(event.target, event.icon, cx)
                    });
                    if matched.is_some() {
                        identified_session = matched;
                    }
                }
                if let Some((session_id, host, port)) = identified_session {
                    root.sessions.update(cx, |sessions, cx| {
                        sessions.set_session_system(session_id, &host, port, event.icon.id(), cx);
                    });
                }
                cx.notify();
            },
        );
        let mut this = Self {
            system_monitor,
            _system_monitor_sub: system_monitor_sub,
            tabs: Vec::new(),
            active: 0,
            right_sidebar,
            _right_sidebar_sub: right_sidebar_sub,
            sessions,
            _sessions_sub: sessions_sub,
            files,
            _transfers: transfers,
            _transfer_completion_sub: transfer_completion_sub,
            closing: false,
            dock,
            _dock_sub: dock_sub,
            zoom_tab_bar: TerminalTabBar::new(cx.weak_entity()),
            dock_layout_sub: None,
            pending_session_group: None,
            settings_window: None,
            editor_window: None,
            command_palette,
            _command_palette_sub: command_palette_sub,
            background_focus: cx.focus_handle(),
            last_context: None,
            context_sync_scheduled: false,
            wayx_status: platform::wayx_status(),
            _wayx_watch: wayx_watch,
            _palette_watch: palette_watch,
            #[cfg(target_os = "macos")]
            macos_menu_state: None,
        };
        this.dock_layout_sub =
            Some(
                cx.subscribe_in(&this.dock, window, |root, _, event, window, cx| {
                    if matches!(event, DockEvent::LayoutChanged) {
                        root.sync_tabs_with_dock(cx);
                        root.sync_active_context(window, cx);
                    }
                }),
            );
        // 启动时不建会话（显示欢迎页）。
        this
    }

    /// 建立终端会话的 dock。
    fn build_dock(window: &mut Window, cx: &mut Context<Self>) -> Entity<DockArea> {
        let root = cx.weak_entity();
        let dock = cx.new(|cx| {
            let skin = TerminalDockSkin::new(cx, root);
            DockArea::new("terminal-dock", None, window, cx).with_renderer(skin)
        });

        dock.update(cx, |area, cx| {
            area.set_locked(false, window, cx);
        });
        dock
    }

    /// 记下下一个新建标签页该进的标签组。
    pub(crate) fn set_pending_session_group(&mut self, group: Option<WeakEntity<TabGroup>>) {
        self.pending_session_group = group;
    }

    /// 把需要窗口的操作推迟到本次窗口更新之后执行。
    pub(crate) fn defer_after_update(
        root: WeakEntity<Self>,
        cx: &mut App,
        action: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        cx.spawn(async move |cx: &mut AsyncApp| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(1))
                .await;
            let _ = root.update_in(cx, |this, window, cx| action(this, window, cx));
        })
        .detach();
    }

    /// 往主窗口推一条通知。
    ///
    /// 给「没有窗口句柄」的地方用(比如文件管理器的传输任务回调)。没有活动窗口 = 应用在
    /// 收尾,直接丢掉。
    pub(crate) fn notify(&self, note: Notification, cx: &mut App) {
        let Some(window) = cx.active_window() else {
            log::debug!("没有活动窗口,通知被丢掉");
            return;
        };
        let _ = window.update(cx, |_, window, cx| window.push_notification(note, cx));
    }

    /// 让「文件管理器」把某个远端目录重读一次。
    ///
    /// 给预览窗口用:它把改过的文本写回远端之后,树里那份目录项(大小)就旧了(见
    /// [`crate::editor_window::EditorWindow::refresh_parent_dir`])。
    /// `session` = 写回那条连接；文件树已经切到别的连接时这次刷新会被忽略。
    pub(crate) fn reload_files_dir(
        &mut self,
        session: views::terminal::model::SessionId,
        dir: &str,
        cx: &mut Context<Self>,
    ) {
        self.files
            .update(cx, |files, cx| files.reload_from(session, dir, cx));
    }

    /// 打开右侧 SFTP 文件管理器面板（`Ctrl+Shift+G`）。
    pub(crate) fn open_files_sidebar(&mut self, cx: &mut Context<Self>) {
        self.right_sidebar
            .update(cx, |sidebar, cx| sidebar.open(cx));
    }

    /// 切换右侧 SFTP 文件管理器面板。
    pub(crate) fn toggle_files_sidebar(&mut self, cx: &mut Context<Self>) {
        self.right_sidebar
            .update(cx, |sidebar, cx| sidebar.toggle(cx));
    }

    /// 右侧 SFTP 文件管理器面板当前是否展开。
    pub(crate) fn is_files_sidebar_visible(&self, cx: &App) -> bool {
        self.right_sidebar.read(cx).panel_visible(cx)
    }

    /// 终端工作区内容：终端 dock，右侧按需内嵌可调宽的文件管理器。
    fn render_terminal_workspace(&self, cx: &Context<Self>) -> AnyElement {
        let right = self.right_sidebar.read(cx);
        let right_visible = right.panel_visible(cx);
        let right_width = right.width();
        let right_resize = right.resize_state().clone();
        let right_state = self.right_sidebar.downgrade();
        if right_visible {
            h_resizable("right-sidebar-split")
                .with_state(&right_resize)
                .on_resize(move |state, _, cx| {
                    if let Some(width) = state.read(cx).sizes().get(1).copied() {
                        let _ = right_state
                            .update(cx, |sidebar, cx| sidebar.set_panel_width(width, cx));
                    }
                })
                .child(resizable_panel().child(self.dock.clone()))
                .child(
                    resizable_panel()
                        .size(right_width)
                        .size_range(px(0.)..Pixels::MAX)
                        .flex_none()
                        .child(self.right_sidebar.clone()),
                )
                .into_any_element()
        } else {
            self.dock.clone().into_any_element()
        }
    }

    /// 终端容器底部的状态栏：左侧为系统监控，右侧为文件管理器切换按钮。
    fn render_terminal_status_bar(&self, cx: &Context<Self>) -> AnyElement {
        let mut bar = ui::chrome::new_status_bar().child(self.system_monitor.clone());
        if self.right_sidebar.read(cx).files_view_available(cx) {
            let right_sidebar = self.right_sidebar.downgrade();
            let selected = self.is_files_sidebar_visible(cx);
            let button = Button::new("files")
                .ghost()
                .small()
                .h(ui::chrome::STATUS_BAR_ITEM_HEIGHT)
                .w(ui::chrome::STATUS_BAR_ITEM_HEIGHT)
                .icon(ui::ui_icon(ui::IconName::Folder))
                .tooltip("当前终端目录下的内容")
                .tooltip_placement(Placement::Top)
                .accessibility_label("文件管理器")
                .selected(selected)
                .on_click(move |_, _, cx| {
                    let _ = right_sidebar.update(cx, |sidebar, cx| sidebar.toggle(cx));
                });
            bar = bar.right(
                h_flex()
                    .items_center()
                    .child(
                        div()
                            .flex_none()
                            .w(px(1.))
                            .h(px(14.))
                            .mx_1()
                            .bg(cx.theme().border),
                    )
                    .child(button),
            );
        }
        bar.into_any_element()
    }

    fn on_right_sidebar_changed(&mut self, cx: &mut Context<Self>) {
        #[cfg(target_os = "macos")]
        self.sync_macos_menus(cx);
        #[cfg(not(target_os = "macos"))]
        let _ = cx;
    }

    /// 标题栏左侧区域：Windows/Linux 显示应用图标与汉堡菜单；macOS 留空（菜单在系统顶部栏）。
    #[cfg(target_os = "macos")]
    fn render_title_bar_leading(&self, _cx: &Context<Self>) -> Option<AnyElement> {
        None
    }

    /// 标题栏左侧区域：Windows/Linux 显示应用图标与汉堡菜单；macOS 留空（菜单在系统顶部栏）。
    #[cfg(not(target_os = "macos"))]
    fn render_title_bar_leading(&self, cx: &Context<Self>) -> Option<AnyElement> {
        Some(
            h_flex()
                .flex_none()
                .items_center()
                .gap(px(4.))
                .child(ui::app_icon(px(18.)))
                .child(self.app_menu_button(cx))
                .into_any_element(),
        )
    }

    /// 标题栏左上角的汉堡菜单按钮。
    #[cfg(not(target_os = "macos"))]
    fn app_menu_button(&self, cx: &Context<Self>) -> AnyElement {
        let root = cx.weak_entity();
        div()
            .id("app-menu-control-area")
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                Button::new("app-menu-control")
                    .ghost()
                    .small()
                    .tab_stop(false)
                    .icon(ui::ui_icon(ui::IconName::Menu))
                    .tooltip("菜单")
                    .accessibility_label("菜单")
                    .dropdown_menu_with_anchor(Anchor::TopLeft, move |menu, _window, cx| {
                        let remote_active = root
                            .read_with(cx, |root, cx| {
                                root.right_sidebar.read(cx).files_view_available(cx)
                            })
                            .unwrap_or(false);
                        let files_visible = root
                            .read_with(cx, |root, cx| root.is_files_sidebar_visible(cx))
                            .unwrap_or(false);

                        let toggle_files_root = root.clone();
                        let update_root = root.clone();

                        menu.item(
                            PopupMenuItem::new(ui::commands::NEW_LOCAL.title)
                                .icon(ui::ui_icon(ui::commands::NEW_LOCAL.icon))
                                .on_click(|_, window, cx| {
                                    window.dispatch_action(Box::new(actions::NewLocalTerminal), cx);
                                }),
                        )
                        .item(
                            PopupMenuItem::new(ui::commands::NEW_SSH.title)
                                .icon(ui::ui_icon(ui::commands::NEW_SSH.icon))
                                .on_click(|_, window, cx| {
                                    window.dispatch_action(Box::new(actions::NewSessionDialog), cx);
                                }),
                        )
                        .separator()
                        .item(
                            PopupMenuItem::new(if files_visible {
                                "隐藏 SFTP 文件管理器"
                            } else {
                                "显示 SFTP 文件管理器"
                            })
                            .icon(ui::ui_icon(ui::IconName::Folder))
                            .disabled(!remote_active)
                            .on_click(move |_, _, cx| {
                                let _ = toggle_files_root
                                    .update(cx, |root, cx| root.toggle_files_sidebar(cx));
                            }),
                        )
                        .separator()
                        .item(
                            PopupMenuItem::new(ui::commands::SETTINGS.title)
                                .icon(ui::ui_icon(ui::commands::SETTINGS.icon))
                                .on_click(|_, window, cx| {
                                    window.dispatch_action(Box::new(actions::OpenSettings), cx);
                                }),
                        )
                        .item(
                            PopupMenuItem::new(updates::entry_label(cx))
                                .disabled(!updates::model(cx).read(cx).entry_enabled())
                                .icon(ui::ui_icon(ui::commands::UPDATE_ICON))
                                .on_click(move |_, window, cx| {
                                    dialog::update::check(update_root.clone(), window, cx);
                                }),
                        )
                    }),
            )
            .into_any_element()
    }
}

impl Render for AppRoot {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // 内嵌文件管理器宽度每帧钉回用户拖拽值（纯布局，无副作用）。
        self.right_sidebar
            .update(cx, |sidebar, cx| sidebar.pin_width(window, cx));

        if let Some(node) = self.dock.read(cx).zoomed_group() {
            let group = self
                .tabs
                .iter()
                .filter_map(|tab| tab.read(cx).group())
                .filter_map(|group| group.upgrade())
                .find(|group| group.read(cx).node() == node);
            if let Some(group) = group {
                let context = group.read(cx).context(cx);
                let tabs = self.zoom_tab_bar.render_title_bar(&context, window, cx);
                return v_flex()
                    .id("app-root-zoomed")
                    .relative()
                    .size_full()
                    .bg(cx.theme().background)
                    .child(
                        TitleBar::new()
                            .bg(cx.theme().tab_bar)
                            .when(!cfg!(target_os = "macos"), |bar| bar.pl_0())
                            .child(tabs),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .overflow_hidden()
                            .child(self.render_terminal_workspace(cx)),
                    )
                    .child(self.render_terminal_status_bar(cx))
                    .children(
                        self.command_palette
                            .read(cx)
                            .render_overlay(self.command_palette.clone(), cx),
                    )
                    .into_any_element();
            }
        }

        // 主体：终端容器（终端区 + 内嵌文件管理器 + 底部状态栏）。
        //
        // ⚠️ 这里**不做**业务同步（当前标签页 / 窗口标题 / 文件管理器 / 侧栏可用性都由
        // [`Self::sync_active_context`] 在事件里完成）。渲染只管按现有状态摆界面。

        // 终端容器：有标签页时显示终端工作区（含内嵌文件管理器）与底栏，否则显示欢迎页。
        let has_tabs = !self.tabs.is_empty();
        let terminal_area = if has_tabs {
            self.render_terminal_workspace(cx)
        } else {
            self.render_welcome(cx)
        };
        let body = v_flex()
            .h_full()
            .w_full()
            .overflow_hidden()
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    .child(terminal_area),
            )
            .when(has_tabs, |column| {
                column.child(self.render_terminal_status_bar(cx))
            })
            .into_any_element();

        v_flex()
            .id("app-root")
            .relative()
            .size_full()
            .track_focus(&self.background_focus)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(Self::on_background_mouse_down),
            )
            .bg(cx.theme().background)
            // 顶部：自绘标题栏 + 相对整个窗口居中的 Command Center 触发条。
            .child(
                div()
                    .relative()
                    .w_full()
                    .child(
                        TitleBar::new()
                            .when(!cfg!(target_os = "macos"), |bar| bar.pl_0())
                            .child(
                                h_flex()
                                    .w_full()
                                    .pl(px(10.))
                                    .pr(px(8.))
                                    .items_center()
                                    .when_some(self.render_title_bar_leading(cx), |row, leading| {
                                        row.child(leading)
                                    })
                                    .child(div().flex_1().min_w_0())
                                    .child(updates::model(cx))
                                    .child(self.wayx_button(cx)),
                            ),
                    )
                    .child(self.command_palette.read(cx).render_trigger(
                        self.command_palette.clone(),
                        window,
                        cx,
                    )),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .overflow_hidden()
                    .child(body),
            )
            // 覆盖层由 gpui-kit 的 `Root` 渲染；命令面板通过 `deferred` 浮于顶层。
            .children(
                self.command_palette
                    .read(cx)
                    .render_overlay(self.command_palette.clone(), cx),
            )
            .into_any_element()
    }
}
