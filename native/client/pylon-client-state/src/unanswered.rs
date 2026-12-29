//! Messages that did not go out as far as we know, and what goes back into the composer then: their
//! sending was refused or never answered, the user stopped it, or the session ended first. Where the
//! connection was lost before the server's word came, or the server had all of it already when it was
//! stopped, nobody knows whether they went out until they arrive like any other message, or do not.
//!
//! The server's news of a message does not say which of our requests it answers. What arrives is
//! held against what we sent by its text; a request that is answered names its message, and puts
//! right what was taken for another's. It may arrive by itself or in a page of the chat, which also
//! holds what was said long before.

use std::time::Instant;

use pylon_chat_api::{ChannelId, ChatCommand, Message, MessageId, MessageKind, RequestError};

use crate::chat::desk::{PendingFile, ReplyTarget, cue_for_sent};
use crate::chat::messages::is_newer_id;
use crate::chat_events::status_of;
use crate::files::FileEdit;
use crate::{Changed, ClientModel};

/// The most messages of ours remembered as told apart: more than a page of them.
const TOLD_APART_MAX: usize = 64;

/// A message on its way to the server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sending {
    pub channel: ChannelId,
    pub files: usize,
    /// Bytes out and bytes in all, once the upload said so.
    pub progress: Option<(u64, u64)>,
    pub(crate) content: String,
    pub(crate) reply: Option<ReplyTarget>,
    /// Its files as they waited in the composer.
    pub(crate) waiting: Vec<PendingFile>,
    /// The newest message the chat was known to have when this one went out.
    pub(crate) after: Option<MessageId>,
    /// The message that arrived and reads like this one.
    pub(crate) arrived: Option<MessageId>,
}

impl Sending {
    /// Whether a message of ours that reads like `other` can be this one: not when it was there
    /// before this one was sent.
    fn can_be(&self, message: &MessageId, other: &Self) -> bool {
        self.channel == other.channel
            && self.content == other.content
            && self.files == other.files
            && self
                .after
                .as_ref()
                .is_none_or(|after| is_newer_id(message, after))
    }
}

/// Why a message is not on its way any more, though it did not go out as far as we know.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Ended {
    /// No answer came, for this reason.
    NoAnswer(String),
    /// The server refused it, or it failed here: it is nowhere else.
    Refused,
    /// The user stopped it, or the session ended. It may still be answered, when that came too late.
    Stopped,
}

/// A message whose sending ended without the server's word that it has it.
#[derive(Debug, Clone)]
pub(crate) struct Unanswered {
    req_id: u64,
    message: Sending,
    ended: Ended,
    /// What of it went back into the composer, until that is the user's own.
    given_back: Option<GivenBack>,
    /// The toast that says so, which may count several.
    notice: Option<u64>,
}

/// The server refused a message because the one it answers is gone. It gives the same code with
/// every malformed request, so its words are what tells.
fn is_reply_gone(error: &RequestError) -> bool {
    matches!(error, RequestError::Refused { status: 400, message, .. }
        if message == "Referenced message not found")
}

/// What the toast says of this many messages that got no answer.
fn no_answer_text(count: usize, reason: &str) -> String {
    match count {
        1 => format!("Failed to send message: {reason}"),
        count => format!("Failed to send {count} messages: {reason}"),
    }
}

/// What went back into a chat's composer.
#[derive(Debug, Clone)]
struct GivenBack {
    /// What the box holds since, if the text went back and all still stands there as it was: once
    /// something else does, the text is the user's. The texts of several messages may stand there
    /// together, and each of them names the whole. `None` as well where the user had written
    /// something else already and only the files came back.
    text: Option<String>,
    files: Vec<PendingFile>,
    reply: bool,
}

impl Unanswered {
    pub fn channel(&self) -> &ChannelId {
        &self.message.channel
    }

    fn is_stopped(&self, req_id: u64) -> bool {
        self.ended == Ended::Stopped && self.req_id == req_id
    }
}

