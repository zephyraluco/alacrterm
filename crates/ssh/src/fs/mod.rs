//! 远端文件系统:走 SFTP 子系统,给「文件管理器」浏览、下载、上传远端文件,也给预览窗口
//! 「保存」把改过的文本写回远端(见 [`SshFs::upload_one`])。
//!
//! ## 为什么另开一条连接
//!
//! 不复用终端那条 SSH 连接。russh 开新通道要 `&mut Handle`,而终端那条连接一直在自己的
//! 线程里 `select!` 搬字节 —— 把 SFTP 塞进去,要么让每次列目录都卡住键盘输入(远端慢时
//! 能卡好几秒),要么给那条线程加一层互斥与任务调度。
//!
//! 单独一条把两件事彻底解耦,代价是**多一次认证**(密码会在加密信道里再送一遍)。为了不
//! 让这个代价落到「根本没打开文件管理器」的会话上,连接是**懒的**:第一次真正要列目录时
//! 才建,失败也只影响文件管理器,碰不到终端。
//!
//! ## 传输走**第二条**连接(与浏览分开)
//!
//! 上传 / 下载可能要跑几分钟,而浏览(列目录 / 看元数据)必须一直是即时的。两者塞进同一个
//! worker 就意味着「传一个 2 GiB 的文件时展开任何目录都得等它传完」。所以:
//!
//! - **浏览 worker**(`worker`):家目录 / 列目录 / 元数据,一条一条快速伺候。
//! - **传输 worker**(`transfer`):上传 / 下载,自己一条连接、一次跑一个传输(天然排队,
//!   不至于把链路打满)。cancel 是**共享的原子标志**(见 [`CancelToken`])而不是消息 ⇒
//!   取消正在跑的传输不需要那条被占住的通道。
//!
//! 代价是每条会话最多**两次**认证,而且两次都是懒的:只用文件管理器不传文件,就只有一条。
//!
//! ## 线程模型
//!
//! 与 [`session`](crate::session) 同一套:自带一个 OS 线程 + current-thread 运行时,线程里
//! 长期持有一个 [`SftpSession`];跨边界只用**执行器无关**的通道 —— 浏览用 `tokio::mpsc`
//! (请求)与 `futures::oneshot`(应答),传输用 `futures::mpsc`(请求 + 进度/结果)。
//! 宿主不需要引入 tokio,也不需要知道 SFTP 的存在。

mod transfer;
mod types;

pub use types::{
    CancelToken, RemoteEntry, RemoteMeta, SessionId, Transfer, TransferEvent, TransferProgress,
};

use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use futures::StreamExt as _;
use futures::channel::mpsc as futures_mpsc;
use futures::channel::oneshot;
use futures::future::BoxFuture;
use futures::stream::FuturesOrdered;
use russh::client;
use russh_sftp::client::error::Error as SftpError;
use russh_sftp::client::{RawSftpSession, SftpSession};
use russh_sftp::protocol::{File, FileAttributes, Name, OpenFlags, SftpHandle, StatusCode};
use tokio::net::TcpStream;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender as TokioSender, unbounded_channel};

use crate::auth::{self, UnlockedKeys};
use crate::error::SshError;
use crate::handler::ClientHandler;
use crate::params::SshParams;
use crate::session::EventSink;

use transfer::serve_transfers;
use types::TransferKind;

/// 空闲保活间隔(与终端那条连接同一套理由:中间设备会静默掐断空闲连接)。
const KEEPALIVE: std::time::Duration = std::time::Duration::from_secs(30);

/// 传输时的读 / 写分块大小。SFTP 的 `READ` / `WRITE` 本来就是按请求走的,64 KiB 是常见的
/// 折中(再大也只省一点点往返,再小则把往返次数翻上去)。
const CHUNK: usize = 64 * 1024;

/// 进度上报的**节流**步长:字节数往前走够这么多才再喊一次。
///
/// 不分块喊是因为一个 1 GiB 的文件有 16384 个分块,而界面按 60 Hz 重绘 —— 上报次数比屏幕
/// 刷新还密就没有意义了。
const PROGRESS_STEP: u64 = 256 * 1024;

/// 一台 SSH 主机上的远端文件系统。
///
/// 只是个**句柄**:真正的连接活在后台线程里(见模块文档),所以 `Clone` 只是复制句柄,
/// [`PartialEq`] 比的也是「是不是同一个会话的文件系统」—— 宿主据此判断「当前会话变了没」。
#[derive(Clone)]
pub struct SshFs(Arc<Inner>);

