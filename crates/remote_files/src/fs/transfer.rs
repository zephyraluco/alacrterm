use std::io;
use std::path::{Path, PathBuf};

use futures::channel::mpsc as futures_mpsc;
use russh_sftp::client::SftpSession;
use russh_sftp::client::error::Error as SftpError;
use russh_sftp::protocol::{FileAttributes, OpenFlags, Packet, StatusCode};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::sync::mpsc::Receiver;

use ssh::SshError;
use ssh::SubsystemConnector;

use super::{
    CHUNK, CancelToken, FsConnection, PROGRESS_STEP, TransferEvent, TransferKind, TransferProgress,
    TransferRequest, connect_transfer, describe,
};

// ---------------------------------------------------------------- 传输

/// 传输失败:`describe` 那句话 + **这条连接还能不能用**。
///
/// 与浏览那侧的判据一致(见 `serve`):服务端报的**状态错误**(没有这个路径 / 没权限)只是
/// 这一条路径的事,连接还能用;其余(IO / 超时 / 协议)说明连接已经不可靠,丢掉让下次重连。
struct TransferFailure {
    error: SshError,
    fatal: bool,
}

impl TransferFailure {
    /// 直接来自 [`SftpSession`] 的错误。
    fn from_sftp(error: SftpError) -> Self {
        let fatal = !matches!(error, SftpError::Status(_));
        Self {
            error: describe(&error),
            fatal,
        }
    }

    /// 来自 [`russh_sftp::client::fs::File`] 那套 `io::Error` 的错误。
    ///
    /// `io::Error` 里裹着的多半还是 SFTP 的错误(打开 / 读到的那条路就是 `io::Error::new`
    /// 把原错误当 source 存着)⇒ 裹着的就按 SFTP 那套措辞翻译;没裹着的(写失败那种只存了
    /// 服务端的一句话)原样透出,并按「连接不可靠」处理。
    fn from_io(error: io::Error) -> Self {
        match error
            .get_ref()
            .and_then(|inner| inner.downcast_ref::<SftpError>())
        {
            Some(inner) => Self {
                error: describe(inner),
                fatal: !matches!(inner, SftpError::Status(_)),
            },
            None => Self {
                error: SshError::Sftp(error.to_string()),
                fatal: true,
            },
        }
    }

    /// 本地那头的 IO 失败(打不开源文件 / 写不了目标文件);与远端连接无关。
    fn local(error: io::Error) -> Self {
        Self {
            error: SshError::Sftp(format!("本地文件出错:{error}")),
            fatal: false,
        }
    }

    fn cancelled() -> Self {
        Self {
            error: SshError::Cancelled,
            fatal: false,
        }
    }
}

/// 传输 worker 主循环:按需建**第二条** SFTP 连接,然后一个传输一个传输地跑。
///
/// 一次只跑一个(天然排队,不至于把链路打满);取消靠共享的 [`CancelToken`],不需要这条
/// 被占住的通道(见模块文档)。
pub(super) async fn serve_transfers(
    connector: SubsystemConnector,
    mut requests: Receiver<TransferRequest>,
) {
    let mut sftp: Option<FsConnection> = None;

    while let Some(mut request) = requests.recv().await {
        if sftp.is_none() {
            let connection = tokio::select! {
                biased;
                _ = request.cancel.cancelled() => Err(SshError::Cancelled),
                result = tokio::time::timeout(super::CONNECT_TIMEOUT, connect_transfer(&connector)) =>
                    result.unwrap_or_else(|_|Err(SshError::Sftp("传输连接超时".into()))),
            };
            match connection {
                Ok(session) => sftp = Some(session),
                Err(error) => {
                    let _ = request.events.try_send(TransferEvent::Done(Err(error)));
                    continue;
                }
            }
        }
        let session = sftp.as_ref().expect("上面刚确认过");

        // futures mpsc reserves one slot per sender. Keep the original sender
        // exclusively for Done, even if the UI stops draining progress.
        let outcome = run_transfer(
            &request.kind,
            session,
            &mut request.events.clone(),
            &request.cancel,
        )
        .await;
        if let Err(failure) = &outcome
            && failure.fatal
        {
            sftp = None;
        }
        let _ = request.events.try_send(TransferEvent::Done(
            outcome.map_err(|failure| failure.error),
        ));
    }

    if let Some(session) = sftp {
        let _ = session.close().await;
    }
}

