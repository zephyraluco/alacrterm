use super::*;
use russh::client::KeyboardInteractiveAuthResponse;
/// `keyboard-interactive` 最多交互轮数（防止异常服务端无限循环）。
const MAX_KBD_INTERACTIVE_ROUNDS: usize = 16;

/// RFC 4256 `keyboard-interactive` 认证（PAM / 堡垒机 / 2FA OTP）。
pub(super) async fn try_keyboard_interactive(
    handle: &mut client::Handle<ClientHandler>,
    params: &SshParams,
    events: &EventSink,
    state: &mut AuthState,
    prefill: Option<&SecretString>,
    prompted: &mut bool,
) -> Result<bool, SshError> {
    let mut response = handle
        .authenticate_keyboard_interactive_start(&params.user, None)
        .await?;

    for _ in 0..MAX_KBD_INTERACTIVE_ROUNDS {
        match response {
            KeyboardInteractiveAuthResponse::Success => return Ok(true),
            KeyboardInteractiveAuthResponse::Failure {
                remaining_methods,
                partial_success,
            } => {
                state.allowed = remaining_methods;
                state.partial = partial_success;
                if *prompted {
                    state.reason = "交互式认证未通过".into();
                }
                return Ok(false);
            }
            KeyboardInteractiveAuthResponse::InfoRequest {
                name,
                instructions,
                prompts,
            } => {
                if prompts.is_empty() {
                    if !instructions.trim().is_empty() {
                        events.status(instructions.trim().to_string());
                    }
                    response = handle
                        .authenticate_keyboard_interactive_respond(Vec::new())
                        .await?;
                    continue;
                }

                events.status("正在等待交互式认证输入 …");
                let prompt_count = prompts.len();
                let challenges = prompts
                    .into_iter()
                    .map(|item| KeyboardInteractiveChallenge {
                        prompt: item.prompt,
                        echo: item.echo,
                    })
                    .collect();

                let kind = AuthPromptKind::KeyboardInteractive {
                    name,
                    instructions,
                    prompts: challenges,
                };
                let index = kind.password_index().filter(|_| state.pending.is_none());
                let first = !*prompted;
                if first {
                    state.tried.push("keyboard-interactive".into());
                }
                *prompted = true;
                let mut values = if events.is_interactive() {
                    let answer =
                        ask_auth_prompt(params, kind, events, prefill.filter(|_| index.is_some()))
                            .await?;
                    state.answers(answer, index)
                } else if let Some(password) =
                    prefill.filter(|_| first && index == Some(0) && prompt_count == 1)
                {
                    vec![password.expose().to_owned()]
                } else {
                    return Err(SshError::Auth {
                        tried: "keyboard-interactive".into(),
                        reason: "独立连接需要交互式认证".into(),
                    });
                };

                values.resize_with(prompt_count, String::new);
                response = handle
                    .authenticate_keyboard_interactive_respond(values)
                    .await?;
            }
        }
    }

    Err(SshError::Auth {
        tried: "keyboard-interactive".into(),
        reason: "交互式认证轮数过多，已终止".into(),
    })
}
