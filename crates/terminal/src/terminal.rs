mod builder;
mod colors;
mod mappings;
mod process;

mod alacritty;
mod backend;
pub use builder::{MAX_SCROLL_HISTORY_LINES, TerminalBuilder, insert_zed_terminal_env};
pub use colors::{
    TerminalColors, get_color_at_index, is_app_chosen_exact_color, is_default_background_color,
    rgba_color,
};
pub use shell_integration::{
    HistoryEvent, LaunchOptions, LocalSessionSetup, OscDecoder, PreparedShell, PromptEvent,
    SessionResources, ShellMetadata,
};
mod lifecycle;
mod observed_pty;
mod prompt;
pub use lifecycle::ConnectionState;
use lifecycle::Lifecycle;
use process::foreground_process_command_from_argv;
mod directory;
mod parser_events;
mod pty_info;

use anyhow::Result;
use log::trace;

use futures::{
    FutureExt, StreamExt,
    channel::mpsc::{UnboundedReceiver, unbounded},
};

use mappings::mouse::{
    alt_scroll, grid_point, grid_point_and_side, mouse_button_report, mouse_moved_report,
    scroll_report,
};

use serde::{Deserialize, Serialize};
use ssh::{SshEvent, SshSession};
use std::collections::{HashMap, VecDeque};

use util::{paths::PathStyle, truncate_and_trailoff};

pub use alacritty_terminal::vte::ansi::{Color, NamedColor, Rgb};
use alacritty_terminal::vte::ansi::{Processor, StdSyncHandler};
use std::{
    borrow::Cow,
    cmp::{self, min},
    fmt::{self, Display, Formatter},
    ops::{BitOr, BitOrAssign, Deref},
    path::PathBuf,
    process::ExitStatus,
    sync::Arc,
    time::{Duration, Instant},
};
use thiserror::Error;

use crate::backend::TerminalBackend;
pub use crate::backend::TerminalTarget;

/// 远端会话用的类型（连接参数、主机密钥确认、远端文件系统）从 [`ssh`] crate 透出 ——
/// 视图层与应用层不必自己依赖 `ssh`。
pub use ssh::{
    AUTH_PROMPT_TIMEOUT, AuthPrompt, AuthPromptKind, AuthPromptResponse, CancelToken,
    HostKeyDecision, HostKeyPrompt, KeyboardInteractiveChallenge, RemoteEntry, RemoteMeta,
    SessionId, SshAuth, SshError, SshExec, SshFs, SshParams, Transfer, TransferEvent,
    TransferProgress,
};

use gpui::{
    App, AppContext as _, BackgroundExecutor, Bounds, ClipboardItem, Context, EventEmitter,
    Keystroke, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels,
    Point as GpuiPoint, ScrollEvent, Size, Task, TouchPhase, Window, actions, px,
};

use crate::alacritty::{
    AlacrittyCell, AlacrittyHyperlink, AlacrittySearch, AlacrittyTerm, AlacrittyTermConfig,
    AlacrittyTermLock, HyperlinkMatch, RegexSearches, apply_config, clear_saved_screen,
    display_offset, find_from_terminal_point, full_content_range, make_content, resize,
    screen_lines, scroll_display, scroll_to_point, search_matches, selection_text,
    set_default_cursor_style, set_selection as set_term_selection,
    toggle_vi_mode as toggle_term_vi_mode, total_lines, update_selection as update_term_selection,
    update_selection_to_vi_cursor, update_vi_cursor_for_scroll, vi_goto_point, vi_motion,
};
use crate::directory::{DirectoryScanner, RemoteDirectory};
use crate::mappings::colors::to_vte_rgb;
use crate::mappings::keys::to_esc_str;

/// Cooperative yield to the async executor so other tasks (e.g. rendering)
/// can make progress. Replaces `futures_lite::future::yield_now`.
fn yield_now() -> impl std::future::Future<Output = ()> {
    let mut yielded = false;
    std::future::poll_fn(move |cx| {
        if yielded {
            std::task::Poll::Ready(())
        } else {
            yielded = true;
            cx.waker().wake_by_ref();
            std::task::Poll::Pending
        }
    })
}

#[derive(Clone, Copy, Debug)]
enum Scroll {
    Delta(i32),
    PageUp,
    PageDown,
    Top,
    Bottom,
}

#[derive(Clone, Copy, Debug)]
enum ViMotion {
    Up,
    Down,
    Left,
    Right,
    First,
    Last,
    FirstOccupied,
    High,
    Middle,
    Low,
    WordLeft,
    WordRight,
    WordRightEnd,
    Bracket,
}

#[derive(Clone, Debug)]
pub struct Search {
    search: AlacrittySearch,
}

#[derive(Clone, Debug)]
struct Selection {
    ty: SelectionType,
    start: SelectionAnchor,
    end: SelectionAnchor,
    head: Point,
}