struct Inner {
    /// 这条连接实例的身份（见 [`SessionId`]）。
    id: SessionId,
    /// 建连要用的参数(与终端会话同一份)。
    params: SshParams,
    /// 与同会话终端共享的已解锁私钥缓存（不落盘）。
    unlocked_keys: UnlockedKeys,
    /// **浏览** worker 的入口;`None` = 还没连过,或上一条已经不可用(下次调用会重连)。
    worker: Mutex<Option<TokioSender<Request>>>,
    /// **传输** worker 的入口(另一条连接,见模块文档);同样是懒的。
    transfer: Mutex<Option<TokioSender<TransferRequest>>>,
    completion: Mutex<Option<TokioSender<Request>>>,
    pending: Mutex<Vec<CancelToken>>,
}

impl PartialEq for SshFs {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl SshFs {
    /// 建一个句柄(**不连网**,第一次请求时才连)。
    ///
    /// 通常不直接调它:终端那边用 [`SshSession::fs`](crate::SshSession::fs) 拿到与那条会话
    /// 同参数的句柄。单独构造的场合是「只要远端文件、不开终端」。
    pub fn new(params: SshParams) -> Self {
        Self::new_with_unlocked_keys(params, Arc::default())
    }

    pub(crate) fn new_with_unlocked_keys(params: SshParams, unlocked_keys: UnlockedKeys) -> Self {
        Self(Arc::new(Inner {
            id: SessionId::next(),
            params,
            unlocked_keys,
            worker: Mutex::new(None),
            transfer: Mutex::new(None),
            completion: Mutex::new(None),
            pending: Mutex::new(Vec::new()),
        }))
    }

    /// 这条连接实例的身份。克隆句柄返回同一个值；新建句柄一定是新值。
    pub fn session_id(&self) -> SessionId {
        self.0.id
    }

    /// Cancel all queued/running transfers, including preview writebacks.
    pub fn cancel_transfers(&self) {
        let mut pending = self.0.pending.lock().expect("transfer registry poisoned");
        pending.retain(|token| !token.0.finished.load(Ordering::Acquire));
        for token in pending.iter() {
            token.cancel();
        }
    }

    pub fn has_pending_transfers(&self) -> bool {
        let mut pending = self.0.pending.lock().expect("transfer registry poisoned");
        pending.retain(|token| !token.0.finished.load(Ordering::Acquire));
        !pending.is_empty()
    }

    /// 远端主机名(参数里的 `host`)。
    ///
    /// 只把主机名放出来:界面拿它拼「主机:路径」那种端点描述(见 `editor_window` 的状态栏)。
    /// ⚠️ **不要**改成把 [`SshParams`] 整个透出去 —— 那里面带着密码,给了调用方就难免被顺手
    /// 打日志 / 打界面。
    pub fn host(&self) -> &str {
        &self.0.params.host
    }

    /// 远端家目录(绝对路径),用作文件管理器的起始根目录。
    ///
    /// 远端 shell 的 `cd` 拿不到(那要改远端 prompt,做法见 `terminal::platform` 里本地
    /// PowerShell 那套),所以远端根目录**不跟随终端**:从家目录起步,由用户自己跳。
    pub fn home_dir(&self) -> BoxFuture<'static, Result<String, SshError>> {
        expect(self.send(RequestKind::Home), |reply| match reply {
            Reply::Home(path) => Ok(path),
            _ => Err(unexpected()),
        })
    }