impl ClientModel {
    pub(crate) fn on_send_done(&mut self, req_id: u64, message: MessageId, now: Instant) {
        if self.poll_sent(req_id, &message, now) {
            return;
        }
        let done = self.chat.sends.remove(&req_id);
        self.chat.mark(Changed::COMPOSER);
        self.play(cue_for_sent());
        let held = &mut self.chat.unanswered;
        if let Some(at) = held.iter().position(|h| h.is_stopped(req_id)) {
            let held = held.remove(at);
            self.take_out(&held, now);
        }
        let arrived = done.as_ref().and_then(|done| done.arrived.clone());
        if arrived.as_ref() == Some(&message) {
            return;
        }
        let taken = self
            .chat
            .sends
            .values_mut()
            .find(|sending| sending.arrived.as_ref() == Some(&message));
        match taken {
            Some(sending) => sending.arrived = None,
            None => self.told_apart(message),
        }
        if let Some((done, other)) = done.zip(arrived) {
            let sizes: Vec<u64> = done.waiting.iter().map(|file| file.size).collect();
            self.place_arrival(other, &done, &sizes, now);
        }
    }

    /// It is known which of our messages this one is: when it arrives, once more or for the first
    /// time, it is no other.
    pub(crate) fn told_apart(&mut self, message: MessageId) {
        let known = &mut self.chat.told_apart;
        if known.contains(&message) {
            return;
        }
        known.push(message);
        if known.len() > TOLD_APART_MAX {
            known.remove(0);
        }
    }

    pub(crate) fn is_told_apart(&self, message: &MessageId) -> bool {
        self.chat.told_apart.contains(message)
    }

    pub(crate) fn on_send_failed(
        &mut self,
        req_id: u64,
        channel: &ChannelId,
        mut error: RequestError,
        now: Instant,
    ) {
        let reply_gone = is_reply_gone(&error);
        if reply_gone && let RequestError::Refused { message, .. } = &mut error {
            "the message you replied to was deleted".clone_into(message);
        }
        let error = &error;
        if self.poll_not_sent(req_id, error, now) {
            // What a poll answers stays in the composer while the poll is on its way.
            let reply = self.chat.composer.reply(channel).cloned();
            if let Some(reply) = reply.filter(|_| reply_gone) {
                self.drop_replies_to(channel, &reply.message, now);
            }
            return;
        }
        let mut sending = self.chat.sends.remove(&req_id);
        let reply = sending.as_mut().filter(|_| reply_gone);
        if let Some(reply) = reply.and_then(|sending| sending.reply.take()) {
            self.drop_replies_to(channel, &reply.message, now);
        }
        self.chat.mark(Changed::COMPOSER);
        let no_answer = matches!(error, RequestError::NoAnswer(_));
        if no_answer && sending.as_ref().is_some_and(|s| s.arrived.is_some()) {
            // It is in the chat: only the word of it was lost.
            return self.play(cue_for_sent());
        }
        // A server ends an upload it finds too large by closing the connection.
        let cut_off = no_answer && sending.as_ref().is_some_and(|s| s.files > 0);
        let reason = if cut_off {
            "the server closed the connection during the upload. The attachment may be larger than \
             it accepts."
                .to_owned()
        } else {
            error.to_string()
        };
        let ended = if no_answer {
            Ended::NoAnswer(reason.clone())
        } else {
            Ended::Refused
        };
        // Several without an answer share one toast, as long as it is up.
        let shared = self.toast_of(&ended);
        let count = shared.map_or(0, |toast| self.told_by(toast));
        if shared.is_some() {
            self.ui.notices.retain(|n| Some(n.id) != shared);
        }
        let next_notice = self.next_notice_id;
        self.say_error(no_answer_text(count + 1, &reason), status_of(error), now);
        let notice = (self.next_notice_id != next_notice).then_some(next_notice);
        for held in &mut self.chat.unanswered {
            if shared.is_some() && held.notice == shared {
                held.notice = notice;
            }
        }
        let Some(mut message) = sending else {
            return;
        };
        if no_answer {
            // Only the text comes back: the files may be why there was no answer.
            message.waiting.clear();
        }
        let given_back = self.give_back(req_id, &message, true, now);
        self.remember(Unanswered {
            req_id,
            message,
            ended,
            given_back,
            notice,
        });
    }

