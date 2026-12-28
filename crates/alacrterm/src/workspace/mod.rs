//! Coordinate the active pane, file sidebar, host monitor and editor windows.
mod editor;
use crate::{AppRoot, system_monitor};
use gpui::{Context, Window};

/// 这次同步需要真的应用吗。
///
/// 快照没变、又没有「必须拿窗口才能做」的待办时跳过 —— 事件可能因为同一帧内的多次
/// 重绘而重复触发。
fn needs_context_apply(
    last: Option<&ActiveContext>,
    next: &ActiveContext,
    pending_window_work: bool,
) -> bool {
    pending_window_work || last != Some(next)
}

/// 当前活动会话的「快照」。
///
/// 只在**变化**时才重新应用（标题 / 文件管理器 / 侧栏可用性）。以前这些是在
/// `render` 里逐帧做的，现在由终端、焦点、标签页和 dock 的事件触发。
#[derive(Clone, PartialEq, Eq)]
pub(super) struct ActiveContext {
    /// 活动标签页。
    tab: Option<gpui::EntityId>,
    /// 活动标签页里聚焦的那一格。
    pane: Option<gpui::EntityId>,
    /// 它所属的连接实例（远端会话才有）。
    session: Option<views::terminal::model::SessionId>,
    /// 是否已连上（本地会话恒为真）。
    connected: bool,
    /// 是不是远端会话（决定文件管理器入口）。
    remote: bool,
    /// 远端 shell 报的当前目录。
    directory: Option<String>,
    /// 窗口标题。
    title: String,
}

impl AppRoot {
    /// 安排一次「下一帧重算活动上下文」。
    ///
    /// 给**没有窗口**或**正处在别的实体更新中**的回调用（例如终端视图的通知回调）：
    /// 那里不能同步重读那个实体（gpui 会报重复租借），也不应该每帧都算一遍。
    /// 同一帧内多次调用只排一次。
    pub(crate) fn schedule_context_sync(&mut self, cx: &mut Context<Self>) {
        if self.context_sync_scheduled {
            return;
        }
        self.context_sync_scheduled = true;
        let root = cx.weak_entity();
        Self::defer_after_update(root, cx, |root, window, cx| {
            root.context_sync_scheduled = false;
            root.sync_active_context(window, cx);
        });
    }

    /// 重算「当前会话」并只在**变化**时应用。
    ///
    /// 以前这段逻辑在 [`Self::render`] 里逐帧跑（依赖重绘驱动业务）。现在由
    /// 终端状态 / 焦点 / 标签页 / dock 的事件调用：
    ///
    /// - 焦点落在哪一格（[`TabPane::is_focused`]）⇒ 当前标签页；
    /// - 活动标签页的连接实例、连接状态、远端目录、标题；
    /// - 文件管理器同步（换连接时要重读根目录）与「跟着终端走」；
    /// - 侧栏「文件管理器」入口可用性。
    ///
    /// 幂等且带快照去重，事件重复触发也不会反复发请求。
    pub fn sync_active_context(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(index) = self
            .tabs
            .iter()
            .position(|tab| tab.read(cx).is_focused(window, cx))
        {
            self.active = index;
        }

        let tab = self.tabs.get(self.active);
        let remote = tab.is_some_and(|tab| tab.read(cx).is_remote());
        let connected = tab.is_some_and(|tab| tab.read(cx).is_connected(cx));
        let snapshot = ActiveContext {
            tab: tab.map(|tab| tab.entity_id()),
            pane: tab.map(|tab| tab.read(cx).focused_id()),
            session: tab.and_then(|tab| tab.read(cx).remote_session(cx)),
            connected,
            remote,
            directory: tab
                .filter(|tab| tab.read(cx).is_connected(cx))
                .and_then(|tab| tab.read(cx).remote_directory(cx)),
            title: tab
                .map(|tab| tab.read(cx).name(cx).to_string())
                .unwrap_or_else(|| "Alacrterm".to_string()),
        };

        // 路径框要等窗口才能更新（见 `FilesState::path_input_pending`），所以即便快照没变
        // 也得放它过去。
        let pending_input = self.files.read(cx).needs_window_sync();
        if !needs_context_apply(self.last_context.as_ref(), &snapshot, pending_input) {
            return;
        }
        self.last_context = Some(snapshot.clone());

        window.set_window_title(&snapshot.title);

        let monitor_target = if remote {
            tab.filter(|_| connected).and_then(|tab| {
                let tab = tab.read(cx);
                let exec = tab.focused_view().read(cx).remote_exec(cx)?;
                let fs = tab.remote_fs(cx)?;
                Some(system_monitor::MonitorTarget {
                    id: (tab.focused_id(), fs.session_id()),
                    client: exec,
                    endpoint: tab.remote_endpoint()?,
                    directory: snapshot.directory.clone(),
                })
            })
        } else {
            None
        };
        self.system_monitor.update(cx, |monitor, cx| {
            monitor.set_target(monitor_target, remote, cx);
        });

        // 未连上时不给句柄：连上之前目录树没有意义（也避免展示上一轮的残留）。
        let fs = tab
            .filter(|_| snapshot.connected)
            .and_then(|tab| tab.read(cx).remote_fs(cx));
        self.files.update(cx, |files, cx| {
            files.sync(fs, snapshot.directory.as_deref(), window, cx);
            // 远端终端在哪儿，文件管理器就在哪儿（用户手动跳走、shell 没动时不动）。
            files.follow_terminal(snapshot.directory.as_deref(), cx);
        });
        self.right_sidebar.update(cx, |sidebar, cx| {
            sidebar.set_files_enabled(snapshot.remote, cx)
        });
    }
}
