use gpui::{
    AnyElement, App, ClipboardItem, CursorStyle, IntoElement, ParentElement as _, SharedString,
    Styled as _, WeakEntity, div,
};
use gpui_kit::component::{
    ActiveTheme as _,
    list::ListItem,
    menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem},
    v_flex,
};
use ui::IconName;

use super::super::row::{row_content, row_shell};
use super::{FilePath, FileRow, FilesState, RowKind};
use ui::empty_state::empty_state;

#[derive(Clone)]
pub(in super::super) enum FilesItem {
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
                .icon(ui::ui_icon(IconName::FileText))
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
            .icon(ui::ui_icon(IconName::Download))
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
            .icon(ui::ui_icon(IconName::Download))
            .on_click(move |_, _, cx| {
                let _ = state.update(cx, |files, cx| {
                    files.download_to_download_dir(path.clone(), cx)
                });
            })
    });

    menu.separator().item({
        let copy_remote = remote;
        PopupMenuItem::new("复制远端路径")
            .icon(ui::ui_icon(IconName::Copy))
            .on_click(move |_, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(copy_remote.clone()));
            })
    })
}

/// 画当前目录的一行；文件夹和文件对齐，不显示树形展开箭头。
fn row_element(ix: usize, row: &FileRow, selected: bool, cx: &mut App) -> ListItem {
    let icon = ui::file_icons::file_icon(&row.label, matches!(row.kind, RowKind::Dir), false, cx);
    row_shell(ix, 0, selected, cx)
        .cursor(CursorStyle::Arrow)
        .child(row_content(None, icon, row.label.clone()))
}
