//! 终端内浮动查找栏（`Ctrl+Shift+F` / `Cmd+F`）。
//!
//! 复用 `crate::terminal::model::Terminal::find_matches` / `activate_match` 引擎：
//! - 异步在后台扫描整个终端网格与回滚历史，不阻塞 UI 线程；
//! - 支持区分大小写（`Aa`）、正则表达式（`.*`）、上一个/下一个循环跳转；
//! - 关闭或按 `Esc` 时清除匹配高亮并把焦点交回终端。

use std::time::Duration;

use crate::terminal::model::Search;
use gpui::{
    AnyElement, AppContext as _, AsyncApp, Context, Entity, FocusHandle, Focusable as _,
    InteractiveElement as _, IntoElement as _, MouseButton, ParentElement as _, SharedString,
    Styled as _, Subscription, Task, WeakEntity, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Placement, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Escape, Input, InputEvent, InputState},
};
use ui::IconName;

use crate::terminal::TerminalView;

const SEARCH_BAR_WIDTH: f32 = 360.;
const WAKEUP_REFRESH_DELAY: Duration = Duration::from_millis(80);

/// 单个终端视图内部的查找状态（按需懒初始化输入框，未打开时零额外开销）。
pub(in crate::terminal) struct TerminalSearch {
    open: bool,
    input: Option<Entity<InputState>>,
    input_focus: Option<FocusHandle>,
    _input_subscription: Option<Subscription>,
    query: String,
    case_sensitive: bool,
    use_regex: bool,
    error: Option<String>,
    match_count: usize,
    active_index: Option<usize>,
    generation: u64,
    refresh_pending: bool,
    refresh_again: bool,
    task: Task<()>,
}

impl Default for TerminalSearch {
    fn default() -> Self {
        Self {
            open: false,
            input: None,
            input_focus: None,
            _input_subscription: None,
            query: String::new(),
            case_sensitive: false,
            use_regex: false,
            error: None,
            match_count: 0,
            active_index: None,
            generation: 0,
            refresh_pending: false,
            refresh_again: false,
            task: Task::ready(()),
        }
    }
}

impl TerminalSearch {
    fn schedule_refresh(&mut self) -> bool {
        if !self.has_active_query() {
            return false;
        }
        if self.refresh_pending {
            self.refresh_again = true;
            return false;
        }
        self.refresh_pending = true;
        true
    }

    fn finish_search(&mut self) -> bool {
        self.refresh_pending = false;
        std::mem::take(&mut self.refresh_again)
    }

    pub(in crate::terminal) fn is_open(&self) -> bool {
        self.open
    }

    pub(in crate::terminal) fn is_focused(&self, window: &Window) -> bool {
        self.open
            && self
                .input_focus
                .as_ref()
                .is_some_and(|handle| handle.is_focused(window))
    }

    pub(in crate::terminal) fn has_active_query(&self) -> bool {
        self.open && !self.query.is_empty()
    }

    pub(in crate::terminal) fn cancel(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.task = Task::ready(());
        self.finish_search();
        self.open = false;
        self.error = None;
        self.match_count = 0;
        self.active_index = None;
    }
}

impl TerminalView {
    /// 打开或聚焦终端内查找栏。
    pub fn open_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.completion.dismiss();

        let was_open = self.search.open;
        let input = match &self.search.input {
            Some(input) => input.clone(),
            None => {
                let input = cx.new(|cx| InputState::new(window, cx).placeholder("在终端中查找…"));
                let focus_handle = input.read(cx).focus_handle(cx);
                let subscription =
                    cx.subscribe_in(&input, window, |this: &mut Self, _, event, window, cx| {
                        this.on_search_input_event(event, window, cx);
                    });
                self.search.input = Some(input.clone());
                self.search.input_focus = Some(focus_handle);
                self.search._input_subscription = Some(subscription);
                input
            }
        };

        self.search.open = true;

        // 首次打开时，如果终端里选中了单行文本，自动填入查找框。
        if !was_open
            && let Some(selected) = self.terminal.as_ref().and_then(|terminal| {
                terminal
                    .read(cx)
                    .selected_text()
                    .map(str::trim)
                    .filter(|text| !text.is_empty() && !text.contains('\n'))
                    .map(str::to_string)
            })
        {
            self.search.query = selected.clone();
            input.update(cx, |state, cx| {
                state.set_value(selected, window, cx);
            });
        }