    /// The toast that is up for messages without an answer for the same reason.
    fn toast_of(&self, ended: &Ended) -> Option<u64> {
        let mut held = self.chat.unanswered.iter();
        held.find_map(|h| {
            let up = self.ui.notices.iter().any(|n| Some(n.id) == h.notice);
            let same = matches!(ended, Ended::NoAnswer(_)) && h.ended == *ended;
            h.notice.filter(|_| up && same)
        })
    }

    /// How many messages a toast stands for.
    fn told_by(&self, toast: u64) -> usize {
        let held = self.chat.unanswered.iter();
        held.filter(|h| h.notice == Some(toast)).count()
    }

    /// The session ends or the program quits before these were answered: what they say goes into
    /// their chats' drafts, unless they are in the chat already.
    pub(crate) fn keep_unsent(&mut self, now: Instant) {
        self.keep_unsent_polls(now);
        for (req_id, mut message) in std::mem::take(&mut self.chat.sends) {
            self.chat.mark(Changed::COMPOSER);
            if message.arrived.is_some() {
                continue;
            }
            // Files are kept in no draft.
            message.waiting.clear();
            let given_back = self.give_back(req_id, &message, true, now);
            if given_back.is_some() {
                self.remember(Unanswered {
                    req_id,
                    message,
                    ended: Ended::Stopped,
                    given_back,
                    notice: None,
                });
            }
        }
    }

    fn remember(&mut self, message: Unanswered) {
        let notices = &self.ui.notices;
        self.chat.unanswered.retain(|held| {
            held.given_back.is_some() || notices.iter().any(|n| Some(n.id) == held.notice)
        });
        self.chat.unanswered.push(message);
    }

    /// The user stops a message on its way. What it was made of goes back into its chat's composer,
    /// unless it is in the chat already.
    pub(crate) fn cancel_send(&mut self, req_id: u64, now: Instant) {
        if self.stop_poll(req_id, now) {
            return;
        }
        let Some(message) = self.chat.sends.remove(&req_id) else {
            return;
        };
        self.chat.send(ChatCommand::CancelSend { req_id });
        self.chat.mark(Changed::COMPOSER);
        if message.arrived.is_some() {
            return;
        }
        let given_back = self.give_back(req_id, &message, false, now);
        if given_back.is_some() {
            self.remember(Unanswered {
                req_id,
                message,
                ended: Ended::Stopped,
                given_back,
                notice: None,
            });
        }
    }

    /// Puts a message back into its chat's composer: its text unless something else is written there
    /// by now, its files before those attached meanwhile as far as the limits allow, and what it
    /// answered unless the user chose something else to answer. Nothing of the user's is replaced.
    /// With `together`, a box that holds only what was given back before takes this text as well.
    fn give_back(
        &mut self,
        req_id: u64,
        message: &Sending,
        together: bool,
        now: Instant,
    ) -> Option<GivenBack> {
        let channel = &message.channel;
        // Without any channel the session is ending, and nothing says this one is gone.
        let known = !self.core.directory.channels.is_empty();
        if known && !self.channel_exists(channel) {
            return None;
        }
        let box_is_free = self.chat.draft_text(channel).is_empty()
            || together && !self.standing(channel).is_empty();
        let chat = &mut self.chat;
        let waiting = chat.pending.entry(channel.clone()).or_default();
        let (files, notice) = waiting.put_back(chat.limits.as_ref(), message.waiting.clone());
        if let Some(notice) = notice {
            self.say_error(notice, None, now);
        }
        let text_back = box_is_free && !message.content.is_empty();
        if !text_back && files.is_empty() {
            return None;
        }
        self.chat.mark(Changed::COMPOSER);
        if text_back {
            let mut texts = self.standing(channel);
            texts.push((req_id, message.content.clone()));
            self.set_given_back(channel, texts, now);
        }
        let mut reply_back = false;
        if let Some(reply) = &message.reply
            && self.chat.composer.reply(channel).is_none()
        {
            reply_back = true;
            let at = self.unix_now(now);
            let chat = &mut self.chat;
            chat.composer
                .set_reply(&mut chat.drafts, channel, reply.clone(), at);
            // It is there already, so it is not to be looked for among the messages loaded next.
            if chat.on_screen.contains(channel) {
                chat.reply_restored.insert(channel.clone());
            }
        }
        Some(GivenBack {
            text: box_is_free.then(|| self.chat.draft_text(channel).to_owned()),
            files,
            reply: reply_back,
        })
    }

