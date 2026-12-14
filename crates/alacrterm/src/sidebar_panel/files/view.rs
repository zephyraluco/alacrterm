use gpui::{
    AnyElement, App, ClipboardItem, CursorStyle, IntoElement, ParentElement as _, SharedString,
    Styled as _, WeakEntity, div, px,
};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    list::ListItem,
    menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem},
    progress::Progress,
    v_flex,
};
use terminal::SshFs;

use super::super::empty_state;
use super::super::shared::{ellipsis_label, row_content, row_shell};
use super::{FilePath, FileRow, FilesState, RowKind};
use crate::assets::IconName;
use crate::format;
use crate::transfer_manager::TransferState;

trait TransferDetails {
    fn detail(&self) -> String;
}
impl TransferDetails for TransferState {
    /// 行右侧那行说明文字。
    fn detail(&self) -> String {
        if self.bytes_total > 0 {
            format!(
                "{} / {}",
                format::size(self.bytes_done),
                format::size(self.bytes_total)
            )
        } else if self.files_total > 1 {
            format!("{}/{} 个", self.files_done, self.files_total)
        } else {
            format::size(self.bytes_done)
        }
    }
}

#[derive(Clone)]
pub(in super::super) enum FilesItem {
    /// 一条在跑的传输(上传 / 下载)。
    Transfer {
        state: WeakEntity<FilesState>,
        id: u64,
    },
    Row {
        state: WeakEntity<FilesState>,
        ix: usize,
    },
    Placeholder {
        icon: IconName,
        title: &'static str,
        description: &'static str,
        detail: Option<SharedString>,
    },
}

impl FilesItem {
    /// 画这一项。
    pub(in super::super) fn render(self, cx: &mut App) -> AnyElement {
        match self {
            Self::Transfer { state, id } => {
                let Ok(Some(transfer)) =
                    state.read_with(&*cx, |files, cx| files.transfers.read(cx).transfer(id))
                else {
                    return div().w_full().into_any_element();
                };
                let foreign = state
                    .read_with(&*cx, |files, _| {
                        files.operation_fs().map(SshFs::session_id)
                            != Some(transfer.source.session_id())
                    })
                    .unwrap_or(true);
                transfer_element(id, &transfer, foreign, &state, cx)
            }
            Self::Row { state, ix } => {
                let Ok(Some(row)) = state.read_with(&*cx, |files, _| files.row(ix)) else {
                    return div().w_full().into_any_element();
                };
                let selected = state
                    .read_with(&*cx, |files, _| {
                        files.selected.as_deref() == Some(row.path.as_slice())
                    })
                    .unwrap_or(false);
                let path = row.path.clone();
                let remote = row.remote.clone();
                let name = row.label.clone();
                let kind = row.kind;
                let is_dir = matches!(kind, RowKind::Dir);
                let element = row_element(ix, &row, selected, cx);
                let click_state = state.clone();
                let menu_state = state;
                let open_path = path.clone();
                let menu_path = path;
                div()
                    .w_full()
                    .child(
                        element
                            .on_click(move |event, _window, cx| {
                                let _ = click_state.update(cx, |files, cx| {
                                    files.activate_row(open_path.clone(), cx);
                                    if event.click_count() == 2 {
                                        files.open_selected(cx);
                                    }
                                });
                            })
                            .context_menu(move |menu, _window, _cx| {
                                row_menu(
                                    menu,
                                    &menu_state,
                                    menu_path.clone(),
                                    remote.clone(),
                                    name.clone(),
                                    is_dir,
                                )
                            }),
                    )
                    .into_any_element()
            }
            Self::Placeholder {
                icon,
                title,
                description,
                detail,
            } => {
                let mut body =
                    v_flex()
                        .w_full()
                        .gap_2()
                        .child(empty_state(icon, title, Some(description)));
                if let Some(detail) = detail {
                    body = body.child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(detail),
                    );
                }
                body.into_any_element()
            }
        }
    }
}

