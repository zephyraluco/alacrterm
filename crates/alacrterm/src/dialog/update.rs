//! Version confirmation and download/install progress without opening Settings.
use crate::{
    AppRoot,
    updates::{self, Phase, UpdateOffer},
};
use gpui::StatefulInteractiveElement as _;
use gpui::prelude::FluentBuilder as _;
use gpui::{
    App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, Styled as _, Subscription, WeakEntity, Window, div, px,
};
use gpui_kit::component::{ActiveTheme as _, WindowExt as _, progress::Progress, v_flex};

#[derive(Default)]
struct InstallIntent {
    active: bool,
    owns_download: bool,
}
impl InstallIntent {
    // Only the owner may stop a transfer. Extraction and handoff are not cancellable.
    fn busy_dismiss_label(&self, phase: &Phase) -> Option<&'static str> {
        match phase {
            Phase::Downloading { .. } if self.owns_download => Some("取消下载"),
            Phase::Checking | Phase::Downloading { .. } if !self.active => Some("关闭"),
            #[cfg(any(target_os = "macos", test))]
            Phase::Native(updater::macos::State::Downloading)
                if self.active && updater::macos::can_cancel_download() =>
            {
                Some("取消下载")
            }
            #[cfg(any(target_os = "macos", test))]
            Phase::Native(updater::macos::State::Checking) if !self.active => Some("关闭"),
            _ => None,
        }
    }

    fn begin(&mut self, owns_download: bool) {
        self.active = true;
        self.owns_download = owns_download;
    }
    fn cancel(&mut self) -> bool {
        self.active = false;
        std::mem::take(&mut self.owns_download)
    }
    fn prepared(&mut self, success: bool) -> bool {
        let requested = std::mem::take(&mut self.active);
        self.owns_download = false;
        success && requested
    }
}

struct UpdateDialog {
    root: WeakEntity<AppRoot>,
    updates: Entity<updates::Updates>,
    intent: InstallIntent,
    _subscription: Subscription,
}

#[cfg(any(target_os = "macos", test))]
fn can_defer_native(phase: &Phase, owns_install: bool) -> bool {
    !owns_install
        && matches!(
            phase,
            Phase::Native(
                updater::macos::State::Available
                    | updater::macos::State::Deferred
                    | updater::macos::State::WaitingRestart
            )
        )
}

pub(crate) fn check(root: WeakEntity<AppRoot>, window: &mut Window, cx: &mut App) {
    if window.has_active_dialog(cx) {
        return;
    }
    let model = updates::model(cx);
    if !model.read(cx).entry_enabled() {
        return;
    }
    if !model.read(cx).phase.has_update() {
        model.update(cx, |update, cx| update.check(cx));
    }
    open(root, window, cx);
}

pub(crate) fn open(root: WeakEntity<AppRoot>, window: &mut Window, cx: &mut App) {
    if window.has_active_dialog(cx) {
        return;
    }
    if matches!(updates::model(cx).read(cx).phase, Phase::Disabled) {
        return;
    }
    let view = cx.new(|cx| {
        let model = updates::model(cx);
        let subscription =
            cx.observe_in(&model, window, |this: &mut UpdateDialog, _, window, cx| {
                this.advance(window, cx);
                cx.notify();
            });
        UpdateDialog {
            root,
            updates: model,
            intent: InstallIntent::default(),
            _subscription: subscription,
        }
    });
    window.open_dialog(cx, move |dialog, _, cx| {
        let state = view.read(cx);
        let update = state.updates.read(cx);
        let busy = state.intent.active || update.busy();
        let cancel = if failed(&update.phase) {
            Some("关闭")
        } else {
            update.phase.has_update().then_some("稍后再说")
        };
        let dismiss = state.intent.busy_dismiss_label(&update.phase);
        let cancelling = view.clone();
        let updating = view.clone();
        dialog
            .title("软件更新")
            .w(px(460.))
            .close_button(false)
            .overlay_closable(false)
            .when_some(dismiss, |dialog, label| {
                dialog.footer(ui::dialog::dismiss_footer(label))
            })
            .when(!busy, |dialog| {
                dialog.footer(ui::dialog::footer(
                    cancel,
                    action_label(&update.phase),
                    true,
                ))
            })
            .child(view.clone())
            .on_ok(move |_, window, cx| updating.update(cx, |this, cx| this.confirm(window, cx)))
            .on_cancel(move |_, _, cx| {
                cancelling.update(cx, |this, cx| {
                    let update = this.updates.read(cx);
                    if (this.intent.active || update.busy())
                        && this.intent.busy_dismiss_label(&update.phase).is_none()
                    {
                        return false;
                    }
                    #[cfg(any(target_os = "macos", test))]
                    if this.intent.active
                        && matches!(
                            update.phase,
                            Phase::Native(updater::macos::State::Downloading)
                        )
                    {
                        return updater::macos::cancel_download();
                    }
                    this.cancel(cx);
                    true
                })
            })
    });
}

