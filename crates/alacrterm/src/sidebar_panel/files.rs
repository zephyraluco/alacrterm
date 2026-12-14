//! 「文件管理器」视图:只供远端(SSH)会话的目录列表,入口 [`FilesState`]。
//! 当前目录的条目交给侧边栏虚拟列表，行骨架走 [`super::shared`]。
//!
//! ## 七个动作
//!
//! 入口是面板**顶部那一行工具栏**(`sidebar_panel::activity_bar::files_toolbar`,照 MobaXterm
//! 的摆法:按钮在上、路径框在下),加上两套右键菜单。
//!
//! - **跳目录**(路径框 / 跟着终端走 / 工具栏「上一目录」,都走 [`FilesState::navigate_to`]):
//!   先问远端是不是目录,是才换根。
//! - **打开 / 编辑**(双击文件行 / 行右键「打开」):先把远端文件下到本地缓存
//!   ([`FilesState::open_file`])。下载完成后，文本进入
//!   [`crate::editor_window`] 的独立文本编辑器；非文本统一交给系统默认程序。
//! - **下载**(工具栏「下载」/ 行右键「另存为…」= [`FilesState::download_as`],**路径问用户**;
//!   行右键「下载到下载目录」/ 工具栏「更多」里的同名项 = [`FilesState::download_to_download_dir`]):
//! - **上传**(拖进侧边栏 / 右键「上传文件…」/ 工具栏「上传」):落到当前选中项所在的远端目录。
//! - **新建文件夹 / 新建文件**(工具栏;名字走 [`crate::dialog::name`]):建在**当前根目录**下。
//! - **重命名**(工具栏;名字对话框预填旧名):只改名字,不挪位置。
//!
//! 建 / 改名这两类都是**一步就完**的远端调用(没有进度),所以不进传输列表 —— 成功了
//! 重读一遍当前目录就算反馈。
//!
//! ## 传输进度
//!
//! 上传 / 下载都是 [`SshFs`] 的 `Transfer`(见 `crates/ssh/src/fs.rs`):进度与结果走同一条
//! `futures` 通道。应用级 [`TransferManager`] 持有任务与接收端,这里把任务摊成行
//! ([`FilesItem::Transfer`])摆在路径框下面,传完只重读来源会话的目录。
//! 切换或关闭终端不会丢掉在途任务;关闭主窗口时会等待这些任务完成或取消收尾。
//! 预览窗口的文本保存另有关闭保护,尚未纳入同一个退出协调器。
//!
//! ⚠️ **成功不推通知**:进度行消失 + 列表重读就是反馈(传上去的文件会自己出现在树里),
//! 弹 toast 只会盖住用户正在看的东西;失败才推(见 [`FilesState::report_error`])。

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::rc::Rc;

use gpui::{
    App, AppContext as _, AsyncApp, Context, Entity, PathPromptOptions, Pixels, SharedString,
    Subscription, Task, WeakEntity, Window, px,
};
use gpui_kit::component::{input::InputState, notification::Notification};
use terminal::{RemoteEntry, SessionId, SshError, SshFs, Transfer};

use super::shared::RowCache;
use crate::AppRoot;
use crate::assets::IconName;
use crate::file_open::FileOpenRequest;
use crate::preview_cache::PreviewCache;
use crate::transfer_manager::{TransferDone, TransferManager};

mod path_input;
mod view;

use path_input::PathCompletion;
pub(super) use view::FilesItem;

/// 路径输入框那一行的高度。
const PATH_ROW_HEIGHT: Pixels = px(36.);
/// 每个会话在内存中缓存的远端目录上限（LRU，返回/重进目录时瞬切并后台刷新）。
const DIR_CACHE_LIMIT: usize = 32;

/// 条目索引，沿用侧边栏动作的下标路径表示。
type FilePath = Vec<usize>;

/// 拼接远端路径。
fn join_dir(dir: &str, name: &str) -> String {
    format!("{}/{}", dir.trim_end_matches('/'), name)
}

/// 上一级目录；`/`（或第一层）没有上一级就返回 `None`。
fn parent_dir(path: &str) -> Option<String> {
    let (parent, _) = path.trim_end_matches('/').rsplit_once('/')?;
    Some(if parent.is_empty() {
        "/".to_string()
    } else {
        parent.to_string()
    })
}

/// 把终端报来的目录展开成远端**绝对路径**；认不出（家目录还不知道）就给 `None`。
///
/// 终端有两条来源（见 `terminal::directory`）：精确的 OSC 7 一定是绝对路径，
/// 而**窗口标题**那条会把家目录缩成 `~`（那是 bash `\w` 的行为，Debian / Ubuntu 默认
/// `PS1` 就是这个）。`~` 本身要家目录才展开得了，而家目录只有这里（SFTP）问得到。
fn expand_home(directory: &str, home: Option<&str>) -> Option<String> {
    match (directory, home) {
        ("~", Some(home)) => Some(home.to_string()),
        (directory, Some(home)) => directory
            .strip_prefix("~/")
            .map(|rest| join_dir(home, rest))
            .or_else(|| Some(directory.to_string())),
        // 家目录还不知道：绝对路径照用，`~` 那条等下一帧（家目录问回来得很快）。
        (directory, None) => directory.starts_with('/').then(|| directory.to_string()),
    }
}

