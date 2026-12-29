// What a feed holds for the polls in it, beside what the model says: the field that adds an option with
// its caret, and where the open list of voters hangs. The cards are drawn by `poll_card.rs`.
//
// The field changes the height of its row, which is measured again when it opens, closes or says what is
// wrong. Its row stays laid out while the keyboard is in it.

use std::rc::Rc;

use gpui::{
    AnyElement, Context, Entity, FocusHandle, Focusable as _, Pixels, ScrollHandle, Subscription,
    Window, prelude::*, px,
};
use pylon_chat_api::{AnswerId, MessageId};
use pylon_client_state::{Action, chat::rows::RowId, polls::PollAction};
use pylon_ui::{theme, widgets::TextInput};

use super::{ChatFeedView, ComposerWanted, place::Keeper};
use crate::views::{
    parts::BoundsSlot,
    poll_card::{Field, Held, Voter, VotersList, render_voters},
};

/// Nearer than this to its end the list of voters asks for more.
const MORE_WITHIN: f32 = 40.0;

#[derive(Default)]
pub(super) struct Cards {
    /// What the list of messages is wide.
    pub(super) width: Pixels,
    field: Option<AddField>,
    /// The card with the field in the last frame, and what was wrong with what is in it.
    drawn: Option<(MessageId, Option<String>)>,
    /// The card whose "Add an option" got the keyboard back from the field.
    again: Option<(MessageId, FocusHandle)>,
    voters: Option<Listed>,
}

struct AddField {
    message: MessageId,
    parts: Field,
    _heard: [Subscription; 2],
}

struct Listed {
    message: MessageId,
    answer: AnswerId,
    /// The button it hangs on.
    at: BoundsSlot,
    /// Where that was when the list opened: it goes when the messages move under it.
    top: Option<Pixels>,
    focus: FocusHandle,
    back_to: Option<FocusHandle>,
    scroll: ScrollHandle,
    /// How many people the last frame drew.
    drawn: usize,
}

impl ChatFeedView {
    fn tell_poll(&self, action: PollAction, cx: &mut gpui::App) {
        self.app.act(Action::Poll(action), cx);
    }

    /// Brings the field and the list to the model, before the rows are laid out.
    pub(super) fn take_polls(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.take_add_field(window, cx);
        self.take_voters(window, cx);
    }

    // ── The field that adds an option ──────────────────────────────────────

    fn take_add_field(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let adding = self.app.read_model(cx, |m| {
            let add = m.polls.add_option.as_ref();
            add.filter(|add| add.pane == self.pane && add.channel == self.channel)
                .cloned()
        });
        let now = adding
            .as_ref()
            .map(|add| (add.message.clone(), add.error.clone()));
        if now != self.cards.drawn {
            let before = std::mem::replace(&mut self.cards.drawn, now.clone());
            for (message, _) in before.into_iter().chain(now) {
                if let Some(index) = self.place.index_of(&RowId::Message(message)) {
                    self.place.remeasure(index);
                }
            }
        }
        let of = adding.as_ref().map(|add| &add.message);
        if self.cards.field.as_ref().map(|field| &field.message) != of
            && let Some(before) = self.cards.field.take()
        {
            self.place.keep_laid_out(Keeper::Field, None);
            if before.has_keyboard(window, cx) {
                self.give_keyboard_back(before.message, window, cx);
            }
        }
        let Some(add) = adding else {
            return;
        };
        match &self.cards.field {
            None => {
                let field = self.open_field(add.message.clone(), &add.text, window, cx);
                let focus = field.parts.input.focus_handle(cx);
                let row = RowId::Message(add.message);
                self.place
                    .keep_laid_out(Keeper::Field, Some((row, focus.clone())));
                window.focus(&focus, cx);
                self.cards.field = Some(field);
            }
            Some(field) => field.parts.input.update(cx, |input, cx| {
                // It takes nothing while the option is on its way.
                if input.text() != add.text {
                    input.set_text(add.text, cx);
                }
            }),
        }
    }

