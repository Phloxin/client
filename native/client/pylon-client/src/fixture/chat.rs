//! The chat of the built-in fixtures: a server that lives in the process, holds a few channels'
//! messages and answers the chat core's commands, so that a window without a network has something
//! to show and to click on.

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, PoisonError, Weak},
    time::{Duration, Instant},
};

use pylon_call_api::{ClientCommand, ClientEvent, Presence};
use pylon_chat_api::{
    AdminAnswer, AdminAsk, Attachment, AttachmentKind, Bookmark, ChannelFileEntry, ChannelId,
    ChatCommand, ChatCore, ChatEvent, ChatEventSink, ClientId, Embed, Epoch, FileFilter, FileId,
    FileParts, Message, MessageId, MessageKind, Poll, PollDraft, PollOption, PresenceKind,
    ProfileExtra, Reaction, RegistrationMode, ReplyPreview, RequestError, ServerFacts,
    ServerLimits, ServerProbe, UploadSource,
};
use pylon_client_state::{
    Action, ActivityEvent, ChatAction, ClientModel, Outcome, Page, StoredFiles, TabAction,
    chat::{
        desk::{BookmarkFile, NewFile},
        layout::{Content, Side},
    },
};

use super::{
    CH_DM, CH_GAMES, CH_GENERAL, CLIENT_ANA, CLIENT_BEN, CLIENT_ME, CLIENT_MIA, FixtureCore,
    activities, call_core,
    office::{self, Office, Us},
    polls,
    world::{self, Fetched},
};

/// The one session a fixture has.
pub(super) const EPOCH: Epoch = 1;
/// How many messages the server gives at once.
const PAGE: usize = 50;
pub(super) const MINUTE: u64 = 60_000;

const PICTURE: &str = "/files/attachments/fixture/picture.png";
const TALL_PICTURE: &str = "/files/attachments/fixture/tall.png";
const SOURCE: &str = "/files/attachments/fixture/ring.rs";

const CLIP_MP3: &[u8] =
    include_bytes!("../../../../media-engine/pylon-media/src/file/clips/clip.mp3");
const CLIP_WAV: &[u8] =
    include_bytes!("../../../../media-engine/pylon-media/src/file/clips/clip.wav");
const CLIP_MP4: &[u8] =
    include_bytes!("../../../../media-engine/pylon-media/src/file/clips/clip.mp4");
const CLIP_OGG: &[u8] =
    include_bytes!("../../../../media-engine/pylon-media/src/file/clips/clip.ogg");

fn fixture_clip_bytes(url: &str) -> Option<&'static [u8]> {
    match url {
        world::MEDIA_MP3_URL => Some(CLIP_MP3),
        world::MEDIA_WAV_URL => Some(CLIP_WAV),
        world::MEDIA_MP4_URL => Some(CLIP_MP4),
        world::MEDIA_OGG_URL => Some(CLIP_OGG),
        _ => None,
    }
}

struct MemoryFileParts {
    bytes: &'static [u8],
    closed: std::sync::atomic::AtomicBool,
}

impl FileParts for MemoryFileParts {
    fn read_at(&self, at: u64, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.closed.load(std::sync::atomic::Ordering::Acquire) {
            return Err(std::io::Error::from(std::io::ErrorKind::BrokenPipe));
        }
        let start = at as usize;
        if start >= self.bytes.len() {
            return Ok(0);
        }
        let end = start.saturating_add(buf.len()).min(self.bytes.len());
        let n = end - start;
        buf[..n].copy_from_slice(&self.bytes[start..end]);
        Ok(n)
    }

    fn len(&self) -> std::io::Result<u64> {
        if self.closed.load(std::sync::atomic::Ordering::Acquire) {
            return Err(std::io::Error::from(std::io::ErrorKind::BrokenPipe));
        }
        Ok(self.bytes.len() as u64)
    }

    fn close(&self) {
        self.closed
            .store(true, std::sync::atomic::Ordering::Release);
    }
}

struct UnreadableParts;

impl FileParts for UnreadableParts {
    fn read_at(&self, _at: u64, _buf: &mut [u8]) -> std::io::Result<usize> {
        Err(std::io::Error::from(std::io::ErrorKind::Unsupported))
    }

    fn len(&self) -> std::io::Result<u64> {
        Err(std::io::Error::from(std::io::ErrorKind::Unsupported))
    }

    fn close(&self) {}
}

const SOURCE_TEXT: &str = "//! A ring of samples.\n\npub struct Ring {\n    samples: Vec<f32>,\n    \
    at: usize,\n}\n\nimpl Ring {\n    pub fn push(&mut self, sample: f32) {\n        \
    self.samples[self.at] = sample;\n        self.at = (self.at + 1) % self.samples.len();\n    \
    }\n}\n";

pub(super) fn request_failed() -> RequestError {
    RequestError::Refused {
        status: 403,
        code: "fixture".into(),
        message: "a fixture has no server for that".into(),
    }
}

fn no_answer() -> RequestError {
    RequestError::NoAnswer("the server closed the connection".into())
}

/// The answer to asking for a picture, if there is one.
fn picture_answer(url: String) -> Option<ChatEvent> {
    let result = match url.as_str() {
        PICTURE => Ok(world::ridge(1200, 700).into()),
        TALL_PICTURE => Ok(world::ridge(500, 900).into()),
        _ => match world::picture_of(&url) {
            Fetched::Here(bytes) => Ok(bytes.into()),
            Fetched::Refused => Err(request_failed()),
            Fetched::Never => return None,
        },
    };
    Some(ChatEvent::AttachmentBytes { url, result })
}

/// Answers the interface in the place of the chat core.
pub struct FixtureChat {
    server: Arc<Mutex<Server>>,
    /// Has the list of people, which our name and status are in.
    core: Option<Arc<FixtureCore>>,
    events: ChatEventSink,
}

impl FixtureChat {
    /// The same `unix_ms` as the fixture's own makes the same messages.
    pub fn new(unix_ms: u64, events: ChatEventSink) -> Self {
        Self {
            server: Arc::new(Mutex::new(Server::new(unix_ms))),
            core: None,
            events,
        }
    }

    /// Goes on from what the fixture's model says of us, and changes it together with `core`.
    pub fn beside(mut self, model: &ClientModel, core: Arc<FixtureCore>) -> Self {
        let own = model.chat.extras.get(&CLIENT_ME.into());
        let mut server = self.server.lock().unwrap_or_else(PoisonError::into_inner);
        server.own = own.cloned().unwrap_or_default();
        server.office = Office::of(model);
        drop(server);
        self.core = Some(core);
        if let Some(channel) = moving_chat(model) {
            self.play(channel);
        }
        self
    }