    /// 列一层目录(不递归)。`path` 是 POSIX 绝对路径。
    pub fn list_dir(
        &self,
        path: impl Into<String>,
    ) -> BoxFuture<'static, Result<Vec<RemoteEntry>, SshError>> {
        expect(
            self.send(RequestKind::List(path.into())),
            |reply| match reply {
                Reply::Entries(entries) => Ok(entries),
                _ => Err(unexpected()),
            },
        )
    }

    /// Completion queries have a deadline and never keep canceled requests queued.
    pub fn list_completion_dir(
        &self,
        path: impl Into<String>,
    ) -> BoxFuture<'static, Result<Vec<RemoteEntry>, SshError>> {
        expect(
            self.send(RequestKind::CompletionList(path.into())),
            |reply| match reply {
                Reply::Entries(entries) => Ok(entries),
                _ => Err(unexpected()),
            },
        )
    }

    /// Read bounded project metadata without downloading files or running commands.
    pub fn read_completion_file(
        &self,
        path: impl Into<String>,
    ) -> BoxFuture<'static, Result<Vec<u8>, SshError>> {
        expect(
            self.send(RequestKind::CompletionRead(path.into())),
            |reply| match reply {
                Reply::Bytes(bytes) => Ok(bytes),
                _ => Err(unexpected()),
            },
        )
    }

    /// 这个路径是不是目录(输入框跳转前用它把关)。
    pub fn is_dir(&self, path: impl Into<String>) -> BoxFuture<'static, Result<bool, SshError>> {
        expect(
            self.send(RequestKind::IsDir(path.into())),
            |reply| match reply {
                Reply::IsDir(is_dir) => Ok(is_dir),
                _ => Err(unexpected()),
            },
        )
    }

    /// 某个路径的元数据(预览窗口显示大小 / 判断文件还是目录)。
    pub fn stat(
        &self,
        path: impl Into<String>,
    ) -> BoxFuture<'static, Result<RemoteMeta, SshError>> {
        expect(
            self.send(RequestKind::Stat(path.into())),
            |reply| match reply {
                Reply::Meta(meta) => Ok(meta),
                _ => Err(unexpected()),
            },
        )
    }

    /// 建一个目录。父目录必须已经存在(不递归建中间那几层)。
    ///
    /// 与 [`Self::remove`] 不同,它是**单次往返**的短操作,所以走浏览那条请求 / 应答 ——
    /// 建个目录不该排在正在跑的大文件传输后面(见模块文档里两个 worker 的分工)。
    pub fn mkdir(&self, path: impl Into<String>) -> BoxFuture<'static, Result<(), SshError>> {
        expect(self.send(RequestKind::Mkdir(path.into())), unit)
    }

    /// 建一个**空文件**。已存在同名文件时失败(不覆盖 —— 覆盖该走传输)。同样是短操作。
    pub fn create_file(&self, path: impl Into<String>) -> BoxFuture<'static, Result<(), SshError>> {
        expect(self.send(RequestKind::CreateFile(path.into())), unit)
    }

    /// 重命名 / 移动。同样是短操作(单次往返)。
    ///
    /// ⚠️ 目标**存在时由服务端决定**:POSIX 的 `rename(2)` 会直接替掉它,这里不做存在性检查
    /// (重名要不要拦由界面那边决定)。
    pub fn rename(
        &self,
        from: impl Into<String>,
        to: impl Into<String>,
    ) -> BoxFuture<'static, Result<(), SshError>> {
        expect(
            self.send(RequestKind::Rename {
                from: from.into(),
                to: to.into(),
            }),
            unit,
        )
    }

    /// 删除一个文件或目录。`is_dir` 为真时**递归**把整棵子树删掉。
    ///
    /// ⚠️ **走传输 worker 而不是浏览 worker**:一个装满东西的目录可能要删上千个条目,
    /// 挂在浏览那条上会把「展开目录」卡住。走传输那边顺带拿到两样东西:一行进度(已删几个 /
    /// 共几个)与**取消**。代价是它会与上传 / 下载排队(传输 worker 一次只跑一个)。
    ///
    /// ⚠️ `is_dir` 由调用方给:树上那一行是文件还是目录早就知道了,不必再问远端一次。
    pub fn remove(&self, path: impl Into<String>, is_dir: bool) -> Transfer {
        self.send_transfer(TransferKind::Remove {
            path: path.into(),
            is_dir,
        })
    }

    /// 把本地这些路径传到远端目录里(目录递归;远端已有的目录直接用)。
    pub fn upload(&self, locals: Vec<PathBuf>, remote_dir: impl Into<String>) -> Transfer {
        self.send_transfer(TransferKind::Upload {
            locals,
            remote_dir: remote_dir.into(),
        })
    }

    /// 把远端这些路径下到本地目录里,保持文件名(目录递归)。
    pub fn download(&self, remotes: Vec<String>, local_dir: impl Into<PathBuf>) -> Transfer {
        self.send_transfer(TransferKind::Download {
            remotes,
            local_dir: local_dir.into(),
        })
    }

    /// Stream a remote file on the transfer connection without creating a local copy.
    pub async fn matches_sha256(
        &self,
        path: String,
        size: u64,
        digest: [u8; 32],
    ) -> Result<bool, SshError> {
        let matched = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut transfer = self.send_transfer(TransferKind::Compare {
            path,
            size,
            digest,
            matched: matched.clone(),
        });
        while let Some(event) = transfer.events.next().await {
            if let TransferEvent::Done(result) = event {
                result?;
                return Ok(matched.load(Ordering::Acquire));
            }
        }
        Err(unexpected())
    }

    /// 把远端这一个文件下到本地**指定的路径**(文件名由调用方定)。
    pub fn download_one(
        &self,
        remote: impl Into<String>,
        local_file: impl Into<PathBuf>,
    ) -> Transfer {
        self.send_transfer(TransferKind::DownloadOne {
            remote: remote.into(),
            local_file: local_file.into(),
        })
    }

    /// 将本地文件写入远端同目录临时文件，成功后替换指定路径；取消不修改原文件。
    ///
    /// 与 [`Self::upload`] 的区别是**不改名、不拼目录**:远端路径由调用方给全。这是
    /// [`Self::download_one`] 的反向,「保存」远端文件要写的正是它打开时那个路径。
    pub fn upload_one(
        &self,
        local_file: impl Into<PathBuf>,
        remote_file: impl Into<String>,
    ) -> Transfer {
        self.send_transfer(TransferKind::UploadOne {
            local_file: local_file.into(),
            remote_file: remote_file.into(),
        })
    }

    /// 把请求交给后台线程,拿到一条应答通道;线程还没起(或已失效)就顺手起一个。
    ///
    /// 发送失败意味着线程刚退出:清掉句柄**重试一次**,让「上一次连接断了」不至于让用户
    /// 再点一次才成功。
    fn send(&self, kind: RequestKind) -> oneshot::Receiver<Result<Reply, SshError>> {
        let (reply, receiver) = oneshot::channel();
        let mut request = Request { kind, reply };

        let worker = if matches!(
            request.kind,
            RequestKind::CompletionList(_) | RequestKind::CompletionRead(_)
        ) {
            &self.0.completion
        } else {
            &self.0.worker
        };
        let mut slot = worker
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for _ in 0..2 {
            let sender = match slot.as_ref() {
                Some(sender) if !sender.is_closed() => sender.clone(),
                _ => {
                    let sender = spawn_worker(self.0.params.clone(), self.0.unlocked_keys.clone());
                    *slot = Some(sender.clone());
                    sender
                }
            };
            match sender.send(request) {
                Ok(()) => return receiver,
                // 线程已退出:请求原样还了回来,重起一个线程再发。
                Err(returned) => {
                    request = returned.0;
                    *slot = None;
                }
            }
        }
        // 连起两次都没成:应答通道被丢掉 ⇒ 调用方收到「线程已退出」。
        receiver
    }

    /// 把传输交给**传输 worker**(另一条连接,见模块文档);线程还没起(或已失效)就顺手起一个。
    ///
    /// 与 [`Self::send`] 同一套「发失败就重起一次」的处理。区别是这里**没有应答通道**:
    /// 结果走 [`TransferEvent::Done`],所以线程没起成也不会有回执 —— 而是 `events` 通道
    /// 直接读到 `None`(调用方按「线程已退出」处理)。
    fn send_transfer(&self, kind: TransferKind) -> Transfer {
        let (events, receiver) = futures_mpsc::unbounded();
        let cancel = CancelToken::default();
        {
            let mut pending = self.0.pending.lock().expect("transfer registry poisoned");
            pending.retain(|token| !token.0.finished.load(Ordering::Acquire));
            pending.push(cancel.clone());
        }
        let mut request = TransferRequest {
            kind,
            events,
            cancel: cancel.clone(),
        };

        let mut slot = self.0.transfer.lock().expect("远端文件传输句柄互斥量中毒");
        for _ in 0..2 {
            let sender = match slot.as_ref() {
                Some(sender) if !sender.is_closed() => sender.clone(),
                _ => {
                    let sender =
                        spawn_transfer_worker(self.0.params.clone(), self.0.unlocked_keys.clone());
                    *slot = Some(sender.clone());
                    sender
                }
            };
            match sender.send(request) {
                Ok(()) => {
                    return Transfer {
                        events: receiver,
                        cancel,
                    };
                }
                // 线程已退出:请求原样还了回来,重起一个线程再发。
                Err(returned) => {
                    request = returned.0;
                    *slot = None;
                }
            }
        }
        Transfer {
            events: receiver,
            cancel,
        }
    }
}

