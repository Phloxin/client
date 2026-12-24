// The two dialogs about a channel: "Add Channel", and the question before one is deleted. Mounted over
// the panes.
//
// Reads `m.admin.channel_dialog` and `m.delete_channel_text()`, whose words follow who comes and goes
// while the question is open. Sends `AdminAction::{CreateChannel, DeleteChannel, CloseDialog}`.

use gpui::{
    AnyElement, Context, Entity, FocusHandle, FontWeight, SharedString, Window, div, prelude::*, px,
};
use pylon_client_state::{
    Action, Changed,
    admin::{AdminAction, ChannelDialog},
};
use pylon_ui::{
    Icon, emoji_text, theme,
    widgets::{Button, ButtonSize, ButtonVariant, Modal, TextInput},
};

use crate::views::{connection::ViewApp, profile::named, roles_popup::close_cross};

struct Fields {
    name: Entity<TextInput>,
    limit: Entity<TextInput>,
}

struct Open {
    modal: Entity<Modal>,
    /// Not in the question.
    fields: Option<Fields>,
}

pub(crate) struct ChannelDialogView {
    app: ViewApp,
    open: Option<Open>,
    back_to: Option<FocusHandle>,
}

impl ChannelDialogView {
    pub(crate) fn new(app: ViewApp, cx: &mut Context<Self>) -> Self {
        app.subscribe(cx, |this, changed, cx| {
            if changed.intersects(Changed::OVERLAY)
                || this.open.is_some() && changed.intersects(Changed::ADMIN | Changed::SIDEBAR)
            {
                cx.notify();
            }
        })
        .detach();
        Self {
            app,
            open: None,
            back_to: None,
        }
    }

