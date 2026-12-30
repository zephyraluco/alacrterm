use foundation::secret::SecretString;
use std::fmt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::error::SshError;
use crate::{params::SshParams, session::EventSink};
use futures::channel::oneshot;
/// 等待用户完成认证交互（私钥口令 / keyboard-interactive）的超时上限。
pub const AUTH_PROMPT_TIMEOUT: Duration = Duration::from_secs(120);

pub(super) type Confirmation = oneshot::Sender<SecretString>;

/// `keyboard-interactive` 单条提示项。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyboardInteractiveChallenge {
    /// 服务端返回的提示文本（如 `Password:`、`Verification code:`）。
    pub prompt: String,
    /// `true` 明文回显，`false` 需遮罩输入（密码/一次性验证码）。
    pub echo: bool,
}

/// 交互式认证请求类型。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AuthPromptKind {
    Password,
    /// 加密私钥需要输入口令解锁。
    KeyPassphrase {
        key_name: String,
        key_path: PathBuf,
        /// 上一次口令解锁失败时的错误提示。
        error: Option<String>,
    },
    /// RFC 4256 `keyboard-interactive` 质询（堡垒机、PAM、2FA/OTP）。
    KeyboardInteractive {
        name: String,
        instructions: String,
        prompts: Vec<KeyboardInteractiveChallenge>,
    },
}

/// 用户对 [`AuthPrompt`] 的响应。
pub enum AuthPromptResponse {
    /// 提交输入值（私钥口令为单元素 `vec![passphrase]`；keyboard-interactive 与 `prompts` 一一对应）。
    Submit(Vec<String>),
    /// 用户取消本次认证提示。
    Cancel,
}

impl fmt::Debug for AuthPromptResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Submit(values) => f
                .debug_tuple("Submit")
                .field(&format!("[REDACTED x {}]", values.len()))
                .finish(),
            Self::Cancel => f.write_str("Cancel"),
        }
    }
}

/// 需要宿主弹窗处理的交互式认证请求。
///
/// 认证线程在等待回答（最多 [`AUTH_PROMPT_TIMEOUT`]），宿主弹窗收集输入后调用
/// [`Self::respond`]。
#[derive(Clone)]
pub struct AuthPrompt {
    pub user: String,
    pub host: String,
    pub port: u16,
    pub kind: AuthPromptKind,
    responses: Arc<AuthResponseSlot>,
    prefill: Option<SecretString>,
}

pub(super) struct Submission {
    pub values: Vec<String>,
    pub save: Option<Confirmation>,
}

struct AuthResponseSlot {
    sender: Mutex<Option<oneshot::Sender<Submission>>>,
}

impl AuthPromptKind {
    /// 只有唯一且明确标记为登录密码的隐藏字段可用于预填与保存。
    pub fn password_index(&self) -> Option<usize> {
        match self {
            Self::Password => Some(0),
            Self::KeyboardInteractive { prompts, .. } => {
                let mut matches = prompts.iter().enumerate().filter(|(_, p)| {
                    !p.echo
                        && matches!(
                            p.prompt
                                .trim()
                                .trim_end_matches([':', '：'])
                                .trim()
                                .to_ascii_lowercase()
                                .as_str(),
                            "password" | "登录密码" | "密码"
                        )
                });
                let (index, _) = matches.next()?;
                matches.next().is_none().then_some(index)
            }
            _ => None,
        }
    }
}
impl AuthPrompt {
    pub fn password_prefill(&self) -> Option<&str> {
        self.prefill.as_ref().map(SecretString::expose)
    }
    pub fn submit_and_save(&self, values: Vec<String>) -> oneshot::Receiver<SecretString> {
        let (tx, rx) = oneshot::channel();
        self.finish(Some(Submission {
            values,
            save: Some(tx),
        }));
        rx
    }

    fn new(
        user: String,
        host: String,
        port: u16,
        kind: AuthPromptKind,
    ) -> (Self, oneshot::Receiver<Submission>) {
        let (sender, receiver) = oneshot::channel();
        let prompt = Self {
            user,
            host,
            port,
            kind,
            prefill: None,
            responses: Arc::new(AuthResponseSlot {
                sender: Mutex::new(Some(sender)),
            }),
        };
        (prompt, receiver)
    }

    /// 回答本次认证请求。只有第一次调用生效。
    pub fn respond(&self, response: AuthPromptResponse) {
        self.finish(match response {
            AuthPromptResponse::Submit(values) => Some(Submission { values, save: None }),
            AuthPromptResponse::Cancel => None,
        });
    }

    fn finish(&self, answer: Option<Submission>) {
        let sender = self
            .responses
            .sender
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take();
        if let (Some(sender), Some(answer)) = (sender, answer) {
            let _ = sender.send(answer);
        }
    }

    /// 端点描述（`user@host:port`）。
    pub fn endpoint(&self) -> String {
        format!("{}@{}:{}", self.user, self.host, self.port)
    }
}

impl fmt::Debug for AuthPrompt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthPrompt")
            .field("user", &self.user)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("kind", &self.kind)
            .finish()
    }
}

impl PartialEq for AuthPrompt {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.responses, &other.responses)
    }
}

impl Eq for AuthPrompt {}

pub(super) async fn ask_auth_prompt(
    params: &SshParams,
    kind: AuthPromptKind,
    events: &EventSink,
    prefill: Option<&SecretString>,
) -> Result<Submission, SshError> {
    let label = match &kind {
        AuthPromptKind::Password => "密码认证",
        AuthPromptKind::KeyPassphrase { .. } => "私钥解锁",
        AuthPromptKind::KeyboardInteractive { .. } => "交互式认证",
    };
    let (mut prompt, receiver) =
        AuthPrompt::new(params.user.clone(), params.host.clone(), params.port, kind);
    prompt.prefill = prefill.cloned();
    events.auth_prompt(prompt);

    match tokio::time::timeout(AUTH_PROMPT_TIMEOUT, receiver).await {
        Ok(Err(_)) => Err(SshError::Auth {
            tried: label.into(),
            reason: format!("已取消{label}"),
        }),
        Ok(Ok(response)) => Ok(response),
        Err(_) => Err(SshError::Auth {
            tried: "交互式认证".to_string(),
            reason: format!(
                "等待认证输入超过 {} 秒，已放弃连接",
                AUTH_PROMPT_TIMEOUT.as_secs()
            ),
        }),
    }
}