    fn open_field(
        &mut self,
        message: MessageId,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AddField {
        let (typed, entered) = (self.app.clone(), self.app.clone());
        let input: Entity<TextInput> = cx.new(|cx| {
            let mut input = TextInput::new(cx)
                .placeholder("Add an option")
                .embedded(true)
                .text_size(theme::TEXT_BASE)
                .on_change(move |text, _, cx| {
                    let edit = PollAction::EditAddOption(text.to_owned());
                    typed.act(Action::Poll(edit), cx);
                })
                .on_submit(move |_, _, cx| entered.act(Action::Poll(PollAction::AddOption), cx));
            input.set_text(text, cx);
            input
        });
        let emoji = cx.focus_handle().tab_stop(true);
        let left = |feed: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
            // Looked at once the keyboard is where it goes.
            cx.defer_in(window, Self::leave_field);
            let _ = feed;
        };
        let heard = [
            cx.on_blur(&input.focus_handle(cx), window, left),
            cx.on_blur(&emoji, window, left),
        ];
        AddField {
            message,
            parts: Field {
                input,
                emoji,
                emoji_at: BoundsSlot::default(),
            },
            _heard: heard,
        }
    }

    /// The keyboard left the field: with nothing in it the field folds back into its button.
    fn leave_field(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let there = (self.cards.field.as_ref()).is_none_or(|field| field.has_keyboard(window, cx));
        if there {
            return;
        }
        let empty = self.app.read_model(cx, |m| {
            let add = m.polls.add_option.as_ref();
            m.polls.picking.is_none()
                && add.is_some_and(|add| add.text.trim().is_empty() && add.emoji.is_none())
        });
        if empty {
            self.tell_poll(PollAction::CancelAddOption, cx);
        }
    }

    /// The field closed with the keyboard in it. The button in its place gets it, ready for another.
    fn give_keyboard_back(
        &mut self,
        message: MessageId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let offered = self
            .app
            .read_model(cx, |m| m.can_add_poll_option(&self.channel, &message));
        if offered {
            let focus = cx.focus_handle().tab_stop(true);
            window.focus(&focus, cx);
            self.cards.again = Some((message, focus));
        } else {
            cx.emit(ComposerWanted);
        }
    }

    // ── Who voted ──────────────────────────────────────────────────────────

    /// The button at `at` was pressed: opens the list of who voted for an option, or closes it.
    pub(crate) fn show_voters(
        &mut self,
        message: MessageId,
        answer: AnswerId,
        at: BoundsSlot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let open = self.cards.voters.as_ref();
        if !open.is_some_and(|open| open.message == message && open.answer == answer) {
            self.list_voters(message.clone(), answer.clone(), at, window, cx);
        }
        let show = PollAction::ShowVoters {
            pane: self.pane,
            channel: self.channel.clone(),
            message,
            answer,
        };
        self.tell_poll(show, cx);
        cx.notify();
    }

    fn list_voters(
        &mut self,
        message: MessageId,
        answer: AnswerId,
        at: BoundsSlot,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        self.cards.voters = Some(Listed {
            message,
            answer,
            at,
            top: None,
            focus: cx.focus_handle(),
            back_to: window.focused(cx),
            scroll: ScrollHandle::new(),
            drawn: 0,
        });
    }

    fn take_voters(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let wanted = self.app.read_model(cx, |m| {
            let open = m.polls.voters.as_ref();
            open.filter(|open| open.pane == self.pane && open.channel == self.channel)
                .map(|open| (open.message.clone(), open.answer.clone()))
        });
        let shown = self.cards.voters.as_ref();
        let shown = shown.map(|list| (list.message.clone(), list.answer.clone()));
        if shown != wanted {
            if let Some(gone) = self.cards.voters.take()
                && gone.focus.contains_focused(window, cx)
                && let Some(back_to) = gone.back_to
            {
                window.focus(&back_to, cx);
            }
            if let Some((message, answer)) = wanted {
                self.list_voters(message, answer, BoundsSlot::default(), window, cx);
            }
        }
        if let Some(list) = &self.cards.voters
            && !list.focus.contains_focused(window, cx)
        {
            window.focus(&list.focus, cx);
        }
    }

