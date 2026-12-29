// "Position your image": which square of a picked picture is taken. Mounted over the panes and the
// other dialogs.
//
// The program asks for it (`Cutter`) when `ClientApp::pick_picture` has a picture, and what is cut goes
// to whoever asked for the picture. Reads nothing of the model but whether we are signed in.

use std::rc::Rc;

use gpui::{App, Context, Entity, FocusHandle, Focusable, Window, div, prelude::*, px};
use pylon_client_state::{Action, Changed, DeskAction};
use pylon_ui::{
    prepare_avatar_at, theme,
    widgets::{Button, ButtonSize, ButtonVariant, Cropper, Modal},
};

use crate::{
    app::{Cutter, Uncut, data_url},
    views::{connection::ViewApp, profile::named},
};

/// The frame and the slider with the dialog's padding and edge around them.
const WIDTH: f32 = 256.0 + 2.0 * 19.0;

/// Asks for a picture and its square, and gives it to `then` as a `data:` URL.
pub(crate) fn pick_picture(
    app: &ViewApp,
    then: impl FnOnce(String, &mut App) + 'static,
    cx: &mut App,
) {
    match app {
        ViewApp::Live(app) => app.update(cx, |app, cx| app.pick_picture(then, cx)),
        #[cfg(test)]
        ViewApp::Test(_) => cx.defer(move |cx| then("data:image/png;base64,".into(), cx)),
    }
}

struct Open {
    modal: Entity<Modal>,
    cropper: Entity<Cropper>,
    uncut: Uncut,
}

pub(crate) struct CropDialogView {
    app: ViewApp,
    /// Came in and is not on screen yet.
    asked: Option<Uncut>,
    open: Option<Open>,
    back_to: Option<FocusHandle>,
}

impl CropDialogView {
    pub(crate) fn new(app: ViewApp, cx: &mut Context<Self>) -> Self {
        let this = cx.weak_entity();
        cx.set_global(Cutter(Rc::new(move |uncut, cx| {
            let _ = this.update(cx, |this, cx| {
                this.asked = Some(uncut);
                cx.notify();
            });
        })));
        app.subscribe(cx, |this, changed, cx| {
            let signed_in = this.app.read_model(cx, |m| m.self_id().is_some());
            if changed.intersects(Changed::SIGN_IN) && this.is_open() && !signed_in {
                this.asked = None;
                this.open = None;
                cx.notify();
            }
        })
        .detach();
        Self {
            app,
            asked: None,
            open: None,
            back_to: None,
        }
    }

    pub(crate) fn is_open(&self) -> bool {
        self.asked.is_some() || self.open.is_some()
    }

    fn show(&mut self, uncut: Uncut, window: &mut Window, cx: &mut Context<Self>) {
        // One that was open is given up for the new one.
        if self.open.take().is_none() {
            self.back_to = window.focused(cx);
        }
        let cropper = cx.new(|cx| Cropper::new(&uncut.picture, cx));
        let (cancel, apply) = (cx.focus_handle(), cx.focus_handle());
        let ring = vec![cropper.focus_handle(cx), cancel.clone(), apply.clone()];
        let [dropped, cancelled, applied] = [(); 3].map(|()| cx.weak_entity());
        let body = cropper.clone();
        let modal = cx.new(|cx| {
            Modal::new("Position your image", cx)
                .width(px(WIDTH))
                .focus_ring(ring)
                .body(move |_, _| {
                    div()
                        .debug_selector(|| "crop-dialog".to_owned())
                        .pt(px(theme::SPACE_1))
                        .child(body.clone())
                        .into_any_element()
                })
                .footer(move |_, _| {
                    let (cancelled, applied) = (cancelled.clone(), applied.clone());
                    div()
                        .flex()
                        .gap(px(theme::SPACE_2))
                        .child(named(
                            "crop-cancel",
                            Button::new("crop-cancel-button", "Cancel")
                                .variant(ButtonVariant::Secondary)
                                .size(ButtonSize::Md)
                                .focus_handle(cancel.clone())
                                .on_click(move |window, cx| {
                                    let _ = cancelled.update(cx, |this, cx| this.close(window, cx));
                                }),
                        ))
                        .child(named(
                            "crop-apply",
                            Button::new("crop-apply-button", "Apply")
                                .variant(ButtonVariant::Primary)
                                .size(ButtonSize::Md)
                                .focus_handle(apply.clone())
                                .on_click(move |window, cx| {
                                    let _ = applied.update(cx, |this, cx| this.apply(window, cx));
                                }),
                        ))
                        .into_any_element()
                })
                .on_cancel(move |window, cx| {
                    let _ = dropped.update(cx, |this, cx| this.close(window, cx));
                })
        });
        // On "Apply": a picture that lies well is taken with Enter.
        modal.update(cx, |modal, cx| modal.open(2, None, window, cx));
        self.open = Some(Open {
            modal,
            cropper,
            uncut,
        });
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<Open> {
        let open = self.open.take();
        if let Some(focus) = self.back_to.take() {
            window.focus(&focus, cx);
        }
        cx.notify();
        open
    }

    fn apply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = self.close(window, cx) else {
            return;
        };
        let crop = open.cropper.read(cx).crop();
        let Uncut { bytes, then, .. } = open.uncut;
        let cut = cx.background_executor().spawn(async move {
            prepare_avatar_at(&bytes, crop).map(|picture| data_url(&picture))
        });
        let app = self.app.clone();
        cx.spawn(async move |_, cx| {
            let cut = cut.await;
            cx.update(|cx| match cut {
                Ok(url) => then(url, cx),
                Err(reason) => {
                    let said = format!("Couldn't use that picture: {reason}");
                    app.act(Action::Desk(DeskAction::Say(said)), cx);
                }
            });
        })
        .detach();
    }
}

impl Render for CropDialogView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(uncut) = self.asked.take() {
            self.show(uncut, window, cx);
        }
        // The dialog covers what it is laid out in, which must be the whole window.
        div()
            .absolute()
            .inset_0()
            .children(self.open.as_ref().map(|open| open.modal.clone()))
    }
}

#[cfg(test)]
pub(crate) mod tests;