        input.update(cx, |state, cx| {
            state.focus(window, cx);
            if !self.search.query.is_empty() {
                state.select_all(window, cx);
            }
        });

        if !self.search.query.is_empty() {
            self.run_search(true, None, cx);
        }
        cx.notify();
    }

    /// 关闭查找栏、清除高亮并把焦点交回终端。
    pub fn close_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.search.open {
            return;
        }
        self.search.cancel();
        if let Some(terminal) = &self.terminal {
            terminal.update(cx, |terminal, cx| terminal.clear_matches(cx));
        }
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    /// 终端内容变化（输出或缩放）时在后台温和刷新匹配结果，不抢占用户滚动位置。
    pub(in crate::terminal) fn refresh_search_on_wakeup(&mut self, cx: &mut Context<Self>) {
        if !self.search.schedule_refresh() {
            return;
        }
        self.run_search(false, Some(WAKEUP_REFRESH_DELAY), cx);
    }

    fn on_search_input_event(
        &mut self,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.search.open {
            return;
        }
        match event {
            InputEvent::Change => {
                let text = self
                    .search
                    .input
                    .as_ref()
                    .map(|input| input.read(cx).value().to_string())
                    .unwrap_or_default();
                if self.search.query == text {
                    return;
                }
                self.search.query = text;
                self.search.match_count = 0;
                self.search.active_index = None;
                self.run_search(true, Some(Duration::from_millis(60)), cx);
            }
            InputEvent::PressEnter { secondary, shift } => {
                let delta = if *shift || *secondary { -1 } else { 1 };
                self.step_search_match(delta, cx);
            }
            InputEvent::Focus | InputEvent::Blur => {
                let _ = window;
            }
        }
    }

    fn toggle_search_case_sensitive(&mut self, cx: &mut Context<Self>) {
        self.search.case_sensitive = !self.search.case_sensitive;
        self.search.active_index = None;
        self.run_search(true, None, cx);
        cx.notify();
    }

    fn toggle_search_regex(&mut self, cx: &mut Context<Self>) {
        self.search.use_regex = !self.search.use_regex;
        self.search.active_index = None;
        self.run_search(true, None, cx);
        cx.notify();
    }

    fn step_search_match(&mut self, delta: isize, cx: &mut Context<Self>) {
        if self.search.match_count == 0 {
            return;
        }
        let next = step_match(self.search.active_index, self.search.match_count, delta);
        self.search.active_index = next;
        if let Some(index) = next
            && let Some(terminal) = &self.terminal
        {
            terminal.update(cx, |terminal, cx| {
                terminal.activate_match(index);
                cx.notify();
            });
        }
        cx.notify();
    }

    fn run_search(&mut self, activate: bool, delay: Option<Duration>, cx: &mut Context<Self>) {
        self.search.finish_search();
        self.search.generation = self.search.generation.wrapping_add(1);
        let generation = self.search.generation;

        if self.search.query.is_empty() {
            self.search.task = Task::ready(());
            self.search.error = None;
            self.search.match_count = 0;
            self.search.active_index = None;
            if let Some(terminal) = &self.terminal {
                terminal.update(cx, |terminal, cx| terminal.clear_matches(cx));
            }
            cx.notify();
            return;
        }

        let searcher = match Search::with_options(
            &self.search.query,
            self.search.use_regex,
            self.search.case_sensitive,
        ) {
            Ok(searcher) => {
                self.search.error = None;
                searcher
            }
            Err(error) => {
                self.search.task = Task::ready(());
                self.search.error = Some(error);
                self.search.match_count = 0;
                self.search.active_index = None;
                if let Some(terminal) = &self.terminal {
                    terminal.update(cx, |terminal, cx| terminal.clear_matches(cx));
                }
                cx.notify();
                return;
            }
        };

        let Some(terminal) = self.terminal.clone() else {
            return;
        };

        self.search.refresh_pending = true;
        self.search.task = cx.spawn(move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let mut cx = cx.clone();
            async move {
                if let Some(delay) = delay {
                    cx.background_executor().timer(delay).await;
                    // Output received before the scan starts is already covered by it.
                    if !this
                        .update(&mut cx, |this, _| {
                            if this.search.generation != generation || !this.search.open {
                                return false;
                            }
                            this.search.refresh_again = false;
                            true
                        })
                        .unwrap_or(false)
                    {
                        return;
                    }
                }
                let active = std::sync::Arc::new(());
                let find_task = terminal.update(&mut cx, |terminal, cx| {
                    terminal.find_matches(searcher, std::sync::Arc::downgrade(&active), cx)
                });
                let matches = find_task.await;
                drop(active);
                let _ = this.update(&mut cx, |this, cx| {
                    if !this.search.open || this.search.generation != generation {
                        return;
                    }
                    let refresh_again = this.search.finish_search();
                    let count = matches.len();
                    this.search.match_count = count;
                    let next_active = if count == 0 {
                        None
                    } else if activate {
                        Some(
                            this.search
                                .active_index
                                .map_or(count - 1, |ix| ix.min(count - 1)),
                        )
                    } else {
                        this.search.active_index.map(|ix| ix.min(count - 1))
                    };
                    this.search.active_index = next_active;

                    if let Some(terminal) = &this.terminal {
                        terminal.update(cx, |terminal, cx| {
                            terminal.set_matches(matches, cx);
                            if activate {
                                if let Some(index) = next_active {
                                    terminal.activate_match(index);
                                } else {
                                    terminal.clear_matches(cx);
                                }
                            }
                        });
                    }
                    if refresh_again {
                        this.refresh_search_on_wakeup(cx);
                    }
                    cx.notify();
                });
            }
        });
    }

    /// 渲染右上角浮动查找栏；未打开时返回 `None`。
    pub(in crate::terminal) fn render_search_bar(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.search.open {
            return None;
        }
        let input = self.search.input.as_ref()?;
        let theme = cx.theme();
        let bg = theme.popover;
        let fg = theme.popover_foreground;
        let border = if self.search.error.is_some() {
            theme.danger
        } else {
            theme.border
        };
        let muted = theme.muted_foreground;
        let danger = theme.danger;

        let counter = format_match_counter(
            &self.search.query,
            self.search.error.as_deref(),
            self.search.active_index,
            self.search.match_count,
        );
        let has_error = self.search.error.is_some();
        let no_matches =
            !self.search.query.is_empty() && !has_error && self.search.match_count == 0;
        let nav_disabled = self.search.match_count == 0;

        let case_sensitive = self.search.case_sensitive;
        let use_regex = self.search.use_regex;

        Some(
            div()
                .absolute()
                .top_2()
                .right_2()
                .child(
                    h_flex()
                        .id("terminal-search-bar")
                        .w(px(SEARCH_BAR_WIDTH))
                        .max_w(px(SEARCH_BAR_WIDTH))
                        .px_2()
                        .py_1()
                        .gap_1()
                        .items_center()
                        .rounded(px(6.))
                        .border_1()
                        .border_color(border)
                        .bg(bg)
                        .text_color(fg)
                        .shadow_md()
                        .occlude()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                        .capture_action(cx.listener(|this, _: &Escape, window, cx| {
                            window.prevent_default();
                            cx.stop_propagation();
                            this.close_search(window, cx);
                        }))
                        .child(
                            div().flex_1().min_w_0().child(
                                Input::new(input)
                                    .xsmall()
                                    .appearance(false)
                                    .cleanable(true)
                                    .aria_label("在终端中查找"),
                            ),
                        )
                        .when_some(counter, |row, label| {
                            row.child(
                                div()
                                    .flex_none()
                                    .px_1()
                                    .text_xs()
                                    .text_color(if has_error || no_matches {
                                        danger
                                    } else {
                                        muted
                                    })
                                    .child(label),
                            )
                        })
                        .child(toggle_button(
                            case_sensitive,
                            "区分大小写",
                            Button::new("terminal-search-case")
                                .xsmall()
                                .icon(ui::ui_icon(IconName::CaseSensitive)),
                            cx.listener(|this, _, _, cx| this.toggle_search_case_sensitive(cx)),
                        ))
                        .child(toggle_button(
                            use_regex,
                            "正则表达式",
                            Button::new("terminal-search-regex").xsmall().label(".*"),
                            cx.listener(|this, _, _, cx| this.toggle_search_regex(cx)),
                        ))
                        .child(
                            Button::new("terminal-search-prev")
                                .ghost()
                                .xsmall()
                                .disabled(nav_disabled)
                                .icon(ui::ui_icon(IconName::ChevronUp))
                                .tooltip("上一个匹配 (Shift+Enter)")
                                .tooltip_placement(Placement::Bottom)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.step_search_match(-1, cx);
                                })),
                        )
                        .child(
                            Button::new("terminal-search-next")
                                .ghost()
                                .xsmall()
                                .disabled(nav_disabled)
                                .icon(ui::ui_icon(IconName::ChevronDown))
                                .tooltip("下一个匹配 (Enter)")
                                .tooltip_placement(Placement::Bottom)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.step_search_match(1, cx);
                                })),
                        )
                        .child(
                            Button::new("terminal-search-close")
                                .ghost()
                                .xsmall()
                                .icon(ui::ui_icon(IconName::CloseSmall))
                                .tooltip("关闭 (Esc)")
                                .tooltip_placement(Placement::Bottom)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.close_search(window, cx);
                                })),
                        ),
                )
                .into_any_element(),
        )
    }
}