/// 跑一次传输。先把要传的东西摊成清单再开传 ⇒ 进度条一开始就知道总数 / 总字节数。
async fn run_transfer(
    kind: &TransferKind,
    session: &FsConnection,
    events: &mut futures_mpsc::Sender<TransferEvent>,
    cancel: &CancelToken,
) -> Result<(), TransferFailure> {
    // 删除不搬字节,所以在「摊清单 + Job 循环」那套之前就分出去(它自己那套清单是
    // 「先子后父」,与上传 / 下载完全相反,合在一起只会互相干扰)。
    if let TransferKind::Remove { path, is_dir } = kind {
        return remove_tree(session, path, *is_dir, events, cancel).await;
    }

    if let TransferKind::Compare {
        path,
        size,
        digest,
        matched,
    } = kind
    {
        use sha2::Digest as _;
        return tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(TransferFailure::cancelled()),
            result = async {
                let meta = session.metadata(path.as_str()).await.map_err(TransferFailure::from_sftp)?;
                if meta.is_dir() || meta.size.is_some_and(|len|len != *size) { return Ok(()); }
                let mut file = session.open(path.as_str()).await.map_err(TransferFailure::from_sftp)?;
                let mut hash = sha2::Sha256::new();
                let mut buffer = vec![0;CHUNK];
                let mut received = 0u64;
                loop {
                    let n = file.read(&mut buffer).await.map_err(TransferFailure::from_io)?;
                    if n == 0 {break;}
                    received += n as u64;
                    if received > *size { return Ok(()); }
                    hash.update(&buffer[..n]);
                }
                matched.store(received == *size && hash.finalize()[..] == digest[..], std::sync::atomic::Ordering::Release);
                Ok(())
            } => result,
        };
    }

    let uploading = matches!(
        kind,
        TransferKind::Upload { .. } | TransferKind::UploadOne { .. }
    );
    let jobs = tokio::select! {
        biased;
        _ = cancel.cancelled() => return Err(TransferFailure::cancelled()),
        jobs = async { Ok::<_, TransferFailure>(match kind {
        TransferKind::Upload { locals, remote_dir } => collect_uploads(locals, remote_dir)?,
        TransferKind::Download { remotes, local_dir } => {
            collect_downloads(session, remotes, local_dir).await?
        }
        TransferKind::DownloadOne { remote, local_file } => {
            let meta = session
                .metadata(remote.as_str())
                .await
                .map_err(TransferFailure::from_sftp)?;
            vec![Job {
                source: remote.clone(),
                target: local_file.clone(),
                size: meta.size,
                is_dir: false,
            }]
        }
        // 单个文件写回:清单就一项(来源 = 本地那份,目标 = 调用方给全的远端路径)。
        TransferKind::UploadOne {
            local_file,
            remote_file,
        } => {
            let meta = std::fs::metadata(local_file).map_err(TransferFailure::local)?;
            vec![Job {
                source: local_file.to_string_lossy().into_owned(),
                target: PathBuf::from(remote_file),
                size: Some(meta.len()),
                is_dir: false,
            }]
        }
        // 删除在函数开头就分流走了 —— 它没有「搬字节」的清单。
        TransferKind::Compare { .. } | TransferKind::Remove { .. } => unreachable!("删除不会走到 Job 清单这一路"),
        }) } => jobs?,
    };

    let mut reporter = Reporter::new(events, cancel, &jobs);
    for job in &jobs {
        reporter.begin(&job.label())?;
        if job.is_dir {
            // 上传:在远端建;下载:在本地建。
            if uploading {
                ensure_remote_dir(session, &job.target).await?;
            } else {
                tokio::fs::create_dir_all(&job.target)
                    .await
                    .map_err(TransferFailure::local)?;
            }
        } else if uploading {
            upload_file(session, Path::new(&job.source), &job.target, &mut reporter).await?;
        } else {
            download_file(
                session,
                job,
                matches!(kind, TransferKind::DownloadOne { .. }),
                &mut reporter,
            )
            .await?;
        }
        reporter.finish(job.is_dir)?;
    }
    Ok(())
}

/// 远端路径拼接(远端一律 POSIX 的 `/`)。
fn join_dir(dir: &str, name: &str) -> String {
    format!("{}/{}", dir.trim_end_matches('/'), name)
}

