//! Polls: what is voted, made and closed.
//!
//! What is known of each poll is held here, and its message in the chat gets a copy as the card
//! shows it, so that whatever reads messages has the newest of it.

mod dialog;
pub mod draft;
pub(crate) mod model;
mod sending;
pub mod text;
pub mod time;

#[cfg(test)]
mod tests;

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use pylon_chat_api::{
    AnswerId, ChannelId, ChatCommand, ChatEvent, ClientId, Message, MessageId, MessageKind, Poll,
    PollAnswer, PollAsk, RequestError,
};

use crate::action::OpenMenu;
use crate::call::{ConfirmAction, ConfirmDialog};
use crate::chat::layout::PaneId;
use crate::chat_events::{code_of, status_of};
use crate::{Changed, ClientModel};

pub use dialog::{PollDialog, PollEdit, WaitingPoll};
pub use draft::{
    DurationChoice, FormErrors, FormOption, PollField, PollForm, PollLimits, duration_choices,
};
pub use time::TimeLeft;

use draft::{add_option_error_text, new_option_error, single_line};
use model::{PollState, can_add_option, is_poll_closed};
use sending::SentPoll;
use text::{
    CLOSE_POLL_PROMPT, CLOSED_MEANWHILE, OPTION_GONE, poll_action_error_text, remove_option_prompt,
};
use time::{next_change_ms, time_left};

/// How many voters come at once; fewer are the last.
const VOTERS_PAGE: usize = 50;
/// Past this many polls those are forgotten whose message no chat holds.
const POLLS_KEPT: usize = 512;

/// What the views ask of a poll.
#[derive(Debug, Clone)]
pub enum PollAction {
    // The dialog and the poll that waits in a composer.
    /// "Poll" or "Edit poll": the dialog, with the poll that waits in this chat if there is one.
    Open(ChannelId),
    Edit(PollEdit),
    /// "Add poll" or "Save": the poll waits in the composer. With a mistake the dialog stays and
    /// shows it.
    Save,
    /// Drops what the dialog holds. A poll that waits stays as it was.
    Cancel,
    /// Drops the poll that waits in a chat's composer.
    Remove(ChannelId),
    /// Opens the emoji picker for an option.
    PickEmoji(EmojiFor),
    /// Picked there. `None` takes the emoji away.
    ChooseEmoji(Option<String>),

    // The card.
    Vote {
        channel: ChannelId,
        message: MessageId,
        answer: AnswerId,
    },
    Unvote {
        channel: ChannelId,
        message: MessageId,
        answer: AnswerId,
    },
    /// "Add an option": its field opens in the card, and any other one closes.
    OpenAddOption {
        pane: PaneId,
        channel: ChannelId,
        message: MessageId,
    },
    /// The text of that field.
    EditAddOption(String),
    /// Enter in it: adds the option, which votes for it too.
    AddOption,
    CancelAddOption,
    AskRemoveOption {
        channel: ChannelId,
        message: MessageId,
        answer: AnswerId,
    },
    AskClose {
        channel: ChannelId,
        message: MessageId,
    },
    /// Who voted for an option; once more closes the list.
    ShowVoters {
        pane: PaneId,
        channel: ChannelId,
        message: MessageId,
        answer: AnswerId,
    },
    /// The list is near its end, or "Try again".
    MoreVoters,
    HideVoters,
}

/// Which option the emoji picker is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmojiFor {
    /// A row of the dialog, by its key.
    Row(u64),
    /// The option being added from a card.
    Added,
}

/// Whether polls can be made in a chat.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PollAccess {
    Allowed,
    /// We lack the right.
    Forbidden,
    /// The server has no polls, or we are not connected: nothing of polls is offered.
    Unsupported,
}

/// The field that adds an option, in one card of one pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddOption {
    pub pane: PaneId,
    pub channel: ChannelId,
    pub message: MessageId,
    pub text: String,
    pub emoji: Option<String>,
    pub error: Option<String>,
    /// It is on its way: the field takes nothing until the answer.
    pub sending: bool,
}