impl UpdateDialog {
    fn cancel(&mut self, cx: &mut Context<Self>) {
        #[cfg(any(target_os = "macos", test))]
        if can_defer_native(&self.updates.read(cx).phase, self.intent.active) {
            updater::macos::defer();
        }
        let owned = self.intent.cancel();
        if owned && matches!(self.updates.read(cx).phase, Phase::Downloading { .. }) {
            self.updates
                .update(cx, |update, cx| update.cancel_download(cx));
        }
        self.intent.owns_download = false;
    }

    // Both Enter and the primary button follow the same dismissal rules.
    fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let update = self.updates.read(cx);
        if self.intent.active || update.busy() {
            return false;
        }
        match &update.phase {
            phase if failed(phase) => self.updates.update(cx, |update, cx| update.check(cx)),
            Phase::Available(UpdateOffer::Signed(_)) => {
                self.intent.begin(true);
                self.updates.update(cx, |update, cx| update.download(cx));
            }
            Phase::Ready { .. } => {
                self.intent.begin(false);
                self.advance(window, cx);
            }
            Phase::Available(UpdateOffer::Manual(_)) => {
                cx.open_url(updater::DOWNLOAD_PAGE);
                return true;
            }
            #[cfg(any(target_os = "macos", test))]
            Phase::Native(state) if state.has_update() => {
                self.intent.begin(false);
                updater::macos::install();
            }
            _ => return true,
        }
        cx.notify();
        false
    }

    fn advance(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.intent.active {
            return;
        }
        match self.updates.read(cx).phase.clone() {
            Phase::Ready { .. } => {
                self.intent.owns_download = false;
                let dialog = cx.weak_entity();
                updates::install_package(
                    self.root.clone(),
                    window,
                    cx,
                    move |success, _window, cx| {
                        dialog
                            .update(cx, |dialog, _| dialog.intent.prepared(success))
                            .unwrap_or(false)
                    },
                );
            }
            Phase::Available(_) | Phase::Failed(_) | Phase::Disabled => {
                self.intent.active = false;
                self.intent.owns_download = false;
            }
            #[cfg(any(target_os = "macos", test))]
            Phase::Native(
                updater::macos::State::Failed
                | updater::macos::State::Current
                | updater::macos::State::Idle
                | updater::macos::State::Deferred,
            ) => {
                self.intent.active = false;
            }
            _ => {}
        }
    }
}

fn failed(phase: &Phase) -> bool {
    match phase {
        Phase::Failed(_) => true,
        #[cfg(any(target_os = "macos", test))]
        Phase::Native(updater::macos::State::Failed) => true,
        _ => false,
    }
}

fn action_label(phase: &Phase) -> &'static str {
    match phase {
        Phase::Available(UpdateOffer::Manual(_)) => "前往下载页",
        Phase::Ready { .. } => "安装并重启",
        #[cfg(any(target_os = "macos", test))]
        Phase::Native(updater::macos::State::WaitingRestart) => "立即重启",
        _ if failed(phase) => "重新检查",
        _ if phase.has_update() => "更新并重启",
        _ => "完成",
    }
}