/// 传输清单里的一项。`source` / `target` 的含义按方向反过来(上传:本地→远端)。
struct Job {
    source: String,
    target: PathBuf,
    /// 字节数;目录为 0。
    size: Option<u64>,
    is_dir: bool,
}

impl Job {
    /// 进度行里显示的名字(取源那头的最后一段:上传看本地名,下载看远端名)。
    fn label(&self) -> String {
        self.source
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(&self.source)
            .to_string()
    }
}

/// 把本地的这些路径(目录递归)摊成上传清单,`remote_dir` 是远端的目标目录。
///
/// 用栈做深度优先,**入栈顺序保证父目录排在子目录前面**(建目录要先有父目录)。
fn collect_uploads(locals: &[PathBuf], remote_dir: &str) -> Result<Vec<Job>, TransferFailure> {
    let mut jobs = Vec::new();
    let mut stack: Vec<(PathBuf, String)> = Vec::new();
    for local in locals {
        let name = local
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| local.to_string_lossy().into_owned());
        stack.push((local.clone(), join_dir(remote_dir, &name)));
    }
    stack.reverse();
    while let Some((local, remote)) = stack.pop() {
        let link = std::fs::symlink_metadata(&local).map_err(TransferFailure::local)?;
        let is_symlink = link.file_type().is_symlink();
        // 符号链接指向哪里要单独问一次(上面那个问的是链接本身)。
        let meta = if is_symlink {
            std::fs::metadata(&local).unwrap_or(link)
        } else {
            link
        };
        if meta.is_dir() {
            if is_symlink {
                // ⚠️ 指向目录的符号链接**不递归**:指回上层目录的链接会让遍历转不出来。
                log::debug!("跳过指向目录的符号链接(不递归):{}", local.display());
                continue;
            }
            jobs.push(Job {
                source: local.to_string_lossy().into_owned(),
                target: PathBuf::from(&remote),
                size: Some(0),
                is_dir: true,
            });
            let mut nested: Vec<(PathBuf, String)> = Vec::new();
            for child in std::fs::read_dir(&local).map_err(TransferFailure::local)? {
                let child = child.map_err(TransferFailure::local)?;
                let name = child.file_name().to_string_lossy().into_owned();
                nested.push((child.path(), join_dir(&remote, &name)));
            }
            // 读目录的顺序不保证稳定,排一下让「第 n/m 个」看着是有序的。
            nested.sort_by(|a, b| a.1.cmp(&b.1));
            stack.extend(nested.into_iter().rev());
        } else {
            jobs.push(Job {
                source: local.to_string_lossy().into_owned(),
                target: PathBuf::from(&remote),
                size: Some(meta.len()),
                is_dir: false,
            });
        }
    }
    Ok(jobs)
}

/// 把远端的这些路径(目录递归)摊成下载清单,`local_dir` 是本地的目标目录。
async fn collect_downloads(
    session: &SftpSession,
    remotes: &[String],
    local_dir: &Path,
) -> Result<Vec<Job>, TransferFailure> {
    let mut jobs = Vec::new();
    let mut stack: Vec<(String, PathBuf)> = Vec::new();
    for remote in remotes {
        let name = remote
            .rsplit('/')
            .find(|name| !name.is_empty())
            .unwrap_or(remote.as_str());
        stack.push((remote.clone(), local_dir.join(name)));
    }
    // 与上传同一条理由:让父目录先出栈。
    stack.reverse();
    while let Some((remote, local)) = stack.pop() {
        let meta = session
            .metadata(remote.as_str())
            .await
            .map_err(TransferFailure::from_sftp)?;
        if meta.is_dir() {
            jobs.push(Job {
                source: remote.clone(),
                target: local.clone(),
                size: Some(0),
                is_dir: true,
            });
            let mut nested: Vec<(String, PathBuf)> = Vec::new();
            for entry in session
                .read_dir(remote.as_str())
                .await
                .map_err(TransferFailure::from_sftp)?
            {
                let name = entry.file_name();
                if name == "." || name == ".." {
                    continue;
                }
                nested.push((join_dir(&remote, &name), local.join(name)));
            }
            nested.sort_by(|a, b| a.0.cmp(&b.0));
            stack.extend(nested.into_iter().rev());
        } else {
            jobs.push(Job {
                source: remote.clone(),
                target: local,
                size: meta.size,
                is_dir: false,
            });
        }
    }
    Ok(jobs)
}

