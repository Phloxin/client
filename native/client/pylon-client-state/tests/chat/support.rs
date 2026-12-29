//! A model, a clock, and a way to look at what it asked for.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use pylon_call_api::{
    AccountState, CallPhase, CallState, ChannelId, ClientCommand, ClientEvent, Cue, Directory,
    EventLink, NativeSettings, StreamKey,
};
use pylon_chat_api::{
    ChatCommand, ChatEvent, Epoch, Message, MessageId, MessageKind, ProfileExtra, RequestError,
    ServerLimits,
};
use pylon_client_state::chat::layout::{Content, PaneId, TabId};
use pylon_client_state::{
    Action, ChatAction, ClientModel, DesktopRequest, HostChange, Outcome, StoredFiles, TabAction,
    WindowHost,
};

pub use crate::common::{id, sample_directory, voice_info};

pub const HOST: &str = "pylon.example";
pub const START_MS: u64 = 1_700_000_000_000;

/// The channels and people of the sample directory: two server channels, the DM with Mia, the group
/// with Mia and Ana, and ourselves.
pub const GENERAL: u64 = 100;
pub const GAMES: u64 = 101;
pub const MIA_DM: u64 = 200;
pub const GROUP: u64 = 201;
pub const ME: u64 = 1;
pub const MIA: u64 = 2;
pub const ANA: u64 = 3;
pub const BEN: u64 = 4;

pub struct Desk {
    pub model: ClientModel,
    pub now: Instant,
    pub unix_ms: u64,
    pub epoch: Epoch,
}

impl Desk {
    /// The window focused, nobody signed in.
    pub fn signed_out() -> Self {
        Self::with_files(StoredFiles::default())
    }

    pub fn with_files(files: StoredFiles) -> Self {
        let now = Instant::now();
        let mut desk = Self {
            model: ClientModel::new_at(now, START_MS),
            now,
            unix_ms: START_MS,
            epoch: 0,
        };
        desk.model.load(files, now);
        desk.host(HostChange::Notifications(true));
        desk.window(true, false, false);
        desk
    }

    /// Signed in, with the directory, the chat's session and an all-read server.
    pub fn connected() -> Self {
        let mut desk = Self::signed_out();
        desk.connect();
        desk
    }

    pub fn connect(&mut self) -> Outcome {
        let mut out = self.account(EventLink::Connected);
        out.then(self.directory((*sample_directory()).clone()));
        out.then(self.open_session());
        out
    }

    pub fn account(&mut self, link: EventLink) -> Outcome {
        self.event(ClientEvent::Account(AccountState::Online {
            me: id(ME),
            server: HOST.into(),
            link,
        }))
    }

    /// The chat core's side of signing in, on the next epoch.
    pub fn open_session(&mut self) -> Outcome {
        self.epoch += 1;
        let mut out = self.chat(ChatEvent::SessionOpened { me: id(ME) });
        out.then(self.chat(ChatEvent::ServerLimits(limits())));
        out.then(self.ready(&[]));
        out
    }

    /// The server's snapshot: each channel's newest message and how far it was read.
    pub fn ready(&mut self, channels: &[(u64, Option<u64>, Option<u64>)]) -> Outcome {
        self.ready_with(channels, false, None)
    }

    pub fn ready_with(
        &mut self,
        channels: &[(u64, Option<u64>, Option<u64>)],
        was_resync: bool,
        server_clock_offset_ms: Option<i64>,
    ) -> Outcome {
        self.chat(ChatEvent::ReadyChat {
            was_resync,
            read_states: channels
                .iter()
                .map(|(channel, _, read)| (id(*channel), read.map(id)))
                .collect(),
            channel_last_message: channels
                .iter()
                .map(|(channel, last, _)| (id(*channel), last.map(id)))
                .collect(),
            extras: BTreeMap::new(),
            rooms: Vec::new(),
            server_clock_offset_ms,
        })
    }

    pub fn event(&mut self, event: ClientEvent) -> Outcome {
        self.model.event(event, self.now)
    }

    pub fn chat(&mut self, event: ChatEvent) -> Outcome {
        self.model.chat_event(self.epoch, event, self.now)
    }

    pub fn act(&mut self, action: Action) -> Outcome {
        self.model.act(action, self.now)
    }

    pub fn say(&mut self, action: ChatAction) -> Outcome {
        self.act(Action::Chat(action))
    }

    pub fn tab(&mut self, action: TabAction) -> Outcome {
        self.act(Action::Tabs(action))
    }

    pub fn host(&mut self, change: HostChange) -> Outcome {
        self.model.host(change, self.now)
    }

