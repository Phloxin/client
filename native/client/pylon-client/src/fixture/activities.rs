//! Activities of the built-in fixtures: what can be played, the rooms that are open, the messages they
//! wrote, and what the server and the rooms' sessions answer.

use std::time::Duration;

use pylon_activities_api::{
    ActivityCard, ActivityCardEnded, ActivityCatalogItem, ActivityProtocolSupport, ActivityResult,
    ActivityRoom, ActivityRoomClosed, ActivityRoomUpdate, RoomFailure, RoomId, RoomStatus,
};
use pylon_chat_api::{ChatEvent, ClientId, Message, MessageKind};
use pylon_client_state::{
    Action, ActivityAction, ActivityEffect, ActivityEvent,
    activities::{EmbedKey, FullscreenTarget, RoomFacts, WATCH_TOGETHER},
};

use super::{
    CLIENT_ANA, CLIENT_BEN, CLIENT_ME, CLIENT_MIA,
    chat::{MINUTE, Seed, text},
    office::CLIENT_OTTER,
    presets::{CLIENT_BRISK, CLIENT_WREN},
    world::{CH_LINKS, CH_PLAY, CH_PLAYED},
};

const SECOND: u64 = 1000;
const PLAY_FIRST: u64 = 40_000;
const PLAYED_FIRST: u64 = 40_100;
/// The scoreboard of six.
#[cfg(test)]
pub(super) const SCORES_MESSAGE: u64 = PLAYED_FIRST + 1;
/// The message with a video of YouTube, and nothing else.
pub(super) const VIDEO_MESSAGE: u64 = 39_401;

pub(super) const POKER: &str = "room-poker";
pub(super) const WATCH: &str = "room-watch";
pub(super) const CHESS: &str = "room-chess";
pub(super) const BOARD: &str = "room-board";
/// Of an activity this client cannot draw.
pub(super) const GOLF: &str = "room-golf";

pub(super) fn room_id(id: &str) -> RoomId {
    RoomId::new(id).expect("a room's id is not empty")
}

fn catalogue() -> Vec<ActivityCatalogItem> {
    [
        ("blackjack", "Blackjack", 1, 7),
        ("chess", "Chess", 2, 2),
        ("codewords", "Codewords", 4, 0),
        ("connect4", "Connect Four", 2, 2),
        ("uno", "Crazy Eights", 2, 10),
        ("lucky_seven", "Lucky Seven", 2, 8),
        ("poker", "Poker", 2, 9),
        ("tic_tac_toe", "Tic-Tac-Toe", 2, 2),
        (WATCH_TOGETHER, "Watch Together", 1, 0),
        ("whiteboard", "Whiteboard", 1, 0),
    ]
    .map(|(id, name, min_clients, max_clients)| ActivityCatalogItem {
        id: id.into(),
        name: name.into(),
        min_clients,
        max_clients,
    })
    .into()
}