/// 进度上报。攒够 [`PROGRESS_STEP`] 才发一次,免得每个分块都惊动一次界面。
struct Reporter<'a> {
    events: &'a mut futures_mpsc::Sender<TransferEvent>,
    cancel: &'a CancelToken,
    files_total: u64,
    bytes_total: u64,
    files_done: u64,
    bytes_done: u64,
    /// 上次上报时的字节数。
    reported: u64,
    label: String,
}

impl<'a> Reporter<'a> {
    fn new(
        events: &'a mut futures_mpsc::Sender<TransferEvent>,
        cancel: &'a CancelToken,
        jobs: &[Job],
    ) -> Self {
        Self {
            events,
            cancel,
            files_total: jobs.iter().filter(|job| !job.is_dir).count() as u64,
            bytes_total: jobs.iter().filter_map(|job| job.size).sum(),
            files_done: 0,
            bytes_done: 0,
            reported: 0,
            label: String::new(),
        }
    }

    /// 取消检查。
    fn check(&self) -> Result<(), TransferFailure> {
        if self.cancel.is_cancelled() {
            return Err(TransferFailure::cancelled());
        }
        Ok(())
    }

    /// 开始传一个条目:无条件报一次(至少让进度行的名字立刻变过来)。
    fn begin(&mut self, label: &str) -> Result<(), TransferFailure> {
        self.check()?;
        self.label = label.to_string();
        self.report()
    }

    /// 又搬过去 `n` 字节;攒够 [`PROGRESS_STEP`] 就报一次。
    fn advance(&mut self, n: u64) -> Result<(), TransferFailure> {
        self.bytes_done += n;
        self.check()?;
        if self.bytes_done - self.reported >= PROGRESS_STEP {
            self.report()?;
        }
        Ok(())
    }

    /// 一个条目走完了。⚠️ **目录不计入「第 n/m 个」** —— `files_total` 只数文件,两边口径
    /// 必须一致,否则「3/2 个」会露到界面上。
    fn finish(&mut self, is_dir: bool) -> Result<(), TransferFailure> {
        if !is_dir {
            self.files_done += 1;
        }
        self.check()?;
        self.report()
    }

    /// 发一次进度。发不出去 = 宿主把 `events` 丢了(窗口关了 / 行被取消了)⇒ 按取消算。
    fn report(&mut self) -> Result<(), TransferFailure> {
        let progress = TransferProgress {
            label: self.label.clone(),
            files_done: self.files_done,
            files_total: self.files_total,
            bytes_done: self.bytes_done,
            bytes_total: self.bytes_total,
        };
        self.reported = self.bytes_done;
        report_progress(self.events, progress)
    }
}

fn report_progress(
    events: &mut futures_mpsc::Sender<TransferEvent>,
    progress: TransferProgress,
) -> Result<(), TransferFailure> {
    match events.try_send(TransferEvent::Progress(progress)) {
        Ok(()) => Ok(()),
        Err(error) if error.is_full() => Ok(()),
        Err(_) => Err(TransferFailure::cancelled()),
    }
}

#[tokio::test]
async fn stalled_progress_consumer_still_receives_completion() {
    use futures::StreamExt;
    let (mut done, mut rx) = futures_mpsc::channel(1);
    let mut progress = done.clone();
    for i in 0..100 {
        assert!(
            report_progress(
                &mut progress,
                TransferProgress {
                    label: String::new(),
                    files_done: i,
                    files_total: 100,
                    bytes_done: 0,
                    bytes_total: 0
                }
            )
            .is_ok()
        );
    }
    done.try_send(TransferEvent::Done(Ok(()))).unwrap();
    drop(progress);
    drop(done);
    let events = rx.by_ref().collect::<Vec<_>>().await;
    assert!(events.len() <= 3);
    assert!(matches!(events.last(), Some(TransferEvent::Done(Ok(())))));
}

