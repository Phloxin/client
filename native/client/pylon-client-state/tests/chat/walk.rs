//! A long walk of everything that can happen, in an order nobody would choose.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use pylon_call_api::{
    AccountState, CallPhase, CallState, ChangedBy, ClientCommand, ClientEvent, Cue, Directory,
    EventLink, IncomingRing, KeyAction, KeyCombo, NativeSettings, Notice, NotificationRow,
    Presence, RemoteVideo, Rings, Secret, ShareState, SignInError, SoundState, StreamInfo, TileKey,
    VideoSource, WatchState,
};
use pylon_chat_api::{
    AdminAnswer, AdminAsk, Attachment, AttachmentKind, AuthReadyKind, ChannelAdmin,
    ChannelFileEntry, ChatCommand, ChatEvent, Epoch, FileFilter, Group, Message, MessageId,
    MessageKind, NO_SESSION, Overwrite, OverwriteKind, Permissions, Poll, PollAnswer, PollAsk,
    PresenceKind, RegistrationMode, RequestError, Role, Tags, UploadSource,
};
use pylon_client_state::admin::{ChannelDialog, ChannelField, RightState, Tag};
use pylon_client_state::chat::desk::{BookmarkForm, NewFile, Step};
use pylon_client_state::chat::layout::{
    AppShortcut, Content, GroupTab, MAX_PANES, PaneId, Side, TabId,
};
use pylon_client_state::chat::messages::Edge;
use pylon_client_state::files::OpenedFrom;
use pylon_client_state::polls::{EmojiFor, PollEdit, PollField};
use pylon_client_state::profile::ClearAfter;
use pylon_client_state::servers::ServerForm;
use pylon_client_state::{
    Action, AdminAction, ChatAction, ClientModel, ConfirmAction, DeskAction, DesktopRequest,
    FileAction, HostChange, MeAction, OpenMenu, Outcome, Page, PollAction, ServerAction,
    SettingsTab, StoredFiles, TabAction, VideoState, WindowHost,
};

use crate::access::{asks, builtin, role};
use crate::common::{camera, dm_channel, live_share, remote_video, screen};
use crate::polls::{option, poll_limits, poll_message};
use crate::support::*;

const STEPS: usize = 20_000;

/// How long the stage alone waits for a stream once its call is connected.
const STREAMS_COME: Duration = Duration::from_secs(2);

/// xorshift64*
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, bound: u64) -> u64 {
        (self.next() >> 16) % bound
    }

    fn one_in(&mut self, n: u64) -> bool {
        self.below(n) == 0
    }

    fn of<T: Clone>(&mut self, items: &[T]) -> T {
        items[self.below(items.len() as u64) as usize].clone()
    }
}

struct Walk {
    rng: Rng,
    desk: Desk,
    /// Requests the server has not answered, with the session they were asked in.
    open: Vec<(Epoch, ChatCommand)>,
    last_id: u64,
    /// The polls there are: message, channel.
    polls: Vec<(u64, u64)>,
    /// The generation each poll was last shown with in this session.
    shown: BTreeMap<MessageId, u64>,
}

const CHANNELS: [u64; 6] = [GENERAL, GAMES, MIA_DM, GROUP, 300, 999];
const PEOPLE: [u64; 5] = [ME, MIA, ANA, BEN, 9];

impl Walk {
    fn channel(&mut self) -> u64 {
        self.rng.of(&CHANNELS)
    }

    fn person(&mut self) -> u64 {
        self.rng.of(&PEOPLE)
    }

    fn some_message(&mut self) -> u64 {
        1 + self.rng.below(self.last_id + 2)
    }

    fn flip(&mut self) -> bool {
        self.rng.one_in(2)
    }

    fn picture(&mut self) -> Attachment {
        let n = 1 + self.rng.below(5);
        let text = self.rng.one_in(3);
        Attachment {
            id: id(n),
            filename: if text { "a.md".into() } else { "a.png".into() },
            content_type: if text {
                "text/markdown".into()
            } else {
                "image/png".into()
            },
            size: 10,
            url: format!("/files/{n}"),
            share_url: None,
            description: None,
            public: false,
            kind: if text {
                AttachmentKind::File
            } else {
                AttachmentKind::Image
            },
        }
    }

    fn new_message(&mut self, channel: u64) -> Message {
        self.last_id += 1;
        let author = self.person();
        let kind = self.rng.of(&[
            MessageKind::Default,
            MessageKind::Default,
            MessageKind::Default,
            MessageKind::Poke,
            MessageKind::CallStarted,
            MessageKind::CallEnded,
            MessageKind::Interactable,
        ]);
        let mut new = of_kind(kind, channel, self.last_id, author);
        new.timestamp_ms = self.desk.unix_ms;
        if author == ME && self.last_id.is_multiple_of(2) {
            // What the walk sends, so that it is taken for one of its own.
            new.content = "hi".into();
        }
        new.mention_everyone = self.rng.one_in(5);
        if kind == MessageKind::Interactable && !self.rng.one_in(6) {
            let polled = self.poll();
            self.polls.push((self.last_id, channel));
            new = poll_message(channel, self.last_id, author, polled);
            new.timestamp_ms = self.desk.unix_ms;
        } else if self.rng.one_in(4) {
            new.attachments = vec![self.picture()];
        }
        new
    }

    /// A poll as it may stand at any time: news of it come in no order.
    fn poll(&mut self) -> Poll {
        let mut counts = [0, 0].map(|_| self.rng.below(4) as u32);
        counts[1] += 1;
        let mut answers = vec![
            option(1, "a", counts[0]),
            option(2, "b", counts[1]),
            option(3, "c", 0),
        ];
        answers[2].custom = true;
        answers.truncate(2 + self.rng.below(2) as usize);
        let now = self.desk.unix_ms;
        Poll {
            generation: self.rng.below(200),
            question: "q".into(),
            answers,
            multi: self.flip(),
            custom: self.flip(),
            anonymous: self.rng.one_in(4),
            voters: counts[0] + counts[1],
            expires_at_ms: now + self.rng.below(400_000),
            closed_at_ms: self.rng.one_in(8).then_some(now),
            mine: self.flip().then(|| vec![id(1 + self.rng.below(3))]),
        }
    }

    /// A poll there is, by its channel and message, or none that ever was.
    fn a_poll(&mut self) -> (u64, u64) {
        let mut polls = vec![(GENERAL, 9999)];
        polls.extend(
            self.polls
                .last()
                .map(|&(message, channel)| (channel, message)),
        );
        for channel in CHANNELS {
            let window = self.desk.model.chat.messages.window(&id(channel));
            let open = window.rows().iter().filter(|row| {
                let poll = row.poll.as_ref();
                poll.is_some_and(|poll| poll.closed_at_ms.is_none())
            });
            polls.extend(open.filter_map(|row| Some((channel, row.id.as_u64()?))));
        }
        self.rng.of(&polls)
    }

