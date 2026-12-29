//! Shared dialog presentation. Owners handle validation and dismissal.
use gpui::{App, Div, Entity, ParentElement as _, Styled as _, div, prelude::FluentBuilder as _};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _,
    button::{Button, ButtonVariants as _},
    dialog::{DialogAction, DialogClose, DialogFooter},
    input::{Input, InputState},
    v_flex,
};

pub fn footer(cancel: Option<&'static str>, confirm: &'static str, enabled: bool) -> DialogFooter {
    DialogFooter::new()
        .when_some(cancel, |footer, label| {
            footer.child(DialogClose::new().child(Button::new("cancel").label(label)))
        })
        .child(
            DialogAction::new().child(
                Button::new("confirm")
                    .label(confirm)
                    .primary()
                    .disabled(!enabled),
            ),
        )
}

pub fn field_label(label: impl Into<gpui::SharedString>, cx: &App) -> Div {
    div()
        .text_sm()
        .text_color(cx.theme().muted_foreground)
        .child(label.into())
}

pub fn field(label: &'static str, input: &Entity<InputState>, cx: &App) -> Div {
    v_flex()
        .gap_1()
        .child(field_label(label, cx))
        .child(Input::new(input))
}

pub fn dismiss_footer(label: &'static str) -> DialogFooter {
    DialogFooter::new().child(DialogClose::new().child(Button::new("dismiss").label(label)))
}