/// 系统的下载目录(问不到就退回当前目录)。
fn download_dir() -> PathBuf {
    dirs::download_dir()
        .or_else(dirs::home_dir)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// 目标路径已经被占了就在主名后面加 ` (1)` / ` (2)`…(不回问用户,也不覆盖)。
fn unique_path(path: PathBuf) -> PathBuf {
    if !path.exists() {
        return path;
    }
    let parent = path.parent().map(PathBuf::from).unwrap_or_default();
    let stem = path
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    let extension = path
        .extension()
        .map(|ext| ext.to_string_lossy().into_owned());
    for n in 1..1000 {
        let name = match &extension {
            Some(extension) => format!("{stem} ({n}).{extension}"),
            None => format!("{stem} ({n})"),
        };
        let candidate = parent.join(name);
        if !candidate.exists() {
            return candidate;
        }
    }
    path
}

#[derive(Clone)]
struct FileNode {
    name: SharedString,
    path: String,
    is_dir: bool,
    size: u64,
}

#[derive(Clone)]
struct CachedSession {
    root: String,
    home: Option<String>,
    followed: Option<String>,
    entries: Vec<FileNode>,
}

fn replace_listing(
    entries: &mut Option<Vec<FileNode>>,
    selected: &mut Option<FilePath>,
    next: Vec<FileNode>,
) {
    // Row indices are only valid for the listing that produced them.
    *selected = selected.as_deref().and_then(|indices| {
        let [index] = indices else { return None };
        let old = entries.as_ref()?.get(*index)?;
        next.iter()
            .position(|node| node.path == old.path && node.is_dir == old.is_dir)
            .map(|index| vec![index])
    });
    *entries = Some(next);
}

/// 把 SFTP 列出的一层目录转成节点。
fn nodes_from(parent: &str, entries: Vec<RemoteEntry>) -> Vec<FileNode> {
    entries
        .into_iter()
        .map(|entry| FileNode {
            path: join_dir(parent, &entry.name),
            name: entry.name.into(),
            is_dir: entry.is_dir,
            size: entry.size,
        })
        .collect()
}

#[derive(Clone)]
struct FileRow {
    path: FilePath,
    label: SharedString,
    /// 远端路径(右键菜单里的「复制远端路径」用)。
    remote: String,
    kind: RowKind,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RowKind {
    Dir,
    File,
}
#[derive(Clone)]
pub(super) struct FilesStatus {
    /// 会话可用（远端已连上、而且根目录已知）：为假时整套按钮全灰。
    pub(super) ready: bool,
    /// 根目录还有上一级（`/` 就没有）。
    pub(super) can_go_up: bool,
    /// 选中的那个条目叫什么（重命名预填 / 删除确认用）。`None` = 没选中。
    pub(super) selected: Option<SharedString>,
    /// 选中的是个目录（「下载」与「删除」提示语要它）。
    pub(super) selected_is_dir: bool,
}

/// 「文件管理器」视图的状态。
pub(crate) struct FilesState {
    /// 当前活动终端对应的远端文件系统（切换未加载完成前可能与 `fs` 不同）。
    target_fs: Option<SshFs>,
    /// 当前面板正在展示的远端文件系统。
    fs: Option<SshFs>,
    root: Option<String>,
    entries: Option<Vec<FileNode>>,
    error: Option<String>,
    loading: Vec<String>,
    selected: Option<FilePath>,
    path_input: Entity<InputState>,
    path_input_pending: bool,
    completion: PathCompletion,
    navigation_error: Option<String>,
    /// 上一次「跟着终端走」跟着的那个目录（见 [`FilesState::follow_terminal`]）。
    ///
    /// 即「终端上一次报的目录」:shell 每次画提示符都会报一遍同一个目录,靠它去重;
    /// 用户在路径框里跳到别处、而 shell 没动时,也不会被拽回去。
    followed: Option<String>,
    /// 切到新会话且后台尚在首次加载时暂存的终端目录。
    pending_follow: Option<String>,
    /// 远端家目录:终端报的目录可能是 `~` / `~/x`(见
    /// [`FilesState::follow_terminal`]),展开要用它。问到之前为 `None`。
    home: Option<String>,
    /// 导航请求序号：只认最新一次（见 [`FilesState::navigate_to`]）。
    nav_seq: u64,
    /// 会话首次加载序号：快速切换多个远端窗格时丢弃过期的加载结果。
    session_load_seq: u64,
    /// 会话代数：换会话 / 重置时自增，旧会话的回包据此丢弃。
    generation: u64,
    /// 已访问会话的目录快照：切回同一会话时直接展示，再在后台静默刷新。
    session_cache: HashMap<SessionId, CachedSession>,
    /// 每个会话的目录条目 LRU 缓存：进出已访问目录零延迟切换，随后后台刷新。
    dir_cache: HashMap<SessionId, VecDeque<(String, Vec<FileNode>)>>,
    /// 当前在途的目录跳转/刷新任务：新操作到来时替换丢弃，使旧请求在 SFTP 队列中直接取消。
    browse_task: Option<Task<()>>,
    /// 当前在途的新会话首次加载任务：切走时替换丢弃以取消过期连接/读取。
    session_task: Option<Task<()>>,
    /// 当前目录的可见行缓存（见 [`RowCache`]）。
    rows: RowCache<FileRow>,
    /// 应用级传输管理器（任务与会话生命周期无关，见 [`crate::transfer_manager`]）。
    transfers: Entity<TransferManager>,
    _transfer_sub: Subscription,
    /// 拿它开预览窗口 / 推通知(见 [`FilesState::open_file`])。
    app_root: WeakEntity<AppRoot>,
    _input_sub: Subscription,
}

fn active_fs<'a>(displayed: Option<&'a SshFs>, target: Option<&SshFs>) -> Option<&'a SshFs> {
    displayed.filter(|fs| Some(*fs) == target)
}

fn request_path_sync<T: 'static>(
    root: WeakEntity<T>,
    cx: &mut App,
    sync: fn(&mut T, &mut Context<T>),
) {
    // A cached navigation can arrive synchronously from AppRoot::sync_active_context.
    cx.defer(move |cx| {
        let _ = root.update(cx, sync);
    });
}

impl FilesState {
    fn operation_fs(&self) -> Option<&SshFs> {
        active_fs(self.fs.as_ref(), self.target_fs.as_ref())
    }

    /// 有没有「必须拿到窗口才能做」的待办（路径框刷新）。
    ///
    /// 根视图据此决定即使上下文快照没变也要跑一次同步（见
    /// [`crate::AppRoot::sync_active_context`]）。
    pub(crate) fn needs_window_sync(&self) -> bool {
        self.path_input_pending || self.navigation_error.is_some()
    }