    /// What a user would do next in the dialog, or few polls would ever be sent.
    fn next_of_a_dialog(&self) -> Option<PollAction> {
        let form = &self.desk.model.polls.dialog.as_ref()?.form;
        if form.question.is_empty() {
            return Some(PollAction::Edit(PollEdit::Question("q".into())));
        }
        let empty = form.options.iter().find(|o| o.text.is_empty());
        Some(match empty {
            Some(option) => PollAction::Edit(PollEdit::Option {
                key: option.key,
                text: format!("o{}", option.key),
            }),
            None => PollAction::Save,
        })
    }

    fn poll_action(&mut self) -> Action {
        let front = match self.desk.model.chat.layout.active_tab() {
            Some(tab) => match &tab.content {
                Content::Chat(channel) => channel.clone(),
                _ => id(self.channel()),
            },
            None => id(self.channel()),
        };
        let (channel, message) = self.a_poll();
        let (channel, message) = (id(channel), id(message));
        let answer = id(1 + self.rng.below(3));
        let pane = self.desk.pane();
        if self.desk.model.polls.waiting(&front).is_some() && self.rng.one_in(3) {
            return Action::Chat(ChatAction::Send {
                channel: front,
                text: self.rng.of(&["", "hi"]).to_owned(),
            });
        }
        let asked = self
            .desk
            .model
            .ui
            .confirm
            .as_ref()
            .map(|dialog| &dialog.action);
        let about_a_poll = matches!(
            asked,
            Some(ConfirmAction::ClosePoll { .. } | ConfirmAction::RemovePollOption { .. })
        );
        if about_a_poll && self.flip() {
            return Action::ConfirmDialog;
        }
        if self.flip()
            && let Some(next) = self.next_of_a_dialog()
        {
            return Action::Poll(next);
        }
        let dialog = self.desk.model.polls.dialog.as_ref();
        let mut rows: Vec<u64> = dialog.map_or_else(Vec::new, |dialog| {
            dialog.form.options.iter().map(|o| o.key).collect()
        });
        rows.push(99);
        let key = self.rng.of(&rows);
        Action::Poll(match self.rng.below(26) {
            0 | 1 => PollAction::Open(front),
            2 => PollAction::Edit(PollEdit::Question("q".into())),
            3..=6 => PollAction::Edit(PollEdit::Option {
                key,
                text: self.rng.of(&["a", "b", "c", ""]).into(),
            }),
            7 => PollAction::Edit(self.rng.of(&[
                PollEdit::AddRow,
                PollEdit::RemoveRow(key),
                PollEdit::Custom(true),
                PollEdit::Anonymous(true),
                PollEdit::Left(PollField::Option(key)),
                PollEdit::Enter(PollField::Option(key)),
            ])),
            8 | 9 => PollAction::Save,
            10 if self.rng.one_in(3) => PollAction::Cancel,
            11 if self.rng.one_in(3) => PollAction::Remove(front),
            12 => PollAction::PickEmoji(self.rng.of(&[EmojiFor::Row(key), EmojiFor::Added])),
            13 => PollAction::ChooseEmoji(Some("👍".into())),
            14 => PollAction::OpenAddOption {
                pane,
                channel,
                message,
            },
            15 => PollAction::EditAddOption(self.rng.of(&["a", "d"]).into()),
            16 => PollAction::AddOption,
            17 => PollAction::AskRemoveOption {
                channel,
                message,
                answer,
            },
            10 | 11 | 18 | 19 => {
                let model = &self.desk.model;
                let mut last = self.polls.iter().rev();
                let ours = last.find(|(m, c)| model.can_manage_poll(&id(*c), &id(*m)));
                let (message, channel) = ours.copied().unwrap_or((9999, GENERAL));
                PollAction::AskClose {
                    channel: id(channel),
                    message: id(message),
                }
            }
            20 => PollAction::ShowVoters {
                pane,
                channel,
                message,
                answer,
            },
            21 => PollAction::MoreVoters,
            22 => PollAction::Unvote {
                channel,
                message,
                answer,
            },
            _ => PollAction::Vote {
                channel,
                message,
                answer,
            },
        })
    }

    fn a_tab(&mut self) -> TabId {
        let tabs: Vec<TabId> = self
            .desk
            .model
            .chat
            .layout
            .panes()
            .iter()
            .flat_map(|pane| pane.tabs.clone())
            .chain([TabId(9999)])
            .collect();
        self.rng.of(&tabs)
    }

    fn a_pane(&mut self) -> PaneId {
        let panes = self.desk.model.chat.layout.panes();
        let mut panes: Vec<PaneId> = panes.iter().map(|pane| pane.id).collect();
        panes.push(PaneId(9999));
        self.rng.of(&panes)
    }

    fn error(&mut self) -> RequestError {
        match self.rng.below(3) {
            0 => refused(403, ""),
            1 => refused(429, ""),
            _ => RequestError::NoAnswer("no answer".into()),
        }
    }

