use std::{
    collections::{HashMap, VecDeque},
    path::PathBuf,
    sync::Arc,
    time::Instant,
};

use alacritty_terminal::vte::ansi::{Processor, StdSyncHandler};
use anyhow::{Context as _, Result, bail};
use futures::{FutureExt, StreamExt, channel::mpsc::unbounded};
use gpui::{App, AppContext as _, Context, Task, px};
use ssh::{SshEvent, SshSession};
use util::{paths::PathStyle, shell::Shell};

use crate::{
    CopyTemplate, LaunchOptions, SelectionPhase, Terminal, TerminalBackendEvent, TerminalBounds,
    TerminalError, TerminalTarget,
    alacritty::{
        RegexSearches, new_term, open_pty, pty_options, pty_term_config, spawn_event_loop,
    },
    backend::{INITIAL_PTY_SIZE, TerminalBackend},
    directory::{DirectoryScanner, RemoteDirectory},
    lifecycle::Lifecycle,
    parser_events,
    pty_info::{ProcessIdGetter, PtyProcessInfo},
    yield_now,
};

// https://github.com/alacritty/alacritty/blob/cb3a79dbf6472740daca8440d5166c1d4af5029e/extra/man/alacritty.5.scd?plain=1#L207-L213
const DEFAULT_SCROLL_HISTORY_LINES: usize = 10_000;
pub const MAX_SCROLL_HISTORY_LINES: usize = 100_000;

/// Inserts Zed-specific environment variables for terminal sessions.
/// Used by both local terminals and remote terminals (via SSH).
pub fn insert_zed_terminal_env(env: &mut HashMap<String, String>) {
    env.insert("TERM".to_string(), "xterm-256color".to_string());
    env.insert("COLORTERM".to_string(), "truecolor".to_string());
}

pub struct TerminalBuilder {
    terminal: Terminal,
    events_rx: parser_events::ParserEvents,
}

impl TerminalBuilder {
    /// 建一个终端：本地 shell 走 PTY，**远端主机走 russh**（见 [`TerminalTarget`]）。
    ///
    /// 返回的 task 在「连接已经起来」后 resolve（本地 = PTY 已 spawn；远端 = SSH 线程已拉起，
    /// 认证还在后台跑），之后用 [`Self::subscribe`] 接上事件。
    pub fn new(
        working_directory: Option<PathBuf>,
        target: TerminalTarget,
        env: HashMap<String, String>,
        cx: &App,
    ) -> Task<Result<TerminalBuilder>> {
        Self::new_with_options(working_directory, target, env, LaunchOptions::default(), cx)
    }