/// 删除一棵树(或者一个文件):先把要删的摊成清单,再一个个删。
///
/// 摊清单是为了两件事:**进度有个总数**(与上传 / 下载同一种体验:界面能显示「3/12 个」),
/// 以及**每删一个都能看一眼取消标志**(删一棵大树可能跑很久,不能不给用户留退路)。
async fn remove_tree(
    session: &SftpSession,
    path: &str,
    is_dir: bool,
    events: &mut futures_mpsc::Sender<TransferEvent>,
    cancel: &CancelToken,
) -> Result<(), TransferFailure> {
    let mut targets: Vec<(String, bool)> = Vec::new();
    collect_removals(session, path, is_dir, &mut targets, cancel).await?;

    let label = path.rsplit('/').next().unwrap_or(path).to_string();
    let total = targets.len() as u64;
    for (ix, (target, is_dir)) in targets.iter().enumerate() {
        if cancel.is_cancelled() {
            return Err(TransferFailure::cancelled());
        }
        let outcome = if *is_dir {
            session.remove_dir(target).await
        } else {
            session.remove_file(target).await
        };
        outcome.map_err(TransferFailure::from_sftp)?;
        // 发不出去 = 宿主把行收掉了(取消了)⇒ 按取消算。
        report_progress(
            events,
            TransferProgress {
                label: label.clone(),
                files_done: ix as u64 + 1,
                files_total: total,
                bytes_done: 0,
                bytes_total: 0,
            },
        )?;
    }
    Ok(())
}

/// 递归摊出要删的清单:深度优先,**子在前、父在后**。
///
/// ⚠️ 顺序不能反:目录要等它空了才删得掉,服务端会拿 `DIR_NOT_EMPTY` 拒绝。
/// ⚠️ **符号链接不跟进去**:`read_dir` 对链接报的是它**指向**的类型,照着递归会把链接那头
/// 的东西删掉。所以链接本身按「一个文件」处理(只摘链接)。
async fn collect_removals(
    session: &SftpSession,
    path: &str,
    is_dir: bool,
    out: &mut Vec<(String, bool)>,
    cancel: &CancelToken,
) -> Result<(), TransferFailure> {
    if !is_dir {
        out.push((path.to_string(), false));
        return Ok(());
    }
    let entries = session
        .read_dir(path)
        .await
        .map_err(TransferFailure::from_sftp)?;
    for entry in entries {
        let name = entry.file_name();
        // 有些服务端会把 `.` 与 `..` 也列出来 —— 删它们等于删自己和父目录。
        if name == "." || name == ".." {
            continue;
        }
        if cancel.is_cancelled() {
            return Err(TransferFailure::cancelled());
        }
        let file_type = entry.file_type();
        let child = join_path(path, &name);
        if file_type.is_symlink() {
            out.push((child, false));
        } else {
            Box::pin(collect_removals(
                session,
                &child,
                file_type.is_dir(),
                out,
                cancel,
            ))
            .await?;
        }
    }
    // 子都排好了,才轮到目录自己。
    out.push((path.to_string(), true));
    Ok(())
}

/// 在远端路径后面接一个名字(两边都是 POSIX 路径)。与界面那边的 `join_dir` 同一套规则。
fn join_path(dir: &str, name: &str) -> String {
    format!("{}/{}", dir.trim_end_matches('/'), name)
}

/// 远端建目录;已经有了就直接用(往已有目录里上传是常态)。
async fn ensure_remote_dir(session: &SftpSession, dir: &Path) -> Result<(), TransferFailure> {
    let dir = remote_path(dir);
    if session
        .try_exists(dir.as_str())
        .await
        .map_err(TransferFailure::from_sftp)?
    {
        return Ok(());
    }
    session
        .create_dir(dir.as_str())
        .await
        .map_err(TransferFailure::from_sftp)
}