    fn call_event(&mut self) -> Outcome {
        let ch = id(self.channel());
        let event = match self.rng.below(16) {
            0 => {
                let online = AccountState::Online {
                    me: id(ME),
                    server: HOST.into(),
                    link: EventLink::Connected,
                };
                let lost = AccountState::Online {
                    me: id(ME),
                    server: HOST.into(),
                    link: EventLink::Reconnecting { attempt: 1 },
                };
                let state = if self.rng.one_in(5) {
                    self.rng.of(&[
                        AccountState::SigningIn,
                        AccountState::SignedOut(None),
                        AccountState::SignedOut(Some(SignInError::Kicked("x".into()))),
                        AccountState::SignedOut(Some(SignInError::WrongPassword)),
                    ])
                } else {
                    self.rng.of(&[online.clone(), online, lost])
                };
                ClientEvent::Account(state)
            }
            1..=3 => {
                let mut dir = (*sample_directory()).clone();
                if self.rng.one_in(12) {
                    dir = Directory::default();
                } else {
                    if self.flip() {
                        dir.channels.push(dm_channel(300, &[ME, BEN]));
                    }
                    if self.rng.one_in(6) {
                        let gone = id(self.channel());
                        dir.channels.retain(|c| c.id != gone);
                    }
                    if self.rng.one_in(8) {
                        dir.clients.remove(&id(MIA));
                    }
                    for who in [ME, MIA, ANA, BEN] {
                        if self.flip() {
                            dir.voice.insert(id(who), voice_info(id(self.channel())));
                        }
                        let presence = self.rng.of(&[
                            Presence::Online,
                            Presence::Away,
                            Presence::DoNotDisturb,
                            Presence::Offline,
                        ]);
                        if let Some(info) = dir.clients.get_mut(&id(who)) {
                            info.presence = presence;
                        }
                    }
                    if self.flip() {
                        dir.streams.push(StreamInfo {
                            key: stream_key(1),
                            owner: id(MIA),
                            channel: ch,
                            viewers: vec![],
                        });
                    }
                }
                ClientEvent::Directory(Arc::new(dir))
            }
            4..=6 => ClientEvent::Call(CallState {
                phase: match self.rng.below(6) {
                    0 => CallPhase::None,
                    1 => CallPhase::Joining { channel: ch },
                    2 | 3 => CallPhase::Connected { channel: ch },
                    4 => CallPhase::Switching {
                        from: ch,
                        to: id(self.channel()),
                    },
                    _ => CallPhase::Reconnecting { channel: ch },
                },
                muted: self.flip(),
                deafened: self.rng.one_in(4),
                ..CallState::default()
            }),
            7 | 8 => {
                let mut videos: Vec<RemoteVideo> = Vec::new();
                for _ in 0..self.rng.below(4) {
                    let source = if self.flip() {
                        VideoSource::Screen
                    } else {
                        VideoSource::Camera
                    };
                    let who = self.rng.of(&[MIA, ANA, BEN]);
                    let watch = self
                        .rng
                        .of(&[WatchState::No, WatchState::Asked, WatchState::Yes]);
                    let video = remote_video(who, source, watch);
                    if videos.iter().all(|held| held.tile != video.tile) {
                        videos.push(video);
                    }
                }
                ClientEvent::Video(videos)
            }
            9 => {
                let deadline_unix_ms = self.desk.unix_ms + self.rng.below(20_000);
                ClientEvent::Rings(Rings {
                    incoming: (0..self.rng.below(2))
                        .map(|_| IncomingRing {
                            channel: id(MIA_DM),
                            caller: id(MIA),
                            deadline_unix_ms,
                        })
                        .collect(),
                    outgoing: None,
                })
            }
            10 => {
                let mut settings = NativeSettings::default();
                settings.interface.call_bar_expanded = self.flip();
                settings.notifications.unread_badge = self.flip();
                for cue in [
                    Cue::SomeoneJoined,
                    Cue::MessageReceived,
                    Cue::ConnectionLost,
                ] {
                    let row = NotificationRow::Sound(cue);
                    let on = self.flip();
                    settings.notifications.os_rows.insert(row, on);
                    let state = self.rng.of(&[SoundState::Off, SoundState::On]);
                    settings.notifications.sounds.insert(row, state);
                }
                ClientEvent::Settings(Arc::new(settings))
            }
            11 => {
                let state = self.rng.of(&[ShareState::Off, ShareState::Starting]);
                if self.flip() {
                    ClientEvent::Share(live_share(Some(1), false))
                } else {
                    ClientEvent::Share(state)
                }
            }
            12 => ClientEvent::LocalTalking(self.flip()),
            13 => ClientEvent::LocalSound(self.flip()),
            14 => ClientEvent::Notice(Notice::MissedCall {
                channel: id(MIA_DM),
                caller: id(MIA),
            }),
            _ => ClientEvent::ChannelChanged {
                from: None,
                to: self.flip().then_some(ch),
                by: self
                    .rng
                    .of(&[ChangedBy::Us, ChangedBy::Moderator, ChangedBy::Recovery]),
            },
        };
        self.desk.event(event)
    }

    /// An answer to something asked, now or in a session that is over. Without one only the time is
    /// told.
    fn answer(&mut self) -> Outcome {
        if self.open.is_empty() {
            return self.desk.wait(0);
        }
        let at = self.rng.below(self.open.len() as u64) as usize;
        let (epoch, command) = self.open.swap_remove(at);
        let fails = self.rng.one_in(5);
        let error = self.error();
        let failed = fails.then(|| error.clone());
        let page = |walk: &mut Self, channel: &pylon_chat_api::ChannelId, up_to: u64| {
            let channel = channel.as_u64().unwrap_or(0);
            let count = walk.rng.below(4);
            let first = up_to.saturating_sub(count).max(1);
            (first..up_to)
                .rev()
                .map(|n| message(channel, n, walk.person()))
                .collect::<Vec<_>>()
        };
        let event = match command {
            ChatCommand::LoadLatest { req_id, channel } => {
                let newest = self.last_id + 1;
                let messages = page(self, &channel, newest);
                let start = self.flip();
                ChatEvent::LatestPage {
                    req_id,
                    result: unless(failed, (messages, start)),
                    channel,
                }
            }
            ChatCommand::LoadOlder {
                req_id,
                channel,
                before,
            } => {
                let messages = page(self, &channel, before.as_u64().unwrap_or(1));
                ChatEvent::OlderPage {
                    req_id,
                    result: unless(failed, (messages, true)),
                    channel,
                    before,
                }
            }
            ChatCommand::LoadNewer {
                req_id,
                channel,
                after,
            } => ChatEvent::NewerPage {
                req_id,
                result: unless(failed, (Vec::new(), true)),
                channel,
                after,
            },
            ChatCommand::LoadAround {
                req_id,
                channel,
                around,
            } => {
                let messages = page(self, &channel, around.as_u64().unwrap_or(1) + 1);
                ChatEvent::AroundPage {
                    req_id,
                    result: unless(failed, (messages, true, true)),
                    channel,
                    around,
                }
            }
            ChatCommand::Poll {
                req_id,
                channel,
                message,
                ask,
            } => ChatEvent::PollDone {
                req_id,
                channel,
                message,
                result: match ask {
                    _ if fails => Err(self.rng.of(&[
                        error,
                        refused(409, "poll_closed"),
                        refused(404, "poll_answer_not_found"),
                    ])),
                    PollAsk::Voters { .. } => Ok(PollAnswer::Voters(vec![id(MIA)])),
                    _ => Ok(PollAnswer::Poll(self.poll())),
                },
            },
            ChatCommand::SendMessage {
                req_id, channel, ..
            }
            | ChatCommand::SendPoll {
                req_id, channel, ..
            } => {
                if fails {
                    ChatEvent::SendFailed {
                        req_id,
                        channel,
                        error,
                    }
                } else {
                    self.last_id += 1;
                    ChatEvent::SendDone {
                        req_id,
                        channel,
                        message_id: id(self.last_id),
                    }
                }
            }
            ChatCommand::Admin { req_id, ask } => {
                let taken = match ask {
                    AdminAsk::Roles => AdminAnswer::Roles(self.roles()),
                    AdminAsk::Groups => AdminAnswer::Groups(vec![self.group()]),
                    AdminAsk::Bans => AdminAnswer::Bans(Vec::new()),
                    AdminAsk::Settings => AdminAnswer::Registration(RegistrationMode::Open),
                    AdminAsk::Invites => AdminAnswer::Invites(Vec::new()),
                    AdminAsk::ResetCode(_) => AdminAnswer::ResetCode {
                        code: pylon_chat_api::Secret::new("abcd".into()),
                        expires_at_ms: self.desk.unix_ms,
                    },
                    _ => AdminAnswer::Done,
                };
                ChatEvent::AdminDone {
                    req_id,
                    result: unless(failed, taken),
                }
            }
            ChatCommand::OpenDm { recipient } => ChatEvent::DmOpened {
                recipient,
                result: unless(failed, id(300)),
            },
            ChatCommand::Poke { client, .. } => ChatEvent::PokeResult {
                client,
                result: if fails { Err(error) } else { Ok(id(MIA_DM)) },
            },
            ChatCommand::ListChannelFiles {
                req_id,
                channel,
                before,
                ..
            } => {
                let file = self.picture();
                let row = ChannelFileEntry {
                    file,
                    message_id: id(1),
                    uploader_id: id(ME),
                    uploaded_at_ms: 0,
                };
                ChatEvent::ChannelFilesPage {
                    req_id,
                    channel,
                    before,
                    result: if fails {
                        Err(error)
                    } else {
                        Ok((vec![row], true))
                    },
                }
            }
            ChatCommand::FetchAttachmentBytes { url, .. } => ChatEvent::AttachmentBytes {
                url,
                result: if fails {
                    Err(error)
                } else {
                    Ok(Arc::from([1_u8]))
                },
            },
            ChatCommand::FetchTextPreview {
                file_id, max_bytes, ..
            } => ChatEvent::TextPreviewLoaded {
                file_id,
                max_bytes,
                result: if fails {
                    Err(error)
                } else {
                    Ok(("a".into(), false))
                },
            },
            ChatCommand::SetFilePublic {
                channel, file_id, ..
            }
            | ChatCommand::DeleteFile { channel, file_id } => ChatEvent::FileOpResult {
                channel,
                file_id,
                result: if fails { Err(error) } else { Ok(()) },
            },
            ChatCommand::Register {
                req_id,
                host,
                username,
                ..
            } => ChatEvent::AccountAuthReady {
                req_id,
                host,
                username,
                refresh_token: pylon_chat_api::Secret::new("t".into()),
                kind: AuthReadyKind::Registered,
            },
            _ => return self.desk.wait(0),
        };
        self.desk.model.chat_event(epoch, event, self.desk.now)
    }

