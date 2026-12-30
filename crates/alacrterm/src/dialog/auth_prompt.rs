//! SSH 交互式认证对话框：处理加密私钥口令与 `keyboard-interactive`（PAM / 堡垒机 / 2FA OTP）。

use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, Focusable as _, IntoElement,
    ParentElement as _, Styled as _, WeakEntity, Window, div, px,
};
use gpui_kit::component::{
    ActiveTheme as _, WindowExt as _, h_flex,
    input::{Input, InputState},
    switch::Switch,
    v_flex,
};
use views::terminal::AuthPromptHandler;
use views::terminal::model::{AuthPrompt, AuthPromptKind, AuthPromptResponse};

use crate::AppRoot;

/// 构造交互式认证弹窗回调。
pub(crate) fn auth_prompt_handler(
    root: WeakEntity<AppRoot>,
    candidate: Option<crate::sessions::SessionRecord>,
) -> AuthPromptHandler {
    std::sync::Arc::new(move |prompt: &AuthPrompt, cx: &mut App| {
        let prompt = prompt.clone();
        let candidate = candidate.clone();
        let root = root.clone();
        AppRoot::defer_after_update(root, cx, move |root, window, cx| {
            root.open_auth_prompt_dialog(prompt, candidate, window, cx);
        });
    })
}

impl AppRoot {
    fn open_auth_prompt_dialog(
        &mut self,
        prompt: AuthPrompt,
        candidate: Option<crate::sessions::SessionRecord>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sessions = self.sessions.clone();
        let password_index = prompt.kind.password_index();
        let candidate = candidate.filter(|r| {
            password_index.is_some()
                && r.host == prompt.host
                && r.user == prompt.user
                && r.port == prompt.port
                && sessions.read(cx).current_connection(r).is_some()
        });
        let remember = std::rc::Rc::new(std::cell::Cell::new(false));
        let (title, inputs): (String, Vec<(String, Entity<InputState>)>) = match &prompt.kind {
            AuthPromptKind::Password => {
                let input = cx.new(|cx| InputState::new(window, cx).masked(true));
                ("SSH 密码认证".into(), vec![("登录密码".into(), input)])
            }
            AuthPromptKind::KeyPassphrase { key_name, .. } => {
                let input = cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder(format!("输入私钥 {key_name} 的口令"))
                        .masked(true)
                });
                (
                    "解锁 SSH 私钥".to_string(),
                    vec![("私钥口令".to_string(), input)],
                )
            }
            AuthPromptKind::KeyboardInteractive { name, prompts, .. } => {
                let title = if name.trim().is_empty() {
                    "SSH 交互式认证".to_string()
                } else {
                    name.trim().to_string()
                };
                let inputs = prompts
                    .iter()
                    .enumerate()
                    .map(|(ix, challenge)| {
                        let label = if challenge.prompt.trim().is_empty() {
                            format!("认证输入 {}", ix + 1)
                        } else {
                            challenge.prompt.trim().trim_end_matches(':').to_string()
                        };
                        let masked = !challenge.echo;
                        let input = cx.new(|cx| {
                            let mut state = InputState::new(window, cx);
                            if password_index == Some(ix)
                                && let Some(value) = prompt.password_prefill()
                            {
                                state = state.default_value(value.to_owned());
                            }
                            if masked { state.masked(true) } else { state }
                        });
                        (label, input)
                    })
                    .collect();
                (title, inputs)
            }
        };

        if let Some((_, first_input)) = inputs.first() {
            let focus = first_input.read(cx).focus_handle(cx);
            window.focus(&focus, cx);
        }

        window.open_dialog(cx, move |dialog, _window, cx| {
            let submit_prompt = prompt.clone();
            let cancel_prompt = prompt.clone();
            let close_prompt = prompt.clone();
            let submit_inputs: Vec<Entity<InputState>> =
                inputs.iter().map(|(_, input)| input.clone()).collect();
            let mut body = v_flex()
                .gap_3()
                .child(auth_prompt_body(&prompt, &inputs, cx));
            if let Some(record) = &candidate {
                let flag = remember.clone();
                body = body.child(
                    h_flex()
                        .gap_2()
                        .text_sm()
                        .child(
                            Switch::new("save-login-password")
                                .checked(flag.get())
                                .on_click(move |next: &bool, window, _| {
                                    flag.set(*next);
                                    window.refresh();
                                }),
                        )
                        .child(if record.password.is_some() {
                            "认证成功后替换无法读取的密码"
                        } else {
                            "认证成功后保存登录密码"
                        }),
                );
            }
            let save = remember.clone();
            let candidate = candidate.clone();
            let sessions = sessions.clone();

            let footer = ui::dialog::footer(Some("取消"), "确认", true);

            dialog
                .title(title.clone())
                .w(px(440.))
                .footer(footer)
                .on_ok(move |_, _, cx| {
                    let values = submit_inputs
                        .iter()
                        .map(|input| input.read(cx).value().to_string())
                        .collect();
                    if let Some(expected) = candidate.clone().filter(|_| save.get()) {
                        let rx = submit_prompt.submit_and_save(values);
                        let sessions = sessions.clone();

                        cx.spawn(async move |cx| {
                            if let Ok(password) = rx.await {
                                sessions.update(cx, |state, cx| {
                                    state.save_login_password(&expected, password.expose(), cx);
                                });
                            }
                        })
                        .detach();
                    } else {
                        submit_prompt.respond(AuthPromptResponse::Submit(values));
                    }
                    true
                })
                .on_cancel(move |_, _, _| {
                    cancel_prompt.respond(AuthPromptResponse::Cancel);
                    true
                })
                .on_close(move |_, _, _| {
                    close_prompt.respond(AuthPromptResponse::Cancel);
                })
                .child(body)
        });
    }
}

fn auth_prompt_body(
    prompt: &AuthPrompt,
    inputs: &[(String, Entity<InputState>)],
    cx: &App,
) -> AnyElement {
    let muted = cx.theme().muted_foreground;
    let danger = cx.theme().danger;

    let mut content = v_flex().gap_3().child(
        h_flex()
            .gap_2()
            .items_center()
            .child(
                div()
                    .flex_shrink_0()
                    .text_sm()
                    .text_color(muted)
                    .child("主机"),
            )
            .child(div().text_sm().child(prompt.endpoint())),
    );

    match &prompt.kind {
        AuthPromptKind::Password => {}
        AuthPromptKind::KeyPassphrase {
            key_path, error, ..
        } => {
            content = content.child(
                v_flex()
                    .gap_1()
                    .child(div().text_xs().text_color(muted).child("私钥路径"))
                    .child(div().text_xs().child(key_path.display().to_string())),
            );
            if let Some(error) = error {
                content = content.child(div().text_xs().text_color(danger).child(error.clone()));
            }
        }
        AuthPromptKind::KeyboardInteractive { instructions, .. } => {
            if !instructions.trim().is_empty() {
                content = content.child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child(instructions.trim().to_string()),
                );
            }
        }
    }

    for (label, input) in inputs {
        content = content.child(
            v_flex()
                .gap_1()
                .child(ui::dialog::field_label(label.clone(), cx))
                .child(Input::new(input)),
        );
    }

    content.into_any_element()
}
