//! A poll on its way to the server. The composer holds the poll, its text and what it answers until
//! the server has them, so that nothing is lost when it does not take them; then each goes that is
//! still what was sent.
//!
//! Where the word on it is lost, or came after the user had stopped it, the poll may be in the chat
//! all the same: it is known there by its question and options.

use std::time::Instant;

use pylon_chat_api::{ChannelId, ChatCommand, Message, MessageId, Poll, PollDraft, RequestError};

use super::text::{ATTACH_BLOCKED, ATTACH_BLOCKED_BY_DIALOG, poll_send_error_text};
use crate::chat::desk::{ReplyTarget, cue_for_sent, message_too_long, wire_text};
use crate::chat::messages::{is_newer_id, newer_message_id};
use crate::chat_events::status_of;
use crate::{Changed, ClientModel};

/// How far a poll that was sent has come.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Way {
    /// No word yet.
    Out,
    /// It is in the chat; the word on it is still to come.
    Arrived,
    /// The word on it was lost.
    NoAnswer,
    /// The user stopped it.
    Stopped,
}

#[derive(Debug, Clone)]
pub(super) struct SentPoll {
    req_id: u64,
    channel: ChannelId,
    content: String,
    reply: Option<ReplyTarget>,
    draft: PollDraft,
    /// The poll of the composer it was made of.
    waiting: u64,
    /// The newest message the chat was known to have when it went out.
    after: Option<MessageId>,
    way: Way,
    /// The toast that says no answer came.
    notice: Option<u64>,
}

/// Whether a poll that arrived is the one this draft made. Options may have been added since.
fn is_made_of(poll: &Poll, draft: &PollDraft) -> bool {
    let options = poll.answers.iter().filter(|answer| !answer.custom);
    poll.question.trim() == draft.question
        && (poll.multi, poll.custom, poll.anonymous) == (draft.multi, draft.custom, draft.anonymous)
        && options
            .map(|answer| answer.text.trim())
            .eq(draft.options.iter().map(|(text, _)| text.as_str()))
}

impl SentPoll {
    pub fn channel(&self) -> &ChannelId {
        &self.channel
    }

    fn is(&self, message: &Message) -> bool {
        let after = self.after.as_ref();
        self.channel == message.channel_id
            && after.is_none_or(|after| is_newer_id(&message.id, after))
            && message
                .poll
                .as_deref()
                .is_some_and(|poll| is_made_of(poll, &self.draft))
    }
}

impl ClientModel {
    /// Sends the poll that waits in a chat, with the box's text. `false`: none waits.
    pub(crate) fn send_waiting_poll(
        &mut self,
        channel: &ChannelId,
        text: &str,
        now: Instant,
    ) -> bool {
        let Some(waiting) = self.polls.waiting.get(channel) else {
            return false;
        };
        if waiting.is_sending() {
            return true;
        }
        let (id, draft) = (waiting.id, waiting.form.draft());
        if !self.chat.pending_files(channel).is_empty() {
            self.say_error(ATTACH_BLOCKED, None, now);
            return true;
        }
        let content = wire_text(text);
        let limits = self.chat.limits.as_ref();
        if let Some(notice) =
            message_too_long(&content, limits.and_then(|l| l.message_content_chars))
        {
            self.say_error(notice, None, now);
            return true;
        }
        let at = self.unix_now(now);
        self.chat.drafts.set_text(channel.as_str(), text, at);
        if let Some(tab) = self.front_chat_tab(channel) {
            let pinned = self.chat.layout.pin(tab);
            self.chat.tabs(pinned);
        }
        self.with_messages(now, |m| m.prepare_send(channel));
        let messages = &self.chat.messages;
        let after = newer_message_id(
            messages.cursors().last_message(channel),
            messages.window(channel).rows().last().map(|row| &row.id),
        );
        let reply = self.chat.composer.reply(channel).cloned();
        let req_id = self.chat.request();
        self.chat.send(ChatCommand::SendPoll {
            req_id,
            channel: channel.clone(),
            content: content.clone(),
            reply_to: reply.as_ref().map(|reply| reply.message.clone()),
            poll: draft.clone(),
        });
        // Sent again by the user: what the composer holds is this one's now.
        self.polls.sent.retain(|sent| &sent.channel != channel);
        self.polls.sent.push(SentPoll {
            req_id,
            channel: channel.clone(),
            content,
            reply,
            draft,
            waiting: id,
            after,
            way: Way::Out,
            notice: None,
        });
        if let Some(waiting) = self.polls.waiting.get_mut(channel) {
            waiting.sending = Some(req_id);
        }
        self.chat.mark(Changed::COMPOSER);
        true
    }

