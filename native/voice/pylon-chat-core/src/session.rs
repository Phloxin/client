//! One signed-in session: its commands, and the tasks that carry them out.

use std::{collections::HashMap, sync::Arc};

use pylon_call_core::{AccountSession, BusEvent, EventBusSender};
use pylon_chat_api::{ChannelId, ChatCommand, ChatEvent, Epoch, MessageId, PollAsk, RequestError};
use reqwest::Method;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio::{
    sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel},
    task::{AbortHandle, JoinSet},
};
use tracing::error;

use crate::{
    download,
    fetch::{self, Fetches, Job, Want},
    foreign::{self, Foreign},
    history::{Cursor, PageKey, PageResult},
    intake::Intake,
    messages::{MessageKey, ReactionKey},
    order::{Lines, Turn, Turns},
    parts::{self, OpenFiles, PieceAsk},
    polls::PollKey,
    presence::{self, PresenceChange},
    request,
    send::{self, Outgoing, SendControl},
};

/// What a task tells the core's own task, which alone speaks to the interface.
pub(crate) enum Posted {
    Event(ChatEvent),
    /// A fetch gave its place free, with its answer unless it was given up.
    FetchOver {
        id: u64,
        event: Option<ChatEvent>,
    },
    /// The answer of a page that several may have asked for.
    Page {
        key: PageKey,
        result: PageResult,
    },
    /// A text is done with, and the next of its channel may go.
    SendOver {
        channel: ChannelId,
        req_id: u64,
    },
    /// An edit of this message is done with, and the next of it may go.
    EditOver(MessageKey),
    /// A toggle of this reaction is done with, and the next of it may go.
    ReactionOver(ReactionKey),
    /// An acknowledgement of this channel is done with, and the newest waiting may go.
    ReadOver(ChannelId),
    /// An acknowledgement of this channel got no answer.
    ReadLost(ChannelId, Option<MessageId>),
    /// A change of this poll is done with, and the next of it may go.
    PollOver(PollKey),
}

/// Where the tasks of one session post, marked with its epoch.
#[derive(Clone)]
pub(crate) struct Post {
    epoch: Epoch,
    posts: UnboundedSender<(Epoch, Posted)>,
}

impl Post {
    pub fn new(epoch: Epoch, posts: UnboundedSender<(Epoch, Posted)>) -> Self {
        Self { epoch, posts }
    }

    pub fn event(&self, event: ChatEvent) {
        self.post(Posted::Event(event));
    }

    pub fn post(&self, posted: Posted) {
        let _ = self.posts.send((self.epoch, posted));
    }
}

/// Dropping it gives up every request it has out.
pub(crate) struct Session {
    pub epoch: Epoch,
    /// `None` once the event socket ended for good.
    pub tap: Option<UnboundedReceiver<BusEvent>>,
    pub intake: Intake,
    pub account: AccountSession,
    pub post: Post,
    presence: UnboundedSender<PresenceChange>,
    /// The sends that are to be told of.
    sends: HashMap<u64, SendControl>,
    lines: Lines,
    /// The edits of each message that wait, each with its request's number.
    pub edits: Turns<MessageKey, (u64, String)>,
    /// The toggles of each reaction that wait, `true` for adding it.
    pub reactions: Turns<ReactionKey, bool>,
    /// How far each channel is to be acknowledged once the one out is answered.
    pub reads: Turns<ChannelId, Option<MessageId>>,
    /// The newest acknowledgement of each channel that got no answer.
    pub lost_reads: HashMap<ChannelId, Option<MessageId>>,
    /// The changes of each poll that wait, with their request's number.
    pub polls: Turns<PollKey, (u64, PollAsk)>,
    /// For pictures and videos of somebody else's server.
    pub foreign: Foreign,
    /// For the pieces of files, which need a header the account's own requests do not take.
    ranged: Option<reqwest::Client>,
    pub files: OpenFiles,
    /// Who waits for each page that is being asked for.
    pub pages: HashMap<PageKey, Vec<u64>>,
    fetches: Fetches,
    tasks: JoinSet<()>,
}

impl Session {
    pub fn new(
        account: AccountSession,
        bus: EventBusSender,
        tap: UnboundedReceiver<BusEvent>,
        post: Post,
    ) -> Self {
        let (presence, changes) = unbounded_channel();
        let mut tasks = JoinSet::new();
        tasks.spawn(presence::run(bus, changes, post.clone()));
        Self {
            epoch: post.epoch,
            tap: Some(tap),
            intake: Intake::new(account.clone()),
            account,
            post,
            presence,
            sends: HashMap::new(),
            lines: Lines::default(),
            edits: Turns::default(),
            reactions: Turns::default(),
            reads: Turns::default(),
            lost_reads: HashMap::new(),
            polls: Turns::default(),
            foreign: Foreign::new(),
            ranged: foreign::builder()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .ok(),
            files: OpenFiles::default(),
            pages: HashMap::new(),
            fetches: Fetches::default(),
            tasks,
        }
    }