    /// The texts given back that make up what a chat's box holds, by request. None when the user
    /// has written there since.
    fn standing(&self, channel: &ChannelId) -> Vec<(u64, String)> {
        let holds = self.chat.draft_text(channel);
        let stands = |h: &&Unanswered| {
            let given = h
                .given_back
                .as_ref()
                .and_then(|given| given.text.as_deref());
            h.channel() == channel && !holds.is_empty() && given == Some(holds)
        };
        let held = self.chat.unanswered.iter().filter(stands);
        held.map(|h| (h.req_id, h.message.content.clone()))
            .filter(|(_, text)| !text.is_empty())
            .collect()
    }

    /// Fills a chat's box with these texts, the one sent first on top and an empty line between.
    fn set_given_back(&mut self, channel: &ChannelId, mut texts: Vec<(u64, String)>, now: Instant) {
        texts.sort_by_key(|(req_id, _)| *req_id);
        let texts: Vec<String> = texts.into_iter().map(|(_, text)| text).collect();
        self.set_box(channel, &texts.join("\n\n"), now);
        let holds = self.chat.draft_text(channel).to_owned();
        for held in &mut self.chat.unanswered {
            if &held.message.channel == channel
                && let Some(given) = &mut held.given_back
                && let Some(text) = &mut given.text
            {
                text.clone_from(&holds);
            }
        }
    }

    pub(crate) fn set_box(&mut self, channel: &ChannelId, text: &str, now: Instant) {
        let at = self.unix_now(now);
        self.chat.drafts.set_text(channel.as_str(), text, at);
        *self
            .chat
            .composer_resets
            .entry(channel.clone())
            .or_default() += 1;
        self.chat.mark(Changed::COMPOSER);
    }

    /// Takes what went back into a composer out again, as its message is in the chat after all:
    /// left there, sending would post it a second time. A text the user has changed stays, and so
    /// does a file they changed or added and a reply target they chose since.
    fn take_out(&mut self, held: &Unanswered, now: Instant) {
        let channel = &held.message.channel;
        let Some(given) = &held.given_back else {
            return;
        };
        if let Some(text) = &given.text
            && !text.is_empty()
            && text == self.chat.draft_text(channel)
        {
            let left = self.standing(channel);
            self.set_given_back(channel, left, now);
        }
        let chat = &mut self.chat;
        if let Some(files) = chat.pending.get_mut(channel)
            && files.take_unchanged(&given.files)
        {
            let gone = |edit: &FileEdit| &edit.channel == channel && files.get(edit.file).is_none();
            if chat.file_edit.as_ref().is_some_and(gone) {
                chat.file_edit = None;
            }
            chat.mark(Changed::COMPOSER);
        }
        if given.reply && self.chat.composer.reply(channel) == held.message.reply.as_ref() {
            let at = self.unix_now(now);
            let chat = &mut self.chat;
            chat.composer.cancel_reply(&mut chat.drafts, channel, at);
            chat.mark(Changed::COMPOSER);
        }
    }

    /// The user sent what a chat's composer held: nothing in it was given back any more.
    pub(crate) fn box_sent(&mut self, channel: &ChannelId) {
        for held in &mut self.chat.unanswered {
            if &held.message.channel == channel {
                held.given_back = None;
            }
        }
    }

    /// The user wrote in a chat's box: a text given back that no longer stands there is theirs from
    /// now on. The files and the reply target that came back with it are still held, to leave the
    /// box if the message went out after all.
    pub(crate) fn box_changed(&mut self, channel: &ChannelId, text: &str) {
        for held in &mut self.chat.unanswered {
            if &held.message.channel == channel
                && let Some(given) = &mut held.given_back
                && given.text.as_deref().is_some_and(|had| had != text)
            {
                given.text = None;
            }
        }
    }