    pub(crate) fn has_transfers(&self, cx: &App) -> bool {
        !self.transfers.read(cx).transfers().is_empty()
    }

    pub(crate) fn reload_from(&mut self, session: SessionId, dir: &str, cx: &mut Context<Self>) {
        if let Some(entries) = self.dir_cache.get_mut(&session) {
            entries.retain(|(path, _)| path != dir);
        }
        if self.operation_fs().map(SshFs::session_id) == Some(session) {
            self.reload_dir(dir, cx);
        }
    }

    pub(crate) fn new(
        window: &mut Window,
        app_root: WeakEntity<AppRoot>,
        transfers: Entity<TransferManager>,
        cx: &mut Context<Self>,
    ) -> Self {
        let path_input = cx.new(|cx| InputState::new(window, cx).placeholder("输入远端目录路径"));
        let input_sub = cx.subscribe_in(
            &path_input,
            window,
            |state: &mut Self, _, event, window, cx| state.on_path_input_event(event, window, cx),
        );
        let transfer_sub = cx.observe(&transfers, |_, _, cx| cx.notify());
        Self {
            target_fs: None,
            fs: None,
            root: None,
            entries: None,
            error: None,
            loading: Vec::new(),
            selected: None,
            path_input,
            path_input_pending: false,
            completion: PathCompletion::default(),
            navigation_error: None,
            followed: None,
            pending_follow: None,
            home: None,
            nav_seq: 0,
            session_load_seq: 0,
            generation: 0,
            session_cache: HashMap::new(),
            dir_cache: HashMap::new(),
            browse_task: None,
            session_task: None,
            rows: RowCache::default(),
            transfers,
            _transfer_sub: transfer_sub,
            app_root,
            _input_sub: input_sub,
        }
    }

    fn save_current_session(&mut self) {
        if let (Some(fs), Some(root), Some(entries)) =
            (self.fs.as_ref(), self.root.as_ref(), self.entries.as_ref())
        {
            let session = fs.session_id();
            let root = root.clone();
            let entries = entries.clone();
            self.session_cache.insert(
                session,
                CachedSession {
                    root: root.clone(),
                    home: self.home.clone(),
                    followed: self.followed.clone(),
                    entries: entries.clone(),
                },
            );
            self.store_dir_cache(session, root, entries);
        }
    }

    fn cached_dir(&mut self, session: SessionId, path: &str) -> Option<Vec<FileNode>> {
        let queue = self.dir_cache.get_mut(&session)?;
        let ix = queue.iter().position(|(cached, _)| cached == path)?;
        let (key, entries) = queue.remove(ix)?;
        queue.push_back((key, entries.clone()));
        Some(entries)
    }

    fn store_dir_cache(&mut self, session: SessionId, path: String, entries: Vec<FileNode>) {
        let queue = self.dir_cache.entry(session).or_default();
        queue.retain(|(cached, _)| cached != &path);
        queue.push_back((path, entries));
        while queue.len() > DIR_CACHE_LIMIT {
            queue.pop_front();
        }
    }

    /// 与当前会话对齐；切换远端会话时优先直接展示缓存或保留旧目录，不出现空白闪烁。
    pub(crate) fn sync(
        &mut self,
        fs: Option<SshFs>,
        directory: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.target_fs != fs {
            self.save_current_session();
            self.target_fs = fs.clone();
            self.pending_follow = directory.map(ToOwned::to_owned);
            self.navigation_error = None;
            self.session_load_seq += 1;

            match fs {
                None => {
                    self.browse_task = None;
                    self.session_task = None;
                    self.completion = PathCompletion::default();
                    self.fs = None;
                    self.root = None;
                    self.followed = None;
                    self.home = None;
                    self.entries = None;
                    self.error = None;
                    self.loading.clear();
                    self.selected = None;
                    self.generation += 1;
                    self.rows.bump();
                    self.path_input_pending = false;
                    self.sync_path_input(window, cx);
                    cx.notify();
                }
                Some(next_fs) => {
                    if let Some(cached) = self.session_cache.get(&next_fs.session_id()).cloned() {
                        let refresh_dir = cached.root.clone();
                        self.session_task = None;
                        self.browse_task = None;
                        self.completion = PathCompletion::default();
                        self.fs = Some(next_fs.clone());
                        self.root = Some(cached.root);
                        self.home = cached.home;
                        self.followed = cached.followed;
                        self.entries = Some(cached.entries);
                        self.error = None;
                        self.loading.clear();
                        self.selected = None;
                        self.generation += 1;
                        self.rows.bump();
                        self.path_input_pending = false;
                        self.sync_path_input(window, cx);
                        // 立刻展示缓存内容，同时在后台静默刷新以获取最新目录项。
                        self.spawn_load(next_fs, refresh_dir, cx);
                        cx.notify();
                    } else {
                        // 首次切到未缓存的远端会话：保留当前面板内容，加载完成后一次性切换。
                        let seq = self.session_load_seq;
                        self.spawn_session_load(next_fs, directory.map(ToOwned::to_owned), seq, cx);
                        cx.notify();
                    }
                }
            }
            return;
        }
        if self.path_input_pending {
            self.path_input_pending = false;
            self.sync_path_input(window, cx);
            cx.notify();
        }
        self.show_navigation_error(window, cx);
    }