    /// Runs a task that ends with the session.
    pub fn spawn(&mut self, task: impl Future<Output = ()> + Send + 'static) -> AbortHandle {
        while let Some(ended) = self.tasks.try_join_next() {
            if let Err(failed) = ended
                && failed.is_panic()
            {
                error!("a chat request panicked and stays unanswered");
            }
        }
        self.tasks.spawn(task)
    }

    /// Makes a JSON request and posts what `answer` makes of it: one event, none (`None`), or
    /// several (a `Vec`). `answer` is not called when the session ends first.
    ///
    /// `T` is what the server answers with; `serde::de::IgnoredAny` where that does not matter, an
    /// empty answer included. Ids go into `path` as they are, anything a user wrote has to be
    /// percent-encoded.
    pub fn ask<T, E>(
        &mut self,
        method: Method,
        path: String,
        body: Option<Value>,
        answer: impl FnOnce(Result<T, RequestError>) -> E + Send + 'static,
    ) where
        T: DeserializeOwned + Send + 'static,
        E: IntoIterator<Item = ChatEvent>,
    {
        let account = self.account.clone();
        let post = self.post.clone();
        self.spawn(async move {
            let result = request::json(&account, method, &path, body).await;
            for event in answer(result) {
                post.event(event);
            }
        });
    }

    pub fn command(&mut self, command: ChatCommand) {
        match command {
            ChatCommand::SendMessage {
                req_id,
                channel,
                content,
                reply_to,
                attachments,
            } => {
                self.send_in_turn(Outgoing {
                    req_id,
                    channel,
                    content,
                    reply_to,
                    attachments,
                    poll: None,
                });
            }
            // A cancelled text no longer holds up the next, even when its last bytes are on their
            // way and it still goes on.
            ChatCommand::CancelSend { req_id } => {
                if let Some(send) = self.sends.remove(&req_id) {
                    send.cancel();
                }
                if let Some(next) = self.lines.cancel(req_id) {
                    self.start_send(next);
                }
            }
            ChatCommand::SetPresence {
                status,
                status_message,
                clear_after_secs,
            } => {
                let _ = self.presence.send(PresenceChange {
                    status,
                    status_message,
                    clear_after_secs,
                });
            }
            ChatCommand::FetchAttachmentBytes { url, max_bytes } => {
                self.fetches.add(Job {
                    url,
                    max_bytes,
                    want: Want::Bytes,
                });
                self.start_fetches();
            }
            ChatCommand::FetchTextPreview {
                file_id,
                url,
                max_bytes,
            } => {
                self.fetches.add(Job {
                    url,
                    max_bytes,
                    want: Want::Text(file_id),
                });
                self.start_fetches();
            }
            ChatCommand::CancelFetch { url } => self.fetches.cancel(&url),
            ChatCommand::DownloadFile {
                req_id,
                url,
                filename,
                dest,
            } => {
                let (account, post) = (self.account.clone(), self.post.clone());
                self.spawn(download::run(account, req_id, url, filename, dest, post));
            }
            // They need no session and are taken before a command comes here.
            ChatCommand::ProbeServer { .. }
            | ChatCommand::Register { .. }
            | ChatCommand::RecoverPassword { .. } => {}
            ChatCommand::LoadLatest { req_id, channel } => {
                self.load(req_id, channel, Cursor::Latest);
            }
            ChatCommand::LoadOlder {
                req_id,
                channel,
                before,
            } => self.load(req_id, channel, Cursor::Before(before)),
            ChatCommand::LoadNewer {
                req_id,
                channel,
                after,
            } => self.load(req_id, channel, Cursor::After(after)),
            ChatCommand::LoadAround {
                req_id,
                channel,
                around,
            } => self.load(req_id, channel, Cursor::Around(around)),
            ChatCommand::EditMessage {
                req_id,
                channel,
                message,
                content,
            } => self.edit(req_id, channel, message, content),
            ChatCommand::DeleteMessage {
                req_id,
                channel,
                message,
            } => self.delete(req_id, channel, message),
            ChatCommand::ToggleReaction {
                channel,
                message,
                emoji,
                add,
            } => self.react(channel, message, emoji, add),
            ChatCommand::FetchReactors {
                channel,
                message,
                emoji,
                expected_count,
            } => self.reactors(channel, message, emoji, expected_count),
            ChatCommand::AckRead {
                channel,
                last_message_id,
            } => self.acknowledge(channel, last_message_id),
            ChatCommand::SendTyping { channel } => self.typing(channel),
            ChatCommand::OpenDm { recipient } => self.open_dm(recipient),
            ChatCommand::Poke { client, content } => self.poke(client, content),
            ChatCommand::PatchSelf {
                nickname,
                about,
                avatar,
            } => self.patch_self(nickname, about, avatar),
            ChatCommand::ChangePassword {
                req_id,
                current_password,
                new_password,
            } => self.change_password(req_id, current_password, new_password),
            ChatCommand::ListChannelFiles {
                req_id,
                channel,
                before,
                query,
                filter,
            } => self.list_files(req_id, channel, before, &query, filter),
            ChatCommand::SetFilePublic {
                channel,
                file_id,
                public,
            } => self.set_file_public(channel, file_id, public),
            ChatCommand::DeleteFile { channel, file_id } => self.delete_file(channel, file_id),
            ChatCommand::Admin { req_id, ask } => self.admin(req_id, ask),
            ChatCommand::Poll {
                req_id,
                channel,
                message,
                ask,
            } => self.poll(req_id, channel, message, ask),
            ChatCommand::SendPoll {
                req_id,
                channel,
                content,
                reply_to,
                poll,
            } => self.send_in_turn(Outgoing {
                req_id,
                channel,
                content,
                reply_to,
                attachments: Vec::new(),
                poll: Some(poll),
            }),
        }
    }