    /// Lets things happen in a chat by themselves, for as long as this server is there.
    fn play(&self, channel: ChannelId) {
        let (server, events) = (Arc::downgrade(&self.server), Arc::clone(&self.events));
        std::thread::spawn(move || play(&server, &events, &channel));
    }

    /// Changes the channels and people as somebody who administers the server asked.
    fn carry_out(&self, command: &ChatCommand, server: &mut Server, events: &[ChatEvent]) {
        let Some(core) = self.core.as_ref().filter(|_| server.office.is_some()) else {
            return;
        };
        let ChatCommand::Admin { ask, .. } = command else {
            return;
        };
        let made = events.iter().find_map(|event| match event {
            ChatEvent::AdminDone {
                result: Ok(AdminAnswer::Channel(made)),
                ..
            } => Some(made),
            _ => None,
        });
        core.change_directory(|directory| {
            let unbanned = match ask {
                AdminAsk::Unban(client) => server.unbanned.remove(client),
                _ => None,
            };
            office::carry_out(directory, ask, made, unbanned.as_deref());
        });
    }

    fn change_us(&self, command: &ChatCommand) {
        let Some(core) = &self.core else { return };
        match command {
            ChatCommand::PatchSelf {
                nickname: Some(name),
                ..
            } => core.change_us(|us| us.name.clone_from(name)),
            ChatCommand::SetPresence {
                status: Some(status),
                ..
            } => core.change_us(|us| {
                us.presence = match status {
                    PresenceKind::Online => Presence::Online,
                    PresenceKind::Away => Presence::Away,
                    PresenceKind::DoNotDisturb => Presence::DoNotDisturb,
                    PresenceKind::Offline => Presence::Offline,
                };
            }),
            _ => {}
        }
    }
}

impl ChatCore for FixtureChat {
    fn send(&self, epoch: Epoch, command: ChatCommand) {
        // The window asks from its own thread, which must not wait for a large picture.
        if let ChatCommand::FetchAttachmentBytes { url, .. } = &command
            && world::takes_long(url)
        {
            let (url, events) = (url.clone(), Arc::clone(&self.events));
            std::thread::spawn(move || {
                if let Some(event) = picture_answer(url) {
                    events(epoch, event);
                }
            });
            return;
        }
        self.change_us(&command);
        let mut server = self.server.lock().unwrap_or_else(PoisonError::into_inner);
        let asked = matches!(command, ChatCommand::Admin { .. }).then(|| command.clone());
        let events = server.answer(command);
        if let Some(asked) = asked {
            self.carry_out(&asked, &mut server, &events);
        }
        for event in events {
            (self.events)(epoch, event);
        }
    }

    fn open_file(&self, _epoch: Epoch, url: String) -> Arc<dyn FileParts> {
        if let Some(bytes) = fixture_clip_bytes(&url) {
            Arc::new(MemoryFileParts {
                bytes,
                closed: std::sync::atomic::AtomicBool::new(false),
            })
        } else {
            Arc::new(UnreadableParts)
        }
    }
}

/// The chat in front of somebody for whom things move.
fn moving_chat(model: &ClientModel) -> Option<ChannelId> {
    let shows = model.core.settings.motion.enabled && model.ui.page == Page::Stage;
    let tab = model.chat.layout.active_tab().filter(|_| shows)?;
    match &tab.content {
        Content::Chat(channel) => Some(channel.clone()),
        _ => None,
    }
}

