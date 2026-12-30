use super::*;
use russh::keys::agent::client::{AgentClient, AgentStream};
use russh::keys::{PrivateKeyWithHashAlg, load_secret_key};
use std::path::{Path, PathBuf};
use zeroize::Zeroizing;

/// 加密私钥允许连续输入错误口令的最大次数。
const MAX_PASSPHRASE_ATTEMPTS: usize = 3;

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
        let values = response.values;
        let passphrase = Zeroizing::new(values.into_iter().next().unwrap_or_default());
        match load_key(path, Some(passphrase)).await? {
            Ok(key) => return Ok(Some(key)),
            Err(error) => {
                log::debug!("使用口令解锁私钥 {} 失败:{error}", path.display());
                last_error = Some("口令不正确或私钥无法解密，请重试".to_string());
            }
        }
    }
    Ok(None)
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
pub(super) enum KeySource<'a> {
    Explicit(&'a [PathBuf]),
    Agent,
}

impl<'a> KeySource<'a> {
    pub(super) fn for_session(params: &'a SshParams) -> Option<Self> {
        if matches!(params.password, LoginPassword::Unavailable) {
            return None;
        }
        if !params.key_files.is_empty() {
            Some(Self::Explicit(&params.key_files))
        } else if matches!(params.password, LoginPassword::Saved(_)) {
            None
        } else {
            Some(Self::Agent)
        }
    }

    /// Reuse accepted session keys before trying the selected public-key source.
    pub(super) async fn try_keys(
        self,
        handle: &mut client::Handle<ClientHandler>,
        params: &SshParams,
        events: &EventSink,
        cache: &SessionCredentials,
        state: &mut AuthState<'_>,
    ) -> Result<bool, SshError> {
        let rsa_hash = handle.best_supported_rsa_hash().await?.flatten();
        let (cached, preferred) = match cache.get().and_then(|c| c.key.as_ref()) {
            Some(AcceptedKey::PrivateKey(key)) => (Some(key), None),
            Some(AcceptedKey::Agent(id)) => (None, Some(id.as_str())),
            None => (None, None),
        };
        if let Some(key) = cached {
            state.tried.push("cached-key".into());
            let result = handle
                .authenticate_publickey(
                    &params.user,
                    PrivateKeyWithHashAlg::new(key.clone(), rsa_hash),
                )
                .await?;
            let done = state.record(result);
            if done || state.partial || !state.allowed.contains(&MethodKind::PublicKey) {
                return Ok(done);
            }
        }
        if matches!(self, KeySource::Agent) {
            return try_agent(handle, params, rsa_hash, events, state, preferred).await;
        }
        for path in self.paths() {
            let name = key_display_name(&path);
            let key = match load_key(&path, None).await? {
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

            if cached.is_some_and(|old| old.public_key().key_data() == key.public_key().key_data())
            {
                continue;
            }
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
                state.accepted.key = Some(AcceptedKey::PrivateKey(key));
                return Ok(done);
            }
            if !state.allowed.contains(&MethodKind::PublicKey) {
                return Ok(false);
            }
            state.reason = format!("私钥 {name} 被拒绝(对应的公钥可能没装到对端)");
        }
        Ok(false)
    }

    pub(super) fn paths(self) -> Vec<PathBuf> {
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

async fn load_key(
    path: &Path,
    passphrase: Option<Zeroizing<String>>,
) -> Result<Result<PrivateKey, russh::keys::Error>, SshError> {
    let path = path.to_owned();
    tokio::task::spawn_blocking(move || {
        load_secret_key(path, passphrase.as_ref().map(|p| p.as_str()))
    })
    .await
    .map_err(|e| SshError::Auth {
        tried: "私钥".into(),
        reason: e.to_string(),
    })
}

type Agent = AgentClient<Box<dyn AgentStream + Send + Unpin>>;

const MAX_AGENT_IDENTITIES: usize = 3;
/// 用 ssh-agent 里的身份认证;成功返回 `true`。
///
/// `Err` 只在**传输层**出问题时返回(连接已坏,继续试别的认证方式没意义)。
async fn try_agent(
    handle: &mut client::Handle<ClientHandler>,
    params: &SshParams,
    rsa_hash: Option<HashAlg>,
    events: &EventSink,
    state: &mut AuthState<'_>,
    preferred: Option<&str>,
) -> Result<bool, SshError> {
    let Some(mut agent) = connect_agent().await else {
        log::debug!("没有可用的 ssh-agent");
        return Ok(false);
    };
    let mut identities = match agent.request_identities().await {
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

    prioritize(&mut identities, preferred, |identity| {
        identity
            .public_key()
            .fingerprint(Default::default())
            .to_string()
    });
    events.status(format!(
        "正在用 ssh-agent 认证({} 个身份)…",
        identities.len().min(MAX_AGENT_IDENTITIES)
    ));
    for identity in identities.iter().take(MAX_AGENT_IDENTITIES) {
        let key = identity.public_key().into_owned();
        let fingerprint = key.fingerprint(Default::default()).to_string();
        match handle
            .authenticate_publickey_with(&params.user, key, rsa_hash, &mut agent)
            .await
        {
            Ok(result) => {
                let done = state.record(result);
                if done || state.partial {
                    state.accepted.key = Some(AcceptedKey::Agent(fingerprint));
                    return Ok(done);
                }
                if !state.allowed.contains(&MethodKind::PublicKey) {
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
        identities.len().min(MAX_AGENT_IDENTITIES)
    );
    Ok(false)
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

// 在截取尝试上限前移动命中过的身份，保留其余身份的相对顺序。
fn prioritize<T>(items: &mut [T], preferred: Option<&str>, fingerprint: impl Fn(&T) -> String) {
    if let Some(wanted) = preferred
        && let Some(i) = items.iter().position(|item| fingerprint(item) == wanted)
    {
        items[..=i].rotate_right(1);
    }
}

#[test]
fn preferred_identity_precedes_limit_and_missing_identity_preserves_order() {
    let mut ids = ["a", "b", "c", "d"];
    prioritize(&mut ids, Some("missing"), |s| s.to_string());
    assert_eq!(ids, ["a", "b", "c", "d"]);
    prioritize(&mut ids, Some("d"), |s| s.to_string());
    assert_eq!(ids, ["d", "a", "b", "c"]);
}