    /// A message is gone, and nothing can answer it any more: a reply to it leaves its chat's
    /// composer, and does not come back with a message that is on its way. False when the composer
    /// had none.
    pub(crate) fn drop_replies_to(
        &mut self,
        channel: &ChannelId,
        message: &MessageId,
        now: Instant,
    ) -> bool {
        let at = self.unix_now(now);
        let chat = &mut self.chat;
        let answers = |sending: &Sending| {
            let reply = sending.reply.as_ref();
            &sending.channel == channel && reply.is_some_and(|reply| &reply.message == message)
        };
        for sending in chat.sends.values_mut().filter(|sending| answers(sending)) {
            sending.reply = None;
        }
        let held = chat.unanswered.iter_mut();
        for held in held.filter(|held| answers(&held.message)) {
            held.message.reply = None;
            if let Some(given) = &mut held.given_back {
                given.reply = false;
            }
        }
        let composer = &mut chat.composer;
        let dropped = composer.drop_reply_to(&mut chat.drafts, channel, message, at);
        if dropped {
            chat.mark(Changed::COMPOSER);
        }
        dropped
    }

    /// The user chose what a chat's box answers: that is theirs, even when it is what came back.
    pub(crate) fn reply_chosen(&mut self, channel: &ChannelId) {
        for held in &mut self.chat.unanswered {
            if &held.message.channel == channel
                && let Some(given) = &mut held.given_back
            {
                given.reply = false;
            }
        }
    }

    /// A message of ours arrived, from here or from another device, by itself or in a page.
    pub(crate) fn own_message_arrived(&mut self, message: &Message, now: Instant) {
        if message.kind == MessageKind::Interactable {
            return self.own_poll_arrived(message, now);
        }
        if message.kind != MessageKind::Default || self.came_with_a_poll(message) {
            return;
        }
        if self.chat.told_apart.contains(&message.id) {
            return;
        }
        let as_sent = Sending {
            channel: message.channel_id.clone(),
            files: message.attachments.len(),
            progress: None,
            content: message.content.clone(),
            reply: None,
            waiting: Vec::new(),
            after: None,
            arrived: None,
        };
        let sizes: Vec<u64> = message.attachments.iter().map(|file| file.size).collect();
        self.place_arrival(message.id.clone(), &as_sent, &sizes, now);
    }

    /// Finds what arrived among the messages we sent: one still on its way, else one that was never
    /// answered or was stopped, whose text leaves the box again and whose toast goes. `sizes` are
    /// those of its files.
    fn place_arrival(
        &mut self,
        message: MessageId,
        as_sent: &Sending,
        sizes: &[u64],
        now: Instant,
    ) {
        let on_its_way = self
            .chat
            .sends
            .values_mut()
            .find(|sending| sending.arrived.is_none() && sending.can_be(&message, as_sent));
        if let Some(sending) = on_its_way {
            sending.arrived = Some(message.clone());
            return self.told_apart(message);
        }
        let held = &mut self.chat.unanswered;
        let Some(at) = held.iter().position(|h| {
            // A message of files alone has no text to know it by: another one, from another
            // device, must not take the files of one that was stopped.
            let files = h.message.waiting.iter().map(|file| file.size);
            h.message.can_be(&message, as_sent)
                && match h.ended {
                    Ended::NoAnswer(_) => true,
                    Ended::Stopped => files.eq(sizes.iter().copied()),
                    Ended::Refused => false,
                }
        }) else {
            return;
        };
        let held = held.remove(at);
        self.told_apart(message);
        self.take_out(&held, now);
        // The toast stays for the others it stands for.
        let left = held.notice.map_or(0, |toast| self.told_by(toast));
        let notices = &mut self.ui.notices;
        let Some(at) = notices.iter().position(|n| Some(n.id) == held.notice) else {
            return;
        };
        match &held.ended {
            Ended::NoAnswer(reason) if left > 0 => notices[at].text = no_answer_text(left, reason),
            _ => drop(notices.remove(at)),
        }
        self.chat.mark(Changed::OVERLAY);
    }

    /// A page of a chat came: messages of ours whose sending was lost may be in it, whose arrival
    /// was not told while the connection was down.
    pub(crate) fn find_own_in_page(&mut self, page: &[Message], now: Instant) {
        if self.chat.sends.is_empty() && self.chat.unanswered.is_empty() && !self.looks_for_polls()
        {
            return;
        }
        let me = self.chat.messages.me();
        let mut ours: Vec<_> = page.iter().filter(|m| Some(&m.author_id) == me).collect();
        ours.sort_by_key(|message| message.id.as_u64());
        for message in ours {
            self.own_message_arrived(message, now);
        }
    }
}
