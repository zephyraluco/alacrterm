//! VS Code 风格的标题栏 Command Center：居中搜索入口 + 顶部浮动命令与会话面板。

use gpui::{
    AnyElement, App, AppContext as _, Context, CursorStyle, Entity, Focusable as _,
    InteractiveElement as _, IntoElement, MouseButton, ParentElement as _, ScrollHandle,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, WeakEntity, Window,
    div, prelude::FluentBuilder as _, px,
};
use gpui_kit::component::{
    ActiveTheme as _, Icon, Placement, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Escape, Input, InputEvent, InputState, MoveDown, MoveUp},
    list::ListItem,
    v_flex,
};

use crate::AppRoot;
use crate::actions;
use crate::sessions::SessionSummary;
use assets::IconName;

const PALETTE_WIDTH: f32 = 560.;
const TRIGGER_MAX_WIDTH: f32 = 420.;
const TRIGGER_HEIGHT: f32 = 22.;
const ROW_HEIGHT: f32 = 34.;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CommandId {
    NewLocalTerminal,
    NewSshSession,
    SearchTerminal,
    ToggleFilesSidebar,
    SplitRight,
    SplitDown,
    OpenSettings,
    CheckUpdates,
}

#[derive(Clone)]
struct CommandEntry {
    id: CommandId,
    title: &'static str,
    keywords: &'static str,
    shortcut: Option<&'static str>,
    icon: IconName,
}

#[derive(Clone)]
enum PaletteItem {
    Session(SessionSummary),
    Command(CommandEntry),
}

#[derive(Clone, Copy, Debug, Default)]
struct PaletteContext {
    has_tabs: bool,
    remote_active: bool,
    files_visible: bool,
}

impl PaletteItem {
    fn restores_terminal_focus(&self) -> bool {
        matches!(self, Self::Command(command) if command.id == CommandId::ToggleFilesSidebar)
    }
}

/// 标题栏 Command Center 状态与浮动面板。
pub(crate) struct CommandPalette {
    root: WeakEntity<AppRoot>,
    input: Entity<InputState>,
    _input_sub: Subscription,
    open: bool,
    query: String,
    items: Vec<PaletteItem>,
    selected: usize,
    scroll: ScrollHandle,
}