/// 请求与应答一一对应,正常到不了这里。
fn unexpected() -> SshError {
    SshError::Sftp("远端文件系统的应答与请求对不上".to_string())
}

/// 「这一步没数据要回」那种应答(建 / 删 / 改名)。
fn unit(reply: Reply) -> Result<(), SshError> {
    match reply {
        Reply::Done => Ok(()),
        _ => Err(unexpected()),
    }
}

/// 把应答通道包成 [`BoxFuture`],并套一层「线程没了」的兜底。
fn expect<T: 'static>(
    receiver: oneshot::Receiver<Result<Reply, SshError>>,
    extract: fn(Reply) -> Result<T, SshError>,
) -> BoxFuture<'static, Result<T, SshError>> {
    Box::pin(async move {
        match receiver.await {
            Ok(Ok(reply)) => extract(reply),
            Ok(Err(error)) => Err(error),
            // 线程在答复前就退了(建连崩了 / 进程收尾)。
            Err(_) => Err(SshError::Sftp("远端文件系统线程已退出".to_string())),
        }
    })
}

// ---------------------------------------------------------------- 线程侧

/// 一次请求。
struct Request {
    kind: RequestKind,
    /// 结果回这条 one-shot(调用方 await 它)。
    reply: oneshot::Sender<Result<Reply, SshError>>,
}

