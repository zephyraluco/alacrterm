//! 内嵌在终端容器右侧的可折叠 SFTP 文件管理器面板。

use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, IntoElement, ParentElement as _, Pixels,
    Render, Styled as _, Subscription, Window, px,
};
use gpui_kit::component::{
    empty::{Empty, EmptyDescription, EmptyHeader, EmptyMedia, EmptyMediaVariant, EmptyTitle},
    resizable::ResizableState,
};
use ui::IconName;

mod header;
mod list;
mod name_dialog;
mod row;
mod state;
mod toolbar;
mod transfer_manager;

use list::SidebarRow;
pub use state::{FilesCallbacks, FilesState};
pub use transfer_manager::{
    DownloadedFile, TransferCompleted, TransferDone, TransferManager, TransferState,
};

/// 「侧边栏」的 key context（打在文件管理器面板根节点上）。
pub const SIDEBAR_CONTEXT: &str = "Sidebar";

/// 面板标题栏高度。
pub(in crate::files) const PANEL_HEADER_HEIGHT: Pixels = px(28.);
/// 侧边栏默认宽度。
pub const SIDEBAR_DEFAULT_WIDTH: Pixels = px(220.);
/// 窄到该宽度即折叠。
const SIDEBAR_COLLAPSE_WIDTH: Pixels = px(24.);

/// 拖到所属窗口边缘（≤ [`SIDEBAR_COLLAPSE_WIDTH`]）时折叠面板。
fn sidebar_width_after_drag(width: Pixels) -> Option<Pixels> {
    (width > SIDEBAR_COLLAPSE_WIDTH).then_some(width)
}

/// 视图内容为空时的占位(gpui-kit [`Empty`])。
pub(in crate::files) fn empty_state(
    icon: IconName,
    title: &'static str,
    description: Option<&'static str>,
) -> Empty {
    let header = EmptyHeader::new()
        .media(
            EmptyMedia::new()
                .with_variant(EmptyMediaVariant::Icon)
                .child(ui::ui_icon(icon)),
        )
        .title(EmptyTitle::new().child(title));
    let header = match description {
        Some(text) => header.description(EmptyDescription::new().child(text)),
        None => header,
    };

    Empty::new().flex_none().p_3().header(header)
}

/// 内嵌在终端容器右侧的 SFTP 文件管理器面板。
pub struct FileManagerPanel {
    /// 「文件管理器」是否可用。
    files_enabled: bool,
    /// 是否显示面板。
    visible: bool,
    /// 期望宽度。
    width: Pixels,
    /// 分栏面板共享状态。
    resize: Entity<ResizableState>,
    /// 上次看到的容器宽度。
    split_width: Option<Pixels>,
    /// 「文件管理器」视图状态。
    files: Entity<FilesState>,
    /// 把视图变化转发成本实体的重绘。
    _files_sub: Subscription,
}

impl FileManagerPanel {
    pub fn new(files: Entity<FilesState>, cx: &mut Context<Self>) -> Self {
        Self {
            files_enabled: false,
            visible: false,
            width: SIDEBAR_DEFAULT_WIDTH,
            resize: cx.new(|_| ResizableState::default()),
            split_width: None,
            files: files.clone(),
            _files_sub: cx.observe(&files, |_, _, cx| cx.notify()),
        }
    }

    pub fn panel_visible(&self, cx: &App) -> bool {
        self.visible && self.files_view_available(cx)
    }

    pub fn files_view_available(&self, cx: &App) -> bool {
        self.files_enabled || self.files.read(cx).has_transfers(cx)
    }

    /// 设置是否显示。
    pub fn set_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if self.visible == visible {
            return;
        }
        self.visible = visible;
        self.on_visibility_change();
        cx.notify();
    }

    /// 同步「文件管理器」的可用性。
    pub fn set_files_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.files_enabled == enabled {
            return;
        }
        self.files_enabled = enabled;
        cx.notify();
    }

    /// 期望宽度。
    pub fn width(&self) -> Pixels {
        self.width
    }

    /// 记下拖拽后的面板宽度；拖到边缘则收起。
    pub fn set_panel_width(&mut self, panel_width: Pixels, cx: &mut Context<Self>) {
        let Some(width) = sidebar_width_after_drag(panel_width) else {
            self.set_visible(false, cx);
            return;
        };
        self.width = width;
    }

    /// 清掉 `split_width`（下次 [`FileManagerPanel::pin_width`] 重钉）。
    fn on_visibility_change(&mut self) {
        self.split_width = None;
    }

    /// 分栏面板共享状态。
    pub fn resize_state(&self) -> &Entity<ResizableState> {
        &self.resize
    }

    /// 容器宽度变过就把整列钉回期望宽度。
    pub fn pin_width(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.panel_visible(cx) {
            return;
        }
        let width = self.width;
        let container = self.resize.read(cx).container_size();
        if self.split_width != Some(container) {
            self.split_width = Some(container);
            self.resize.update(cx, |state, cx| {
                state.resize_panel(1, width, window, cx);
            });
        }
    }

    /// 切换显示 / 折叠。
    pub fn toggle(&mut self, cx: &mut Context<Self>) {
        if self.panel_visible(cx) {
            self.set_visible(false, cx);
            return;
        }
        self.open(cx);
    }

    /// 展开面板。
    pub fn open(&mut self, cx: &mut Context<Self>) {
        let was_visible = self.visible;
        self.visible = true;
        self.on_visibility_change();
        if !was_visible {
            cx.notify();
        }
    }
}

impl Render for FileManagerPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        toolbar::panel(self, cx)
    }
}

/// 文件管理器内容行，交给 [`list::SidebarList`] 渲染。
#[derive(Clone)]
struct SidebarContent(state::FilesItem);

impl SidebarRow for SidebarContent {
    /// 按需把这一行画出来。
    fn render(self, cx: &mut App) -> AnyElement {
        self.0.render(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::{SIDEBAR_COLLAPSE_WIDTH, sidebar_width_after_drag};
    use gpui::px;

    #[test]
    fn sidebar_width_has_no_min_or_max() {
        assert_eq!(sidebar_width_after_drag(px(25.)), Some(px(25.)));
        assert_eq!(sidebar_width_after_drag(px(2000.)), Some(px(2000.)));
    }

    #[test]
    fn dragging_to_the_left_edge_collapses() {
        assert_eq!(sidebar_width_after_drag(px(0.)), None);
        assert_eq!(sidebar_width_after_drag(px(-10.)), None);
        assert_eq!(sidebar_width_after_drag(SIDEBAR_COLLAPSE_WIDTH), None);
    }
}
