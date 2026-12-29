//! The composer's state beside the draft: the message being answered, the message being edited, and
//! the checks before a send or a saved edit.

use std::collections::{BTreeMap, BTreeSet};

use pylon_chat_api::{ChannelId, ClientId, Message, MessageId, MessageKind, PendingUpload};

use super::attachments::PendingFiles;
use super::drafts::DraftStore;

/// Text as it goes to the server: line ends are `\n`, nothing around it.
pub fn wire_text(text: &str) -> String {
    text.replace("\r\n", "\n")
        .replace('\r', "\n")
        .trim()
        .to_owned()
}

/// A number with a comma between each three digits.
fn grouped(number: usize) -> String {
    let digits = number.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (at, digit) in digits.chars().enumerate() {
        if at > 0 && (digits.len() - at).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// Why `text` is too long to send, counted in code points as the server counts. `None` when it
/// fits, or the server named no limit.
pub fn message_too_long(text: &str, limit: Option<usize>) -> Option<String> {
    let limit = limit?;
    let length = text.chars().count();
    (length > limit).then(|| {
        format!(
            "Message is {} characters; the limit is {}.",
            grouped(length),
            grouped(limit)
        )
    })
}

/// Whether pasting `pasted` into a box holding `text` would go past the limit. A selection the
/// paste replaces still counts, so this can be a little high.
pub fn paste_too_long(text: &str, pasted: &str, limit: Option<usize>) -> bool {
    limit.is_some_and(|limit| text.trim().chars().count() + pasted.chars().count() > limit)
}

/// Whether we may edit a message: our own, and a plain one.
pub fn can_edit(message: &Message, me: &ClientId) -> bool {
    message.author_id == *me && message.kind == MessageKind::Default
}

/// Whether we may delete a message: our own, but not what the server wrote about a call or an
/// activity of ours.
pub fn can_delete(message: &Message, me: &ClientId) -> bool {
    let of_the_server = matches!(
        message.kind,
        MessageKind::CallStarted | MessageKind::CallEnded | MessageKind::Activity
    );
    message.author_id == *me && !of_the_server
}

/// The same where we may moderate or not: a moderator deletes what anybody wrote, but not what the
/// server did.
pub fn can_delete_with(message: &Message, me: &ClientId, moderates: bool) -> bool {
    can_delete(message, if moderates { &message.author_id } else { me })
}

/// The message the next send answers, with what the reply bar names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplyTarget {
    pub message: MessageId,
    pub author: ClientId,
}

/// A message to be sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outgoing {
    pub content: String,
    pub reply_to: Option<MessageId>,
    pub attachments: Vec<PendingUpload>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SendCheck {
    /// Nothing to send: blank text and no files.
    Nothing,
    /// The text stays where it is; this is what to tell the user.
    TooLong(String),
    Send(Outgoing),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditCheck {
    /// Blank text cannot be saved: the editor stays open.
    Blank,
    /// The editor closes and nothing is sent.
    Unchanged,
    /// The editor stays open; this is what to tell the user.
    TooLong(String),
    /// The editor closes and this text is sent.
    Send(String),
}

/// What each chat's composer and inline editor are doing. Drafts are the [`DraftStore`]'s, pending
/// files a [`PendingFiles`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Composer {
    replies: BTreeMap<ChannelId, ReplyTarget>,
    editing: BTreeMap<ChannelId, MessageId>,
    /// What the open editors hold, once something was typed.
    typed: BTreeMap<ChannelId, String>,
    /// The edits saved last, the oldest first. The server says nothing of one it took, so they are
    /// kept a while.
    saved: Vec<SavedEdit>,
    /// The texts of edits that failed, until the user has done with them.
    failed: BTreeMap<MessageId, String>,
    /// The chats whose editor opened because an edit failed, not at the user's word.
    reopened: BTreeSet<ChannelId>,
}

/// The most saved edits kept in case they fail.
const SAVED_EDITS: usize = 32;

/// An edit on its way to the server.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SavedEdit {
    req_id: u64,
    channel: ChannelId,
    message: MessageId,
    text: String,
}

impl Composer {
    pub fn reply(&self, channel: &ChannelId) -> Option<&ReplyTarget> {
        self.replies.get(channel)
    }