enum RequestKind {
    /// 家目录。
    Home,
    /// 列一层目录(POSIX 路径)。
    List(String),
    CompletionList(String),
    CompletionRead(String),
    /// 这个路径是不是目录。
    IsDir(String),
    /// 这个路径的元数据。
    Stat(String),
    /// 建一个目录。
    Mkdir(String),
    /// 建一个空文件。
    CreateFile(String),
    /// 重命名 / 移动。
    Rename {
        from: String,
        to: String,
    },
}

enum Reply {
    Bytes(Vec<u8>),
    Home(String),
    Entries(Vec<RemoteEntry>),
    IsDir(bool),
    Meta(RemoteMeta),
    /// 建 / 删 / 改名这类没有返回值的操作。
    Done,
}

/// 一次传输请求。没有应答通道:进度与结果都走 `events`(见 [`TransferEvent`])。
struct TransferRequest {
    kind: TransferKind,
    events: futures_mpsc::UnboundedSender<TransferEvent>,
    cancel: CancelToken,
}

impl Drop for TransferRequest {
    fn drop(&mut self) {
        self.cancel.0.finished.store(true, Ordering::Release);
    }
}

/// 起**浏览** worker(线程 + 运行时 + 一条连接),返回它的入口。
fn spawn_worker(params: SshParams, unlocked_keys: UnlockedKeys) -> TokioSender<Request> {
    let name = format!("ssh-fs {}", params.endpoint());
    spawn_thread(name, move |requests| {
        Box::pin(serve(params, unlocked_keys, requests))
    })
}

/// 起**传输** worker(另一条连接,见模块文档),返回它的入口。
fn spawn_transfer_worker(
    params: SshParams,
    unlocked_keys: UnlockedKeys,
) -> TokioSender<TransferRequest> {
    let name = format!("ssh-fs transfer {}", params.endpoint());
    spawn_thread(name, move |requests| {
        Box::pin(serve_transfers(params, unlocked_keys, requests))
    })
}

/// 起一个后台线程:自带 current-thread 运行时,在里面把 `serve` 跑完,返回它的入口。
///
/// 调用方的互斥量保证同一类 worker 不会并发起多个。
fn spawn_thread<T: Send + 'static>(
    name: String,
    serve: impl FnOnce(UnboundedReceiver<T>) -> BoxFuture<'static, ()> + Send + 'static,
) -> TokioSender<T> {
    let (sender, receiver) = unbounded_channel();
    let spawned = std::thread::Builder::new().name(name).spawn(move || {
        let runtime = match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(runtime) => runtime,
            Err(error) => {
                log::warn!("无法启动远端文件系统运行时:{error}");
                return;
            }
        };
        runtime.block_on(serve(receiver));
    });
    if let Err(error) = spawned {
        // 线程起不来 ⇒ 接收端已经没了,后续 `send` 一律失败,调用方会看到「线程已退出」。
        log::warn!("无法启动远端文件系统线程:{error}");
    }
    sender
}

