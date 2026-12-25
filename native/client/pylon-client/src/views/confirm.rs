// Modal confirmation dialog backed by `pylon_ui::widgets::Modal`, subscribed to
// `Changed::OVERLAY`.

use std::rc::Rc;

use gpui::{App, Context, Entity, FocusHandle, Window, div, prelude::*, px};
use pylon_client_state::{Action, Changed, ConfirmDialog, activities::HostWindow};
use pylon_ui::{
    emoji_text, theme,
    widgets::{Button, ButtonSize, ButtonVariant, Modal},
};

use crate::app::{ClientApp, ModelChanged};

type ActionFn = Rc<dyn Fn(Action, &mut Window, &mut App)>;

pub struct ConfirmDialogView {
    app: Entity<ClientApp>,
    /// The window it is in: it shows what is asked there.
    host: HostWindow,
    modal: Option<Entity<Modal>>,
    shown_dialog: Option<ConfirmDialog>,
    saved_focus: Option<FocusHandle>,
}

impl ConfirmDialogView {
    pub fn new(app: Entity<ClientApp>, cx: &mut Context<Self>) -> Self {
        Self::in_window(app, HostWindow::Main, cx)
    }

    pub fn in_window(app: Entity<ClientApp>, host: HostWindow, cx: &mut Context<Self>) -> Self {
        cx.subscribe(&app, |_this, _app, ev: &ModelChanged, cx| {
            // A question goes to the main window when the one it was asked in is closed.
            if ev.0.intersects(Changed::OVERLAY | Changed::ACTIVITIES) {
                cx.notify();
            }
        })
        .detach();

        Self {
            app,
            host,
            modal: None,
            shown_dialog: None,
            saved_focus: None,
        }
    }

    fn sync_modal(
        &mut self,
        dialog: Option<ConfirmDialog>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.shown_dialog == dialog {
            return;
        }
        let was_open = self.shown_dialog.is_some();
        let prev_modal = self.modal.take();
        self.shown_dialog = dialog.clone();

        match dialog {
            Some(d) => {
                let return_focus = if was_open {
                    self.saved_focus.clone()
                } else {
                    let focused = window.focused(cx);
                    self.saved_focus = focused.clone();
                    focused
                };
                if let Some(old) = prev_modal {
                    old.update(cx, |m, cx| {
                        m.close(false, window, cx);
                    });
                }
                let app = self.app.clone();
                let on_action: ActionFn = Rc::new(move |action, _window, cx| {
                    app.update(cx, |app, cx| app.act(action, cx));
                });
                let (modal, _, _) = open_confirm_modal(d, return_focus, on_action, window, cx);
                self.modal = Some(modal);
            }
            None => {
                let restore = self.saved_focus.take();
                if let Some(old) = prev_modal {
                    let closed = old.update(cx, |m, cx| m.close(true, window, cx));
                    if !closed && let Some(ref fh) = restore {
                        window.focus(fh, cx);
                    }
                }
            }
        }
    }
}

