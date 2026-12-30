//! russh 的客户端回调:主机密钥校验 + 认证横幅显示。
//!
//! 这是**安全关键**的一环 —— russh 在密钥交换时已经验过签名,但「这个公钥是不是我信任的
//! 那一台」只能由回调回答(它的默认实现是**一律拒绝**)。
//!
//! 校验分四种结果(见 [`ClientHandler::check_server_key`]):记录过且一致 ⇒ 接受;没记录过 ⇒
//! 按 [`HostKeyPolicy`] 处理(默认 [`HostKeyPolicy::Ask`]:把指纹问给宿主,界面弹窗让用户选);
//! 记录过但**不一致** ⇒ 仅交互式 Ask 可在用户核实后更新。

use std::path::PathBuf;

use russh::client::Handler;
use russh::keys::PublicKeyOrCertificate;
use russh::keys::known_hosts::{
    check_known_hosts, check_known_hosts_path, learn_known_hosts, learn_known_hosts_path,
};

use crate::error::SshError;
use crate::host_key::{HOST_KEY_TIMEOUT, HostKeyDecision, HostKeyPrompt};
use crate::params::HostKeyPolicy;
use crate::session::EventSink;

/// 客户端回调:主机密钥校验需要的全部上下文。
pub(crate) struct ClientHandler {
    pub(crate) x11: Option<crate::x11::Forwarder>,
    user: String,
    host: String,
    port: u16,
    policy: HostKeyPolicy,
    /// `None` = 用默认的 `~/.ssh/known_hosts`。
    known_hosts: Option<PathBuf>,
    /// 把「信任这台主机吗」问出去的口子;`None` = 没人可问(见 [`HostKeyPolicy::Ask`])。
    events: Option<EventSink>,
}

impl ClientHandler {
    pub(crate) fn new(
        user: String,
        host: String,
        port: u16,
        policy: HostKeyPolicy,
        known_hosts: Option<PathBuf>,
        events: Option<EventSink>,
    ) -> Self {
        Self {
            x11: None,
            user,
            host,
            port,
            policy,
            known_hosts,
            events,
        }
    }

    /// 查已知主机(带不带自定义路径分两条 russh 函数)。
    fn check(&self, key: &russh::keys::ssh_key::PublicKey) -> Result<bool, russh::keys::Error> {
        match &self.known_hosts {
            Some(path) => check_known_hosts_path(&self.host, self.port, key, path),
            None => check_known_hosts(&self.host, self.port, key),
        }
    }

    /// 记下新主机(TOFU)。
    fn learn(&self, key: &russh::keys::ssh_key::PublicKey) -> Result<(), russh::keys::Error> {
        match &self.known_hosts {
            Some(path) => learn_known_hosts_path(&self.host, self.port, key, path),
            None => learn_known_hosts(&self.host, self.port, key),
        }
    }

    /// 接受这个主机密钥并按 TOFU 记进 `known_hosts`;`reason` 只用于日志。
    fn trust(&self, key: &russh::keys::ssh_key::PublicKey, reason: &str) -> Result<bool, SshError> {
        let _guard = crate::host_key::update::write_guard(self.known_hosts.as_deref())?;
        // 弹窗等待期间可能已有其他连接写入同一主机。
        if self.check(key)? {
            return Ok(true);
        }
        match self.learn(key) {
            Ok(()) => {
                log::info!(
                    "已把 {}:{} 的主机密钥记进 known_hosts({reason},指纹 {})",
                    self.host,
                    self.port,
                    key.fingerprint(Default::default())
                );
                Ok(true)
            }
            // 记不下来不影响本次连接(用户可能没有 home 目录的写权限),
            // 但下次还得再信任一遍 —— 值得提醒。
            Err(error) => {
                log::warn!("写入 known_hosts 失败(本次仍继续):{error}");
                Ok(true)
            }
        }
    }

    /// 把指纹交给用户确认,等回答(最多 [`HOST_KEY_TIMEOUT`])。
    async fn ask(
        &self,
        key: &russh::keys::ssh_key::PublicKey,
        previous: Option<String>,
    ) -> Result<HostKeyDecision, SshError> {
        let Some(events) = &self.events else {
            return Err(SshError::HostKey(format!(
                "{}:{} 的主机密钥不在 known_hosts 里,而这条连接没有可用的确认通道。\
                 请先打开这台主机的终端会话,在那里信任它的主机密钥。",
                self.host, self.port
            )));
        };

        let (mut prompt, receiver) = HostKeyPrompt::new(
            self.user.clone(),
            self.host.clone(),
            self.port,
            key.algorithm().as_str().to_string(),
            key.fingerprint(Default::default()).to_string(),
        );
        prompt.previous_fingerprint = previous;
        events.host_key_prompt(prompt);

        match tokio::time::timeout(HOST_KEY_TIMEOUT, receiver).await {
            Ok(Ok(decision)) => Ok(decision),
            // 界面那边把请求丢了(窗口关了 / 会话被丢弃)。
            Ok(Err(_)) => Err(SshError::HostKey(format!(
                "{}:{} 的主机密钥确认被中断",
                self.host, self.port
            ))),
            Err(_) => Err(SshError::HostKey(format!(
                "等待 {}:{} 的主机密钥确认超过 {} 秒,已放弃连接",
                self.host,
                self.port,
                HOST_KEY_TIMEOUT.as_secs()
            ))),
        }
    }
}

