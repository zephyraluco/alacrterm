//! 会话指定的私钥先于保存的密码。只有两者都未指定时才尝试 SSH Agent。
//! 交互终端最后处理服务端质询与手动密码输入。

mod interactive;
mod prompt;
mod public_key;

use crate::error::SshError;
use crate::handler::ClientHandler;
use crate::session::EventSink;
use crate::{LoginPassword, SshParams};
use foundation::secret::SecretString;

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
use std::sync::{Arc, OnceLock};

/// 只在全部认证因素通过后发布，独立连接共享同一份凭据。
pub(crate) type SessionCredentials = Arc<OnceLock<Accepted>>;

#[derive(Default)]
pub(crate) struct Accepted {
    key: Option<Arc<PrivateKey>>,
    password: Option<SecretString>,
    agent: bool,
}

enum Step<'a> {
    Keys(KeySource<'a>),
    Password(Option<&'a SecretString>),
    Keyboard,
}

/// 按服务端当前允许的方法推进认证，暂存尚未通过全部验证的密码。
struct AuthState<'a> {
    keys: Option<KeySource<'a>>,
    saved: Option<&'a SecretString>,
    keyboard: bool,
    manual: bool,
    allowed: russh::MethodSet,
    partial: bool,
    tried: Vec<String>,
    reason: String,
    accepted: Accepted,
    save: Option<Confirmation>,
}

impl<'a> AuthState<'a> {
    fn new(
        params: &'a SshParams,
        cache: &'a SessionCredentials,
        interactive: bool,
        remaining_methods: russh::MethodSet,
    ) -> Self {
        let cached = cache.get();
        let saved = cached
            .and_then(|c| c.password.as_ref())
            .or(match &params.password {
                LoginPassword::Saved(p) => Some(p),
                _ => None,
            });
        let keys = if cached.is_none_or(|c| c.agent || c.key.is_some() || c.password.is_none()) {
            KeySource::for_session(params)
        } else {
            None
        };
        Self {
            keys,
            saved,
            keyboard: interactive || saved.is_some(),
            manual: interactive && params.prompt_password && saved.is_none(),
            allowed: remaining_methods,
            partial: false,
            tried: vec![],
            reason: "服务端没有提供可用的认证方式".into(),
            accepted: Accepted::default(),
            save: None,
        }
    }

    // 仅消耗本次选中的方式，服务端可在部分成功后开放下一种方式。
    fn next(&mut self) -> Option<Step<'a>> {
        if self.allowed.contains(&MethodKind::PublicKey)
            && let Some(keys) = self.keys.take()
        {
            return Some(Step::Keys(keys));
        }
        let password = self.allowed.contains(&MethodKind::Password);
        if password && let Some(saved) = self.saved.take() {
            return Some(Step::Password(Some(saved)));
        }
        if self.keyboard && self.allowed.contains(&MethodKind::KeyboardInteractive) {
            self.keyboard = false;
            return Some(Step::Keyboard);
        }
        if password && self.manual {
            self.manual = false;
            return Some(Step::Password(None));
        }
        None
    }

    fn password_rejected(&mut self, reason: &str) {
        self.accepted.password = None;
        self.save = None;
        self.reason = reason.into();
    }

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
            self.accepted.password = Some(secret.clone().into());
            self.save = save;
        }
        values
    }
}

/// 根据服务端允许的方法逐步认证，取消或传输失败时直接退出。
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
    let mut state = AuthState::new(params, cache, events.is_interactive(), remaining_methods);
    while let Some(step) = state.next() {
        state.partial = false;
        let done = match step {
            Step::Keys(source) => {
                let agent = matches!(source, KeySource::Agent);
                let done = source
                    .try_keys(handle, params, events, cache, &mut state)
                    .await?;
                state.accepted.agent = agent && (done || state.partial);
                done
            }
            Step::Password(saved) => {
                interactive::password(handle, params, events, &mut state, saved).await?
            }
            Step::Keyboard => interactive::keyboard(handle, params, events, &mut state).await?,
        };
        if done {
            if let (Some(tx), Some(secret)) = (state.save, &state.accepted.password) {
                let _ = tx.send(secret.clone());
            }
            let _ = cache.set(state.accepted);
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
        params.prompt_password = true;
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

    #[test]
    fn password_prompt_requires_both_caller_permission_and_interaction() {
        let cache = SessionCredentials::default();
        let mut params = SshParams::new("localhost", 22, "test");
        for enabled in [false, true] {
            params.prompt_password = enabled;
            for interactive in [false, true] {
                let mut state = AuthState::new(
                    &params,
                    &cache,
                    interactive,
                    [MethodKind::Password].as_slice().into(),
                );
                assert_eq!(
                    matches!(state.next(), Some(Step::Password(None))),
                    enabled && interactive
                );
                assert!(state.next().is_none());
            }
        }
    }

    #[test]
    fn unavailable_password_never_selects_an_identity() {
        let mut params = SshParams::new("localhost", 22, "test").with_key_file("unused");
        params.password = LoginPassword::Unavailable;
        params.prompt_password = true;
        let cache = SessionCredentials::default();
        let mut state = AuthState::new(
            &params,
            &cache,
            true,
            [MethodKind::PublicKey].as_slice().into(),
        );
        assert!(state.next().is_none());
        state.allowed = [MethodKind::Password].as_slice().into();
        assert!(matches!(state.next(), Some(Step::Password(None))));
    }
    #[test]
    fn cached_password_skips_unrelated_agent_but_preserves_required_factor() {
        let params = SshParams::new("localhost", 22, "test");
        for required in [false, true] {
            let cache = Arc::new(OnceLock::from(Accepted {
                agent: required,
                password: Some("saved".into()),
                key: None,
            }));
            let mut state = AuthState::new(
                &params,
                &cache,
                false,
                [MethodKind::PublicKey, MethodKind::Password]
                    .as_slice()
                    .into(),
            );
            if required {
                assert!(matches!(state.next(), Some(Step::Keys(KeySource::Agent))))
            }
            assert!(matches!(state.next(),Some(Step::Password(Some(p))) if p.expose()=="saved"));
            assert!(state.saved.is_none());
        }
    }
}
