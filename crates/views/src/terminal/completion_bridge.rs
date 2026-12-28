//! 补全控制器与终端视图之间的异步调度、输入恢复与策略桥接。

use std::{sync::Arc, time::Duration};

use crate::terminal::model::Modes;
use completion::{controller as completion_controller, prompt_input};
use gpui::Window;

use crate::terminal::{SuggestionSettings, TerminalView, completion_service};

struct GpuiCompletionExecutor(gpui::BackgroundExecutor);

impl completion_service::CompletionExecutor for GpuiCompletionExecutor {
    fn spawn_blocking(&self, work: Box<dyn FnOnce() + Send + 'static>) {
        self.0.spawn(async move { work() }).detach();
    }

    fn timer(&self, duration: Duration) -> futures::future::BoxFuture<'static, ()> {
        Box::pin(self.0.timer(duration))
    }
}

impl TerminalView {
    pub(in crate::terminal) fn schedule_suggestions(
        &mut self,
        manual: bool,
        cx: &mut gpui::Context<Self>,
    ) {
        if !self.completion.begin(manual) {
            return;
        }
        self.suggestion_scroll.scroll_to_item(
            self.completion.model.selected,
            gpui::ScrollStrategy::Nearest,
        );
        cx.notify();
        let generation = self.completion.generation();
        self.completion.set_task(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(if manual {
                    Duration::ZERO
                } else {
                    Duration::from_millis(100)
                })
                .await;
            let Ok(request) = this.update(cx, |this, cx| {
                if !this.focused
                    || this.ime_state.is_some()
                    || this.completion.generation() != generation
                {
                    return None;
                }
                cx.notify();
                let backend = if this.remote {
                    completion_service::Backend::Remote(std::sync::Arc::new(
                        runtime::completion_source::CompletionSource(this.remote_fs(cx)?),
                    ))
                } else {
                    completion_service::Backend::Local
                };
                this.completion.request(manual, backend)
            }) else {
                return;
            };
            let Some(request) = request else {
                let _ = this.update(cx, |this, cx| {
                    this.completion.finish(generation);
                    cx.notify();
                });
                return;
            };
            let executor: Arc<dyn completion_service::CompletionExecutor> =
                Arc::new(GpuiCompletionExecutor(cx.background_executor().clone()));
            let Some(response) = request.resolve(executor).await else {
                let _ = this.update(cx, |this, cx| {
                    this.completion.finish(generation);
                    cx.notify();
                });
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if this.focused && this.ime_state.is_none() && this.completion.apply(response) {
                    this.suggestion_scroll.scroll_to_item(
                        this.completion.model.selected,
                        gpui::ScrollStrategy::Nearest,
                    );
                    cx.notify();
                }
            });
        }));
    }

    pub(in crate::terminal) fn request_input_recovery(&mut self, cx: &mut gpui::Context<Self>) {
        let generation = self
            .terminal
            .as_ref()
            .map_or(0, |terminal| terminal.read(cx).content_generation());
        if self.completion.request_recovery(generation) {
            self.wake_after_input_recovery(cx);
        }
    }

    pub(in crate::terminal) fn wake_after_input_recovery(&mut self, cx: &mut gpui::Context<Self>) {
        self.recovery_task = cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(prompt_input::RECOVERY_DELAY)
                .await;
            let _ = this.update(cx, |_, cx| cx.notify());
        });
    }

    pub(in crate::terminal) fn recover_input(
        &mut self,
        window: &mut Window,
        cx: &mut gpui::Context<Self>,
    ) {
        if !self.completion.recovery_due() || self.ime_state.is_some() {
            return;
        }
        let Some(terminal) = &self.terminal else {
            return;
        };
        terminal.update(cx, |terminal, cx| terminal.sync(window, cx));
        let terminal = terminal.read(cx);
        if terminal.vi_mode_enabled()
            || terminal
                .last_content()
                .mode
                .intersects(Modes::ALT_SCREEN | Modes::MOUSE_MODE)
        {
            return;
        }
        let snapshot = prompt_line_snapshot(terminal.last_content());
        if self
            .completion
            .recover_input(&snapshot, terminal.content_generation())
            && self.completion.take_recovery_trigger()
        {
            self.schedule_suggestions(false, cx);
        }
    }

    pub(in crate::terminal) fn accept_suggestion(&mut self, cx: &mut gpui::Context<Self>) {
        self.accept_suggestion_for_key(false, cx);
    }

    /// False leaves Enter to the normal terminal key encoding and submission path.
    pub(in crate::terminal) fn accept_suggestion_for_key(
        &mut self,
        enter: bool,
        cx: &mut gpui::Context<Self>,
    ) -> bool {
        let snapshot = self
            .terminal
            .as_ref()
            .map(|terminal| prompt_line_snapshot(terminal.read(cx).last_content()));
        let acceptance = if enter {
            self.completion.accept_enter(snapshot.as_ref())
        } else {
            self.completion.accept(snapshot.as_ref())
        };
        match acceptance {
            completion_controller::Acceptance::Submit => return false,
            completion_controller::Acceptance::Refresh => self.schedule_suggestions(true, cx),
            completion_controller::Acceptance::Insert { bytes, retrigger } => {
                if let Some(terminal) = &self.terminal {
                    terminal.update(cx, |terminal, _| terminal.input(bytes.into_bytes()));
                }
                if retrigger {
                    self.schedule_suggestions(true, cx);
                }
            }
            completion_controller::Acceptance::None => {}
        }
        cx.notify();
        true
    }
}

