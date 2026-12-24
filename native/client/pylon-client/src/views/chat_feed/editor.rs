// The editor in the place of a message's text while we change it.
//
// There while `m.chat.composer.editing(channel)` names a message, which the message's menu and the up
// arrow in an empty composer bring about. It starts with the text as it was sent and the caret at its
// end. After an edit that failed it is there again by itself, with the text that was to be saved, and
// the keyboard stays where it is. Enter saves (`ChatAction::SaveEdit`), Escape gives up
// (`ChatAction::CancelEdit`); the model says whether a text can be saved, and the editor stays while it
// cannot. What is typed is told to the model with every change: this view goes when another tab comes
// to the front, and the next one's editor starts with that.
//
// The chat may be in both panes. Each has an editor with a text of its own then, and the keyboard is
// in that of the pane last clicked.

use std::rc::Rc;

use gpui::{
    AnyElement, Context, CursorStyle, Entity, Focusable as _, MouseButton, Subscription, Window,
    div, prelude::*, px,
};
use pylon_chat_api::MessageId;
use pylon_client_state::{ChatAction, chat::rows::RowId};
use pylon_ui::{
    theme,
    widgets::multi_line_input::{MultiLineInput, MultiLineInputEvent},
};

use super::{ChatFeedView, ComposerWanted, place::Keeper};
use crate::views::{
    composer::mention_popup::{MentionPopup, PopupSide},
    parts::{BoundsSlot, measure},
};

pub(super) struct Editing {
    pub message: MessageId,
    pub editor: Entity<MultiLineInput>,
    mentions: Entity<MentionPopup>,
    /// The box with the text, which the list of people stands under.
    frame: BoundsSlot,
    /// The same with the line under it: what is to be in sight.
    whole: BoundsSlot,
    _heard: Subscription,
}