/// Who voted for an option, as far as asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Voters {
    pub pane: PaneId,
    pub channel: ChannelId,
    pub message: MessageId,
    pub answer: AnswerId,
    pub ids: Vec<ClientId>,
    pub loading: bool,
    /// The last page did not come.
    pub failed: bool,
    /// Everybody is listed.
    pub done: bool,
    request: u64,
}

#[derive(Debug, Clone)]
struct Held {
    channel: ChannelId,
    state: PollState,
    /// What we will have voted for once the server took the vote on its way.
    wish: Option<Vec<AnswerId>>,
}

/// Everything about polls that is not in the messages.
#[derive(Debug, Clone, Default)]
pub struct Polls {
    pub dialog: Option<PollDialog>,
    pub add_option: Option<AddOption>,
    pub voters: Option<Voters>,
    /// What the emoji picker is open for.
    pub picking: Option<EmojiFor>,
    waiting: BTreeMap<ChannelId, WaitingPoll>,
    last_waiting: u64,
    held: BTreeMap<MessageId, Held>,
    /// Asked of a poll and not answered yet.
    asked: BTreeMap<u64, PollAsk>,
    sent: Vec<SentPoll>,
    /// The poll of ours that arrived last: its channel and time, which the text sent with it shares.
    own_arrived: Option<(ChannelId, u64)>,
    /// The countdowns as last told.
    told: BTreeMap<MessageId, TimeLeft>,
}

impl Polls {
    /// The poll that waits in a chat's composer.
    pub fn waiting(&self, channel: &ChannelId) -> Option<&WaitingPoll> {
        self.waiting.get(channel)
    }

    /// Whether a vote of ours is on its way: until the answer no other is taken.
    pub fn is_voting(&self, message: &MessageId) -> bool {
        self.held
            .get(message)
            .is_some_and(|held| held.wish.is_some())
    }

    /// Folds a message's poll into what is held of it, and gives the message the outcome.
    fn take_message(&mut self, message: &mut Message, server_now_ms: u64) {
        if message.kind != MessageKind::Interactable {
            return;
        }
        if message.other_interactable {
            // Everything that reads messages is to take it for the unknown kind it is.
            message.kind = MessageKind::Unknown;
            message.label = None;
            return;
        }
        if let Some(poll) = message.poll.take() {
            let poll = Arc::unwrap_or_clone(poll);
            self.take_poll(message.channel_id.clone(), &message.id, poll);
        }
        if let Some(held) = self.held.get_mut(&message.id) {
            held.close_if_over(server_now_ms);
            held.give_to(message);
        }
    }

    /// Folds news of a poll into what is held of it.
    fn take_poll(&mut self, channel: ChannelId, message: &MessageId, poll: Poll) -> &mut Held {
        match self.held.entry(message.clone()) {
            Entry::Occupied(held) => {
                let held = held.into_mut();
                held.state.merge(poll);
                held
            }
            Entry::Vacant(place) => place.insert(Held {
                channel,
                state: PollState::new(poll),
                wish: None,
            }),
        }
    }

    fn message_gone(&mut self, message: &MessageId) {
        self.held.remove(message);
        self.told.remove(message);
        self.voters.take_if(|voters| &voters.message == message);
        self.add_option.take_if(|add| &add.message == message);
    }
}

impl Held {
    /// `false`: it goes on, or was closed already.
    fn close_if_over(&mut self, server_now_ms: u64) -> bool {
        is_poll_closed(self.state.poll(), server_now_ms) && self.state.close(server_now_ms)
    }

    fn give_to(&self, message: &mut Message) {
        let mut shown = self.state.shown();
        if self.wish.is_some() {
            shown.mine.clone_from(&self.wish);
        }
        message.label = Some(shown.question.clone());
        message.poll = Some(Arc::new(shown));
    }
}