/// An open room: its id, what is played in it, its creator, how long ago it was opened and who is in it.
struct Open(&'static str, &'static str, u64, u64, &'static [u64]);

const OPEN: [Open; 4] = [
    Open(
        POKER,
        "poker",
        CLIENT_ANA,
        64 * MINUTE + 32 * SECOND,
        &[
            CLIENT_ANA,
            CLIENT_MIA,
            CLIENT_BEN,
            CLIENT_OTTER,
            CLIENT_BRISK,
            CLIENT_WREN,
            CLIENT_ME,
        ],
    ),
    Open(
        WATCH,
        WATCH_TOGETHER,
        CLIENT_ME,
        21 * MINUTE + 7 * SECOND,
        &[CLIENT_MIA, CLIENT_ANA, CLIENT_ME],
    ),
    Open(
        CHESS,
        "chess",
        CLIENT_MIA,
        4 * MINUTE + 12 * SECOND,
        &[CLIENT_MIA],
    ),
    Open(BOARD, "whiteboard", CLIENT_ME, 38 * SECOND, &[]),
];

fn people(of: &[u64]) -> Vec<ClientId> {
    of.iter().map(|&client| client.into()).collect()
}

fn name_of(activity: &str) -> String {
    let listed = catalogue().into_iter().find(|listed| listed.id == activity);
    listed.map_or_else(|| activity.to_owned(), |listed| listed.name)
}

fn rooms(now_ms: u64) -> Vec<ActivityRoom> {
    let room = |Open(id, activity, creator, ago, clients): Open| ActivityRoom {
        id: room_id(id),
        channel_id: CH_PLAY.into(),
        activity_id: activity.into(),
        creator: creator.into(),
        clients: people(clients),
        opened_at: now_ms - ago,
        detail: (activity == WATCH_TOGETHER)
            .then(|| "How a mast is put up, from the first bolt to the last light".into()),
    };
    OPEN.into_iter().map(room).collect()
}

/// The message a room writes.
fn card(
    (channel, id, author): (u64, u64, u64),
    at_ms: u64,
    (room, activity): (&str, &str),
    ended: Option<ActivityCardEnded>,
) -> Message {
    let mut message = text(channel, id, author, at_ms, "");
    let name = name_of(activity);
    message.kind = MessageKind::Activity;
    message.label = Some(name.clone());
    message.activity = Some(ActivityCard {
        room_id: room_id(room),
        activity_id: activity.into(),
        name,
        ended,
    });
    message
}

/// The cards of the rooms that are open.
pub(super) fn open(now_ms: u64) -> Vec<Message> {
    let asks = text(
        CH_PLAY,
        PLAY_FIRST,
        CLIENT_BEN,
        now_ms - 70 * MINUTE,
        "Anyone up for a round tonight?",
    );
    let cards = (1..)
        .zip(OPEN)
        .map(|(n, Open(room, activity, by, ago, _))| {
            let of = (CH_PLAY, PLAY_FIRST + n, by);
            card(of, now_ms - ago, (room, activity), None)
        });
    std::iter::once(asks).chain(cards).collect()
}

/// The cards of rooms that are over: with scores below 0, with people only, with something to say about
/// it, and one nobody came to.
pub(super) fn ended(now_ms: u64) -> Vec<Message> {
    let over = |minutes, participants: &[u64], scores: &[(u64, i64)], summary: Option<&str>| {
        let results = scores.iter().map(|&(client, score)| ActivityResult {
            client_id: client.into(),
            score,
        });
        ActivityCardEnded {
            duration_ms: minutes * MINUTE + 9 * SECOND,
            participants: people(participants),
            results: (!scores.is_empty()).then(|| results.collect()),
            summary: summary.map(str::to_owned),
        }
    };
    let scores = [
        (CLIENT_MIA, -325),
        (CLIENT_ANA, 1_240),
        (CLIENT_BEN, 85),
        (CLIENT_ME, 410),
        (CLIENT_OTTER, 0),
        (CLIENT_BRISK, -1_410),
    ];
    let everybody = scores.map(|(client, _)| client);
    let of = |n: u64, author| (CH_PLAYED, PLAYED_FIRST + n, author);
    let at = |minutes| now_ms - minutes * MINUTE;
    vec![
        text(CH_PLAYED, PLAYED_FIRST, CLIENT_ANA, at(200), "Cards first?"),
        card(
            of(1, CLIENT_ANA),
            at(190),
            ("room-1", "poker"),
            Some(over(74, &everybody, &scores, None)),
        ),
        card(
            of(2, CLIENT_ME),
            at(100),
            ("room-2", "chess"),
            Some(over(18, &[CLIENT_ME, CLIENT_MIA, CLIENT_WREN], &[], None)),
        ),
        card(
            of(3, CLIENT_MIA),
            at(70),
            ("room-3", WATCH_TOGETHER),
            Some(over(41, &everybody[..5], &[], Some("3 videos"))),
        ),
        card(
            of(4, CLIENT_BEN),
            at(12),
            ("room-4", "connect4"),
            Some(over(1, &[], &[], None)),
        ),
    ]
}

/// What happens by itself where things move, each with its time since the start: people come to the
/// board one by one and together, and go, a film ends, and the board is over.
pub(super) fn happenings(now_ms: u64) -> Vec<(Duration, Vec<ChatEvent>)> {
    let is = |room: &str, clients: &[u64]| {
        ChatEvent::ActivityRoomUpdated(ActivityRoomUpdate {
            room_id: room_id(room),
            channel_id: CH_PLAY.into(),
            clients: people(clients),
            detail: None,
        })
    };
    let everybody = [CLIENT_ANA, CLIENT_BEN, CLIENT_MIA, CLIENT_OTTER];
    let ends = ActivityCardEnded {
        duration_ms: MINUTE,
        participants: people(&everybody),
        results: None,
        summary: None,
    };
    let of = (CH_PLAY, PLAY_FIRST + OPEN.len() as u64, CLIENT_ME);
    let over = card(of, now_ms - 38 * SECOND, (BOARD, "whiteboard"), Some(ends));
    let at = Duration::from_secs;
    vec![
        (at(4), vec![is(BOARD, &everybody[..1])]),
        (at(5), vec![is(BOARD, &everybody[..3])]),
        (at(6), vec![is(BOARD, &everybody)]),
        (at(7), vec![is(CHESS, &[CLIENT_MIA, CLIENT_ANA])]),
        (at(8), vec![is(WATCH, &[CLIENT_MIA])]),
        (
            at(9),
            vec![
                ChatEvent::MessageUpdated {
                    channel: CH_PLAY.into(),
                    message: over,
                },
                ChatEvent::ActivityRoomClosed(ActivityRoomClosed {
                    room_id: room_id(BOARD),
                    channel_id: CH_PLAY.into(),
                }),
            ],
        ),
    ]
}

/// What the server and a room's session say to something the model asks for.
pub(super) fn answer(effect: ActivityEffect) -> Vec<ActivityEvent> {
    match effect {
        ActivityEffect::LoadCatalogue { req_id } => vec![ActivityEvent::Catalogue {
            req_id,
            result: Ok(catalogue()),
        }],
        ActivityEffect::JoinRoom { req_id, room } => vec![
            ActivityEvent::Joined {
                req_id,
                room: room.id.clone(),
                result: Ok(()),
            },
            session(&room.id, facts(RoomStatus::Joined)),
        ],
        ActivityEffect::AddVideo { req_id, .. } => vec![ActivityEvent::VideoAdded {
            req_id,
            result: Ok(()),
        }],
        _ => Vec::new(),
    }
}

pub(super) fn facts(status: RoomStatus) -> RoomFacts {
    RoomFacts {
        status,
        busy: false,
        close_reason: None,
        failure: (status == RoomStatus::Failed).then_some(RoomFailure::NoEndpoint),
    }
}

fn session(room: &RoomId, facts: RoomFacts) -> ActivityEvent {
    ActivityEvent::Session {
        room: room.clone(),
        facts,
    }
}

impl Seed<'_> {
    /// The server has activities, and these rooms are open.
    pub(super) fn has_activities(&mut self, unix_ms: u64) {
        self.chat_event(ChatEvent::ActivitySupport(ActivityProtocolSupport {
            activities: Some(vec![1]),
        }));
        self.has_rooms(unix_ms);
    }

    /// These rooms are open, whether or not we could join one.
    pub(super) fn has_rooms(&mut self, unix_ms: u64) {
        for room in rooms(unix_ms) {
            self.chat_event(ChatEvent::ActivityRoomOpened(room));
        }
    }

    pub(super) fn activity(&mut self, action: ActivityAction) {
        self.act(Action::Activity(action));
    }

    pub(super) fn join(&mut self, room: &str) {
        self.activity(ActivityAction::Join(room_id(room)));
    }

    /// The session of a room is this now.
    pub(super) fn session(&mut self, room: &str, facts: RoomFacts) {
        self.activity_event(session(&room_id(room), facts));
    }

    /// We are in a room of an activity that is newer than this client.
    pub(super) fn plays_golf(&mut self, unix_ms: u64) {
        self.chat_event(ChatEvent::ActivityRoomOpened(ActivityRoom {
            id: room_id(GOLF),
            channel_id: CH_PLAY.into(),
            activity_id: "mini_golf".into(),
            creator: CLIENT_ME.into(),
            clients: people(&[CLIENT_ME, CLIENT_BEN]),
            opened_at: unix_ms - MINUTE,
            detail: None,
        }));
        self.join(GOLF);
    }

    /// We are in a Watch Together room of the chat with the video.
    pub(super) fn watches_in_links(&mut self) {
        let id = "room-links";
        self.chat_event(ChatEvent::ActivityRoomOpened(ActivityRoom {
            id: room_id(id),
            channel_id: CH_LINKS.into(),
            activity_id: WATCH_TOGETHER.into(),
            creator: CLIENT_ME.into(),
            clients: people(&[CLIENT_ME, CLIENT_MIA]),
            opened_at: 0,
            detail: None,
        }));
        self.join(id);
    }

    /// The video among the links plays in its card.
    pub(super) fn plays_video(&mut self) {
        let pane = self.model.chat.layout.active_pane_id();
        let embed = Self::video();
        self.activity(ActivityAction::PlayInline { pane, embed });
    }

    pub(super) fn pops_out_video(&mut self) {
        self.plays_video();
        self.activity(ActivityAction::PopOutInline);
    }

    /// This fills its window.
    pub(super) fn fills(&mut self, target: FullscreenTarget) {
        self.activity(ActivityAction::ToggleFullscreen(target));
    }

    /// The video of YouTube among the links.
    pub(super) fn video() -> EmbedKey {
        EmbedKey {
            channel: CH_LINKS.into(),
            message: VIDEO_MESSAGE.into(),
            index: 0,
        }
    }
}
