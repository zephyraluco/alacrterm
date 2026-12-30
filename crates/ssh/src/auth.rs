//! 会话指定的私钥先于保存的密码。只有两者都未指定时才尝试 SSH Agent。
//! 交互终端最后处理服务端质询与手动密码输入。

use russh::MethodKind;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use zeroize::Zeroizing;

use futures::channel::oneshot;
use russh::client::{self, KeyboardInteractiveAuthResponse};
use russh::keys::agent::client::{AgentClient, AgentStream};
use russh::keys::{HashAlg, PrivateKey, PrivateKeyWithHashAlg, load_secret_key};

use crate::error::SshError;
use crate::handler::ClientHandler;
use crate::params::{SshAuth, SshParams};
use crate::session::EventSink;

/// 等待用户完成认证交互（私钥口令 / keyboard-interactive）的超时上限。
pub const AUTH_PROMPT_TIMEOUT: Duration = Duration::from_secs(120);

/// 加密私钥允许连续输入错误口令的最大次数。
const MAX_PASSPHRASE_ATTEMPTS: usize = 3;

/// `keyboard-interactive` 最多交互轮数（防止异常服务端无限循环）。
const MAX_KBD_INTERACTIVE_ROUNDS: usize = 16;

/// 同一会话的独立连接共享已解锁的私钥与认证成功的登录密码。
#[derive(Default, Clone)]
pub(crate) struct SessionCredentials {
    keys: Arc<Mutex<Vec<Arc<PrivateKey>>>>,
    password: Arc<std::sync::OnceLock<Zeroizing<String>>>,
}

type Confirmation = oneshot::Sender<Zeroizing<String>>;

type Agent = AgentClient<Box<dyn AgentStream + Send + Unpin>>;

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
    /// 仅在全部认证因素通过后，回传用户选择保存的登录密码。
    Save(Vec<String>, Confirmation),
    /// 用户取消本次认证提示。
    Cancel,
}

impl fmt::Debug for AuthPromptResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Submit(values) | Self::Save(values, _) => f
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
    prefill: Option<Arc<Zeroizing<String>>>,
}