impl ClientModel {
    pub(crate) fn act_on_poll(&mut self, action: PollAction, now: Instant) {
        match action {
            PollAction::Open(channel) => self.open_poll_dialog(channel, now),
            PollAction::Edit(edit) => self.edit_poll(edit),
            PollAction::Save => self.save_poll(),
            PollAction::Cancel => self.close_poll_dialog(),
            PollAction::Remove(channel) => {
                let waits = self.polls.waiting(&channel);
                if waits.is_some_and(|poll| !poll.is_sending()) {
                    self.polls.waiting.remove(&channel);
                    self.chat.mark(Changed::COMPOSER);
                }
            }
            PollAction::PickEmoji(option) => {
                let there = match option {
                    EmojiFor::Row(key) => {
                        let dialog = self.polls.dialog.as_ref();
                        dialog.is_some_and(|d| d.form.options.iter().any(|o| o.key == key))
                    }
                    EmojiFor::Added => self.polls.add_option.as_ref().is_some_and(|a| !a.sending),
                };
                if there {
                    self.polls.picking = Some(option);
                    self.ui.open_menu = Some(OpenMenu::PlusPollEmoji);
                    self.chat.mark(Changed::OVERLAY);
                }
            }
            PollAction::ChooseEmoji(emoji) => self.choose_poll_emoji(emoji),

            PollAction::Vote {
                channel,
                message,
                answer,
            } => self.vote(channel, message, answer, true, now),
            PollAction::Unvote {
                channel,
                message,
                answer,
            } => self.vote(channel, message, answer, false, now),
            PollAction::OpenAddOption {
                pane,
                channel,
                message,
            } => {
                let sending = self.polls.add_option.as_ref().is_some_and(|a| a.sending);
                if !sending && self.can_add_poll_option(&channel, &message) {
                    self.polls.add_option = Some(AddOption {
                        pane,
                        channel,
                        message,
                        text: String::new(),
                        emoji: None,
                        error: None,
                        sending: false,
                    });
                    self.chat.mark(Changed::CHAT_FEED);
                }
            }
            PollAction::EditAddOption(text) => {
                if let Some(add) = self.polls.add_option.as_mut().filter(|a| !a.sending) {
                    add.text = single_line(&text);
                    add.error = None;
                    self.chat.mark(Changed::CHAT_FEED);
                }
            }
            PollAction::AddOption => self.add_poll_option(),
            PollAction::CancelAddOption => {
                if self.polls.add_option.take_if(|add| !add.sending).is_some() {
                    self.chat.mark(Changed::CHAT_FEED);
                }
            }
            PollAction::AskRemoveOption {
                channel,
                message,
                answer,
            } => {
                let poll = self.open_poll(&channel, &message);
                let option = poll.and_then(|poll| {
                    let mut answers = poll.answers.iter();
                    answers.find(|a| a.id == answer && a.custom)
                });
                if let Some(option) = option
                    && self.can_manage_poll(&channel, &message)
                {
                    self.ui.confirm = Some(ConfirmDialog {
                        title: "Remove option".to_owned(),
                        body: remove_option_prompt(&option.text, option.count),
                        confirm_label: "Remove".to_owned(),
                        cancel_label: "Cancel".to_owned(),
                        action: ConfirmAction::RemovePollOption {
                            channel,
                            message,
                            answer,
                        },
                    });
                    self.chat.mark(Changed::OVERLAY);
                }
            }
            PollAction::AskClose { channel, message } => {
                if self.open_poll(&channel, &message).is_some()
                    && self.can_manage_poll(&channel, &message)
                {
                    self.ui.open_menu = None;
                    self.ui.confirm = Some(ConfirmDialog {
                        title: "Close poll".to_owned(),
                        body: CLOSE_POLL_PROMPT.to_owned(),
                        confirm_label: "Close Poll".to_owned(),
                        cancel_label: "Cancel".to_owned(),
                        action: ConfirmAction::ClosePoll { channel, message },
                    });
                    self.chat.mark(Changed::OVERLAY);
                }
            }
            PollAction::ShowVoters {
                pane,
                channel,
                message,
                answer,
            } => self.show_voters(pane, channel, message, answer),
            PollAction::MoreVoters => self.more_voters(),
            PollAction::HideVoters => drop(self.hide_voters()),
        }
    }

