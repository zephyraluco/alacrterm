//! SFTP browsing and completion use independent channels on the authenticated
//! session when available. Transfers own their connection to survive tab closure.
//! All three queues run independently on the shared SSH I/O executor.

mod transfer;
mod types;

pub use types::{
    CancelToken, RemoteEntry, RemoteMeta, SessionId, Transfer, TransferEvent, TransferOperation,
    TransferProgress,
};

use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use futures::StreamExt as _;
use futures::channel::mpsc as futures_mpsc;
use futures::channel::oneshot;
use futures::future::BoxFuture;
use futures::stream::FuturesOrdered;

use russh_sftp::client::error::Error as SftpError;
use russh_sftp::client::{RawSftpSession, SftpSession};
use russh_sftp::protocol::{File, FileAttributes, Name, OpenFlags, SftpHandle, StatusCode};

use tokio::sync::mpsc::{Receiver, Sender as TokioSender, channel, error::TrySendError};

use ssh::{SshError, SshParams, SubsystemConnector};

use transfer::serve_transfers;
use types::TransferKind;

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
/// 只是个**句柄**:真正的连接活在后台任务里(见模块文档),所以 `Clone` 只是复制句柄,
/// [`PartialEq`] 比的也是「是不是同一个会话的文件系统」—— 宿主据此判断「当前会话变了没」。
#[derive(Clone)]
pub struct SshFs(Arc<Inner>);

struct Inner {
    /// 这条连接实例的身份（见 [`SessionId`]）。
    id: SessionId,
    connector: SubsystemConnector,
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
    pub fn new(params: SshParams) -> Self {
        Self::from_connector(SubsystemConnector::new(params))
    }

    pub fn from_connector(connector: SubsystemConnector) -> Self {
        Self(Arc::new(Inner {
            id: SessionId::next(),
            connector,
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
        self.0.connector.host()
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

    /// 把请求交给后台任务,拿到一条应答通道;任务还没起(或已失效)就顺手起一个。
    ///
    /// 发送失败意味着任务刚退出:清掉句柄**重试一次**,让「上一次连接断了」不至于让用户
    /// 再点一次才成功。
    fn send(&self, kind: RequestKind) -> oneshot::Receiver<Result<Reply, SshError>> {
        let (reply, receiver) = oneshot::channel();
        let mut request = Request {
            kind,
            reply,
            queued: std::time::Instant::now(),
        };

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
                    let sender = spawn_worker(self.0.connector.clone());
                    *slot = Some(sender.clone());
                    sender
                }
            };
            match sender.try_send(request) {
                Ok(()) => return receiver,
                Err(TrySendError::Full(request)) => {
                    let _ = request
                        .reply
                        .send(Err(SshError::Sftp("请求队列已满，请稍后重试".into())));
                    return receiver;
                }
                // 任务已退出:请求原样还了回来,重起一个任务再发。
                Err(TrySendError::Closed(returned)) => {
                    request = returned;
                    *slot = None;
                }
            }
        }
        // 连起两次都没成:应答通道被丢掉 ⇒ 调用方收到「任务已退出」。
        receiver
    }

    /// 把传输交给**传输 worker**(另一条连接,见模块文档);任务还没起(或已失效)就顺手起一个。
    ///
    /// 与 [`Self::send`] 同一套「发失败就重起一次」的处理。区别是这里**没有应答通道**:
    /// 结果走 [`TransferEvent::Done`],所以任务没起成也不会有回执 —— 而是 `events` 通道
    /// 直接读到 `None`(调用方按「任务已退出」处理)。
    fn send_transfer(&self, kind: TransferKind) -> Transfer {
        let operation = match kind {
            TransferKind::Remove { .. } => TransferOperation::Remove,
            TransferKind::Upload { .. } | TransferKind::UploadOne { .. } => {
                TransferOperation::Upload
            }
            TransferKind::Download { .. } | TransferKind::DownloadOne { .. } => {
                TransferOperation::Download
            }
            TransferKind::Compare { .. } => TransferOperation::Compare,
        };
        let (events, receiver) = futures_mpsc::channel(8);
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
                    let sender = spawn_transfer_worker(self.0.connector.clone());
                    *slot = Some(sender.clone());
                    sender
                }
            };
            match sender.try_send(request) {
                Ok(()) => {
                    return Transfer {
                        operation,
                        events: receiver,
                        cancel,
                    };
                }
                Err(TrySendError::Full(mut request)) => {
                    let _ = request
                        .events
                        .try_send(TransferEvent::Done(Err(SshError::Sftp(
                            "传输队列已满，请稍后重试".into(),
                        ))));
                    break;
                }
                // 任务已退出:请求原样还了回来,重起一个任务再发。
                Err(TrySendError::Closed(returned)) => {
                    request = returned;
                    *slot = None;
                }
            }
        }
        Transfer {
            operation,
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

/// 把应答通道包成 [`BoxFuture`],并套一层「任务没了」的兜底。
fn expect<T: 'static>(
    receiver: oneshot::Receiver<Result<Reply, SshError>>,
    extract: fn(Reply) -> Result<T, SshError>,
) -> BoxFuture<'static, Result<T, SshError>> {
    Box::pin(async move {
        match receiver.await {
            Ok(Ok(reply)) => extract(reply),
            Ok(Err(error)) => Err(error),
            // 任务在答复前就退了(建连崩了 / 进程收尾)。
            Err(_) => Err(SshError::Sftp("远端文件系统线程已退出".to_string())),
        }
    })
}

