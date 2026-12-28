#[cfg(target_os = "windows")]
use std::num::NonZeroU32;
#[cfg(unix)]
use std::os::fd::AsRawFd;
use std::{borrow::Cow, io, path::PathBuf, sync::Arc};

mod hyperlinks;

use alacritty_terminal::{
    event::{Event as AlacTermEvent, EventListener, Notify, WindowSize},
    event_loop::{EventLoop, Msg, Notifier},
    grid::Dimensions,
    index::Boundary,
    sync::FairMutex,
    term::{Config, Term},
    tty,
    vte::ansi::{CursorShape as AlacCursorShape, CursorStyle as AlacCursorStyle},
};
use anyhow::{Context as _, Result};
use foundation::paths::PathStyle;
use futures::channel::mpsc::UnboundedSender;
#[cfg(target_os = "windows")]
use windows::Win32::{Foundation::HANDLE, System::Threading::GetProcessId};

#[cfg(test)]
use crate::terminal::model::{Content, Search};
use crate::terminal::model::{
    CursorShape, Point, TerminalBackendEvent, TerminalBounds, pty_info::ProcessIdGetter,
};
pub(super) use hyperlinks::{HyperlinkMatch, RegexSearches};
pub(super) use terminal_core::{
    clear_saved_screen, display_offset, full_content_range, history_scroll, make_content,
    screen_lines, scroll_display, scroll_to_point, search_matches, selection_text, set_selection,
    toggle_vi_mode, total_lines, update_selection, update_selection_to_vi_cursor,
    update_vi_cursor_for_scroll, vi_goto_point, vi_motion,
};

pub(super) type AlacrittyPty = tty::Pty;
pub(super) type AlacrittyTerm = Term<ZedListener>;
pub(super) type AlacrittyTermConfig = Config;
pub(super) type AlacrittyTermLock = FairMutex<AlacrittyTerm>;

#[derive(Clone)]
pub(super) struct ZedListener(UnboundedSender<TerminalBackendEvent>);

#[cfg(unix)]
impl From<&AlacrittyPty> for ProcessIdGetter {
    fn from(pty: &AlacrittyPty) -> Self {
        Self::new(pty.file().as_raw_fd(), pty.child().id())
    }
}

#[cfg(windows)]
impl From<&AlacrittyPty> for ProcessIdGetter {
    fn from(pty: &AlacrittyPty) -> Self {
        let child = pty.child_watcher();
        let handle = child.raw_handle();
        let fallback_pid = child.pid().unwrap_or_else(|| unsafe {
            NonZeroU32::new_unchecked(GetProcessId(HANDLE(handle as _)))
        });

        Self::new(handle as i32, u32::from(fallback_pid))
    }
}

/// 往本地 PTY 写输入 / 改尺寸 / 关掉事件循环的句柄（远端那条见 `backend`）。
pub(super) struct PtySender {
    notifier: Notifier,
}

impl PtySender {
    pub(super) fn notify(&self, input: impl Into<Cow<'static, [u8]>>) {
        self.notifier.notify(input);
    }

    pub(super) fn resize(&self, bounds: TerminalBounds) {
        if let Err(error) = self
            .notifier
            .0
            .send(Msg::Resize(window_size_from_terminal_bounds(bounds)))
        {
            log::error!("failed to resize alacritty pty: {error}");
        }
    }

    pub(super) fn shutdown(&self) {
        if let Err(error) = self.notifier.0.send(Msg::Shutdown) {
            log::debug!("failed to shut down alacritty pty loop: {error}");
        }
    }
}

fn window_size_from_terminal_bounds(bounds: TerminalBounds) -> WindowSize {
    WindowSize {
        num_lines: bounds.num_lines() as u16,
        num_cols: bounds.num_columns() as u16,
        cell_width: f32::from(bounds.cell_width()) as u16,
        cell_height: f32::from(bounds.line_height()) as u16,
    }
}

pub(super) fn pty_term_config(scrolling_history: usize) -> AlacrittyTermConfig {
    Config {
        scrolling_history,
        default_cursor_style: alacritty_cursor_style(CursorShape::Block),
        //TODO: vi mode cursor shape and osc52
        ..Config::default()
    }
}

pub(super) fn set_default_cursor_style(
    config: &mut AlacrittyTermConfig,
    cursor_shape: CursorShape,
) {
    config.default_cursor_style = alacritty_cursor_style(cursor_shape);
}

pub(super) fn apply_config(term: &AlacrittyTermLock, config: &AlacrittyTermConfig) {
    term.lock().set_options(config.clone());
}

pub(super) fn pty_options(
    shell: Option<(String, Vec<String>)>,
    working_directory: Option<PathBuf>,
    env: impl IntoIterator<Item = (String, String)>,
    #[cfg(windows)] escape_args: bool,
) -> tty::Options {
    tty::Options {
        shell: shell.map(|(program, args)| tty::Shell::new(program, args)),
        working_directory,
        drain_on_exit: true,
        env: env.into_iter().collect(),
        #[cfg(windows)]
        escape_args,
    }
}

