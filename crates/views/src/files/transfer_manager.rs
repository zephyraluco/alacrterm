use std::collections::HashMap;
use std::path::PathBuf;

use futures::StreamExt as _;
use gpui::{AsyncApp, Context, EventEmitter, SharedString, WeakEntity};
use remote_files::{SessionId, SshError, SshFs, Transfer, TransferEvent, TransferProgress};

/// 远端文件下载到本地缓存后的交付信息，由应用层路由到编辑器或系统默认程序。
#[derive(Clone)]
pub struct DownloadedFile {
    pub name: SharedString,
    pub host: String,
    pub remote_path: String,
    pub session: SessionId,
    pub local_path: PathBuf,
    pub lease: foundation::file_cache::CacheLease,
    pub size: u64,
    pub fs: SshFs,
}

pub enum TransferDone {
    OpenFile(DownloadedFile),
    Nothing,
}

pub struct TransferCompleted {
    pub session: SessionId,
    pub label: SharedString,
    pub result: Result<(), SshError>,
    pub refresh: Option<String>,
    pub done: TransferDone,
}

pub use remote_files::TransferState;
#[derive(Default)]
pub struct TransferManager {
    book: remote_files::TransferBook,
    tasks: HashMap<u64, gpui::Task<()>>,
}
impl TransferManager {
    pub fn active_count(&self) -> usize {
        self.book.active_count()
    }
    pub fn transfers(&self) -> &[TransferState] {
        self.book.transfers()
    }
    pub fn transfer(&self, id: u64) -> Option<TransferState> {
        self.book.transfer(id)
    }
    pub fn cancel_all(&mut self, cx: &mut Context<Self>) {
        self.book.cancel_all();
        cx.notify();
    }
    pub fn cancel(&mut self, id: u64, cx: &mut Context<Self>) {
        self.book.cancel(id);
        cx.notify();
    }
    pub fn start(
        &mut self,
        source: SshFs,
        label: SharedString,
        refresh: Option<String>,
        transfer: Transfer,
        done: TransferDone,
        cx: &mut Context<Self>,
    ) {
        let Transfer {
            mut events,
            cancel,
            is_download,
        } = transfer;
        let id = self
            .book
            .start(source.clone(), label.to_string(), cancel, is_download);
        cx.notify();

        let task = cx.spawn(move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let mut cx = cx.clone();
            async move {
                while let Some(event) = events.next().await {
                    match event {
                        TransferEvent::Progress(progress) => {
                            if this
                                .update(&mut cx, |manager, cx| manager.progress(id, progress, cx))
                                .is_err()
                            {
                                return;
                            }
                        }
                        TransferEvent::Done(result) => {
                            let _ = this.update(&mut cx, |manager, cx| {
                                manager.complete(
                                    id,
                                    TransferCompleted {
                                        session: source.session_id(),
                                        label,
                                        result,
                                        refresh,
                                        done,
                                    },
                                    cx,
                                );
                            });
                            return;
                        }
                    }
                }
                let _ = this.update(&mut cx, |manager, cx| {
                    manager.complete(
                        id,
                        TransferCompleted {
                            session: source.session_id(),
                            label,
                            refresh,
                            done,
                            result: Err(SshError::Sftp("传输中断:远端文件系统线程已退出".into())),
                        },
                        cx,
                    );
                });
            }
        });
        self.tasks.insert(id, task);
    }

    fn progress(&mut self, id: u64, progress: TransferProgress, cx: &mut Context<Self>) {
        self.book.progress(id, progress);
        cx.notify();
    }
    fn complete(&mut self, id: u64, completion: TransferCompleted, cx: &mut Context<Self>) {
        // The task is delivering its final result. Release its handle without
        // cancelling the update that is currently dispatching completion effects.
        if let Some(task) = self.tasks.remove(&id) {
            task.detach();
        }
        self.book.remove(id);
        cx.emit(completion);
        cx.notify();
    }
}
impl EventEmitter<TransferCompleted> for TransferManager {}