    /// 跟着终端走：远端 shell 报了个新目录就跳过去。
    ///
    /// 数据源是终端自己说出来的当前目录（见 `terminal::directory`：精确的 OSC 7，
    /// 或 Ubuntu 默认 `PS1` 放在**窗口标题**里的 `\w`）。每帧都会调一次（见
    /// [`crate::AppRoot::render`]），所以这里得是幂等的：
    ///
    /// - `self.root == directory` 时什么也不做（绝大多数帧都属于这种情况）；
    /// - 报的是**同一个**目录、但用户已经手动跳到别处时也不动（`followed` 去重）——
    ///   跟着走的意思是「shell `cd` 了我也 `cd`」，不是「把用户拽回 shell 那儿」；
    /// - 真的换了目录才跳，并记住它。
    ///
    /// ⚠️ 标题那条来源会把家目录缩成 `~`（`\w` 的行为），所以这里先展开（见
    /// [`expand_home`]）；家目录还没问到就先不动，等下一帧。
    pub(crate) fn follow_terminal(&mut self, directory: Option<&str>, cx: &mut Context<Self>) {
        let Some(directory) = directory else {
            return;
        };
        if self.target_fs != self.fs {
            self.pending_follow = Some(directory.to_string());
            return;
        }
        let Some(directory) = expand_home(directory, self.home.as_deref()) else {
            return;
        };
        let directory = directory.as_str();
        if self.fs.is_none() || self.followed.as_deref() == Some(directory) {
            return;
        }
        // 先记住终端上报值，手动跳转失败后也不拿旧目录覆盖路径框。
        self.followed = Some(directory.to_string());
        if self.completion.editing || self.root.as_deref() == Some(directory) {
            return;
        }
        self.navigate_to(directory, cx);
    }