    pub fn window(&mut self, focused: bool, minimised: bool, fullscreen: bool) -> Outcome {
        self.host(HostChange::Window(WindowHost {
            minimised,
            fullscreen,
            focused,
        }))
    }

    /// Lets time pass and ticks once at its end.
    pub fn wait(&mut self, ms: u64) -> Outcome {
        self.now += Duration::from_millis(ms);
        self.unix_ms += ms;
        self.model.tick(self.now, self.unix_ms)
    }

    pub fn directory(&mut self, directory: Directory) -> Outcome {
        self.event(ClientEvent::Directory(Arc::new(directory)))
    }

    /// The directory as it is now, changed.
    pub fn change_directory(&mut self, change: impl FnOnce(&mut Directory)) -> Outcome {
        let mut next = (*self.model.core.directory).clone();
        change(&mut next);
        self.directory(next)
    }

    pub fn settings(&mut self, change: impl FnOnce(&mut NativeSettings)) -> Outcome {
        let mut next = (*self.model.core.settings).clone();
        change(&mut next);
        self.event(ClientEvent::Settings(Arc::new(next)))
    }

    pub fn call(&mut self, phase: CallPhase) -> Outcome {
        self.event(ClientEvent::Call(CallState {
            phase,
            muted: self.model.core.call.muted,
            deafened: self.model.core.call.deafened,
            ..CallState::default()
        }))
    }

    /// In the call of a channel, in the directory too.
    pub fn join(&mut self, channel: u64) -> Outcome {
        let mut out = self.change_directory(|d| {
            d.voice.insert(id(ME), voice_info(id(channel)));
        });
        out.then(self.call(CallPhase::Connected {
            channel: id(channel),
        }));
        out
    }

    pub fn open(&mut self, channel: u64) -> Outcome {
        self.tab(TabAction::OpenChat(id(channel)))
    }

    /// Opens a chat and lets its newest page arrive.
    pub fn open_with(&mut self, channel: u64, messages: Vec<Message>) -> Outcome {
        let mut out = self.open(channel);
        out.then(self.answer_latest(channel, messages, &out.chat.clone()));
        out
    }

    /// Answers the last request for a channel's newest page among `commands`.
    pub fn answer_latest(
        &mut self,
        channel: u64,
        mut messages: Vec<Message>,
        commands: &[(Epoch, ChatCommand)],
    ) -> Outcome {
        let asked = commands
            .iter()
            .rev()
            .find_map(|(_, command)| match command {
                ChatCommand::LoadLatest { req_id, channel: c } if *c == id(channel) => {
                    Some(*req_id)
                }
                _ => None,
            });
        messages.reverse();
        self.chat(ChatEvent::LatestPage {
            req_id: asked.expect("the newest page was asked for"),
            channel: id(channel),
            result: Ok((messages, true)),
        })
    }

    pub fn arrives(&mut self, message: Message) -> Outcome {
        self.chat(ChatEvent::MessageCreated(message))
    }

    /// A second copy of a chat in the active pane, while the other pane holds one too: opening it
    /// goes to that one instead, so the pane has to be named.
    pub fn second_copy(&mut self, channel: u64) -> Outcome {
        let pane = self.pane();
        self.model
            .chat
            .layout
            .open(chat_of(channel), Some(pane), false);
        let tab = self.model.chat.layout.active_tab().expect("a tab").id;
        self.tab(TabAction::Activate(tab))
    }

    /// The active pane.
    pub fn pane(&self) -> PaneId {
        self.model.chat.layout.active_pane_id()
    }

    pub fn at_bottom(&mut self, channel: u64) -> Outcome {
        let pane = self.pane();
        self.say(ChatAction::AtBottom {
            pane,
            channel: id(channel),
            at_bottom: true,
        })
    }

    /// The tab with this content, in any pane.
    pub fn tab_of(&self, content: &Content) -> TabId {
        let layout = &self.model.chat.layout;
        layout
            .panes()
            .iter()
            .flat_map(|pane| &pane.tabs)
            .copied()
            .find(|&tab| layout.tab(tab).is_some_and(|tab| &tab.content == content))
            .expect("the tab is open")
    }

    /// What the panes have in front.
    pub fn fronts(&self) -> Vec<Content> {
        let layout = &self.model.chat.layout;
        layout
            .panes()
            .iter()
            .filter_map(|pane| layout.front_tab(pane))
            .map(|tab| tab.content.clone())
            .collect()
    }

    /// What every tab shows, pane after pane.
    pub fn contents(&self) -> Vec<Content> {
        let layout = &self.model.chat.layout;
        layout
            .panes()
            .iter()
            .flat_map(|pane| &pane.tabs)
            .filter_map(|&tab| layout.tab(tab))
            .map(|tab| tab.content.clone())
            .collect()
    }
}

