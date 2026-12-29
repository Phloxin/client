use std::collections::BTreeSet;

use pylon_call_api::{ChannelKind, Cue, Directory, NotificationRow};
use pylon_chat_api::{ClientId, MessageKind, NotificationTarget};

use super::super::*;
use super::support::{NOW, channel, directory, id, message};

const DM: u64 = 50;
const GROUP: u64 = 60;
const GENERAL: u64 = 70;

fn known() -> Directory {
    directory(
        vec![
            channel(DM, "", ChannelKind::Direct, &[1, 2]),
            channel(GROUP, "", ChannelKind::Direct, &[1, 2, 3]),
            channel(GENERAL, "general", ChannelKind::Voice, &[]),
        ],
        &[(1, "Me"), (2, "Alice"), (3, "Bob")],
    )
}

/// An owned message as it arrives, changed by a test before it is judged.
#[derive(Clone)]
struct Incoming {
    id: u64,
    channel: u64,
    author: u64,
    kind: ArrivalKind<'static>,
    content: &'static str,
    mentions: Vec<u64>,
    everyone: bool,
    attachments: usize,
    at: Option<u64>,
}

fn incoming() -> Incoming {
    Incoming {
        id: 900,
        channel: DM,
        author: 2,
        kind: ArrivalKind::Default,
        content: "hello **there** <@1>",
        mentions: Vec::new(),
        everyone: false,
        attachments: 0,
        at: Some(NOW - 1000),
    }
}

impl Incoming {
    fn popup_with(
        &self,
        me: Option<u64>,
        directory: &Directory,
        notified: &NotifiedIds,
    ) -> Option<Popup> {
        let me = me.map(id);
        self.arrival(|arrival| {
            message_popup(
                arrival,
                &PopupContext {
                    me: me.as_ref(),
                    directory,
                    now_ms: NOW,
                    notified,
                },
            )
        })
    }