impl CommandPalette {
    pub(crate) fn new(
        root: WeakEntity<AppRoot>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("搜索已保存 SSH 会话，或输入 > 搜索命令…")
        });
        let input_sub = cx.subscribe_in(&input, window, |this: &mut Self, _, event, window, cx| {
            this.on_input_event(event, window, cx)
        });
        Self {
            root,
            input,
            _input_sub: input_sub,
            open: false,
            query: String::new(),
            items: Vec::new(),
            selected: 0,
            scroll: ScrollHandle::new(),
        }
    }

    pub(crate) fn open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open = true;
        self.query.clear();
        self.selected = 0;
        self.scroll.set_offset(gpui::point(px(0.), px(0.)));
        self.input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.refresh_items(cx);
        let focus = self.input.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        cx.notify();
    }

    pub(crate) fn close(
        &mut self,
        restore_focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.open {
            return;
        }
        self.open = false;
        self.query.clear();
        self.items.clear();
        self.selected = 0;
        if restore_focus {
            let _ = self
                .root
                .update(cx, |root, cx| root.focus_active_terminal(window, cx));
        }
        cx.notify();
    }

    fn refresh_items(&mut self, cx: &App) {
        let (sessions, context) = self
            .root
            .read_with(cx, |root, cx| {
                (
                    root.sessions.read(cx).summaries(),
                    PaletteContext {
                        has_tabs: !root.tabs.is_empty(),
                        remote_active: root.right_sidebar.read(cx).files_view_available(cx),
                        files_visible: root.is_files_sidebar_visible(cx),
                    },
                )
            })
            .unwrap_or_default();
        self.items = build_items(&self.query, &sessions, context);
        if self.items.is_empty() {
            self.selected = 0;
        } else if self.selected >= self.items.len() {
            self.selected = self.items.len() - 1;
        }
    }

    fn on_input_event(&mut self, event: &InputEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.open {
            return;
        }
        match event {
            InputEvent::Change => {
                let text = self.input.read(cx).value().to_string();
                if self.query == text {
                    return;
                }
                self.query = text;
                self.selected = 0;
                self.scroll.set_offset(gpui::point(px(0.), px(0.)));
                self.refresh_items(cx);
                cx.notify();
            }
            InputEvent::PressEnter { .. } => {
                self.execute_selected(window, cx);
            }
            InputEvent::Blur => {
                self.close(false, window, cx);
            }
            InputEvent::Focus => {}
        }
    }

    fn step_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        if !self.open || self.items.is_empty() {
            return;
        }
        self.selected = step_index(self.selected, self.items.len(), delta);
        if let Some(child_ix) = scroll_child_index(&self.items, self.selected) {
            self.scroll.scroll_to_item(child_ix);
        }
        cx.notify();
    }

    fn execute_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(item) = self.items.get(self.selected).cloned() else {
            return;
        };
        self.execute_item(item, window, cx);
    }

    fn execute_item(&mut self, item: PaletteItem, window: &mut Window, cx: &mut Context<Self>) {
        self.close(item.restores_terminal_focus(), window, cx);
        let root = self.root.clone();
        match item {
            PaletteItem::Session(session) => {
                let id = session.id;
                let _ = root.update(cx, |root, cx| {
                    root.open_session_by_id(id, window, cx);
                });
            }
            PaletteItem::Command(command) => match command.id {
                CommandId::NewLocalTerminal => {
                    window.dispatch_action(Box::new(actions::NewLocalTerminal), cx);
                }
                CommandId::NewSshSession => {
                    window.dispatch_action(Box::new(actions::NewSessionDialog), cx);
                }
                CommandId::SearchTerminal => {
                    window.dispatch_action(Box::new(actions::SearchTerminal), cx);
                }
                CommandId::ToggleFilesSidebar => {
                    let _ = root.update(cx, |root, cx| root.toggle_files_sidebar(cx));
                }
                CommandId::SplitRight => {
                    window.dispatch_action(Box::new(actions::SplitSessionRight), cx);
                }
                CommandId::SplitDown => {
                    window.dispatch_action(Box::new(actions::SplitSessionDown), cx);
                }
                CommandId::OpenSettings => {
                    window.dispatch_action(Box::new(actions::OpenSettings), cx);
                }
                CommandId::CheckUpdates => {
                    crate::dialog::update::check(root, window, cx);
                }
            },
        }
    }

    fn edit_session(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let path = self
            .root
            .read_with(cx, |root, cx| root.sessions.read(cx).path_by_id(id))
            .ok()
            .flatten();
        let Some(path) = path else {
            return;
        };
        self.close(false, window, cx);
        let _ = self.root.update(cx, |root, cx| {
            root.open_edit_session_dialog(&path, window, cx);
        });
    }

    fn remove_session(&mut self, id: u64, cx: &mut Context<Self>) {
        let _ = self.root.update(cx, |root, cx| {
            if let Some(path) = root.sessions.read(cx).path_by_id(id) {
                root.sessions
                    .update(cx, |sessions, cx| sessions.remove_entry(&path, cx));
            }
        });
        self.refresh_items(cx);
        cx.notify();
    }

    /// 标题栏中间的 VS Code Command Center 风格搜索入口。
    pub(crate) fn render_trigger(&self, entity: Entity<Self>, cx: &App) -> AnyElement {
        let theme = cx.theme();
        let bg = theme.secondary.opacity(0.65);
        let hover_bg = theme.secondary;
        let border = theme.border;
        let muted = theme.muted_foreground;
        let shortcut = if cfg!(target_os = "macos") {
            "⌘⇧P"
        } else {
            "Ctrl+Shift+P"
        };

        // 相对整个窗口宽度绝对居中，避免被右侧窗口控制按钮和工具按钮挤偏；
        // 两侧对称留白在窗口变窄时自动收缩搜索框，防止与左右按钮重叠。
        let side_guard = if cfg!(target_os = "macos") {
            px(160.)
        } else {
            px(220.)
        };

        h_flex()
            .absolute()
            .inset_0()
            .px(side_guard)
            .items_center()
            .justify_center()
            .child(
                div()
                    .id("command-center-area")
                    .w_full()
                    .max_w(px(TRIGGER_MAX_WIDTH))
                    .occlude()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        h_flex()
                            .id("command-center-trigger")
                            .w_full()
                            .h(px(TRIGGER_HEIGHT))
                            .px_2()
                            .gap_2()
                            .items_center()
                            .justify_center()
                            .rounded(px(6.))
                            .border_1()
                            .border_color(border)
                            .bg(bg)
                            .text_xs()
                            .text_color(muted)
                            .cursor(CursorStyle::PointingHand)
                            .hover(move |style| style.bg(hover_bg))
                            .on_click(move |_, window, cx| {
                                entity.update(cx, |palette, cx| palette.open(window, cx));
                            })
                            .child(
                                Icon::new(IconName::Search)
                                    .w(px(13.))
                                    .h(px(13.))
                                    .flex_shrink_0(),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .child("搜索会话或命令…"),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .text_color(muted.opacity(0.75))
                                    .child(shortcut),
                            ),
                    ),
            )
            .into_any_element()
    }

    /// 展开后的顶部居中浮动命令面板（VS Code Quick Input 风格）。
    pub(crate) fn render_overlay(&self, entity: Entity<Self>, cx: &App) -> Option<AnyElement> {
        if !self.open {
            return None;
        }
        let theme = cx.theme();
        let popover_bg = theme.popover;
        let popover_fg = theme.popover_foreground;
        let border = theme.border;
        let muted = theme.muted_foreground;

        let mut list_children: Vec<AnyElement> = Vec::new();
        let mut last_section: Option<&'static str> = None;

        for (ix, item) in self.items.iter().enumerate() {
            let section = item.section_label();
            if last_section != Some(section) {
                last_section = Some(section);
                list_children.push(
                    div()
                        .px_2()
                        .pt_1p5()
                        .pb_0p5()
                        .text_xs()
                        .text_color(muted)
                        .child(section)
                        .into_any_element(),
                );
            }
            let selected = self.selected == ix;
            list_children.push(self.render_item_row(ix, item, selected, entity.clone(), cx));
        }

        if list_children.is_empty() {
            list_children.push(
                div()
                    .px_3()
                    .py_4()
                    .flex()
                    .justify_center()
                    .text_xs()
                    .text_color(muted)
                    .child("没有匹配的会话或命令")
                    .into_any_element(),
            );
        }

        let close_backdrop = entity.clone();
        let up_entity = entity.clone();
        let down_entity = entity.clone();
        let esc_entity = entity;

        Some(
            gpui::deferred(
                div()
                    .id("command-palette-overlay")
                    .absolute()
                    .inset_0()
                    .flex()
                    .justify_center()
                    .items_start()
                    .child(
                        // 点击外部空白区域立即关闭面板，并拦截事件避免误触底层终端。
                        div()
                            .id("command-palette-backdrop")
                            .absolute()
                            .inset_0()
                            .occlude()
                            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                                cx.stop_propagation();
                                close_backdrop
                                    .update(cx, |palette, cx| palette.close(true, window, cx));
                            }),
                    )
                    .child(
                        v_flex()
                            .id("command-palette-card")
                            .relative()
                            .mt(px(6.))
                            .mx_3()
                            .w(px(PALETTE_WIDTH))
                            .max_w(px(PALETTE_WIDTH))
                            .occlude()
                            .bg(popover_bg)
                            .text_color(popover_fg)
                            .border_1()
                            .border_color(border)
                            .rounded(px(8.))
                            .shadow_lg()
                            .overflow_hidden()
                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                cx.stop_propagation();
                            })
                            .on_scroll(|_, _, cx| cx.stop_propagation())
                            .capture_action(move |_: &MoveUp, window, cx| {
                                window.prevent_default();
                                cx.stop_propagation();
                                up_entity.update(cx, |palette, cx| palette.step_selection(-1, cx));
                            })
                            .capture_action(move |_: &MoveDown, window, cx| {
                                window.prevent_default();
                                cx.stop_propagation();
                                down_entity.update(cx, |palette, cx| palette.step_selection(1, cx));
                            })
                            .capture_action(move |_: &Escape, window, cx| {
                                window.prevent_default();
                                cx.stop_propagation();
                                esc_entity
                                    .update(cx, |palette, cx| palette.close(true, window, cx));
                            })
                            .child(
                                div().p_2().border_b_1().border_color(border).child(
                                    Input::new(&self.input)
                                        .cleanable(true)
                                        .aria_label("搜索会话或命令"),
                                ),
                            )
                            .child(
                                v_flex()
                                    .id("command-palette-list")
                                    .max_h(px(ROW_HEIGHT * 10.))
                                    .overflow_y_scroll()
                                    .track_scroll(&self.scroll)
                                    .p_1()
                                    .on_mouse_down(MouseButton::Left, |_, window, cx| {
                                        window.prevent_default();
                                        cx.stop_propagation();
                                    })
                                    .children(list_children),
                            )
                            .child(
                                h_flex()
                                    .px_3()
                                    .py_1()
                                    .border_t_1()
                                    .border_color(border)
                                    .justify_between()
                                    .text_xs()
                                    .text_color(muted)
                                    .on_mouse_down(MouseButton::Left, |_, window, cx| {
                                        window.prevent_default();
                                        cx.stop_propagation();
                                    })
                                    .child("↑↓ 选择 · Enter 执行 · 输入 > 仅搜命令")
                                    .child("Esc 关闭"),
                            ),
                    ),
            )
            .into_any_element(),
        )
    }

    fn render_item_row(
        &self,
        ix: usize,
        item: &PaletteItem,
        selected: bool,
        entity: Entity<Self>,
        cx: &App,
    ) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let clicked_item = item.clone();
        let click_entity = entity.clone();

        let row_body: AnyElement = match item {
            PaletteItem::Session(session) => {
                let id = session.id;
                let edit_entity = entity.clone();
                let delete_entity = entity;
                let endpoint = session.endpoint();
                let folder = session.folder.clone();
                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .gap_2()
                    .child(match session.system_icon() {
                        Some(icon) => icon.element().into_any_element(),
                        None => assets::ui_icon(IconName::Globe).into_any_element(),
                    })
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .text_sm()
                                    .child(session.name.clone()),
                            )
                            .when_some(folder, |row, folder| {
                                row.child(
                                    div().flex_none().text_xs().text_color(muted).child(folder),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_xs()
                            .text_color(muted)
                            .child(endpoint),
                    )
                    .child(
                        h_flex()
                            .flex_none()
                            .items_center()
                            .gap_0p5()
                            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                                window.prevent_default();
                                cx.stop_propagation();
                            })
                            .child(
                                Button::new(SharedString::from(format!("palette-edit-{id}")))
                                    .ghost()
                                    .xsmall()
                                    .icon(assets::ui_icon(IconName::Settings2))
                                    .tooltip("编辑会话")
                                    .tooltip_placement(Placement::Top)
                                    .on_click(move |_, window, cx| {
                                        cx.stop_propagation();
                                        edit_entity.update(cx, |palette, cx| {
                                            palette.edit_session(id, window, cx)
                                        });
                                    }),
                            )
                            .child(
                                Button::new(SharedString::from(format!("palette-delete-{id}")))
                                    .ghost()
                                    .xsmall()
                                    .icon(assets::ui_icon(IconName::Delete))
                                    .tooltip("删除会话")
                                    .tooltip_placement(Placement::Top)
                                    .on_click(move |_, _, cx| {
                                        cx.stop_propagation();
                                        delete_entity.update(cx, |palette, cx| {
                                            palette.remove_session(id, cx)
                                        });
                                    }),
                            ),
                    )
                    .into_any_element()
            }
            PaletteItem::Command(command) => h_flex()
                .w_full()
                .min_w_0()
                .items_center()
                .gap_2()
                .child(assets::ui_icon(command.icon.clone()))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_sm()
                        .child(command.title),
                )
                .when_some(command.shortcut, |row, shortcut| {
                    row.child(
                        div()
                            .flex_none()
                            .text_xs()
                            .text_color(muted)
                            .child(shortcut),
                    )
                })
                .into_any_element(),
        };

        ListItem::new(("command-palette-item", ix))
            .h(px(ROW_HEIGHT))
            .flex_none()
            .py_0()
            .px_2()
            .w_full()
            .rounded(px(4.))
            .selected(selected)
            .child(row_body)
            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
            })
            .on_click(move |_, window, cx| {
                click_entity.update(cx, |palette, cx| {
                    palette.execute_item(clicked_item.clone(), window, cx);
                });
            })
            .into_any_element()
    }
}