    fn chat_event(&mut self) -> Outcome {
        let ch = id(self.channel());
        let at_unix_ms = self.desk.unix_ms;
        let event = match self.rng.below(16) {
            0 if self.rng.one_in(8) => {
                self.desk.epoch += 1;
                ChatEvent::SessionOpened { me: id(ME) }
            }
            1 if self.rng.one_in(10) => ChatEvent::SessionClosed,
            0..=2 => {
                let map = |walk: &mut Self| {
                    CHANNELS
                        .iter()
                        .map(|&c| (id(c), walk.flip().then(|| id(walk.some_message()))))
                        .collect()
                };
                ChatEvent::ReadyChat {
                    was_resync: self.flip(),
                    read_states: map(self),
                    channel_last_message: map(self),
                    extras: Default::default(),
                    rooms: Vec::new(),
                    server_clock_offset_ms: Some(500),
                }
            }
            3 if self.flip() => {
                let (channel, message) = self.a_poll();
                let poll = self.poll();
                ChatEvent::PollChanged {
                    channel: id(channel),
                    message: id(message),
                    poll,
                }
            }
            3 if self.flip() => {
                let (channel, message) = self.a_poll();
                ChatEvent::PollMine {
                    channel: id(channel),
                    message: id(message),
                    generation: self.rng.below(200),
                    answers: vec![id(1 + self.rng.below(3))],
                }
            }
            3 => ChatEvent::ServerLimits(poll_limits()),
            4 => ChatEvent::MessageDeleted {
                channel: ch,
                message_id: id(self.some_message()),
                last_message_id: None,
            },
            5 => {
                let n = self.some_message();
                let channel = ch.as_u64().unwrap_or(0);
                ChatEvent::MessageUpdated {
                    channel: ch,
                    message: message(channel, n, MIA),
                }
            }
            6 => ChatEvent::ReactionChanged {
                channel: ch,
                message_id: id(self.some_message()),
                emoji: "👍".into(),
                client: id(self.person()),
                added: self.flip(),
            },
            7 => ChatEvent::ReadStateUpdated {
                channel: ch,
                last_acknowledged_message_id: Some(id(self.some_message())),
            },
            8 => ChatEvent::TypingStarted {
                channel: ch,
                client: id(self.person()),
                at_unix_ms,
            },
            9 => ChatEvent::ChannelUpdated {
                channel: ch,
                created: self.flip(),
                last_message_id: None,
            },
            10 => ChatEvent::MemberKicked {
                client: id(self.person()),
                name: "x".into(),
                reason: None,
                at_unix_ms,
            },
            11 => ChatEvent::ExtraChanged {
                client: id(self.person()),
                extra: extra(|e| e.last_seen_ms = Some(at_unix_ms)),
            },
            _ => {
                let channel = self.channel();
                ChatEvent::MessageCreated(self.new_message(channel))
            }
        };
        // Now and then something of the session before comes late.
        let epoch = self.desk.epoch - u64::from(self.desk.epoch > 0 && self.rng.one_in(10));
        self.desk.model.chat_event(epoch, event, self.desk.now)
    }

    fn host_change(&mut self) -> Outcome {
        let change = match self.rng.below(8) {
            0 => HostChange::Video(self.rng.of(&[
                VideoState::Running,
                VideoState::Running,
                VideoState::Restarting,
                VideoState::SafeMode,
            ])),
            1 => HostChange::PictureSize(screen(MIA), (640, 360)),
            2 => HostChange::Notifications(self.flip()),
            3 => HostChange::Idle(Some(Duration::from_secs(self.rng.below(2_000)))),
            4 => HostChange::TwelveHour(self.flip()),
            _ => HostChange::Window(WindowHost {
                minimised: self.rng.one_in(5),
                fullscreen: self.rng.one_in(3),
                focused: self.flip(),
            }),
        };
        self.desk.host(change)
    }

    fn tab_action(&mut self) -> Action {
        let ch = id(self.channel());
        let tab = self.a_tab();
        Action::Tabs(match self.rng.below(17) {
            0..=3 => TabAction::OpenChat(ch),
            4 => TabAction::OpenFiles(ch),
            5 => TabAction::OpenProfile(id(self.person())),
            6 => TabAction::OpenTraffic,
            7 => TabAction::Activate(tab),
            8 => TabAction::Pin(tab),
            9 => TabAction::Close(tab),
            10 => TabAction::CloseOthers(tab),
            11 => TabAction::ClosePane(self.a_pane()),
            12 => TabAction::Reopen,
            13 => TabAction::Move {
                tab,
                pane: self.a_pane(),
                index: self.rng.below(4) as usize,
            },
            14 => TabAction::Split {
                tab,
                side: self
                    .rng
                    .of(&[Side::Left, Side::Right, Side::Top, Side::Bottom]),
            },
            15 => TabAction::Shortcut(self.rng.of(&AppShortcut::ALL)),
            _ => TabAction::SetSplit(self.rng.below(100) as f32 / 100.0),
        })
    }

