//! 「新建文件夹」对话框：给会话列表建一个文件夹。

use gpui::{App, AppContext as _, Context, Entity, ParentElement as _, Window, px};
use gpui_kit::component::{WindowExt as _, input::InputState};

use crate::AppRoot;
use crate::sessions::SessionPath;

/// 文件夹表单。
#[derive(Clone)]
pub(crate) struct FolderForm {
    name: Entity<InputState>,
}

impl FolderForm {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<AppRoot>) -> Self {
        Self {
            name: cx.new(|cx| InputState::new(window, cx).placeholder("例如：生产环境")),
        }
    }

    /// 去掉首尾空白的文件夹名。
    fn trimmed_name(&self, cx: &App) -> String {
        self.name.read(cx).value().trim().to_string()
    }
}

impl AppRoot {
    /// 弹出「新建文件夹」对话框。
    pub(crate) fn open_new_folder_dialog(
        &mut self,
        parent: Option<SessionPath>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(parent) = self
            .sessions
            .read(cx)
            .target(parent.as_deref().unwrap_or_default())
        else {
            return;
        };
        let form = FolderForm::new(window, cx);
        let sessions = self.sessions.clone();

        window.open_dialog(cx, move |dialog, _window, cx| {
            let form_for_ok = form.clone();
            let sessions_for_ok = sessions.clone();
            let valid = !form.trimmed_name(cx).is_empty();

            let footer = ui::dialog::footer(Some("取消"), "创建", valid);

            dialog
                .title("新建文件夹")
                .w(px(360.))
                .footer(footer)
                .on_ok(move |_, _, cx| {
                    let name = form_for_ok.trimmed_name(cx);
                    if name.is_empty() {
                        return false;
                    }
                    sessions_for_ok
                        .update(cx, |state, cx| state.add_folder(name.into(), parent, cx));
                    true
                })
                .child(ui::dialog::field("名称", &form.name, cx))
        });
    }
}