pub fn chat_of(channel: u64) -> Content {
    Content::Chat(id(channel))
}

pub fn streams_of(channel: u64) -> Content {
    Content::Streams(id(channel))
}

pub fn limits() -> ServerLimits {
    ServerLimits {
        message_content_chars: Some(20),
        attachment_bytes: Some(1000),
        attachments_per_message: Some(2),
        message_upload_bytes: Some(1500),
        attachment_filename_chars: Some(10),
        attachment_description_chars: Some(10),
        image_bytes: Some(1000),
        status_message_chars: Some(12),
        about_chars: Some(15),
        ..ServerLimits::default()
    }
}

/// A message sent just now by `author`.
pub fn message(channel: u64, n: u64, author: u64) -> Message {
    Message {
        id: id(n),
        channel_id: id(channel),
        author_id: id(author),
        kind: MessageKind::Default,
        content: format!("m{n}"),
        timestamp_ms: START_MS,
        edited_timestamp_ms: None,
        mentions: Vec::new(),
        mention_everyone: false,
        attachments: Vec::new(),
        embeds: Vec::new(),
        poll: None,
        other_interactable: false,
        reactions: Vec::new(),
        reply: None,
        call_duration_ms: None,
        activity: None,
        label: None,
        missed_call: false,
    }
}

pub fn mentioning_us(channel: u64, n: u64, author: u64) -> Message {
    Message {
        mentions: vec![id(ME)],
        ..message(channel, n, author)
    }
}

pub fn of_kind(kind: MessageKind, channel: u64, n: u64, author: u64) -> Message {
    Message {
        kind,
        ..message(channel, n, author)
    }
}

pub fn extra(change: impl FnOnce(&mut ProfileExtra)) -> ProfileExtra {
    let mut extra = ProfileExtra::default();
    change(&mut extra);
    extra
}

pub fn refused(status: u16, code: &str) -> RequestError {
    RequestError::Refused {
        status,
        code: code.into(),
        message: format!("refused with {status}"),
    }
}

pub fn cues(out: &Outcome) -> Vec<Cue> {
    crate::common::cues_from(&out.commands)
}

/// The chat commands of an outcome, after a check that all are for the live session.
pub fn asked(desk: &Desk, out: &Outcome) -> Vec<ChatCommand> {
    out.chat
        .iter()
        .map(|(epoch, command)| {
            assert_eq!(*epoch, desk.epoch, "{command:?} is for another session");
            command.clone()
        })
        .collect()
}

/// The titles of the notifications raised.
pub fn popups(out: &Outcome) -> Vec<String> {
    out.desktop
        .iter()
        .filter_map(|request| match request {
            DesktopRequest::Notify(spec) => Some(spec.title.clone()),
            _ => None,
        })
        .collect()
}

pub fn popup_keys(out: &Outcome) -> Vec<String> {
    out.desktop
        .iter()
        .filter_map(|request| match request {
            DesktopRequest::Notify(spec) => Some(spec.key.clone()),
            _ => None,
        })
        .collect()
}

pub fn closed_popups(out: &Outcome) -> Vec<String> {
    out.desktop
        .iter()
        .filter_map(|request| match request {
            DesktopRequest::CloseNotification { key } => Some(key.clone()),
            _ => None,
        })
        .collect()
}

pub fn badges(out: &Outcome) -> Vec<u32> {
    out.desktop
        .iter()
        .filter_map(|request| match request {
            DesktopRequest::Badge(count) => Some(*count),
            _ => None,
        })
        .collect()
}

pub fn notices(desk: &Desk) -> Vec<String> {
    let notices = &desk.model.ui.notices;
    notices.iter().map(|notice| notice.text.clone()).collect()
}

pub fn acks(commands: &[ChatCommand]) -> Vec<(ChannelId, Option<MessageId>)> {
    commands
        .iter()
        .filter_map(|command| match command {
            ChatCommand::AckRead {
                channel,
                last_message_id,
            } => Some((channel.clone(), last_message_id.clone())),
            _ => None,
        })
        .collect()
}

pub fn joins(out: &Outcome) -> Vec<ChannelId> {
    out.commands
        .iter()
        .filter_map(|command| match command {
            ClientCommand::Join(channel) => Some(channel.clone()),
            _ => None,
        })
        .collect()
}

/// A stream key as the server would send it.
pub fn stream_key(n: u64) -> StreamKey {
    serde_json::from_value(serde_json::json!(format!("stream-{n}"))).unwrap()
}
