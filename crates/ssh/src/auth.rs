//! 会话指定的私钥先于保存的密码。只有两者都未指定时才自动发现密钥。
//! 交互终端最后处理服务端质询与手动密码输入。

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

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

/// 同一会话在内存中共享的已解锁私钥缓存（用于 SFTP 懒连接复用，不落盘）。
pub(crate) type UnlockedKeys = Arc<Mutex<Vec<Arc<PrivateKey>>>>;

/// agent 客户端擦掉具体传输类型后的形态(Unix 走 unix socket,Windows 走命名管道 / Pageant)。
type Agent = AgentClient<Box<dyn AgentStream + Send + Unpin>>;

/// 默认私钥文件名(按尝试顺序)。与 OpenSSH 一样只认这三种现代算法。
const DEFAULT_KEY_NAMES: [&str; 3] = ["id_ed25519", "id_ecdsa", "id_rsa"];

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
#[derive(Clone)]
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
}

struct AuthResponseSlot {
    sender: Mutex<Option<oneshot::Sender<AuthPromptResponse>>>,
}

impl AuthPrompt {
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

/// 完成认证;失败时返回带上下文的 [`SshError::Auth`]。
pub(crate) async fn authenticate(
    handle: &mut client::Handle<ClientHandler>,
    params: &SshParams,
    events: &EventSink,
    unlocked_keys: Option<&UnlockedKeys>,
) -> Result<(), SshError> {
    let mut tried: Vec<String> = Vec::new();
    let mut reason = String::new();

    if let Some(source) = KeySource::for_session(params)
        && source
            .try_keys(
                handle,
                params,
                events,
                unlocked_keys,
                &mut tried,
                &mut reason,
            )
            .await?
    {
        return Ok(());
    }
    if let SshAuth::Password(password) = &params.auth {
        events.status("正在用密码认证 …");
        tried.push("密码".to_string());
        if handle
            .authenticate_password(&params.user, password)
            .await?
            .success()
        {
            return Ok(());
        }
        reason = "服务端拒绝了密码".to_string();
    }
    if events.is_interactive()
        && try_keyboard_interactive(handle, params, events, &mut tried, &mut reason).await?
    {
        return Ok(());
    }

    if tried.is_empty() {
        reason = "没有可用的认证方式(没找到 ssh-agent、没找到私钥文件、也没提供密码)".to_string();
    }
    Err(SshError::Auth {
        tried: tried.join("、"),
        reason,
    })
}

/// 尝试复用同会话在内存中已解锁的私钥（主要服务于懒连接的 SFTP 通道）。
async fn try_unlocked_keys(
    handle: &mut client::Handle<ClientHandler>,
    params: &SshParams,
    rsa_hash: Option<HashAlg>,
    cache: &UnlockedKeys,
    tried: &mut Vec<String>,
) -> Result<bool, SshError> {
    let keys: Vec<Arc<PrivateKey>> = cache
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone();
    for key in keys {
        tried.push("cached-key".to_string());
        let result = handle
            .authenticate_publickey(&params.user, PrivateKeyWithHashAlg::new(key, rsa_hash))
            .await?;
        if result.success() {
            return Ok(true);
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
    tried: &mut Vec<String>,
    reason: &mut String,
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
        identities.len()
    ));
    for identity in &identities {
        let key = identity.public_key().into_owned();
        let fingerprint = key.fingerprint(Default::default()).to_string();
        match handle
            .authenticate_publickey_with(&params.user, key, rsa_hash, &mut agent)
            .await
        {
            Ok(result) if result.success() => return Ok(true),
            Ok(_) => {
                reason.clear();
                tried.push(format!("agent:{fingerprint}"));
            }
            Err(error) => {
                // 单个身份签名失败(比如智能卡被拔了)不该中断整条认证链。
                log::debug!("用 agent 身份 {fingerprint} 签名失败:{error}");
            }
        }
    }
    *reason = format!(
        "ssh-agent 里的 {} 个身份都被拒绝(该公钥可能没装到对端)",
        identities.len()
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
        )
        .await?;
        let AuthPromptResponse::Submit(values) = response else {
            return Ok(None);
        };
        let passphrase = values.into_iter().next().unwrap_or_default();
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
    tried: &mut Vec<String>,
    reason: &mut String,
) -> Result<bool, SshError> {
    let mut response = handle
        .authenticate_keyboard_interactive_start(&params.user, None)
        .await?;
    let mut prompted = false;

    for _ in 0..MAX_KBD_INTERACTIVE_ROUNDS {
        match response {
            KeyboardInteractiveAuthResponse::Success => return Ok(true),
            KeyboardInteractiveAuthResponse::Failure {
                remaining_methods, ..
            } => {
                if prompted {
                    *reason = "交互式认证未通过".to_string();
                } else if matches!(params.auth, SshAuth::PromptPassword)
                    && remaining_methods.contains(&russh::MethodKind::Password)
                {
                    // Some servers offer password but no keyboard-interactive challenge.
                    tried.push("密码".into());
                    events.status("等待输入 SSH 登录密码 …");
                    let answer = ask_auth_prompt(params, AuthPromptKind::Password, events).await?;
                    let password = match answer {
                        AuthPromptResponse::Submit(values) => values.into_iter().next(),
                        AuthPromptResponse::Cancel => None,
                    };
                    let Some(password) = password.filter(|p| !p.is_empty()) else {
                        *reason = "已取消密码认证".into();
                        return Ok(false);
                    };
                    if handle
                        .authenticate_password(&params.user, password)
                        .await?
                        .success()
                    {
                        return Ok(true);
                    }
                    *reason = "服务端拒绝了密码".into();
                }
                return Ok(false);
            }
            KeyboardInteractiveAuthResponse::InfoRequest {
                name,
                instructions,
                prompts,
            } => {
                if !prompted {
                    prompted = true;
                    tried.push("keyboard-interactive".to_string());
                }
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

                let answer = ask_auth_prompt(
                    params,
                    AuthPromptKind::KeyboardInteractive {
                        name,
                        instructions,
                        prompts: challenges,
                    },
                    events,
                )
                .await?;

                match answer {
                    AuthPromptResponse::Submit(mut values) => {
                        values.resize_with(prompt_count, String::new);
                        response = handle
                            .authenticate_keyboard_interactive_respond(values)
                            .await?;
                    }
                    AuthPromptResponse::Cancel => {
                        *reason = "已取消交互式认证".to_string();
                        return Ok(false);
                    }
                }
            }
        }
    }

    *reason = "交互式认证轮数过多，已终止".to_string();
    Ok(false)
}

async fn ask_auth_prompt(
    params: &SshParams,
    kind: AuthPromptKind,
    events: &EventSink,
) -> Result<AuthPromptResponse, SshError> {
    let (prompt, receiver) =
        AuthPrompt::new(params.user.clone(), params.host.clone(), params.port, kind);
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
    Discover,
}

impl<'a> KeySource<'a> {
    fn for_session(params: &'a SshParams) -> Option<Self> {
        if !params.key_files.is_empty() {
            Some(Self::Explicit(&params.key_files))
        } else if matches!(params.auth, SshAuth::Password(_)) {
            None
        } else {
            Some(Self::Discover)
        }
    }

