//! 所有终端关闭后中间列显示的**欢迎页**。

use gpui::{
    AnyElement, Context, CursorStyle, InteractiveElement as _, IntoElement, ParentElement as _,
    Pixels, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, px, svg,
};
use gpui_kit::base::h_flex;
use gpui_kit::component::{ActiveTheme as _, IconNamed as _, v_flex};

use crate::AppRoot;
use crate::actions::{NewLocalTerminal, NewSessionDialog, OpenSettings};
use ui::IconName;
use views::sessions::SessionSummary;

const WELCOME_CONTENT_WIDTH: Pixels = px(420.);
const LOGO_BOX_SIZE: Pixels = px(52.);
const LOGO_ICON_SIZE: Pixels = ui::metrics::ICON_SIZE;
const ACTION_ROW_HEIGHT: Pixels = ui::metrics::ROW_HEIGHT;
const ACTION_ICON_SIZE: Pixels = ui::metrics::ICON_SIZE;
const WELCOME_RECENT_LIMIT: usize = 5;
impl AppRoot {
    pub(crate) fn render_welcome(&self, cx: &mut Context<Self>) -> AnyElement {
        let background = cx.theme().background;
        let foreground = cx.theme().foreground;
        let muted = cx.theme().muted;
        let muted_foreground = cx.theme().muted_foreground;
        let border = cx.theme().border;
        let recent = self
            .sessions
            .read(cx)
            .recent_summaries(WELCOME_RECENT_LIMIT);

        v_flex()
            .size_full()
            .items_center()
            .id("welcome-scroll")
            .overflow_y_scroll()
            .py_4()
            .px(px(24.))
            .bg(background)
            .child(
                v_flex()
                    .w_full()
                    .flex_shrink_0()
                    .my_auto()
                    .max_w(WELCOME_CONTENT_WIDTH)
                    .gap(px(22.))
                    .child(
                        h_flex()
                            .gap(px(14.))
                            .child(
                                h_flex()
                                    .flex_none()
                                    .justify_center()
                                    .size(LOGO_BOX_SIZE)
                                    .rounded_lg()
                                    .bg(muted)
                                    .child(
                                        svg()
                                            .path(ui::commands::NEW_LOCAL.icon.path())
                                            .w(LOGO_ICON_SIZE)
                                            .h(LOGO_ICON_SIZE)
                                            .text_color(foreground),
                                    ),
                            )
                            .child(
                                v_flex()
                                    .gap(px(2.))
                                    .child(
                                        div()
                                            .text_xl()
                                            .text_color(foreground)
                                            .child("欢迎使用 Alacrterm"),
                                    )
                                    .child(
                                        div()
                                            .text_sm()
                                            .text_color(muted_foreground)
                                            .child("打开本地终端，或连接远程主机。"),
                                    ),
                            ),
                    )
                    .child(
                        v_flex()
                            .gap(px(8.))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(muted_foreground)
                                    .child("快速开始"),
                            )
                            .child(div().h(px(1.)).w_full().bg(border))
                            .child(
                                v_flex()
                                    .gap(px(2.))
                                    .child(self.welcome_action(
                                        "welcome-new-terminal",
                                        ui::commands::NEW_LOCAL.icon,
                                        ui::commands::NEW_LOCAL.title,
                                        crate::keymap::shortcut(&NewLocalTerminal, cx),
                                        cx,
                                        |_, window, cx| {
                                            window.dispatch_action(Box::new(NewLocalTerminal), cx)
                                        },
                                    ))
                                    .child(self.welcome_action(
                                        "welcome-new-ssh",
                                        ui::commands::NEW_SSH.icon,
                                        ui::commands::NEW_SSH.title,
                                        crate::keymap::shortcut(&NewSessionDialog, cx),
                                        cx,
                                        |_, window, cx| {
                                            window.dispatch_action(Box::new(NewSessionDialog), cx)
                                        },
                                    ))
                                    .child(self.welcome_action(
                                        "welcome-open-settings",
                                        ui::commands::SETTINGS.icon,
                                        ui::commands::SETTINGS.title,
                                        crate::keymap::shortcut(&OpenSettings, cx),
                                        cx,
                                        |this, window, cx| this.open_settings_window(window, cx),
                                    )),
                            ),
                    )
                    .child(self.render_welcome_recent(&recent, cx)),
            )
            .into_any_element()
    }

    fn render_welcome_recent(
        &self,
        recent: &[SessionSummary],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let muted_foreground = cx.theme().muted_foreground;
        let border = cx.theme().border;

        let list = if recent.is_empty() {
            v_flex().child(
                h_flex()
                    .h(ACTION_ROW_HEIGHT)
                    .px(px(6.))
                    .items_center()
                    .text_xs()
                    .text_color(muted_foreground)
                    .child("暂无最近会话"),
            )
        } else {
            v_flex().gap(px(2.)).children(
                recent
                    .iter()
                    .map(|session| self.welcome_recent_row(session, cx)),
            )
        };

        v_flex()
            .gap(px(8.))
            .child(
                div()
                    .text_xs()
                    .text_color(muted_foreground)
                    .child("最近会话"),
            )
            .child(div().h(px(1.)).w_full().bg(border))
            .child(list)
            .into_any_element()
    }

    fn welcome_recent_row(&self, session: &SessionSummary, cx: &mut Context<Self>) -> AnyElement {
        let foreground = cx.theme().foreground;
        let muted = cx.theme().muted;
        let muted_foreground = cx.theme().muted_foreground;
        let id = session.id;
        let endpoint = session.endpoint();
        let folder = session.folder.clone();

        h_flex()
            .id(SharedString::from(format!("welcome-recent-{id}")))
            .h(ACTION_ROW_HEIGHT)
            .px(px(6.))
            .gap(px(10.))
            .rounded_sm()
            .cursor(CursorStyle::PointingHand)
            .hover(move |style| style.bg(muted))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.open_session_by_id(id, window, cx);
            }))
            .child(match session.system_icon() {
                Some(icon) => icon.element().into_any_element(),
                None => svg()
                    .path(IconName::Globe.path())
                    .flex_none()
                    .w(ACTION_ICON_SIZE)
                    .h(ACTION_ICON_SIZE)
                    .text_color(muted_foreground)
                    .into_any_element(),
            })
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_sm()
                            .text_color(foreground)
                            .child(session.name.clone()),
                    )
                    .when_some(folder, |row, folder| {
                        row.child(
                            div()
                                .flex_none()
                                .text_xs()
                                .text_color(muted_foreground)
                                .child(folder),
                        )
                    }),
            )
            .child(
                div()
                    .min_w_0()
                    .max_w(gpui::relative(0.42))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_xs()
                    .text_color(muted_foreground)
                    .child(endpoint),
            )
            .child(
                ui::toolbar::tool_button("edit-recent", IconName::Settings2, "编辑 SSH 会话")
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        let path = this.sessions.read(cx).path_by_id(id);
                        if let Some(path) = path {
                            this.open_edit_session_dialog(&path, window, cx);
                        }
                    })),
            )
            .into_any_element()
    }

    /// 一行操作项：图标 + 名称 + 可选快捷键。
    fn welcome_action(
        &self,
        id: &'static str,
        icon: IconName,
        label: &'static str,
        shortcut: Option<String>,
        cx: &mut Context<Self>,
        on_click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> AnyElement {
        let foreground = cx.theme().foreground;
        let muted = cx.theme().muted;
        let muted_foreground = cx.theme().muted_foreground;

        let row = h_flex()
            .id(id)
            .h(ACTION_ROW_HEIGHT)
            .px(px(6.))
            .gap(px(10.))
            .rounded_sm()
            .cursor(CursorStyle::PointingHand)
            .hover(move |style| style.bg(muted))
            .on_click(cx.listener(move |this, _, window, cx| on_click(this, window, cx)))
            .child(
                svg()
                    .path(icon.path())
                    .flex_none()
                    .w(ACTION_ICON_SIZE)
                    .h(ACTION_ICON_SIZE)
                    .text_color(muted_foreground),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_sm()
                    .text_color(foreground)
                    .child(label),
            );

        match shortcut {
            Some(shortcut) => row
                .child(
                    div()
                        .flex_none()
                        .text_xs()
                        .text_color(muted_foreground)
                        .child(shortcut),
                )
                .into_any_element(),
            None => row.into_any_element(),
        }
    }
}