    /// Why files cannot be attached in a chat now: a message carries a poll or files.
    pub fn attach_blocked(&self, channel: &ChannelId) -> Option<&'static str> {
        let dialog = self.polls.dialog.as_ref();
        if self.polls.waiting(channel).is_some() {
            Some(ATTACH_BLOCKED)
        } else if dialog.is_some_and(|dialog| &dialog.channel == channel) {
            Some(ATTACH_BLOCKED_BY_DIALOG)
        } else {
            None
        }
    }

    /// Whether anything that was sent may still be found in the chat.
    pub(crate) fn looks_for_polls(&self) -> bool {
        !self.polls.sent.is_empty()
    }

    fn sent_poll(&self, req_id: u64) -> Option<usize> {
        let mut sent = self.polls.sent.iter();
        sent.position(|sent| sent.req_id == req_id)
    }

    /// Ends the wait for a word on it: the composer's buttons work again.
    fn poll_not_sending(&mut self, sent: &SentPoll) {
        if let Some(waiting) = self.polls.waiting.get_mut(&sent.channel)
            && waiting.sending == Some(sent.req_id)
        {
            waiting.sending = None;
        }
        self.chat.mark(Changed::COMPOSER);
    }

    /// The server has it: the composer lets go of what is still what was sent.
    fn poll_is_out(&mut self, sent: SentPoll, now: Instant) {
        self.poll_not_sending(&sent);
        let channel = &sent.channel;
        self.polls
            .waiting
            .retain(|of, waiting| of != channel || waiting.id != sent.waiting);
        if !sent.content.is_empty() && wire_text(self.chat.draft_text(channel)) == sent.content {
            self.box_sent(channel);
            self.set_box(channel, "", now);
        }
        if sent.reply.is_some() && self.chat.composer.reply(channel) == sent.reply.as_ref() {
            let at = self.unix_now(now);
            let chat = &mut self.chat;
            chat.composer.cancel_reply(&mut chat.drafts, channel, at);
        }
        let notices = &mut self.ui.notices;
        let before = notices.len();
        notices.retain(|notice| Some(notice.id) != sent.notice);
        if notices.len() != before {
            self.chat.mark(Changed::OVERLAY);
        }
    }

    /// `false`: the request was no poll's.
    pub(crate) fn poll_sent(&mut self, req_id: u64, message: &MessageId, now: Instant) -> bool {
        let Some(at) = self.sent_poll(req_id) else {
            return false;
        };
        let sent = self.polls.sent.remove(at);
        self.play(cue_for_sent());
        self.told_apart(message.clone());
        self.poll_is_out(sent, now);
        true
    }

    /// `false`: the request was no poll's.
    pub(crate) fn poll_not_sent(
        &mut self,
        req_id: u64,
        error: &RequestError,
        now: Instant,
    ) -> bool {
        let Some(at) = self.sent_poll(req_id) else {
            return false;
        };
        let mut sent = self.polls.sent.remove(at);
        let no_answer = matches!(error, RequestError::NoAnswer(_));
        if no_answer && sent.way == Way::Arrived {
            // It is in the chat: only the word of it was lost.
            self.play(cue_for_sent());
            self.poll_is_out(sent, now);
            return true;
        }
        self.poll_not_sending(&sent);
        if sent.way == Way::Stopped && !no_answer {
            return true;
        }
        if sent.way != Way::Stopped {
            let next = self.next_notice_id;
            self.say_error(poll_send_error_text(error), status_of(error), now);
            sent.notice = (self.next_notice_id != next).then_some(next);
        }
        if no_answer {
            sent.way = Way::NoAnswer;
            self.polls.sent.push(sent);
        }
        true
    }

    /// The user stops a poll on its way. It waits in the composer as before. `false`: the request
    /// is no poll's.
    pub(crate) fn stop_poll(&mut self, req_id: u64, now: Instant) -> bool {
        let Some(at) = self.sent_poll(req_id) else {
            return false;
        };
        let way = self.polls.sent[at].way;
        if matches!(way, Way::NoAnswer | Way::Stopped) {
            return true;
        }
        self.chat.send(ChatCommand::CancelSend { req_id });
        if way == Way::Arrived {
            let sent = self.polls.sent.remove(at);
            self.poll_is_out(sent, now);
        } else {
            self.polls.sent[at].way = Way::Stopped;
            let sent = self.polls.sent[at].clone();
            self.poll_not_sending(&sent);
        }
        true
    }

    /// A poll of ours is in the chat, from here or from another device, by itself or in a page.
    pub(crate) fn own_poll_arrived(&mut self, message: &Message, now: Instant) {
        let place = (message.channel_id.clone(), message.timestamp_ms);
        self.polls.own_arrived = Some(place);
        if self.is_told_apart(&message.id) {
            return;
        }
        let sent = &mut self.polls.sent;
        let Some(at) = sent
            .iter()
            .position(|sent| sent.way != Way::Arrived && sent.is(message))
        else {
            return;
        };
        if sent[at].way == Way::Out {
            sent[at].way = Way::Arrived;
        } else {
            let sent = sent.remove(at);
            self.poll_is_out(sent, now);
        }
        self.told_apart(message.id.clone());
    }

    /// Whether a message of ours is the text that went out with a poll: a message of its own, right
    /// after the poll and of the same moment.
    pub(crate) fn came_with_a_poll(&self, message: &Message) -> bool {
        let last = self.polls.own_arrived.as_ref();
        last.is_some_and(|(channel, at)| {
            channel == &message.channel_id && *at == message.timestamp_ms
        })
    }

    /// The session ends: the texts of polls that are in the chat already leave their drafts. The
    /// others' stay there, and the polls go with the session.
    pub(crate) fn keep_unsent_polls(&mut self, now: Instant) {
        for sent in std::mem::take(&mut self.polls.sent) {
            if sent.way == Way::Arrived {
                self.poll_is_out(sent, now);
            }
        }
    }
}