    /// Reuse accepted session keys before trying the selected public-key source.
    async fn try_keys(
        self,
        handle: &mut client::Handle<ClientHandler>,
        params: &SshParams,
        events: &EventSink,
        unlocked_keys: Option<&UnlockedKeys>,
        tried: &mut Vec<String>,
        reason: &mut String,
    ) -> Result<bool, SshError> {
        let rsa_hash = handle.best_supported_rsa_hash().await?.flatten();
        // The cache belongs to this session and only contains previously accepted keys.
        if let Some(cache) = unlocked_keys
            && try_unlocked_keys(handle, params, rsa_hash, cache, tried).await?
        {
            return Ok(true);
        }
        if matches!(self, KeySource::Discover)
            && try_agent(handle, params, rsa_hash, events, tried, reason).await?
        {
            return Ok(true);
        }
        let is_explicit = matches!(self, KeySource::Explicit(_));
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
                            tried.push(format!("key:{name}"));
                            *reason = format!("未能解锁加密私钥 {name}");
                            continue;
                        }
                    }
                }
                Err(error) => {
                    log::debug!("装载私钥 {} 失败:{error}", path.display());
                    if is_explicit {
                        tried.push(format!("key:{name}"));
                        *reason = format!("无法读取私钥文件 {name}（{error}）");
                    }
                    continue;
                }
            };

            events.status(format!("正在用私钥 {name} 认证 …"));
            tried.push(format!("key:{name}"));
            let result = handle
                .authenticate_publickey(
                    &params.user,
                    PrivateKeyWithHashAlg::new(key.clone(), rsa_hash),
                )
                .await?;
            if result.success() {
                if let Some(cache) = unlocked_keys {
                    cache
                        .lock()
                        .unwrap_or_else(|error| error.into_inner())
                        .push(key);
                }
                return Ok(true);
            }
            *reason = format!("私钥 {name} 被拒绝(对应的公钥可能没装到对端)");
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
            Self::Discover => {
                let Some(dir) = home.map(|home| home.join(".ssh")) else {
                    return Vec::new();
                };
                DEFAULT_KEY_NAMES
                    .into_iter()
                    .map(|name| dir.join(name))
                    .filter(|path| path.is_file())
                    .collect()
            }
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
    fn only_unconfigured_sessions_discover_keys() {
        let mut params = SshParams::new("localhost", 22, "test");
        params.auth = SshAuth::PromptPassword;
        assert_eq!(KeySource::for_session(&params), Some(KeySource::Discover));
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