    fn follow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let wanted = self.app.read_model(cx, |m| {
            let dialog = m.admin.channel_dialog.as_ref()?;
            Some(matches!(dialog, ChannelDialog::Add { .. }))
        });
        let shown = self.open.as_ref().map(|open| open.fields.is_some());
        if wanted == shown {
            return;
        }
        if let Some(open) = self.open.take() {
            open.modal
                .update(cx, |modal, cx| modal.close(false, window, cx));
        }
        match wanted {
            Some(adds) => {
                self.back_to = self.back_to.take().or_else(|| window.focused(cx));
                self.show(adds, window, cx);
            }
            None => {
                if let Some(focus) = self.back_to.take() {
                    window.focus(&focus, cx);
                }
            }
        }
    }

    fn field(placeholder: &'static str, cx: &mut Context<Self>) -> Entity<TextInput> {
        let submitted = cx.weak_entity();
        cx.new(|cx| {
            TextInput::new(cx)
                .placeholder(placeholder)
                .on_submit(move |_, window, cx| {
                    let submitted = submitted.clone();
                    // The field is in the middle of its own key.
                    window.defer(cx, move |_, cx| {
                        let _ = submitted.update(cx, |this, cx| this.confirm(cx));
                    });
                })
        })
    }

    fn show(&mut self, adds: bool, window: &mut Window, cx: &mut Context<Self>) {
        let fields = adds.then(|| {
            let limit = Self::field("0", cx);
            limit.update(cx, |limit, cx| limit.set_text("0", cx));
            Fields {
                name: Self::field("New Channel", cx),
                limit,
            }
        });
        let (cancel, confirm) = (cx.focus_handle(), cx.focus_handle());
        let mut ring = Vec::new();
        if let Some(fields) = &fields {
            ring.push(fields.name.read(cx).focus_handle.clone());
            ring.push(fields.limit.read(cx).focus_handle.clone());
        }
        ring.extend([cancel.clone(), confirm.clone()]);
        let title = if adds {
            SharedString::from("Add Channel")
        } else {
            self.app
                .read_model(cx, |m| m.delete_channel_text())
                .map_or_else(SharedString::default, |text| text.title.into())
        };
        let (body, confirmed) = (cx.weak_entity(), cx.weak_entity());
        let (cancelled, dropped) = (self.app.clone(), self.app.clone());
        let modal = cx.new(|cx| {
            Modal::new(title, cx)
                .width(px(theme::DIALOG_WIDTH))
                .focus_ring(ring)
                .body(move |_, cx| {
                    body.update(cx, |this, cx| this.render_body(cx))
                        .unwrap_or_else(|_| div().into_any_element())
                })
                .footer(move |_, _| {
                    let (cancelled, confirmed) = (cancelled.clone(), confirmed.clone());
                    let (label, variant) = if adds {
                        ("Create", ButtonVariant::Primary)
                    } else {
                        ("Delete Channel", ButtonVariant::Danger)
                    };
                    div()
                        .flex()
                        .gap(px(theme::SPACE_2))
                        .child(named(
                            "channel-dialog-cancel",
                            Button::new("channel-dialog-cancel-button", "Cancel")
                                .variant(ButtonVariant::Secondary)
                                .size(ButtonSize::Md)
                                .focus_handle(cancel.clone())
                                .on_click(move |_, cx| {
                                    cancelled.act(Action::Admin(AdminAction::CloseDialog), cx);
                                }),
                        ))
                        .child(named(
                            "channel-dialog-confirm",
                            Button::new("channel-dialog-confirm-button", label)
                                .variant(variant)
                                .active(!adds)
                                .size(ButtonSize::Md)
                                .focus_handle(confirm.clone())
                                .on_click(move |_, cx| {
                                    let _ = confirmed.update(cx, |this, cx| this.confirm(cx));
                                }),
                        ))
                        .into_any_element()
                })
                .on_cancel(move |_, cx| {
                    dropped.act(Action::Admin(AdminAction::CloseDialog), cx);
                })
        });
        // The first field, or "Cancel".
        modal.update(cx, |modal, cx| modal.open(0, None, window, cx));
        self.open = Some(Open { modal, fields });
    }

    fn confirm(&mut self, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        let action = match &open.fields {
            Some(fields) => AdminAction::CreateChannel {
                name: fields.name.read(cx).text().to_owned(),
                user_limit: fields.limit.read(cx).text().to_owned(),
            },
            None => AdminAction::DeleteChannel,
        };
        self.app.act(Action::Admin(action), cx);
    }

    fn render_body(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let Some(open) = &self.open else {
            return div().into_any_element();
        };
        let Some(fields) = &open.fields else {
            return self.render_question(cx);
        };
        let error = self.app.read_model(cx, |m| match &m.admin.channel_dialog {
            Some(ChannelDialog::Add { error, .. }) => error.clone(),
            _ => None,
        });
        let labelled = |label: &'static str, name: &'static str, field: &Entity<TextInput>| {
            div()
                .flex()
                .flex_col()
                .gap(px(5.0))
                .child(
                    div()
                        .text_size(px(theme::TEXT_XS))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::text_3())
                        .child(label.to_ascii_uppercase()),
                )
                .child(named(name, field.clone()))
        };
        div()
            .debug_selector(|| "add-channel".to_owned())
            .relative()
            .flex()
            .flex_col()
            .gap(px(theme::SPACE_3))
            .child(close_cross(&self.app, AdminAction::CloseDialog))
            .child(labelled("Name", "add-channel-name", &fields.name))
            .child(labelled(
                "User limit (0 = unlimited)",
                "add-channel-limit",
                &fields.limit,
            ))
            .children(error.map(|error| {
                div()
                    .debug_selector(|| "add-channel-error".to_owned())
                    .text_size(px(theme::TEXT_SM))
                    .text_color(theme::danger())
                    .child(error)
            }))
            .into_any_element()
    }

    fn render_question(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(text) = self.app.read_model(cx, |m| m.delete_channel_text()) else {
            return div().into_any_element();
        };
        let line_height = theme::line_height_for(theme::TEXT_MD, 1.5);
        div()
            .debug_selector(|| "delete-channel".to_owned())
            .flex()
            .flex_col()
            .gap(px(theme::SPACE_2))
            .text_size(px(theme::TEXT_MD))
            .line_height(line_height)
            .text_color(theme::text_2())
            .child(text.body)
            .children(text.presence.map(|presence| {
                div()
                    .debug_selector(|| "delete-channel-presence".to_owned())
                    .flex()
                    .items_start()
                    .gap(px(theme::SPACE_2))
                    .text_color(theme::text())
                    .child(
                        // Level with the first line.
                        div()
                            .flex_none()
                            .h(line_height)
                            .flex()
                            .items_center()
                            .child(Icon::AlertTriangle.render(px(16.0), theme::warning())),
                    )
                    .child(div().flex_1().min_w_0().child(emoji_text(presence)))
            }))
            .into_any_element()
    }
}

impl Render for ChannelDialogView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.follow(window, cx);
        // A channel that is renamed meanwhile is asked about by its new name.
        let title = self
            .app
            .read_model(cx, |m| m.delete_channel_text())
            .map(|text| SharedString::from(text.title));
        if let (Some(title), Some(open)) = (title, &self.open) {
            open.modal.update(cx, |modal, _| modal.title = title);
        }
        // The dialog covers what it is laid out in, which must be the whole window.
        div()
            .absolute()
            .inset_0()
            .children(self.open.as_ref().map(|open| open.modal.clone()))
    }
}