fn toggle_button(
    active: bool,
    tooltip: &'static str,
    button: Button,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> Button {
    let styled = if active {
        button.primary()
    } else {
        button.ghost()
    };
    styled
        .tooltip(tooltip)
        .tooltip_placement(Placement::Bottom)
        .on_click(on_click)
}

/// 按偏移量循环跳转匹配下标；没有匹配时返回 `None`。
pub(in crate::terminal) fn step_match(
    active: Option<usize>,
    total: usize,
    delta: isize,
) -> Option<usize> {
    if total == 0 {
        return None;
    }
    let current = match active {
        Some(ix) => ix.min(total - 1) as isize,
        None => {
            return Some(if delta >= 0 { 0 } else { total - 1 });
        }
    };
    let next = (current + delta).rem_euclid(total as isize) as usize;
    Some(next)
}

/// 格式化匹配计数显示：`3/12`、`无结果`、`正则无效`，空查询返回 `None`。
pub(in crate::terminal) fn format_match_counter(
    query: &str,
    error: Option<&str>,
    active: Option<usize>,
    total: usize,
) -> Option<SharedString> {
    if query.is_empty() {
        return None;
    }
    if error.is_some() {
        return Some("正则无效".into());
    }
    if total == 0 {
        return Some("无结果".into());
    }
    let display = active.map_or(0, |ix| ix.min(total - 1) + 1);
    Some(format!("{display}/{total}").into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streaming_wakeups_keep_the_first_refresh_deadline() {
        let mut search = TerminalSearch {
            open: true,
            query: "log".into(),
            ..Default::default()
        };
        assert!(search.schedule_refresh());
        for _ in 0..100 {
            assert!(!search.schedule_refresh());
        }
        assert!(search.finish_search());
        assert!(search.schedule_refresh());
        assert!(!search.finish_search());
        assert!(search.schedule_refresh());
        search.cancel();
        assert!(!search.schedule_refresh());
    }

    #[test]
    fn step_match_wraps_in_both_directions() {
        assert_eq!(step_match(None, 0, 1), None);
        assert_eq!(step_match(Some(0), 0, -1), None);
        assert_eq!(step_match(None, 3, 1), Some(0));
        assert_eq!(step_match(None, 3, -1), Some(2));
        assert_eq!(step_match(Some(0), 3, 1), Some(1));
        assert_eq!(step_match(Some(2), 3, 1), Some(0));
        assert_eq!(step_match(Some(0), 3, -1), Some(2));
        assert_eq!(step_match(Some(1), 3, -1), Some(0));
        assert_eq!(step_match(Some(10), 3, 1), Some(0));
    }

    #[test]
    fn format_match_counter_handles_empty_error_zero_and_active() {
        assert_eq!(format_match_counter("", None, None, 0), None);
        assert_eq!(
            format_match_counter("[", Some("unclosed"), None, 0).as_deref(),
            Some("正则无效")
        );
        assert_eq!(
            format_match_counter("abc", None, None, 0).as_deref(),
            Some("无结果")
        );
        assert_eq!(
            format_match_counter("abc", None, Some(2), 12).as_deref(),
            Some("3/12")
        );
    }
}