    pub fn start_reply(
        &mut self,
        drafts: &mut DraftStore,
        channel: &ChannelId,
        message: &Message,
        now_ms: u64,
    ) {
        let target = ReplyTarget {
            message: message.id.clone(),
            author: message.author_id.clone(),
        };
        self.set_reply(drafts, channel, target, now_ms);
    }

    pub fn set_reply(
        &mut self,
        drafts: &mut DraftStore,
        channel: &ChannelId,
        target: ReplyTarget,
        now_ms: u64,
    ) {
        drafts.set_reply(channel.as_str(), Some(target.message.clone()), now_ms);
        self.replies.insert(channel.clone(), target);
    }

    /// Drops the reply. False when there was none, so that the key that asked goes on.
    pub fn cancel_reply(
        &mut self,
        drafts: &mut DraftStore,
        channel: &ChannelId,
        now_ms: u64,
    ) -> bool {
        if self.replies.remove(channel).is_none() {
            return false;
        }
        drafts.set_reply(channel.as_str(), None, now_ms);
        true
    }

    /// The message is gone: a reply to it ends, also one that only the draft of a chat not opened yet
    /// has. The text stays. False when nothing here answered that message.
    pub fn drop_reply_to(
        &mut self,
        drafts: &mut DraftStore,
        channel: &ChannelId,
        message: &MessageId,
        now_ms: u64,
    ) -> bool {
        let shown = self
            .replies
            .get(channel)
            .is_some_and(|reply| &reply.message == message);
        if shown {
            self.replies.remove(channel);
        }
        let saved = drafts
            .get(channel.as_str())
            .is_some_and(|draft| draft.reply_to.as_ref() == Some(message));
        if saved {
            drafts.set_reply(channel.as_str(), None, now_ms);
        }
        shown || saved
    }

    /// Takes the reply target back from the draft. To be called when a chat is opened and its
    /// first page is in; `find` gives the author of a loaded message. A target that is not among
    /// the loaded messages is dropped from the draft, and the text stays.
    pub fn restore_reply(
        &mut self,
        drafts: &mut DraftStore,
        channel: &ChannelId,
        find: impl Fn(&MessageId) -> Option<ClientId>,
        now_ms: u64,
    ) {
        let Some(message) = drafts
            .get(channel.as_str())
            .and_then(|d| d.reply_to.clone())
        else {
            self.replies.remove(channel);
            return;
        };
        match find(&message) {
            Some(author) => {
                self.replies
                    .insert(channel.clone(), ReplyTarget { message, author });
            }
            None => {
                self.replies.remove(channel);
                drafts.set_reply(channel.as_str(), None, now_ms);
            }
        }
    }

    pub fn editing(&self, channel: &ChannelId) -> Option<&MessageId> {
        self.editing.get(channel)
    }

    /// What was typed into the open editor of this chat. The view that holds the editor goes when
    /// another tab comes to the front, and a new one starts with this.
    pub fn typed_edit(&self, channel: &ChannelId) -> Option<&str> {
        self.typed.get(channel).map(String::as_str)
    }

    pub fn type_edit(&mut self, channel: &ChannelId, text: String) {
        if self.editing.contains_key(channel) {
            self.typed.insert(channel.clone(), text);
        }
    }

    /// Opens the editor on a message, closing any other in the chat. False when it is not ours to
    /// edit.
    pub fn start_edit(&mut self, message: &Message, me: &ClientId) -> bool {
        let allowed = can_edit(message, me);
        if allowed {
            // One that is open on this message already keeps what was typed.
            if self.editing(&message.channel_id) != Some(&message.id) {
                self.typed.remove(&message.channel_id);
            }
            self.editing
                .insert(message.channel_id.clone(), message.id.clone());
            self.reopened.remove(&message.channel_id);
        }
        allowed
    }

    /// The up arrow in an empty composer: opens the editor on the chat's last message when that is
    /// ours and plain. False leaves the key to the caret.
    pub fn edit_last(
        &mut self,
        last: Option<&Message>,
        me: &ClientId,
        text: &str,
        files: &PendingFiles,
    ) -> bool {
        text.is_empty()
            && files.is_empty()
            && last.is_some_and(|message| self.start_edit(message, me))
    }

    pub fn cancel_edit(&mut self, channel: &ChannelId) {
        self.typed.remove(channel);
        if let Some(message) = self.editing.remove(channel) {
            self.failed.remove(&message);
        }
    }