    // ── What the views read ────────────────────────────────────────────────

    fn poll_of(&self, channel: &ChannelId, message: &MessageId) -> Option<&Poll> {
        let window = self.chat.messages.window(channel);
        window.message(message)?.poll.as_deref()
    }

    /// The poll while it can be acted on: it is open and we are connected.
    fn open_poll(&self, channel: &ChannelId, message: &MessageId) -> Option<&Poll> {
        self.poll_of(channel, message)
            .filter(|poll| poll.closed_at_ms.is_none() && self.can_write_in(channel))
    }

    /// The countdown of an open poll. `None` for a closed one, which says "Final results".
    pub fn poll_time_left(
        &self,
        channel: &ChannelId,
        message: &MessageId,
        now: Instant,
    ) -> Option<TimeLeft> {
        let poll = self.poll_of(channel, message)?;
        let left = poll.expires_at_ms.saturating_sub(self.server_now(now));
        poll.closed_at_ms.is_none().then(|| time_left(left))
    }

    /// Whether its options can be voted for now.
    pub fn can_vote(&self, channel: &ChannelId, message: &MessageId) -> bool {
        self.open_poll(channel, message).is_some()
    }

    /// Whether we may close a poll early and take out options that were added: it is ours, or we
    /// moderate the channel.
    pub fn can_manage_poll(&self, channel: &ChannelId, message: &MessageId) -> bool {
        let messages = &self.chat.messages;
        let author = messages.window(channel).message(message);
        author.is_some_and(|row| Some(&row.author_id) == messages.me() || self.moderates(channel))
    }

    /// Whether the card offers "Add an option".
    pub fn can_add_poll_option(&self, channel: &ChannelId, message: &MessageId) -> bool {
        let limits = self.poll_limits();
        self.open_poll(channel, message)
            .zip(limits)
            .is_some_and(|(poll, limits)| can_add_option(poll, false, limits.max_answers))
    }

    /// The server's limits for polls. `None`: it has none, or we are not connected.
    pub fn poll_limits(&self) -> Option<PollLimits> {
        PollLimits::of(self.chat.limits.as_ref()?)
    }

    // ── The card ───────────────────────────────────────────────────────────

    fn ask_poll(&mut self, channel: ChannelId, message: MessageId, ask: PollAsk) -> Option<u64> {
        let req_id = self.chat.request();
        let sent = self.chat.send(ChatCommand::Poll {
            req_id,
            channel,
            message,
            ask: ask.clone(),
        });
        sent.then(|| {
            self.polls.asked.insert(req_id, ask);
            req_id
        })
    }

    fn vote(
        &mut self,
        channel: ChannelId,
        message: MessageId,
        answer: AnswerId,
        on: bool,
        now: Instant,
    ) {
        let Some(poll) = self.open_poll(&channel, &message) else {
            return;
        };
        let mut wish = poll.mine.clone().unwrap_or_default();
        let voted = wish.contains(&answer);
        let known = poll.answers.iter().any(|a| a.id == answer);
        if !known || voted == on || self.polls.is_voting(&message) {
            return;
        }
        if on && !poll.multi {
            wish.clear();
        }
        if on {
            wish.push(answer.clone());
        } else {
            wish.retain(|id| id != &answer);
        }
        let Some(held) = self.polls.held.get_mut(&message) else {
            return;
        };
        held.wish = Some(wish);
        let ask = if on {
            PollAsk::Vote(answer)
        } else {
            PollAsk::Unvote(answer)
        };
        self.ask_poll(channel, message.clone(), ask);
        self.show_poll(&message, now);
    }