impl PaletteItem {
    fn section_label(&self) -> &'static str {
        match self {
            Self::Session(_) => "已保存会话",
            Self::Command(_) => "常用命令",
        }
    }
}

fn available_commands(context: PaletteContext) -> Vec<CommandEntry> {
    let mac = cfg!(target_os = "macos");
    let mut commands = vec![
        CommandEntry {
            id: CommandId::NewLocalTerminal,
            title: "新建本地终端",
            keywords: "new local terminal shell tab 新建 本地 终端",
            shortcut: Some(if mac { "⌘N" } else { "Ctrl+Shift+N" }),
            icon: IconName::SquareTerminal,
        },
        CommandEntry {
            id: CommandId::NewSshSession,
            title: "新建 SSH 会话",
            keywords: "new ssh session connect host remote 新建 远程 连接 会话",
            shortcut: Some(if mac { "⌘⇧M" } else { "Ctrl+Shift+M" }),
            icon: IconName::Plus,
        },
    ];
    if context.remote_active {
        commands.push(CommandEntry {
            id: CommandId::ToggleFilesSidebar,
            title: if context.files_visible {
                "隐藏 SFTP 文件管理器"
            } else {
                "显示 SFTP 文件管理器"
            },
            keywords: "sftp files file manager sidebar toggle 文件 管理器 隐藏 显示",
            shortcut: Some(if mac { "⌘⇧G" } else { "Ctrl+Shift+G" }),
            icon: IconName::Folder,
        });
    }
    if context.has_tabs {
        commands.push(CommandEntry {
            id: CommandId::SearchTerminal,
            title: "在终端中查找",
            keywords: "search find grep terminal regex 查找 搜索 终端 正则",
            shortcut: Some(if mac { "⌘F" } else { "Ctrl+Shift+F" }),
            icon: IconName::Search,
        });
        commands.push(CommandEntry {
            id: CommandId::SplitRight,
            title: "向右分屏",
            keywords: "split right horizontal pane 向右 分屏",
            shortcut: Some(if mac { "⌘D" } else { "Ctrl+Shift+D" }),
            icon: IconName::PanelRightOpen,
        });
        commands.push(CommandEntry {
            id: CommandId::SplitDown,
            title: "向下分屏",
            keywords: "split down vertical pane 向下 分屏",
            shortcut: Some(if mac { "⌘⇧D" } else { "Ctrl+Shift+S" }),
            icon: IconName::PanelBottomOpen,
        });
    }
    commands.push(CommandEntry {
        id: CommandId::OpenSettings,
        title: "打开设置",
        keywords: "settings preferences config theme font 设置 配置 偏好 主题 字体",
        shortcut: Some(if mac { "⌘," } else { "Ctrl+," }),
        icon: IconName::Settings,
    });
    commands.push(CommandEntry {
        id: CommandId::CheckUpdates,
        title: "检查更新",
        keywords: "update upgrade version release 检查 更新 升级",
        shortcut: None,
        icon: IconName::CircleArrowUp,
    });
    commands
}