impl ChatFeedView {
    /// Brings the editor to the model, before the rows are laid out.
    pub(super) fn take_editing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (wanted, leads) = self.app.read_model(cx, |m| {
            let wanted = m.chat.composer.editing(&self.channel).map(|id| {
                let held = m.chat.messages.window(&self.channel).message(id);
                let typed = m.chat.composer.typed_edit(&self.channel);
                let kept = typed.or_else(|| m.chat.composer.failed_edit(id));
                let text = held.map(|held| kept.unwrap_or(&held.content).to_owned());
                (id.clone(), text)
            });
            let asked_for = !m.chat.composer.editor_reopened(&self.channel);
            (wanted, asked_for && self.leads(m))
        });
        let wanted_id = wanted.as_ref().map(|(id, _)| id);
        if self.editing.as_ref().map(|editing| &editing.message) == wanted_id {
            return;
        }
        if let Some(before) = self.editing.take() {
            self.place.keep_laid_out(Keeper::Editor, None);
            let had_keyboard = before.editor.focus_handle(cx).is_focused(window);
            if had_keyboard && wanted.is_none() {
                cx.emit(ComposerWanted);
            }
        }
        let Some((message, Some(text))) = wanted else {
            return;
        };
        let editor = cx.new(|cx| MultiLineInput::new(window, cx).with_wire(&text));
        let heard = cx.subscribe(&editor, |this, _, event, cx| this.on_editor(event, cx));
        let (frame, whole) = (BoundsSlot::default(), BoundsSlot::default());
        let mentions = {
            let (app, editor, around) = (self.app.clone(), editor.clone(), Rc::clone(&frame));
            cx.new(|cx| MentionPopup::new(app, editor, PopupSide::Below, around, window, cx))
        };
        let row = RowId::Message(message.clone());
        self.place
            .keep_laid_out(Keeper::Editor, Some((row.clone(), editor.focus_handle(cx))));
        self.place.reveal(row, Rc::clone(&whole));
        if leads {
            editor.update(cx, |editor, cx| editor.focus(window, cx));
        }
        self.editing = Some(Editing {
            message,
            editor,
            mentions,
            frame,
            whole,
            _heard: heard,
        });
    }

    fn on_editor(&mut self, event: &MultiLineInputEvent, cx: &mut Context<Self>) {
        match event {
            MultiLineInputEvent::Submit => self.save_edit(cx),
            MultiLineInputEvent::Escape => self.cancel_edit(cx),
            MultiLineInputEvent::Changed => {
                // What is typed stays in sight as the box grows.
                if let Some(editing) = &self.editing {
                    let row = RowId::Message(editing.message.clone());
                    self.place.reveal(row, Rc::clone(&editing.whole));
                    let text = editing.editor.read(cx).wire();
                    let channel = self.channel.clone();
                    self.tell(ChatAction::EditTyped { channel, text }, cx);
                }
                cx.notify();
            }
            // A message that is changed takes no files.
            _ => {}
        }
    }

    fn save_edit(&mut self, cx: &mut Context<Self>) {
        if let Some(editing) = &self.editing {
            let text = editing.editor.read(cx).wire();
            let channel = self.channel.clone();
            self.tell(ChatAction::SaveEdit { channel, text }, cx);
        }
    }

    fn cancel_edit(&self, cx: &mut Context<Self>) {
        self.tell(ChatAction::CancelEdit(self.channel.clone()), cx);
    }

    /// The editor, if it is this message that is being changed.
    pub(super) fn render_editor(
        &self,
        message: &MessageId,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let editing = self.editing.as_ref().filter(|e| &e.message == message)?;
        let blank = editing.editor.read(cx).is_blank();
        let focus = editing.editor.focus_handle(cx);
        let word = |id: &'static str| {
            div()
                .id(id)
                .debug_selector(move || id.to_string())
                .flex_none()
                .text_color(theme::primary())
                .cursor(CursorStyle::PointingHand)
                .hover(|s| s.underline())
                // Or the keyboard leaves the editor before the click is one.
                .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
        };
        let save = if blank {
            div()
                .debug_selector(|| "edit-save-off".to_string())
                .child("save")
                .into_any_element()
        } else {
            word("edit-save")
                .child("save")
                .on_click(cx.listener(|this, _, _, cx| this.save_edit(cx)))
                .into_any_element()
        };
        let hint = div()
            .mt(px(3.0))
            .flex()
            .flex_wrap()
            .text_size(px(theme::TEXT_XS))
            .line_height(px(17.0))
            .text_color(theme::text_muted())
            .child("escape to\u{a0}")
            .child(
                word("edit-cancel")
                    .child("cancel")
                    .on_click(cx.listener(|this, _, _, cx| this.cancel_edit(cx))),
            )
            .child("\u{a0}•\u{a0}enter to\u{a0}")
            .child(save);
        let text = div()
            .id("edit-box")
            .debug_selector(|| "edit-box".to_string())
            .relative()
            .w_full()
            .min_w_0()
            .px(px(10.0))
            .py(px(8.0))
            .rounded(px(theme::RADIUS_MD))
            .border_1()
            .border_color(theme::primary())
            .bg(theme::well())
            .text_size(px(theme::TEXT_MD))
            .text_color(theme::text())
            .cursor(CursorStyle::IBeam)
            // The room around the text belongs to it.
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                window.prevent_default();
                window.focus(&focus, cx);
            })
            .child(measure(&editing.frame))
            .child(editing.editor.clone());
        Some(
            div()
                .debug_selector(|| "message-editor".to_string())
                .relative()
                .w_full()
                .min_w_0()
                .mt(px(4.0))
                .child(measure(&editing.whole))
                .child(text)
                .child(hint)
                .into_any_element(),
        )
    }

    /// The people an `@` in the editor may mean. Not while the editor is out of sight.
    pub(super) fn render_mentions(&self) -> Option<Entity<MentionPopup>> {
        let editing = self.editing.as_ref()?;
        let row = RowId::Message(editing.message.clone());
        let shown = self.place.is_on_screen(&row);
        shown.then(|| editing.mentions.clone())
    }
}