    /// The messages are laid out: the list closes if its button is no longer where it was.
    pub(super) fn follow_voters(&mut self, cx: &mut Context<Self>) {
        let Some(list) = &mut self.cards.voters else {
            return;
        };
        let at = list.at.get();
        if at.size.width <= px(0.0) {
            return;
        }
        let top = *list.top.get_or_insert(at.top());
        if (at.top() - top).abs() > px(1.0) {
            let app = self.app.clone();
            cx.defer(move |cx| app.act(Action::Poll(PollAction::HideVoters), cx));
        }
    }

    /// The list of who voted, once it is known where its button is.
    pub(super) fn render_voters(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let list = self.cards.voters.as_mut()?;
        let at = list.at.get();
        if at.size.width <= px(0.0) {
            // Opened by something else than its button, which notes its place in this frame.
            window.request_animation_frame();
            return None;
        }
        let app = &self.app;
        let (mut drawn, wants_more) = app.read_model(cx, |m| {
            let open = m.polls.voters.as_ref()?;
            let window = m.chat.messages.window(&self.channel);
            let poll = window.message(&list.message)?.poll.as_ref()?;
            let option = poll.answers.iter().find(|a| a.id == list.answer)?;
            let title = match &option.emoji {
                Some(emoji) => format!("{emoji} {}", option.text),
                None => option.text.clone(),
            };
            let people = open.ids.iter().map(|id| Voter {
                name: m.name_of(id).to_owned(),
                picture: None,
                is_us: m.self_id() == Some(id),
            });
            let drawn = VotersList {
                title,
                count: option.count,
                people: people.collect(),
                loading: open.loading,
                failed: open.failed,
                focus: list.focus.clone(),
                scroll: list.scroll.clone(),
            };
            Some((drawn, !open.loading && !open.failed && !open.done))
        })?;
        let ids = app.read_model(cx, |m| {
            let open = m.polls.voters.as_ref();
            open.map_or_else(Vec::new, |open| open.ids.clone())
        });
        for (person, id) in drawn.people.iter_mut().zip(&ids) {
            person.picture = app.avatar_for_client(id, cx);
        }
        // How far it scrolls is known of those the last frame drew.
        let known = list.drawn == ids.len() && !ids.is_empty();
        list.drawn = ids.len();
        let left = list.scroll.max_offset().y + list.scroll.offset().y;
        if known && wants_more && left < px(MORE_WITHIN) {
            let app = app.clone();
            cx.defer(move |cx| app.act(Action::Poll(PollAction::MoreVoters), cx));
        }
        Some(render_voters(app, drawn, at, window))
    }

    /// What the card of this message is drawn with. `beside`: what stands before the messages takes
    /// this much of the row.
    pub(super) fn held_for_card(&self, message: &MessageId, beside: f32) -> Held {
        let cards = &self.cards;
        let field = cards.field.as_ref().filter(|f| &f.message == message);
        let again = cards.again.as_ref().filter(|(of, _)| of == message);
        let listed = cards.voters.as_ref().filter(|l| &l.message == message);
        Held {
            pane: self.pane,
            room: f32::from(cards.width) - beside,
            field: field.map(|field| field.parts.clone()),
            again: again.map(|(_, focus)| focus.clone()),
            listed: listed.map(|list| (list.answer.clone(), Rc::clone(&list.at))),
        }
    }
}

impl AddField {
    fn has_keyboard(&self, window: &Window, cx: &gpui::App) -> bool {
        let input = self.parts.input.focus_handle(cx);
        input.is_focused(window) || self.parts.emoji.is_focused(window)
    }
}