    fn chat_action(&mut self) -> Action {
        let channel = id(self.channel());
        let message = id(self.some_message());
        let text = self
            .rng
            .of(&["", "hi", "a text that is far too long"])
            .to_owned();
        Action::Chat(match self.rng.below(25) {
            0..=2 => {
                let front = self
                    .desk
                    .model
                    .chat
                    .layout
                    .active_tab()
                    .map(|tab| &tab.content);
                let channel = match front {
                    Some(Content::Chat(shown)) => shown.clone(),
                    _ => channel,
                };
                ChatAction::AtBottom {
                    pane: self.desk.pane(),
                    channel,
                    at_bottom: !self.rng.one_in(4),
                }
            }
            3 => match self.desk.model.chat.messages.divider(&channel) {
                Some(divider) => ChatAction::DividerSeen {
                    channel,
                    after: divider.after,
                },
                None => ChatAction::MarkRead(channel),
            },
            4 => ChatAction::LoadOlder(channel),
            5 => ChatAction::LoadNewer(channel),
            6 => ChatAction::RetryLoad {
                channel,
                edge: self.rng.of(&[Edge::Latest, Edge::Older, Edge::Newer]),
            },
            7 => ChatAction::JumpToUnread(channel),
            8 => ChatAction::JumpToPresent(channel),
            9 => ChatAction::JumpTo { channel, message },
            10 => ChatAction::OpenSearch,
            11 => ChatAction::Search {
                channel,
                query: "m1".into(),
            },
            12 => ChatAction::Reply { channel, message },
            13 => ChatAction::React {
                channel,
                message,
                emoji: "👍".into(),
            },
            14 => ChatAction::StartEdit { channel, message },
            15 => ChatAction::EditLast { channel, text },
            16 => ChatAction::SaveEdit { channel, text },
            17 => ChatAction::AskDelete { channel, message },
            18 => ChatAction::Typed { channel, text },
            19 | 20 => ChatAction::Send { channel, text },
            21 => ChatAction::Attach {
                channel,
                files: vec![NewFile {
                    source: UploadSource::Path(PathBuf::from("a")),
                    name: "a".into(),
                    content_type: "text/plain".into(),
                    size: self.rng.below(1_200),
                }],
            },
            22 => ChatAction::EditFile { channel, file: 1 },
            23 => {
                let sends: Vec<u64> = self.desk.model.chat.sends.keys().copied().collect();
                ChatAction::CancelSend(self.rng.of(&[sends, vec![9999]].concat()))
            }
            _ => ChatAction::Poke {
                client: id(self.person()),
                note: text,
            },
        })
    }

    fn other_action(&mut self) -> Action {
        let channel = id(self.channel());
        let client = id(self.person());
        match self.rng.below(34) {
            0..=2 => Action::Escape,
            3 | 4 => Action::JoinChannel(channel),
            5 => Action::CallUser(client),
            6 => Action::JoinAndWatch { channel, client },
            7 => Action::LeaveCall,
            8 => Action::AnswerRing(id(MIA_DM)),
            9 => Action::DeclineRing(id(MIA_DM)),
            10 => Action::ToggleFullscreen,
            11 => Action::ToggleWindowFullscreen,
            12 => Action::DoubleClickTile(screen(MIA)),
            13 => Action::ClickTile(camera(ANA)),
            14 => Action::FocusClientStream(client),
            15 => Action::ToggleCallBarExpanded,
            16 => Action::OpenSettings(self.rng.of(&[
                SettingsTab::Audio,
                SettingsTab::Notifications,
                SettingsTab::Account,
            ])),
            17 => Action::CloseSettings,
            18 => Action::OpenMenu(self.rng.of(&[
                OpenMenu::Bell,
                OpenMenu::Inbox,
                OpenMenu::ServerMenu,
            ])),
            19 => Action::ConfirmDialog,
            20 => Action::RequestSignOut,
            21 => Action::OpenDirect(client),
            22 => Action::SelectDm(channel),
            23 => Action::SelectStage,
            24 => Action::StartShortcutCapture(AppShortcut::NextTab),
            25 => Action::KeyCaptured(KeyCombo::parse("Alt+Q").unwrap()),
            26 => Action::KeyPressed {
                action: KeyAction::Mute,
                source: pylon_client_state::KeySource::Global,
            },
            27 => Action::Me(match self.rng.below(3) {
                0 => MeAction::SetStatus(PresenceKind::Online),
                1 => MeAction::SaveStatusMessage {
                    text: "x".into(),
                    clear_after: ClearAfter::Keep,
                },
                _ => MeAction::SetName("n".into()),
            }),
            28 => Action::Servers(match self.rng.below(5) {
                0 => ServerAction::OpenDialog(ServerForm::Register),
                1 => ServerAction::Connect("b".into()),
                2 => ServerAction::SaveLogin {
                    form: BookmarkForm {
                        nickname: "a".into(),
                        host: HOST.into(),
                        username: "u".into(),
                    },
                    password: Secret::new("p".into()),
                },
                3 => ServerAction::Register {
                    form: BookmarkForm {
                        nickname: "a".into(),
                        host: HOST.into(),
                        username: "u".into(),
                    },
                    password: Secret::new("long enough".into()),
                    confirm: Secret::new("long enough".into()),
                    invite: String::new(),
                },
                _ => ServerAction::CloseDialog,
            }),
            29 => {
                let key = format!("dm:{MIA_DM}");
                Action::Desk(match self.rng.below(5) {
                    0 => DeskAction::NotificationClicked { key },
                    1 => DeskAction::NotificationGone { key },
                    2 => DeskAction::SendTest,
                    3 => DeskAction::OpenAlert(self.rng.below(20)),
                    _ => DeskAction::OpenNotice(self.rng.below(20)),
                })
            }
            _ => {
                let file = self.picture();
                Action::Files(match self.rng.below(9) {
                    0 => FileAction::OpenImage {
                        channel,
                        message: id(self.some_message()),
                        file: file.id,
                    },
                    1 => FileAction::Open {
                        channel,
                        file,
                        from: self.rng.of(&[OpenedFrom::Feed, OpenedFrom::FilesTab]),
                    },
                    2 => FileAction::StepViewer(self.rng.of(&[Step::Older, Step::Newer])),
                    3 => FileAction::FetchImage { channel, file },
                    4 => FileAction::FetchPreview { channel, file },
                    5 => FileAction::ForgetImage { url: file.url },
                    6 => FileAction::Search {
                        channel,
                        query: "q".into(),
                    },
                    7 => FileAction::Filter {
                        channel,
                        filter: self.rng.of(&[FileFilter::All, FileFilter::Text]),
                    },
                    _ => FileAction::SetPublic {
                        channel,
                        file: file.id,
                        public: self.flip(),
                    },
                })
            }
        }
    }