fn build_items(
    raw_query: &str,
    sessions: &[SessionSummary],
    context: PaletteContext,
) -> Vec<PaletteItem> {
    let trimmed = raw_query.trim_start();
    let (commands_only, query) = match trimmed.strip_prefix('>') {
        Some(rest) => (true, rest.trim()),
        None => (false, trimmed.trim()),
    };
    let terms: Vec<String> = query
        .split_whitespace()
        .map(|term| term.to_lowercase())
        .collect();

    let mut out = Vec::new();
    if !commands_only {
        let mut matched_sessions: Vec<(u8, usize, &SessionSummary)> = sessions
            .iter()
            .enumerate()
            .filter_map(|(ix, session)| {
                let rank = match_session(session, &terms)?;
                Some((rank, ix, session))
            })
            .collect();
        matched_sessions.sort_by_key(|(rank, ix, _)| (*rank, *ix));
        out.extend(
            matched_sessions
                .into_iter()
                .map(|(_, _, session)| PaletteItem::Session(session.clone())),
        );
    }

    let commands = available_commands(context);
    let mut matched_commands: Vec<(u8, usize, CommandEntry)> = commands
        .into_iter()
        .enumerate()
        .filter_map(|(ix, command)| {
            let rank = match_command(&command, &terms)?;
            Some((rank, ix, command))
        })
        .collect();
    matched_commands.sort_by_key(|(rank, ix, _)| (*rank, *ix));
    out.extend(
        matched_commands
            .into_iter()
            .map(|(_, _, command)| PaletteItem::Command(command)),
    );
    out
}

