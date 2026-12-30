use super::*;
use russh::client::KeyboardInteractiveAuthResponse;

/// `keyboard-interactive` 最多交互轮数（防止异常服务端无限循环）。
const MAX_KBD_INTERACTIVE_ROUNDS: usize = 16;

/// RFC 4256 `keyboard-interactive` 认证（PAM / 堡垒机 / 2FA OTP）。
pub(super) async fn keyboard(
    handle: &mut client::Handle<ClientHandler>,
    params: &SshParams,
    events: &EventSink,
    state: &mut AuthState<'_>,
) -> Result<bool, SshError> {
    let mut prompted = false;
    let prefill = state.saved;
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
                if prompted && !partial_success {
                    state.password_rejected("交互式认证未通过");
                }
                // 质询已被拒绝或已经提交密码，避免重复尝试。
                if (prompted && !partial_success) || state.accepted.password.is_some() {
                    state.saved = None;
                    state.manual = false;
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
                let index = kind
                    .password_index()
                    .filter(|_| state.accepted.password.is_none());
                let first = !prompted;
                if first {
                    state.tried.push("keyboard-interactive".into());
                }
                prompted = true;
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
pub(super) async fn password(
    handle: &mut client::Handle<ClientHandler>,
    params: &SshParams,
    events: &EventSink,
    state: &mut AuthState<'_>,
    saved: Option<&SecretString>,
) -> Result<bool, SshError> {
    state.tried.push("密码".into());
    let secret = if let Some(p) = saved {
        p.expose().to_owned()
    } else {
        let answer = ask_auth_prompt(params, AuthPromptKind::Password, events, None).await?;
        state
            .answers(answer, Some(0))
            .pop()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| SshError::Auth {
                tried: "密码".into(),
                reason: "未输入密码".into(),
            })?
    };
    events.status("正在用密码认证 …");

    let done = state.record(handle.authenticate_password(&params.user, secret).await?);

    if !done && !state.partial {
        state.password_rejected("服务端拒绝了密码");
        state.keyboard &= events.is_interactive();
    }
    Ok(done)
}