/// 线程主循环:按需建 SFTP 连接,然后一条条伺候请求。
async fn serve(
    params: SshParams,
    unlocked_keys: UnlockedKeys,
    mut requests: UnboundedReceiver<Request>,
) {
    let mut sftp: Option<Arc<RawSftpSession>> = None;

    while let Some(request) = requests.recv().await {
        if request.reply.is_canceled() {
            continue;
        }
        if sftp.is_none() {
            let connection = if matches!(
                request.kind,
                RequestKind::CompletionList(_) | RequestKind::CompletionRead(_)
            ) {
                tokio::time::timeout(
                    std::time::Duration::from_secs(5),
                    connect_browse(&params, &unlocked_keys),
                )
                .await
                .unwrap_or_else(|_| Err(SshError::Sftp("补全连接超时".into())))
            } else {
                connect_browse(&params, &unlocked_keys).await
            };
            match connection {
                Ok(session) => sftp = Some(session),
                Err(error) => {
                    let _ = request.reply.send(Err(error));
                    continue;
                }
            }
        }
        let session = sftp.as_ref().expect("上面刚确认过");

        let outcome = match &request.kind {
            RequestKind::Home => session.realpath(".").await.and_then(|name| {
                name.files
                    .into_iter()
                    .next()
                    .map(|file| Reply::Home(file.filename))
                    .ok_or(SftpError::UnexpectedBehavior(
                        "missing realpath entry".into(),
                    ))
            }),
            RequestKind::List(path) => list_dir(session, path).await.map(Reply::Entries),
            RequestKind::CompletionList(path) => {
                match tokio::time::timeout(
                    std::time::Duration::from_secs(5),
                    completion_dir(session, path),
                )
                .await
                {
                    Ok(result) => result.map(Reply::Entries),
                    Err(_) => Err(SftpError::Timeout),
                }
            }
            RequestKind::CompletionRead(path) => {
                match tokio::time::timeout(
                    std::time::Duration::from_secs(5),
                    read_bounded_file(session, path, 256 * 1024),
                )
                .await
                {
                    Ok(result) => result.map(Reply::Bytes),
                    Err(_) => Err(SftpError::Timeout),
                }
            }
            RequestKind::IsDir(path) => session
                .stat(path)
                .await
                .map(|attrs| Reply::IsDir(attrs.attrs.is_dir())),
            RequestKind::Stat(path) => session.stat(path).await.map(|attrs| {
                Reply::Meta(RemoteMeta {
                    is_dir: attrs.attrs.is_dir(),
                    size: attrs.attrs.len(),
                })
            }),
            RequestKind::Mkdir(path) => session
                .mkdir(path, FileAttributes::empty())
                .await
                .map(|_| Reply::Done),
            // ⚠️ **不能**用 `session.create(..)`:它带 `TRUNCATE`,同名文件会被静默清空成一个
            // 空文件。建文件要的是「已存在就失败」,那正是 `EXCLUDE` 的语义
            // (SFTPv3 规定它得与 `CREATE` 一起用)。
            RequestKind::CreateFile(path) => {
                let flags = OpenFlags::CREATE | OpenFlags::EXCLUDE | OpenFlags::WRITE;
                match session.open(path, flags, FileAttributes::empty()).await {
                    // 建完立刻关:不关的话 handle 会一直占着(远端有上限)。
                    Ok(opened) => session.close(opened.handle).await.map(|_| Reply::Done),
                    Err(error) => Err(error),
                }
            }
            RequestKind::Rename { from, to } => session.rename(from, to).await.map(|_| Reply::Done),
        };

        match outcome {
            Ok(reply) => {
                let _ = request.reply.send(Ok(reply));
            }
            Err(error) => {
                // 服务端报的**状态错误**(没有这个路径 / 没权限)只是这一条路径的事,连接还能用;
                // 其余(IO / 超时 / 协议)说明这条连接已经不可靠,丢掉让下次请求重连。
                if !matches!(error, SftpError::Status(_)) {
                    sftp = None;
                }
                let _ = request.reply.send(Err(describe(&error)));
            }
        }
    }

    if let Some(session) = sftp {
        let _ = session.close_session();
    }
}

/// 建连 + 认证 + 开 sftp 子系统。认证复用终端那条路的同一套顺序(agent → 私钥 → 密码)。
struct FsConnection {
    session: SftpSession,
    commit: Option<RawSftpSession>,
    posix_rename: bool,
}
impl std::ops::Deref for FsConnection {
    type Target = SftpSession;
    fn deref(&self) -> &SftpSession {
        &self.session
    }
}