    /// 只在确认后导航；命中目录缓存时瞬切并后台静默刷新，未命中时直接 `list_dir` 跳过前置 `stat`。
    fn navigate_to(&mut self, text: &str, cx: &mut Context<Self>) {
        let Some(fs) = self.operation_fs().cloned() else {
            return;
        };
        let Some(path) = path_input::resolve_path(
            text,
            self.root.as_deref().or(self.completion.base.as_deref()),
            self.home.as_deref(),
        ) else {
            self.navigation_failed(
                "无法解析路径，请输入绝对路径或等待远端家目录加载".into(),
                cx,
            );
            return;
        };
        let session_id = fs.session_id();
        self.completion.dismiss();
        self.path_input_pending = false;
        self.generation += 1;
        self.nav_seq += 1;
        self.loading.clear();
        let had_cache = if let Some(cached) = self.cached_dir(session_id, &path) {
            self.completion.cache.clear();
            self.completion.base = Some(path.clone());
            self.root = Some(path.clone());
            self.entries = Some(cached);
            self.error = None;
            self.selected = None;
            self.rows.bump();
            self.save_current_session();
            self.path_input_pending = true;
            self.schedule_path_sync(cx);
            cx.notify();
            true
        } else {
            false
        };
        let generation = self.generation;
        let seq = self.nav_seq;
        let bg = cx.background_spawn({
            let path = path.clone();
            async move {
                match fs.list_dir(path.clone()).await {
                    Ok(entries) => Ok(entries),
                    Err(list_error) => {
                        // 仅在 list_dir 失败时补查一次 stat，以区分「路径存在但不是目录」。
                        if let Ok(metadata) = fs.stat(path).await
                            && !metadata.is_dir
                        {
                            return Err("目标路径不是目录".to_string());
                        }
                        Err(list_error.to_string())
                    }
                }
            }
        });
        self.browse_task = Some(cx.spawn(async move |this, cx| {
            let result = bg.await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != generation || this.nav_seq != seq {
                    return;
                }
                match result {
                    Ok(entries) => {
                        let nodes = nodes_from(&path, entries);
                        this.store_dir_cache(session_id, path.clone(), nodes.clone());
                        this.completion.cache.clear();
                        this.completion.base = Some(path.clone());
                        this.root = Some(path.clone());
                        replace_listing(&mut this.entries, &mut this.selected, nodes);
                        this.error = None;
                        if !had_cache {
                            this.selected = None;
                            this.path_input_pending = true;
                            this.schedule_path_sync(cx);
                        }
                        this.rows.bump();
                        this.save_current_session();
                    }
                    Err(error) => this.navigation_failed(format!("无法打开 {path}：{error}"), cx),
                }
                cx.notify();
            });
        }));
    }

    fn navigation_failed(&mut self, message: String, cx: &mut Context<Self>) {
        self.generation += 1;
        if self.root.is_none() || self.entries.is_none() {
            self.root = None;
            self.entries = None;
            self.error = Some(message.clone());
            self.selected = None;
            self.rows.bump();
        }
        self.loading.clear();
        self.path_input_pending = false;
        self.completion.dismiss();
        self.navigation_error = Some(message);
        self.schedule_path_sync(cx);
        cx.notify();
    }

    fn schedule_path_sync(&self, cx: &mut Context<Self>) {
        request_path_sync(self.app_root.clone(), cx, AppRoot::schedule_context_sync);
    }

    fn sync_path_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.root.clone().unwrap_or_default();
        self.completion.base = self.root.clone();
        let current = self.path_input.read(cx).value();
        if current.as_ref() == text {
            return;
        }
        self.completion.value = text.clone();
        self.path_input
            .update(cx, |input, cx| input.set_value(text, window, cx));
    }

    /// 后台一次性加载新会话的家目录与初始目录列表，就绪后原子切换。
    fn spawn_session_load(
        &mut self,
        fs: SshFs,
        initial_dir: Option<String>,
        seq: u64,
        cx: &mut Context<Self>,
    ) {
        let task = cx.background_spawn({
            let fs = fs.clone();
            async move {
                let home = fs.home_dir().await?;
                let target = initial_dir
                    .as_deref()
                    .and_then(|dir| expand_home(dir, Some(&home)))
                    .unwrap_or_else(|| home.clone());
                let (dir, entries) = match fs.list_dir(target.clone()).await {
                    Ok(entries) => (target, entries),
                    Err(_) if target != home => (home.clone(), fs.list_dir(home.clone()).await?),
                    Err(error) => return Err(error),
                };
                Ok::<_, SshError>((home, dir, entries))
            }
        });
        self.session_task = Some(cx.spawn(move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let mut cx = cx.clone();
            async move {
                let result = task.await;
                let _ = this.update(&mut cx, |this, cx| {
                    if this.session_load_seq != seq || this.target_fs.as_ref() != Some(&fs) {
                        return;
                    }
                    this.save_current_session();
                    this.browse_task = None;
                    this.completion = PathCompletion::default();
                    this.generation += 1;
                    this.loading.clear();
                    this.selected = None;
                    this.rows.bump();
                    match result {
                        Ok((home, dir, entries)) => {
                            let pending = this.pending_follow.take();
                            let nodes = nodes_from(&dir, entries);
                            this.fs = Some(fs);
                            this.home = Some(home);
                            this.root = Some(dir.clone());
                            this.followed = Some(dir);
                            this.entries = Some(nodes);
                            this.error = None;
                            this.path_input_pending = true;
                            this.save_current_session();
                            this.schedule_path_sync(cx);
                            if let Some(pending) = pending {
                                this.follow_terminal(Some(&pending), cx);
                            }
                        }
                        Err(error) => {
                            this.fs = Some(fs);
                            this.home = None;
                            this.root = None;
                            this.followed = None;
                            this.entries = None;
                            this.error = Some(error.to_string());
                            this.path_input_pending = true;
                            this.schedule_path_sync(cx);
                        }
                    }
                    cx.notify();
                });
            }
        }));
    }

    /// 后台重读当前目录。
    fn spawn_load(&mut self, fs: SshFs, dir: String, cx: &mut Context<Self>) {
        self.completion.dismiss();
        self.completion.cache.clear();
        if self.loading.contains(&dir) {
            return;
        }
        self.loading.push(dir.clone());
        let generation = self.generation;
        let bg = cx.background_spawn({
            let dir = dir.clone();
            async move { fs.list_dir(dir).await }
        });
        self.browse_task = Some(cx.spawn(move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let mut cx = cx.clone();
            async move {
                let result = bg.await;
                let _ = this.update(&mut cx, |this, cx| {
                    this.loading.retain(|pending| pending != &dir);
                    if this.generation != generation {
                        return;
                    }
                    this.rows.bump();
                    let entries = match result {
                        Ok(entries) => {
                            this.error = None;
                            nodes_from(&dir, entries)
                        }
                        Err(error) => {
                            this.error = Some(error.to_string());
                            Vec::new()
                        }
                    };
                    replace_listing(&mut this.entries, &mut this.selected, entries);
                    this.save_current_session();
                    cx.notify();
                });
            }
        }));
    }

    fn rows(&mut self) -> Rc<Vec<FileRow>> {
        if let Some(rows) = self.rows.cached() {
            return rows;
        }
        let rows = self
            .entries
            .as_deref()
            .unwrap_or(&[])
            .iter()
            .enumerate()
            .map(|(ix, node)| FileRow {
                path: vec![ix],
                label: node.name.clone(),
                remote: node.path.clone(),
                kind: if node.is_dir {
                    RowKind::Dir
                } else {
                    RowKind::File
                },
            })
            .collect();
        self.rows.store(rows)
    }
    fn row(&self, ix: usize) -> Option<FileRow> {
        self.rows.row(ix)
    }

    // --------------------------------------------------------- 打开 / 上传 / 下载

    /// 「打开」:先把远端文件下到本地缓存,下完按类型交给预览窗口或系统程序。
    ///
    /// 只处理文件 —— 行上的双击与「打开」菜单项都只对文件摆。文本在那个窗口里**能改**,
    /// Ctrl+S 把内容写回远端(见 [`crate::editor_window::EditorWindow::save`]),所以请求里
    /// 还要捎上 [`SshFs`] 句柄与根实体(后者用来在写回之后让本视图把所在目录重读一次)。
    ///
    /// Classification happens after download; external opens retain their cache
    /// until a later process cleans the stale instance directory.
    pub(super) fn open_file(&mut self, path: FilePath, cx: &mut Context<Self>) {
        let (Some(fs), Some(node)) = (self.operation_fs().cloned(), self.node(&path)) else {
            return;
        };
        let (remote, name, size) = (node.path.clone(), node.name.clone(), node.size);
        let cache = PreviewCache::global(cx);
        let lease = cache.allocate(&name);
        let local = lease.path().to_path_buf();
        let transfer = fs.download_one(remote.clone(), local.clone());
        let done = TransferDone::OpenFile(FileOpenRequest {
            name: name.clone(),
            host: fs.host().to_string(),
            remote_path: remote,
            session: fs.session_id(),
            local_path: local,
            _lease: lease,
            size,
            fs: fs.clone(),
            app_root: self.app_root.clone(),
        });
        self.spawn_transfer(fs, name, None, transfer, done, cx);
    }

    /// 「下载到…」:文件走系统的**另存为**,目录走选目录 + 整个下下来。
    ///
    /// ⚠️ 目标位置要问系统(异步),所以先拿通道、再在任务里等用户选完才真的开传。
    pub(super) fn download_as(&mut self, path: FilePath, cx: &mut Context<Self>) {
        let (Some(fs), Some(node)) = (self.operation_fs().cloned(), self.node(&path)) else {
            return;
        };
        let (remote, name, is_dir) = (node.path.clone(), node.name.clone(), node.is_dir);
        let state = cx.weak_entity();

        if is_dir {
            let picked = cx.prompt_for_paths(PathPromptOptions {
                files: false,
                directories: true,
                multiple: false,
                prompt: Some("选择下载到哪个目录".into()),
            });
            cx.spawn(move |_: WeakEntity<Self>, cx: &mut AsyncApp| {
                let mut cx = cx.clone();
                async move {
                    let Ok(Ok(Some(mut picked))) = picked.await else {
                        return;
                    };
                    let Some(dir) = picked.pop() else {
                        return;
                    };
                    let _ = state.update(&mut cx, |this, cx| {
                        // 远端目录名会落在选中的目录下面。
                        if this.operation_fs() != Some(&fs) {
                            return;
                        }
                        let transfer = fs.download(vec![remote.clone()], dir);
                        this.spawn_transfer(
                            fs.clone(),
                            name.clone(),
                            None,
                            transfer,
                            TransferDone::Nothing,
                            cx,
                        );
                    });
                }
            })
            .detach();
            return;
        }

        let picked = cx.prompt_for_new_path(&download_dir(), Some(name.as_ref()));
        cx.spawn(move |_: WeakEntity<Self>, cx: &mut AsyncApp| {
            let mut cx = cx.clone();
            async move {
                let Ok(Ok(Some(target))) = picked.await else {
                    return;
                };
                let _ = state.update(&mut cx, |this, cx| {
                    if this.operation_fs() != Some(&fs) {
                        return;
                    }
                    let transfer = fs.download_one(remote.clone(), target);
                    this.spawn_transfer(
                        fs.clone(),
                        name.clone(),
                        None,
                        transfer,
                        TransferDone::Nothing,
                        cx,
                    );
                });
            }
        })
        .detach();
    }

    /// 「下载到下载目录」:不问路径,直接落到系统下载目录(单个文件重名了自动改名)。
    pub(super) fn download_to_download_dir(&mut self, path: FilePath, cx: &mut Context<Self>) {
        let (Some(fs), Some(node)) = (self.operation_fs().cloned(), self.node(&path)) else {
            return;
        };
        let dir = download_dir();
        let transfer = if node.is_dir {
            fs.download(vec![node.path.clone()], dir)
        } else {
            // 先算一个不撞的名字,免得悄悄覆盖用户已有的文件。
            fs.download_one(node.path.clone(), unique_path(dir.join(node.name.as_ref())))
        };
        self.spawn_transfer(
            fs,
            node.name.clone(),
            None,
            transfer,
            TransferDone::Nothing,
            cx,
        );
    }

    /// 「上传…」:把本地这些路径传进当前选中项所在的远端目录。
    ///
    /// 目标目录 = 选中目录 → 它本身;选中文件 → 它的父目录;什么都没选 → 当前根目录
    /// (见 [`Self::upload_target_dir`])。拖放上传走的也是这里。
    pub(super) fn start_upload(&mut self, locals: Vec<PathBuf>, cx: &mut Context<Self>) {
        if locals.is_empty() {
            return;
        }
        let (Some(fs), Some(dir)) = (self.operation_fs().cloned(), self.upload_target_dir()) else {
            return;
        };
        let label: SharedString = match locals.as_slice() {
            [one] => one
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| one.to_string_lossy().into_owned())
                .into(),
            many => format!("{} 个文件", many.len()).into(),
        };
        let transfer = fs.upload(locals, dir.clone());
        self.spawn_transfer(fs, label, Some(dir), transfer, TransferDone::Nothing, cx);
    }

    /// 上传的落地目录。
    fn upload_target_dir(&self) -> Option<String> {
        let Some(node) = self.selected.as_deref().and_then(|path| self.node(path)) else {
            return self.root.clone();
        };
        if node.is_dir {
            return Some(node.path.clone());
        }
        // 选中文件 ⇒ 传进它所在的那个目录。`join_dir` 会把空目录名拼成 `/名字`,所以
        // 「根目录下的文件」这种边界不用特判。
        Some(
            node.path
                .rsplit_once('/')
                .map(|(dir, _)| dir.to_string())
                .unwrap_or_else(|| node.path.clone()),
        )
    }

    /// 「刷新」:重读当前根目录(远端可能被别处改过)。
    pub(super) fn refresh(&mut self, cx: &mut Context<Self>) {
        if let (Some(fs), Some(root)) = (self.operation_fs().cloned(), self.root.clone()) {
            self.spawn_load(fs, root, cx);
        }
    }

    /// 跳到上一级目录（状态栏那枚按钮；根目录是 `/` 时什么也不做）。
    ///
    /// 走的是与路径框、`follow_terminal` 同一条路（[`Self::navigate_to`]：先问远端是不是目录，
    /// 是才跳），所以这里的 `parent_dir` 只是个字符串切分，切出来的东西由远端把关。
    pub(super) fn navigate_up(&mut self, cx: &mut Context<Self>) {
        let Some(parent) = self.root.as_deref().and_then(parent_dir) else {
            return;
        };
        self.navigate_to(&parent, cx);
    }

    /// 「下载」那枚按钮：把**当前选中项**下下来，**路径问用户**（没选中就什么也不做）。
    ///
    /// 走的就是行右键菜单那两项的同一条路（[`Self::download_as`]）：文件弹系统「另存为」、
    /// 目录弹「选择下载到哪个目录」再把整棵下下来。⚠️ 不要改成 `download_to_download_dir`
    /// （不问路径直落系统下载目录）—— 那是行右键菜单里另一项的事。
    pub(super) fn download_selected(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.selected.clone() else {
            return;
        };
        self.download_as(path, cx);
    }

    /// 打开选中项：文件夹进入该目录，文件沿用预览 / 系统打开流程。
    pub(super) fn open_selected(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.selected.clone() else {
            return;
        };
        let Some(is_dir) = self.node(&path).map(|node| node.is_dir) else {
            return;
        };
        if is_dir {
            let directory = self.node(&path).map(|node| node.path.clone());
            if let Some(directory) = directory {
                self.navigate_to(&directory, cx);
            }
        } else {
            self.open_file(path, cx);
        }
    }

    // --------------------------------------------------------- 新建 / 重命名 / 删除

    /// 在当前根目录下新建一个文件夹（名字来自「新建文件夹」对话框）。
    pub(super) fn create_dir(&mut self, name: String, cx: &mut Context<Self>) {
        let (Some(fs), Some(root)) = (self.operation_fs().cloned(), self.root.clone()) else {
            return;
        };
        // ⚠️ 名字里带 `/` 会让它落到别的目录去，直接挡掉（与新建文件夹的语义不符）。
        if name.contains('/') {
            self.report_error(cx, format!("名字里不能有 / ：{name}"));
            return;
        }
        let path = join_dir(&root, &name);
        self.spawn_remote_edit(name.into(), async move { fs.mkdir(path).await }, cx);
    }

    /// 在当前根目录下新建一个空文件（名字来自「新建文件」对话框）。
    pub(super) fn create_file(&mut self, name: String, cx: &mut Context<Self>) {
        let (Some(fs), Some(root)) = (self.operation_fs().cloned(), self.root.clone()) else {
            return;
        };
        if name.contains('/') {
            self.report_error(cx, format!("名字里不能有 / ：{name}"));
            return;
        }
        let path = join_dir(&root, &name);
        self.spawn_remote_edit(name.into(), async move { fs.create_file(path).await }, cx);
    }

    /// 把选中的这一项改名（新名字来自「重命名」对话框）。
    ///
    /// 移到自己原来的名字上就当没改（对话框里直接按了确认）。⚠️ 改名后**清掉选中**：
    /// `selected` 存的是下标链，重读之后那个下标已经是别的条目了。
    pub(super) fn rename_selected(&mut self, name: String, cx: &mut Context<Self>) {
        let Some(path) = self.selected.clone() else {
            return;
        };
        let Some(node) = self.node(&path) else {
            return;
        };
        let (Some(fs), Some(dir)) = (self.operation_fs().cloned(), parent_dir(&node.path)) else {
            return;
        };
        if name.contains('/') {
            self.report_error(cx, format!("名字里不能有 / ：{name}"));
            return;
        }
        let from = node.path.clone();
        let to = join_dir(&dir, &name);
        if from == to {
            return;
        }
        self.selected = None;
        self.rows.bump();
        self.spawn_remote_edit(name.into(), async move { fs.rename(from, to).await }, cx);
    }

    /// 删掉选中的这一项（目录**整棵递归**）。
    ///
    /// ⚠️ 走的是**传输通道**（与上传 / 下载同一条，不是 [`Self::spawn_remote_edit`]）:
    /// 一棵装满东西的子树删起来可能很久，这样才有**进度行**（已删几个 / 共几个，带取消）,
    /// 而且不会把浏览那条连接占住。
    ///
    /// 工具栏上的「删除」按钮已移除，保留该能力供右键菜单等入口使用。
    #[allow(dead_code)]
    pub(super) fn remove_selected(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.selected.clone() else {
            return;
        };
        let Some(node) = self.node(&path) else {
            return;
        };
        let (Some(fs), Some(root)) = (self.operation_fs().cloned(), self.root.clone()) else {
            return;
        };
        let (label, remote, is_dir) = (node.name.clone(), node.path.clone(), node.is_dir);
        self.selected = None;
        self.rows.bump();
        let transfer = fs.remove(remote, is_dir);
        // 删完重读当前根目录（那一行得从树上消失）。
        self.spawn_transfer(fs, label, Some(root), transfer, TransferDone::Nothing, cx);
    }

    /// 跑一个「改远端」的短操作：成功了重读当前目录，失败了推一条错误通知。
    ///
    /// **新建文件夹 / 新建文件 / 重命名**三条走这里 —— 它们都是**单次往返**的远端调用,
    /// 快到不存在「占住浏览连接」的问题,所以不进传输列表(也不该排在正在跑的大文件后面)。
    /// ⚠️ **删除不走这里**(它可能很久,走传输通道;见 [`Self::remove_selected`])。
    fn spawn_remote_edit(
        &mut self,
        label: SharedString,
        task: impl std::future::Future<Output = Result<(), SshError>> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        let task = cx.background_spawn(task);
        cx.spawn(move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let mut cx = cx.clone();
            async move {
                let result = task.await;
                let _ = this.update(&mut cx, |this, cx| match result {
                    // 成功了就重读当前目录:新条目 / 少掉的条目 / 改过的名字这一下就对上了。
                    Ok(()) => this.refresh(cx),
                    Err(error) => {
                        this.report_error(cx, format!("{label} 操作失败:{error}"));
                    }
                });
            }
        })
        .detach();
    }

    /// 推一条错误通知（让 [`crate::AppRoot`] 转给窗口）与一条日志。
    ///
    /// ⚠️ 成功那一路**不推**通知（见 [`Self::on_transfer_done`] 与这里同一个取舍）:
    /// 列表自己重读一遍就是反馈,弹 toast 只会盖住用户正在看的东西。失败必须说 ——
    /// 不说的话用户不知道要重试。
    fn report_error(&self, cx: &mut App, message: String) {
        log::warn!("{message}");
        let _ = self
            .app_root
            .update(cx, |root, cx| root.notify(Notification::error(message), cx));
    }

    // --------------------------------------------------------- 传输

    /// 起一条传输，任务及事件接收由应用级管理器持有。
    fn spawn_transfer(
        &mut self,
        source: SshFs,
        label: SharedString,
        refresh: Option<String>,
        transfer: Transfer,
        done: TransferDone,
        cx: &mut Context<Self>,
    ) {
        self.transfers.update(cx, |manager, cx| {
            manager.start(source, label, refresh, transfer, done, cx);
        });
    }

    /// 传完了(或被取消 / 失败):由管理器收掉任务行,这里执行相应的 UI 动作。
    ///
    /// ⚠️ **成功不推通知**:进度行消失 + 列表重读一遍就是反馈(传上去的文件会自己出现在树里),
    /// 弹 toast 只会盖住用户正在看的东西。失败必须说 —— 不说用户不知道要重试。
    pub(crate) fn on_transfer_done(
        &mut self,
        session: SessionId,
        label: SharedString,
        result: &Result<(), SshError>,
        refresh: Option<String>,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(()) => {}
            Err(SshError::Cancelled) => {}
            Err(error) => self.report_error(cx, format!("{label} 传输失败:{error}")),
        }
        if let Some(dir) = refresh {
            self.reload_from(session, &dir, cx);
        }
    }

    /// 重读当前显示的远端目录（上传 / 下载完成或预览写回后）。
    pub(crate) fn reload_dir(&mut self, dir: &str, cx: &mut Context<Self>) {
        let Some(fs) = self.operation_fs().cloned() else {
            return;
        };
        if self.root.as_deref() == Some(dir) {
            self.spawn_load(fs, dir.to_string(), cx);
        }
        // 非当前目录无需缓存；再次进入时会重新读取。
    }

    /// 状态栏 / 工具栏那几枚按钮要的判据（见 [`FilesStatus`]）。
    pub(super) fn status(&self, cx: &App) -> FilesStatus {
        let selected = self.selected.as_deref().and_then(|path| self.node(path));
        FilesStatus {
            // 根目录与路径框尚未就绪时暂不显示工具栏，避免与加载中间态错位。
            ready: self.operation_fs().is_some()
                && self.root.is_some()
                && self.path_input_visible(cx),
            can_go_up: self.root.as_deref().and_then(parent_dir).is_some(),
            selected: selected.map(|node| node.name.clone()),
            selected_is_dir: selected.is_some_and(|node| node.is_dir),
        }
    }

    /// 侧边栏虚拟列表的全部内容项。
    pub(super) fn sidebar_items(&mut self, cx: &mut Context<Self>) -> Vec<FilesItem> {
        let transfers = self.transfers.read(cx).transfers().to_vec();
        if transfers.is_empty()
            && self.error.is_none()
            && (self.root.is_none() || self.entries.is_none() || !self.path_input_visible(cx))
        {
            return Vec::new();
        }

        let rows = self.rows();
        let mut items = Vec::with_capacity(rows.len() + transfers.len() + 2);
        // 传输行摆在路径框下面、文件列表上面，保持任务进度可见。
        let state = cx.entity().downgrade();
        items.extend(transfers.iter().map(|transfer| FilesItem::Transfer {
            state: state.clone(),
            id: transfer.id,
        }));
        if self.target_fs != self.fs {
            return items;
        }
        if self.root.is_none() {
            if self.error.is_some() {
                items.push(FilesItem::Placeholder {
                    icon: IconName::FolderClosed,
                    title: "无法读取远端目录",
                    description: "当前会话的远端文件系统不可用",
                    detail: self.error.clone().map(SharedString::from),
                });
            }
            return items;
        }
        if rows.is_empty() {
            items.push(FilesItem::Placeholder {
                icon: IconName::FolderOpen,
                title: "这个目录是空的",
                description: "可以用上面的路径框跳到别的目录",
                detail: self.error.clone().map(SharedString::from),
            });
        } else {
            items.extend((0..rows.len()).map(|ix| FilesItem::Row {
                state: state.clone(),
                ix,
            }));
        }
        items
    }

    /// 单击只选择条目，不展开或导航。
    fn activate_row(&mut self, path: FilePath, cx: &mut Context<Self>) {
        self.selected = Some(path);
        cx.notify();
    }

    fn node(&self, path: &[usize]) -> Option<&FileNode> {
        let [ix] = path else {
            return None;
        };
        self.entries.as_ref()?.get(*ix)
    }
}