// ---------------------------------------------------------------- 任务侧

/// 一次请求。
struct Request {
    queued: std::time::Instant,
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
    events: futures_mpsc::Sender<TransferEvent>,
    cancel: CancelToken,
}

impl Drop for TransferRequest {
    fn drop(&mut self) {
        self.cancel.0.finished.store(true, Ordering::Release);
    }
}

/// 起**浏览** worker(任务 + 运行时 + 一条连接),返回它的入口。
fn spawn_worker(connector: SubsystemConnector) -> TokioSender<Request> {
    spawn_queue(move |requests| Box::pin(serve(connector, requests)))
}
fn spawn_transfer_worker(connector: SubsystemConnector) -> TokioSender<TransferRequest> {
    spawn_queue(move |requests| Box::pin(serve_transfers(connector, requests)))
}
// Each session has separate bounded browsing, completion and transfer queues.
const QUEUE_LIMIT: usize = 32;
const CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);
const COMPLETION_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
const BROWSE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

fn spawn_queue<T: Send + 'static>(
    serve: impl FnOnce(Receiver<T>) -> BoxFuture<'static, ()>,
) -> TokioSender<T> {
    let (sender, receiver) = channel(QUEUE_LIMIT);
    match ssh::io_executor() {
        Ok(executor) => {
            executor.spawn(serve(receiver));
        }
        Err(e) => log::warn!("Unable to start SFTP worker: {e}"),
    }
    sender
}

async fn execute(session: &Arc<RawSftpSession>, kind: &RequestKind) -> Result<Reply, SftpError> {
    match kind {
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
            completion_dir(session, path).await.map(Reply::Entries)
        }
        RequestKind::CompletionRead(path) => read_bounded_file(session, path, 256 * 1024)
            .await
            .map(Reply::Bytes),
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
    }
}