    /// The text of an edit of this message that failed: its editor starts with it.
    pub fn failed_edit(&self, message: &MessageId) -> Option<&str> {
        self.failed.get(message).map(String::as_str)
    }

    /// Whether a chat's editor opened by itself, for an edit that failed: whoever is writing
    /// elsewhere then keeps the keyboard.
    pub fn editor_reopened(&self, channel: &ChannelId) -> bool {
        self.reopened.contains(channel)
    }

    /// A saved edit goes out as this request.
    pub fn edit_sent(&mut self, req_id: u64, channel: ChannelId, message: MessageId, text: String) {
        self.saved.push(SavedEdit {
            req_id,
            channel,
            message,
            text,
        });
        if self.saved.len() > SAVED_EDITS {
            self.saved.remove(0);
        }
    }

    /// An edit came to nothing: the editor opens on it again with the text that was to be saved.
    /// Another one that is open in the chat stays, and the text waits for its message's own. True
    /// when the editor opened.
    pub fn edit_failed(&mut self, req_id: u64) -> bool {
        let Some(at) = self.saved.iter().position(|edit| edit.req_id == req_id) else {
            return false;
        };
        let edit = self.saved.remove(at);
        // What was saved after it stands in its place.
        if self.saved[at..].iter().any(|e| e.message == edit.message) {
            return false;
        }
        let open = self.editing.get(&edit.channel);
        if open == Some(&edit.message) {
            return false;
        }
        let opens = open.is_none();
        if opens {
            self.reopened.insert(edit.channel.clone());
            self.editing.insert(edit.channel, edit.message.clone());
        }
        self.failed.insert(edit.message, edit.text);
        opens
    }

    /// What saving the editor's text does. `original` is the message's text as it is.
    pub fn save_edit(
        &mut self,
        channel: &ChannelId,
        original: &str,
        text: &str,
        limit: Option<usize>,
    ) -> EditCheck {
        let content = wire_text(text);
        if content.is_empty() {
            return EditCheck::Blank;
        }
        let changed = content != wire_text(original);
        if changed && let Some(notice) = message_too_long(&content, limit) {
            return EditCheck::TooLong(notice);
        }
        self.typed.remove(channel);
        if let Some(message) = self.editing.remove(channel) {
            self.failed.remove(&message);
        }
        if changed {
            EditCheck::Send(content)
        } else {
            EditCheck::Unchanged
        }
    }

    pub fn message_deleted(&mut self, channel: &ChannelId, message: &MessageId) {
        if self.editing.get(channel) == Some(message) {
            self.editing.remove(channel);
            self.typed.remove(channel);
        }
        self.failed.remove(message);
        self.saved.retain(|edit| &edit.message != message);
    }

    /// A deleted channel takes its draft, reply and editor with it.
    pub fn channel_deleted(&mut self, drafts: &mut DraftStore, channel: &ChannelId, now_ms: u64) {
        self.replies.remove(channel);
        self.editing.remove(channel);
        self.typed.remove(channel);
        self.saved.retain(|edit| &edit.channel != channel);
        drafts.clear(channel.as_str(), now_ms);
    }

    /// Forgets everything: the account changed.
    pub fn clear(&mut self) {
        self.replies.clear();
        self.editing.clear();
        self.typed.clear();
        self.saved.clear();
        self.failed.clear();
        self.reopened.clear();
    }

    /// The send key. A send empties the composer at once, before the server answers: the draft,
    /// the reply and the pending files go.
    /// The caller empties the box and its undo history when this says [`SendCheck::Send`].
    pub fn send(
        &mut self,
        drafts: &mut DraftStore,
        channel: &ChannelId,
        text: &str,
        files: &mut PendingFiles,
        limit: Option<usize>,
        now_ms: u64,
    ) -> SendCheck {
        let content = wire_text(text);
        if content.is_empty() && files.is_empty() {
            return SendCheck::Nothing;
        }
        if let Some(notice) = message_too_long(&content, limit) {
            return SendCheck::TooLong(notice);
        }
        drafts.clear(channel.as_str(), now_ms);
        SendCheck::Send(Outgoing {
            content,
            reply_to: self.replies.remove(channel).map(|reply| reply.message),
            attachments: files.take_uploads(),
        })
    }
}
