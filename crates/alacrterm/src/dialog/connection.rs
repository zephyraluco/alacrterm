//! 「新建 SSH 会话」对话框：收集 SSH 连接参数，只往会话列表加一条记录、不开终端。

use gpui::{
    AnyElement, App, AppContext as _, AsyncApp, Context, Entity, IntoElement, ParentElement as _,
    PathPromptOptions, Styled as _, Window, div, px,
};
use gpui_kit::component::{
    ActiveTheme as _, WindowExt as _,
    button::Button,
    h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};
use std::{cell::Cell, rc::Rc};
use ui::dialog::{field, field_label};

use crate::AppRoot;
use crate::sessions::{SessionPath, SessionRecord};
use sessions::session::PasswordChange;

const DEFAULT_SSH_PORT: u16 = 22;

/// 建连表单。
#[derive(Clone)]
pub(crate) struct ConnectionForm {
    host: Entity<InputState>,
    touched: Rc<[Cell<bool>; 3]>,
    port: Entity<InputState>,
    name: Entity<InputState>,
    user: Entity<InputState>,
    password: Entity<InputState>,
    saved_password: bool,
    clear_password: Rc<Cell<bool>>,
    key_file: Entity<InputState>,
}

impl ConnectionForm {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<AppRoot>) -> Self {
        let host = cx.new(|cx| InputState::new(window, cx).placeholder("例如：192.168.1.10"));
        let port =
            cx.new(|cx| InputState::new(window, cx).default_value(DEFAULT_SSH_PORT.to_string()));
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("例如：生产服务器"));
        let user = cx.new(|cx| InputState::new(window, cx).placeholder("例如：root"));
        let password = cx.new(|cx| InputState::new(window, cx).masked(true));
        let key_file =
            cx.new(|cx| InputState::new(window, cx).placeholder("未填密码和私钥时尝试 SSH Agent"));

        let touched = Rc::new([Cell::new(false), Cell::new(false), Cell::new(false)]);
        for (index, input) in [&host, &name, &user].into_iter().enumerate() {
            let fields = touched.clone();
            cx.subscribe(input, move |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Blur | InputEvent::Change)
                    && !fields[index].replace(true)
                {
                    cx.notify();
                }
            })
            .detach();
        }
        Self {
            touched,
            host,
            port,
            name,
            user,
            password,
            saved_password: false,
            clear_password: Rc::new(Cell::new(false)),
            key_file,
        }
    }

    fn from_record(record: &SessionRecord, window: &mut Window, cx: &mut Context<AppRoot>) -> Self {
        let mut form = Self::new(window, cx);
        form.saved_password = record.password.is_some();
        for (input, value) in [
            (&form.host, record.host.clone()),
            (&form.port, record.port.to_string()),
            (&form.name, record.name.to_string()),
            (&form.user, record.user.clone()),
            (&form.key_file, record.key_file.clone().unwrap_or_default()),
        ] {
            input.update(cx, |input, cx| input.set_value(value, window, cx));
        }
        form
    }

    /// 去掉首尾空白的输入值。
    fn trimmed(&self, input: &Entity<InputState>, cx: &App) -> String {
        input.read(cx).value().trim().to_string()
    }

    /// 端口：留空用默认端口。
    fn port(&self, cx: &App) -> Option<u16> {
        let port = self.trimmed(&self.port, cx);
        if port.is_empty() {
            return Some(DEFAULT_SSH_PORT);
        }
        port.parse::<u16>().ok().filter(|port| *port > 0)
    }

    /// 表单是否可提交。
    pub(crate) fn is_valid(&self, cx: &App) -> bool {
        self.port(cx).is_some()
            && !self.trimmed(&self.host, cx).is_empty()
            && !self.trimmed(&self.name, cx).is_empty()
            && !self.trimmed(&self.user, cx).is_empty()
    }

    /// 依据表单内容生成一条会话记录。
    pub(crate) fn build(&self, cx: &App) -> Option<SessionRecord> {
        if !self.is_valid(cx) {
            return None;
        }
        let key_file = self.trimmed(&self.key_file, cx);
        Some(SessionRecord {
            id: 0,
            name: self.trimmed(&self.name, cx),
            user: self.trimmed(&self.user, cx),
            host: self.trimmed(&self.host, cx),
            port: self.port(cx)?,
            password: None,
            key_file: (!key_file.is_empty()).then_some(key_file),
            system: None,
        })
    }

    fn required_error(
        &self,
        index: usize,
        input: &Entity<InputState>,
        message: &'static str,
        cx: &App,
    ) -> Option<gpui::Div> {
        (self.touched[index].get() && self.trimmed(input, cx).is_empty())
            .then(|| field_error(message, cx))
    }

    fn render_fields(&self, cx: &mut App) -> AnyElement {
        let host_port_row = h_flex()
            .gap_3()
            .items_start()
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .child(field_label("主机地址", cx))
                    .child(Input::new(&self.host))
                    .children(self.required_error(0, &self.host, "请输入主机地址", cx)),
            )
            .child(
                v_flex()
                    .w(px(96.))
                    .flex_shrink_0()
                    .gap_1()
                    .child(field_label("端口", cx))
                    .child(Input::new(&self.port))
                    .children(
                        self.port(cx)
                            .is_none()
                            .then(|| field_error("范围 1–65535", cx)),
                    ),
            );

        let key_file_input = self.key_file.clone();
        let key_file_row = v_flex()
            .gap_1()
            .child(field_label("私钥文件（可选）", cx))
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(div().flex_1().min_w_0().child(Input::new(&self.key_file)))
                    .child(Button::new("browse-ssh-key").label("浏览…").on_click(
                        move |_, window, cx| {
                            let picked = cx.prompt_for_paths(PathPromptOptions {
                                files: true,
                                directories: false,
                                multiple: false,
                                prompt: Some("选择 SSH 私钥文件".into()),
                            });
                            let window_handle = window.window_handle();
                            let input = key_file_input.clone();
                            cx.spawn(async move |cx: &mut AsyncApp| {
                                let Ok(Ok(Some(paths))) = picked.await else {
                                    return;
                                };
                                let Some(path) = paths.into_iter().next() else {
                                    return;
                                };
                                let text = path.to_string_lossy().into_owned();
                                let _ = window_handle.update(cx, |_, window, cx| {
                                    input.update(cx, |state, cx| {
                                        state.set_value(text, window, cx);
                                    });
                                });
                            })
                            .detach();
                        },
                    )),
            );

        v_flex()
            .gap_3()
            .child(host_port_row)
            .child(field("名称", &self.name, cx).children(self.required_error(
                1,
                &self.name,
                "请输入会话名称",
                cx,
            )))
            .child(
                field("用户名", &self.user, cx).children(self.required_error(
                    2,
                    &self.user,
                    "请输入用户名",
                    cx,
                )),
            )
            .child(field(
                if self.saved_password {
                    if self.clear_password.get() {
                        "密码（留空将清除）"
                    } else {
                        "密码（留空保留原密码）"
                    }
                } else {
                    "密码"
                },
                &self.password,
                cx,
            ))
            .children(self.saved_password.then(|| {
                let clear = self.clear_password.clone();
                let password = self.password.clone();
                Button::new("clear-saved-password")
                    .label(if clear.get() {
                        "撤销清除"
                    } else {
                        "清除已保存的密码"
                    })
                    .on_click(move |_, window, cx| {
                        clear.set(!clear.get());
                        if clear.get() {
                            password.update(cx, |input, cx| input.set_value("", window, cx));
                        }
                        window.refresh();
                    })
            }))
            .child(key_file_row)
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child("密码在本机加密并自动解锁。也可使用 SSH 密钥或交互认证。"),
            )
            .into_any_element()
    }
}