    fn rights(&mut self) -> Permissions {
        // Bits the client knows and bits it does not.
        Permissions(self.rng.next() & 0x3F_FFFF)
    }

    /// News of the roster, in no order.
    fn roster_event(&mut self) -> Outcome {
        let channel = id(self.channel());
        let tags = |walk: &mut Self| Tags {
            roles: vec![id(1 + walk.rng.below(6))],
            groups: vec![walk.group()],
        };
        let admin = |walk: &mut Self| ChannelAdmin {
            description: None,
            user_limit: 0,
            overwrites: (0..walk.rng.below(3))
                .map(|_| Overwrite {
                    kind: walk.rng.of(&[OverwriteKind::Role, OverwriteKind::User]),
                    id: id(1 + walk.rng.below(6)),
                    allow: walk.rights(),
                    deny: walk.rights(),
                })
                .collect(),
        };
        let event = match self.rng.below(8) {
            0 => ChatEvent::RosterReady {
                tags: PEOPLE.iter().map(|&who| (id(who), tags(self))).collect(),
                channels: CHANNELS.iter().map(|&c| (id(c), admin(self))).collect(),
            },
            1..=3 => ChatEvent::TagsChanged {
                client: id(self.person()),
                tags: tags(self),
            },
            4 | 5 => ChatEvent::ChannelAdminChanged {
                channel,
                admin: admin(self),
            },
            6 => ChatEvent::GroupChanged {
                group: self.group(),
                gone: self.flip(),
            },
            _ => {
                let client = id(self.person());
                self.rng.of(&[
                    ChatEvent::BanLifted(client.clone()),
                    ChatEvent::MemberBanned {
                        client,
                        name: "x".into(),
                        reason: None,
                        at_unix_ms: self.desk.unix_ms,
                    },
                ])
            }
        };
        self.desk.chat(event)
    }

    fn group(&mut self) -> Group {
        Group {
            id: id(40 + self.rng.below(3)),
            name: "g".into(),
            icon: None,
        }
    }

    /// Has the server answer what the roles are, when it was asked in this session.
    fn learn_roles(&mut self) {
        let epoch = self.desk.epoch;
        let asked = self.open.iter().position(|(of, command)| {
            let roles = matches!(
                command,
                ChatCommand::Admin {
                    ask: AdminAsk::Roles,
                    ..
                }
            );
            *of == epoch && roles
        });
        if let Some((_, ChatCommand::Admin { req_id, .. })) = asked.map(|at| self.open.remove(at)) {
            let result = Ok(AdminAnswer::Roles(self.roles()));
            let out = self.desk.chat(ChatEvent::AdminDone { req_id, result });
            self.open.extend(out.chat);
        }
    }

    fn roles(&mut self) -> Vec<Role> {
        let mut roles = builtin();
        if self.rng.one_in(8) {
            roles.clear();
        } else if self.flip() {
            roles[0].permissions = self.rights();
            roles.push(role(5, self.rights(), 20));
        }
        roles
    }

    fn admin_action(&mut self) -> Action {
        let (channel, client) = (id(self.channel()), id(self.person()));
        let field = self.rng.of(&[
            ChannelField::Name,
            ChannelField::Description,
            ChannelField::UserLimit,
        ]);
        let group = id(40 + self.rng.below(3));
        let text = self.rng.of(&["", "7", "far"]).to_owned();
        Action::Admin(match self.rng.below(20) {
            0 => AdminAction::OpenRoles,
            1 => AdminAction::OpenAddChannel {
                after: Some(channel),
            },
            2 => AdminAction::CreateChannel {
                name: text,
                user_limit: "0".into(),
            },
            3 => AdminAction::AskDeleteChannel(channel),
            4 => AdminAction::DeleteChannel,
            5 => AdminAction::ToggleFilter(Tag::Group(group)),
            6 => AdminAction::ClearFilter,
            7 | 8 => AdminAction::OpenEditor { channel, field },
            9 => AdminAction::TypeEditor {
                channel,
                field,
                text,
            },
            10 => AdminAction::SaveEditor { channel, field },
            11 => AdminAction::EditOverwrite {
                channel,
                kind: OverwriteKind::User,
                id: client,
            },
            12 => AdminAction::SetRight {
                right: Permissions::SPEAK,
                state: RightState::Deny,
            },
            13 => AdminAction::SaveOverwrite,
            14 => AdminAction::Ask(AdminAsk::Unban(client)),
            15 => AdminAction::Ask(AdminAsk::ResetCode(client)),
            16 => AdminAction::Ask(AdminAsk::GiveGroup {
                client,
                group,
                give: self.flip(),
            }),
            17 => AdminAction::Ask(AdminAsk::RevokeInvite(id(1))),
            _ => {
                let page = self.rng.of(&[
                    Content::Bans,
                    Content::ServerSettings,
                    Content::ServerSummary,
                    Content::ChannelDetails(channel),
                ]);
                return Action::Tabs(TabAction::Open(page));
            }
        })
    }

    fn step(&mut self) -> Outcome {
        match self.rng.below(17) {
            15 => self.roster_event(),
            16 => {
                let action = self.admin_action();
                self.desk.act(action)
            }
            12.. => {
                let action = self.poll_action();
                self.desk.act(action)
            }
            0..=2 => self.call_event(),
            3..=5 => self.chat_event(),
            6 => self.answer(),
            7 => self.host_change(),
            8 => {
                let action = self.tab_action();
                self.desk.act(action)
            }
            9 => {
                let action = self.chat_action();
                self.desk.act(action)
            }
            10 => {
                let action = self.other_action();
                self.desk.act(action)
            }
            _ => {
                let ms = self.rng.of(&[1, 200, 600, 2_500, 9_000]);
                self.desk.wait(ms)
            }
        }
    }
}

/// The answer, or the reason there is none.
fn unless<T>(failed: Option<RequestError>, answer: T) -> Result<T, RequestError> {
    match failed {
        Some(error) => Err(error),
        None => Ok(answer),
    }
}

fn needs_a_call(command: &ClientCommand) -> bool {
    matches!(
        command,
        ClientCommand::Leave
            | ClientCommand::Ring { .. }
            | ClientCommand::SetPttActive(_)
            | ClientCommand::Watch { .. }
            | ClientCommand::SetViewRoles(_)
            | ClientCommand::StartShare(_)
            | ClientCommand::StopShare
            | ClientCommand::StartCamera
    )
}

