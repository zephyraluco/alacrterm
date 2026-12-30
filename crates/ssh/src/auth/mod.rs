//! 会话指定的私钥先于保存的密码。只有两者都未指定时才尝试 SSH Agent。
//! 交互终端最后处理服务端质询与手动密码输入。

mod agent;
mod credentials;
mod interactive;
mod planner;
mod prompt;
mod public_key;

use crate::error::SshError;
use crate::handler::ClientHandler;
use crate::params::{SshAuth, SshParams};
use crate::session::EventSink;
pub(crate) use credentials::SessionCredentials;
use foundation::secret::SecretString;
use planner::{AuthPlanner, Step};
pub use prompt::{
    AUTH_PROMPT_TIMEOUT, AuthPrompt, AuthPromptKind, AuthPromptResponse,
    KeyboardInteractiveChallenge,
};
use prompt::{Confirmation, ask_auth_prompt};
use public_key::KeySource;
use russh::{
    MethodKind, client,
    keys::{HashAlg, PrivateKey},
};
use std::sync::Arc;
use zeroize::Zeroizing;

/// 按服务端当前允许的方法推进认证，暂存尚未通过全部验证的密码。
struct AuthState {
    allowed: russh::MethodSet,
    partial: bool,
    tried: Vec<String>,
    reason: String,
    accepted_key: Option<Arc<PrivateKey>>,
    agent_accepted: bool,
    pending: Option<(SecretString, Option<Confirmation>)>,
}

impl AuthState {
    fn record(&mut self, result: client::AuthResult) -> bool {
        match result {
            client::AuthResult::Success => true,
            client::AuthResult::Failure {
                remaining_methods,
                partial_success,
            } => {
                self.allowed = remaining_methods;
                self.partial = partial_success;
                false
            }
        }
    }

    fn answers(&mut self, answer: prompt::Submission, index: Option<usize>) -> Vec<String> {
        let prompt::Submission { values, save } = answer;
        if let Some(secret) = index.and_then(|i| values.get(i)).filter(|s| !s.is_empty()) {
            self.pending = Some((SecretString::from(secret.clone()), save));
        }
        values
    }
}

/// Only publish a password after all factors have succeeded.
pub(crate) async fn authenticate(
    handle: &mut client::Handle<ClientHandler>,
    params: &SshParams,
    events: &EventSink,
    cache: &SessionCredentials,
) -> Result<(), SshError> {
    let client::AuthResult::Failure {
        remaining_methods, ..
    } = handle.authenticate_none(&params.user).await?
    else {
        return Ok(());
    };
    let mut state = AuthState {
        allowed: remaining_methods,
        partial: false,
        tried: vec![],
        reason: "服务端没有提供可用的认证方式".into(),
        pending: None,
        accepted_key: None,
        agent_accepted: false,
    };
    let mut plan = AuthPlanner::new(params, cache, events.is_interactive());
    while let Some(step) = plan.next(&state.allowed) {
        state.partial = false;
        let done = match step {
            Step::Keys(source) => {
                let agent = matches!(source, KeySource::Agent);
                let done = source
                    .try_keys(handle, params, events, cache, &mut state)
                    .await?;
                state.agent_accepted = agent && (done || state.partial);
                done
            }
            Step::Password(saved) => {
                state.tried.push("密码".into());
                let secret = if let Some(p) = saved {
                    p.expose().to_owned()
                } else {
                    let answer =
                        ask_auth_prompt(params, AuthPromptKind::Password, events, None).await?;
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
                    state.pending = None;
                    state.reason = "服务端拒绝了密码".into();
                    if !events.is_interactive() {
                        plan.skip_keyboard();
                    }
                }
                done
            }
            Step::Keyboard => {
                let mut prompted = false;
                let done = interactive::try_keyboard_interactive(
                    handle,
                    params,
                    events,
                    &mut state,
                    plan.prefill(),
                    &mut prompted,
                )
                .await?;
                if !done && prompted && !state.partial {
                    state.pending = None;
                    plan.skip_password();
                }
                if state.pending.is_some() {
                    plan.skip_password();
                }
                done
            }
        };
        if done {
            cache.publish(state);
            return Ok(());
        }
        if state.partial {
            state.reason = "还需其他认证方式".into();
        }
    }
    Err(SshError::Auth {
        tried: state.tried.join("、"),
        reason: state.reason,
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn password_matching_rejects_ambiguous_or_visible_fields() {
        let field = |label: &str, echo| KeyboardInteractiveChallenge {
            prompt: label.into(),
            echo,
        };
        let index = |prompts| {
            AuthPromptKind::KeyboardInteractive {
                name: String::new(),
                instructions: String::new(),
                prompts,
            }
            .password_index()
        };
        assert_eq!(index(vec![field("Password:", true)]), None);
        assert_eq!(index(vec![field("One-time password:", false)]), None);
        assert_eq!(
            index(vec![field("密码", false), field("Password:", false)]),
            None
        );
        assert_eq!(
            index(vec![field("OTP", false), field(" 登录密码： ", false)]),
            Some(1)
        );
    }
    #[test]
    fn only_unconfigured_sessions_use_agent() {
        let mut params = SshParams::new("localhost", 22, "test");
        params.auth = SshAuth::PromptPassword;
        assert_eq!(KeySource::for_session(&params), Some(KeySource::Agent));
        let password = params.clone().with_password("test");
        assert_eq!(KeySource::for_session(&password), None);
        for session in [params, password] {
            let session = session.with_key_file("first").with_key_file("second");
            let source = KeySource::for_session(&session).unwrap();
            assert_eq!(source, KeySource::Explicit(&session.key_files));
            assert_eq!(source.paths(), session.key_files);
        }
    }
}