fn match_session(session: &SessionSummary, terms: &[String]) -> Option<u8> {
    if terms.is_empty() {
        return Some(0);
    }
    let name = session.name.to_lowercase();
    let endpoint = session.endpoint().to_lowercase();
    let folder = session
        .folder
        .as_deref()
        .map(str::to_lowercase)
        .unwrap_or_default();
    let haystack = format!("{name} {endpoint} {folder}");
    if !terms.iter().all(|term| haystack.contains(term)) {
        return None;
    }
    let first = &terms[0];
    if name.starts_with(first) {
        Some(0)
    } else if endpoint.starts_with(first) || session.host.to_lowercase().starts_with(first) {
        Some(1)
    } else {
        Some(2)
    }
}

fn match_command(command: &CommandEntry, terms: &[String]) -> Option<u8> {
    if terms.is_empty() {
        return Some(0);
    }
    let title = command.title.to_lowercase();
    let haystack = format!(
        "{title} {} {}",
        command.keywords.to_lowercase(),
        command.shortcut.unwrap_or_default().to_lowercase()
    );
    if !terms.iter().all(|term| haystack.contains(term)) {
        return None;
    }
    if title.starts_with(&terms[0]) {
        Some(0)
    } else {
        Some(1)
    }
}

fn step_index(current: usize, len: usize, delta: isize) -> usize {
    if len == 0 {
        return 0;
    }
    (current as isize + delta).rem_euclid(len as isize) as usize
}