fn held_tiles(model: &ClientModel) -> BTreeSet<TileKey> {
    let mut held: BTreeSet<TileKey> = model.core.video.iter().map(|v| v.tile.clone()).collect();
    for (state, source) in [
        (&model.core.share, VideoSource::Screen),
        (&model.core.camera, VideoSource::Camera),
    ] {
        if let (ShareState::Live { .. }, Some(me)) = (state, model.self_id()) {
            held.insert(TileKey {
                client: me.clone(),
                source,
            });
        }
    }
    held
}

fn check_layout(model: &ClientModel) {
    let layout = &model.chat.layout;
    let panes = layout.panes();
    assert!((1..=MAX_PANES).contains(&panes.len()));
    assert!(layout.active_pane().is_some());
    for pane in panes {
        let active = pane.active.expect("a pane has a tab in front");
        assert!(pane.tabs.contains(&active));
        let mut contents = BTreeSet::new();
        for &tab in &pane.tabs {
            let found = layout.tab(tab).expect("a pane's tabs exist");
            assert!(contents.insert(found.content.clone()), "twice in a pane");
            assert_eq!(found.pinned, pane.preview != Some(tab));
            assert!(
                !matches!(found.content, Content::Streams(_)) || layout.is_group_tab(tab),
                "a stage without a call"
            );
        }
    }
    if let Some(group) = layout.connected() {
        let content = |tab: GroupTab| layout.tab(group.tab(tab)).map(|t| t.content.clone());
        assert_eq!(
            content(GroupTab::Chat),
            Some(Content::Chat(group.channel.clone()))
        );
        assert_eq!(
            content(GroupTab::Streams),
            Some(Content::Streams(group.channel.clone()))
        );
    }
    if model.server_host().is_none() {
        assert_eq!(layout.connected(), None, "a call outside a session");
    }
}

fn check_windows(model: &ClientModel) {
    for channel in CHANNELS {
        let window = model.chat.messages.window(&id(channel));
        let ages: Vec<u64> = window.rows().iter().filter_map(|m| m.id.as_u64()).collect();
        assert!(ages.windows(2).all(|pair| pair[0] < pair[1]), "{ages:?}");
        assert!(window.rows().iter().all(|m| m.channel_id == id(channel)));
    }
}

fn check_step(
    walk: &mut Walk,
    before: Instant,
    had_call: bool,
    had_epoch: Option<Epoch>,
    out: &Outcome,
) {
    let now = walk.desk.now;
    let model = &walk.desk.model;
    if !had_call && !model.in_call() {
        for command in &out.commands {
            assert!(!needs_a_call(command), "{command:?} without a call");
        }
    }
    for (epoch, command) in &out.chat {
        let free = matches!(
            command,
            ChatCommand::ProbeServer { .. }
                | ChatCommand::Register { .. }
                | ChatCommand::RecoverPassword { .. }
        );
        if free {
            assert_eq!(*epoch, NO_SESSION);
        } else {
            assert_ne!(*epoch, NO_SESSION);
            let live = [had_epoch, model.chat.messages.epoch()];
            assert!(
                live.contains(&Some(*epoch)),
                "{command:?} for a session that is over"
            );
        }
    }

    let laid_out = model.laid_out();
    let held = held_tiles(model);
    assert!(
        laid_out.iter().all(|tile| held.contains(tile)),
        "{laid_out:?}"
    );
    if model.stage_owner().is_none()
        || model.host.window.minimised
        || model.ui.page != Page::Stage
        || !model.in_call()
    {
        assert!(laid_out.is_empty(), "{laid_out:?}");
    }
    assert!(
        !model.ui.stage_only || model.in_call(),
        "the stage alone without a call"
    );
    if model.ui.stage_only && model.is_connected_call() && model.all_tiles().is_empty() {
        // Only in the first moments of a call, whose streams may still come.
        assert!(
            out.wake_at.is_some_and(|at| at <= now + STREAMS_COME),
            "the stage stays alone without a stream"
        );
        assert!(now - before < STREAMS_COME, "it outlived its time");
    }
    if let Some(at) = out.wake_at {
        assert!(at >= now);
    }

    check_layout(model);
    check_windows(model);
    check_rights(model);
    if model.chat.messages.epoch().is_none() {
        assert!(model.chat.sends.is_empty() || had_epoch.is_none());
        assert!(model.chat.viewer.is_none());
    }
    for channel in CHANNELS {
        let files = model.chat.pending_files(&id(channel));
        let numbers: BTreeSet<u64> = files.iter().map(|file| file.id).collect();
        assert_eq!(numbers.len(), files.len(), "two files with one number");
        assert!(files.len() <= 2, "more files than a message takes");
        if model.is_unread(&id(channel)) {
            assert!(model.chat.messages.epoch().is_some());
        }
    }

    // No poll goes back to an older state, whatever comes late.
    if model.chat.messages.epoch() != had_epoch {
        walk.shown.clear();
    }
    for channel in CHANNELS {
        for row in model.chat.messages.window(&id(channel)).rows() {
            let Some(poll) = &row.poll else { continue };
            let before = walk.shown.insert(row.id.clone(), poll.generation);
            assert!(before.is_none_or(|before| before <= poll.generation));
            let over = poll.expires_at_ms <= walk.desk.unix_ms;
            assert!(poll.closed_at_ms.is_some() || !over || model.chat.messages.epoch().is_none());
        }
        if let Some(waiting) = model.polls.waiting(&id(channel)) {
            assert!(model.chat.messages.epoch().is_some());
            let dialog_limits = model.polls.dialog.as_ref().map(|dialog| dialog.limits);
            let limits = dialog_limits.or(model.poll_limits());
            if let Some(limits) = limits {
                assert!(waiting.form.errors(&limits).is_empty());
            }
        }
    }
    if let Some(dialog) = &model.polls.dialog {
        assert!(
            fronts_of(model).contains(&dialog.channel),
            "a dialog without its chat"
        );
    }

    // The rows of what is on screen, as a view would ask for them.
    let fronts: Vec<_> = model
        .chat
        .layout
        .panes()
        .iter()
        .filter_map(|pane| match &model.chat.layout.front_tab(pane)?.content {
            Content::Chat(channel) => Some((pane.id, channel.clone())),
            _ => None,
        })
        .collect();
    for (pane, channel) in fronts {
        let _ = walk.desk.model.update_rows(pane, &channel, now);
        let shown = walk
            .desk
            .model
            .rows(pane, &channel)
            .iter()
            .filter(|row| row.message().is_some())
            .count();
        let held = walk.desk.model.chat.messages.window(&channel).rows().len();
        assert_eq!(shown, held);
    }
    let _ = walk.desk.model.profile_view(&id(MIA), now);
    let _ = walk.desk.model.window_title();
}