/// 一个传输行:名字 + 进度 + 取消。
///
/// 这一行比树行高(28px):进度条要占掉一行,挤在 28px 里看不清。
fn transfer_element(
    id: u64,
    transfer: &TransferState,
    foreign: bool,
    state: &WeakEntity<FilesState>,
    cx: &mut App,
) -> AnyElement {
    let percent = transfer.percent();
    let detail = if transfer.cancelling {
        "取消中…".to_string()
    } else {
        transfer.detail()
    };
    let label: SharedString = if foreign {
        format!("{}: {}", transfer.source.host(), transfer.label).into()
    } else {
        transfer.label.clone().into()
    };
    let radius = cx.theme().radius;
    v_flex()
        .w_full()
        .h(px(46.))
        .justify_center()
        .gap_1()
        .px_2()
        .rounded(radius)
        .child(
            h_flex()
                .gap_x_2()
                .items_center()
                .child(crate::assets::ui_icon(IconName::LoaderCircle))
                .child(div().flex_1().min_w_0().child(ellipsis_label(label)))
                .child(
                    div()
                        .flex_none()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(detail),
                )
                .child({
                    let state = state.clone();
                    Button::new(format!("transfer-cancel-{id}"))
                        .ghost()
                        .xsmall()
                        .icon(crate::assets::ui_icon(IconName::Close))
                        .tooltip("取消")
                        .disabled(transfer.cancelling)
                        .on_click(move |_, _, cx| {
                            let _ = state.update(cx, |files, cx| {
                                files
                                    .transfers
                                    .update(cx, |manager, cx| manager.cancel(id, cx));
                            });
                        })
                }),
        )
        .child(Progress::new(format!("transfer-bar-{id}")).value(percent))
        .into_any_element()
}

/// 一行的右键菜单。
///
/// 目录与文件的条目不同：文件提供预览打开，目录提供文件夹下载。
fn row_menu(
    menu: PopupMenu,
    state: &WeakEntity<FilesState>,
    path: FilePath,
    remote: String,
    name: SharedString,
    is_dir: bool,
) -> PopupMenu {
    let mut menu = menu;

    if !is_dir {
        let open_state = state.clone();
        let open_path = path.clone();
        menu = menu.item(
            PopupMenuItem::new("打开")
                .icon(crate::assets::ui_icon(IconName::FileText))
                .on_click(move |_, _, cx| {
                    let _ =
                        open_state.update(cx, |files, cx| files.open_file(open_path.clone(), cx));
                }),
        );
    }

    menu = menu.item({
        let state = state.clone();
        let path = path.clone();
        let label = if is_dir {
            "下载文件夹到…"
        } else {
            "另存为…"
        };
        PopupMenuItem::new(label)
            .icon(crate::assets::ui_icon(IconName::Download))
            .on_click(move |_, _, cx| {
                let _ = state.update(cx, |files, cx| files.download_as(path.clone(), cx));
            })
    });

    menu = menu.item({
        let state = state.clone();
        let label: SharedString = if is_dir {
            "下载到下载目录".into()
        } else {
            format!("下载到下载目录/{name}").into()
        };
        PopupMenuItem::new(label)
            .icon(crate::assets::ui_icon(IconName::Download))
            .on_click(move |_, _, cx| {
                let _ = state.update(cx, |files, cx| {
                    files.download_to_download_dir(path.clone(), cx)
                });
            })
    });

    menu.separator().item({
        let copy_remote = remote;
        PopupMenuItem::new("复制远端路径")
            .icon(crate::assets::ui_icon(IconName::Copy))
            .on_click(move |_, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(copy_remote.clone()));
            })
    })
}

/// 画当前目录的一行；文件夹和文件对齐，不显示树形展开箭头。
fn row_element(ix: usize, row: &FileRow, selected: bool, cx: &mut App) -> ListItem {
    let icon =
        crate::file_icons::file_icon(&row.label, matches!(row.kind, RowKind::Dir), false, cx);
    row_shell(ix, 0, selected, cx)
        .cursor(CursorStyle::Arrow)
        .child(row_content(None, icon, row.label.clone()))
}
