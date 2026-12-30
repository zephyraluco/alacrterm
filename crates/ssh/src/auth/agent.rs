use super::*;
use russh::keys::agent::client::{AgentClient, AgentStream};
type Agent = AgentClient<Box<dyn AgentStream + Send + Unpin>>;

const MAX_AGENT_IDENTITIES: usize = 3;
/// 用 ssh-agent 里的身份认证;成功返回 `true`。
///
/// `Err` 只在**传输层**出问题时返回(连接已坏,继续试别的认证方式没意义)。
pub(super) async fn try_agent(
    handle: &mut client::Handle<ClientHandler>,
    params: &SshParams,
    rsa_hash: Option<HashAlg>,
    events: &EventSink,
    state: &mut AuthState,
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