pub(super) fn open_pty(
    options: &tty::Options,
    bounds: TerminalBounds,
    window_id: u64,
) -> io::Result<AlacrittyPty> {
    tty::new(options, window_size_from_terminal_bounds(bounds), window_id)
}

// 创建终端实例
pub(super) fn new_term(
    config: &AlacrittyTermConfig,
    bounds: TerminalBounds,
    events_tx: UnboundedSender<TerminalBackendEvent>,
) -> Arc<AlacrittyTermLock> {
    let term = Term::new(config.clone(), &bounds, ZedListener(events_tx));
    Arc::new(FairMutex::new(term))
}

pub(super) fn spawn_event_loop(
    term: Arc<AlacrittyTermLock>,
    events_tx: UnboundedSender<TerminalBackendEvent>,
    pty: AlacrittyPty,
    drain_on_exit: bool,
    resources: Option<crate::terminal::model::SessionResources>,
    decoder: Option<crate::terminal::model::OscDecoder>,
) -> Result<PtySender> {
    let pty = crate::terminal::model::observed_pty::ObservedPty::new(
        pty,
        events_tx.clone(),
        resources,
        decoder,
    );
    let event_loop = EventLoop::new(term, ZedListener(events_tx), pty, drain_on_exit, false)
        .context("failed to create event loop")?;
    let pty_tx = event_loop.channel();
    let _io_thread = event_loop.spawn();

    Ok(PtySender {
        notifier: Notifier(pty_tx),
    })
}

pub(super) fn resize(term: &mut AlacrittyTerm, bounds: TerminalBounds) {
    term.resize(bounds);
}

fn alacritty_cursor_style(cursor_shape: CursorShape) -> AlacCursorStyle {
    AlacCursorStyle {
        shape: alacritty_cursor_shape(cursor_shape),
        blinking: false,
    }
}

fn alacritty_cursor_shape(cursor_shape: CursorShape) -> AlacCursorShape {
    match cursor_shape {
        CursorShape::Block => AlacCursorShape::Block,
        CursorShape::Underline => AlacCursorShape::Underline,
        CursorShape::Bar => AlacCursorShape::Beam,
        CursorShape::HollowBlock => AlacCursorShape::HollowBlock,
        CursorShape::Hidden => AlacCursorShape::Hidden,
    }
}

impl Dimensions for TerminalBounds {
    /// Note: this is supposed to be for the back buffer's length,
    /// but we exclusively use it to resize the terminal, which does not
    /// use this method. We still have to implement it for the trait though,
    /// hence, this comment.
    fn total_lines(&self) -> usize {
        self.screen_lines()
    }

    fn screen_lines(&self) -> usize {
        self.num_lines()
    }

    fn columns(&self) -> usize {
        self.num_columns()
    }
}

impl From<AlacTermEvent> for TerminalBackendEvent {
    fn from(event: AlacTermEvent) -> Self {
        match event {
            AlacTermEvent::MouseCursorDirty => Self::MouseCursorDirty,
            AlacTermEvent::Title(title) => Self::Title(title),
            AlacTermEvent::ResetTitle => Self::ResetTitle,
            AlacTermEvent::ClipboardStore(_, data) => Self::ClipboardStore(data),
            AlacTermEvent::ClipboardLoad(_, format) => Self::ClipboardLoad(format),
            AlacTermEvent::ColorRequest(index, format) => Self::ColorRequest(index, format),
            AlacTermEvent::PtyWrite(output) => Self::PtyWrite(output),
            AlacTermEvent::TextAreaSizeRequest(format) => {
                Self::TextAreaSizeRequest(Arc::new(move |bounds| {
                    format(window_size_from_terminal_bounds(bounds))
                }))
            }
            AlacTermEvent::CursorBlinkingChange => Self::CursorBlinkingChange,
            AlacTermEvent::Wakeup => Self::Wakeup,
            AlacTermEvent::Bell => Self::Bell,
            AlacTermEvent::Exit => Self::Exit,
            AlacTermEvent::ChildExit(status) => Self::ChildExit(status),
        }
    }
}

impl EventListener for ZedListener {
    fn send_event(&self, event: AlacTermEvent) {
        self.0.unbounded_send(event.into()).ok();
    }
}

pub(super) fn find_from_terminal_point(
    term: &AlacrittyTerm,
    point: Point,
    regex_searches: &mut RegexSearches,
    path_style: PathStyle,
) -> Option<HyperlinkMatch> {
    let point = point.to_alacritty().grid_clamp(term, Boundary::Grid);
    hyperlinks::find_from_grid_point(term, point, regex_searches, path_style)
}

#[cfg(test)]
mod tests {
    use alacritty_terminal::index::{Column, Point as AlacPoint};

    use super::*;

    fn content_text(term: &Term<ZedListener>) -> String {
        let start = AlacPoint::new(term.topmost_line(), Column(0));
        let end = AlacPoint::new(term.bottommost_line(), term.last_column());
        term.bounds_to_string(start, end)
    }