/// 本地路径拼出来的远端路径:`PathBuf` 在 Windows 上会用 `\`,远端只认 `/`。
fn remote_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// 本地文件 → 远端路径,分块搬,每块都查一次取消。
async fn upload_file(
    session: &FsConnection,
    local: &Path,
    remote: &Path,
    reporter: &mut Reporter<'_>,
) -> Result<(), TransferFailure> {
    let mut source = tokio::fs::File::open(local)
        .await
        .map_err(TransferFailure::local)?;
    reporter.check()?;
    let original = remote_path(remote);
    let metadata = match session.symlink_metadata(original.clone()).await {
        Ok(meta) => Some(meta),
        Err(SftpError::Status(status)) if status.status_code == StatusCode::NoSuchFile => None,
        Err(error) => return Err(TransferFailure::from_sftp(error)),
    };
    // Follow the document's symlink, preserving the link itself on save.
    let destination = if metadata
        .as_ref()
        .is_some_and(|meta| meta.file_type().is_symlink())
    {
        session
            .canonicalize(original)
            .await
            .map_err(TransferFailure::from_sftp)?
    } else {
        original
    };
    let metadata = if metadata
        .as_ref()
        .is_some_and(|meta| meta.file_type().is_symlink())
    {
        Some(
            session
                .metadata(destination.clone())
                .await
                .map_err(TransferFailure::from_sftp)?,
        )
    } else {
        metadata
    };
    let parent =
        destination.rsplit_once('/').map_or(
            ".",
            |(parent, _)| if parent.is_empty() { "/" } else { parent },
        );
    let temporary = format!(
        "{}/.alacrterm-upload-{:032x}.tmp",
        parent.trim_end_matches('/'),
        rand::random::<u128>()
    );
    let mut attrs = FileAttributes::empty();
    attrs.permissions = metadata
        .as_ref()
        .and_then(|meta| meta.permissions)
        .map(|mode| mode & 0o7777);
    let mut target = session
        .open_with_flags_and_attributes(
            temporary.clone(),
            OpenFlags::CREATE | OpenFlags::EXCLUDE | OpenFlags::WRITE,
            attrs,
        )
        .await
        .map_err(TransferFailure::from_sftp)?;

    let cancel = reporter.cancel.clone();
    let result = tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(TransferFailure::cancelled()),
        result = async {
    let mut buffer = vec![0u8; CHUNK];
    loop {
        let read = source
            .read(&mut buffer)
            .await
            .map_err(TransferFailure::local)?;
        if read == 0 {
            break;
        }
        target
            .write_all(&buffer[..read])
            .await
            .map_err(TransferFailure::from_io)?;
        reporter.advance(read as u64)?;
    }
            reporter.check()
        } => result,
    };
    // Close outstanding writes before removing the incomplete destination.
    let closed = tokio::time::timeout(std::time::Duration::from_secs(5), target.close())
        .await
        .map_err(|_| {
            TransferFailure::from_io(io::Error::new(
                io::ErrorKind::TimedOut,
                "SFTP close timed out",
            ))
        })
        .and_then(|result| result.map_err(TransferFailure::from_io));
    let result = result.and(closed).and_then(|()| reporter.check());
    let result = match result {
        Ok(()) => {
            // Once commit starts, await its result even if cancellation arrives.
            // Never remove the destination or roll it back after a successful rename.
            async {
                if let Some(mode) = metadata.as_ref().and_then(|meta| meta.permissions) {
                    let mut attrs = FileAttributes::empty();
                    attrs.permissions = Some(mode & 0o7777);
                    session
                        .set_metadata(temporary.clone(), attrs)
                        .await
                        .map_err(TransferFailure::from_sftp)?;
                }
                reporter.check()?;
                commit_upload(session, &temporary, &destination).await
            }
            .await
        }
        Err(error) => Err(error),
    };
    if result.is_err() {
        let removed = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            session.remove_file(temporary.clone()),
        )
        .await;
        if !matches!(removed, Ok(Ok(()))) {
            log::warn!("无法清理未完成的远端传输临时文件: {temporary}");
        }
    }
    result
}

/// Commit using OpenSSH's atomic overwrite extension when advertised. A server
/// without it may reject replacement; never fall back to deleting the original.
async fn commit_upload(
    session: &FsConnection,
    temporary: &str,
    destination: &str,
) -> Result<(), TransferFailure> {
    if !session.posix_rename {
        return session
            .rename(temporary, destination)
            .await
            .map_err(TransferFailure::from_sftp);
    }
    let mut data = Vec::new();
    for path in [temporary, destination] {
        data.extend_from_slice(&(path.len() as u32).to_be_bytes());
        data.extend_from_slice(path.as_bytes());
    }
    match session
        .commit
        .extended("posix-rename@openssh.com", data)
        .await
    {
        Ok(Packet::Status(status)) if status.status_code == StatusCode::Ok => Ok(()),
        Ok(Packet::Status(status)) => Err(TransferFailure::from_sftp(SftpError::Status(status))),
        Ok(_) => Err(TransferFailure::from_sftp(SftpError::UnexpectedPacket)),
        Err(error) => Err(TransferFailure::from_sftp(error)),
    }
}