async fn serve(connector: SubsystemConnector, mut requests: Receiver<Request>) {
    let mut sftp: Option<Arc<RawSftpSession>> = None;

    while let Some(mut request) = requests.recv().await {
        if request.reply.is_canceled() {
            continue;
        }
        let completion = matches!(
            request.kind,
            RequestKind::CompletionList(_) | RequestKind::CompletionRead(_)
        );
        let budget = if completion {
            COMPLETION_TIMEOUT
        } else {
            BROWSE_TIMEOUT
        };
        if request.queued.elapsed() >= budget {
            let _ = request.reply.send(Err(SshError::Sftp("排队超时".into())));
            continue;
        }
        if sftp.is_none() {
            let timeout = CONNECT_TIMEOUT.min(budget.saturating_sub(request.queued.elapsed()));
            let connection = tokio::select! {
                biased;
                _ = request.reply.cancellation() => continue,
                result = tokio::time::timeout(timeout,connect_browse(&connector)) =>
                    result.unwrap_or_else(|_|Err(SshError::Sftp("SFTP 连接超时".into()))),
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

        let writable = matches!(
            request.kind,
            RequestKind::Mkdir(_) | RequestKind::CreateFile(_) | RequestKind::Rename { .. }
        );
        let remaining = budget.saturating_sub(request.queued.elapsed());
        if remaining.is_zero() {
            let _ = request.reply.send(Err(SshError::Sftp("请求超时".into())));
            continue;
        }
        // Dropping a read may leave an open directory or file handle. Discard
        // only that subsystem channel. Do not cancel an issued mutation on receiver drop or replay it on timeout.
        let outcome = tokio::select! {
            biased;
            _ = request.reply.cancellation(), if !writable => {
                if let Some(old) = sftp.take() { let _ = old.close_session(); }
                continue;
            }
            result = tokio::time::timeout(remaining,execute(session,&request.kind)) =>
                result.unwrap_or(Err(SftpError::Timeout)),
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
    commit: RawSftpSession,
    posix_rename: bool,
}
impl std::ops::Deref for FsConnection {
    type Target = SftpSession;
    fn deref(&self) -> &SftpSession {
        &self.session
    }
}

async fn browse_on(transport: ssh::SubsystemTransport) -> Result<Arc<RawSftpSession>, SshError> {
    let raw = RawSftpSession::new(transport.open("sftp").await?);
    raw.init()
        .await
        .map_err(|e| SshError::Sftp(e.to_string()))?;
    Ok(Arc::new(raw))
}
async fn connect_browse(connector: &SubsystemConnector) -> Result<Arc<RawSftpSession>, SshError> {
    if let Some(active) = connector.active() {
        match browse_on(active).await {
            Ok(session) => return Ok(session),
            Err(error) => log::debug!("Shared SFTP unavailable: {error}"),
        }
    }
    browse_on(connector.dedicated().await?).await
}

async fn connect_transfer(connector: &SubsystemConnector) -> Result<FsConnection, SshError> {
    // Transfer jobs can outlive a terminal tab, including during editor saves.
    let handle = connector.dedicated().await?;
    let session = SftpSession::new(handle.open("sftp").await?)
        .await
        .map_err(|e| SshError::Sftp(e.to_string()))?;
    let (commit, posix_rename) = {
        let raw = RawSftpSession::new(handle.open("sftp").await?);
        let version = raw
            .init()
            .await
            .map_err(|error| SshError::Sftp(error.to_string()))?;
        let supported = version
            .extensions
            .get("posix-rename@openssh.com")
            .is_some_and(|version| version == "1");
        (raw, supported)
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

#[cfg(test)]
mod queue_tests {
    use super::*;

    fn fixture() -> SshFs {
        SshFs::new(SshParams::new("example.invalid", 22, "test"))
    }

    #[tokio::test]
    async fn full_queues_fail_without_replacing_workers_or_leaking_pending_transfers() {
        let fs = fixture();
        let (tx, mut rx) = channel(1);
        *fs.0.worker.lock().unwrap() = Some(tx);
        let first = fs.home_dir();
        assert!(
            fs.list_dir("/")
                .await
                .unwrap_err()
                .to_string()
                .contains("队列已满")
        );
        assert!(
            rx.recv()
                .await
                .unwrap()
                .reply
                .send(Ok(Reply::Home("/home".into())))
                .is_ok()
        );
        assert_eq!(first.await.unwrap(), "/home");
        let (tx, mut rx) = channel(1);
        *fs.0.transfer.lock().unwrap() = Some(tx);
        let _first = fs.download_one("a", "a");
        let mut rejected = fs.download_one("b", "b");
        assert!(matches!(
            rejected.events.next().await,
            Some(TransferEvent::Done(Err(SshError::Sftp(_))))
        ));
        drop(rx.recv().await.unwrap());
        assert!(!fs.has_pending_transfers());
    }

    #[tokio::test]
    async fn expired_request_does_not_connect() {
        let (tx, rx) = channel(1);
        let (reply, result) = oneshot::channel();
        tx.try_send(Request {
            kind: RequestKind::CompletionList("/".into()),
            reply,
            queued: std::time::Instant::now() - COMPLETION_TIMEOUT,
        })
        .unwrap();
        drop(tx);
        serve(fixture().0.connector.clone(), rx).await;
        assert!(matches!(result.await.unwrap(),Err(SshError::Sftp(s)) if s.contains("排队超时")));
    }

    #[tokio::test]
    async fn abandoned_handshake_releases_queue_for_next_request() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let fs = SshFs::new(SshParams::new(
            "127.0.0.1",
            listener.local_addr().unwrap().port(),
            "test",
        ));
        let first = fs.home_dir();
        let deadline = std::time::Duration::from_secs(3);
        let _stalled = tokio::time::timeout(deadline, listener.accept())
            .await
            .unwrap()
            .unwrap();
        drop(first);
        let _second = fs.home_dir();
        let _new = tokio::time::timeout(deadline, listener.accept())
            .await
            .unwrap()
            .unwrap();
    }
}