/// 只在对应字段下方提示错误。
fn field_error(message: &'static str, cx: &App) -> gpui::Div {
    div().text_xs().text_color(cx.theme().danger).child(message)
}

impl AppRoot {
    pub(crate) fn open_edit_session_dialog(
        &mut self,
        path: &[usize],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(record) = self.sessions.read(cx).record(path) else {
            return;
        };
        self.open_session_form(Some(record), None, window, cx);
    }

    pub(crate) fn open_new_session_dialog(
        &mut self,
        folder: Option<SessionPath>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_session_form(None, folder, window, cx);
    }

    fn open_session_form(
        &mut self,
        existing: Option<SessionRecord>,
        folder: Option<SessionPath>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(folder) = self
            .sessions
            .read(cx)
            .target(folder.as_deref().unwrap_or_default())
        else {
            return;
        };
        let form = match &existing {
            Some(record) => ConnectionForm::from_record(record, window, cx),
            None => ConnectionForm::new(window, cx),
        };
        let (title, action) = if existing.is_some() {
            ("编辑 SSH 会话", "保存")
        } else {
            (ui::commands::NEW_SSH.title, "创建")
        };
        let sessions = self.sessions.clone();
        let saving = Rc::new(Cell::new(false));
        let dialog_id = Rc::new(Cell::new(None));
        let id = dialog_id.clone();
        let opened = window.open_dialog(cx, move |dialog, _, cx| {
            let busy = saving.get();
            let saving = saving.clone();
            let id = id.clone();
            let sessions = sessions.clone();
            let submit = form.clone();
            let existing = existing.clone();
            dialog
                .title(title)
                .w(px(420.))
                .keyboard(!busy)
                .close_button(!busy)
                .overlay_closable(!busy)
                .footer(ui::dialog::footer(
                    (!busy).then_some("取消"),
                    if busy { "保存中…" } else { action },
                    !busy && form.is_valid(cx),
                ))
                .on_ok(move |_, window, cx| {
                    let Some(mut record) = submit.build(cx) else {
                        return false;
                    };
                    if saving.replace(true) {
                        return false;
                    }
                    let task = sessions.update(cx, |state, cx| {
                        let password = submit.password.read(cx).value();
                        let parent = if let Some(original) = &existing {
                            if state.current_connection(original).is_none() {
                                crate::app_config::report_error(
                                    "会话已变更，请重新打开编辑窗口".into(),
                                    cx,
                                );
                                return gpui::Task::ready(false);
                            }
                            record.id = original.id;
                            None
                        } else {
                            Some(folder)
                        };
                        let change = if !password.is_empty() {
                            PasswordChange::Set(password.as_str().into())
                        } else if parent.is_some() || submit.clear_password.get() {
                            PasswordChange::Clear
                        } else {
                            PasswordChange::Keep
                        };
                        state.commit_record(record, parent, change, cx)
                    });
                    window.refresh();
                    let handle = window.window_handle();
                    let saving = saving.clone();
                    let id = id.get();
                    cx.spawn(async move |cx: &mut AsyncApp| {
                        let success = task.await;
                        saving.set(false);
                        let _ = handle.update(cx, |_, window, cx| {
                            if success && let Some(id) = id {
                                window.close_dialog_by_id(id, cx);
                            }
                            window.refresh();
                        });
                    })
                    .detach();
                    false
                })
                .child(form.render_fields(cx))
        });
        dialog_id.set(Some(opened));
    }
}