/// 远端路径 → 本地文件,分块搬,每块都查一次取消。
async fn download_file(
    session: &SftpSession,
    job: &Job,
    replace: bool,
    reporter: &mut Reporter<'_>,
) -> Result<(), TransferFailure> {
    let destination = download_destination(&job.target, replace).map_err(TransferFailure::local)?;
    let local = destination.as_path();
    let mut source = session
        .open(job.source.as_str())
        .await
        .map_err(TransferFailure::from_sftp)?;
    let parent = local
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    tokio::fs::create_dir_all(parent)
        .await
        .map_err(TransferFailure::local)?;
    let (file, staged) = tempfile::Builder::new()
        .prefix(".alacrterm-download-")
        .tempfile_in(parent)
        .map_err(TransferFailure::local)?
        .into_parts();
    let mut target = tokio::fs::File::from_std(file);
    let mut received = 0;
    let cancel = reporter.cancel.clone();
    let result = tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(TransferFailure::cancelled()),
        result = async {
    let mut buffer = vec![0u8; CHUNK];
    loop {
        let read = source
            .read(&mut buffer)
            .await
            .map_err(TransferFailure::from_io)?;
        if read == 0 {
            break;
        }
        target
            .write_all(&buffer[..read])
            .await
            .map_err(TransferFailure::local)?;
        received += read as u64;
        reporter.advance(read as u64)?;
    }
            reporter.check()
        } => result,
    };
    // Tokio file writes may still be executing on a blocking worker after cancellation.
    // Flush before closing/removing the handle, including on Windows.
    let flushed = target.flush().await.map_err(TransferFailure::local);
    let result = result.and(flushed).and_then(|()| reporter.check());
    drop(target);
    result?;
    if !download_size_matches(&job.source, job.size, received) {
        return Err(TransferFailure::local(std::io::Error::other(
            "Download size changed",
        )));
    }
    reporter.check()?;
    commit_download(staged, local, replace).map_err(TransferFailure::local)
}

// SFTP has no flag for generated files. Linux pseudo-files commonly report
// zero or a fixed page size, so EOF is authoritative for these streams.
fn download_size_matches(path: &str, size: Option<u64>, received: u64) -> bool {
    matches!(size, None | Some(0))
        || path.starts_with("/proc/")
        || path.starts_with("/sys/")
        || size == Some(received)
}

#[test]
fn download_accepts_generated_files_but_rejects_short_regular_reads() {
    assert!(download_size_matches("/proc/version", Some(0), 123));
    assert!(download_size_matches(
        "/sys/kernel/uevent_seqnum",
        Some(4096),
        8
    ));
    assert!(download_size_matches("unknown", None, 8));
    assert!(!download_size_matches("ordinary", Some(10), 8));
}

fn download_destination(path: &Path, replace: bool) -> io::Result<PathBuf> {
    if replace {
        match std::fs::symlink_metadata(path) {
            Ok(meta) if meta.is_symlink() => return path.canonicalize(),
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(path.to_owned())
}

#[cfg(unix)]
#[test]
fn download_follows_only_explicit_destination_links() {
    let dir = tempfile::tempdir().unwrap();
    let original = dir.path().join("target");
    let link = dir.path().join("link");
    std::fs::write(&original, b"old").unwrap();
    std::os::unix::fs::symlink("target", &link).unwrap();
    assert_eq!(download_destination(&link, false).unwrap(), link);
    let resolved = download_destination(&link, true).unwrap();
    let staged = tempfile::NamedTempFile::new_in(resolved.parent().unwrap()).unwrap();
    std::fs::write(staged.path(), b"new").unwrap();
    commit_download(staged.into_temp_path(), &resolved, true).unwrap();
    assert!(link.is_symlink());
    assert_eq!(std::fs::read(&original).unwrap(), b"new");
    std::fs::remove_file(original).unwrap();
    assert!(download_destination(&link, true).is_err());
}

fn commit_download(
    mut staged: tempfile::TempPath,
    local: &Path,
    replace: bool,
) -> std::io::Result<()> {
    if replace {
        #[cfg(unix)]
        match std::fs::symlink_metadata(local) {
            Ok(meta) if meta.is_file() => {
                use std::os::unix::fs::PermissionsExt as _;
                // Preserve access bits without granting setuid/setgid to downloaded code.
                let mode = meta.permissions().mode() & 0o777;
                std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(mode))?;
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        return staged.persist(local).map_err(|e| e.error);
    }
    let mut candidate = local.to_owned();
    for n in 1..=1000 {
        match staged.persist_noclobber(&candidate) {
            Ok(()) => return Ok(()),
            Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists && n < 1000 => {
                staged = e.path
            }
            Err(e) => return Err(e.error),
        }
        let mut name = local.file_stem().unwrap_or_default().to_owned();
        name.push(format!(" ({n})"));
        if let Some(ext) = local.extension() {
            name.push(".");
            name.push(ext);
        }
        candidate = local.with_file_name(name);
    }
    unreachable!()
}

#[cfg(unix)]
#[test]
fn download_replacement_preserves_access_bits() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tool");
    std::fs::write(&path, b"old").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o750)).unwrap();
    let temp = tempfile::NamedTempFile::new_in(dir.path()).unwrap();
    std::fs::write(temp.path(), b"new").unwrap();
    commit_download(temp.into_temp_path(), &path, true).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"new");
    assert_eq!(
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
        0o750
    );
}