    pub fn new_with_options(
        working_directory: Option<PathBuf>,
        target: TerminalTarget,
        mut env: HashMap<String, String>,
        options: LaunchOptions,
        cx: &App,
    ) -> Task<Result<TerminalBuilder>> {
        let background_executor = cx.background_executor().clone();

        let fut = async move {
            env.remove("SHLVL");

            if std::env::var("LANG").is_err() {
                env.entry("LANG".to_string())
                    .or_insert_with(|| "en_US.UTF-8".to_string());
            }

            insert_zed_terminal_env(&mut env);

            let config = pty_term_config(DEFAULT_SCROLL_HISTORY_LINES);
            let (events_tx, events_rx) = unbounded();
            let term = new_term(&config, TerminalBounds::default(), events_tx.clone());

            #[cfg(windows)]
            let mut shell_program: Option<String> = None;

            let (backend, ssh_events, title_override, is_remote_terminal) = match &target {
                TerminalTarget::Ssh(params) => {
                    let (ssh_tx, ssh_events) = unbounded::<SshEvent>();
                    let session = SshSession::connect_with_options(
                        params.clone(),
                        INITIAL_PTY_SIZE,
                        ssh_tx,
                        options.ssh_options(),
                    )
                    .with_context(|| format!("无法启动 SSH 会话（{}）", params.endpoint()))?;
                    log::debug!("SSH 会话已启动:{}", params.endpoint());
                    (TerminalBackend::Ssh(session), Some(ssh_events), None, true)
                }
                TerminalTarget::Local(shell) => {
                    #[derive(Default)]
                    struct ShellParams {
                        program: String,
                        args: Option<Vec<String>>,
                        title_override: Option<String>,
                    }

                    impl ShellParams {
                        fn new(
                            program: String,
                            args: Option<Vec<String>>,
                            title_override: Option<String>,
                        ) -> Self {
                            log::debug!("Using {program} as shell");
                            Self {
                                program,
                                args,
                                title_override,
                            }
                        }
                    }

                    let shell_params = match shell.clone() {
                        Shell::System => {
                            if cfg!(windows) {
                                Some(ShellParams::new(
                                    util::shell::get_windows_system_shell(),
                                    None,
                                    None,
                                ))
                            } else {
                                None
                            }
                        }
                        Shell::Program(program) => Some(ShellParams::new(program, None, None)),
                        Shell::WithArguments {
                            program,
                            args,
                            title_override,
                        } => Some(ShellParams::new(program, Some(args), title_override)),
                    };
                    let title_override =
                        shell_params.as_ref().and_then(|e| e.title_override.clone());

                    #[cfg(windows)]
                    {
                        shell_program = shell_params.as_ref().map(|params| {
                            use util::ResultExt;

                            Self::resolve_path(&params.program)
                                .log_err()
                                .unwrap_or(params.program.clone())
                        });
                    }

                    #[cfg(windows)]
                    let shell_kind = shell.shell_kind(true);

                    let mut alacritty_shell = shell_params.as_ref().map(|params| {
                        (
                            params.program.clone(),
                            params.args.clone().unwrap_or_default(),
                        )
                    });
                    let program = alacritty_shell
                        .as_ref()
                        .map(|(program, _)| program.clone())
                        .unwrap_or_else(|| shell.program());
                    let args = alacritty_shell
                        .as_ref()
                        .map(|(_, args)| args.as_slice())
                        .unwrap_or(&[]);
                    let preparation = match &options.local_setup {
                        Some(setup) => setup.prepare(&program, args, &mut env),
                        None => Ok(None),
                    };
                    let resources = match preparation {
                        Ok(Some(prepared)) => {
                            alacritty_shell = Some((program, prepared.args));
                            Some(prepared.resources)
                        }
                        Ok(None) => None,
                        Err(error) => {
                            log::debug!("Local startup preparation: {error:#}");
                            None
                        }
                    };
                    let pty_options = pty_options(
                        alacritty_shell,
                        working_directory.clone(),
                        env.clone(),
                        #[cfg(windows)]
                        shell_kind.tty_escape_args(),
                    );

                    let pty = match open_pty(&pty_options, TerminalBounds::default(), 0) {
                        Ok(pty) => pty,
                        Err(error) => {
                            bail!(TerminalError {
                                directory: working_directory,
                                program: shell_params.as_ref().map(|params| params.program.clone()),
                                args: shell_params.as_ref().and_then(|params| params.args.clone()),
                                title_override,
                                source: error,
                            });
                        }
                    };

                    let info = PtyProcessInfo::new(ProcessIdGetter::from(&pty));

                    let pty_tx = spawn_event_loop(
                        term.clone(),
                        events_tx.clone(),
                        pty,
                        pty_options.drain_on_exit,
                        resources,
                        options.osc_decoder,
                    )?;

                    (
                        TerminalBackend::Pty {
                            pty_tx,
                            info: Arc::new(info),
                        },
                        None,
                        title_override,
                        false,
                    )
                }
            };

            let parser_events = parser_events::ParserEvents::new(events_rx);
            let terminal = Terminal {
                parser_events: parser_events.clone(),
                parser_events_sender: events_tx,
                backend,
                ssh_events,
                ssh_pending: None,
                remote_cwd: RemoteDirectory::default(),
                directory_scanner: DirectoryScanner::default(),
                prompt_scanner: Default::default(),
                resized_once: false,
                lifecycle: Lifecycle::new(is_remote_terminal),
                snapshot_dirty: true,
                content_generation: 0,
                term,
                term_config: config,
                output_processor: Processor::<StdSyncHandler>::new(),
                title_override,
                events: VecDeque::with_capacity(10),
                last_content: Default::default(),
                last_mouse: None,
                matches: Vec::new(),
                selection_head: None,
                breadcrumb_text: String::new(),
                scroll_px: px(0.),
                next_link_id: 0,
                selection_phase: SelectionPhase::Ended,
                hyperlink_regex_searches: RegexSearches::new(Vec::<String>::new(), 5_000),
                vi_mode_enabled: false,
                is_remote_terminal,
                last_mouse_move_time: Instant::now(),
                last_hyperlink_search_position: None,
                mouse_down_hyperlink: None,
                mouse_down_position: None,
                #[cfg(windows)]
                shell_program,
                template: CopyTemplate {
                    target,
                    env,
                    options,
                },
                child_exited: None,
                keyboard_input_sent: false,
                event_loop_task: Task::ready(Ok(())),
                backend_event_task: Task::ready(Ok(())),
                sync_task: Task::ready(()),
                background_executor,
                path_style: if is_remote_terminal {
                    PathStyle::Posix
                } else {
                    PathStyle::local()
                },
            };

            Ok(TerminalBuilder {
                terminal,
                events_rx: parser_events,
            })
        };
        cx.background_spawn(fut)
    }