    fn arrival<T>(&self, then: impl FnOnce(&Arrival<'_>) -> T) -> T {
        let mentions: Vec<ClientId> = self.mentions.iter().map(|&m| id(m)).collect();
        then(&Arrival {
            id: Some(&id(self.id)),
            channel: &id(self.channel),
            author: &id(self.author),
            kind: self.kind,
            content: self.content,
            mentions: &mentions,
            mention_everyone: self.everyone,
            attachments: self.attachments,
            timestamp_ms: self.at,
        })
    }

    fn popup(&self) -> Option<Popup> {
        self.popup_with(Some(1), &known(), &NotifiedIds::default())
    }
}

fn dm_row() -> NotificationRow {
    NotificationRow::DirectMessage
}

fn poke_row() -> NotificationRow {
    NotificationRow::Sound(Cue::Poked)
}

fn target(channel: u64, is_dm: bool) -> Option<PopupTarget> {
    Some(PopupTarget {
        channel: id(channel),
        is_dm,
    })
}

fn popup(
    row: NotificationRow,
    key: &str,
    title: &str,
    body: &str,
    to: Option<PopupTarget>,
) -> Popup {
    Popup {
        row,
        key: key.to_owned(),
        title: title.to_owned(),
        body: body.to_owned(),
        target: to,
    }
}

#[test]
fn a_dm_message_gives_the_dm_popup_with_the_author_as_title_and_the_preview_as_body() {
    assert_eq!(
        incoming().popup(),
        Some(popup(
            dm_row(),
            "dm:50",
            "Alice",
            "hello there @Me",
            target(DM, true)
        ))
    );
}

#[test]
fn a_dm_with_only_a_file_reads_sent_a_file() {
    let data = Incoming {
        content: "",
        attachments: 1,
        ..incoming()
    };
    assert_eq!(data.popup().unwrap().body, "Sent a file");
}

#[test]
fn an_activity_card_in_a_dm_gives_the_dm_popup_with_the_alert_text() {
    let mut data = Incoming {
        kind: ArrivalKind::Activity { name: Some("Uno") },
        content: "",
        ..incoming()
    };
    let shown = data.popup().unwrap();
    assert_eq!(shown.row, dm_row());
    assert_eq!(shown.key, "dm:50");
    assert_eq!(shown.title, "Alice");
    assert_eq!(shown.body, "Alice started Uno");
    data.author = 9;
    let unknown = data.popup().unwrap();
    assert_eq!(unknown.title, "Someone");
    assert_eq!(unknown.body, "Someone started Uno");
}

fn poll(question: &'static str) -> Incoming {
    Incoming {
        kind: ArrivalKind::Poll {
            question: Some(question),
        },
        content: "",
        ..incoming()
    }
}

#[test]
fn a_poll_in_a_dm_gives_the_dm_popup_with_the_poll_as_its_body() {
    assert_eq!(
        poll("Where should we eat?").popup(),
        Some(popup(
            dm_row(),
            "dm:50",
            "Alice",
            "Poll: Where should we eat?",
            target(DM, true)
        ))
    );
}

#[test]
fn a_poll_that_comes_without_its_question_still_reads_as_one_and_a_long_one_is_cut() {
    let bare = Incoming {
        kind: ArrivalKind::Poll { question: None },
        content: "",
        ..incoming()
    };
    assert_eq!(bare.popup().unwrap().body, "Poll");
    let question: &'static str = Box::leak("x".repeat(300).into_boxed_str());
    let body = poll(question).popup().unwrap().body;
    assert_eq!(body.chars().count(), 120);
    assert!(body.ends_with('…'));
}

#[test]
fn a_kind_this_program_does_not_know_pops_up_nothing() {
    let quiz = Incoming {
        kind: ArrivalKind::Other,
        content: "",
        ..incoming()
    };
    assert_eq!(quiz.popup(), None);
    let mention = Incoming {
        channel: GENERAL,
        mentions: vec![1],
        ..quiz
    };
    assert_eq!(mention.popup(), None);
}

#[test]
fn a_poll_replying_to_us_in_a_server_channel_gives_the_mention_popup() {
    let data = Incoming {
        channel: GENERAL,
        mentions: vec![1],
        ..poll("Lunch?")
    };
    let shown = data.popup().unwrap();
    assert_eq!(shown.row, NotificationRow::Mention);
    assert_eq!(shown.body, "Poll: Lunch?");
    // Without a mention a poll in a channel stays quiet, as a message does.
    let quiet = Incoming {
        mentions: vec![],
        ..data
    };
    assert_eq!(quiet.popup(), None);
}

#[test]
fn a_dm_that_mentions_us_gives_the_dm_popup_only() {
    let data = Incoming {
        mentions: vec![1],
        everyone: true,
        ..incoming()
    };
    let shown = data.popup().unwrap();
    assert_eq!(shown.row, dm_row());
    assert_eq!(shown.key, "dm:50");
}

#[test]
fn a_group_dm_is_titled_author_in_the_others_and_a_dm_of_two_by_the_author_alone() {
    let data = Incoming {
        channel: GROUP,
        ..incoming()
    };
    let shown = data.popup().unwrap();
    assert_eq!(shown.title, "Alice in Alice, Bob");
    assert_eq!(shown.key, "dm:60");
    let directory = known();
    let me = id(1);
    let name = |n: u64| {
        let found = directory.channels.iter().find(|c| c.id == id(n));
        group_dm_name(found, Some(&me), &directory)
    };
    assert_eq!(name(GROUP).as_deref(), Some("Alice, Bob"));
    assert_eq!(name(DM), None);
    assert_eq!(name(GENERAL), None);
    assert_eq!(name(12), None);
    // The others keep the channel's order.
    let other = super::support::directory(
        vec![channel(61, "", ChannelKind::Direct, &[1, 3, 2])],
        &[(2, "Alice"), (3, "Bobby")],
    );
    assert_eq!(
        group_dm_name(other.channels.first(), Some(&me), &other).as_deref(),
        Some("Bobby, Alice")
    );
}

#[test]
fn a_mention_in_a_server_channel_reads_author_mentioned_you_in_the_channel() {
    let data = Incoming {
        channel: GENERAL,
        mentions: vec![1],
        content: "look <@1>",
        ..incoming()
    };
    assert_eq!(
        data.popup(),
        Some(popup(
            NotificationRow::Mention,
            "mention:70",
            "Alice mentioned you in #general",
            "look @Me",
            target(GENERAL, false)
        ))
    );
}

#[test]
fn everyone_in_a_server_channel_reads_author_mentioned_everyone() {
    let mut data = Incoming {
        channel: GENERAL,
        everyone: true,
        content: "@everyone hi",
        ..incoming()
    };
    let shown = data.popup().unwrap();
    assert_eq!(shown.row, NotificationRow::Mention);
    assert_eq!(shown.title, "Alice mentioned @everyone in #general");
    // Named directly as well: "you".
    data.mentions = vec![1];
    assert_eq!(
        data.popup().unwrap().title,
        "Alice mentioned you in #general"
    );
}

#[test]
fn a_channel_message_that_mentions_someone_else_or_nobody_raises_nothing() {
    let mut data = Incoming {
        channel: GENERAL,
        ..incoming()
    };
    assert_eq!(data.popup(), None);
    data.mentions = vec![3];
    assert_eq!(data.popup(), None);
}

#[test]
fn a_channel_not_known_yet_raises_nothing_but_a_poke_still_pops_up() {
    let empty = directory(vec![], &[(2, "Alice")]);
    let none = NotifiedIds::default();
    let data = incoming();
    assert_eq!(data.popup_with(Some(1), &empty, &none), None);
    let mention = Incoming {
        mentions: vec![1],
        ..data.clone()
    };
    assert_eq!(mention.popup_with(Some(1), &empty, &none), None);
    let poke = Incoming {
        kind: ArrivalKind::Poke,
        content: "",
        ..data
    };
    assert_eq!(
        poke.popup_with(Some(1), &empty, &none).unwrap().row,
        poke_row()
    );
}

#[test]
fn a_poke_reads_author_poked_you_with_its_text_as_body_and_opens_the_dm() {
    let data = Incoming {
        kind: ArrivalKind::Poke,
        content: "wake up",
        ..incoming()
    };
    assert_eq!(
        data.popup(),
        Some(popup(
            poke_row(),
            "poke:50",
            "Alice poked you",
            "wake up",
            target(DM, true)
        ))
    );
    let silent = Incoming {
        content: "",
        ..data
    };
    assert_eq!(silent.popup().unwrap().body, "");
}

#[test]
fn a_poke_more_than_5_s_from_now_stays_quiet() {
    let at = |ms: i64| {
        Incoming {
            kind: ArrivalKind::Poke,
            at: Some(NOW.checked_add_signed(-ms).unwrap()),
            ..incoming()
        }
        .popup()
    };
    let limit = POKE_FRESH_MS as i64;
    assert_eq!(POKE_FRESH_MS, 5000);
    assert_eq!(at(limit).unwrap().row, poke_row());
    assert_eq!(at(limit + 1), None);
    assert_eq!(at(-limit - 1), None, "from the future too");
}

#[test]
fn our_own_messages_raise_nothing() {
    let own = Incoming {
        author: 1,
        ..incoming()
    };
    assert_eq!(own.popup(), None);
    let poke = Incoming {
        kind: ArrivalKind::Poke,
        ..own.clone()
    };
    assert_eq!(poke.popup(), None);
    let mention = Incoming {
        channel: GENERAL,
        mentions: vec![1],
        ..own
    };
    assert_eq!(mention.popup(), None);
    assert_eq!(
        incoming().popup_with(None, &known(), &NotifiedIds::default()),
        None,
        "self not known"
    );
}

#[test]
fn call_messages_never_pop_up() {
    for kind in [ArrivalKind::CallStarted, ArrivalKind::CallEnded] {
        let data = Incoming { kind, ..incoming() };
        assert_eq!(data.popup(), None, "{kind:?}");
        let mention = Incoming {
            channel: GENERAL,
            everyone: true,
            ..data
        };
        assert_eq!(mention.popup(), None, "{kind:?}");
    }
    let unknown = Incoming {
        kind: ArrivalKind::Other,
        ..incoming()
    };
    assert_eq!(unknown.popup(), None);
}

#[test]
fn a_message_older_than_60_s_is_a_replay_and_raises_nothing() {
    let at = |ms: u64| {
        Incoming {
            at: Some(NOW - ms),
            ..incoming()
        }
        .popup()
    };
    assert_eq!(MESSAGE_FRESH_MS, 60_000);
    assert_eq!(at(MESSAGE_FRESH_MS).unwrap().row, dm_row());
    assert_eq!(at(MESSAGE_FRESH_MS + 1), None);
    let undated = Incoming {
        at: None,
        ..incoming()
    };
    assert_eq!(undated.popup(), None);
}

#[test]
fn a_message_already_told_of_raises_nothing_again() {
    let mut notified = NotifiedIds::default();
    let directory = known();
    let shown = |data: &Incoming, notified: &NotifiedIds| {
        data.popup_with(Some(1), &directory, notified).is_some()
    };
    assert!(shown(&incoming(), &notified));
    notified.remember(Some(&id(900)));
    assert!(!shown(&incoming(), &notified));
    let next = Incoming {
        id: 901,
        ..incoming()
    };
    assert!(shown(&next, &notified));
}

#[test]
fn the_newest_200_ids_are_remembered() {
    let mut notified = NotifiedIds::default();
    for i in 0..NOTIFIED_MAX as u64 + 5 {
        notified.remember(Some(&id(i)));
    }
    assert_eq!(NOTIFIED_MAX, 200);
    assert_eq!(notified.len(), NOTIFIED_MAX);
    assert!(!notified.contains(&id(4)));
    assert!(notified.contains(&id(5)));
    // Seeing an id again makes it the newest. "5" is older than "204" by number and newer as
    // text: what goes is what was seen longest ago.
    notified.remember(Some(&id(5)));
    notified.remember(Some(&id(100_000)));
    assert!(notified.contains(&id(5)));
    assert!(!notified.contains(&id(6)));
    notified.remember(None);
    assert_eq!(notified.len(), NOTIFIED_MAX);
}

#[test]
fn reading_a_channel_takes_away_its_dm_mention_and_poke_popups() {
    assert_eq!(
        channel_popup_keys(&id(50)),
        ["dm:50", "mention:50", "poke:50"]
    );
}

#[test]
fn popups_close_for_a_chat_that_comes_on_screen_and_for_all_of_them_on_focus() {
    let mut shown = ShownChats::default();
    let chats = |ids: &[u64]| ids.iter().map(|&n| id(n)).collect::<BTreeSet<_>>();
    assert_eq!(shown.shown(&chats(&[9])), ["dm:9", "mention:9", "poke:9"]);
    assert_eq!(
        shown.shown(&chats(&[9, 10])),
        ["dm:10", "mention:10", "poke:10"]
    );
    assert_eq!(shown.focused().len(), 6);
    assert!(shown.shown(&chats(&[10])).is_empty());
    assert_eq!(shown.shown(&chats(&[9, 10])).len(), 3);
}

#[test]
fn the_messages_of_the_server_become_arrivals_by_their_kind() {
    let kinds = [
        (MessageKind::Default, ArrivalKind::Default),
        (MessageKind::Poke, ArrivalKind::Poke),
        (
            MessageKind::Activity,
            ArrivalKind::Activity { name: Some("Uno") },
        ),
        (
            MessageKind::Interactable,
            ArrivalKind::Poll {
                question: Some("Uno"),
            },
        ),
        (MessageKind::CallStarted, ArrivalKind::CallStarted),
        (MessageKind::CallEnded, ArrivalKind::CallEnded),
        (MessageKind::Unknown, ArrivalKind::Other),
    ];
    for (kind, expected) in kinds {
        let mut held = message(900, DM, 2);
        held.kind = kind;
        held.label = Some("Uno".to_owned());
        assert_eq!(Arrival::from(&held).kind, expected);
    }
}

#[test]
fn the_text_sent_with_a_poll_is_told_apart_from_news() {
    let mut memory = PollMemory::default();
    let note = |memory: &mut PollMemory, data: &Incoming| data.arrival(|a| memory.note(a));
    let sent = poll("Lunch?");
    assert!(!note(&mut memory, &sent));
    let text = Incoming {
        id: 901,
        ..incoming()
    };
    assert!(note(&mut memory, &text));
    for other in [
        Incoming {
            author: 3,
            ..text.clone()
        },
        Incoming {
            channel: GENERAL,
            ..text.clone()
        },
        Incoming {
            at: Some(NOW),
            ..text.clone()
        },
        Incoming {
            kind: ArrivalKind::Poke,
            ..text.clone()
        },
        Incoming {
            id: 900,
            ..text.clone()
        },
    ] {
        assert!(!note(&mut memory, &other));
    }
}

#[test]
fn the_polls_of_the_8_channels_noted_last_are_remembered() {
    let mut memory = PollMemory::default();
    for channel in 1..=LAST_POLLS_MAX as u64 + 1 {
        let data = Incoming {
            channel,
            ..poll("?")
        };
        data.arrival(|a| memory.note(a));
    }
    let mut comment = |channel: u64| {
        let data = Incoming {
            channel,
            id: 901,
            content: "",
            ..incoming()
        };
        data.arrival(|a| memory.note(a))
    };
    assert_eq!(LAST_POLLS_MAX, 8);
    assert!(!comment(1));
    assert!(comment(2));
    assert!(comment(9));
}

#[test]
fn a_ring_names_the_caller_and_the_group_or_a_direct_call() {
    let directory = known();
    let me = id(1);
    let direct = call_popup(&id(DM), &id(2), Some(&me), &directory);
    assert_eq!(
        direct,
        popup(
            NotificationRow::Sound(Cue::IncomingCall),
            "call:50",
            "Alice is calling you",
            "Direct call",
            target(DM, true)
        )
    );
    let group = call_popup(&id(GROUP), &id(2), Some(&me), &directory);
    assert_eq!(group.body, "Alice, Bob");
    assert_eq!(call_popup_key(&id(GROUP)), "call:60");
}

#[test]
fn the_server_and_channel_events_have_their_own_keys_and_words() {
    let lost = connection_lost_popup("Lab");
    assert_eq!(
        (&*lost.key, &*lost.title, &*lost.body),
        (CONNECTION_KEY, "Connection lost", "Reconnecting to Lab…")
    );
    assert_eq!(lost.row, NotificationRow::Sound(Cue::ConnectionLost));
    let kicked = removed_popup("Lab", false);
    assert_eq!(
        (&*kicked.key, &*kicked.title),
        ("server:removed", "You were kicked from Lab")
    );
    assert_eq!(kicked.row, NotificationRow::Sound(Cue::YouKickedServer));
    let banned = removed_popup("", true);
    assert_eq!(banned.title, "You were banned from the server");
    assert_eq!(banned.row, NotificationRow::Sound(Cue::YouWereBanned));
    let joined = joined_channel_popup("Bob", "general");
    assert_eq!(
        (&*joined.key, &*joined.title),
        ("channel-join", "Bob joined general")
    );
    assert_eq!(joined.row, NotificationRow::Sound(Cue::SomeoneJoined));
    let stream = stream_popup(&id(3), "Bob");
    assert_eq!(
        (&*stream.key, &*stream.title),
        ("stream:3", "Bob started streaming")
    );
    assert_eq!(stream.row, NotificationRow::Sound(Cue::StreamStarted));
    for popup in [lost, kicked, banned, joined, stream] {
        assert_eq!(popup.target, None);
    }
}

#[test]
fn a_click_opens_only_what_came_from_the_server_we_are_on() {
    let held = NotificationTarget {
        server: "a".to_owned(),
        channel_id: id(50),
        is_dm: true,
    };
    assert_eq!(click_destination(Some(&held), Some("a")), target(DM, true));
    assert_eq!(click_destination(Some(&held), Some("b")), None);
    assert_eq!(click_destination(Some(&held), None), None);
    assert_eq!(click_destination(None, Some("a")), None);
}