impl Handler for ClientHandler {
    type Error = SshError;

    async fn server_channel_open_x11(
        &mut self,
        channel: russh::Channel<russh::client::Msg>,
        _origin: &str,
        _port: u32,
        reply: russh::client::ChannelOpenHandle,
        _session: &mut russh::client::Session,
    ) -> Result<(), Self::Error> {
        if let Some(forwarder) = &self.x11 {
            forwarder.accept(channel, reply).await;
        }
        // Dropping reply rejects unsolicited X11 channels when forwarding is off.
        Ok(())
    }

    /// 校验服务器的主机公钥 —— **唯一的中间人防护**,必须老老实实查 `known_hosts`。
    ///
    /// 结果:
    /// - 记录过且一致 ⇒ 接受;
    /// - 没记录过 + [`HostKeyPolicy::Ask`] ⇒ 问用户(同意才记进 `known_hosts`);
    /// - 没记录过 + [`HostKeyPolicy::AcceptNew`] ⇒ 记进 `known_hosts` 后接受;
    /// - 没记录过 + [`HostKeyPolicy::Strict`] ⇒ 拒绝;
    /// - 记录过但**不一致** ⇒ 仅交互式 Ask 可在用户确认后替换。
    async fn check_server_key(
        &mut self,
        server_public_key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let key = server_public_key.public_key();

        match self.check(&key) {
            Ok(true) => Ok(true),
            Ok(false) => match self.policy {
                // ⚠️ 这里刻意返回 `Err` 而不是 `Ok(false)`:两者都会中止连接,但 russh 对
                // `Ok(false)` 只会报一句 `Unknown server key`,用户看了不知道该怎么办;
                // 自己包一层才能说清「是哪个主机、为什么、怎么解决」。
                HostKeyPolicy::Strict => {
                    log::warn!(
                        "{}:{} 的主机密钥不在 known_hosts 里,策略为 strict ⇒ 拒绝",
                        self.host,
                        self.port
                    );
                    Err(SshError::HostKey(format!(
                        "{}:{} 的主机密钥不在 known_hosts 里(当前策略是 strict:不接受未知主机)。\
                         首次连接请用 accept-new(默认),或先手工把主机密钥加进 known_hosts。",
                        self.host, self.port
                    )))
                }
                HostKeyPolicy::AcceptNew => self.trust(&key, "策略为 accept-new"),
                HostKeyPolicy::Ask => match self.ask(&key, None).await? {
                    HostKeyDecision::Accept => self.trust(&key, "用户已确认"),
                    HostKeyDecision::Reject | HostKeyDecision::Replace => {
                        log::info!("{}:{} 的主机密钥被用户拒绝", self.host, self.port);
                        Err(SshError::HostKey(format!(
                            "{}:{} 的主机密钥未被信任(你选择了拒绝)",
                            self.host, self.port
                        )))
                    }
                },
            },
            Err(russh::keys::Error::KeyChanged { line })
                if self.policy == HostKeyPolicy::Ask
                    && self.events.as_ref().is_some_and(EventSink::is_interactive) =>
            {
                let update = crate::host_key::update::Update::prepare(
                    self.known_hosts.clone(),
                    &self.host,
                    self.port,
                    &key,
                    line,
                )?;
                if self.ask(&key, Some(update.fingerprint.clone())).await?
                    != HostKeyDecision::Replace
                {
                    return Err(SshError::HostKey(format!(
                        "{}:{} 的主机密钥已变更，已取消连接",
                        self.host, self.port
                    )));
                }
                update.apply(&self.host, self.port, &key)
            }
            Err(russh::keys::Error::KeyChanged { line }) => Err(SshError::HostKeyChanged {
                host: self.host.clone(),
                port: self.port,
                line,
            }),
            Err(error) => Err(SshError::HostKey(error.to_string())),
        }
    }

    /// 服务端的认证横幅(如登录提示、MOTD)。原样透出给用户 —— 它常常包含重要通知。
    async fn auth_banner(
        &mut self,
        banner: &str,
        _session: &mut russh::client::Session,
    ) -> Result<(), Self::Error> {
        log::info!("{} 的认证横幅:{banner}", self.host);
        if let Some(events) = &self.events {
            // Authentication banners bypass the remote PTY's ONLCR conversion.
            let banner = banner.replace("\r\n", "\n").replace('\n', "\r\n");
            events.data(banner.as_bytes()).await;
        }
        Ok(())
    }
}