/// Nothing is shown of a channel that is hidden, and nothing is open that needs a right we lack.
fn check_rights(model: &ClientModel) {
    if model.chat.messages.epoch().is_none() {
        assert!(!model.knows_rights() && model.admin.channel_dialog.is_none());
        return;
    }
    let connected = model.chat.layout.connected();
    let layout = &model.chat.layout;
    let roster_here = model.self_id().is_some_and(|me| {
        let clients = &model.core.directory.clients;
        clients.contains_key(me)
    });
    for channel in CHANNELS.map(id) {
        let mut there = model.core.directory.channels.iter();
        if model.sees(&channel) || !there.any(|c| c.id == channel) {
            continue;
        }
        assert!(!model.is_unread(&channel) && !model.can_write_in(&channel));
        let rows = model.channel_rows(Instant::now());
        assert!(rows.iter().all(|row| row.id != channel));
        assert_eq!(model.channel_details(&channel), None);
    }
    let shown = layout.panes().iter().flat_map(|pane| &pane.tabs);
    for tab in shown.filter_map(|&tab| layout.tab(tab)) {
        let of_the_call = connected.is_some_and(|c| c.chat == tab.id || c.streams == tab.id);
        if !model.knows_rights() || !roster_here || of_the_call {
            continue;
        }
        match &tab.content {
            Content::Bans => assert!(model.can_see_bans()),
            Content::ServerSettings => assert!(model.can_manage_server()),
            Content::Chat(channel) | Content::Files(channel) | Content::ChannelDetails(channel) => {
                let mut there = model.core.directory.channels.iter();
                let hidden = there.any(|c| &c.id == channel) && !model.sees(channel);
                assert!(!hidden, "a tab of a hidden channel");
            }
            _ => {}
        }
    }
    match &model.admin.channel_dialog {
        Some(ChannelDialog::Add { .. }) => assert!(model.can_manage_channels()),
        Some(ChannelDialog::Delete(channel)) => assert!(model.can_edit_channel(channel)),
        None => {}
    }
    if !model.can_see_bans() {
        assert!(model.admin.bans.value.is_none() && model.banned_people().is_empty());
    }
}

fn fronts_of(model: &ClientModel) -> Vec<pylon_chat_api::ChannelId> {
    let layout = &model.chat.layout;
    let panes = layout.panes().iter();
    panes
        .filter_map(|pane| match &layout.front_tab(pane)?.content {
            Content::Chat(channel) => Some(channel.clone()),
            _ => None,
        })
        .collect()
}

/// Returns how often the stage was shown, something acknowledged, a notification raised, a session
/// begun or ended, a call there, and the stage alone; and how often a poll was sent, voted on and
/// closed; and how often our rights were known, a channel was hidden by them, a dialog of the
/// administration was open, and the administration was asked for something.
fn walk(seed: u64) -> ([usize; 6], [usize; 3], [usize; 4]) {
    let bookmarks = pylon_client_state::chat::desk::BookmarkFile {
        bookmarks: vec![pylon_chat_api::Bookmark {
            id: "b".into(),
            nickname: "B".into(),
            host: HOST.into(),
            username: "u".into(),
        }],
    };
    let mut walk = Walk {
        rng: Rng(seed),
        desk: Desk::with_files(StoredFiles {
            bookmarks,
            ..StoredFiles::default()
        }),
        open: Vec::new(),
        last_id: 100,
        polls: Vec::new(),
        shown: BTreeMap::new(),
    };
    walk.desk.connect();
    walk.desk.chat(ChatEvent::ServerLimits(poll_limits()));
    let (mut stages, mut acks, mut popups, mut sessions, mut calls) = (0, 0, 0, 0, 0);
    let mut alone = 0;
    let (mut sent, mut voted, mut closed) = (0, 0, 0);
    let (mut known, mut hidden, mut dialogs, mut asked) = (0, 0, 0, 0);
    for step in 0..STEPS {
        // What the walk undoes most often is put back now and then, or little would ever happen.
        if step % 40 == 0 {
            let link = EventLink::Connected;
            walk.desk.account(link);
            if walk.desk.model.chat.messages.epoch().is_none() {
                walk.desk.open_session();
            }
            walk.desk.chat(ChatEvent::ServerLimits(poll_limits()));
            walk.learn_roles();
        }
        let had_call = walk.desk.model.in_call();
        let had_epoch = walk.desk.model.chat.messages.epoch();
        let before = walk.desk.now;
        let out = walk.step();
        check_step(&mut walk, before, had_call, had_epoch, &out);

        stages += usize::from(!walk.desk.model.laid_out().is_empty());
        calls += usize::from(walk.desk.model.in_call());
        alone += usize::from(walk.desk.model.ui.stage_only);
        known += usize::from(walk.desk.model.knows_rights());
        hidden += usize::from(CHANNELS.iter().any(|&c| !walk.desk.model.sees(&id(c))));
        dialogs += usize::from(walk.desk.model.admin.channel_dialog.is_some());
        asked += asks(&out).len();
        sessions += usize::from(walk.desk.model.chat.messages.epoch() != had_epoch);
        for (epoch, command) in out.chat {
            acks += usize::from(matches!(command, ChatCommand::AckRead { .. }));
            sent += usize::from(matches!(command, ChatCommand::SendPoll { .. }));
            if let ChatCommand::Poll { ask, .. } = &command {
                voted += usize::from(matches!(ask, PollAsk::Vote(_)));
                closed += usize::from(*ask == PollAsk::Close);
            }
            walk.open.push((epoch, command));
        }
        if walk.open.len() > 60 {
            walk.open.remove(0);
        }
        popups += out
            .desktop
            .iter()
            .filter(|r| matches!(r, DesktopRequest::Notify(_)))
            .count();
    }
    let polls = [sent, voted, closed];
    let rights = [known, hidden, dialogs, asked];
    (
        [stages, acks, popups, sessions, calls, alone],
        polls,
        rights,
    )
}

#[test]
fn twenty_thousand_steps_in_any_order_keep_what_must_hold() {
    let ([stages, acks, popups, sessions, calls, alone], polls, rights) =
        walk(0x5EED_CAFE_BEEF_7A11);
    // It went where the rules are.
    assert!(stages > 200 && acks > 20 && popups > 50 && sessions > 50 && calls > 2_000);
    assert!(alone > 100, "the stage was alone in {alone} steps");
    let [sent, voted, closed] = polls;
    assert!(
        sent > 5 && voted > 10 && closed > 0,
        "polls sent, voted on, closed: {polls:?}"
    );
    let [known, hidden, dialogs, asked] = rights;
    assert!(
        known > 1_000 && hidden > 200 && dialogs > 50 && asked > 200,
        "rights known, a channel hidden, a dialog open, requests: {rights:?}"
    );
}
