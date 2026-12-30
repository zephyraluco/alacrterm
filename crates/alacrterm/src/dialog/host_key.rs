//! 首次连接或主机密钥变更时核对指纹。

use gpui::{
    App, Context, IntoElement, ParentElement as _, Styled as _, WeakEntity, Window, div, px,
};
use gpui_kit::component::{ActiveTheme as _, WindowExt as _, h_flex, v_flex};
use views::terminal::HostKeyPromptHandler;
use views::terminal::model::{HostKeyDecision, HostKeyPrompt};

use crate::AppRoot;

/// 造主机密钥确认回调。
pub(crate) fn host_key_prompt_handler(root: WeakEntity<AppRoot>) -> HostKeyPromptHandler {
    std::sync::Arc::new(move |prompt: &HostKeyPrompt, cx: &mut App| {
        let prompt = prompt.clone();
        let root = root.clone();
        AppRoot::defer_after_update(root, cx, move |root, window, cx| {
            root.open_host_key_dialog(prompt, window, cx);
        });
    })
}

impl AppRoot {
    /// 弹「信任这台主机吗」对话框。
    fn open_host_key_dialog(
        &mut self,
        prompt: HostKeyPrompt,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let changed = prompt.previous_fingerprint.is_some();

        window.open_dialog(cx, move |dialog, _window, cx| {
            let accept = prompt.clone();
            let reject = prompt.clone();
            let body = host_key_body(&prompt, cx);
            let footer = if changed {
                ui::dialog::footer(Some("取消"), "更新", true)
            } else {
                ui::dialog::footer(Some("不信任"), "信任并继续", true)
            };

            dialog
                .title(if changed {
                    "主机密钥已变更"
                } else {
                    "未知主机密钥"
                })
                .w(px(480.))
                .footer(footer)
                .on_ok(move |_, _, _| {
                    accept.respond(if changed {
                        HostKeyDecision::Replace
                    } else {
                        HostKeyDecision::Accept
                    });
                    true
                })
                .on_cancel(move |_, _, _| {
                    reject.respond(HostKeyDecision::Reject);
                    true
                })
                .on_close({
                    let reject = prompt.clone();
                    move |_, _, _| reject.respond(HostKeyDecision::Reject)
                })
                .child(body)
        });
    }
}

/// 对话框正文。
fn host_key_body(prompt: &HostKeyPrompt, cx: &App) -> gpui::AnyElement {
    let muted = cx.theme().muted_foreground;
    let fingerprint = |label: &'static str, value: &str| {
        v_flex()
            .gap_1()
            .child(div().text_color(muted).child(label))
            .child(div().text_sm().child(value.to_owned()))
    };
    let body = v_flex().gap_2().child(
        h_flex()
            .gap_2()
            .flex_wrap()
            .items_center()
            .child(prompt.endpoint())
            .child(
                div()
                    .text_sm()
                    .text_color(muted)
                    .child(prompt.key_type.clone()),
            ),
    );
    if let Some(old) = &prompt.previous_fingerprint {
        body.child(fingerprint("旧指纹", old))
            .child(fingerprint("新指纹", &prompt.fingerprint))
            .into_any_element()
    } else {
        body.child(fingerprint("指纹", &prompt.fingerprint))
            .child(
                div()
                    .pt_1()
                    .text_xs()
                    .text_color(muted)
                    .child("请向管理员核对指纹。信任后将保存此密钥。"),
            )
            .into_any_element()
    }
}
