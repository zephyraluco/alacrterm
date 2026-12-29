//! 侧边栏顶部的面板标题。

use gpui::{
    AnyElement, Context, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, div,
};
use gpui_kit::component::{
    ActiveTheme as _, h_flex,
    menu::{ContextMenuExt as _, PopupMenuItem},
    progress::ProgressCircle,
    tooltip::Tooltip,
};

use super::row::ellipsis_label;
use super::transfer_manager::TransferState;
use super::{FileManagerPanel, PANEL_HEADER_HEIGHT};

/// 未知大小的下载也计入任务数，等全部大小已知后再显示总字节进度。
fn download_progress(tasks: &[TransferState]) -> (usize, Option<f32>) {
    let mut count = 0;
    let mut known = true;
    let mut done = 0_f64;
    let mut total = 0_f64;
    for task in tasks.iter().filter(|task| task.is_download) {
        count += 1;
        known &= task.bytes_total > 0;
        done += task.bytes_done.min(task.bytes_total) as f64;
        total += task.bytes_total as f64;
    }
    (
        count,
        (known && total > 0.).then(|| (100. * done / total) as f32),
    )
}

impl FileManagerPanel {
    /// 本栏顶部的标题栏。
    pub(super) fn render_header(&self, cx: &mut Context<Self>) -> AnyElement {
        let manager = self.files.read(cx).transfers.clone();
        let (count, progress) = download_progress(manager.read(cx).transfers());
        let indicator = (count > 0).then(|| {
            let label = match progress {
                Some(value) => format!("下载中 · {count} 项 · {value:.0}%"),
                None => format!("下载中 · {count} 项"),
            };
            let hint = format!("{label}（右键取消下载）");
            let tasks = manager;
            div()
                .id("download-indicator")
                .flex_shrink_0()
                .child(
                    ProgressCircle::new("download-progress")
                        .accessibility_label(label)
                        .color(gpui::rgb(0x16b364))
                        .loading(progress.is_none())
                        .value(progress.unwrap_or_default()),
                )
                .tooltip(move |window, cx| Tooltip::new(hint.clone()).build(window, cx))
                .context_menu(move |mut menu, _, cx| {
                    for task in tasks.read(cx).transfers().iter().filter(|t| t.is_download) {
                        let id = task.id;
                        let manager = tasks.clone();
                        menu = menu.item(
                            PopupMenuItem::new(format!(
                                "取消下载 · {} · {} ({:.0}%)",
                                task.source.host(),
                                task.label,
                                task.percent()
                            ))
                            .disabled(task.cancelling)
                            .on_click(move |_, _, cx| {
                                manager.update(cx, |manager, cx| manager.cancel(id, cx))
                            }),
                        );
                    }
                    menu
                })
        });
        h_flex()
            .gap_2()
            .id("sidebar-header")
            .h(PANEL_HEADER_HEIGHT)
            .w_full()
            .items_center()
            .overflow_hidden()
            .rounded(cx.theme().radius)
            .text_xs()
            .text_color(cx.theme().sidebar_foreground)
            .child(
                div()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .items_center()
                    .child(ellipsis_label("文件管理器".into())),
            )
            .children(indicator)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::download_progress;
    use remote_files::{SshFs, TransferBook, TransferProgress};

    #[test]
    fn ring_weights_download_bytes_and_ignores_other_transfers() {
        let fs = SshFs::new(ssh::SshParams::new("example.test", 22, "user"));
        let mut book = TransferBook::default();
        book.start(fs.clone(), "upload".into(), Default::default(), false);
        assert_eq!(download_progress(book.transfers()), (0, None));
        let a = book.start(fs.clone(), "a".into(), Default::default(), true);
        let b = book.start(fs, "b".into(), Default::default(), true);
        let progress = |bytes_done, bytes_total| TransferProgress {
            label: "file".into(),
            files_done: 0,
            files_total: 1,
            bytes_done,
            bytes_total,
        };
        book.progress(a, progress(50, 100));
        assert_eq!(download_progress(book.transfers()), (2, None));
        book.progress(b, progress(30, 300));
        assert_eq!(download_progress(book.transfers()), (2, Some(20.)));
        book.remove(b);
        assert_eq!(download_progress(book.transfers()), (1, Some(50.)));
        book.remove(a);
        assert_eq!(download_progress(book.transfers()), (0, None));
    }
}