    fn add_poll_option(&mut self) {
        let limits = self.poll_limits();
        let Some(add) = self.polls.add_option.clone().filter(|a| !a.sending) else {
            return;
        };
        let Some((poll, limits)) = self.open_poll(&add.channel, &add.message).zip(limits) else {
            return;
        };
        let error = new_option_error(&add.text, &poll.answers, &limits);
        let text = add.text.trim().to_owned();
        if error.is_none() && text.is_empty() {
            return;
        }
        let sending = error.is_none();
        if sending {
            let emoji = add.emoji;
            self.ask_poll(add.channel, add.message, PollAsk::Add { text, emoji });
        }
        if let Some(add) = &mut self.polls.add_option {
            add.error = error;
            add.sending = sending;
        }
        self.chat.mark(Changed::CHAT_FEED);
    }

    /// The question about it was answered with yes.
    pub(crate) fn close_poll(&mut self, channel: ChannelId, message: MessageId) {
        if self.open_poll(&channel, &message).is_some() {
            self.ask_poll(channel, message, PollAsk::Close);
        }
    }

    /// The question about it was answered with yes.
    pub(crate) fn remove_poll_option(
        &mut self,
        channel: ChannelId,
        message: MessageId,
        answer: AnswerId,
    ) {
        if self.open_poll(&channel, &message).is_some() {
            self.ask_poll(channel, message, PollAsk::Remove(answer));
        }
    }

    fn show_voters(
        &mut self,
        pane: PaneId,
        channel: ChannelId,
        message: MessageId,
        answer: AnswerId,
    ) {
        let same = |v: &Voters| v.pane == pane && v.message == message && v.answer == answer;
        if self.polls.voters.as_ref().is_some_and(same) {
            self.hide_voters();
            return;
        }
        let listable = self.poll_of(&channel, &message).is_some_and(|poll| {
            let voted = |a: &pylon_chat_api::PollOption| a.id == answer && a.count > 0;
            !poll.anonymous && poll.answers.iter().any(voted)
        });
        if !listable || !self.can_write_in(&channel) {
            return;
        }
        self.polls.voters = Some(Voters {
            pane,
            channel,
            message,
            answer,
            ids: Vec::new(),
            loading: false,
            failed: false,
            done: false,
            request: 0,
        });
        self.more_voters();
    }

    fn more_voters(&mut self) {
        let wanted = |v: &&Voters| !v.loading && !v.done;
        let Some(list) = self.polls.voters.as_ref().filter(wanted).cloned() else {
            return;
        };
        let ask = PollAsk::Voters {
            answer: list.answer,
            after: list.ids.last().cloned(),
        };
        let request = self.ask_poll(list.channel, list.message, ask);
        if let (Some(request), Some(list)) = (request, &mut self.polls.voters) {
            list.request = request;
            list.loading = true;
            list.failed = false;
        }
        self.chat.mark(Changed::CHAT_FEED);
    }

    /// `false`: none was open.
    pub(crate) fn hide_voters(&mut self) -> bool {
        let open = self.polls.voters.take().is_some();
        if open {
            self.chat.mark(Changed::CHAT_FEED);
        }
        open
    }

    // ── What the server says ───────────────────────────────────────────────

    /// The answers to what was asked of a poll, and every change of one.
    pub(crate) fn on_poll_event(&mut self, event: ChatEvent, now: Instant) {
        match event {
            ChatEvent::PollDone {
                req_id,
                channel,
                message,
                result,
            } => self.on_poll_done(req_id, channel, message, result, now),
            ChatEvent::PollChanged {
                channel,
                message,
                poll,
            } => self.merge_poll(channel, message, poll, now),
            ChatEvent::PollMine {
                message,
                generation,
                answers,
                ..
            } => {
                if let Some(held) = self.polls.held.get_mut(&message) {
                    held.state.voted(generation, answers);
                    self.show_poll(&message, now);
                }
            }
            _ => {}
        }
    }