    /// Asks for one piece of an open file.
    pub fn piece(&mut self, ask: PieceAsk) {
        let (account, client) = (self.account.clone(), self.ranged.clone());
        self.spawn(parts::fetch(account, client, ask));
    }

    /// Sends now, or for a message without files once the one before it to the channel is answered.
    fn send_in_turn(&mut self, outgoing: Outgoing) {
        let now = if outgoing.attachments.is_empty() {
            self.lines.join(outgoing)
        } else {
            Some(outgoing)
        };
        if let Some(outgoing) = now {
            self.start_send(outgoing);
        }
    }

    fn start_send(&mut self, outgoing: Outgoing) {
        let req_id = outgoing.req_id;
        let turn = outgoing.attachments.is_empty().then(|| {
            let channel = outgoing.channel.clone();
            Turn::new(self.post.clone(), Posted::SendOver { channel, req_id })
        });
        let gate = Arc::default();
        let send = send::run(
            self.account.clone(),
            outgoing,
            Arc::clone(&gate),
            self.post.clone(),
        );
        let task = self.spawn(async move {
            send.await;
            drop(turn);
        });
        self.sends.insert(req_id, SendControl { gate, task });
    }

    /// What of a task's post the interface is told.
    pub fn posted(&mut self, posted: Posted) -> Vec<ChatEvent> {
        let told = match posted {
            Posted::FetchOver { id, event } => {
                let wanted = self.fetches.over(id);
                self.start_fetches();
                event.filter(|_| wanted)
            }
            Posted::Page { key, result } => return self.page_answered(key, result),
            Posted::SendOver { channel, req_id } => {
                if let Some(next) = self.lines.over(&channel, req_id) {
                    self.start_send(next);
                }
                None
            }
            Posted::EditOver(key) => {
                self.edit_answered(key);
                None
            }
            Posted::ReactionOver(key) => {
                self.reaction_answered(key);
                None
            }
            Posted::ReadOver(channel) => {
                self.acknowledgement_answered(channel);
                None
            }
            Posted::PollOver(key) => {
                self.poll_answered(key);
                None
            }
            Posted::ReadLost(channel, last) => {
                self.acknowledgement_lost(channel, last);
                None
            }
            // A send that was cancelled is no longer among them. Of its end only that the server
            // has the message still counts.
            Posted::Event(event) => match &event {
                ChatEvent::UploadProgress { req_id, .. } => {
                    self.sends.contains_key(req_id).then_some(event)
                }
                ChatEvent::SendFailed { req_id, .. } => self.sends.remove(req_id).map(|_| event),
                ChatEvent::SendDone { req_id, .. } => {
                    self.sends.remove(req_id);
                    Some(event)
                }
                _ => Some(event),
            },
        };
        told.into_iter().collect()
    }

    fn start_fetches(&mut self) {
        while let Some((id, job, cancelled)) = self.fetches.next() {
            let (account, post) = (self.account.clone(), self.post.clone());
            let foreign = self.foreign.clone();
            self.spawn(fetch::run(account, foreign, id, job, cancelled, post));
        }
    }
}

#[cfg(test)]
mod tests;