#[derive(Clone, Copy, Debug)]
struct SelectionAnchor {
    point: Point,
    side: SelectionSide,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SelectionSide {
    Left,
    Right,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SelectionType {
    Simple,
    Semantic,
    Lines,
}

impl Selection {
    fn new(selection_type: SelectionType, point: Point, side: SelectionSide) -> Self {
        let anchor = SelectionAnchor { point, side };
        Self {
            ty: selection_type,
            start: anchor,
            end: anchor,
            head: point,
        }
    }

    fn simple_range(range: Range) -> Self {
        let mut selection = Self::new(SelectionType::Simple, range.start(), SelectionSide::Left);
        selection.update(range.end(), SelectionSide::Right);
        selection
    }

    fn update(&mut self, point: Point, side: SelectionSide) {
        self.end = SelectionAnchor { point, side };
        self.head = point;
    }
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub struct Hyperlink {
    data: HyperlinkData,
}

#[derive(Debug, Clone, Eq, PartialEq)]
enum HyperlinkData {
    Alacritty(AlacrittyHyperlink),
    Owned { id: Option<Arc<str>>, uri: Arc<str> },
}

#[derive(Default, Debug, Clone, Eq, PartialEq)]
pub struct Cell {
    cell: AlacrittyCell,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexedCell {
    pub point: Point,
    pub cell: Cell,
}

impl Deref for IndexedCell {
    type Target = Cell;

    #[inline]
    fn deref(&self) -> &Cell {
        &self.cell
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Modes(u32);

impl Modes {
    pub const NONE: Self = Self(0);
    pub const APP_CURSOR: Self = Self(1 << 0);
    pub const APP_KEYPAD: Self = Self(1 << 1);
    pub const SHOW_CURSOR: Self = Self(1 << 2);
    pub const LINE_WRAP: Self = Self(1 << 3);
    pub const ORIGIN: Self = Self(1 << 4);
    pub const INSERT: Self = Self(1 << 5);
    pub const LINE_FEED_NEW_LINE: Self = Self(1 << 6);
    pub const FOCUS_IN_OUT: Self = Self(1 << 7);
    pub const ALTERNATE_SCROLL: Self = Self(1 << 8);
    pub const BRACKETED_PASTE: Self = Self(1 << 9);
    pub const SGR_MOUSE: Self = Self(1 << 10);
    pub const UTF8_MOUSE: Self = Self(1 << 11);
    pub const ALT_SCREEN: Self = Self(1 << 12);
    pub const MOUSE_REPORT_CLICK: Self = Self(1 << 13);
    pub const MOUSE_DRAG: Self = Self(1 << 14);
    pub const MOUSE_MOTION: Self = Self(1 << 15);
    pub const VI: Self = Self(1 << 16);
    pub const MOUSE_MODE: Self =
        Self(Self::MOUSE_REPORT_CLICK.0 | Self::MOUSE_DRAG.0 | Self::MOUSE_MOTION.0);

    pub const fn empty() -> Self {
        Self::NONE
    }

    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    pub const fn intersects(self, other: Self) -> bool {
        self.0 & other.0 != 0
    }

    pub fn insert(&mut self, other: Self) {
        self.0 |= other.0;
    }

    pub fn remove(&mut self, other: Self) {
        self.0 &= !other.0;
    }
}

impl BitOr for Modes {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self::Output {
        Self(self.0 | rhs.0)
    }
}

impl BitOrAssign for Modes {
    fn bitor_assign(&mut self, rhs: Self) {
        self.insert(rhs);
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Cursor {
    pub shape: CursorShape,
    pub point: Point,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CursorShape {
    Block,
    Underline,
    Bar,
    HollowBlock,
    Hidden,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AlternateScroll {
    On,
    Off,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct Point {
    pub line: i32,
    pub column: usize,
}

impl Point {
    pub fn new(line: i32, column: usize) -> Self {
        Self { line, column }
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct Range {
    start: Point,
    end: Point,
}

impl Range {
    pub fn new(start: Point, end: Point) -> Self {
        Self { start, end }
    }

    pub fn start(&self) -> Point {
        self.start
    }

    pub fn end(&self) -> Point {
        self.end
    }

    pub fn contains(&self, point: Point) -> bool {
        self.start <= point && point <= self.end
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SelectionRange {
    pub start: Point,
    pub end: Point,
    pub is_block: bool,
}

impl SelectionRange {
    pub fn point_range(self) -> Range {
        Range::new(self.start, self.end)
    }
}

// TODO: Un-pub
#[derive(Clone)]
pub struct Content {
    /// Changed display rows since the previous snapshot. None invalidates every row.
    pub dirty_rows: Option<Vec<bool>>,
    pub cells: Vec<IndexedCell>,
    pub mode: Modes,
    pub display_offset: usize,
    pub history_size: usize,
    pub selection_text: Option<String>,
    pub selection: Option<SelectionRange>,
    pub cursor: Cursor,
    pub cursor_char: char,
    pub terminal_bounds: TerminalBounds,
    pub last_hovered_word: Option<HoveredWord>,
    pub scrolled_to_top: bool,
    pub scrolled_to_bottom: bool,
    /// 视口最下面那一行是否被内容占用（光标已在/越过它，或该行有非空格字符）。
    /// 渲染层据此决定是否把网格「底部锚定」，见 `terminal_element.rs::prepaint`。
    pub bottom_row_occupied: bool,
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub struct HoveredWord {
    pub word: String,
    pub word_match: Range,
    pub id: usize,
}

impl Default for Content {
    fn default() -> Self {
        Content {
            cells: Default::default(),
            mode: Default::default(),
            display_offset: Default::default(),
            history_size: 0,
            selection_text: Default::default(),
            selection: Default::default(),
            cursor: Cursor {
                shape: CursorShape::Block,
                point: Point::new(0, 0),
            },
            cursor_char: Default::default(),
            terminal_bounds: Default::default(),
            last_hovered_word: None,
            scrolled_to_top: false,
            scrolled_to_bottom: false,
            bottom_row_occupied: false,
            dirty_rows: None,
        }
    }
}

#[derive(PartialEq, Eq)]
enum SelectionPhase {
    Selecting,
    Ended,
}

#[cfg(test)]
mod domain_tests {
    use super::*;

    #[test]
    fn terminal_cell_clone_shares_extra_storage() {
        let mut cell = Cell::default();
        cell.push_zerowidth('a');

        let clone = cell.clone();

        match (&cell.cell.extra, &clone.cell.extra) {
            (Some(extra), Some(clone_extra)) => assert!(Arc::ptr_eq(extra, clone_extra)),
            _ => panic!("expected extra storage on both cells"),
        }
    }
}

actions!(
    terminal,
    [
        /// Clears the terminal screen.
        Clear,
        /// Copies selected text to the clipboard.
        Copy,
        /// Pastes from the clipboard.
        Paste,
        /// Pastes the text from the clipboard.
        PasteText,
        /// Shows the character palette for special characters.
        ShowCharacterPalette,
        /// Searches for text in the terminal.
        SearchTest,
        /// Scrolls up by one line.
        ScrollLineUp,
        /// Scrolls down by one line.
        ScrollLineDown,
        /// Scrolls up by one page.
        ScrollPageUp,
        /// Scrolls down by one page.
        ScrollPageDown,
        /// Scrolls up by half a page.
        ScrollHalfPageUp,
        /// Scrolls down by half a page.
        ScrollHalfPageDown,
        /// Scrolls to the top of the terminal buffer.
        ScrollToTop,
        /// Scrolls to the bottom of the terminal buffer.
        ScrollToBottom,
        /// Toggles vi mode in the terminal.
        ToggleViMode,
        /// Selects all text in the terminal.
        SelectAll,
    ]
);

const DEBUG_TERMINAL_WIDTH: Pixels = px(500.);
const DEBUG_TERMINAL_HEIGHT: Pixels = px(30.);
const DEBUG_CELL_WIDTH: Pixels = px(5.);
const DEBUG_LINE_HEIGHT: Pixels = px(5.);

///Upward flowing events, for changing the title and such
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    ShellContext(&'static str, String),
    ShellCommand(String),
    ShellHistory(HistoryEvent),
    Prompt(PromptEvent),
    TitleChanged,
    BreadcrumbsChanged,
    CloseTerminal,
    Bell,
    Wakeup,
    BlinkChanged(bool),
    SelectionsChanged,
    NewNavigationTarget(Option<MaybeNavigationTarget>),
    Open(MaybeNavigationTarget),
    /// 需要用户确认一台未知主机的主机密钥（远端会话）。
    ///
    /// 握手线程在等 [`HostKeyPrompt::respond`]，不回答就超时放弃连接 ——
    /// 宿主拿到这个事件要在 [`HOST_KEY_TIMEOUT`](ssh::HOST_KEY_TIMEOUT) 内弹窗。
    HostKeyPrompt(HostKeyPrompt),
    /// 认证阶段需要宿主交互输入（加密私钥口令或 `keyboard-interactive` 质询）。
    AuthPrompt(AuthPrompt),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathLikeTarget {
    /// File system path, absolute or relative, existing or not.
    /// Might have line and column number(s) attached as `file.rs:1:23`
    pub maybe_path: String,
    /// Current working directory of the terminal
    pub terminal_dir: Option<PathBuf>,
}

/// A string inside terminal, potentially useful as a URI that can be opened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MaybeNavigationTarget {
    /// HTTP, git, etc. string determined by the `URL_REGEX` regex.
    Url(String),
    /// File system path, absolute or relative, existing or not.
    /// Might have line and column number(s) attached as `file.rs:1:23`
    PathLike(PathLikeTarget),
}

#[derive(Clone)]
enum InternalEvent {
    Resize(TerminalBounds),
    Clear,
    // FocusNextMatch,
    Scroll(Scroll),
    ScrollToHistoryLine(usize),
    ScrollToPoint(Point),
    SetSelection(Option<Selection>),
    UpdateSelection(GpuiPoint<Pixels>),
    FindHyperlink(GpuiPoint<Pixels>, bool),
    ProcessHyperlink(HyperlinkMatch, bool),
    // Whether keep selection when copy
    Copy(Option<bool>),
    // Vi mode events
    ToggleViMode,
    ViMotion(ViMotion),
    MoveViCursorToPoint(Point),
}

type ClipboardFormatter = Arc<dyn Fn(&str) -> String + Sync + Send + 'static>;
type ColorFormatter = Arc<dyn Fn(Rgb) -> String + Sync + Send + 'static>;
type TextAreaSizeFormatter = Arc<dyn Fn(TerminalBounds) -> String + Sync + Send + 'static>;

#[derive(Clone)]
pub(crate) enum TerminalBackendEvent {
    ShellContext(&'static str, String),
    ShellCommand(String),
    ShellHistory(HistoryEvent),
    Prompt(PromptEvent),
    MouseCursorDirty,
    Title(String),
    ResetTitle,
    ClipboardStore(String),
    ClipboardLoad(ClipboardFormatter),
    ColorRequest(usize, ColorFormatter),
    PtyWrite(String),
    TextAreaSizeRequest(TextAreaSizeFormatter),
    CursorBlinkingChange,
    Wakeup,
    Bell,
    Exit,
    ChildExit(ExitStatus),
}

impl fmt::Debug for TerminalBackendEvent {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::MouseCursorDirty => f.write_str("MouseCursorDirty"),
            Self::Title(title) => write!(f, "Title({title})"),
            Self::ResetTitle => f.write_str("ResetTitle"),
            Self::ClipboardStore(data) => write!(f, "ClipboardStore({data})"),
            Self::ClipboardLoad(_) => f.write_str("ClipboardLoad"),
            Self::ColorRequest(index, _) => write!(f, "ColorRequest({index})"),
            Self::PtyWrite(output) => write!(f, "PtyWrite({output})"),
            Self::TextAreaSizeRequest(_) => f.write_str("TextAreaSizeRequest"),
            Self::CursorBlinkingChange => f.write_str("CursorBlinkingChange"),
            Self::Wakeup => f.write_str("Wakeup"),
            Self::Bell => f.write_str("Bell"),
            Self::Exit => f.write_str("Exit"),
            Self::ChildExit(status) => write!(f, "ChildExit({status})"),
            Self::Prompt(event) => write!(f, "Prompt({event:?})"),
            Self::ShellCommand(_) => f.write_str("ShellCommand"),
            Self::ShellHistory(_) => f.write_str("ShellHistory"),
            Self::ShellContext(_, _) => f.write_str("ShellContext"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalBounds {
    pub cell_width: Pixels,
    pub line_height: Pixels,
    pub bounds: Bounds<Pixels>,
}

impl TerminalBounds {
    pub fn new(line_height: Pixels, cell_width: Pixels, bounds: Bounds<Pixels>) -> Self {
        TerminalBounds {
            cell_width,
            line_height,
            bounds,
        }
    }

    pub fn num_lines(&self) -> usize {
        // Tolerance to prevent f32 precision from losing a row:
        // `(rows * device_line_height / scale) / (device_line_height / scale)` can
        // drift by up to ~2 ULPs below `rows` at non-power-of-two DPI scales (e.g. 1.5x).
        let raw = self.bounds.size.height / self.line_height;
        (raw + 1e-4).floor() as usize
    }

    pub fn num_columns(&self) -> usize {
        let raw = self.bounds.size.width / self.cell_width;
        (raw + 1e-4).floor() as usize
    }

    pub fn height(&self) -> Pixels {
        self.bounds.size.height
    }

    pub fn width(&self) -> Pixels {
        self.bounds.size.width
    }

    pub fn cell_width(&self) -> Pixels {
        self.cell_width
    }

    pub fn line_height(&self) -> Pixels {
        self.line_height
    }
}

impl Default for TerminalBounds {
    fn default() -> Self {
        TerminalBounds::new(
            DEBUG_LINE_HEIGHT,
            DEBUG_CELL_WIDTH,
            Bounds {
                origin: GpuiPoint::default(),
                size: Size {
                    width: DEBUG_TERMINAL_WIDTH,
                    height: DEBUG_TERMINAL_HEIGHT,
                },
            },
        )
    }
}

/// 与 zed 上游一致：只保证「至少一个 cell」，**不设任何最小行列下限**。
///
/// ⚠️ 别再往这里加尺寸下限（曾加过 `MIN_CONSOLE_ROWS`）：丢内容的根因是 Windows PTY
/// 后端，已用随包的 WT `conpty.dll` 解决，见 `crates/alacrterm/src/conpty_backend.rs`。
fn normalize_terminal_bounds(mut bounds: TerminalBounds) -> TerminalBounds {
    bounds.bounds.size.height = cmp::max(bounds.line_height, bounds.height());
    bounds.bounds.size.width = cmp::max(bounds.cell_width, bounds.width());
    bounds
}

#[derive(Error, Debug)]
pub struct TerminalError {
    pub directory: Option<PathBuf>,
    pub program: Option<String>,
    pub args: Option<Vec<String>>,
    pub title_override: Option<String>,
    pub source: std::io::Error,
}

impl TerminalError {
    fn fmt_directory(&self) -> String {
        self.directory
            .clone()
            .map(|path| {
                match path
                    .into_os_string()
                    .into_string()
                    .map_err(|os_str| format!("<non-utf8 path> {}", os_str.to_string_lossy()))
                {
                    Ok(s) => s,
                    Err(s) => s,
                }
            })
            .unwrap_or_else(|| "<none specified>".to_string())
    }

    fn fmt_shell(&self) -> String {
        if let Some(title_override) = &self.title_override {
            format!(
                "{} {} ({})",
                self.program.as_deref().unwrap_or("<system defined shell>"),
                self.args
                    .as_ref()
                    .into_iter()
                    .flatten()
                    .map(String::as_str)
                    .collect::<Vec<_>>()
                    .join(" "),
                title_override
            )
        } else {
            format!(
                "{} {}",
                self.program.as_deref().unwrap_or("<system defined shell>"),
                self.args
                    .as_ref()
                    .into_iter()
                    .flatten()
                    .map(String::as_str)
                    .collect::<Vec<_>>()
                    .join(" ")
            )
        }
    }
}

impl Display for TerminalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let dir_string: String = self.fmt_directory();
        let shell = self.fmt_shell();

        write!(
            f,
            "Working directory: {} Shell command: `{}`, IOError: {}",
            dir_string, shell, self.source
        )
    }
}

pub struct Terminal {
    /// 谁在搬字节：本地 PTY 或远端 SSH（见 [`backend`]）。
    backend: TerminalBackend,
    parser_events: parser_events::ParserEvents,
    parser_events_sender: futures::channel::mpsc::UnboundedSender<TerminalBackendEvent>,
    /// SSH 事件流（**只**在 SSH 后端下为 `Some`），[`Terminal::subscribe`] 会把它取走并
    /// 起一个任务把远端字节喂进模拟器 —— 本地 PTY 那条由 alacritty 事件循环代劳。
    ssh_events: Option<UnboundedReceiver<SshEvent>>,
    /// 终端按真实尺寸重排之前攒下的远端输出（见 [`Terminal::feed_remote_bytes`]）。
    ssh_pending: Option<Vec<u8>>,
    /// 远端 shell 上报的当前目录（标准报告或宿主解码的 Shell 元数据）。
    ///
    /// **只有远端会话**可能有：[`Terminal::working_directory`] 取的是本地 PTY 前台进程的
    /// cwd，远端没有本地进程可采样，所以那条路恒为 `None` —— 远端目录只能由远端 shell
    /// 自己说出来。
    remote_cwd: RemoteDirectory,
    /// 是否已经按真实尺寸重排过一次（见 [`Terminal::feed_remote_bytes`]）。
    resized_once: bool,
    /// 会话运行状态：本地 PTY 创建后运行，远端等待 Connected；退出后统一结束。
    ///
    /// 远端在它变真之前，同一份连接参数还不能拿去做别的连接（那时主机密钥可能还没确认，
    /// 见 [`Terminal::remote_fs`]）。
    lifecycle: Lifecycle,
    snapshot_dirty: bool,
    content_generation: u64,
    term: Arc<AlacrittyTermLock>,
    term_config: AlacrittyTermConfig,
    output_processor: Processor<StdSyncHandler>,
    events: VecDeque<InternalEvent>,
    /// This is only used for mouse mode cell change detection
    last_mouse: Option<(Point, SelectionSide)>,
    pub matches: Vec<Range>,
    pub last_content: Content,
    pub selection_head: Option<Point>,

    pub breadcrumb_text: String,
    title_override: Option<String>,
    scroll_px: Pixels,
    next_link_id: usize,
    selection_phase: SelectionPhase,
    hyperlink_regex_searches: RegexSearches,
    vi_mode_enabled: bool,
    is_remote_terminal: bool,
    last_mouse_move_time: Instant,
    last_hyperlink_search_position: Option<GpuiPoint<Pixels>>,
    mouse_down_hyperlink: Option<HyperlinkMatch>,
    /// 最近一次左键在**窗口坐标**下按下的位置，用于 [`SELECTION_DRAG_THRESHOLD`] 判定。
    mouse_down_position: Option<GpuiPoint<Pixels>>,
    #[cfg(windows)]
    shell_program: Option<String>,
    template: CopyTemplate,
    child_exited: Option<ExitStatus>,
    keyboard_input_sent: bool,
    event_loop_task: Task<Result<(), anyhow::Error>>,
    backend_event_task: Task<Result<(), anyhow::Error>>,
    sync_task: Task<()>,
    background_executor: BackgroundExecutor,
    path_style: PathStyle,
}

struct CopyTemplate {
    target: TerminalTarget,
    env: HashMap<String, String>,
    options: LaunchOptions,
}

/// Whether to keep the selection after copying it to the clipboard.
const KEEP_SELECTION_ON_COPY: bool = true;
/// Whether selecting text with the mouse automatically copies it to the clipboard.
const COPY_ON_SELECT: bool = true;

const FIND_HYPERLINK_THROTTLE_PX: Pixels = px(5.0);

/// 左键按下后，指针至少移动这么多逻辑像素才开始拖拽选择。
///
/// 防的是「点击窗口让它获得焦点时抖 1~2px 就进入选择」—— 配合 `COPY_ON_SELECT`
/// 会直接把剪贴板覆盖掉。取值对齐 gpui `div` 的拖拽阈值（zed 上游同为 `2.0`）。
const SELECTION_DRAG_THRESHOLD: f64 = 2.0;

/// 终端拿到真实尺寸之前最多攒多少远端字节（见 [`Terminal::feed_remote_bytes`]）。
///
/// 正常情况下这个窗口只有一两帧，攒不到 1 KiB；这个上限防的是「远端在首帧前猛吐输出」。
const SSH_PENDING_LIMIT: usize = 256 * 1024;

/// Drive the production parser and snapshot builder without a GPUI window.
#[doc(hidden)]
pub fn snapshot_workload() -> impl FnMut(&[u8]) -> usize {
    let (sender, _receiver) = futures::channel::mpsc::unbounded();
    let term = alacritty::new_term(
        &AlacrittyTermConfig::default(),
        TerminalBounds::default(),
        sender,
    );
    let mut parser = Processor::<StdSyncHandler>::new();
    let mut content = Content::default();
    move |bytes| {
        let mut term = term.lock();
        parser.advance(&mut *term, bytes);
        content = make_content(&mut term, &mut content);
        std::hint::black_box(&content).cells.len()
    }
}

/// Scan SSH metadata across successive chunks on one connection.
#[doc(hidden)]
pub fn scanner_workload() -> impl FnMut(&[u8]) -> usize {
    let mut scanner = RemoteScanner::default();
    move |bytes| std::hint::black_box(scanner.scan(bytes, None)).events.len()
}

#[derive(Default)]
struct RemoteScanner {
    prompt: prompt::PromptScanner,
    directory: DirectoryScanner,
}

#[derive(Default)]
struct RemoteMetadata {
    events: Vec<TerminalBackendEvent>,
    directory: Option<directory::Report>,
}

impl RemoteScanner {
    fn scan(&mut self, bytes: &[u8], decoder: Option<OscDecoder>) -> RemoteMetadata {
        let mut events: Vec<_> = self
            .prompt
            .feed(bytes, decoder)
            .into_iter()
            .map(TerminalBackendEvent::Prompt)
            .collect();
        events.extend(
            self.prompt
                .history()
                .into_iter()
                .map(TerminalBackendEvent::ShellHistory),
        );
        events.extend(
            self.prompt
                .commands()
                .into_iter()
                .map(TerminalBackendEvent::ShellCommand),
        );
        events.extend(
            self.prompt
                .context()
                .into_iter()
                .map(|(key, value)| TerminalBackendEvent::ShellContext(key, value)),
        );
        RemoteMetadata {
            events,
            directory: self.directory.feed(bytes),
        }
    }
}

#[test]
fn remote_metadata_survives_fragmented_batches() {
    let mut scanner = RemoteScanner::default();
    assert!(
        scanner
            .scan(b"\x1b]7;file://host/tmp", None)
            .directory
            .is_none()
    );
    let data = scanner.scan(b"\x07\x1b]133;A\x07", None);
    assert_eq!(data.directory, Some(directory::Report::Osc7("/tmp".into())));
    assert!(matches!(
        data.events.as_slice(),
        [TerminalBackendEvent::Prompt(_)]
    ));
}

impl Terminal {
    fn start_ssh_events(&mut self, mut events: UnboundedReceiver<SshEvent>, cx: &Context<Self>) {
        let epoch = self.lifecycle.epoch();
        let decoder = self.template.options.osc_decoder;
        let mut scanner = RemoteScanner::default();
        self.event_loop_task = cx.spawn(async move |terminal, cx| {
            while let Some(first) = events.next().await {
                // Bound each UI update by both event count and bytes. Do not delay
                // the first event; drain only output already available in the queue.
                let mut batch = vec![(first, RemoteMetadata::default())];
                let mut bytes = match &batch[0].0 {
                    SshEvent::Data(data) => data.len(),
                    _ => 0,
                };
                while batch.len() < 64 && bytes < 64 * 1024 {
                    let Some(Some(event)) = events.next().now_or_never() else {
                        break;
                    };
                    if let SshEvent::Data(data) = &event {
                        bytes += data.len();
                    }
                    batch.push((event, RemoteMetadata::default()));
                }
                // Keep a single scanner per connection. Await each batch so permits,
                // event ordering and reconnect cancellation follow the existing pump.
                let scan = move || {
                    for (event, metadata) in &mut batch {
                        if let SshEvent::Data(data) = event {
                            *metadata = scanner.scan(data, decoder);
                        }
                    }
                    (scanner, batch)
                };
                let (next, batch) = if bytes >= 8192 {
                    cx.background_spawn(async move { scan() }).await
                } else {
                    scan()
                };
                scanner = next;
                let current = terminal.update(cx, |terminal, cx| {
                    if !terminal.lifecycle.is_current(epoch) {
                        return false;
                    }
                    for (event, metadata) in batch {
                        for message in metadata.events {
                            let _ = terminal.parser_events_sender.unbounded_send(message);
                        }
                        if let Some(report) = metadata.directory {
                            terminal.remote_cwd.report(report);
                        }
                        terminal.process_ssh_event(event, cx);
                    }
                    terminal.schedule_sync_timeout(cx);
                    cx.emit(Event::Wakeup);
                    cx.notify();
                    true
                })?;
                if !current {
                    break;
                }
                yield_now().await;
            }
            anyhow::Ok(())
        });
    }

    fn schedule_sync_timeout(&mut self, cx: &mut Context<Self>) {
        let Some(deadline) = self.output_processor.sync_timeout().sync_timeout() else {
            return;
        };
        self.sync_task = cx.spawn(async move |terminal, cx| {
            cx.background_executor()
                .timer(deadline.saturating_duration_since(std::time::Instant::now()))
                .await;
            let _ = terminal.update(cx, |terminal, cx| {
                if terminal
                    .output_processor
                    .sync_timeout()
                    .sync_timeout()
                    .is_some_and(|deadline| deadline <= std::time::Instant::now())
                {
                    terminal
                        .output_processor
                        .stop_sync(&mut *terminal.term.lock());
                    terminal.snapshot_dirty = true;
                    terminal.drain_parser_events(cx);
                    cx.emit(Event::Wakeup);
                    cx.notify();
                }
            });
        });
    }

    fn drain_parser_events(&mut self, cx: &mut Context<Self>) {
        while let Some(event) = self.parser_events.try_next() {
            self.process_event(event, cx);
        }
    }

    fn process_pty_event(&mut self, event: TerminalBackendEvent, cx: &mut Context<Self>) {
        self.process_event(event, cx);
    }

    /// 处理一条 SSH 事件。
    ///
    /// 本地那条路是「alacritty 事件循环把字节写进 term，只发一条 `Wakeup` 告诉我们重绘」；
    /// SSH 没有那层，所以**字节由本函数亲手写进 term**（顺手补一次重绘）。
    fn process_ssh_event(&mut self, event: SshEvent, cx: &mut Context<Self>) {
        // Connection progress belongs in logs, not in the remote terminal stream.
        if let SshEvent::Status(text) = &event {
            log::debug!("SSH: {text}");
            return;
        }
        self.snapshot_dirty = true;
        match event {
            SshEvent::Status(_) => unreachable!("SSH status was handled above"),
            SshEvent::Data(bytes) => {
                self.feed_remote_bytes(&bytes);
            }
            // 连接可用了：文件管理器据此才敢去连远端文件系统（见 [`Self::remote_fs`]）。
            SshEvent::Connected => {
                self.lifecycle.connected();
            }
            // 首次连接某台主机：交给界面弹窗问用户（握手线程在等回答）。
            SshEvent::HostKeyPrompt(prompt) => {
                cx.emit(Event::HostKeyPrompt(prompt));
                return;
            }
            // 认证交互：加密私钥口令或 keyboard-interactive 质询（认证线程在等回答）。
            SshEvent::AuthPrompt(prompt) => {
                cx.emit(Event::AuthPrompt(prompt));
                return;
            }
            SshEvent::Closed {
                exit_status,
                reason,
            } => {
                if let Some(reason) = reason {
                    // 断开原因必须留在网格里（面板不会关，用户要能回头看）。见
                    // [`TerminalView::handle_terminal_event`] 的 `CloseTerminal` 分支。
                    log::warn!("SSH 会话结束:{reason}");
                    self.feed_remote_bytes(format!("\r\n\x1b[31m{reason}\x1b[0m\r\n").as_bytes());
                }
                // ⚠️ 这里只能传 `None`：那个参数要的是 `std::process::ExitStatus`（不透明类型，
                // 只能由真进程拿到），远端的退出码没有对应的本地进程。传 `None` 不会改变
                // 「面板保留」的行为 —— `register_task_finished` 对 `None` 走同一条分支。
                let _ = exit_status;
                self.register_task_finished(None, cx);
            }
        }
        self.drain_parser_events(cx);
    }

    /// 把远端字节**原样**喂给终端模拟器。
    ///
    /// ⚠️ 不做 LF→CRLF 改写：远端的输出来自真 PTY，换行本来就带着 CR，再改写会把画面弄乱。
    ///
    /// ⚠️ 另一个坑：建会话时终端还只有一个**占位尺寸**（[`TerminalBounds::default`]，见
    /// [`TerminalBuilder::new`]），此时写进去的东西会被随后的第一次重排顶出可视区
    /// （alacritty `Grid::grow_lines` 在没历史行时会把已有内容整体上滚）。所以先攒着，
    /// 等第一次按真实尺寸重排时再一次性补写。
    ///
    /// SSH 元数据由事件泵在解析 ANSI 之前按顺序提取。
    fn feed_remote_bytes(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        if !self.resized_once {
            let pending = self.ssh_pending.get_or_insert_with(Vec::new);
            if pending.len() + bytes.len() <= SSH_PENDING_LIMIT {
                pending.extend_from_slice(bytes);
                return;
            }
            // 首帧之前就攒了这么多（远端在猛吐输出）：别等了，连同攒下的一起写。
            self.resized_once = true;
        }

        let pending = self.ssh_pending.take().unwrap_or_default();
        let mut term = self.term.lock();
        if !pending.is_empty() {
            self.output_processor.advance(&mut *term, &pending);
        }
        if self
            .output_processor
            .sync_timeout()
            .sync_timeout()
            .is_some_and(|deadline| deadline <= std::time::Instant::now())
        {
            self.output_processor.stop_sync(&mut *term);
        }
        self.output_processor.advance(&mut *term, bytes);
    }

    fn process_event(&mut self, event: TerminalBackendEvent, cx: &mut Context<Self>) {
        self.snapshot_dirty = true;
        match event {
            TerminalBackendEvent::Prompt(event) => cx.emit(Event::Prompt(event)),
            TerminalBackendEvent::ShellCommand(command) => cx.emit(Event::ShellCommand(command)),
            TerminalBackendEvent::ShellHistory(history) => cx.emit(Event::ShellHistory(history)),
            TerminalBackendEvent::ShellContext(key, value) => {
                if self.template.target.is_ssh() {
                    self.remote_cwd.context(key, &value);
                }
                cx.emit(Event::ShellContext(key, value))
            }
            TerminalBackendEvent::Title(title) => {
                // ignore default shell program title change as windows always sends those events
                // and it would end up showing the shell executable path in breadcrumbs
                #[cfg(windows)]
                if self
                    .shell_program
                    .as_ref()
                    .map(|e| *e == title)
                    .unwrap_or(false)
                {
                    return;
                }

                self.breadcrumb_text = title;
                cx.emit(Event::BreadcrumbsChanged);
            }
            TerminalBackendEvent::ResetTitle => {
                self.breadcrumb_text = String::new();
                cx.emit(Event::BreadcrumbsChanged);
            }
            TerminalBackendEvent::ClipboardStore(data) => {
                cx.write_to_clipboard(ClipboardItem::new_string(data))
            }
            TerminalBackendEvent::ClipboardLoad(format) => {
                self.write_to_pty(
                    match &cx.read_from_clipboard().and_then(|item| item.text()) {
                        // The terminal only supports pasting strings, not images.
                        Some(text) => format(text),
                        _ => format(""),
                    }
                    .into_bytes(),
                )
            }
            TerminalBackendEvent::PtyWrite(out) => self.write_to_pty(out.into_bytes()),
            TerminalBackendEvent::TextAreaSizeRequest(format) => {
                self.write_to_pty(format(self.last_content.terminal_bounds).into_bytes())
            }
            TerminalBackendEvent::CursorBlinkingChange => {
                let terminal = self.term.lock();
                let blinking = terminal.cursor_style().blinking;
                cx.emit(Event::BlinkChanged(blinking));
            }
            TerminalBackendEvent::Bell => {
                cx.emit(Event::Bell);
            }
            TerminalBackendEvent::Exit => self.register_task_finished(None, cx),
            TerminalBackendEvent::MouseCursorDirty => {
                //NOOP, Handled in render
            }
            TerminalBackendEvent::Wakeup => {
                cx.emit(Event::Wakeup);

                // 远端没有本地进程可采样，标题只能靠远端自己发 OSC 0/2。
                if let Some(info) = self.backend.local_process_info() {
                    info.emit_title_changed_if_changed(cx);
                }
            }
            TerminalBackendEvent::ColorRequest(index, format) => {
                // It's important that the color request is processed here to retain relative order
                // with other PTY writes. Otherwise applications might witness out-of-order
                // responses to requests. For example: An application sending `OSC 11 ; ? ST`
                // (color request) followed by `CSI c` (request device attributes) would receive
                // the response to `CSI c` first.
                // Instead of locking, we could store the colors in `self.last_content`. But then
                // we might respond with out of date value if a "set color" sequence is immediately
                // followed by a color request sequence.

                let color = self.term.lock().colors()[index].unwrap_or_else(|| {
                    to_vte_rgb(get_color_at_index(index, &TerminalColors::dark()))
                });
                self.write_to_pty(format(color).into_bytes());
            }
            TerminalBackendEvent::ChildExit(exit_status) => {
                self.register_task_finished(Some(exit_status), cx);
            }
        }
    }

    pub fn selection_started(&self) -> bool {
        self.selection_phase == SelectionPhase::Selecting
    }

    fn process_terminal_event(
        &mut self,
        event: &InternalEvent,
        term: &mut AlacrittyTerm,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            &InternalEvent::Resize(new_bounds) => {
                let new_bounds = normalize_terminal_bounds(new_bounds);
                trace!("Resizing: new_bounds={new_bounds:?}");

                self.last_content.terminal_bounds = new_bounds;

                self.backend.resize(new_bounds);

                resize(term, new_bounds);

                // 第一次拿到真实尺寸：把之前攒下的远端输出补写进去（见 `feed_remote_bytes`）。
                // 放在 `resize` 之后，这样它们是写进**已重排过**的网格里，不会被顶掉。
                self.resized_once = true;
                if let Some(pending) = self.ssh_pending.take()
                    && !pending.is_empty()
                {
                    self.output_processor.advance(term, &pending);
                    cx.emit(Event::Wakeup);
                }

                // If there are matches we need to emit a wake up event to
                // invalidate the matches and recalculate their locations
                // in the new terminal layout
                if !self.matches.is_empty() {
                    cx.emit(Event::Wakeup);
                }
            }
            InternalEvent::Clear => {
                trace!("Clearing");
                clear_saved_screen(term);
                cx.emit(Event::Wakeup);
            }
            InternalEvent::ScrollToHistoryLine(line) => {
                if let Some(scroll) = crate::alacritty::history_scroll(term, *line) {
                    self.process_terminal_event(&InternalEvent::Scroll(scroll), term, window, cx);
                }
            }
            InternalEvent::Scroll(scroll) => {
                trace!("Scrolling: scroll={scroll:?}");
                scroll_display(term, *scroll);
                self.refresh_hovered_word(window, cx);

                if self.vi_mode_enabled {
                    update_vi_cursor_for_scroll(term, *scroll);
                    if let Some(selection_head) = update_selection_to_vi_cursor(term) {
                        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
                        if let Some(selection_text) = selection_text(term) {
                            cx.write_to_primary(ClipboardItem::new_string(selection_text));
                        }

                        self.selection_head = Some(selection_head);
                        cx.emit(Event::SelectionsChanged)
                    }
                }
            }
            InternalEvent::SetSelection(selection) => {
                trace!("Setting selection: selection={selection:?}");
                set_term_selection(term, selection.as_ref());

                #[cfg(any(target_os = "linux", target_os = "freebsd"))]
                if let Some(selection_text) = selection_text(term) {
                    cx.write_to_primary(ClipboardItem::new_string(selection_text));
                }

                if let Some(selection) = selection {
                    self.selection_head = Some(selection.head);
                }
                cx.emit(Event::SelectionsChanged)
            }
            InternalEvent::UpdateSelection(position) => {
                trace!("Updating selection: position={position:?}");
                let (point, side) = grid_point_and_side(
                    *position,
                    self.last_content.terminal_bounds,
                    display_offset(term),
                );

                if update_term_selection(term, point, side) {
                    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
                    if let Some(selection_text) = selection_text(term) {
                        cx.write_to_primary(ClipboardItem::new_string(selection_text));
                    }

                    self.selection_head = Some(point);
                    cx.emit(Event::SelectionsChanged)
                }
            }

            InternalEvent::Copy(keep_selection) => {
                trace!("Copying selection: keep_selection={keep_selection:?}");
                if let Some(txt) = selection_text(term) {
                    cx.write_to_clipboard(ClipboardItem::new_string(txt));
                    if !keep_selection.unwrap_or(KEEP_SELECTION_ON_COPY) {
                        self.events.push_back(InternalEvent::SetSelection(None));
                    }
                }
            }
            InternalEvent::ScrollToPoint(point) => {
                trace!("Scrolling to point: point={point:?}");
                scroll_to_point(term, *point);
                self.refresh_hovered_word(window, cx);
            }
            InternalEvent::MoveViCursorToPoint(point) => {
                trace!("Move vi cursor to point: point={point:?}");
                vi_goto_point(term, *point);
                self.refresh_hovered_word(window, cx);
            }
            InternalEvent::ToggleViMode => {
                trace!("Toggling vi mode");
                self.vi_mode_enabled = !self.vi_mode_enabled;
                toggle_term_vi_mode(term);
            }
            InternalEvent::ViMotion(motion) => {
                trace!("Performing vi motion: motion={motion:?}");
                vi_motion(term, *motion);
            }
            InternalEvent::FindHyperlink(position, open) => {
                trace!("Finding hyperlink at position: position={position:?}, open={open:?}");

                let point = grid_point(
                    *position,
                    self.last_content.terminal_bounds,
                    display_offset(term),
                );

                match find_from_terminal_point(
                    term,
                    point,
                    &mut self.hyperlink_regex_searches,
                    self.path_style,
                ) {
                    Some(hyperlink) => {
                        self.process_hyperlink(hyperlink, *open, cx);
                    }
                    None => {
                        self.last_content.last_hovered_word = None;
                        cx.emit(Event::NewNavigationTarget(None));
                    }
                }
            }
            InternalEvent::ProcessHyperlink(hyperlink, open) => {
                self.process_hyperlink(hyperlink.clone(), *open, cx);
            }
        }
    }

    fn process_hyperlink(&mut self, hyperlink: HyperlinkMatch, open: bool, cx: &mut Context<Self>) {
        let HyperlinkMatch {
            text: maybe_url_or_path,
            is_url,
            range,
        } = hyperlink;
        let prev_hovered_word = self.last_content.last_hovered_word.take();

        let target = if is_url {
            if let Some(path) = maybe_url_or_path.strip_prefix("file://") {
                let decoded_path = percent_encoding::percent_decode_str(path)
                    .decode_utf8()
                    .map(|decoded| decoded.into_owned())
                    .unwrap_or(path.to_owned());

                MaybeNavigationTarget::PathLike(PathLikeTarget {
                    maybe_path: decoded_path,
                    terminal_dir: self.working_directory(),
                })
            } else {
                MaybeNavigationTarget::Url(maybe_url_or_path.clone())
            }
        } else {
            MaybeNavigationTarget::PathLike(PathLikeTarget {
                maybe_path: maybe_url_or_path.clone(),
                terminal_dir: self.working_directory(),
            })
        };

        if open {
            cx.emit(Event::Open(target));
        } else {
            self.update_selected_word(prev_hovered_word, range, maybe_url_or_path, target, cx);
        }
    }

    fn find_hyperlink_at_point(&mut self, point: Point) -> Option<HyperlinkMatch> {
        let term_lock = self.term.lock();
        find_from_terminal_point(
            &term_lock,
            point,
            &mut self.hyperlink_regex_searches,
            self.path_style,
        )
    }

    fn update_selected_word(
        &mut self,
        prev_word: Option<HoveredWord>,
        word_match: Range,
        word: String,
        navigation_target: MaybeNavigationTarget,
        cx: &mut Context<Self>,
    ) {
        if let Some(prev_word) = prev_word
            && prev_word.word == word
            && prev_word.word_match == word_match
        {
            self.last_content.last_hovered_word = Some(HoveredWord {
                word,
                word_match,
                id: prev_word.id,
            });
            return;
        }

        self.last_content.last_hovered_word = Some(HoveredWord {
            word,
            word_match,
            id: self.next_link_id(),
        });
        cx.emit(Event::NewNavigationTarget(Some(navigation_target)));
        cx.notify()
    }

    fn next_link_id(&mut self) -> usize {
        let res = self.next_link_id;
        self.next_link_id = self.next_link_id.wrapping_add(1);
        res
    }

    pub fn last_content(&self) -> &Content {
        &self.last_content
    }

    pub fn set_cursor_shape(&mut self, cursor_shape: CursorShape) {
        self.snapshot_dirty = true;
        set_default_cursor_style(&mut self.term_config, cursor_shape);
        apply_config(&self.term, &self.term_config);
    }

    pub fn total_lines(&self) -> usize {
        total_lines(&self.term.lock_unfair())
    }

    /// Snapshot history size and distance from the bottom; alternate screens have no scrollback UI.
    pub fn scrollback_state(&self) -> Option<(usize, usize)> {
        if self.last_content.mode.contains(Modes::ALT_SCREEN) {
            return None;
        }
        Some((
            self.last_content.history_size,
            self.last_content.display_offset,
        ))
    }

    /// Queue an absolute history position, evaluated after earlier scroll/resize events.
    pub fn scroll_to_history_line(&mut self, line: usize) {
        self.events
            .push_back(InternalEvent::ScrollToHistoryLine(line));
    }

    pub fn viewport_lines(&self) -> usize {
        screen_lines(&self.term.lock_unfair())
    }

    //To test:
    //- Activate match on terminal (scrolling and selection)
    //- Editor search snapping behavior

    pub fn set_matches(&mut self, matches: Vec<Range>, cx: &mut Context<Self>) {
        self.matches = matches;
        cx.notify();
    }

    pub fn clear_matches(&mut self, cx: &mut Context<Self>) {
        if !self.matches.is_empty() {
            self.matches.clear();
        }
        self.set_selection(None);
        cx.notify();
    }

    pub fn selected_text(&self) -> Option<&str> {
        self.last_content.selection_text.as_deref()
    }

    pub fn activate_match(&mut self, index: usize) {
        if let Some(search_match) = self.matches.get(index).cloned() {
            self.set_selection(Some(Selection::simple_range(search_match)));
            if self.vi_mode_enabled {
                self.events
                    .push_back(InternalEvent::MoveViCursorToPoint(search_match.end()));
            } else {
                self.events
                    .push_back(InternalEvent::ScrollToPoint(search_match.start()));
            }
        }
    }

    pub fn select_matches(&mut self, matches: &[Range]) {
        let matches_to_select = self
            .matches
            .iter()
            .filter(|self_match| matches.contains(self_match))
            .cloned()
            .collect::<Vec<_>>();
        for match_to_select in matches_to_select {
            self.set_selection(Some(Selection::simple_range(match_to_select)));
        }
    }

    pub fn select_all(&mut self) {
        let term = self.term.lock();
        let range = full_content_range(&term);
        drop(term);
        self.set_selection(Some(Selection::simple_range(range)));
    }

    fn set_selection(&mut self, selection: Option<Selection>) {
        self.events
            .push_back(InternalEvent::SetSelection(selection));
    }

    pub fn copy(&mut self, keep_selection: Option<bool>) {
        self.events.push_back(InternalEvent::Copy(keep_selection));
    }

    pub fn clear(&mut self) {
        self.events.push_back(InternalEvent::Clear)
    }

    pub fn scroll_line_up(&mut self) {
        self.events
            .push_back(InternalEvent::Scroll(Scroll::Delta(1)));
    }

    pub fn scroll_up_by(&mut self, lines: usize) {
        self.events
            .push_back(InternalEvent::Scroll(Scroll::Delta(lines as i32)));
    }

    pub fn scroll_line_down(&mut self) {
        self.events
            .push_back(InternalEvent::Scroll(Scroll::Delta(-1)));
    }

    pub fn scroll_down_by(&mut self, lines: usize) {
        self.events
            .push_back(InternalEvent::Scroll(Scroll::Delta(-(lines as i32))));
    }

    pub fn scroll_page_up(&mut self) {
        self.events.push_back(InternalEvent::Scroll(Scroll::PageUp));
    }

    pub fn scroll_page_down(&mut self) {
        self.events
            .push_back(InternalEvent::Scroll(Scroll::PageDown));
    }

    pub fn scroll_to_top(&mut self) {
        self.events.push_back(InternalEvent::Scroll(Scroll::Top));
    }

    pub fn scroll_to_bottom(&mut self) {
        self.events.push_back(InternalEvent::Scroll(Scroll::Bottom));
    }

    pub fn scrolled_to_top(&self) -> bool {
        self.last_content.scrolled_to_top
    }

    pub fn scrolled_to_bottom(&self) -> bool {
        self.last_content.scrolled_to_bottom
    }

    ///Resize the terminal and the PTY.
    pub fn set_size(&mut self, new_bounds: TerminalBounds) {
        let new_bounds = normalize_terminal_bounds(new_bounds);

        let old_bounds = self.last_content.terminal_bounds;
        self.last_content.terminal_bounds = new_bounds;

        // Avoid spamming PTY resizes on pixel-level size changes (e.g. while dragging edges),
        // since those can generate excessive SIGWINCH/reflows and cause visible flicker.
        let requires_resize = old_bounds.num_lines() != new_bounds.num_lines()
            || old_bounds.num_columns() != new_bounds.num_columns()
            || old_bounds.cell_width != new_bounds.cell_width
            || old_bounds.line_height != new_bounds.line_height;

        if !requires_resize {
            return;
        }

        match self.events.back_mut() {
            Some(InternalEvent::Resize(pending_bounds)) => *pending_bounds = new_bounds,
            _ => self.events.push_back(InternalEvent::Resize(new_bounds)),
        }
    }

    /// Write the input payload to the terminal backend(本地 PTY 或远端 SSH 信道)。
    fn write_to_pty(&self, input: impl Into<Cow<'static, [u8]>>) {
        let input = input.into();
        if log::log_enabled!(log::Level::Debug) {
            if let Ok(str) = str::from_utf8(&input) {
                log::debug!("Writing to PTY: {:?}", str);
            } else {
                log::debug!("Writing to PTY: {:?}", input);
            }
        }
        self.backend.write(input);
    }

    pub fn input(&mut self, input: impl Into<Cow<'static, [u8]>>) {
        self.events.push_back(InternalEvent::Scroll(Scroll::Bottom));
        self.events.push_back(InternalEvent::SetSelection(None));

        self.keyboard_input_sent = true;
        let input = input.into();

        self.write_to_pty(input);
    }

    pub fn toggle_vi_mode(&mut self) {
        self.events.push_back(InternalEvent::ToggleViMode);
    }

    pub fn vi_motion(&mut self, keystroke: &Keystroke) {
        if !self.vi_mode_enabled {
            return;
        }

        let key: Cow<'_, str> = if keystroke.modifiers.shift {
            Cow::Owned(keystroke.key.to_uppercase())
        } else {
            Cow::Borrowed(keystroke.key.as_str())
        };

        let motion: Option<ViMotion> = match key.as_ref() {
            "h" | "left" => Some(ViMotion::Left),
            "j" | "down" => Some(ViMotion::Down),
            "k" | "up" => Some(ViMotion::Up),
            "l" | "right" => Some(ViMotion::Right),
            "w" => Some(ViMotion::WordRight),
            "b" if !keystroke.modifiers.control => Some(ViMotion::WordLeft),
            "e" => Some(ViMotion::WordRightEnd),
            "%" => Some(ViMotion::Bracket),
            "$" => Some(ViMotion::Last),
            "0" => Some(ViMotion::First),
            "^" => Some(ViMotion::FirstOccupied),
            "H" => Some(ViMotion::High),
            "M" => Some(ViMotion::Middle),
            "L" => Some(ViMotion::Low),
            _ => None,
        };

        if let Some(motion) = motion {
            let cursor = self.last_content.cursor.point;
            let cursor_pos = GpuiPoint {
                x: cursor.column as f32 * self.last_content.terminal_bounds.cell_width,
                y: cursor.line as f32 * self.last_content.terminal_bounds.line_height,
            };
            self.events
                .push_back(InternalEvent::UpdateSelection(cursor_pos));
            self.events.push_back(InternalEvent::ViMotion(motion));
            return;
        }

        let scroll_motion = match key.as_ref() {
            "g" => Some(Scroll::Top),
            "G" => Some(Scroll::Bottom),
            "b" if keystroke.modifiers.control => Some(Scroll::PageUp),
            "f" if keystroke.modifiers.control => Some(Scroll::PageDown),
            "d" if keystroke.modifiers.control => {
                let amount = self.last_content.terminal_bounds.line_height().to_f64() as i32 / 2;
                Some(Scroll::Delta(-amount))
            }
            "u" if keystroke.modifiers.control => {
                let amount = self.last_content.terminal_bounds.line_height().to_f64() as i32 / 2;
                Some(Scroll::Delta(amount))
            }
            _ => None,
        };

        if let Some(scroll_motion) = scroll_motion {
            self.events.push_back(InternalEvent::Scroll(scroll_motion));
            return;
        }

        match key.as_ref() {
            "v" => {
                let point = self.last_content.cursor.point;
                let selection_type = SelectionType::Simple;
                let side = SelectionSide::Right;
                let selection = Selection::new(selection_type, point, side);
                self.events
                    .push_back(InternalEvent::SetSelection(Some(selection)));
            }

            "escape" => {
                self.events.push_back(InternalEvent::SetSelection(None));
            }

            "y" => {
                self.copy(Some(false));
            }

            "i" => {
                self.scroll_to_bottom();
                self.toggle_vi_mode();
            }
            _ => {}
        }
    }

    pub fn try_keystroke(&mut self, keystroke: &Keystroke, option_as_meta: bool) -> bool {
        if self.vi_mode_enabled {
            self.vi_motion(keystroke);
            return true;
        }

        // Keep default terminal behavior
        let esc = to_esc_str(keystroke, self.last_content.mode, option_as_meta);
        if let Some(esc) = esc {
            match esc {
                Cow::Borrowed(string) => self.input(string.as_bytes()),
                Cow::Owned(string) => self.input(string.into_bytes()),
            };
            true
        } else {
            false
        }
    }

    pub fn try_modifiers_change(
        &mut self,
        modifiers: &Modifiers,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .last_content
            .terminal_bounds
            .bounds
            .contains(&window.mouse_position())
            && modifiers.secondary(cx)
        {
            self.refresh_hovered_word(window, cx);
        }
        cx.notify();
    }

    ///Paste text into the terminal
    pub fn paste(&mut self, text: &str) {
        let paste_text = if self.last_content.mode.contains(Modes::BRACKETED_PASTE) {
            format!("{}{}{}", "\x1b[200~", text.replace('\x1b', ""), "\x1b[201~")
        } else {
            text.replace("\r\n", "\r").replace('\n', "\r")
        };

        self.input(paste_text.into_bytes());
    }

    pub fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.snapshot_dirty && self.events.is_empty() {
            return;
        }
        let term = self.term.clone();
        let mut terminal = term.lock_unfair();
        //Note that the ordering of events matters for event processing
        self.snapshot_dirty |= !self.events.is_empty();
        while let Some(e) = self.events.pop_front() {
            self.process_terminal_event(&e, &mut terminal, window, cx)
        }

        if self.snapshot_dirty {
            self.last_content = make_content(&mut terminal, &mut self.last_content);
            self.snapshot_dirty = false;
            self.content_generation = self.content_generation.wrapping_add(1);
        }
    }

    /// Changes only when the render snapshot is rebuilt.
    pub fn content_generation(&self) -> u64 {
        self.content_generation
    }

    pub fn focus_in(&self) {
        if self.last_content.mode.contains(Modes::FOCUS_IN_OUT) {
            self.write_to_pty("\x1b[I".as_bytes());
        }
    }

    pub fn focus_out(&mut self) {
        if self.last_content.mode.contains(Modes::FOCUS_IN_OUT) {
            self.write_to_pty("\x1b[O".as_bytes());
        }
    }

    fn mouse_changed(&mut self, point: Point, side: SelectionSide) -> bool {
        let changed = self.last_mouse != Some((point, side));
        self.last_mouse = Some((point, side));
        changed
    }

    pub fn mouse_mode(&self, shift: bool) -> bool {
        self.last_content.mode.intersects(Modes::MOUSE_MODE) && !shift
    }

    pub fn mouse_move(&mut self, e: &MouseMoveEvent, cx: &mut Context<Self>) {
        let position = e.position - self.last_content.terminal_bounds.bounds.origin;
        if self.mouse_mode(e.modifiers.shift) {
            let (point, side) = grid_point_and_side(
                position,
                self.last_content.terminal_bounds,
                self.last_content.display_offset,
            );

            if self.mouse_changed(point, side) {
                let bytes = mouse_moved_report(
                    point,
                    e.pressed_button,
                    e.modifiers,
                    self.last_content.mode,
                );

                if let Some(bytes) = bytes {
                    self.write_to_pty(bytes);
                }
            }
        } else {
            self.schedule_find_hyperlink(e.modifiers, e.position, cx);
        }
        cx.notify();
    }

    fn schedule_find_hyperlink(
        &mut self,
        modifiers: Modifiers,
        position: GpuiPoint<Pixels>,
        cx: &App,
    ) {
        if self.selection_phase == SelectionPhase::Selecting
            || !modifiers.secondary(cx)
            || !self.last_content.terminal_bounds.bounds.contains(&position)
        {
            self.last_content.last_hovered_word = None;
            return;
        }

        // Throttle hyperlink searches to avoid excessive processing
        let now = Instant::now();
        if self.last_hyperlink_search_position.is_none_or(|last_pos| {
            // Only search if mouse moved significantly or enough time passed
            let distance_moved = ((position.x - last_pos.x).abs()
                + (position.y - last_pos.y).abs())
                > FIND_HYPERLINK_THROTTLE_PX;
            let time_elapsed = now.duration_since(self.last_mouse_move_time).as_millis() > 100;
            distance_moved || time_elapsed
        }) {
            self.last_mouse_move_time = now;
            self.last_hyperlink_search_position = Some(position);
            self.events.push_back(InternalEvent::FindHyperlink(
                position - self.last_content.terminal_bounds.bounds.origin,
                false,
            ));
        }
    }

    pub fn select_word_at_event_position(&mut self, e: &MouseDownEvent) {
        let position = e.position - self.last_content.terminal_bounds.bounds.origin;
        let (point, side) = grid_point_and_side(
            position,
            self.last_content.terminal_bounds,
            self.last_content.display_offset,
        );
        let selection = Selection::new(SelectionType::Semantic, point, side);
        self.events
            .push_back(InternalEvent::SetSelection(Some(selection)));
    }

    pub fn mouse_drag(
        &mut self,
        e: &MouseMoveEvent,
        region: Bounds<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let position = e.position - self.last_content.terminal_bounds.bounds.origin;
        if !self.mouse_mode(e.modifiers.shift) {
            if let Some(hyperlink) = &self.mouse_down_hyperlink {
                let point = grid_point(
                    position,
                    self.last_content.terminal_bounds,
                    self.last_content.display_offset,
                );

                if !hyperlink.range.contains(point) {
                    self.mouse_down_hyperlink = None;
                } else {
                    return;
                }
            }

            // 忽略微小的指针移动：点击窗口使其获得焦点的那个点击常常会抖 1~2px，
            // 如果就此开始选择，配上 `COPY_ON_SELECT` 会把剪贴板直接覆盖掉。
            // 与 gpui `div` 的拖拽阈值保持一致（zed 上游同上）。
            if self.selection_phase != SelectionPhase::Selecting
                && let Some(mouse_down_position) = self.mouse_down_position
                && (e.position - mouse_down_position).magnitude() <= SELECTION_DRAG_THRESHOLD
            {
                return;
            }

            self.selection_phase = SelectionPhase::Selecting;
            let (point, side) = grid_point_and_side(
                position,
                self.last_content.terminal_bounds,
                self.last_content.display_offset,
            );

            let scroll_lines = if !self.last_content.mode.contains(Modes::ALT_SCREEN) {
                self.drag_line_delta(e, region)
            } else {
                None
            };

            if !self.mouse_changed(point, side) && scroll_lines.is_none() {
                return;
            }

            // Alacritty has the same ordering, of first updating the selection
            // then scrolling 15ms later
            if let Some(ix) = self
                .events
                .iter()
                .rposition(|event| matches!(event, InternalEvent::UpdateSelection(_)))
            {
                self.events.remove(ix);
            }
            self.events
                .push_back(InternalEvent::UpdateSelection(position));

            // Doesn't make sense to scroll the alt screen
            if let Some(scroll_lines) = scroll_lines {
                self.events
                    .push_back(InternalEvent::Scroll(Scroll::Delta(scroll_lines)));
            }

            cx.notify();
        }
    }

    fn drag_line_delta(&self, e: &MouseMoveEvent, region: Bounds<Pixels>) -> Option<i32> {
        let top = region.origin.y;
        let bottom = region.bottom_left().y;

        let scroll_lines = if e.position.y < top {
            let scroll_delta = (top - e.position.y).pow(1.1);
            (scroll_delta / self.last_content.terminal_bounds.line_height).ceil() as i32
        } else if e.position.y > bottom {
            let scroll_delta = -((e.position.y - bottom).pow(1.1));
            (scroll_delta / self.last_content.terminal_bounds.line_height).floor() as i32
        } else {
            return None;
        };

        Some(scroll_lines.clamp(-3, 3))
    }

    pub fn mouse_down(&mut self, e: &MouseDownEvent, cx: &mut Context<Self>) {
        let position = e.position - self.last_content.terminal_bounds.bounds.origin;
        let point = grid_point(
            position,
            self.last_content.terminal_bounds,
            self.last_content.display_offset,
        );

        if e.button == MouseButton::Left
            && e.modifiers.secondary(cx)
            && !self.mouse_mode(e.modifiers.shift)
        {
            self.mouse_down_hyperlink = self.find_hyperlink_at_point(point);

            if self.mouse_down_hyperlink.is_some() {
                return;
            }
        }

        if self.mouse_mode(e.modifiers.shift) {
            let bytes =
                mouse_button_report(point, e.button, e.modifiers, true, self.last_content.mode);

            if let Some(bytes) = bytes {
                self.write_to_pty(bytes);
            }
        } else {
            match e.button {
                MouseButton::Left => {
                    self.mouse_down_position = Some(e.position);
                    let (point, side) = grid_point_and_side(
                        position,
                        self.last_content.terminal_bounds,
                        self.last_content.display_offset,
                    );

                    let selection_type = match e.click_count {
                        0 => return, //This is a release
                        1 => Some(SelectionType::Simple),
                        2 => Some(SelectionType::Semantic),
                        3 => Some(SelectionType::Lines),
                        _ => None,
                    };

                    if selection_type == Some(SelectionType::Simple) && e.modifiers.shift {
                        if self.last_content.selection.is_some() {
                            // 已有选区：Shift+点击 = 把选区延伸到该点
                            self.events
                                .push_back(InternalEvent::UpdateSelection(position));
                        } else {
                            // 还没有选区：程序开启了鼠标追踪时，Shift 是「绕过程序、
                            // 直接选文本」的逃生通道，所以先在这里锚一个选区，
                            // 交给后续拖拽去延伸。
                            self.events.push_back(InternalEvent::SetSelection(Some(
                                Selection::new(SelectionType::Simple, point, side),
                            )));
                        }
                        return;
                    }

                    let selection = selection_type
                        .map(|selection_type| Selection::new(selection_type, point, side));

                    if let Some(selection) = selection {
                        self.events
                            .push_back(InternalEvent::SetSelection(Some(selection)));
                    }
                }
                #[cfg(any(target_os = "linux", target_os = "freebsd"))]
                MouseButton::Middle => {
                    if let Some(item) = cx.read_from_primary() {
                        let text = item.text().unwrap_or_default();
                        self.paste(&text);
                    }
                }
                _ => {}
            }
        }
    }

    pub fn mouse_up(&mut self, e: &MouseUpEvent, cx: &Context<Self>) {
        let position = e.position - self.last_content.terminal_bounds.bounds.origin;
        if self.mouse_mode(e.modifiers.shift) {
            let point = grid_point(
                position,
                self.last_content.terminal_bounds,
                self.last_content.display_offset,
            );

            let bytes =
                mouse_button_report(point, e.button, e.modifiers, false, self.last_content.mode);

            if let Some(bytes) = bytes {
                self.write_to_pty(bytes);
            }
        } else {
            if e.button == MouseButton::Left && COPY_ON_SELECT {
                self.copy(Some(true));
            }

            if let Some(mouse_down_hyperlink) = self.mouse_down_hyperlink.take() {
                let point = grid_point(
                    position,
                    self.last_content.terminal_bounds,
                    self.last_content.display_offset,
                );

                if let Some(mouse_up_hyperlink) = self.find_hyperlink_at_point(point)
                    && mouse_down_hyperlink == mouse_up_hyperlink
                {
                    self.events
                        .push_back(InternalEvent::ProcessHyperlink(mouse_up_hyperlink, true));
                    self.selection_phase = SelectionPhase::Ended;
                    self.last_mouse = None;
                    self.mouse_down_position = None;
                    return;
                }
            }

            //Hyperlinks
            if self.selection_phase == SelectionPhase::Ended {
                let mouse_cell_index =
                    content_index_for_mouse(position, &self.last_content.terminal_bounds);
                if let Some(link) = self
                    .last_content
                    .cells
                    .get(mouse_cell_index)
                    .and_then(|cell| cell.hyperlink())
                {
                    cx.open_url(link.uri());
                } else if e.modifiers.secondary(cx) {
                    self.events
                        .push_back(InternalEvent::FindHyperlink(position, true));
                }
            }
        }

        self.selection_phase = SelectionPhase::Ended;
        self.last_mouse = None;
        self.mouse_down_position = None;
    }

    ///Scroll the terminal
    pub fn scroll_wheel(&mut self, e: &ScrollEvent, scroll_multiplier: f32) {
        let mouse_mode = self.mouse_mode(e.modifiers.shift);
        let scroll_multiplier = if mouse_mode { 1. } else { scroll_multiplier };

        if let Some(scroll_lines) = self.determine_scroll_lines(e, scroll_multiplier)
            && scroll_lines != 0
        {
            if mouse_mode {
                let point = grid_point(
                    e.position - self.last_content.terminal_bounds.bounds.origin,
                    self.last_content.terminal_bounds,
                    self.last_content.display_offset,
                );

                if let Some(scrolls) = scroll_report(point, scroll_lines, e, self.last_content.mode)
                {
                    for scroll in scrolls {
                        self.write_to_pty(scroll);
                    }
                };
            } else if self
                .last_content
                .mode
                .contains(Modes::ALT_SCREEN | Modes::ALTERNATE_SCROLL)
                && !e.modifiers.shift
            {
                self.write_to_pty(alt_scroll(scroll_lines));
            } else {
                self.events
                    .push_back(InternalEvent::Scroll(Scroll::Delta(scroll_lines)));
            }
        }
    }

    fn refresh_hovered_word(&mut self, window: &Window, cx: &App) {
        self.schedule_find_hyperlink(window.modifiers(), window.mouse_position(), cx);
    }

    fn determine_scroll_lines(&mut self, e: &ScrollEvent, scroll_multiplier: f32) -> Option<i32> {
        let line_height = self.last_content.terminal_bounds.line_height;
        match e.touch_phase {
            /* Reset scroll state on started */
            TouchPhase::Started => {
                self.scroll_px = px(0.);
                None
            }
            /* Calculate the appropriate scroll lines */
            TouchPhase::Moved => {
                let old_offset = (self.scroll_px / line_height) as i32;

                self.scroll_px += e.delta.pixel_delta(line_height).y * scroll_multiplier;

                let new_offset = (self.scroll_px / line_height) as i32;

                // Whenever we hit the edges, reset our stored scroll to 0
                // so we can respond to changes in direction quickly
                self.scroll_px %= self.last_content.terminal_bounds.height();

                Some(new_offset - old_offset)
            }
            TouchPhase::Ended | TouchPhase::Cancelled => None,
        }
    }

    pub fn find_matches(
        &self,
        searcher: Search,
        active: std::sync::Weak<()>,
        cx: &Context<Self>,
    ) -> Task<Vec<Range>> {
        let term = self.term.clone();
        cx.background_spawn(async move {
            let term = term.lock();
            if active.strong_count() == 0 {
                return Vec::new();
            }
            search_matches(&term, searcher, || active.strong_count() != 0)
        })
    }

    pub fn working_directory(&self) -> Option<PathBuf> {
        if self.is_remote_terminal {
            // We can't yet reliably detect the working directory of a shell on the
            // SSH host. Until we can do that, it doesn't make sense to display
            // the working directory on the client and persist that.
            None
        } else {
            self.client_side_working_directory()
        }
    }

    /// Normalizes the command name of the foreground process, if one is known.
    pub fn foreground_process_command_name(&self) -> Option<String> {
        self.backend
            .local_process_info()?
            .current
            .read()
            .as_ref()
            .and_then(|process| foreground_process_command_from_argv(&process.argv))
    }

    /// Returns the working directory of the process that's connected to the PTY.
    /// That means it returns the working directory of the local shell or program
    /// that's running inside the terminal.
    ///
    /// This does *not* return the working directory of the shell that runs on the
    /// remote host, in case Zed is connected to a remote host.
    fn client_side_working_directory(&self) -> Option<PathBuf> {
        self.backend
            .local_process_info()?
            .current
            .read()
            .as_ref()
            .map(|process| process.cwd.clone())
    }

    pub fn title(&self, truncate: bool) -> String {
        const MAX_CHARS: usize = 25;
        self.title_override
            .as_ref()
            .map(|title_override| title_override.to_string())
            .unwrap_or_else(|| {
                self.backend
                    .local_process_info()
                    .and_then(|info| {
                        info.current.read().as_ref().map(|fpi| {
                            let process_file = fpi
                                .cwd
                                .file_name()
                                .map(|name| name.to_string_lossy().into_owned())
                                .unwrap_or_default();

                            let argv = fpi.argv.as_slice();
                            let process_name = format!(
                                "{}{}",
                                fpi.name,
                                if !argv.is_empty() {
                                    format!(" {}", (argv[1..]).join(" "))
                                } else {
                                    "".to_string()
                                }
                            );
                            let (process_file, process_name) = if truncate {
                                (
                                    truncate_and_trailoff(&process_file, MAX_CHARS),
                                    truncate_and_trailoff(&process_name, MAX_CHARS),
                                )
                            } else {
                                (process_file, process_name)
                            };
                            format!("{process_file} — {process_name}")
                        })
                    })
                    // 远端没有本地进程可看(标题由远端 shell 自己发 OSC 0/2 来定)。
                    .unwrap_or_else(|| "Terminal".to_string())
            })
    }

    /// 远端文件系统句柄（**只有** SSH 会话有，见 `ssh` crate 的 `fs` 模块）。
    ///
    /// 与 [`Terminal::working_directory`] 正好互补：本地会话给工作目录，远端会话给
    /// 一条能浏览远端目录的 SFTP 通道 —— 文件管理器两者取其一。
    /// 它是**懒连接**：拿到句柄不会联网，第一次列目录时才开始建。
    /// ⚠️ 调用方要先看 [`Self::is_connected`]：连上之前，同一份连接参数还不能用于别的用途
    /// （主机密钥可能还没确认，那条连接没有确认通道，只会失败）。
    pub fn remote_fs(&self) -> Option<SshFs> {
        self.backend.remote_fs()
    }

    /// Additional command channels on this terminal's authenticated SSH transport.
    pub fn remote_exec(&self) -> Option<SshExec> {
        self.backend.remote_exec()
    }

    /// Replace host hooks for future reconnects and cloned sessions.
    pub fn set_launch_options(&mut self, options: LaunchOptions) {
        self.template.options = options;
    }

    /// Reconnect an SSH session while retaining its terminal grid and history.
    pub fn reconnect(&mut self, cx: &mut Context<Self>) -> bool {
        let TerminalTarget::Ssh(params) = &self.template.target else {
            return false;
        };
        let (sender, events) = unbounded::<SshEvent>();
        let Ok(session) = SshSession::connect_with_options(
            params.clone(),
            crate::backend::ssh_size_from_bounds(self.last_content.terminal_bounds),
            sender,
            self.template.options.ssh_options(),
        ) else {
            return false;
        };
        self.backend.shutdown();
        self.backend = TerminalBackend::Ssh(session);
        self.lifecycle.reconnect();
        self.remote_cwd = RemoteDirectory::default();
        self.sync_task = Task::ready(());
        self.output_processor = Processor::new();
        self.child_exited = None;
        self.keyboard_input_sent = false;
        self.feed_remote_bytes(b"\r\n\x1b[0m");
        // Replacing the retained task cancels the previous event pump, so late events
        // from the old connection cannot affect this terminal after reconnecting.
        self.start_ssh_events(events, cx);
        cx.notify();
        true
    }

    /// 这个会话是否正在运行（本地退出和远端断开后均为 false）。
    pub fn is_connected(&self) -> bool {
        self.lifecycle.state() == ConnectionState::Running
    }

    pub fn has_exited(&self) -> bool {
        self.lifecycle.state() == ConnectionState::Exited
    }

    /// 远端 shell 说出来的当前目录（Shell 元数据、OSC 7 或窗口标题）；
    /// 没说到过就是 `None`。
    ///
    /// 与 [`Self::working_directory`] 的区别：那个取**本地** PTY 前台进程的 cwd，远端恒为
    /// `None`；这个只有远端会话才可能有。文件管理器靠它「跟着终端走」。
    /// ⚠️ 可能是 `~` / `~/x`（标题那条路缩写了家目录），展开在应用层做。
    pub fn remote_directory(&self) -> Option<&str> {
        self.remote_cwd.get()
    }

    fn register_task_finished(
        &mut self,
        exit_status: Option<ExitStatus>,
        cx: &mut Context<Terminal>,
    ) {
        if let Some(e) = exit_status {
            self.child_exited = Some(e);
        }
        // For interactive shells, differentiate user-initiated exits from spawn failures.
        let should_close = if self.keyboard_input_sent {
            true
        } else {
            self.child_exited.is_none_or(|e| e.code() == Some(0))
        };
        let first_exit = self.lifecycle.finish();
        if should_close && first_exit {
            cx.emit(Event::CloseTerminal);
        }
    }

    pub fn vi_mode_enabled(&self) -> bool {
        self.vi_mode_enabled
    }

    pub fn clone_builder(&self, cx: &App, cwd: Option<PathBuf>) -> Task<Result<TerminalBuilder>> {
        let working_directory = self.working_directory().or(cwd);
        TerminalBuilder::new_with_options(
            working_directory,
            self.template.target.clone(),
            self.template.env.clone(),
            self.template.options.clone(),
            cx,
        )
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        self.backend.shutdown();
        // 远端没有本地子进程要收尸（`SshSession::drop` 会断开连接）。
        let Some(info) = self.backend.local_process_info().cloned() else {
            return;
        };
        info.terminate_child_process();

        let timer = self.background_executor.timer(Duration::from_millis(100));
        self.background_executor
            .spawn(async move {
                timer.await;
                info.kill_child_process();
            })
            .detach();
    }
}

impl EventEmitter<Event> for Terminal {}

fn content_index_for_mouse(pos: GpuiPoint<Pixels>, terminal_bounds: &TerminalBounds) -> usize {
    let col = (pos.x / terminal_bounds.cell_width()).round() as usize;
    let clamped_col = min(col, terminal_bounds.num_columns().saturating_sub(1));
    let row = (pos.y / terminal_bounds.line_height()).round() as usize;
    let clamped_row = min(row, terminal_bounds.num_lines().saturating_sub(1));
    clamped_row * terminal_bounds.num_columns() + clamped_col
}

#[cfg(test)]
mod bounds_tests {
    use super::*;

    #[test]
    fn num_lines_preserves_exact_snapped_rows_across_fractional_dpi_scales() {
        for scale in [1.0_f32, 1.25, 1.5, 1.75, 2.0, 2.25] {
            for device_line_height in [16_i32, 19, 20, 24, 29, 31] {
                let line_height = px(device_line_height as f32 / scale);
                for rows in [1_usize, 12, 29, 30, 31, 45, 80] {
                    let height = px((rows as i32 * device_line_height) as f32 / scale);
                    let bounds = TerminalBounds::new(
                        line_height,
                        px(9.0),
                        Bounds {
                            origin: GpuiPoint::default(),
                            size: Size {
                                width: px(720.0),
                                height,
                            },
                        },
                    );
                    assert_eq!(
                        bounds.num_lines(),
                        rows,
                        "scale={scale}, device_line_height={device_line_height}, rows={rows}"
                    );
                }
            }
        }
    }
}