    fn on_poll_done(
        &mut self,
        req_id: u64,
        channel: ChannelId,
        message: MessageId,
        result: Result<PollAnswer, RequestError>,
        now: Instant,
    ) {
        let asked = self.polls.asked.remove(&req_id);
        if let Some(PollAsk::Voters { answer, .. }) = &asked {
            return self.on_voters(req_id, &message, answer, result);
        }
        if let Some(PollAsk::Vote(_) | PollAsk::Unvote(_)) = &asked
            && let Some(held) = self.polls.held.get_mut(&message)
        {
            held.wish = None;
        }
        let adds = matches!(&asked, Some(PollAsk::Add { .. }));
        if adds {
            let of = |add: &AddOption| add.sending && add.message == message;
            if let Some(add) = self.polls.add_option.as_mut().filter(|add| of(add)) {
                match &result {
                    Ok(_) => self.polls.add_option = None,
                    Err(error) => {
                        add.sending = false;
                        add.error = add_option_error_text(code_of(error)).map(str::to_owned);
                    }
                }
                self.chat.mark(Changed::CHAT_FEED);
            }
        }
        match result {
            Ok(PollAnswer::Poll(poll)) => return self.merge_poll(channel, message, poll, now),
            Ok(PollAnswer::Voters(_)) => {}
            Err(error) => {
                if let Some(ask) = asked {
                    self.on_poll_refused(&message, &ask, &error, now);
                }
            }
        }
        self.show_poll(&message, now);
    }

    fn on_poll_refused(
        &mut self,
        message: &MessageId,
        ask: &PollAsk,
        error: &RequestError,
        now: Instant,
    ) {
        let server_now = self.server_now(now);
        let held = self.polls.held.get_mut(message);
        match code_of(error) {
            "poll_closed" => {
                if let Some(held) = held {
                    held.state.close(server_now);
                }
                self.say(CLOSED_MEANWHILE, now);
            }
            "poll_answer_not_found" => {
                let (PollAsk::Vote(answer) | PollAsk::Unvote(answer) | PollAsk::Remove(answer)) =
                    ask
                else {
                    return;
                };
                if let Some(held) = held {
                    held.state.drop_answer(answer);
                }
                // To remove what somebody else has removed already is done, and no news.
                if !matches!(ask, PollAsk::Remove(_)) {
                    self.say(OPTION_GONE, now);
                }
            }
            _ => {
                if let Some(text) = poll_action_error_text(ask, error) {
                    self.say_error(text, status_of(error), now);
                }
            }
        }
    }

    fn on_voters(
        &mut self,
        req_id: u64,
        message: &MessageId,
        answer: &AnswerId,
        result: Result<PollAnswer, RequestError>,
    ) {
        let held = self.polls.held.get(message);
        let answers = held.map_or(&[][..], |held| &held.state.poll().answers);
        let count = answers.iter().find(|a| &a.id == answer).map(|a| a.count);
        let Some(list) = &mut self.polls.voters else {
            return;
        };
        if list.request != req_id {
            return;
        }
        list.loading = false;
        match result {
            Ok(PollAnswer::Voters(page)) => {
                let last = page.len() < VOTERS_PAGE;
                let known: BTreeSet<ClientId> = list.ids.iter().cloned().collect();
                let new = page.into_iter().filter(|id| !known.contains(id));
                list.ids.extend(new);
                let all = count.is_some_and(|count| list.ids.len() >= count as usize);
                list.done = last || all;
            }
            Ok(PollAnswer::Poll(_)) | Err(_) => list.failed = true,
        }
        self.chat.mark(Changed::CHAT_FEED);
    }

