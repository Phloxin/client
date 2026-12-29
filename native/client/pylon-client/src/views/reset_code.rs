// "Password reset code": a code that sets somebody's new password, shown once. Mounted over the panes.
//
// Reads `m.admin.reset_code` and `m.reset_code_line()`. "Copy" puts the code on the clipboard and
// says so; closing sends `AdminAction::CloseResetCode`, after which nobody has it any more. The code
// is a secret: this view keeps no copy of it.

use gpui::{AnyElement, ClipboardItem, Context, Entity, FocusHandle, Window, div, prelude::*, px};
use pylon_client_state::{
    Action, Changed, DeskAction,
    admin::{AdminAction, words::RESET_CODE_COPIED},
};
use pylon_ui::{
    code_font, emoji_text, theme,
    widgets::{Button, ButtonSize, ButtonVariant, Modal},
};

use crate::views::{connection::ViewApp, profile::named, roles_popup::close_cross};

const WIDTH: f32 = 420.0;

pub(crate) struct ResetCodeView {
    app: ViewApp,
    modal: Option<Entity<Modal>>,
    back_to: Option<FocusHandle>,
}

impl ResetCodeView {
    pub(crate) fn new(app: ViewApp, cx: &mut Context<Self>) -> Self {
        app.subscribe(cx, |_, changed, cx| {
            if changed.intersects(Changed::OVERLAY) {
                cx.notify();
            }
        })
        .detach();
        Self {
            app,
            modal: None,
            back_to: None,
        }
    }

    fn follow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let wanted = self.app.read_model(cx, |m| m.admin.reset_code.is_some());
        match (wanted, self.modal.take()) {
            (true, None) => self.show(window, cx),
            (false, Some(modal)) => {
                modal.update(cx, |modal, cx| modal.close(false, window, cx));
                if let Some(focus) = self.back_to.take() {
                    window.focus(&focus, cx);
                }
            }
            (_, modal) => self.modal = modal,
        }
    }

    fn show(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.back_to = window.focused(cx);
        let copy = cx.focus_handle();
        let ring = vec![copy.clone()];
        let body = cx.weak_entity();
        let cancelled = self.app.clone();
        let modal = cx.new(|cx| {
            Modal::new("Password reset code", cx)
                .width(px(WIDTH))
                .focus_ring(ring)
                .body(move |_, cx| {
                    body.update(cx, |this, cx| this.render_body(&copy, cx))
                        .unwrap_or_else(|_| div().into_any_element())
                })
                .on_cancel(move |_, cx| {
                    cancelled.act(Action::Admin(AdminAction::CloseResetCode), cx);
                })
        });
        modal.update(cx, |modal, cx| modal.open(0, None, window, cx));
        self.modal = Some(modal);
    }

    fn copy(&self, cx: &mut Context<Self>) {
        let code = self.app.read_model(cx, |m| {
            let code = m.admin.reset_code.as_ref()?;
            Some(code.code.expose().to_owned())
        });
        if let Some(code) = code {
            cx.write_to_clipboard(ClipboardItem::new_string(code));
            let say = DeskAction::Say(RESET_CODE_COPIED.into());
            self.app.act(Action::Desk(say), cx);
        }
    }

    fn render_body(&mut self, focus: &FocusHandle, cx: &mut Context<Self>) -> AnyElement {
        let shown = self.app.read_model(cx, |m| {
            let code = m.admin.reset_code.as_ref()?;
            Some((code.code.expose().to_owned(), m.reset_code_line()?))
        });
        let Some((code, line)) = shown else {
            return div().into_any_element();
        };
        let this = cx.weak_entity();
        div()
            .debug_selector(|| "reset-code".to_owned())
            .relative()
            .w_full()
            .flex()
            .flex_col()
            .items_center()
            .child(close_cross(&self.app, AdminAction::CloseResetCode))
            .child(
                div()
                    .pt(px(10.0))
                    .pb(px(6.0))
                    .font(code_font(cx))
                    .text_size(px(22.0))
                    .text_color(theme::text())
                    .child(code),
            )
            .child(
                div()
                    .w_full()
                    .text_center()
                    .text_size(px(theme::TEXT_SM))
                    .line_height(theme::line_height_for(
                        theme::TEXT_SM,
                        theme::LINE_HEIGHT_TEXT,
                    ))
                    .text_color(theme::text_2())
                    .child(emoji_text(line)),
            )
            .child(
                named(
                    "reset-code-copy",
                    Button::new("reset-code-copy-button", "Copy")
                        .variant(ButtonVariant::Secondary)
                        .size(ButtonSize::Md)
                        .focus_handle(focus.clone())
                        .on_click(move |_, cx| {
                            let _ = this.update(cx, |this, cx| this.copy(cx));
                        }),
                )
                .mt(px(theme::SPACE_3)),
            )
            .into_any_element()
    }
}

impl Render for ResetCodeView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.follow(window, cx);
        // The dialog covers what it is laid out in, which must be the whole window.
        div().absolute().inset_0().children(self.modal.clone())
    }
}
