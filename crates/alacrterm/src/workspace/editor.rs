use crate::AppRoot;
use gpui::Context;
use gpui_kit::component::notification::Notification;
use std::sync::Arc;
use views::editor::{
    FileOpenRequest, handoff_to_existing_window, open_in_system, open_new_editor_window,
    should_edit,
};
use views::files::DownloadedFile;
impl AppRoot {
    /// 分类已下载的远端文件：文本进入独立编辑器窗口，其它文件交给系统默认程序。
    pub(crate) fn open_downloaded_file(&mut self, file: DownloadedFile, cx: &mut Context<Self>) {
        if self.closing {
            return;
        }
        let saved_root = cx.weak_entity();
        let notify_root = cx.weak_entity();
        let request = FileOpenRequest {
            name: file.name,
            host: file.host,
            remote_path: file.remote_path,
            session: file.session,
            local_path: file.local_path,
            _lease: file.lease,
            size: file.size,
            fs: file.fs,
            on_saved: Arc::new(move |session, dir, cx| {
                let _ = saved_root.update(cx, |root, cx| root.reload_files_dir(session, &dir, cx));
            }),
            on_notify: Arc::new(move |note, cx| {
                let _ = notify_root.update(cx, |root, cx| root.notify(note, cx));
            }),
        };
        cx.spawn(async move |this, cx| {
            let path = request.local_path.clone();
            let name = request.name.clone();
            let result = cx
                .background_executor()
                .spawn(async move { should_edit(&path, &name) })
                .await;
            let _ = this.update(cx, |root, cx| {
                if root.closing {
                    return;
                }
                match result {
                    Ok(true) => root.open_editor_window(request, cx),
                    Ok(false) => open_in_system(request, cx),
                    Err(error) => {
                        root.notify(Notification::error(format!("无法打开文件：{error}")), cx)
                    }
                }
            });
        })
        .detach();
    }

    fn open_editor_window(&mut self, request: FileOpenRequest, cx: &mut Context<Self>) {
        if self.closing || handoff_to_existing_window(&mut self.editor_window, &request, cx) {
            return;
        }
        let Some(main_window) = cx.active_window() else {
            log::warn!("没有活动窗口,不打开预览");
            return;
        };
        let opening = open_new_editor_window(request, main_window, cx);
        cx.spawn(async move |this, cx| match opening.await {
            Ok(handle) => {
                let _ = this.update(cx, |this, cx| {
                    if this.closing {
                        let _ = handle.update(cx, |_, window, _| window.remove_window());
                    } else {
                        this.editor_window = Some(handle);
                    }
                });
            }
            Err(error) => log::error!("failed to open preview window: {error:#}"),
        })
        .detach();
    }
}