    fn merge_poll(&mut self, channel: ChannelId, message: MessageId, poll: Poll, now: Instant) {
        self.forget_polls();
        let server_now = self.server_now(now);
        self.polls
            .take_poll(channel, &message, poll)
            .close_if_over(server_now);
        self.show_poll(&message, now);
    }

    /// Brings a poll's message in the chat up to date with what is held.
    fn show_poll(&mut self, message: &MessageId, now: Instant) {
        let Some(held) = self.polls.held.get(message) else {
            return;
        };
        let channel = held.channel.clone();
        let Some(row) = self.chat.messages.window(&channel).message(message) else {
            return;
        };
        if row.kind != MessageKind::Interactable {
            return;
        }
        let mut next = row.clone();
        held.give_to(&mut next);
        if &next == row {
            return;
        }
        if let Some(epoch) = self.chat.messages.epoch() {
            let event = ChatEvent::MessageUpdated {
                channel,
                message: next,
            };
            self.with_messages(now, |m| m.handle(epoch, event));
        }
    }

    /// Everything that came goes through here first: polls in it are made the newest known, so
    /// that a page read before a change does not undo it.
    pub(crate) fn take_polls(&mut self, mut event: ChatEvent, now: Instant) -> ChatEvent {
        let messages: &mut [Message] = match &mut event {
            ChatEvent::LatestPage {
                result: Ok((page, _)),
                ..
            }
            | ChatEvent::OlderPage {
                result: Ok((page, _)),
                ..
            }
            | ChatEvent::NewerPage {
                result: Ok((page, _)),
                ..
            }
            | ChatEvent::AroundPage {
                result: Ok((page, ..)),
                ..
            } => page,
            ChatEvent::MessageCreated(message) | ChatEvent::MessageUpdated { message, .. } => {
                std::slice::from_mut(message)
            }
            ChatEvent::MessageDeleted {
                channel,
                message_id,
                ..
            } => {
                let held = self.polls.held.get(message_id);
                if held.is_some_and(|held| &held.channel == channel) {
                    self.polls.message_gone(message_id);
                    self.drop_poll_question(|_, message| message == message_id);
                }
                return event;
            }
            _ => return event,
        };
        self.forget_polls();
        let server_now = self.server_now(now);
        for message in messages {
            self.polls.take_message(message, server_now);
        }
        event
    }

    fn forget_polls(&mut self) {
        if self.polls.held.len() <= POLLS_KEPT {
            return;
        }
        let messages = &self.chat.messages;
        self.polls.held.retain(|message, held| {
            held.wish.is_some() || messages.window(&held.channel).message(message).is_some()
        });
    }

    /// Closes a question about a poll that is gone.
    fn drop_poll_question(&mut self, gone: impl Fn(&ChannelId, &MessageId) -> bool) {
        let asks = self.ui.confirm.as_ref().is_some_and(|dialog| {
            matches!(&dialog.action,
                ConfirmAction::ClosePoll { channel, message }
                | ConfirmAction::RemovePollOption { channel, message, .. } if gone(channel, message))
        });
        if asks {
            self.ui.confirm = None;
            self.chat.mark(Changed::OVERLAY);
        }
    }

    /// The channel is gone, and with it everything held for it.
    pub(crate) fn drop_polls_of(&mut self, channel: &ChannelId) {
        let polls = &mut self.polls;
        let gone: Vec<MessageId> = polls
            .held
            .iter()
            .filter(|(_, held)| &held.channel == channel)
            .map(|(message, _)| message.clone())
            .collect();
        for message in &gone {
            polls.message_gone(message);
        }
        polls.waiting.remove(channel);
        polls.sent.retain(|sent| sent.channel() != channel);
        if polls.dialog.as_ref().is_some_and(|d| &d.channel == channel) {
            self.close_poll_dialog();
        }
        self.drop_poll_question(|of, _| of == channel);
    }