/// 将候选项下标映射到滚动容器内包含分组标题的实际子元素下标。
fn scroll_child_index(items: &[PaletteItem], target: usize) -> Option<usize> {
    let mut child_ix = 0;
    let mut last_section: Option<&'static str> = None;
    for (ix, item) in items.iter().enumerate() {
        let section = item.section_label();
        if last_section != Some(section) {
            last_section = Some(section);
            child_ix += 1;
        }
        if ix == target {
            return Some(child_ix);
        }
        child_ix += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sftp_toggle_restores_terminal_focus() {
        for files_visible in [true, false] {
            let items = build_items(
                "> sftp",
                &[],
                PaletteContext {
                    remote_active: true,
                    has_tabs: true,
                    files_visible,
                },
            );
            assert_eq!(items.len(), 1);
            assert!(items[0].restores_terminal_focus());
        }
        assert!(
            !build_items("> settings", &[], PaletteContext::default())[0].restores_terminal_focus()
        );
    }

    #[test]
    fn no_unmanageable_folder_creation() {
        assert!(build_items("> new folder", &[], PaletteContext::default()).is_empty());
    }

    fn sample_sessions() -> Vec<SessionSummary> {
        vec![
            SessionSummary {
                id: 1,
                name: "Prod API".into(),
                folder: Some("Production".into()),
                user: "deploy".into(),
                host: "10.0.1.20".into(),
                port: 22,
                system: Some("ubuntu".into()),
            },
            SessionSummary {
                id: 2,
                name: "Dev Box".into(),
                folder: None,
                user: "root".into(),
                host: "172.22.1.33".into(),
                port: 2222,
                system: None,
            },
        ]
    }

    #[test]
    fn empty_query_returns_sessions_then_commands() {
        let items = build_items(
            "",
            &sample_sessions(),
            PaletteContext {
                has_tabs: true,
                remote_active: true,
                files_visible: false,
            },
        );
        assert!(matches!(&items[0], PaletteItem::Session(s) if s.id == 1));
        assert!(matches!(&items[1], PaletteItem::Session(s) if s.id == 2));
        assert!(matches!(
            &items[2],
            PaletteItem::Command(c) if c.id == CommandId::NewLocalTerminal
        ));
    }

    #[test]
    fn greater_than_prefix_filters_to_commands_only() {
        let items = build_items("> 设置", &sample_sessions(), PaletteContext::default());
        assert_eq!(items.len(), 1);
        assert!(matches!(
            &items[0],
            PaletteItem::Command(c) if c.id == CommandId::OpenSettings
        ));
    }

    #[test]
    fn session_search_matches_folder_user_host_and_port() {
        let sessions = sample_sessions();
        let by_host = build_items("172.22 2222", &sessions, PaletteContext::default());
        assert_eq!(by_host.len(), 1);
        assert!(matches!(&by_host[0], PaletteItem::Session(s) if s.id == 2));

        let by_folder = build_items("production deploy", &sessions, PaletteContext::default());
        assert_eq!(by_folder.len(), 1);
        assert!(matches!(&by_folder[0], PaletteItem::Session(s) if s.id == 1));
    }

    #[test]
    fn selection_wraps_and_scroll_index_accounts_for_section_headers() {
        let items = build_items("", &sample_sessions(), PaletteContext::default());
        assert_eq!(step_index(0, items.len(), -1), items.len() - 1);
        assert_eq!(step_index(items.len() - 1, items.len(), 1), 0);
        // Header 0 ("已保存会话") -> item 0 at child 1, item 1 at child 2;
        // Header 1 ("常用命令") at child 3 -> item 2 at child 4.
        assert_eq!(scroll_child_index(&items, 0), Some(1));
        assert_eq!(scroll_child_index(&items, 1), Some(2));
        assert_eq!(scroll_child_index(&items, 2), Some(4));
    }
}
