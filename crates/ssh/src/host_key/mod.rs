pub(crate) mod update;
use futures::channel::oneshot;
use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::Duration;
/// 等用户回答「信任这台主机吗」的时限。
///
/// 这段等待发生在**握手路径上**,整条连接都卡在这里,所以必须有上限:用户走开了也不至于
/// 永远占着一条 TCP 与一个线程。
pub const HOST_KEY_TIMEOUT: Duration = Duration::from_secs(120);

/// 用户对 [`HostKeyPrompt`] 的回答。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostKeyDecision {
    /// 信任并记进 `known_hosts`(等价于 OpenSSH 问句里的 `yes`)。
    Accept,
    /// 已核对新旧指纹，明确授权替换旧记录。
    Replace,
    /// 不信任,放弃连接。
    Reject,
}

/// 首次信任或变更主机密钥时的确认请求。
#[derive(Clone)]
pub struct HostKeyPrompt {
    /// 登录用户名(让用户确认「连的是不是我要的那台 / 那个账号」)。
    pub user: String,
    /// 主机名或 IP。
    pub host: String,
    /// 端口。
    pub port: u16,
    /// 密钥算法(如 `ssh-ed25519`):核对指纹时要说清是哪把。
    pub key_type: String,
    /// 指纹(OpenSSH 格式,如 `SHA256:AbC…`),让用户与服务器管理员核对。
    pub fingerprint: String,
    pub previous_fingerprint: Option<String>,
    /// 回话口:握手线程在里面等,只认第一次回答。
    responses: Arc<ResponseSlot>,
}

impl HostKeyPrompt {
    /// 造一个请求,并把等待端交出来(握手线程 await 它)。
    pub(crate) fn new(
        user: String,
        host: String,
        port: u16,
        key_type: String,
        fingerprint: String,
    ) -> (Self, oneshot::Receiver<HostKeyDecision>) {
        let (sender, receiver) = oneshot::channel();
        let prompt = Self {
            user,
            host,
            port,
            key_type,
            fingerprint,
            previous_fingerprint: None,
            responses: Arc::new(ResponseSlot {
                sender: Mutex::new(Some(sender)),
            }),
        };
        (prompt, receiver)
    }

    /// 回答这次确认。**只有第一次调用有效**(之后握手线程已经走了)。
    pub fn respond(&self, decision: HostKeyDecision) {
        let sender = self
            .responses
            .sender
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take();
        if let Some(sender) = sender {
            let _ = sender.send(decision);
        }
    }

    /// 端点描述(`user@host:port`),界面标题用。
    pub fn endpoint(&self) -> String {
        format!("{}@{}:{}", self.user, self.host, self.port)
    }
}

/// 手写 [`fmt::Debug`]:回话口没有有用的信息,打印它只是噪音。
impl fmt::Debug for HostKeyPrompt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HostKeyPrompt")
            .field("user", &self.user)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("key_type", &self.key_type)
            .field("fingerprint", &self.fingerprint)
            .finish()
    }
}

/// 同一个请求在事件流里会被克隆(回话口是共享的)⇒ 「是不是同一个请求」按地址判断。
impl PartialEq for HostKeyPrompt {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.responses, &other.responses)
    }
}

impl Eq for HostKeyPrompt {}

/// 回话口:第一次回答后置空。
struct ResponseSlot {
    sender: Mutex<Option<oneshot::Sender<HostKeyDecision>>>,
}