async fn connect_ssh_handle(
    params: &SshParams,
    unlocked_keys: &UnlockedKeys,
) -> Result<client::Handle<ClientHandler>, SshError> {
    let socket = TcpStream::connect((params.host.as_str(), params.port))
        .await
        .map_err(|source| SshError::Connect {
            host: params.host.clone(),
            port: params.port,
            source,
        })?;

    let config = Arc::new(client::Config {
        preferred: crate::compression::preferred(),
        nodelay: true,
        keepalive_interval: Some(KEEPALIVE),
        ..Default::default()
    });
    let handler = ClientHandler::new(
        params.user.clone(),
        params.host.clone(),
        params.port,
        params.host_key,
        params.known_hosts.clone(),
        // 这条连接没人在旁边弹窗 ⇒ 未知主机密钥直接失败(见 `HostKeyPolicy::Ask`)。
        // 实际到不了这里:句柄来自已经建好的终端会话,那时主机密钥已经记进 known_hosts。
        None,
    );
    let mut handle = client::connect_stream(config, socket, handler).await?;

    // 认证进度不进终端(那条连接有自己的进度行):丢掉接收端,发送失败会被静默忽略。
    let (events, _) = futures::channel::mpsc::unbounded();
    let sink = EventSink::non_interactive(events);
    auth::authenticate(&mut handle, params, &sink, Some(unlocked_keys)).await?;
    Ok(handle)
}

async fn connect_browse(
    params: &SshParams,
    unlocked_keys: &UnlockedKeys,
) -> Result<Arc<RawSftpSession>, SshError> {
    let handle = connect_ssh_handle(params, unlocked_keys).await?;
    let channel = handle
        .channel_open_session()
        .await
        .map_err(|error| SshError::ChannelOpen(error.to_string()))?;
    channel
        .request_subsystem(true, "sftp")
        .await
        .map_err(|error| SshError::Sftp(format!("服务端没有提供 sftp 子系统:{error}")))?;
    let raw = RawSftpSession::new(channel.into_stream());
    raw.init()
        .await
        .map_err(|error| SshError::Sftp(error.to_string()))?;
    Ok(Arc::new(raw))
}

async fn connect(
    params: &SshParams,
    unlocked_keys: &UnlockedKeys,
    transfer: bool,
) -> Result<FsConnection, SshError> {
    let handle = connect_ssh_handle(params, unlocked_keys).await?;
    let channel = handle
        .channel_open_session()
        .await
        .map_err(|error| SshError::ChannelOpen(error.to_string()))?;
    channel
        .request_subsystem(true, "sftp")
        .await
        .map_err(|error| SshError::Sftp(format!("服务端没有提供 sftp 子系统:{error}")))?;

    let session = SftpSession::new(channel.into_stream())
        .await
        .map_err(|error| SshError::Sftp(error.to_string()))?;
    // russh-sftp's high-level API does not expose posix-rename. Use a second
    // SFTP channel on the same authenticated transport for the commit only.
    let (commit, posix_rename) = if transfer {
        let channel = handle
            .channel_open_session()
            .await
            .map_err(|error| SshError::ChannelOpen(error.to_string()))?;
        channel
            .request_subsystem(true, "sftp")
            .await
            .map_err(|error| SshError::Sftp(error.to_string()))?;
        let raw = RawSftpSession::new(channel.into_stream());
        let version = raw
            .init()
            .await
            .map_err(|error| SshError::Sftp(error.to_string()))?;
        let supported = version
            .extensions
            .get("posix-rename@openssh.com")
            .is_some_and(|version| version == "1");
        (Some(raw), supported)
    } else {
        (None, false)
    };
    Ok(FsConnection {
        session,
        commit,
        posix_rename,
    })
}

async fn readdir_batch(raw: Arc<RawSftpSession>, handle: SftpHandle) -> Result<Name, SftpError> {
    raw.readdir(handle).await
}

/// 管线化读取目录条目并在后台异步关闭句柄，将常规目录的 SFTP 往返压缩至 2 个 RTT。
async fn read_dir_raw(
    raw: &Arc<RawSftpSession>,
    path: &str,
    max_entries: Option<usize>,
) -> Result<Vec<File>, SftpError> {
    let handle = raw.opendir(path).await?.handle;
    let mut files = Vec::new();
    let mut inflight = FuturesOrdered::new();
    for _ in 0..2 {
        inflight.push_back(readdir_batch(raw.clone(), handle.clone()));
    }
    let mut batches = 0usize;
    let mut eof = false;
    let mut error = None;

    while let Some(result) = inflight.next().await {
        match result {
            Ok(name) => {
                batches += 1;
                files.extend(name.files);
                if max_entries.is_some_and(|limit| files.len() >= limit) {
                    break;
                }
                // 普通目录（≤100 项）第二条在途请求就是 EOF；只有确认跨批后才扩容管线到 4。
                if batches >= 2 {
                    while !eof && inflight.len() < 4 {
                        inflight.push_back(readdir_batch(raw.clone(), handle.clone()));
                    }
                }
            }
            Err(SftpError::Status(status)) if status.status_code == StatusCode::Eof => {
                eof = true;
            }
            Err(err) => {
                error = Some(err);
                break;
            }
        }
    }
    drop(inflight);
    let close_raw = raw.clone();
    tokio::spawn(async move {
        let _ = close_raw.close(handle).await;
    });
    if let Some(err) = error {
        return Err(err);
    }
    Ok(files)
}