#[cfg(test)]
mod tests {
    use super::{join_dir, parent_dir};

    #[gpui::test]
    fn cached_path_sync_waits_for_root_update(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext as _;
        let root = cx.new(|_| false);
        root.update(cx, |synced, cx| {
            super::request_path_sync(cx.weak_entity(), cx, |flag, _| *flag = true);
            assert!(!*synced);
        });
        assert!(root.read_with(cx, |synced, _| *synced));
    }

    #[test]
    fn refresh_tracks_selected_path_across_insertions_and_removal() {
        let file = |name: &'static str| super::FileNode {
            name: name.into(),
            path: format!("/dir/{name}"),
            is_dir: false,
            size: 0,
        };
        let mut entries = Some(vec![file("b"), file("c")]);
        let mut selected = Some(vec![0]);
        super::replace_listing(
            &mut entries,
            &mut selected,
            vec![file("a"), file("b"), file("c")],
        );
        assert_eq!(selected, Some(vec![1]));
        super::replace_listing(&mut entries, &mut selected, vec![file("a"), file("c")]);
        assert_eq!(selected, None);
    }

    #[test]
    fn remote_filesystem_identity_follows_connection_instance() {
        let params = terminal::SshParams::new("example.test", 22, "user");
        let first = terminal::SshFs::new(params.clone());
        let same_connection = first.clone();
        let next_connection = terminal::SshFs::new(params);
        assert_eq!(first.session_id(), same_connection.session_id());
        assert_ne!(first.session_id(), next_connection.session_id());
    }

    #[test]
    fn operations_require_the_active_connection() {
        let params = terminal::SshParams::new("example.test", 22, "user");
        let displayed = terminal::SshFs::new(params.clone());
        let next = terminal::SshFs::new(params);
        assert!(super::active_fs(Some(&displayed), Some(&next)).is_none());
        assert!(super::active_fs(Some(&displayed), None).is_none());
        assert!(super::active_fs(Some(&displayed), Some(&displayed.clone())).is_some());
    }

    /// 状态栏那枚「上一目录」:根目录 `/` 没有上一级(所以按不了),其余往上一层层切。
    #[test]
    fn parent_dir_stops_at_the_root() {
        assert_eq!(parent_dir("/"), None);
        assert_eq!(parent_dir(""), None);
        assert_eq!(parent_dir("//"), None);
        assert_eq!(parent_dir("/home"), Some("/".to_string()));
        assert_eq!(parent_dir("/home/me"), Some("/home".to_string()));
        // 尾部的分隔符不算一层(路径框里手打 `/home/me/` 也该退到 `/home`)。
        assert_eq!(parent_dir("/home/me/"), Some("/home".to_string()));
    }

    /// 上一目录之后 `join_dir` 要能把名字拼回同一个路径(两个函数是配对的)。
    #[test]
    fn parent_dir_round_trips_with_join_dir() {
        let child = join_dir("/home/me", "work");
        assert_eq!(child, "/home/me/work");
        assert_eq!(parent_dir(&child), Some("/home/me".to_string()));
    }
}
