use super::*;
use russh::keys::{PrivateKeyWithHashAlg, load_secret_key};
use std::path::{Path, PathBuf};
/// 加密私钥允许连续输入错误口令的最大次数。
const MAX_PASSPHRASE_ATTEMPTS: usize = 3;

/// 尝试复用同会话在内存中已解锁的私钥（主要服务于懒连接的 SFTP 通道）。
async fn try_cached_key(
    handle: &mut client::Handle<ClientHandler>,
    params: &SshParams,
    rsa_hash: Option<HashAlg>,
    cache: &SessionCredentials,
    state: &mut AuthState,
) -> Result<bool, SshError> {
    if let Some(key) = cache.key().cloned() {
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
        if matches!(params.auth, SshAuth::ManualPassword) {
            return None;
        }
        if !params.key_files.is_empty() {
            Some(Self::Explicit(&params.key_files))
        } else if matches!(params.auth, SshAuth::Password(_)) {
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
        state: &mut AuthState,
    ) -> Result<bool, SshError> {
        let rsa_hash = handle.best_supported_rsa_hash().await?.flatten();
        // The cache belongs to this session and only contains previously accepted keys.
        if try_cached_key(handle, params, rsa_hash, cache, state).await? {
            return Ok(true);
        }
        if state.partial || !state.allowed.contains(&MethodKind::PublicKey) {
            return Ok(false);
        }
        if matches!(self, KeySource::Agent) {
            return agent::try_agent(handle, params, rsa_hash, events, state).await;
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
                state.accepted_key = Some(key);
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
