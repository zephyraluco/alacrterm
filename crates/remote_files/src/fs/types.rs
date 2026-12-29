use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use futures::channel::mpsc as futures_mpsc;

use ssh::SshError;

/// 远端目录里的一项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteEntry {
    /// 名字(不含路径)。
    pub name: String,
    /// 是不是目录(按服务端上报的类型判断;符号链接算不算目录取决于服务端)。
    pub is_dir: bool,
    /// 大小(字节);目录按服务端上报的值(通常是 4096 之类,不用当真)。
    pub size: u64,
}

/// 远端某个路径的元数据。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RemoteMeta {
    pub is_dir: bool,
    pub size: u64,
}

/// 传输的取消令牌。
///
/// 做成**共享的原子标志**而不是一条「取消」消息:传输 worker 一次只跑一个传输,跑起来就
/// 占住了自己那条通道 —— 用消息取消的话,恰恰在「最需要取消」的时候送不进去。
#[derive(Clone, Default, Debug)]
pub struct CancelToken(pub(super) Arc<CancelState>);

#[derive(Default, Debug)]
pub(super) struct CancelState {
    pub(super) cancelled: AtomicBool,
    pub(super) finished: AtomicBool,
}

impl CancelToken {
    /// 请求取消。连接、扫描及复制任务会响应；目标文件清理完成后报告结束。
    pub fn cancel(&self) {
        self.0.cancelled.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.cancelled.load(Ordering::Relaxed)
    }

    pub(super) async fn cancelled(&self) {
        while !self.is_cancelled() {
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
    }
}

/// 一次传输的进度快照。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferProgress {
    /// 正在传的条目名(最后一个路径分量)。
    pub label: String,
    /// 已经传完的**文件**数(目录不算,和 [`Self::files_total`] 同口径)。
    pub files_done: u64,
    /// 这次传输一共要传多少个文件(目录会先整个走一遍再开传,所以这个数一开始就是准的)。
    pub files_total: u64,
    /// 已经搬过去的字节数(含正在传的这个文件里已经过去的部分)。
    pub bytes_done: u64,
    /// 这次传输的总字节数(0 = 未知)。
    pub bytes_total: u64,
}

/// 传输过程里的两件事:进度,或者结束(只发一次,发完通道就关)。
#[derive(Debug)]
pub enum TransferEvent {
    Progress(TransferProgress),
    /// 结果:`Ok(())` = 全传完了;`Err` = 失败 / 被取消。
    Done(Result<(), SshError>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferOperation {
    Download,
    Upload,
    Remove,
    Compare,
}

/// 一次在跑的传输(上传 / 下载)。
///
/// 宿主拿着 [`Transfer::events`] 一直读,直到读到 [`TransferEvent::Done`]。**把 `events`
/// 丢掉就等于取消**(worker 发现没人要结果就停) —— 窗口关掉时不用专门清理。
#[derive(Debug)]
pub struct Transfer {
    pub operation: TransferOperation,
    pub events: futures_mpsc::Receiver<TransferEvent>,
    pub cancel: CancelToken,
}

impl Transfer {
    /// 请求取消(见 [`CancelToken::cancel`])。
    pub fn cancel(&self) -> &CancelToken {
        &self.cancel
    }
}

/// 传输要做的活。
pub(super) enum TransferKind {
    Compare {
        path: String,
        size: u64,
        digest: [u8; 32],
        matched: Arc<AtomicBool>,
    },
    /// 把本地这些路径(文件或目录,目录递归)传到远端这个目录里。
    Upload {
        locals: Vec<PathBuf>,
        remote_dir: String,
    },
    /// 把远端这些路径(文件或目录,目录递归)下到本地这个目录里,**保持文件名**。
    Download {
        remotes: Vec<String>,
        local_dir: PathBuf,
    },
    /// 把远端这一个文件下到本地的**指定路径**(文件名由调用方定,预览缓存用)。
    DownloadOne { remote: String, local_file: PathBuf },
    /// 把本地这一个文件写到远端的**指定路径**(远端路径由调用方给全,预览窗口「保存」用)。
    UploadOne {
        local_file: PathBuf,
        remote_file: String,
    },
    /// 删除一个文件或目录(目录**递归**)。
    ///
    /// 与其它几个不同,它不搬任何字节 —— 但依旧走这条通道:一棵装满东西的子树删起来可能
    /// 很久,得让它有进度与取消,也不能把浏览那条连接占住(见 [`super::SshFs::remove`])。
    Remove { path: String, is_dir: bool },
}

/// 一次 SSH 连接实例的身份。
///
/// 每建一个 [`super::SshFs`] 分配一个新值；克隆句柄共享同一个值 —— 所以「值相同」= 同一条连接，
/// 「值不同」哪怕是同一个 `user@host:port` 也是另一次连接（重连、分屏各开一条都算）。
///
/// ⚠️ 只在**当前进程**内有意义：不要写进配置文件，也不要拿它当主机标识。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SessionId(u64);

impl SessionId {
    pub(super) fn next() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }

    /// 数字形式（日志 / 调试信息用）。
    pub fn get(self) -> u64 {
        self.0
    }
}