#[test]
fn download_collision_preserves_original() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.txt");
    std::fs::write(&path, b"old").unwrap();
    let temp = tempfile::NamedTempFile::new_in(dir.path()).unwrap();
    std::fs::write(temp.path(), b"new").unwrap();
    commit_download(temp.into_temp_path(), &path, false).unwrap();
    assert_eq!(std::fs::read(path).unwrap(), b"old");
    assert_eq!(std::fs::read(dir.path().join("a (1).txt")).unwrap(), b"new");
}

#[cfg(all(test, unix))]
mod staged_upload_tests {
    use super::*;
    use russh_sftp::client::RawSftpSession;
    use std::os::{fd::OwnedFd, unix::net::UnixStream};
    use std::process::{Child, Command, Stdio};
    struct Server(Child);
    impl Drop for Server {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    fn server(program: &Path) -> (tokio::net::UnixStream, Server) {
        let (client, peer) = UnixStream::pair().unwrap();
        let child = Command::new(program)
            .stdin(Stdio::from(OwnedFd::from(peer.try_clone().unwrap())))
            .stdout(Stdio::from(OwnedFd::from(peer)))
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        client.set_nonblocking(true).unwrap();
        (
            tokio::net::UnixStream::from_std(client).unwrap(),
            Server(child),
        )
    }
    #[tokio::test]
    async fn openssh_atomic_overwrite_and_unsupported_commit_preserve_documents() {
        let program = std::env::var_os("ALACRTERM_TEST_SFTP_SERVER")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/usr/lib/openssh/sftp-server"));
        if !program.is_file() {
            return;
        }
        let (stream, _server) = server(&program);
        let session = SftpSession::new(stream).await.unwrap();
        let (stream, _commit_server) = server(&program);
        let raw = RawSftpSession::new(stream);
        let version = raw.init().await.unwrap();
        assert_eq!(
            version
                .extensions
                .get("posix-rename@openssh.com")
                .map(String::as_str),
            Some("1")
        );
        let mut connection = FsConnection {
            session,
            commit: raw,
            posix_rename: true,
        };
        let root = std::env::temp_dir().join(format!(
            "alacrterm-openssh-save-{:032x}",
            rand::random::<u128>()
        ));
        std::fs::create_dir(&root).unwrap();
        let source = root.join("source.txt");
        let destination = root.join("document.txt");
        std::fs::write(&source, b"new document").unwrap();
        std::fs::write(&destination, b"old document").unwrap();
        let kind = TransferKind::UploadOne {
            local_file: source.clone(),
            remote_file: destination.to_string_lossy().into_owned(),
        };
        let (mut events, _receiver) = futures_mpsc::channel(8);
        run_transfer(&kind, &connection, &mut events, &CancelToken::default())
            .await
            .unwrap_or_else(|failure| panic!("{}", failure.error));
        assert_eq!(std::fs::read(&destination).unwrap(), b"new document");
        // OpenSSH's standard v3 rename rejects existing destinations. The
        // fallback must report failure without unlinking the old document.
        connection.posix_rename = false;
        std::fs::write(&source, b"must not replace").unwrap();
        assert!(
            run_transfer(&kind, &connection, &mut events, &CancelToken::default())
                .await
                .is_err()
        );
        assert_eq!(std::fs::read(&destination).unwrap(), b"new document");
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 2);
        std::fs::remove_dir_all(root).unwrap();
    }
}