struct AuthResponseSlot {
    sender: Mutex<Option<oneshot::Sender<AuthPromptResponse>>>,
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
        self.prefill.as_ref().map(|p| p.as_str())
    }
    pub fn submit_and_save(&self, values: Vec<String>) -> oneshot::Receiver<Zeroizing<String>> {
        let (tx, rx) = oneshot::channel();
        self.respond(AuthPromptResponse::Save(values, tx));
        rx
    }

    pub(crate) fn new(
        user: String,
        host: String,
        port: u16,
        kind: AuthPromptKind,
    ) -> (Self, oneshot::Receiver<AuthPromptResponse>) {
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
        let sender = self
            .responses
            .sender
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take();
        if let Some(sender) = sender {
            let _ = sender.send(response);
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

/// 按服务端当前允许的方法推进认证，暂存尚未通过全部验证的密码。
struct Progress {
    allowed: russh::MethodSet,
    partial: bool,
    tried: Vec<String>,
    reason: String,
    pending: Option<(Zeroizing<String>, Option<Confirmation>)>,
}

impl Progress {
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

    fn answers(
        &mut self,
        answer: AuthPromptResponse,
        index: Option<usize>,
    ) -> Result<Vec<String>, SshError> {
        let (values, save) = match answer {
            AuthPromptResponse::Submit(values) => (values, None),
            AuthPromptResponse::Save(values, tx) => (values, Some(tx)),
            AuthPromptResponse::Cancel => {
                return Err(SshError::Auth {
                    tried: self.tried.join("、"),
                    reason: if self.tried.last().is_some_and(|s| s == "密码") {
                        "已取消密码认证"
                    } else {
                        "已取消交互式认证"
                    }
                    .into(),
                });
            }
        };
        if let Some(secret) = index.and_then(|i| values.get(i)).filter(|s| !s.is_empty()) {
            self.pending = Some((Zeroizing::new(secret.clone()), save));
        }
        Ok(values)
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
    let mut state = Progress {
        allowed: remaining_methods,
        partial: false,
        tried: vec![],
        reason: "服务端没有提供可用的认证方式".into(),
        pending: None,
    };
    let saved = cache
        .password
        .get()
        .map(|s| s.as_str())
        .or(match &params.auth {
            SshAuth::Password(p) => Some(p.as_str()),
            _ => None,
        });
    let mut keys = KeySource::for_session(params);
    let mut password = saved.is_some()
        || (events.is_interactive() && matches!(params.auth, SshAuth::PromptPassword));
    let mut keyboard = events.is_interactive() || saved.is_some();
    // Each step consumes one method. Re-evaluate the server's list after every factor.
    loop {
        state.partial = false;
        if state.allowed.contains(&MethodKind::PublicKey)
            && let Some(source) = keys.take()
        {
            if source
                .try_keys(handle, params, events, cache, &mut state)
                .await?
            {
                break;
            }
        } else if password
            && state.allowed.contains(&MethodKind::Password)
            && (saved.is_some()
                || !keyboard
                || !state.allowed.contains(&MethodKind::KeyboardInteractive))
        {
            password = false;
            state.tried.push("密码".into());
            let secret = if let Some(p) = saved {
                p.to_owned()
            } else {
                let answer =
                    ask_auth_prompt(params, AuthPromptKind::Password, events, None).await?;
                state
                    .answers(answer, Some(0))?
                    .pop()
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| SshError::Auth {
                        tried: "密码".into(),
                        reason: "未输入密码".into(),
                    })?
            };
            events.status("正在用密码认证 …");
            if state.record(handle.authenticate_password(&params.user, secret).await?) {
                break;
            }
            if !state.partial {
                state.pending = None;
                state.reason = "服务端拒绝了密码".into();
                if saved.is_some() {
                    keyboard = events.is_interactive();
                }
            }
        } else if keyboard && state.allowed.contains(&MethodKind::KeyboardInteractive) {
            keyboard = false;
            let prefill = if password { saved } else { None };
            let mut prompted = false;
            if try_keyboard_interactive(handle, params, events, &mut state, prefill, &mut prompted)
                .await?
            {
                break;
            }
            if prompted && !state.partial {
                state.pending = None;
                password = false;
            }
            if state.pending.is_some() {
                password = false;
            }
        } else {
            return Err(SshError::Auth {
                tried: state.tried.join("、"),
                reason: state.reason,
            });
        }
        if state.partial {
            state.reason = "还需其他认证方式".into();
        }
    }
    if let Some((secret, save)) = state.pending {
        if let Some(tx) = save {
            let _ = tx.send(secret.clone());
        }
        let _ = cache.password.set(secret);
    }
    Ok(())
}

/// 尝试复用同会话在内存中已解锁的私钥（主要服务于懒连接的 SFTP 通道）。
async fn try_unlocked_keys(
    handle: &mut client::Handle<ClientHandler>,
    params: &SshParams,
    rsa_hash: Option<HashAlg>,
    cache: &SessionCredentials,
    state: &mut Progress,
) -> Result<bool, SshError> {
    let keys: Vec<Arc<PrivateKey>> = cache
        .keys
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone();
    for key in keys {
        state.tried.push("cached-key".to_string());
        let result = handle
            .authenticate_publickey(&params.user, PrivateKeyWithHashAlg::new(key, rsa_hash))
            .await?;
        if state.record(result) {
            return Ok(true);
        }
        if state.partial || !state.allowed.contains(&MethodKind::PublicKey) {
            return Ok(false);
        }
    }
    Ok(false)
}

/// 用 ssh-agent 里的身份认证;成功返回 `true`。
///
/// `Err` 只在**传输层**出问题时返回(连接已坏,继续试别的认证方式没意义)。
async fn try_agent(
    handle: &mut client::Handle<ClientHandler>,
    params: &SshParams,
    rsa_hash: Option<HashAlg>,
    events: &EventSink,
    state: &mut Progress,
) -> Result<bool, SshError> {
    let Some(mut agent) = connect_agent().await else {
        log::debug!("没有可用的 ssh-agent");
        return Ok(false);
    };
    let identities = match agent.request_identities().await {
        Ok(identities) => identities,
        Err(error) => {
            log::debug!("向 ssh-agent 索取身份失败:{error}");
            return Ok(false);
        }
    };
    if identities.is_empty() {
        log::debug!("ssh-agent 里没有身份");
        return Ok(false);
    }

    events.status(format!(
        "正在用 ssh-agent 认证({} 个身份)…",
        identities.len().min(3)
    ));
    for identity in identities.iter().take(3) {
        let key = identity.public_key().into_owned();
        let fingerprint = key.fingerprint(Default::default()).to_string();
        match handle
            .authenticate_publickey_with(&params.user, key, rsa_hash, &mut agent)
            .await
        {
            Ok(result) => {
                if state.record(result) {
                    return Ok(true);
                }
                if state.partial || !state.allowed.contains(&MethodKind::PublicKey) {
                    return Ok(false);
                }
                state.tried.push(format!("agent:{fingerprint}"));
            }
            Err(error) => {
                // 单个身份签名失败(比如智能卡被拔了)不该中断整条认证链。
                log::debug!("用 agent 身份 {fingerprint} 签名失败:{error}");
            }
        }
    }
    state.reason = format!(
        "ssh-agent 里的 {} 个身份都被拒绝(该公钥可能没装到对端)",
        identities.len().min(3)
    );
    Ok(false)
}

async fn prompt_and_unlock_key(
    params: &SshParams,
    path: &Path,
    key_name: &str,
    events: &EventSink,
) -> Result<Option<PrivateKey>, SshError> {
    let mut last_error: Option<String> = None;
    for _ in 0..MAX_PASSPHRASE_ATTEMPTS {
        events.status(format!("等待输入私钥 {key_name} 的口令 …"));
        let response = ask_auth_prompt(
            params,
            AuthPromptKind::KeyPassphrase {
                key_name: key_name.to_string(),
                key_path: path.to_path_buf(),
                error: last_error.clone(),
            },
            events,
            None,
        )
        .await?;
        let AuthPromptResponse::Submit(values) = response else {
            return Ok(None);
        };
        let passphrase = Zeroizing::new(values.into_iter().next().unwrap_or_default());
        match load_secret_key(path, Some(&passphrase)) {
            Ok(key) => return Ok(Some(key)),
            Err(error) => {
                log::debug!("使用口令解锁私钥 {} 失败:{error}", path.display());
                last_error = Some("口令不正确或私钥无法解密，请重试".to_string());
            }
        }
    }
    Ok(None)
}

/// RFC 4256 `keyboard-interactive` 认证（PAM / 堡垒机 / 2FA OTP）。
async fn try_keyboard_interactive(
    handle: &mut client::Handle<ClientHandler>,
    params: &SshParams,
    events: &EventSink,
    state: &mut Progress,
    prefill: Option<&str>,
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
                    state.answers(answer, index)?
                } else if let Some(password) =
                    prefill.filter(|_| first && index == Some(0) && prompt_count == 1)
                {
                    vec![password.to_owned()]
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

async fn ask_auth_prompt(
    params: &SshParams,
    kind: AuthPromptKind,
    events: &EventSink,
    prefill: Option<&str>,
) -> Result<AuthPromptResponse, SshError> {
    let (mut prompt, receiver) =
        AuthPrompt::new(params.user.clone(), params.host.clone(), params.port, kind);
    prompt.prefill = prefill.map(|p| Arc::new(Zeroizing::new(p.to_owned())));
    events.auth_prompt(prompt);

    match tokio::time::timeout(AUTH_PROMPT_TIMEOUT, receiver).await {
        Ok(Ok(response)) => Ok(response),
        Ok(Err(_)) => Ok(AuthPromptResponse::Cancel),
        Err(_) => Err(SshError::Auth {
            tried: "交互式认证".to_string(),
            reason: format!(
                "等待认证输入超过 {} 秒，已放弃连接",
                AUTH_PROMPT_TIMEOUT.as_secs()
            ),
        }),
    }
}

fn is_encrypted_key_error(error: &russh::keys::Error) -> bool {
    matches!(
        error,
        russh::keys::Error::KeyIsEncrypted
            | russh::keys::Error::SshKey(russh::keys::ssh_key::Error::Encrypted)
    )
}

fn key_display_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

#[derive(Debug, PartialEq)]
enum KeySource<'a> {
    Explicit(&'a [PathBuf]),
    Agent,
}

impl<'a> KeySource<'a> {
    fn for_session(params: &'a SshParams) -> Option<Self> {
        if !params.key_files.is_empty() {
            Some(Self::Explicit(&params.key_files))
        } else if matches!(params.auth, SshAuth::Password(_)) {
            None
        } else {
            Some(Self::Agent)
        }
    }

    /// Reuse accepted session keys before trying the selected public-key source.
    async fn try_keys(
        self,
        handle: &mut client::Handle<ClientHandler>,
        params: &SshParams,
        events: &EventSink,
        cache: &SessionCredentials,
        state: &mut Progress,
    ) -> Result<bool, SshError> {
        let rsa_hash = handle.best_supported_rsa_hash().await?.flatten();
        // The cache belongs to this session and only contains previously accepted keys.
        if try_unlocked_keys(handle, params, rsa_hash, cache, state).await? {
            return Ok(true);
        }
        if state.partial || !state.allowed.contains(&MethodKind::PublicKey) {
            return Ok(false);
        }
        if matches!(self, KeySource::Agent) {
            return try_agent(handle, params, rsa_hash, events, state).await;
        }
        for path in self.paths() {
            let name = key_display_name(&path);
            let key = match load_secret_key(&path, None) {
                Ok(key) => Arc::new(key),
                Err(error) if is_encrypted_key_error(&error) => {
                    if !events.is_interactive() {
                        log::debug!("跳过需口令的私钥 {}", path.display());
                        continue;
                    }
                    match prompt_and_unlock_key(params, &path, &name, events).await? {
                        Some(key) => Arc::new(key),
                        None => {
                            state.tried.push(format!("key:{name}"));
                            state.reason = format!("未能解锁加密私钥 {name}");
                            continue;
                        }
                    }
                }
                Err(error) => {
                    log::debug!("装载私钥 {} 失败:{error}", path.display());
                    state.tried.push(format!("key:{name}"));
                    state.reason = format!("无法读取私钥文件 {name}（{error}）");
                    continue;
                }
            };

            events.status(format!("正在用私钥 {name} 认证 …"));
            state.tried.push(format!("key:{name}"));
            let result = handle
                .authenticate_publickey(
                    &params.user,
                    PrivateKeyWithHashAlg::new(key.clone(), rsa_hash),
                )
                .await?;
            let done = state.record(result);
            if done || state.partial {
                cache
                    .keys
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(key);
                return Ok(done);
            }
            if !state.allowed.contains(&MethodKind::PublicKey) {
                return Ok(false);
            }
            state.reason = format!("私钥 {name} 被拒绝(对应的公钥可能没装到对端)");
        }
        Ok(false)
    }

    fn paths(self) -> Vec<PathBuf> {
        let home = dirs::home_dir();
        match self {
            Self::Explicit(files) => files
                .iter()
                .map(|path| expand_tilde_path(path, home.as_deref()))
                .collect(),
            Self::Agent => vec![],
        }
    }
}

fn expand_tilde_path(path: &Path, home: Option<&Path>) -> PathBuf {
    let Some(raw) = path.to_str() else {
        return path.to_path_buf();
    };
    let trimmed = raw.trim();
    if let Some(home) = home {
        if trimmed == "~" {
            return home.to_path_buf();
        }
        if let Some(rest) = trimmed
            .strip_prefix("~/")
            .or_else(|| trimmed.strip_prefix(r"~\"))
        {
            return home.join(rest);
        }
    }
    PathBuf::from(trimmed)
}

/// 连接本机的 ssh-agent。
///
/// 两个平台找的是不同的东西:Unix 认 `SSH_AUTH_SOCK` 这个 unix socket;Windows 上可能是
/// 系统自带 OpenSSH 的命名管道,也可能是 Pageant(老牌 PuTTY 的 agent)。两者都探一遍,
/// 探不到就返回 `None`(不是错误 —— 很多机器就是没有 agent)。
async fn connect_agent() -> Option<Agent> {
    #[cfg(unix)]
    {
        match AgentClient::connect_env().await {
            Ok(client) => Some(client.dynamic()),
            Err(error) => {
                log::debug!("连接 ssh-agent(SSH_AUTH_SOCK)失败:{error}");
                None
            }
        }
    }

    #[cfg(windows)]
    {
        const OPENSSH_AGENT_PIPE: &str = r"\\.\pipe\openssh-ssh-agent";
        match AgentClient::connect_named_pipe(OPENSSH_AGENT_PIPE).await {
            Ok(client) => return Some(client.dynamic()),
            Err(error) => log::debug!("连接 Windows OpenSSH agent 失败:{error}"),
        }
        match AgentClient::connect_pageant().await {
            Ok(client) => Some(client.dynamic()),
            Err(error) => {
                log::debug!("连接 Pageant 失败:{error}");
                None
            }
        }
    }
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