fn summary(update: &updates::Updates, cx: &App) -> impl IntoElement {
    let status = update.status();
    let error = failed(&update.phase);
    let version = env!("CARGO_PKG_VERSION");
    let versions = match update.available_version().filter(|v| !v.is_empty()) {
        Some(target) => format!("当前版本 {version}   →   {target}"),
        None => format!("当前版本 {version}"),
    };
    let title = match update.phase {
        Phase::Disabled => "更新不可用".to_owned(),
        Phase::Available(UpdateOffer::Signed(_)) => "发现新版本".to_owned(),
        Phase::Available(UpdateOffer::Manual(_)) => "需要手动更新".to_owned(),
        _ if error => "更新失败".to_owned(),
        _ => status.clone(),
    };
    v_flex()
        .gap_2()
        .child(
            div()
                .text_base()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .when(error, |title| title.text_color(cx.theme().danger))
                .child(title),
        )
        .child(
            div()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(versions),
        )
        .when(update.busy(), |view| {
            let progress = update.progress();
            view.child(
                Progress::new("update-progress")
                    .loading(progress.is_none())
                    .value(progress.unwrap_or_default()),
            )
        })
        .when(error || matches!(update.phase, Phase::Disabled), |view| {
            view.child(div().text_sm().child(status.clone()))
        })
        .when(
            !update.notice.is_empty() && update.notice != status && !update.is_current(),
            |view| view.child(div().text_sm().child(update.notice.clone())),
        )
}

impl Render for UpdateDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let update = self.updates.read(cx);
        let available = update.phase.has_update();
        v_flex()
            .gap_3()
            .child(summary(update, cx))
            .when(available, |view| {
                let notes = update.release_notes();
                view.when(!notes.trim().is_empty(), |view| {
                    view.child(
                        v_flex()
                            .gap_2()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .child("更新内容"),
                            )
                            .child(
                                div()
                                    .id("update-release-notes")
                                    .max_h(px(200.))
                                    .overflow_y_scroll()
                                    .text_sm()
                                    .child(notes),
                            ),
                    )
                })
            })
    }
}

#[cfg(test)]
mod tests {
    use super::{InstallIntent, Phase, UpdateOffer, action_label};
    #[test]
    fn busy_dialog_only_cancels_its_own_download_and_locks_preparation() {
        let mut intent = InstallIntent::default();
        let update = crate::updates::test_release();
        let download = Phase::Downloading {
            update: update.clone(),
            percent: 25,
        };
        assert_eq!(intent.busy_dismiss_label(&Phase::Checking), Some("关闭"));
        assert_eq!(intent.busy_dismiss_label(&download), Some("关闭"));
        intent.begin(true);
        assert_eq!(intent.busy_dismiss_label(&download), Some("取消下载"));
        assert_eq!(
            intent.busy_dismiss_label(&Phase::Preparing {
                update,
                package: "file".into()
            }),
            None
        );
        assert_eq!(
            intent.busy_dismiss_label(&Phase::Native(updater::macos::State::Installing)),
            None
        );
    }

    #[test]
    fn actions_match_the_update_path() {
        let manual = Phase::Available(UpdateOffer::Manual(semver::Version::new(2, 0, 0)));
        assert_eq!(action_label(&manual), "前往下载页");
        assert_eq!(action_label(&Phase::Failed("offline".into())), "重新检查");
        assert_eq!(
            action_label(&Phase::Native(updater::macos::State::Failed)),
            "重新检查"
        );
        assert_eq!(action_label(&Phase::Current), "完成");
        assert_eq!(action_label(&Phase::Disabled), "完成");
    }
    #[test]
    fn another_window_cannot_defer_an_install_in_progress() {
        use super::{Phase, can_defer_native};
        use updater::macos::State;
        for state in [State::Downloading, State::Installing, State::Checking] {
            assert!(!can_defer_native(&Phase::Native(state), false));
        }
        for state in [State::Available, State::WaitingRestart, State::Deferred] {
            assert!(can_defer_native(&Phase::Native(state), false));
            assert!(!can_defer_native(&Phase::Native(state), true));
        }
    }
    #[test]
    fn cancelled_or_failed_preparation_cannot_continue_installing() {
        let mut intent = InstallIntent::default();
        intent.begin(true);
        assert!(intent.cancel());
        assert!(!intent.prepared(true));
        intent.begin(false);
        assert!(!intent.prepared(false));
        assert!(!intent.prepared(true));
        intent.begin(false);
        assert!(intent.prepared(true));
        assert!(!intent.prepared(true));
    }
    #[test]
    fn cancellation_only_owns_downloads_started_by_this_dialog() {
        let mut intent = InstallIntent::default();
        assert!(!intent.cancel());
        intent.begin(false);
        assert!(!intent.cancel());
        intent.begin(true);
        assert!(intent.cancel());
        assert!(!intent.cancel());
    }
}