/// What happens in a chat by itself.
#[derive(Clone, Copy)]
enum Scene {
    MiaWrites(&'static str),
    /// To the last message mia wrote.
    Reacts(u64),
    TakesBack(u64),
}

const CHEER: &str = "🔥";

/// Each with its time since the start.
const SCENES: [(Duration, Scene); 7] = [
    (
        Duration::from_secs(2),
        Scene::MiaWrites("The first of three."),
    ),
    (
        Duration::from_secs(4),
        Scene::MiaWrites("The second, a little longer than the first."),
    ),
    (Duration::from_secs(6), Scene::MiaWrites("And the third.")),
    (Duration::from_secs(8), Scene::Reacts(CLIENT_ANA)),
    (Duration::from_secs(10), Scene::Reacts(CLIENT_BEN)),
    (Duration::from_secs(12), Scene::TakesBack(CLIENT_ANA)),
    (Duration::from_secs(12), Scene::TakesBack(CLIENT_BEN)),
];

fn play(server: &Weak<Mutex<Server>>, events: &ChatEventSink, channel: &ChannelId) {
    let start = Instant::now();
    if *channel == ChannelId::from(world::CH_PLAY) {
        let Some(now_ms) = server.upgrade().map(|server| {
            let server = server.lock().unwrap_or_else(PoisonError::into_inner);
            server.now_ms
        }) else {
            return;
        };
        for (at, happen) in activities::happenings(now_ms) {
            std::thread::sleep(at.saturating_sub(start.elapsed()));
            // The window is still there.
            if server.upgrade().is_none() {
                return;
            }
            for event in happen {
                events(EPOCH, event);
            }
        }
        return;
    }
    for (at, scene) in SCENES {
        std::thread::sleep(at.saturating_sub(start.elapsed()));
        let Some(server) = server.upgrade() else {
            return;
        };
        let mut server = server.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(event) = server.happens(channel, scene) {
            events(EPOCH, event);
        }
    }
}

struct Server {
    messages: BTreeMap<ChannelId, Vec<Message>>,
    /// Up to where we had read each channel when we connected.
    read: BTreeMap<ChannelId, MessageId>,
    next_id: u64,
    now_ms: u64,
    /// When `now_ms` was.
    started: Instant,
    /// What our own profile says beyond our name and status.
    own: ProfileExtra,
    /// `None`: a server with nothing to administer.
    office: Option<Office>,
    /// The names of those whose bans were lifted, until they are back in the directory.
    unbanned: BTreeMap<ClientId, String>,
}

pub(super) fn text(channel: u64, id: u64, author: u64, at_ms: u64, content: &str) -> Message {
    Message {
        id: MessageId::from(id),
        channel_id: ChannelId::from(channel),
        author_id: ClientId::from(author),
        kind: MessageKind::Default,
        content: content.to_owned(),
        timestamp_ms: at_ms,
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

pub(super) fn file(id: u64, name: &str, content_type: &str, size: u64, url: &str) -> Attachment {
    Attachment {
        id: id.into(),
        filename: name.to_owned(),
        content_type: content_type.to_owned(),
        size,
        url: url.to_owned(),
        share_url: None,
        description: None,
        public: false,
        kind: match content_type.split('/').next() {
            Some("image") => AttachmentKind::Image,
            Some("video") => AttachmentKind::Video,
            Some("audio") => AttachmentKind::Audio,
            _ => AttachmentKind::File,
        },
    }
}

pub(super) fn reaction(emoji: &str, count: u32, me: bool) -> Reaction {
    Reaction {
        emoji: emoji.to_owned(),
        count,
        me,
        reactors: Vec::new(),
        reactors_loaded: false,
    }
}

pub(super) fn reply_to(message: &Message) -> Option<ReplyPreview> {
    Some(ReplyPreview {
        message_id: message.id.clone(),
        author_id: Some(message.author_id.clone()),
        kind: message.kind,
        content: message.content.clone(),
        attachment_count: message.attachments.len(),
        has_embeds: !message.embeds.is_empty(),
        call_duration_ms: message.call_duration_ms,
        label: None,
        deleted: false,
    })
}

/// What a reply shows of a message that is gone.
pub(super) fn deleted_reply(message_id: MessageId) -> ReplyPreview {
    ReplyPreview {
        message_id,
        author_id: None,
        kind: MessageKind::Default,
        content: String::new(),
        attachment_count: 0,
        has_embeds: false,
        call_duration_ms: None,
        label: None,
        deleted: true,
    }
}

/// A server channel with a message of every kind it can have, the last three unread.
fn general(now_ms: u64) -> Vec<Message> {
    let at = |minutes_ago: u64| now_ms.saturating_sub(minutes_ago * MINUTE);
    let of = |id, author, minutes_ago, content: &str| {
        text(CH_GENERAL, id, author, at(minutes_ago), content)
    };
    let mut all: Vec<Message> = (0..60)
        .map(|n| {
            let author = [CLIENT_ANA, CLIENT_MIA, CLIENT_BEN][(n / 3 % 3) as usize];
            of(
                1000 + n,
                author,
                6000 - n * 9,
                &format!("An older message, number {}.", n + 1),
            )
        })
        .collect();
    let question = of(
        1100,
        CLIENT_ANA,
        1600,
        "Did anybody try the new build on the laptop?",
    );
    let mut answer = of(
        1101,
        CLIENT_ME,
        1595,
        "Yes, it runs. The share is **much** smoother.",
    );
    answer.reply = reply_to(&question);
    answer.edited_timestamp_ms = Some(at(1590));
    let mut deleted = of(1102, CLIENT_BEN, 1580, "What did that say?");
    deleted.reply = Some(deleted_reply(1099.into()));
    let mut pictures = of(1110, CLIENT_MIA, 180, "Two from today:");
    pictures.attachments = vec![
        file(5001, "ridge at dusk.png", "image/png", 48_213, PICTURE),
        file(5002, "tower.png", "image/png", 20_771, TALL_PICTURE),
    ];
    pictures.reactions = vec![reaction("🔥", 3, true), reaction("👍", 1, false)];
    let mut files = of(1111, CLIENT_MIA, 178, "");
    files.attachments = vec![
        file(
            5003,
            "ring.rs",
            "text/plain",
            SOURCE_TEXT.len() as u64,
            SOURCE,
        ),
        file(
            5004,
            "recordings-2026-12.zip",
            "application/zip",
            73_400_320,
            "/files/attachments/fixture/a.zip",
        ),
        file(
            5005,
            "demo.mp4",
            "video/mp4",
            9_812_004,
            "/files/attachments/fixture/a.mp4",
        ),
    ];
    let mut poll = of(1120, CLIENT_ANA, 90, "");
    poll.kind = MessageKind::Interactable;
    poll.label = Some("Which evening?".into());
    let mut activity = of(1121, CLIENT_BEN, 88, "");
    activity.kind = MessageKind::Activity;
    activity.label = Some("Chess".into());
    let mut newer = of(1122, CLIENT_BEN, 80, "");
    newer.kind = MessageKind::Unknown;
    let mut mention = of(1131, CLIENT_ANA, 12, "<@1> have a look when you are back");
    mention.mentions = vec![CLIENT_ME.into()];
    let mut everyone = of(1132, CLIENT_MIA, 5, "@everyone starting in ten minutes 🎉");
    everyone.mention_everyone = true;
    let mut link = of(
        1104,
        CLIENT_ANA,
        1500,
        "Notes are at https://example.org/notes",
    );
    link.embeds = vec![Embed {
        title: Some("Release notes".into()),
        description: Some("What changed in the new build.".into()),
        url: Some("https://example.org/notes".into()),
        image: None,
        thumbnail: None,
        video: None,
    }];
    all.extend([
        question,
        answer,
        deleted,
        of(
            1103,
            CLIENT_BEN,
            1579,
            "> quoted\n\nA list:\n- one\n- *two*\n- ~~three~~\n\n| Codec | fps |\n|---|---|\n| H264 | 60 |\n| AV1 | 58 |",
        ),
        link,
        of(1105, CLIENT_ME, 1499, "```rust\nfn main() {\n    println!(\"hello\");\n}\n```"),
        pictures,
        files,
        // Its only file was deleted.
        of(1112, CLIENT_MIA, 177, ""),
        of(1113, CLIENT_ME, 170, "😀🎉"),
        poll,
        activity,
        newer,
        of(1130, CLIENT_ANA, 13, "Back from lunch."),
        mention,
        everyone,
    ]);
    all
}

/// A direct chat with calls and pokes in it.
fn direct(now_ms: u64) -> Vec<Message> {
    let at = |minutes_ago: u64| now_ms.saturating_sub(minutes_ago * MINUTE);
    let of =
        |id, author, minutes_ago, content: &str| text(CH_DM, id, author, at(minutes_ago), content);
    let kind = |kind, message: Message| Message { kind, ..message };
    let mut ended = kind(MessageKind::CallEnded, of(2002, CLIENT_ME, 300, ""));
    ended.call_duration_ms = Some(754_000);
    vec![
        of(2000, CLIENT_MIA, 400, "Call you in a bit?"),
        kind(MessageKind::CallStarted, of(2001, CLIENT_MIA, 313, "")),
        ended,
        kind(
            MessageKind::Poke,
            of(2003, CLIENT_MIA, 60, "are you there?"),
        ),
        kind(MessageKind::Poke, of(2004, CLIENT_ME, 59, "")),
        of(2005, CLIENT_ANA, 20, "I sent you both the file."),
    ]
}

impl Server {
    fn new(now_ms: u64) -> Self {
        let games = vec![text(
            CH_GAMES,
            1500,
            CLIENT_BEN,
            now_ms - 40 * MINUTE,
            "Anyone up for a round?",
        )];
        let mut server = Self {
            messages: BTreeMap::new(),
            read: BTreeMap::new(),
            next_id: 90_000,
            now_ms,
            started: Instant::now(),
            own: ProfileExtra::default(),
            office: None,
            unbanned: BTreeMap::new(),
        };
        let first = [
            (CH_GENERAL, general(now_ms), 1122),
            (CH_GAMES, games, 1),
            (CH_DM, direct(now_ms), 2005),
        ];
        for (channel, messages, read) in first.into_iter().chain(world::rooms(now_ms)) {
            server.messages.insert(channel.into(), messages);
            server.read.insert(channel.into(), read.into());
        }
        server
    }

    fn happens(&mut self, channel: &ChannelId, scene: Scene) -> Option<ChatEvent> {
        let (client, added) = match scene {
            Scene::MiaWrites(content) => {
                self.next_id += 1;
                let at = self.now_ms + self.started.elapsed().as_millis() as u64;
                let mut message = text(0, self.next_id, CLIENT_MIA, at, content);
                message.channel_id = channel.clone();
                let held = self.messages.entry(channel.clone()).or_default();
                held.push(message.clone());
                return Some(ChatEvent::MessageCreated(message));
            }
            Scene::Reacts(client) => (client, true),
            Scene::TakesBack(client) => (client, false),
        };
        let mut held = self.messages.get(channel)?.iter().rev();
        let message = held.find(|message| message.author_id == CLIENT_MIA.into())?;
        Some(ChatEvent::ReactionChanged {
            channel: channel.clone(),
            message_id: message.id.clone(),
            emoji: CHEER.into(),
            client: client.into(),
            added,
        })
    }

    fn limits() -> ServerLimits {
        ServerLimits {
            message_content_chars: Some(4000),
            attachment_bytes: Some(500 << 20),
            attachments_per_message: Some(10),
            message_upload_bytes: Some(500 << 20),
            attachment_filename_chars: Some(255),
            attachment_description_chars: Some(1024),
            image_bytes: Some(5 << 20),
            status_message_chars: Some(128),
            about_chars: Some(1000),
            poll_question_chars: Some(300),
            poll_answer_chars: Some(100),
            poll_min_answers: Some(2),
            poll_max_answers: Some(20),
            poll_min_duration_ms: Some(60_000),
            poll_max_duration_ms: Some(30 * 24 * 60 * MINUTE),
            channel_name_chars: Some(100),
            channel_description_chars: Some(1024),
        }
    }

    /// What a session begins with, for somebody who sees these channels.
    fn greeting(&self, seen: impl Fn(&ChannelId) -> bool) -> Vec<ChatEvent> {
        let newest = self
            .messages
            .iter()
            .filter(|(channel, _)| seen(channel))
            .map(|(channel, held)| {
                // What is unread in these two came after we connected.
                let later = [world::CH_DM_BEN.into(), world::CH_DM_ANA.into()].contains(channel);
                let last = held.last().map(|message| &message.id);
                let last = if later { self.read.get(channel) } else { last };
                (channel.clone(), last.cloned())
            })
            .collect();
        let mia = ProfileExtra {
            about: Some("Sound and **light**. Ask me about the ridge.".into()),
            status_message: Some("mixing until six".into()),
            version: Some("0.1.9 (Windows)".into()),
            device: Some("desktop".into()),
            ..ProfileExtra::default()
        };
        let ben = ProfileExtra {
            last_seen_ms: Some(self.now_ms - 200 * MINUTE),
            ..ProfileExtra::default()
        };
        vec![
            ChatEvent::SessionOpened {
                me: CLIENT_ME.into(),
            },
            ChatEvent::ServerLimits(Self::limits()),
            ChatEvent::ReadyChat {
                was_resync: false,
                read_states: self
                    .read
                    .iter()
                    .filter(|(channel, _)| seen(channel))
                    .map(|(channel, read)| (channel.clone(), Some(read.clone())))
                    .collect(),
                channel_last_message: newest,
                extras: [(CLIENT_MIA.into(), mia), (CLIENT_BEN.into(), ben)].into(),
                rooms: Vec::new(),
                server_clock_offset_ms: Some(0),
            },
        ]
    }

    /// A page as the server gives it, the newest first.
    fn page(
        &self,
        channel: &ChannelId,
        within: impl Fn(Option<u64>) -> bool,
        newest: bool,
    ) -> Vec<Message> {
        let held = self.messages.get(channel).map_or(&[][..], Vec::as_slice);
        let mut found: Vec<Message> = held
            .iter()
            .filter(|message| within(message.id.as_u64()))
            .cloned()
            .collect();
        if newest {
            found.drain(..found.len().saturating_sub(PAGE));
        } else {
            found.truncate(PAGE);
        }
        found.reverse();
        found
    }

    fn change(
        &mut self,
        channel: &ChannelId,
        message: &MessageId,
        change: impl FnOnce(&mut Message),
    ) -> Option<ChatEvent> {
        let held = self.messages.get_mut(channel)?;
        let row = held.iter_mut().find(|row| &row.id == message)?;
        change(row);
        Some(ChatEvent::MessageUpdated {
            channel: channel.clone(),
            message: row.clone(),
        })
    }

    /// Changes the file at a place among its message's.
    fn change_file(
        &mut self,
        channel: ChannelId,
        file_id: FileId,
        change: impl FnOnce(&mut Vec<Attachment>, usize),
    ) -> Vec<ChatEvent> {
        let place = |row: &Message| row.attachments.iter().position(|file| file.id == file_id);
        let held = self.messages.get(&channel).map_or(&[][..], Vec::as_slice);
        let found = held
            .iter()
            .find_map(|row| Some((row.id.clone(), place(row)?)));
        let changed = found.and_then(|(message, at)| {
            self.change(&channel, &message, |row| change(&mut row.attachments, at))
        });
        let result = changed.as_ref().map(|_| ()).ok_or_else(request_failed);
        let done = ChatEvent::FileOpResult {
            channel,
            file_id,
            result,
        };
        changed.into_iter().chain([done]).collect()
    }

    fn files(&self, channel: &ChannelId, query: &str, filter: FileFilter) -> Vec<ChannelFileEntry> {
        let held = self.messages.get(channel).map_or(&[][..], Vec::as_slice);
        let query = query.to_lowercase();
        held.iter()
            .rev()
            .flat_map(|message| message.attachments.iter().map(move |file| (message, file)))
            .filter(|(_, file)| file.filename.to_lowercase().contains(&query))
            .filter(|(_, file)| match filter {
                FileFilter::All => true,
                FileFilter::Images => file.kind == AttachmentKind::Image,
                FileFilter::Videos => file.kind == AttachmentKind::Video,
                FileFilter::Audio => file.kind == AttachmentKind::Audio,
                FileFilter::Text => file.content_type.starts_with("text/"),
                FileFilter::Other => {
                    file.kind == AttachmentKind::File && !file.content_type.starts_with("text/")
                }
            })
            .map(|(message, file)| ChannelFileEntry {
                file: file.clone(),
                message_id: message.id.clone(),
                uploader_id: message.author_id.clone(),
                uploaded_at_ms: message.timestamp_ms,
            })
            .collect()
    }

    fn our_profile(&self) -> ChatEvent {
        ChatEvent::ExtraChanged {
            client: CLIENT_ME.into(),
            extra: self.own.clone(),
        }
    }

    fn ask_office(&mut self, ask: AdminAsk) -> (Result<AdminAnswer, RequestError>, Vec<ChatEvent>) {
        let Some(office) = &mut self.office else {
            return (self.administer(ask), Vec::new());
        };
        if let AdminAsk::Unban(client) = &ask
            && let Some(name) = office.banned_name(client)
        {
            self.unbanned.insert(client.clone(), name.to_owned());
        }
        self.next_id += 1;
        office.administer(ask, self.next_id, self.now_ms)
    }

    /// A server with nothing to administer: its lists are empty and whatever is asked is done.
    /// What would have to be made up, it says it cannot do.
    fn administer(&self, ask: AdminAsk) -> Result<AdminAnswer, RequestError> {
        Ok(match ask {
            AdminAsk::Roles => AdminAnswer::Roles(Vec::new()),
            AdminAsk::Groups => AdminAnswer::Groups(Vec::new()),
            AdminAsk::Bans => AdminAnswer::Bans(Vec::new()),
            AdminAsk::Invites => AdminAnswer::Invites(Vec::new()),
            AdminAsk::ServerFacts => AdminAnswer::ServerFacts(ServerFacts {
                name: "Pylon HQ".into(),
                version: "0.0.6".into(),
                started_at_ms: self.now_ms.saturating_sub(3_000 * MINUTE),
            }),
            AdminAsk::Settings => AdminAnswer::Registration(RegistrationMode::Invite),
            AdminAsk::SetRegistration(mode) => AdminAnswer::Registration(mode),
            AdminAsk::CreateGroup { .. }
            | AdminAsk::CreateChannel { .. }
            | AdminAsk::CreateInvite { .. }
            | AdminAsk::ResetCode(_) => return Err(request_failed()),
            AdminAsk::GiveRole { .. }
            | AdminAsk::GiveGroup { .. }
            | AdminAsk::Kick { .. }
            | AdminAsk::Ban { .. }
            | AdminAsk::Unban(_)
            | AdminAsk::Move { .. }
            | AdminAsk::Gag { .. }
            | AdminAsk::EditChannel { .. }
            | AdminAsk::DeleteChannel(_)
            | AdminAsk::SetOverwrite { .. }
            | AdminAsk::RemoveOverwrite { .. }
            | AdminAsk::RevokeInvite(_) => AdminAnswer::Done,
        })
    }

    /// The poll, then the words that came with it as a message of their own.
    fn send_poll(
        &mut self,
        req_id: u64,
        channel: ChannelId,
        content: &str,
        answered: Option<MessageId>,
        draft: PollDraft,
    ) -> Vec<ChatEvent> {
        self.next_id += 1;
        let id = self.next_id;
        let mut message = text(0, id, CLIENT_ME, self.now_ms, "");
        message.channel_id = channel.clone();
        message.kind = MessageKind::Interactable;
        message.label = Some(draft.question.clone());
        let options = (1..).zip(draft.options);
        message.poll = Some(Arc::new(Poll {
            generation: 0,
            question: draft.question,
            answers: options
                .map(|(number, (text, emoji))| PollOption {
                    id: (id * 100 + number).into(),
                    text,
                    emoji,
                    by: Some(CLIENT_ME.into()),
                    custom: false,
                    count: 0,
                    preview: Vec::new(),
                })
                .collect(),
            multi: draft.multi,
            custom: draft.custom,
            anonymous: draft.anonymous,
            voters: 0,
            expires_at_ms: self.now_ms + draft.duration_ms,
            closed_at_ms: None,
            mine: None,
        }));
        let held = self.messages.entry(channel.clone()).or_default();
        message.reply = answered
            .and_then(|answered| held.iter().find(|row| row.id == answered))
            .and_then(reply_to);
        held.push(message.clone());
        let mut events = vec![ChatEvent::MessageCreated(message)];
        if !content.trim().is_empty() {
            self.next_id += 1;
            let mut words = text(0, self.next_id, CLIENT_ME, self.now_ms, content);
            words.channel_id = channel.clone();
            held.push(words.clone());
            events.push(ChatEvent::MessageCreated(words));
        }
        events.push(ChatEvent::SendDone {
            req_id,
            channel,
            message_id: id.into(),
        });
        events
    }

    fn answer(&mut self, command: ChatCommand) -> Vec<ChatEvent> {
        match command {
            ChatCommand::LoadLatest { channel, .. } if channel == world::CH_SLOW.into() => {
                Vec::new()
            }
            ChatCommand::LoadLatest { req_id, channel } if channel == world::CH_BROKEN.into() => {
                vec![ChatEvent::LatestPage {
                    req_id,
                    channel,
                    result: Err(no_answer()),
                }]
            }
            ChatCommand::LoadLatest { req_id, channel } => {
                let page = self.page(&channel, |_| true, true);
                let at_start = page.len() < PAGE;
                vec![ChatEvent::LatestPage {
                    req_id,
                    channel,
                    result: Ok((page, at_start)),
                }]
            }
            ChatCommand::LoadOlder { channel, .. } if channel == world::CH_SLOW_HISTORY.into() => {
                Vec::new()
            }
            ChatCommand::LoadOlder {
                req_id,
                channel,
                before,
            } if channel == world::CH_BROKEN_HISTORY.into() => vec![ChatEvent::OlderPage {
                req_id,
                channel,
                before,
                result: Err(no_answer()),
            }],
            ChatCommand::LoadOlder {
                req_id,
                channel,
                before,
            } => {
                let end = before.as_u64();
                let page = self.page(&channel, |id| id < end, true);
                let at_start = page.len() < PAGE;
                vec![ChatEvent::OlderPage {
                    req_id,
                    channel,
                    before,
                    result: Ok((page, at_start)),
                }]
            }
            ChatCommand::LoadNewer {
                req_id,
                channel,
                after,
            } => {
                let start = after.as_u64();
                let page = self.page(&channel, |id| id > start, false);
                let at_latest = page.len() < PAGE;
                vec![ChatEvent::NewerPage {
                    req_id,
                    channel,
                    after,
                    result: Ok((page, at_latest)),
                }]
            }
            ChatCommand::LoadAround {
                req_id,
                channel,
                around,
            } => {
                let held = self.messages.get(&channel).map_or(&[][..], Vec::as_slice);
                let at = held.partition_point(|row| row.id.as_u64() < around.as_u64());
                let from = (at.saturating_sub(PAGE / 2)).min(held.len().saturating_sub(PAGE));
                let page: Vec<Message> = held[from..].iter().take(PAGE).rev().cloned().collect();
                let whole = page.len() < PAGE;
                vec![ChatEvent::AroundPage {
                    req_id,
                    channel,
                    around,
                    result: Ok((page, whole, whole)),
                }]
            }
            ChatCommand::SendMessage {
                req_id,
                channel,
                content,
                reply_to: answered,
                attachments,
            } => {
                self.next_id += 1;
                let id = self.next_id;
                let held = self.messages.entry(channel.clone()).or_default();
                let mut message = text(0, id, CLIENT_ME, self.now_ms, &content);
                message.channel_id = channel.clone();
                message.reply = answered
                    .and_then(|answered| held.iter().find(|row| row.id == answered))
                    .and_then(reply_to);
                message.attachments = attachments
                    .iter()
                    .zip(id * 10..)
                    .map(|(sent, file_id)| {
                        let url = format!("/files/attachments/fixture/{file_id}");
                        file(file_id, &sent.filename, &sent.content_type, sent.size, &url)
                    })
                    .collect();
                held.push(message.clone());
                vec![
                    ChatEvent::MessageCreated(message),
                    ChatEvent::SendDone {
                        req_id,
                        channel,
                        message_id: id.into(),
                    },
                ]
            }
            ChatCommand::EditMessage {
                channel,
                message,
                content,
                ..
            } => {
                let now_ms = self.now_ms;
                let edited = self.change(&channel, &message, |row| {
                    row.content = content;
                    row.edited_timestamp_ms = Some(now_ms);
                });
                Vec::from_iter(edited)
            }
            ChatCommand::DeleteMessage {
                channel, message, ..
            } => {
                let held = self.messages.entry(channel.clone()).or_default();
                held.retain(|row| row.id != message);
                vec![ChatEvent::MessageDeleted {
                    last_message_id: held.last().map(|row| row.id.clone()),
                    channel,
                    message_id: message,
                }]
            }
            ChatCommand::ToggleReaction {
                channel,
                message,
                emoji,
                add,
            } => vec![ChatEvent::ReactionChanged {
                channel,
                message_id: message,
                emoji,
                client: CLIENT_ME.into(),
                added: add,
            }],
            ChatCommand::FetchReactors {
                channel,
                message,
                emoji,
                expected_count,
            } => vec![ChatEvent::ReactorsLoaded {
                channel,
                message_id: message,
                emoji,
                expected_count,
                result: Ok([CLIENT_ME, CLIENT_ANA, CLIENT_BEN]
                    .into_iter()
                    .take(expected_count as usize)
                    .map(ClientId::from)
                    .collect()),
            }],
            ChatCommand::AckRead {
                channel,
                last_message_id,
            } => vec![ChatEvent::ReadStateUpdated {
                channel,
                last_acknowledged_message_id: last_message_id,
            }],
            ChatCommand::FetchAttachmentBytes { url, .. } => Vec::from_iter(picture_answer(url)),
            ChatCommand::FetchTextPreview {
                file_id,
                url,
                max_bytes,
            } => {
                let result = if url == SOURCE {
                    Ok((SOURCE_TEXT.to_owned(), false))
                } else {
                    match world::text_of(&url, max_bytes) {
                        Fetched::Here(text) => Ok(text),
                        Fetched::Refused => Err(request_failed()),
                        Fetched::Never => return Vec::new(),
                    }
                };
                vec![ChatEvent::TextPreviewLoaded {
                    file_id,
                    max_bytes,
                    result,
                }]
            }
            ChatCommand::ListChannelFiles {
                req_id,
                channel,
                before,
                query,
                filter,
            } => {
                let result = if channel == world::CH_BROKEN.into() {
                    Err(no_answer())
                } else {
                    let mut files = self.files(&channel, &query, filter);
                    if let Some(before) = &before {
                        files.retain(|row| row.file.id.as_u64() < before.as_u64());
                    }
                    let more = files.len() > PAGE;
                    files.truncate(PAGE);
                    Ok((files, more))
                };
                vec![ChatEvent::ChannelFilesPage {
                    req_id,
                    channel,
                    before,
                    result,
                }]
            }
            ChatCommand::DownloadFile {
                req_id, filename, ..
            } => vec![ChatEvent::DownloadFinished {
                req_id,
                filename,
                result: Err(request_failed()),
            }],
            ChatCommand::SetFilePublic {
                channel,
                file_id,
                public,
            } => self.change_file(channel, file_id, |files, at| {
                world::set_public(&mut files[at], public);
            }),
            ChatCommand::DeleteFile { channel, file_id } => {
                self.change_file(channel, file_id, |files, at| {
                    files.remove(at);
                })
            }
            ChatCommand::ProbeServer { req_id, host } => vec![ChatEvent::ServerProbed {
                req_id,
                result: Ok(ServerProbe {
                    host,
                    name: Some("Pylon HQ".into()),
                    registration: RegistrationMode::Invite,
                    limits: Self::limits(),
                }),
            }],
            ChatCommand::Register { req_id, .. } | ChatCommand::RecoverPassword { req_id, .. } => {
                vec![ChatEvent::AccountAuthFailed {
                    req_id,
                    error: request_failed(),
                }]
            }
            ChatCommand::OpenDm { recipient } => vec![ChatEvent::DmOpened {
                recipient,
                result: Err(request_failed()),
            }],
            ChatCommand::Poke { client, .. } => vec![ChatEvent::PokeResult {
                client,
                result: Ok(CH_DM.into()),
            }],
            ChatCommand::ChangePassword { req_id, .. } => vec![ChatEvent::PasswordChanged {
                req_id,
                result: Err(request_failed()),
            }],
            ChatCommand::SetPresence {
                status_message: Some(message),
                clear_after_secs,
                ..
            } => {
                let now_ms = self.now_ms + self.started.elapsed().as_millis() as u64;
                self.own.status_message = message;
                self.own.status_expires_at_ms = clear_after_secs.map(|secs| now_ms + secs * 1000);
                vec![self.our_profile()]
            }
            ChatCommand::PatchSelf {
                about: Some(about), ..
            } => {
                self.own.about = about;
                vec![self.our_profile()]
            }
            ChatCommand::Admin { req_id, ask } => {
                let (result, mut events) = self.ask_office(ask);
                events.push(ChatEvent::AdminDone { req_id, result });
                events
            }
            ChatCommand::Poll {
                req_id,
                channel,
                message,
                ask,
            } => {
                let held = self.messages.get_mut(&channel);
                let row = held.and_then(|held| held.iter_mut().find(|row| row.id == message));
                let result = match row {
                    Some(row) => polls::answer(row, ask),
                    None => Err(request_failed()),
                };
                vec![ChatEvent::PollDone {
                    req_id,
                    channel,
                    message,
                    result,
                }]
            }
            ChatCommand::SendPoll {
                req_id,
                channel,
                content,
                reply_to,
                poll,
            } => self.send_poll(req_id, channel, &content, reply_to, poll),
            ChatCommand::CancelSend { .. }
            | ChatCommand::SendTyping { .. }
            | ChatCommand::SetPresence { .. }
            | ChatCommand::PatchSelf { .. }
            | ChatCommand::CancelFetch { .. } => Vec::new(),
        }
    }
}

/// Drives a model against the server until neither has anything more to say.
pub(super) struct Seed<'a> {
    pub(super) model: &'a mut ClientModel,
    server: Server,
    pub(super) now: Instant,
    /// The server answers what is asked about activities. Else that stays on its way.
    pub(super) answers_activities: bool,
}

impl<'a> Seed<'a> {
    pub(super) fn new(model: &'a mut ClientModel, now: Instant, unix_ms: u64) -> Self {
        Self {
            model,
            server: Server::new(unix_ms),
            now,
            answers_activities: true,
        }
    }

    fn settle(&mut self, outcome: Outcome) {
        let mut waiting = outcome;
        while !waiting.chat.is_empty()
            || !waiting.commands.is_empty()
            || !waiting.activities.is_empty()
        {
            let asked = std::mem::take(&mut waiting);
            for (epoch, command) in asked.chat {
                for event in self.server.answer(command) {
                    waiting.then(self.model.chat_event(epoch, event, self.now));
                }
            }
            for command in asked.commands {
                if let ClientCommand::FetchAvatar { client, source } = command {
                    let picture = call_core::avatar(client, source);
                    waiting.then(self.model.event(picture, self.now));
                }
            }
            if !self.answers_activities {
                continue;
            }
            for (epoch, effect) in asked.activities {
                for event in activities::answer(effect) {
                    // The mark on a video that was added goes by itself: here it stays for an hour.
                    let added = matches!(event, ActivityEvent::VideoAdded { .. });
                    let late = Duration::from_secs(if added { 3600 } else { 0 });
                    waiting.then(self.model.activity_event(epoch, event, self.now + late));
                }
            }
        }
    }

    /// Gives the server something to administer, and us a place in it. Connects anew, which is when
    /// the roles are asked for.
    pub(super) fn employ(&mut self, us: Us, unix_ms: u64) {
        self.staff(Office::new(us, unix_ms));
    }

    pub(super) fn staff(&mut self, office: Office) {
        let roster = office.roster();
        self.server.office = Some(office);
        let directory = Arc::clone(&self.model.core.directory);
        let seen = |channel: &ChannelId| directory.channels.iter().any(|held| &held.id == channel);
        let greeting = self.server.greeting(seen);
        let ready = greeting
            .into_iter()
            .filter(|event| matches!(event, ChatEvent::ReadyChat { .. }));
        for event in ready.chain([roster]) {
            self.chat_event(event);
        }
    }

    pub(super) fn act(&mut self, action: Action) {
        let outcome = self.model.act(action, self.now);
        self.settle(outcome);
    }

    pub(super) fn event(&mut self, event: ClientEvent) {
        let outcome = self.model.event(event, self.now);
        self.settle(outcome);
    }

    pub(super) fn activity_event(&mut self, event: ActivityEvent) {
        let outcome = self.model.activity_event(EPOCH, event, self.now);
        self.settle(outcome);
    }

    pub(super) fn chat_event(&mut self, event: ChatEvent) {
        let outcome = self.model.chat_event(EPOCH, event, self.now);
        self.settle(outcome);
    }

    /// Opens a chat in a tab that stays.
    pub(super) fn open_chat(&mut self, channel: u64) {
        self.act(Action::Tabs(TabAction::OpenChat(channel.into())));
        if let Some(tab) = self.model.chat.layout.active_tab().map(|tab| tab.id) {
            self.act(Action::Tabs(TabAction::Pin(tab)));
        }
    }

    /// What the server holds of a channel, the oldest first.
    pub(super) fn held(&self, channel: u64) -> &[Message] {
        let held = self.server.messages.get(&channel.into());
        held.map_or(&[], Vec::as_slice)
    }
}

/// Opens the chat's session of a model that is signed in to the fixtures' server.
pub(super) fn open_session(model: &mut ClientModel, now: Instant, unix_ms: u64) {
    let directory = Arc::clone(&model.core.directory);
    let seen = |channel: &ChannelId| directory.channels.iter().any(|held| &held.id == channel);
    let mut server = Server::new(unix_ms);
    for event in server.greeting(seen) {
        let outcome = model.chat_event(EPOCH, event, now);
        // What it asks of the administration is answered at once: the same is not asked again
        // while it waits.
        for (epoch, command) in outcome.chat {
            if matches!(command, ChatCommand::Admin { .. }) {
                for event in server.answer(command) {
                    let _ = model.chat_event(epoch, event, now);
                }
            }
        }
    }
}

/// Which chat a preset has in front.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Shown {
    /// The server channel, with a reply and files waiting in the composer.
    Channel,
    Direct,
    /// The server channel and the direct chat beside it.
    Both,
    /// The server channel's files.
    Files,
}

/// A file as somebody drops it on a composer.
pub(super) fn waiting(name: &str, content_type: &str, bytes: Vec<u8>) -> NewFile {
    NewFile {
        name: name.to_owned(),
        content_type: content_type.to_owned(),
        size: bytes.len() as u64,
        source: UploadSource::Bytes(bytes.into()),
    }
}

/// Draws panes and opens a preset's chats in them.
pub(super) fn show(model: &mut ClientModel, shown: Shown, now: Instant, unix_ms: u64) {
    let mut seed = Seed::new(model, now, unix_ms);
    let general = ChannelId::from(CH_GENERAL);
    if shown == Shown::Files {
        seed.act(Action::Tabs(TabAction::OpenFiles(general)));
        return;
    }
    seed.open_chat(CH_DM);
    if shown == Shown::Direct {
        return;
    }
    seed.open_chat(CH_GENERAL);
    seed.act(Action::Chat(ChatAction::Reply {
        channel: general.clone(),
        message: 1130.into(),
    }));
    seed.act(Action::Chat(ChatAction::Typed {
        channel: general.clone(),
        text: "On my way, <@2>".into(),
    }));
    seed.act(Action::Chat(ChatAction::Attach {
        channel: general.clone(),
        files: vec![
            waiting("screenshot.png", "image/png", world::ridge(640, 360)),
            waiting("notes.md", "text/markdown", b"# Notes\n\n- one\n".to_vec()),
        ],
    }));
    seed.chat_event(ChatEvent::TypingStarted {
        channel: general,
        client: CLIENT_MIA.into(),
        at_unix_ms: unix_ms,
    });
    if shown == Shown::Both
        && let Some(tab) = seed.model.chat.layout.active_tab().map(|tab| tab.id)
    {
        seed.act(Action::Tabs(TabAction::Split {
            tab,
            side: Side::Right,
        }));
    }
}

/// The saved servers of somebody who is not connected.
pub(super) fn saved_servers() -> StoredFiles {
    let saved = |id: &str, nickname: &str, host: &str| Bookmark {
        id: id.to_owned(),
        nickname: nickname.to_owned(),
        host: host.to_owned(),
        username: "chris".into(),
    };
    StoredFiles {
        bookmarks: BookmarkFile {
            bookmarks: vec![
                saved("a", "Pylon HQ", "pylon.example:8443"),
                saved("b", "Studio", "studio.example"),
                saved("c", "Home server with a long name", "192.0.2.10:8443"),
            ],
        },
        ..StoredFiles::default()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use pylon_client_state::chat::{layout::Content, rows::RowId};

    use super::*;
    use crate::fixture::apply_fixture;

    fn model(preset: &str) -> ClientModel {
        let (now, unix_ms) = (Instant::now(), 1_700_000_000_000);
        let mut model = ClientModel::new_at(now, unix_ms);
        apply_fixture(&mut model, preset, now, unix_ms).unwrap();
        model
    }

    fn fronts(model: &ClientModel) -> Vec<Content> {
        let layout = &model.chat.layout;
        let front = |pane| layout.front_tab(pane).map(|tab| tab.content.clone());
        layout.panes().iter().filter_map(front).collect()
    }

    #[test]
    fn the_channel_holds_every_kind_of_message_and_an_unread_line() {
        let mut model = model("chat");
        let general = ChannelId::from(CH_GENERAL);
        assert_eq!(fronts(&model), [Content::Chat(general.clone())]);
        let kinds: Vec<MessageKind> = model
            .chat
            .messages
            .window(&general)
            .rows()
            .iter()
            .map(|row| row.kind)
            .collect();
        for kind in [
            MessageKind::Default,
            MessageKind::Interactable,
            MessageKind::Activity,
            MessageKind::Unknown,
        ] {
            assert!(kinds.contains(&kind), "{kind:?}");
        }
        let pane = model.chat.layout.active_pane_id();
        model.update_rows(pane, &general, Instant::now());
        let rows = model.rows(pane, &general);
        assert!(rows.iter().any(|row| row.id == RowId::New));
        assert_eq!(model.chat.pending_files(&general).len(), 2);
        assert!(model.chat.composer.reply(&general).is_some());
        assert_eq!(
            model.typing_text(&general).as_deref(),
            Some("mia is typing")
        );
    }

    #[test]
    fn the_other_presets_show_what_they_are_named_for() {
        let direct = model("chat-dm");
        assert_eq!(fronts(&direct), [Content::Chat(CH_DM.into())]);
        let held = direct.chat.messages.window(&CH_DM.into()).rows();
        for kind in [
            MessageKind::CallStarted,
            MessageKind::CallEnded,
            MessageKind::Poke,
        ] {
            assert!(held.iter().any(|row| row.kind == kind), "{kind:?}");
        }
        assert_eq!(fronts(&model("chat-split")).len(), 2);
        let files = model("chat-files");
        let list = &files.chat.file_lists[&ChannelId::from(CH_GENERAL)];
        assert_eq!(list.rows.len(), 5);
        assert_eq!(model("bookmarks").chat.bookmarks.list().len(), 3);
    }

    #[test]
    fn what_happens_by_itself_brings_three_messages_and_a_reaction_that_goes_again() {
        let mut model = model("motion");
        let channel = moving_chat(&model).expect("a chat in front");
        assert_eq!(channel, CH_GENERAL.into());
        assert_eq!(moving_chat(&self::model("chat")), None);
        assert_eq!(moving_chat(&self::model("settings-appearance")), None);
        let mut server = Server::new(1_700_000_000_000);
        let before = model.chat.messages.window(&channel).rows().len();
        let mut seen = Vec::new();
        for (_, scene) in SCENES {
            let event = server.happens(&channel, scene).expect("something happens");
            let _ = model.chat_event(EPOCH, event, Instant::now());
            let rows = model.chat.messages.window(&channel).rows();
            let cheers = rows.last().unwrap().reactions.first().map(|r| r.count);
            seen.push((rows.len() - before, cheers));
        }
        assert_eq!(
            seen,
            [
                (1, None),
                (2, None),
                (3, None),
                (3, Some(1)),
                (3, Some(2)),
                (3, Some(1)),
                (3, None)
            ]
        );
    }

    #[test]
    fn what_a_click_asks_for_is_answered() {
        let heard = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&heard);
        let chat = FixtureChat::new(
            1_700_000_000_000,
            Arc::new(move |epoch, event| sink.lock().unwrap().push((epoch, event))),
        );
        chat.send(
            EPOCH,
            ChatCommand::LoadLatest {
                req_id: 1,
                channel: CH_GENERAL.into(),
            },
        );
        chat.send(
            EPOCH,
            ChatCommand::FetchAttachmentBytes {
                url: PICTURE.into(),
                max_bytes: usize::MAX,
            },
        );
        let heard = heard.lock().unwrap();
        let [
            (
                EPOCH,
                ChatEvent::LatestPage {
                    result: Ok((page, at_start)),
                    ..
                },
            ),
            (
                EPOCH,
                ChatEvent::AttachmentBytes {
                    result: Ok(bytes), ..
                },
            ),
        ] = &heard[..]
        else {
            panic!("{heard:?}");
        };
        assert_eq!((page.len(), *at_start), (PAGE, false));
        assert_eq!(pylon_ui::picture_header(bytes).unwrap().width, 1200);
    }
}
