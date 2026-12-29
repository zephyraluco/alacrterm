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
use remote_files::TransferOperation;

fn task_label(task: &TransferState) -> String {
    let verb = match task.operation {
        TransferOperation::Download => "下载",
        TransferOperation::Upload => "上传",
        TransferOperation::Remove => "删除",
        TransferOperation::Compare => "校验",
    };
    let progress = if task.bytes_total > 0 {
        format!(
            "{} / {}",
            foundation::format::size(task.bytes_done),
            foundation::format::size(task.bytes_total)
        )
    } else if task.files_total > 0 {
        format!("{} / {} 项", task.files_done, task.files_total)
    } else {
        "准备中".into()
    };
    format!(
        "{verb} · {} · {} · {progress}",
        task.source.host(),
        task.label
    )
}

/// 上传和下载按字节汇总，删除按条目汇总。总量未知时显示动态圆环。
fn group_progress(tasks: &[TransferState], removal: bool) -> (usize, Option<f32>) {
    let mut count = 0;
    let mut known = true;
    let mut done = 0_f64;
    let mut total = 0_f64;
    for task in tasks
        .iter()
        .filter(|task| (task.operation == TransferOperation::Remove) == removal)
    {
        count += 1;
        let (current, size) = if removal {
            (task.files_done, task.files_total)
        } else {
            (task.bytes_done, task.bytes_total)
        };
        known &= size > 0;
        done += current.min(size) as f64;
        total += size as f64;
    }
    let progress = if known && total > 0. {
        Some((100. * done / total) as f32)
    } else {
        None
    };
    (count, progress)
}

impl FileManagerPanel {
    /// 本栏顶部的标题栏。
    pub(super) fn render_header(&self, cx: &mut Context<Self>) -> AnyElement {
        let manager = self.files.read(cx).transfers.clone();
        let indicators = [false, true].into_iter().filter_map(|removal| {
            let (count, progress) = group_progress(manager.read(cx).transfers(), removal);
            if count == 0 {
                return None;
            }
            let (action, id, ring) = if removal {
                ("删除", "remove-indicator", "remove-progress")
            } else {
                ("传输", "transfer-indicator", "transfer-progress")
            };
            let label = match progress {
                Some(value) => format!("{action}中 · {count} 项 · {value:.0}%"),
                None => format!("{action}中 · {count} 项"),
            };

            let tasks = manager.clone();
            let hover = manager.clone();
            Some(
                div()
                    .id(id)
                    .flex_shrink_0()
                    .child(
                        ProgressCircle::new(ring)
                            .accessibility_label(label.clone())
                            .color(ui::progress::task_color(removal, cx))
                            .loading(progress.is_none())
                            .value(progress.unwrap_or_default()),
                    )
                    .tooltip(move |window, cx| {
                        let mut lines = vec![format!("{label}（右键取消）")];
                        lines.extend(
                            hover
                                .read(cx)
                                .transfers()
                                .iter()
                                .filter(|t| (t.operation == TransferOperation::Remove) == removal)
                                .take(5)
                                .map(task_label),
                        );
                        if count > 5 {
                            lines.push(format!("另有 {} 项", count - 5));
                        }
                        Tooltip::new(lines.join("\n")).build(window, cx)
                    })
                    .context_menu(move |mut menu, _, cx| {
                        let mut ids = Vec::new();
                        for task in tasks
                            .read(cx)
                            .transfers()
                            .iter()
                            .filter(|t| (t.operation == TransferOperation::Remove) == removal)
                        {
                            let id = task.id;
                            if !task.cancelling {
                                ids.push(id);
                            }
                            let manager = tasks.clone();
                            menu = menu.item(
                                PopupMenuItem::new(format!("取消{}", task_label(task)))
                                    .disabled(task.cancelling)
                                    .on_click(move |_, _, cx| {
                                        manager.update(cx, |manager, cx| manager.cancel(id, cx))
                                    }),
                            );
                        }
                        if ids.len() > 1 {
                            let manager = tasks.clone();
                            menu = menu.separator().item(
                                PopupMenuItem::new(format!("取消全部{action}")).on_click(
                                    move |_, _, cx| {
                                        manager.update(cx, |manager, cx| {
                                            for &id in &ids {
                                                manager.cancel(id, cx);
                                            }
                                        });
                                    },
                                ),
                            );
                        }
                        menu
                    }),
            )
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
            .children(indicators)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{TransferOperation, group_progress, task_label};
    use remote_files::{SshFs, TransferBook, TransferProgress};

    #[test]
    fn rings_separate_transferred_bytes_from_deleted_entries() {
        let fs = SshFs::new(ssh::SshParams::new("example.test", 22, "user"));
        let mut book = TransferBook::default();
        let deletion = book.start(
            fs.clone(),
            "delete".into(),
            Default::default(),
            TransferOperation::Remove,
        );
        assert_eq!(group_progress(book.transfers(), false), (0, None));
        let a = book.start(
            fs.clone(),
            "upload".into(),
            Default::default(),
            TransferOperation::Upload,
        );
        let b = book.start(
            fs,
            "download".into(),
            Default::default(),
            TransferOperation::Download,
        );
        for (id, prefix) in [(deletion, "删除"), (a, "上传"), (b, "下载")] {
            assert!(task_label(&book.transfer(id).unwrap()).starts_with(prefix));
        }
        let progress = |bytes_done, bytes_total| TransferProgress {
            label: "file".into(),
            files_done: 0,
            files_total: 1,
            bytes_done,
            bytes_total,
        };
        assert_eq!(group_progress(book.transfers(), true), (1, None));
        book.progress(
            deletion,
            TransferProgress {
                files_done: 1,
                files_total: 4,
                ..progress(0, 0)
            },
        );
        assert_eq!(group_progress(book.transfers(), true), (1, Some(25.)));
        book.progress(a, progress(50, 100));
        assert_eq!(group_progress(book.transfers(), false), (2, None));
        book.progress(b, progress(30, 300));
        assert_eq!(group_progress(book.transfers(), false), (2, Some(20.)));
        book.remove(b);
        assert_eq!(group_progress(book.transfers(), false), (1, Some(50.)));
        book.remove(a);
        assert_eq!(group_progress(book.transfers(), false), (0, None));
    }
}