    /// The session is over.
    pub(crate) fn clear_polls(&mut self) {
        self.polls = Polls::default();
    }

    // ── Time ───────────────────────────────────────────────────────────────

    /// Closes the polls whose time is over, without waiting for the server's word. Before the
    /// feeds are looked at.
    pub(crate) fn close_due_polls(&mut self, now: Instant) {
        if self.polls.held.is_empty() {
            return;
        }
        let server_now = self.server_now(now);
        let mut closed = Vec::new();
        for (message, held) in &mut self.polls.held {
            if held.close_if_over(server_now) {
                closed.push(message.clone());
            }
        }
        for message in closed {
            self.show_poll(&message, now);
        }
    }

    /// The open polls somebody can see: in a chat on screen that nothing covers. `None` for the
    /// time: it is over.
    fn polls_on_screen(&self, now: Instant) -> impl Iterator<Item = (&MessageId, u64)> {
        let server_now = self.server_now(now);
        let chat = &self.chat;
        let seen = !self.host.window.minimised;
        let held = self.polls.held.iter().filter(move |(message, held)| {
            seen && held.state.poll().closed_at_ms.is_none()
                && chat.open_chats.contains(&held.channel)
                && chat
                    .messages
                    .window(&held.channel)
                    .message(message)
                    .is_some()
        });
        held.map(move |(message, held)| {
            let left = held.state.poll().expires_at_ms.saturating_sub(server_now);
            (message, left)
        })
    }

    /// Has the feed drawn anew when a countdown on screen reads otherwise, and closes what belongs
    /// to a chat or an option that is no longer there. Once the screen is known.
    pub(crate) fn look_at_polls(&mut self, now: Instant) {
        let shown: BTreeMap<MessageId, TimeLeft> = self
            .polls_on_screen(now)
            .map(|(message, left)| (message.clone(), time_left(left)))
            .collect();
        let differs = |(message, left): (&MessageId, &TimeLeft)| {
            let told = self.polls.told.get(message);
            told.is_some_and(|told| told != left)
        };
        if shown.iter().any(differs) {
            self.chat.mark(Changed::CHAT_FEED);
        }
        // What is covered or has left the screen keeps the words it was drawn with.
        self.polls.told.extend(shown);
        let held = &self.polls.held;
        let open = |message: &MessageId| {
            let held = held.get(message);
            held.is_some_and(|held| held.state.poll().closed_at_ms.is_none())
        };
        self.polls.told.retain(|message, _| open(message));

        let on_screen = |channel: &ChannelId| self.chat.on_screen.contains(channel);
        if let Some(list) = &self.polls.voters {
            let poll = self.poll_of(&list.channel, &list.message);
            let there = |poll: &Poll| poll.answers.iter().any(|a| a.id == list.answer);
            if !on_screen(&list.channel) || !poll.is_some_and(there) {
                self.hide_voters();
            }
        }
        if let Some(add) = &self.polls.add_option {
            let takes = self.can_add_poll_option(&add.channel, &add.message);
            if !self.chat.on_screen.contains(&add.channel) || !(takes || add.sending) {
                self.polls.add_option = None;
                self.chat.mark(Changed::CHAT_FEED);
            }
        }
        let dialog = self.polls.dialog.as_ref();
        if dialog.is_some_and(|dialog| !self.chat.on_screen.contains(&dialog.channel)) {
            self.close_poll_dialog();
        }
        if self.ui.open_menu != Some(OpenMenu::PlusPollEmoji) {
            self.polls.picking = None;
        }
    }

    /// When the next countdown on screen reads otherwise.
    pub(crate) fn poll_wake_at(&self, now: Instant) -> Option<Instant> {
        let next = self
            .polls_on_screen(now)
            .filter_map(|(_, left)| next_change_ms(left))
            .min()?;
        now.checked_add(Duration::from_millis(next))
    }
}