/// Creates and opens a `Modal` configured for `dialog` with Tab trapped between Cancel and
/// Confirm, Escape and scrim press-and-release mapped to `Action::CancelDialog`, and initial
/// focus placed on Cancel.
fn open_confirm_modal<V: 'static>(
    dialog: ConfirmDialog,
    return_focus: Option<FocusHandle>,
    on_action: ActionFn,
    window: &mut Window,
    cx: &mut Context<V>,
) -> (Entity<Modal>, FocusHandle, FocusHandle) {
    let cancel_focus = cx.focus_handle();
    let confirm_focus = cx.focus_handle();
    let cf_ring = cancel_focus.clone();
    let okf_ring = confirm_focus.clone();
    let cf_body = cancel_focus.clone();
    let okf_body = confirm_focus.clone();

    let on_scrim_cancel = on_action.clone();
    let on_cancel_click = on_action.clone();
    let on_confirm_click = on_action;
    let body_text = dialog.body;
    let cancel_label = dialog.cancel_label;
    let confirm_label = dialog.confirm_label;

    let modal = cx.new(|cx| {
        Modal::new(dialog.title, cx)
            .width(px(theme::DIALOG_WIDTH))
            .focus_ring(vec![cf_ring, okf_ring])
            .body(move |_window, _cx| {
                div()
                    .text_size(px(theme::TEXT_MD))
                    .line_height(theme::line_height_for(theme::TEXT_MD, 1.5))
                    .text_color(theme::text_2())
                    .child(emoji_text(body_text.clone()))
                    .into_any_element()
            })
            .footer(move |_window, _cx| {
                let on_cancel_click = on_cancel_click.clone();
                let on_confirm_click = on_confirm_click.clone();
                div()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(px(theme::SPACE_2))
                    .child(
                        div()
                            .id("confirm-cancel-wrap")
                            .debug_selector(|| "confirm-cancel".into())
                            .child(
                                Button::new("confirm-cancel", cancel_label.clone())
                                    .variant(ButtonVariant::Secondary)
                                    .size(ButtonSize::Md)
                                    .focus_handle(cf_body.clone())
                                    .on_click(move |window, cx| {
                                        on_cancel_click(Action::CancelDialog, window, cx);
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .id("confirm-ok-wrap")
                            .debug_selector(|| "confirm-ok".into())
                            .child(
                                Button::new("confirm-ok", confirm_label.clone())
                                    .variant(ButtonVariant::Danger)
                                    .active(true)
                                    .size(ButtonSize::Md)
                                    .focus_handle(okf_body.clone())
                                    .on_click(move |window, cx| {
                                        on_confirm_click(Action::ConfirmDialog, window, cx);
                                    }),
                            ),
                    )
                    .into_any_element()
            })
            .on_cancel(move |window, cx| {
                on_scrim_cancel(Action::CancelDialog, window, cx);
            })
    });

    modal.update(cx, |m, cx| {
        m.open(0, return_focus, window, cx);
    });

    (modal, cancel_focus, confirm_focus)
}

impl Render for ConfirmDialogView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let app = self.app.read(cx);
        let here = app.question_host() == self.host;
        let dialog = app.model().ui.confirm.clone().filter(|_| here);
        self.sync_modal(dialog, window, cx);
        match &self.modal {
            Some(modal) => modal.clone().into_any_element(),
            None => div().into_any_element(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{MouseButton, point, size};
    use pylon_call_api::ChannelId;
    use pylon_client_state::ConfirmAction;
    use std::cell::RefCell;

    struct ConfirmHarness {
        outside_focus: FocusHandle,
        modal: Entity<Modal>,
        cancel_focus: FocusHandle,
        confirm_focus: FocusHandle,
    }

    impl Render for ConfirmHarness {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .track_focus(&self.outside_focus)
                .child(self.modal.clone())
        }
    }

    fn sample_dialog() -> ConfirmDialog {
        ConfirmDialog {
            title: "Leave your call with mia?".into(),
            body: "Joining General will disconnect you from your call with mia.".into(),
            confirm_label: "Leave and join".into(),
            cancel_label: "Cancel".into(),
            action: ConfirmAction::Join(ChannelId::from(100)),
        }
    }

    #[gpui::test]
    fn confirm_dialog_clicks_confirm_and_cancel_and_traps_tab(cx: &mut gpui::TestAppContext) {
        let actions = Rc::new(RefCell::new(Vec::new()));
        let recorded = actions.clone();
        let (view, cx) = cx.add_window_view(|window, cx| {
            window.resize(size(px(1000.0), px(700.0)));
            let outside_focus = cx.focus_handle();
            window.focus(&outside_focus, cx);
            let on_action: ActionFn = Rc::new(move |act, _, _| {
                recorded.borrow_mut().push(act);
            });
            let (modal, cancel_focus, confirm_focus) = open_confirm_modal(
                sample_dialog(),
                Some(outside_focus.clone()),
                on_action,
                window,
                cx,
            );
            ConfirmHarness {
                outside_focus,
                modal,
                cancel_focus,
                confirm_focus,
            }
        });
        cx.run_until_parked();

        // Initial focus is on Cancel; Tab cycles Cancel -> Confirm -> Cancel.
        cx.update(|window, cx| {
            assert!(view.read(cx).cancel_focus.is_focused(window));
        });
        cx.simulate_keystrokes("tab");
        cx.update(|window, cx| {
            assert!(view.read(cx).confirm_focus.is_focused(window));
        });
        cx.simulate_keystrokes("tab");
        cx.update(|window, cx| {
            assert!(view.read(cx).cancel_focus.is_focused(window));
        });

        let ok_bounds = cx
            .debug_bounds("confirm-ok")
            .expect("confirm button bounds");
        cx.simulate_click(ok_bounds.center(), Default::default());

        let cancel_bounds = cx
            .debug_bounds("confirm-cancel")
            .expect("cancel button bounds");
        cx.simulate_click(cancel_bounds.center(), Default::default());

        let got = actions.borrow();
        assert_eq!(got.len(), 2);
        assert!(matches!(got[0], Action::ConfirmDialog));
        assert!(matches!(got[1], Action::CancelDialog));
    }

    #[gpui::test]
    fn confirm_dialog_cancels_on_escape_and_scrim_click_only(cx: &mut gpui::TestAppContext) {
        // Test scrim press inside -> release on scrim does NOT cancel, then scrim click cancels.
        let actions = Rc::new(RefCell::new(Vec::new()));
        let recorded = actions.clone();
        let (view, cx) = cx.add_window_view(|window, cx| {
            window.resize(size(px(1000.0), px(700.0)));
            let outside_focus = cx.focus_handle();
            window.focus(&outside_focus, cx);
            let on_action: ActionFn = Rc::new(move |act, _, _| {
                recorded.borrow_mut().push(act);
            });
            let (modal, cancel_focus, confirm_focus) = open_confirm_modal(
                sample_dialog(),
                Some(outside_focus.clone()),
                on_action,
                window,
                cx,
            );
            ConfirmHarness {
                outside_focus,
                modal,
                cancel_focus,
                confirm_focus,
            }
        });
        cx.run_until_parked();

        // Press inside dialog center, drag out to scrim, release -> stays open.
        let center = cx.update(|window, _| {
            let vp = window.viewport_size();
            point(vp.width / 2.0, vp.height / 2.0)
        });
        cx.simulate_mouse_down(center, MouseButton::Left, Default::default());
        cx.simulate_mouse_up(
            point(px(12.0), px(12.0)),
            MouseButton::Left,
            Default::default(),
        );
        assert!(view.read_with(cx, |v, cx| v.modal.read(cx).is_open()));
        assert!(actions.borrow().is_empty());

        // Press and release on scrim -> cancels and restores focus.
        cx.simulate_click(point(px(12.0), px(12.0)), Default::default());
        assert!(!view.read_with(cx, |v, cx| v.modal.read(cx).is_open()));
        assert!(matches!(
            actions.borrow().as_slice(),
            [Action::CancelDialog]
        ));
        cx.update(|window, cx| {
            assert!(view.read(cx).outside_focus.is_focused(window));
        });

        // Reopen and press Escape -> cancels and restores focus.
        actions.borrow_mut().clear();
        cx.update(|window, cx| {
            let (modal, outside) = (
                view.read(cx).modal.clone(),
                view.read(cx).outside_focus.clone(),
            );
            modal.update(cx, |m, cx| {
                m.open(0, Some(outside), window, cx);
            });
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("escape");
        assert!(!view.read_with(cx, |v, cx| v.modal.read(cx).is_open()));
        assert!(matches!(
            actions.borrow().as_slice(),
            [Action::CancelDialog]
        ));
        cx.update(|window, cx| {
            assert!(view.read(cx).outside_focus.is_focused(window));
        });
    }
}