// Local Bash/zsh have no integration; keep their completion UI disabled even if
// an inherited startup file emits OSC markers. Remote sessions retain policy.
pub(in crate::terminal) fn local_suggestions_supported(program: &str) -> bool {
    let name = program
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(
        name.as_str(),
        "pwsh" | "pwsh.exe" | "powershell" | "powershell.exe"
    )
}

pub(in crate::terminal) fn prompt_line_snapshot(
    content: &crate::terminal::model::Content,
) -> prompt_input::PromptLineSnapshot {
    let cursor_line = content.cursor.point.line;
    let cells = content
        .cells
        .iter()
        .filter(|cell| cell.point.line == cursor_line)
        .map(|cell| {
            let mut text = String::new();
            if !cell.is_wide_char_spacer() {
                text.push(cell.character());
                if let Some(chars) = cell.zerowidth() {
                    text.extend(chars);
                }
            }
            prompt_input::PromptCell {
                column: cell.point.column,
                text,
                is_wide_char_spacer: cell.is_wide_char_spacer(),
            }
        })
        .collect();
    prompt_input::PromptLineSnapshot {
        display_offset: content.display_offset,
        cursor_line,
        cursor_column: content.cursor.point.column,
        columns: content.terminal_bounds.num_columns(),
        cells,
    }
}

pub(in crate::terminal) fn suggestion_policy(
    mut settings: SuggestionSettings,
    supported: bool,
) -> SuggestionSettings {
    settings.enabled &= supported;
    settings
}

#[cfg(test)]
mod local_suggestion_policy_tests {
    use super::*;

    #[test]
    fn only_local_powershell_supports_suggestions() {
        for program in ["bash", "/bin/zsh", "bash.exe", "cmd.exe"] {
            assert!(!local_suggestions_supported(program));
            assert!(!suggestion_policy(SuggestionSettings::default(), false).enabled);
        }
        for program in [
            "pwsh",
            "powershell.exe",
            r"C:\Program Files\PowerShell\7\pwsh.exe",
        ] {
            assert!(local_suggestions_supported(program));
        }
        let settings = SuggestionSettings::default();
        assert_eq!(suggestion_policy(settings, true), settings);
        let disabled = SuggestionSettings {
            enabled: false,
            ..settings
        };
        assert!(!suggestion_policy(disabled, true).enabled);
    }
}