async fn read_bounded_file(
    raw: &Arc<RawSftpSession>,
    path: &str,
    limit: usize,
) -> Result<Vec<u8>, SftpError> {
    let handle = raw
        .open(path, OpenFlags::READ, FileAttributes::empty())
        .await?
        .handle;
    let mut data = Vec::new();
    let mut offset = 0u64;
    let mut error = None;
    loop {
        match raw.read(handle.clone(), offset, 32 * 1024).await {
            Ok(chunk) if chunk.data.is_empty() => break,
            Ok(chunk) => {
                offset += chunk.data.len() as u64;
                data.extend_from_slice(&chunk.data);
                if data.len() > limit {
                    error = Some(SftpError::Limited(
                        "project metadata exceeds 256 KiB".into(),
                    ));
                    break;
                }
            }
            Err(SftpError::Status(status)) if status.status_code == StatusCode::Eof => break,
            Err(err) => {
                error = Some(err);
                break;
            }
        }
    }
    let close_raw = raw.clone();
    tokio::spawn(async move {
        let _ = close_raw.close(handle).await;
    });
    if let Some(err) = error {
        return Err(err);
    }
    Ok(data)
}

/// 列一层目录,顺序与本地一致:目录在前、名字不区分大小写。
async fn completion_dir(
    session: &Arc<RawSftpSession>,
    path: &str,
) -> Result<Vec<RemoteEntry>, SftpError> {
    let entries = read_dir_raw(session, path, Some(4096)).await?;
    let mut result = Vec::new();
    for entry in entries.into_iter().take(4096) {
        let name = entry.filename;
        if matches!(name.as_str(), "." | "..") {
            continue;
        }
        let is_dir = if entry.attrs.file_type().is_symlink() {
            session
                .stat(format!("{}/{name}", path.trim_end_matches('/')))
                .await
                .map(|meta| meta.attrs.is_dir())
                .unwrap_or(false)
        } else {
            entry.attrs.is_dir()
        };
        result.push(RemoteEntry {
            name,
            is_dir,
            size: entry.attrs.len(),
        });
    }
    Ok(result)
}

async fn list_dir(
    session: &Arc<RawSftpSession>,
    path: &str,
) -> Result<Vec<RemoteEntry>, SftpError> {
    let entries = read_dir_raw(session, path, None).await?;
    let mut items: Vec<RemoteEntry> = entries
        .into_iter()
        .filter_map(|entry| {
            let name = entry.filename;
            // 有些服务端会把 `.` 与 `..` 也列出来,树里不需要它们。
            if name == "." || name == ".." {
                return None;
            }
            let is_dir = entry.attrs.is_dir();
            Some(RemoteEntry {
                name,
                is_dir,
                // 目录那点大小(4096 之类)没有意义,直接归零,免得界面把它当文件大小显示。
                size: if is_dir { 0 } else { entry.attrs.len() },
            })
        })
        .collect();
    items.sort_by_cached_key(|entry| (!entry.is_dir, entry.name.to_lowercase()));
    Ok(items)
}

/// 把 SFTP 的失败翻译成给用户看的一句话。
///
/// 常见状态码给中文(用户最可能撞上的就是这几个),其余原样透出 —— 宁可露出一句英文,
/// 也不要凭猜测编一个可能误导人的说法。
fn describe(error: &SftpError) -> SshError {
    let text = match error {
        SftpError::Status(status) => match status.status_code {
            StatusCode::NoSuchFile => "远端没有这个路径".to_string(),
            StatusCode::PermissionDenied => "远端拒绝访问这个路径(权限不足)".to_string(),
            StatusCode::NoConnection | StatusCode::ConnectionLost => {
                "与远端的文件系统连接已断开".to_string()
            }
            _ => error.to_string(),
        },
        SftpError::Timeout => "远端文件系统响应超时".to_string(),
        SftpError::IO(_) | SftpError::UnexpectedPacket | SftpError::UnexpectedBehavior(_) => {
            format!("远端文件系统连接异常:{error}")
        }
        SftpError::Limited(_) => format!("远端文件系统超出限制:{error}"),
    };
    SshError::Sftp(text)
}