    #[test]
    fn snapshot_reuses_cells_and_captures_new_output() {
        use alacritty_terminal::vte::ansi::{Processor, StdSyncHandler};
        let (sender, _receiver) = futures::channel::mpsc::unbounded();
        let term = new_term(
            &AlacrittyTermConfig::default(),
            TerminalBounds::default(),
            sender,
        );
        let mut term = term.lock();
        let mut content = Content::default();
        content = make_content(&mut term, &mut content);
        let allocation = content.cells.as_ptr();
        assert!(content.dirty_rows.is_none());
        let mut parser = Processor::<StdSyncHandler>::new();
        parser.advance(&mut *term, b"hello");
        content = make_content(&mut term, &mut content);
        assert_eq!(allocation, content.cells.as_ptr());
        assert!(content.dirty_rows.as_ref().unwrap()[0]);
        assert_eq!(content.cells[0].cell.character(), 'h');
        assert_eq!(content.cells[4].cell.character(), 'o');
        assert_eq!(content.cursor.point.column, 5);
    }

    #[test]
    fn remote_parser_emits_replies_and_flushes_unfinished_synchronized_update() {
        use alacritty_terminal::vte::ansi::{Processor, StdSyncHandler};
        use futures::{FutureExt as _, StreamExt as _};
        let (sender, mut receiver) = futures::channel::mpsc::unbounded();
        let term = new_term(
            &AlacrittyTermConfig::default(),
            TerminalBounds::default(),
            sender,
        );
        let mut term = term.lock();
        let mut parser = Processor::<StdSyncHandler>::new();
        parser.advance(&mut *term, b"\x1b[6n\x1b]2;test-title\x07");
        let mut replies = Vec::new();
        let mut title = None;
        while let Some(Some(event)) = receiver.next().now_or_never() {
            match event {
                TerminalBackendEvent::PtyWrite(text) => replies.push(text),
                TerminalBackendEvent::Title(text) => title = Some(text),
                _ => {}
            }
        }
        assert!(replies.iter().any(|text| text.ends_with('R')));
        assert_eq!(title.as_deref(), Some("test-title"));
        parser.advance(&mut *term, b"\x1b[?2026hDEFERRED");
        assert!(parser.sync_timeout().sync_timeout().is_some());
        assert!(!content_text(&term).contains("DEFERRED"));
        parser.stop_sync(&mut *term);
        assert!(content_text(&term).contains("DEFERRED"));
        assert!(parser.sync_timeout().sync_timeout().is_none());
    }

    #[test]
    fn absolute_history_scroll_tracks_output_and_ignores_alternate_screen() {
        use alacritty_terminal::vte::ansi::{Processor, StdSyncHandler};
        let (sender, _receiver) = futures::channel::mpsc::unbounded();
        let term = new_term(
            &AlacrittyTermConfig::default(),
            TerminalBounds::default(),
            sender,
        );
        let mut term = term.lock();
        let mut parser = Processor::<StdSyncHandler>::new();
        parser.advance(&mut *term, "line\r\n".repeat(40).as_bytes());
        assert!(term.grid().history_size() > 0);
        let scroll = history_scroll(&term, 0).unwrap();
        scroll_display(&mut term, scroll);
        assert_eq!(term.grid().display_offset(), term.grid().history_size());
        parser.advance(&mut *term, "new\r\n".repeat(10).as_bytes());
        let scroll = history_scroll(&term, 10).unwrap();
        scroll_display(&mut term, scroll);
        assert_eq!(
            term.grid().display_offset(),
            term.grid().history_size() - 10
        );
        let scroll = history_scroll(&term, usize::MAX).unwrap();
        scroll_display(&mut term, scroll);
        assert_eq!(term.grid().display_offset(), 0);
        parser.advance(&mut *term, b"\x1b[?1049h");
        assert!(history_scroll(&term, 0).is_none());
    }

    #[test]
    fn search_with_options_supports_literal_case_sensitivity_and_regex() {
        use alacritty_terminal::vte::ansi::{Processor, StdSyncHandler};
        let (sender, _receiver) = futures::channel::mpsc::unbounded();
        let term = new_term(
            &AlacrittyTermConfig::default(),
            TerminalBounds::default(),
            sender,
        );
        let mut term = term.lock();
        let mut parser = Processor::<StdSyncHandler>::new();
        parser.advance(&mut *term, b"Hello [foo] world\r\nhello [FOO] 123\r\n");

        // Literal, case-insensitive matches both `[foo]` and `[FOO]`.
        let literal_ci = Search::with_options("[foo]", false, false).unwrap();
        assert!(
            search_matches(
                &term,
                Search::with_options("[foo]", false, false).unwrap(),
                || false
            )
            .is_empty()
        );
        let matches = search_matches(&term, literal_ci, || true);
        assert_eq!(matches.len(), 2);

        // Literal, case-sensitive matches only `[foo]`.
        let literal_cs = Search::with_options("[foo]", false, true).unwrap();
        let matches = search_matches(&term, literal_cs, || true);
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].start().line, 0);

        // Regex, case-sensitive matches `123`.
        let regex_cs = Search::with_options(r"\d{3}", true, true).unwrap();
        let matches = search_matches(&term, regex_cs, || true);
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].start().line, 1);

        // Invalid regex returns an error instead of panicking.
        assert!(Search::with_options("(unclosed", true, false).is_err());
    }
}