    pub fn subscribe(mut self, cx: &Context<Terminal>) -> Terminal {
        if let Some(ssh_events) = self.terminal.ssh_events.take() {
            self.terminal.start_ssh_events(ssh_events, cx);
        }

        self.terminal.backend_event_task = cx.spawn(async move |terminal, cx| {
            while let Some(event) = self.events_rx.next().await {
                terminal.update(cx, |terminal, cx| {
                    terminal.process_pty_event(event, cx);
                })?;

                'outer: loop {
                    let mut events = Vec::new();

                    let mut timer = cx
                        .background_executor()
                        .timer(std::time::Duration::from_millis(4))
                        .fuse();

                    let mut wakeup = false;
                    loop {
                        futures::select_biased! {
                            _ = timer => break,
                            event = self.events_rx.next() => {
                                if let Some(event) = event {
                                    if matches!(event, TerminalBackendEvent::Wakeup) {
                                        wakeup = true;
                                    } else {
                                        events.push(event);
                                    }

                                    if events.len() > 100 {
                                        break;
                                    }
                                } else {
                                    break;
                                }
                            },
                        }
                    }

                    if events.is_empty() && !wakeup {
                        yield_now().await;
                        break 'outer;
                    }

                    terminal.update(cx, |this, cx| {
                        if wakeup {
                            this.process_event(TerminalBackendEvent::Wakeup, cx);
                        }

                        for event in events {
                            this.process_pty_event(event, cx);
                        }
                    })?;
                    yield_now().await;
                }
            }
            anyhow::Ok(())
        });
        self.terminal
    }

    #[cfg(windows)]
    fn resolve_path(path: &str) -> Result<String> {
        use windows::Win32::Storage::FileSystem::SearchPathW;
        use windows::core::HSTRING;

        let path = if path.starts_with(r"\\?\") || !path.contains(['/', '\\']) {
            path.to_string()
        } else {
            r"\\?\".to_string() + path
        };

        let required_length = unsafe { SearchPathW(None, &HSTRING::from(&path), None, None, None) };
        let mut buf = vec![0u16; required_length as usize];
        let size = unsafe { SearchPathW(None, &HSTRING::from(&path), None, Some(&mut buf), None) };

        Ok(String::from_utf16(&buf[..size as usize])?)
    }
}
