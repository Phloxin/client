//! Events and what the interface saw, in; state and commands out.

use pylon_chat_api::{
    ChannelId, ChatCommand, ChatEvent, Epoch, Message, MessageKind, NO_SESSION, RequestError,
};

use super::support::*;
use crate::chat::messages::{
    ChatMessages, ChatNotice, ChatOutput, Edge, JumpMode, LoadKind, Marker,
};

/// A model signed in as client 1, with channels `a` and `b` known and the window focused.
struct Rig {
    chat: ChatMessages,
    epoch: Epoch,
}

/// The one command of an output, which must be a load: its request number and cursor.
fn load(out: &ChatOutput) -> (u64, &'static str, ChannelId, Option<u64>) {
    let loads: Vec<_> = out
        .commands
        .iter()
        .filter_map(|command| match command {
            ChatCommand::LoadLatest { req_id, channel } => {
                Some((*req_id, "latest", channel.clone(), None))
            }
            ChatCommand::LoadOlder {
                req_id,
                channel,
                before,
            } => Some((*req_id, "older", channel.clone(), before.as_u64())),
            ChatCommand::LoadNewer {
                req_id,
                channel,
                after,
            } => Some((*req_id, "newer", channel.clone(), after.as_u64())),
            ChatCommand::LoadAround {
                req_id,
                channel,
                around,
            } => Some((*req_id, "around", channel.clone(), around.as_u64())),
            _ => None,
        })
        .collect();
    assert_eq!(loads.len(), 1, "one load in {:?}", out.commands);
    loads[0].clone()
}

fn acks(out: &ChatOutput) -> Vec<(ChannelId, Option<u64>)> {
    out.commands
        .iter()
        .filter_map(|command| match command {
            ChatCommand::AckRead {
                channel,
                last_message_id,
            } => Some((
                channel.clone(),
                last_message_id.as_ref().and_then(|n| n.as_u64()),
            )),
            _ => None,
        })
        .collect()
}

fn refused(status: u16) -> RequestError {
    RequestError::Refused {
        status,
        code: "x".to_owned(),
        message: "no".to_owned(),
    }
}

impl Rig {
    fn new() -> Self {
        let mut rig = Self {
            chat: ChatMessages::new(),
            epoch: 3,
        };
        rig.send(ChatEvent::SessionOpened { me: client(1) });
        rig.chat.set_known_channels(set(&[a(), b()]));
        rig.chat.set_focused(true);
        rig
    }

    fn send(&mut self, event: ChatEvent) -> ChatOutput {
        self.chat.handle(self.epoch, event)
    }

    fn ready(
        &mut self,
        was_resync: bool,
        read: &[(ChannelId, Option<u64>)],
        last: &[(ChannelId, Option<u64>)],
    ) -> ChatOutput {
        self.send(ChatEvent::ReadyChat {
            was_resync,
            read_states: cursor_map(read),
            channel_last_message: cursor_map(last),
            extras: Default::default(),
            rooms: Vec::new(),
            server_clock_offset_ms: None,
        })
    }

    fn open(&mut self, channel: ChannelId) -> ChatOutput {
        self.chat.set_chats(set(&[channel]), None)
    }

    fn created(&mut self, message: Message) -> ChatOutput {
        self.send(ChatEvent::MessageCreated(message))
    }

    fn latest(&mut self, req_id: u64, channel: ChannelId, page: Vec<Message>) -> ChatOutput {
        let end = page.len() < 50;
        self.send(ChatEvent::LatestPage {
            req_id,
            channel,
            result: Ok((page, end)),
        })
    }

    fn older(&mut self, req_id: u64, before: u64, page: Vec<Message>) -> ChatOutput {
        let end = page.len() < 50;
        self.send(ChatEvent::OlderPage {
            req_id,
            channel: a(),
            before: id(before),
            result: Ok((page, end)),
        })
    }

    fn newer(&mut self, req_id: u64, after: u64, page: Vec<Message>) -> ChatOutput {
        let end = page.len() < 50;
        self.send(ChatEvent::NewerPage {
            req_id,
            channel: a(),
            after: id(after),
            result: Ok((page, end)),
        })
    }

    fn around(&mut self, req_id: u64, around: u64, page: Vec<Message>) -> ChatOutput {
        let end = page.len() < 50;
        self.send(ChatEvent::AroundPage {
            req_id,
            channel: a(),
            around: id(around),
            result: Ok((page, end, end)),
        })
    }

    /// Chat `a` on screen with its newest page `from..=to`.
    fn loaded(from: u64, to: u64) -> Self {
        let mut rig = Self::new();
        rig.ready(false, &[], &[(a(), Some(to))]);
        let (req, ..) = load(&rig.open(a()));
        rig.latest(req, a(), page(&a(), from, to));
        rig
    }

    /// Chat `a` read up to `read`, opened on its newest page `from..=to`: it has a divider.
    fn unread(read: u64, from: u64, to: u64) -> Self {
        let mut rig = Self::new();
        rig.ready(false, &[(a(), Some(read))], &[(a(), Some(to))]);
        let (req, ..) = load(&rig.open(a()));
        rig.latest(req, a(), page(&a(), from, to));
        assert!(rig.chat.marker(&a()).is_some());
        rig
    }

    fn held(&self) -> Vec<u64> {
        ids(self.chat.window(&a()).rows())
    }
}

#[test]
fn a_chat_on_screen_loads_its_newest_page() {
    let mut rig = Rig::new();
    let (req, kind, channel, _) = load(&rig.open(a()));
    assert_eq!((kind, channel), ("latest", a()));
    assert_eq!(rig.chat.window(&a()).loading(), Some(LoadKind::Latest));
    rig.latest(req, a(), page(&a(), 100, 149));
    assert_eq!(rig.held(), range(100, 149));
    assert_eq!(rig.chat.window(&a()).loading(), None);
    assert!(!rig.chat.window(&a()).at_start());
    // Naming it again asks for nothing.
    assert!(rig.open(a()).commands.is_empty());
}

#[test]
fn the_joined_voice_channel_is_kept_live_only_while_no_chat_is_on_screen() {
    let mut rig = Rig::new();
    let out = rig.chat.set_chats(set(&[]), Some(&b()));
    assert_eq!(load(&out).2, b());
    assert_eq!(*rig.chat.live_chats(), set(&[b()]));
    let out = rig.chat.set_chats(set(&[a()]), Some(&b()));
    assert_eq!(load(&out).2, a());
    assert_eq!(*rig.chat.live_chats(), set(&[a()]));
}

#[test]
fn a_session_that_opens_loads_the_chats_already_named() {
    let mut chat = ChatMessages::new();
    assert!(chat.set_chats(set(&[a()]), None).commands.is_empty());
    let out = chat.handle(1, ChatEvent::SessionOpened { me: client(1) });
    assert_eq!(load(&out).2, a());
    assert_eq!(chat.epoch(), Some(1));
}

/// One of every event this part of the model reads, about chat `a`.
fn every_event(req_id: u64) -> Vec<ChatEvent> {
    let rows = || Ok((page(&a(), 1, 3), true));
    vec![
        ChatEvent::SessionClosed,
        ChatEvent::ReadyChat {
            was_resync: true,
            read_states: cursor_map(&[(a(), Some(1))]),
            channel_last_message: cursor_map(&[(a(), Some(999))]),
            extras: Default::default(),
            rooms: Vec::new(),
            server_clock_offset_ms: None,
        },
        ChatEvent::ChannelUpdated {
            channel: a(),
            created: false,
            last_message_id: Some(id(999)),
        },
        ChatEvent::LatestPage {
            req_id,
            channel: a(),
            result: rows(),
        },
        ChatEvent::OlderPage {
            req_id,
            channel: a(),
            before: id(100),
            result: rows(),
        },
        ChatEvent::NewerPage {
            req_id,
            channel: a(),
            after: id(149),
            result: rows(),
        },
        ChatEvent::AroundPage {
            req_id,
            channel: a(),
            around: id(2),
            result: Ok((page(&a(), 1, 3), true, true)),
        },
        ChatEvent::MessageCreated(msg(&a(), 999)),
        ChatEvent::MessageUpdated {
            channel: a(),
            message: by(&a(), 149, 9),
        },
        ChatEvent::MessageDeleted {
            channel: a(),
            message_id: id(149),
            last_message_id: Some(id(148)),
        },
        ChatEvent::ReactionChanged {
            channel: a(),
            message_id: id(149),
            emoji: "👍".to_owned(),
            client: client(2),
            added: true,
        },
        ChatEvent::ReactionFailed {
            channel: a(),
            message_id: id(149),
            emoji: "👍".to_owned(),
            added: false,
            error: refused(403),
        },
        ChatEvent::ReactorsLoaded {
            channel: a(),
            message_id: id(149),
            emoji: "👍".to_owned(),
            expected_count: 1,
            result: Ok(vec![client(2)]),
        },
        ChatEvent::ReadStateUpdated {
            channel: a(),
            last_acknowledged_message_id: Some(id(5)),
        },
        ChatEvent::TypingStarted {
            channel: a(),
            client: client(2),
            at_unix_ms: 1,
        },
    ]
}

#[test]
fn events_of_another_epoch_change_nothing() {
    let mut rig = Rig::loaded(100, 149);
    // A request left out, so that a page of another epoch could be mistaken for its answer.
    let (req, ..) = load(&rig.chat.load_older(&a()));
    let before = format!("{:?}", rig.chat);
    for epoch in [2, 4, NO_SESSION] {
        for event in every_event(req) {
            let out = rig.chat.handle(epoch, event);
            assert!(out.commands.is_empty() && out.notices.is_empty());
            assert_eq!(format!("{:?}", rig.chat), before, "epoch {epoch}");
        }
    }
}

#[test]
fn the_live_epoch_is_that_of_the_last_session_opened() {
    let mut rig = Rig::loaded(100, 149);
    // A late opening of an older session changes nothing.
    rig.chat
        .handle(2, ChatEvent::SessionOpened { me: client(7) });
    assert_eq!(rig.chat.epoch(), Some(3));
    assert_eq!(rig.chat.me(), Some(&client(1)));
    assert_eq!(rig.held(), range(100, 149));
    let out = rig
        .chat
        .handle(4, ChatEvent::SessionOpened { me: client(7) });
    assert_eq!(rig.chat.epoch(), Some(4));
    assert!(rig.held().is_empty(), "the old session's rows are gone");
    assert_eq!(load(&out).1, "latest");
    rig.chat.handle(4, ChatEvent::SessionClosed);
    assert_eq!(rig.chat.epoch(), None);
    // Neither the session that closed nor an older one comes back.
    for epoch in [3, 4] {
        rig.chat
            .handle(epoch, ChatEvent::SessionOpened { me: client(7) });
        assert_eq!(rig.chat.epoch(), None);
    }
}

#[test]
fn a_superseded_answer_and_an_unknown_one_change_nothing() {
    let mut rig = Rig::loaded(100, 149);
    let (older, ..) = load(&rig.chat.load_older(&a()));
    let (jump, ..) = load(&rig.chat.jump_to(&a(), &id(20), JumpMode::Message));
    let before = format!("{:?}", rig.chat);
    rig.older(older, 100, page(&a(), 50, 99));
    rig.latest(jump, a(), page(&a(), 1, 3));
    rig.older(jump + 100, 100, page(&a(), 50, 99));
    assert_eq!(format!("{:?}", rig.chat), before);
    rig.around(jump, 20, page(&a(), 1, 49));
    assert_eq!(rig.held(), range(1, 49));
    // The same answer twice is one answer.
    let before = format!("{:?}", rig.chat);
    rig.around(jump, 20, page(&a(), 1, 3));
    assert_eq!(format!("{:?}", rig.chat), before);
}

#[test]
fn paging_asks_once_at_a_time_and_a_failed_edge_waits_for_a_retry() {
    let mut rig = Rig::loaded(100, 149);
    assert!(rig.chat.window(&a()).wants_older());
    let (req, _, _, before) = load(&rig.chat.load_older(&a()));
    assert_eq!(before, Some(100));
    assert!(rig.chat.load_older(&a()).commands.is_empty());
    rig.send(ChatEvent::OlderPage {
        req_id: req,
        channel: a(),
        before: id(100),
        result: Err(refused(500)),
    });
    assert_eq!(rig.chat.window(&a()).error(), Some(Edge::Older));
    assert!(!rig.chat.window(&a()).wants_older());
    let (req, ..) = load(&rig.chat.retry(&a(), Edge::Older));
    assert_eq!(rig.chat.window(&a()).error(), None);
    rig.older(req, 100, page(&a(), 90, 99));
    assert_eq!(rig.held(), range(90, 149));
    assert!(rig.chat.window(&a()).at_start());
}

#[test]
fn a_load_with_nothing_live_meanwhile_is_not_caught_up() {
    let mut rig = Rig::new();
    let (req, ..) = load(&rig.open(a()));
    assert!(
        rig.latest(req, a(), page(&a(), 100, 149))
            .commands
            .is_empty()
    );
}

#[test]
fn a_live_message_during_a_load_pages_forward_until_a_page_is_empty() {
    let mut rig = Rig::new();
    let (req, ..) = load(&rig.open(a()));
    rig.created(msg(&a(), 160));
    let out = rig.latest(req, a(), page(&a(), 100, 149));
    let (req, kind, _, after) = load(&out);
    assert_eq!((kind, after), ("newer", Some(160)));
    // Catching up is not a load that others wait for.
    assert_eq!(rig.chat.window(&a()).loading(), None);
    let out = rig.newer(req, 160, page(&a(), 161, 162));
    let (req, _, _, after) = load(&out);
    assert_eq!(after, Some(162));
    assert!(rig.newer(req, 162, Vec::new()).commands.is_empty());
    let mut expected = range(100, 149);
    expected.extend(range(160, 162));
    assert_eq!(rig.held(), expected);
}

#[test]
fn catching_up_stops_after_three_rounds() {
    let mut rig = Rig::new();
    let (req, ..) = load(&rig.open(a()));
    rig.created(msg(&a(), 160));
    let mut out = rig.latest(req, a(), page(&a(), 100, 149));
    for next in 160..163 {
        let (req, _, _, after) = load(&out);
        assert_eq!(after, Some(next));
        out = rig.newer(req, next, page(&a(), next + 1, next + 1));
    }
    assert!(out.commands.is_empty());
}

#[test]
fn a_full_catch_up_page_asks_for_the_newest_page_instead() {
    let mut rig = Rig::new();
    let (req, ..) = load(&rig.open(a()));
    rig.created(msg(&a(), 160));
    let out = rig.latest(req, a(), page(&a(), 100, 149));
    let (req, ..) = load(&out);
    let out = rig.newer(req, 160, page(&a(), 161, 210));
    assert_eq!(load(&out).1, "latest");
    assert!(!rig.held().contains(&161));
}

#[test]
fn an_empty_channel_with_a_message_missed_during_the_load_asks_for_the_newest_page_again() {
    let mut rig = Rig::new();
    let (req, ..) = load(&rig.open(a()));
    rig.created(msg(&a(), 5));
    rig.send(ChatEvent::MessageDeleted {
        channel: a(),
        message_id: id(5),
        last_message_id: None,
    });
    let out = rig.latest(req, a(), Vec::new());
    assert_eq!(load(&out).1, "latest");
}

#[test]
fn a_failed_first_load_marks_the_edge_and_a_failed_refresh_the_newer_edge_and_says_so() {
    let mut rig = Rig::new();
    let (req, ..) = load(&rig.open(a()));
    let fail = |req_id| ChatEvent::LatestPage {
        req_id,
        channel: a(),
        result: Err(refused(500)),
    };
    let out = rig.send(fail(req));
    assert!(out.notices.is_empty());
    assert_eq!(rig.chat.window(&a()).error(), Some(Edge::Latest));
    let (req, ..) = load(&rig.chat.retry(&a(), Edge::Latest));
    rig.latest(req, a(), page(&a(), 1, 3));
    let (req, ..) = load(&rig.chat.retry(&a(), Edge::Latest));
    let out = rig.send(fail(req));
    assert_eq!(rig.chat.window(&a()).error(), Some(Edge::Newer));
    assert_eq!(
        out.notices.iter().map(ChatNotice::text).collect::<Vec<_>>(),
        ["Couldn't load the latest messages."]
    );
}

#[test]
fn a_jump_to_a_message_not_held_loads_around_it_and_lands() {
    let mut rig = Rig::loaded(100, 149);
    let (req, kind, _, around) = load(&rig.chat.jump_to(&a(), &id(20), JumpMode::Message));
    assert_eq!((kind, around), ("around", Some(20)));
    assert_eq!(rig.chat.window(&a()).loading(), Some(LoadKind::Jump));
    assert!(rig.chat.landing(&a()).is_none());
    rig.around(req, 20, page(&a(), 1, 50));
    let landing = rig.chat.landing(&a()).expect("a landing").clone();
    assert_eq!((landing.message, landing.replaced), (id(20), true));
    assert!(!rig.chat.window(&a()).at_latest());
    rig.chat.landed(&a(), landing.nonce + 1);
    assert!(rig.chat.landing(&a()).is_some());
    rig.chat.landed(&a(), landing.nonce);
    assert!(rig.chat.landing(&a()).is_none());
}

#[test]
fn a_jump_to_a_message_held_lands_without_asking() {
    let mut rig = Rig::loaded(100, 149);
    let out = rig.chat.jump_to(&a(), &id(120), JumpMode::Message);
    assert!(out.commands.is_empty());
    assert!(!rig.chat.landing(&a()).expect("a landing").replaced);
}

#[test]
fn a_jump_to_a_deleted_message_says_so_unless_it_is_where_the_unread_part_starts() {
    let mut rig = Rig::loaded(100, 149);
    let (req, ..) = load(&rig.chat.jump_to(&a(), &id(20), JumpMode::Message));
    let out = rig.around(req, 20, page(&a(), 30, 49));
    assert_eq!(out.notices, [ChatNotice::JumpTargetGone]);
    assert_eq!(rig.held(), range(100, 149));
    assert_eq!(rig.chat.window(&a()).loading(), None);
    let (req, ..) = load(&rig.chat.jump_to(&a(), &id(20), JumpMode::Unread));
    let out = rig.around(req, 20, page(&a(), 30, 49));
    assert!(out.notices.is_empty());
    assert_eq!(rig.held(), range(30, 49));
    assert!(rig.chat.landing(&a()).is_some());
}

#[test]
fn a_jump_into_a_channel_we_cannot_open_says_so() {
    let mut rig = Rig::loaded(100, 149);
    let out = rig.chat.jump_to(&chan(9), &id(20), JumpMode::Message);
    assert_eq!(out.notices, [ChatNotice::JumpChannelClosed]);
    assert!(out.commands.is_empty());
    for (status, notice) in [
        (404, ChatNotice::JumpChannelClosed),
        (500, ChatNotice::JumpFailed(refused(500))),
    ] {
        let (req, ..) = load(&rig.chat.jump_to(&a(), &id(20), JumpMode::Message));
        let out = rig.send(ChatEvent::AroundPage {
            req_id: req,
            channel: a(),
            around: id(20),
            result: Err(refused(status)),
        });
        assert_eq!(out.notices, [notice]);
        assert!(out.commands.is_empty());
    }
}

#[test]
fn a_jump_into_a_chat_not_yet_live_loads_its_newest_page_when_it_comes_to_nothing() {
    let mut rig = Rig::new();
    let out = rig.chat.jump_to(&a(), &id(20), JumpMode::Message);
    let (req, ..) = load(&out);
    // The chat coming on screen leaves the jump to bring its own window.
    assert!(rig.open(a()).commands.is_empty());
    let out = rig.around(req, 20, Vec::new());
    assert_eq!(out.notices, [ChatNotice::JumpTargetGone]);
    assert_eq!(load(&out).1, "latest");
}

#[test]
fn a_jump_that_dropped_a_newest_page_loads_it_again_when_it_fails() {
    let mut rig = Rig::new();
    let (first, ..) = load(&rig.open(a()));
    let (jump, ..) = load(&rig.chat.jump_to(&a(), &id(20), JumpMode::Message));
    // The dropped page is not taken.
    rig.latest(first, a(), page(&a(), 100, 149));
    assert!(rig.held().is_empty());
    let out = rig.send(ChatEvent::AroundPage {
        req_id: jump,
        channel: a(),
        around: id(20),
        result: Err(refused(500)),
    });
    assert_eq!(load(&out).1, "latest");
}

#[test]
fn leaving_the_screen_drops_rows_short_of_the_present_and_reopening_loads_the_newest_page() {
    let mut rig = Rig::loaded(100, 149);
    let (req, ..) = load(&rig.chat.jump_to(&a(), &id(20), JumpMode::Message));
    rig.around(req, 20, page(&a(), 1, 50));
    let out = rig.open(b());
    assert_eq!(load(&out).2, b());
    assert!(rig.held().is_empty());
    assert!(rig.chat.landing(&a()).is_none());
    assert_eq!(load(&rig.open(a())).1, "latest");
}

#[test]
fn leaving_the_screen_cancels_a_jump_and_keeps_rows_at_the_present() {
    let mut rig = Rig::loaded(100, 149);
    let (req, ..) = load(&rig.chat.jump_to(&a(), &id(20), JumpMode::Message));
    rig.open(b());
    assert_eq!(rig.chat.window(&a()).loading(), None);
    rig.around(req, 20, page(&a(), 1, 50));
    assert_eq!(rig.held(), range(100, 149));
}

#[test]
fn a_resync_loads_the_live_chats_again_and_drops_the_rest() {
    let mut rig = Rig::loaded(100, 149);
    rig.created(msg(&b(), 500));
    let out = rig.ready(true, &[], &[(a(), Some(149))]);
    let (req, kind, channel, _) = load(&out);
    assert_eq!((kind, channel), ("latest", a()));
    assert!(rig.chat.window(&b()).rows().is_empty());
    assert_eq!(
        rig.held(),
        range(100, 149),
        "shown until the answer is here"
    );
    // 149 was deleted while the connection was lost.
    rig.latest(req, a(), page(&a(), 99, 148));
    assert_eq!(rig.held(), range(99, 148));
}

#[test]
fn what_was_said_while_the_connection_was_lost_gets_a_divider_in_a_chat_that_was_caught_up() {
    let mut rig = Rig::loaded(100, 149);
    rig.ready(false, &[(a(), Some(149))], &[(a(), Some(149))]);
    rig.chat.set_at_bottom(7, &a(), true);
    assert!(rig.chat.marker(&a()).is_none());
    rig.ready(true, &[(a(), Some(149))], &[(a(), Some(152))]);
    assert_eq!(
        rig.chat.marker(&a()),
        Some(&Marker {
            after: id(149),
            seen: false
        })
    );
}

#[test]
fn an_unread_chat_gets_its_divider_and_is_acked_once_it_is_seen_at_the_bottom() {
    let mut rig = Rig::new();
    let (req, ..) = load(&rig.open(a()));
    rig.latest(req, a(), page(&a(), 100, 149));
    assert!(rig.chat.divider(&a()).is_none(), "no cursor yet");
    let out = rig.ready(false, &[(a(), Some(120))], &[(a(), Some(149))]);
    assert!(out.commands.is_empty());
    let divider = rig.chat.divider(&a()).expect("a divider");
    assert_eq!((divider.after, divider.first), (id(120), Some(id(121))));
    assert!(!divider.seen && !divider.starts_above);
    assert!(rig.chat.set_at_bottom(7, &a(), true).commands.is_empty());
    let out = rig.chat.marker_seen(&a(), &id(120));
    assert_eq!(acks(&out), [(a(), Some(149))]);
    assert!(rig.chat.unread_channels().is_empty());
}

#[test]
fn a_report_of_the_bottom_does_not_count_while_the_rows_stop_short_of_the_present() {
    let mut rig = Rig::loaded(100, 149);
    rig.chat.set_at_bottom(7, &a(), true);
    let (req, ..) = load(&rig.chat.jump_to(&a(), &id(20), JumpMode::Message));
    rig.around(req, 20, page(&a(), 1, 50));
    assert!(acks(&rig.chat.set_at_bottom(7, &a(), true)).is_empty());
    assert!(acks(&rig.created(msg(&a(), 160))).is_empty());
    assert!(rig.chat.window(&a()).missed_live());
    assert!(rig.chat.cursors().is_unread(&a()));
}

#[test]
fn a_report_of_the_bottom_is_forgotten_when_the_rows_are_replaced() {
    let mut rig = Rig::loaded(100, 149);
    rig.ready(false, &[(a(), Some(149))], &[(a(), Some(149))]);
    rig.chat.set_at_bottom(7, &a(), true);
    let (req, ..) = load(&rig.chat.jump_to(&a(), &id(20), JumpMode::Message));
    // A short page is the whole channel, so it reaches the present.
    rig.around(req, 20, page(&a(), 1, 40));
    assert!(acks(&rig.created(msg(&a(), 160))).is_empty());
    let out = rig.chat.set_at_bottom(7, &a(), true);
    assert_eq!(acks(&out), [(a(), Some(160))]);
}

#[test]
fn a_message_at_the_bottom_of_a_focused_chat_is_acked_as_it_arrives_and_so_is_a_delete() {
    let mut rig = Rig::loaded(100, 149);
    rig.ready(false, &[(a(), Some(149))], &[(a(), Some(149))]);
    rig.chat.set_at_bottom(7, &a(), true);
    assert_eq!(acks(&rig.created(msg(&a(), 160))), [(a(), Some(160))]);
    let out = rig.send(ChatEvent::MessageDeleted {
        channel: a(),
        message_id: id(160),
        last_message_id: Some(id(149)),
    });
    assert_eq!(acks(&out), [(a(), Some(149))]);
    rig.chat.set_focused(false);
    assert!(acks(&rig.created(msg(&a(), 161))).is_empty());
    assert_eq!(
        rig.chat.marker(&a()),
        Some(&Marker {
            after: id(149),
            seen: false
        })
    );
}

#[test]
fn a_channel_not_known_to_exist_is_not_acked() {
    let mut rig = Rig::loaded(100, 149);
    rig.ready(false, &[(a(), Some(100))], &[(a(), Some(149))]);
    rig.chat.set_known_channels(set(&[b()]));
    let out = rig.chat.set_at_bottom(7, &a(), true);
    assert!(acks(&out).is_empty());
    assert_eq!(rig.held(), range(100, 149), "what is held of it stays");
}

#[test]
fn mark_as_read_acks_at_once_wherever_the_list_is() {
    let mut rig = Rig::unread(120, 100, 149);
    let out = rig.chat.mark_read(&a());
    assert_eq!(acks(&out), [(a(), Some(149))]);
    assert!(rig.chat.marker(&a()).is_none());
    assert!(acks(&rig.chat.mark_read(&a())).is_empty());
}

#[test]
fn another_devices_reading_moves_our_cursor() {
    let mut rig = Rig::loaded(100, 149);
    rig.ready(false, &[(a(), Some(120))], &[(a(), Some(149))]);
    rig.send(ChatEvent::ReadStateUpdated {
        channel: a(),
        last_acknowledged_message_id: Some(id(149)),
    });
    assert!(rig.chat.unread_channels().is_empty());
}

#[test]
fn sending_puts_the_divider_away_and_goes_back_to_the_present() {
    let mut rig = Rig::unread(120, 100, 149);
    let out = rig.chat.prepare_send(&a());
    assert!(out.commands.is_empty());
    assert!(rig.chat.marker(&a()).is_none());
    let (req, ..) = load(&rig.chat.jump_to(&a(), &id(20), JumpMode::Message));
    rig.around(req, 20, page(&a(), 1, 50));
    assert_eq!(load(&rig.chat.prepare_send(&a())).1, "latest");
    // The newest page is already on its way.
    assert!(rig.chat.prepare_send(&a()).commands.is_empty());
}

#[test]
fn sending_cancels_a_jump_still_on_its_way() {
    let mut rig = Rig::loaded(100, 149);
    let (req, ..) = load(&rig.chat.jump_to(&a(), &id(20), JumpMode::Message));
    assert!(rig.chat.prepare_send(&a()).commands.is_empty());
    assert_eq!(rig.chat.window(&a()).loading(), None);
    rig.around(req, 20, page(&a(), 1, 50));
    assert_eq!(rig.held(), range(100, 149));
}

#[test]
fn a_mention_by_somebody_else_makes_a_channel_wait_until_it_is_deleted() {
    let mut rig = Rig::new();
    rig.ready(false, &[(b(), Some(1))], &[(b(), Some(1))]);
    let dm = |_: &ChannelId| false;
    rig.created(msg(&b(), 10));
    assert_eq!(rig.chat.waiting_count(dm), 0);
    let mut own = by(&b(), 11, 1);
    own.mention_everyone = true;
    rig.created(own);
    assert_eq!(rig.chat.waiting_count(dm), 0);
    let mut mention = msg(&b(), 12);
    mention.mentions = vec![client(1)];
    rig.created(mention);
    assert_eq!(rig.chat.waiting_count(dm), 1);
    rig.send(ChatEvent::MessageDeleted {
        channel: b(),
        message_id: id(12),
        last_message_id: Some(id(11)),
    });
    assert_eq!(rig.chat.waiting_count(dm), 0);
    assert_eq!(rig.chat.waiting_count(|_| true), 1);
}

#[test]
fn our_typing_is_told_to_a_channel_once_in_ten_seconds() {
    let mut rig = Rig::new();
    let out = rig.chat.typed(&a(), 1_000);
    assert!(matches!(out.commands[..], [ChatCommand::SendTyping { .. }]));
    assert!(rig.chat.typed(&a(), 10_999).commands.is_empty());
    assert_eq!(rig.chat.typed(&a(), 11_000).commands.len(), 1);
}

#[test]
fn a_message_ends_its_authors_typing_but_a_call_or_activity_notice_does_not() {
    let mut rig = Rig::new();
    let typing = |rig: &mut Rig| {
        rig.send(ChatEvent::TypingStarted {
            channel: a(),
            client: client(2),
            at_unix_ms: 1_000,
        });
    };
    typing(&mut rig);
    for kind in [
        MessageKind::CallStarted,
        MessageKind::CallEnded,
        MessageKind::Activity,
    ] {
        rig.created(Message {
            kind,
            ..msg(&a(), 10)
        });
        assert_eq!(rig.chat.typing_in(&a()), [client(2)], "{kind:?}");
    }
    rig.created(msg(&a(), 11));
    assert!(rig.chat.typing_in(&a()).is_empty());
    typing(&mut rig);
    assert_eq!(rig.chat.next_typing_expiry(), Some(11_000));
    assert!(rig.chat.expire_typing(11_000));
    assert!(rig.chat.typing_in(&a()).is_empty());
}

fn reactions(rig: &Rig, n: u64) -> Vec<(u32, bool, usize, bool)> {
    rig.chat
        .window(&a())
        .message(&id(n))
        .map(|m| {
            m.reactions
                .iter()
                .map(|r| (r.count, r.me, r.reactors.len(), r.reactors_loaded))
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn a_toggle_shows_at_once_the_echo_changes_nothing_and_a_refusal_undoes_it() {
    let mut rig = Rig::loaded(100, 149);
    let out = rig.chat.toggle_reaction(&a(), &id(149), "👍");
    assert!(matches!(
        out.commands[..],
        [ChatCommand::ToggleReaction { add: true, .. }]
    ));
    assert_eq!(reactions(&rig, 149), [(1, true, 1, true)]);
    let revision = rig.chat.window(&a()).revision();
    rig.send(ChatEvent::ReactionChanged {
        channel: a(),
        message_id: id(149),
        emoji: "👍".to_owned(),
        client: client(1),
        added: true,
    });
    assert_eq!(rig.chat.window(&a()).revision(), revision);
    let failed = |added| ChatEvent::ReactionFailed {
        channel: a(),
        message_id: id(149),
        emoji: "👍".to_owned(),
        added,
        error: refused(403),
    };
    let out = rig.send(failed(true));
    assert!(reactions(&rig, 149).is_empty());
    assert_eq!(out.notices[0].text(), "Failed to add reaction: no");
    // A refused removal brings it back.
    rig.chat.toggle_reaction(&a(), &id(149), "👍");
    let out = rig.chat.toggle_reaction(&a(), &id(149), "👍");
    assert!(matches!(
        out.commands[..],
        [ChatCommand::ToggleReaction { add: false, .. }]
    ));
    let out = rig.send(failed(false));
    assert_eq!(reactions(&rig, 149), [(1, true, 1, true)]);
    assert_eq!(out.notices[0].text(), "Failed to remove reaction: no");
}

#[test]
fn a_refusal_of_a_toggle_since_taken_back_changes_nothing() {
    let mut rig = Rig::loaded(100, 149);
    rig.chat.toggle_reaction(&a(), &id(149), "👍");
    rig.chat.toggle_reaction(&a(), &id(149), "👍");
    rig.send(ChatEvent::ReactionFailed {
        channel: a(),
        message_id: id(149),
        emoji: "👍".to_owned(),
        added: true,
        error: refused(403),
    });
    assert!(reactions(&rig, 149).is_empty());
}

/// The server may read a page after a reaction whose event comes after the page.
#[test]
fn a_live_reaction_the_page_has_counted_already_is_not_counted_twice() {
    for (page_has, added, names) in [
        (vec![chip("👍", 1, false, &[])], true, vec![client(2)]),
        (vec![chip("👍", 1, false, &[])], false, vec![client(3)]),
        (
            vec![chip("👍", 2, true, &[])],
            true,
            vec![client(1), client(2)],
        ),
    ] {
        let mut rig = Rig::new();
        rig.ready(false, &[], &[(a(), Some(149))]);
        let (req_id, ..) = load(&rig.open(a()));
        let mut newest = msg(&a(), 149);
        newest.reactions = page_has.clone();
        rig.send(ChatEvent::LatestPage {
            req_id,
            channel: a(),
            result: Ok((vec![newest], true)),
        });
        let out = rig.send(ChatEvent::ReactionChanged {
            channel: a(),
            message_id: id(149),
            emoji: "👍".to_owned(),
            client: client(2),
            added,
        });
        let [ChatCommand::FetchReactors { expected_count, .. }] = out.commands[..] else {
            panic!("{:?}", out.commands);
        };
        rig.send(ChatEvent::ReactorsLoaded {
            channel: a(),
            message_id: id(149),
            emoji: "👍".to_owned(),
            expected_count,
            result: Ok(names),
        });
        let was = &page_has[0];
        assert_eq!(
            reactions(&rig, 149),
            [(was.count, was.me, was.count as usize, true)],
            "as the page has it"
        );
    }
}

#[test]
fn a_reaction_before_the_reload_takes_nothing_else_of_the_page_away() {
    let mut rig = Rig::loaded(100, 149);
    let out = rig.ready(true, &[(a(), Some(149))], &[(a(), Some(149))]);
    let (req_id, ..) = load(&out);
    rig.send(ChatEvent::ReactionChanged {
        channel: a(),
        message_id: id(149),
        emoji: "👍".to_owned(),
        client: client(2),
        added: true,
    });
    let mut newest = msg(&a(), 149);
    newest.content = "edited".to_owned();
    newest.reactions = vec![chip("🎉", 3, false, &[])];
    let out = rig.send(ChatEvent::LatestPage {
        req_id,
        channel: a(),
        result: Ok((vec![newest], true)),
    });
    let window = rig.chat.window(&a());
    let row = window.message(&id(149)).unwrap();
    assert_eq!(row.content, "edited");
    let chips: Vec<_> = row.reactions.iter().map(|r| (&*r.emoji, r.count)).collect();
    assert_eq!(chips, [("🎉", 3), ("👍", 1)]);
    // Whether the page was read before the reaction or after it is asked.
    assert!(matches!(
        out.commands[..],
        [ChatCommand::FetchReactors {
            expected_count: 1,
            ..
        }]
    ));
}

#[test]
fn of_three_toggles_the_failure_of_the_last_shows_what_the_second_left() {
    let mut rig = Rig::loaded(100, 149);
    let toggle = |rig: &mut Rig| rig.chat.toggle_reaction(&a(), &id(149), "👍");
    let told = |added| ChatEvent::ReactionChanged {
        channel: a(),
        message_id: id(149),
        emoji: "👍".to_owned(),
        client: client(1),
        added,
    };
    for _ in 0..3 {
        toggle(&mut rig);
    }
    // The news of the first two does not flicker through what was asked for last.
    rig.send(told(true));
    assert_eq!(reactions(&rig, 149).len(), 1);
    rig.send(told(false));
    assert_eq!(reactions(&rig, 149).len(), 1);
    rig.send(ChatEvent::ReactionFailed {
        channel: a(),
        message_id: id(149),
        emoji: "👍".to_owned(),
        added: true,
        error: refused(403),
    });
    assert!(reactions(&rig, 149).is_empty());
}

#[test]
fn reactors_are_asked_for_once_and_again_only_after_a_failure_or_a_moved_count() {
    let mut rig = Rig::loaded(100, 149);
    // Long after the page came, so that a live reaction is surely not in its counts.
    rig.chat.expire_typing(60_000);
    let mut reacted = msg(&a(), 149);
    reacted.reactions = vec![chip("👍", 2, false, &[])];
    let update = |message| ChatEvent::MessageUpdated {
        channel: a(),
        message,
    };
    rig.send(update(reacted.clone()));
    let fetch = |rig: &mut Rig| {
        rig.chat
            .load_reactors(&a(), &id(149), "👍")
            .commands
            .iter()
            .filter_map(|c| match c {
                ChatCommand::FetchReactors { expected_count, .. } => Some(*expected_count),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let loaded = |expected_count, result| ChatEvent::ReactorsLoaded {
        channel: a(),
        message_id: id(149),
        emoji: "👍".to_owned(),
        expected_count,
        result,
    };
    assert_eq!(fetch(&mut rig), [2]);
    assert_eq!(fetch(&mut rig), [] as [u32; 0]);
    // A failed fetch is asked for again.
    rig.send(loaded(2, Err(refused(500))));
    assert_eq!(fetch(&mut rig), [2]);
    // The count moved while it was out: the names are not taken.
    rig.send(ChatEvent::ReactionChanged {
        channel: a(),
        message_id: id(149),
        emoji: "👍".to_owned(),
        client: client(5),
        added: true,
    });
    rig.send(loaded(2, Ok(vec![client(2), client(3)])));
    assert_eq!(reactions(&rig, 149), [(3, false, 1, false)]);
    assert_eq!(fetch(&mut rig), [3]);
    rig.send(loaded(3, Ok(vec![client(2), client(3), client(5)])));
    assert_eq!(reactions(&rig, 149), [(3, false, 3, true)]);
    assert_eq!(fetch(&mut rig), [] as [u32; 0]);
    // An edit comes without names; those loaded stay.
    reacted.content = "edited".to_owned();
    reacted.reactions = vec![chip("👍", 3, false, &[])];
    rig.send(update(reacted));
    assert_eq!(reactions(&rig, 149), [(3, false, 3, true)]);
    let row = rig.chat.window(&a()).message(&id(149)).expect("held");
    assert_eq!(row.content, "edited");
}

#[test]
fn a_missed_call_stays_marked_through_an_update_and_a_newest_page() {
    let mut rig = Rig::loaded(100, 140);
    let call = |n| Message {
        kind: MessageKind::CallStarted,
        ..msg(&a(), n)
    };
    rig.created(call(150));
    rig.created(call(151));
    rig.chat.mark_missed_call(&a());
    rig.chat.mark_missed_call(&a());
    let missed = |rig: &Rig| {
        rig.chat
            .window(&a())
            .rows()
            .iter()
            .filter(|m| m.missed_call)
            .map(|m| m.id.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(missed(&rig), [id(151)]);
    rig.send(ChatEvent::MessageUpdated {
        channel: a(),
        message: call(151),
    });
    let (req, ..) = load(&rig.chat.retry(&a(), Edge::Latest));
    rig.latest(req, a(), vec![call(151), call(150)]);
    assert_eq!(missed(&rig), [id(151)]);
}

#[test]
fn search_goes_over_the_rows_held_and_closes_when_the_chat_leaves_the_screen() {
    let mut rig = Rig::loaded(100, 111);
    assert!(rig.chat.search(&a()).is_none());
    rig.chat.open_search(&a());
    rig.chat.set_search_query(&a(), "M11");
    let view = rig.chat.search(&a()).expect("open");
    assert_eq!(view.matches, [id(110), id(111)]);
    assert_eq!(view.current, Some(id(110)));
    assert_eq!(view.counter.as_deref(), Some("1/2"));
    rig.chat.step_search(&a(), -1);
    assert_eq!(rig.chat.search(&a()).expect("open").current, Some(id(111)));
    // Opening an open bar keeps the query.
    rig.chat.open_search(&a());
    assert_eq!(rig.chat.search(&a()).expect("open").query, "M11");
    rig.open(b());
    assert!(rig.chat.search(&a()).is_none());
    rig.chat.open_search(&a());
    rig.chat.close_search(&a());
    assert!(rig.chat.search(&a()).is_none());
}

/// The search's current match and its counter.
fn meant(rig: &Rig) -> (Option<u64>, String) {
    let view = rig.chat.search(&a()).expect("open");
    let current = view.current.and_then(|id| id.as_u64());
    (current, view.counter.unwrap_or_default())
}

#[test]
fn the_match_the_search_is_at_stays_it_when_an_older_page_arrives() {
    let mut rig = Rig::loaded(200, 249);
    rig.chat.open_search(&a());
    rig.chat.set_search_query(&a(), "m");
    assert_eq!(meant(&rig), (Some(200), "1/50".into()));
    let (req_id, ..) = load(&rig.chat.load_older(&a()));
    rig.send(ChatEvent::OlderPage {
        req_id,
        channel: a(),
        before: id(200),
        result: Ok((page(&a(), 150, 199), false)),
    });
    assert_eq!(meant(&rig), (Some(200), "51/100".into()));
    rig.chat.step_search(&a(), -1);
    assert_eq!(meant(&rig), (Some(199), "50/100".into()));
}

#[test]
fn a_message_that_leaves_the_matches_hands_its_place_to_the_nearest_and_does_not_get_it_back() {
    let mut rig = Rig::loaded(100, 109);
    let edited = |rig: &mut Rig, n: u64, text: &str| {
        let message = Message {
            content: text.to_owned(),
            ..msg(&a(), n)
        };
        rig.send(ChatEvent::MessageUpdated {
            channel: a(),
            message,
        });
    };
    let deleted = |rig: &mut Rig, n: u64| {
        rig.send(ChatEvent::MessageDeleted {
            channel: a(),
            message_id: id(n),
            last_message_id: None,
        });
    };
    rig.chat.open_search(&a());
    rig.chat.set_search_query(&a(), "m10");
    rig.chat.step_search(&a(), 4);
    assert_eq!(meant(&rig), (Some(104), "5/10".into()));
    // Others come and go.
    deleted(&mut rig, 101);
    rig.created(msg(&a(), 1000));
    edited(&mut rig, 106, "no");
    assert_eq!(meant(&rig), (Some(104), "4/9".into()));
    edited(&mut rig, 104, "no");
    assert_eq!(meant(&rig), (Some(105), "4/8".into()));
    edited(&mut rig, 104, "m104");
    assert_eq!(meant(&rig), (Some(105), "5/9".into()));
    // The last one has only earlier ones.
    rig.chat.step_search(&a(), 4);
    assert_eq!(meant(&rig), (Some(1000), "9/9".into()));
    deleted(&mut rig, 1000);
    assert_eq!(meant(&rig), (Some(109), "8/8".into()));
}

#[test]
fn a_query_without_matches_begins_at_the_first_that_comes_and_stays_there() {
    let mut rig = Rig::loaded(100, 149);
    rig.chat.open_search(&a());
    rig.chat.set_search_query(&a(), "new");
    assert_eq!(meant(&rig), (None, "0/0".into()));
    let new = |n| Message {
        content: "new".into(),
        ..msg(&a(), n)
    };
    rig.created(new(201));
    assert_eq!(meant(&rig), (Some(201), "1/1".into()));
    let (req_id, ..) = load(&rig.chat.load_older(&a()));
    rig.send(ChatEvent::OlderPage {
        req_id,
        channel: a(),
        before: id(100),
        result: Ok((vec![new(99), new(98)], true)),
    });
    assert_eq!(meant(&rig), (Some(201), "3/3".into()));
}

#[test]
fn a_removed_channel_takes_everything_held_of_it_along() {
    let mut rig = Rig::unread(120, 100, 149);
    let (req, ..) = load(&rig.chat.load_older(&a()));
    rig.chat.remove_channel(&a());
    rig.older(req, 100, page(&a(), 50, 99));
    assert!(rig.held().is_empty());
    assert!(rig.chat.marker(&a()).is_none());
    assert!(rig.chat.cursors().last_message(&a()).is_none());
    assert!(rig.chat.unread_channels().is_empty());
}

fn resync(rig: &mut Rig, read: u64, last: u64) -> ChatOutput {
    rig.ready(true, &[(a(), Some(read))], &[(a(), Some(last))])
}

fn fail_latest(rig: &mut Rig, req_id: u64) -> ChatOutput {
    rig.send(ChatEvent::LatestPage {
        req_id,
        channel: a(),
        result: Err(refused(500)),
    })
}

fn fail_newer(rig: &mut Rig, req_id: u64, after: u64) -> ChatOutput {
    rig.send(ChatEvent::NewerPage {
        req_id,
        channel: a(),
        after: id(after),
        result: Err(refused(500)),
    })
}

fn state(rig: &Rig) -> (bool, Option<Edge>, bool) {
    let window = rig.chat.window(&a());
    (window.at_latest(), window.error(), window.missed_live())
}

/// Chat `a` whose catch-up round after 149 is out, with 161 appended behind what it is to fetch:
/// 160 came while the window stood in older history.
fn catching_up() -> (Rig, u64) {
    let mut rig = Rig::loaded(100, 149);
    let (jump, ..) = load(&rig.chat.jump_to(&a(), &id(20), JumpMode::Message));
    rig.around(jump, 20, page(&a(), 1, 50));
    let (latest, ..) = load(&rig.chat.jump_to_present(&a()));
    rig.created(msg(&a(), 160));
    let (round, kind, _, after) = load(&rig.latest(latest, a(), page(&a(), 100, 149)));
    assert_eq!((kind, after), ("newer", Some(149)));
    rig.created(msg(&a(), 161));
    assert_eq!(rig.held().last(), Some(&161));
    (rig, round)
}

#[test]
fn a_failed_catch_up_round_takes_the_window_off_the_present_and_shows_nothing_past_the_hole() {
    let (mut rig, round) = catching_up();
    let out = fail_newer(&mut rig, round, 149);
    assert!(out.notices.is_empty() && out.commands.is_empty());
    assert_eq!(rig.held(), range(100, 149));
    assert_eq!(state(&rig), (false, Some(Edge::Newer), true));
    rig.created(msg(&a(), 162));
    assert_eq!(rig.held(), range(100, 149));
    assert!(!rig.chat.window(&a()).wants_newer());
}

#[test]
fn a_failed_load_is_asked_for_again_after_2_5_and_15_seconds_and_then_only_by_hand() {
    let (mut rig, round) = catching_up();
    fail_newer(&mut rig, round, 149);
    let mut now = 1_000;
    for wait in [2_000, 5_000, 15_000] {
        assert_eq!(rig.chat.next_retry(now), Some(now + wait));
        // Asking again later does not move it.
        assert_eq!(rig.chat.next_retry(now + 1), Some(now + wait));
        assert!(rig.chat.run_due_retries(now + wait - 1).commands.is_empty());
        now += wait;
        let (req, kind, _, after) = load(&rig.chat.run_due_retries(now));
        assert_eq!((kind, after), ("newer", Some(149)));
        assert_eq!(rig.chat.window(&a()).loading(), Some(LoadKind::Newer));
        assert_eq!(rig.chat.next_retry(now), None, "one is on its way");
        fail_newer(&mut rig, req, 149);
        assert_eq!(state(&rig), (false, Some(Edge::Newer), true));
    }
    assert_eq!(rig.chat.next_retry(now), None);
    assert!(rig.chat.run_due_retries(now + 100_000).commands.is_empty());
    // By hand, and the waits start over.
    let (req, _, _, after) = load(&rig.chat.retry(&a(), Edge::Newer));
    assert_eq!(after, Some(149));
    fail_newer(&mut rig, req, 149);
    assert_eq!(rig.chat.next_retry(now), Some(now + 2_000));
}

#[test]
fn a_retry_that_succeeds_brings_the_window_back_to_the_present_where_it_stands() {
    let (mut rig, round) = catching_up();
    let swaps = rig.chat.window(&a()).swaps();
    fail_newer(&mut rig, round, 149);
    rig.chat.next_retry(0);
    let (req, ..) = load(&rig.chat.run_due_retries(2_000));
    rig.newer(req, 149, page(&a(), 160, 162));
    let mut expected = range(100, 149);
    expected.extend(range(160, 162));
    assert_eq!(rig.held(), expected);
    assert_eq!(state(&rig), (true, None, false));
    assert_eq!(rig.chat.window(&a()).swaps(), swaps);
    assert_eq!(rig.chat.next_retry(2_000), None);
    rig.created(msg(&a(), 163));
    assert_eq!(rig.held().last(), Some(&163));
}

#[test]
fn a_full_page_on_retrying_a_catch_up_asks_for_the_newest_page() {
    let (mut rig, round) = catching_up();
    fail_newer(&mut rig, round, 149);
    rig.chat.next_retry(0);
    let (req, ..) = load(&rig.chat.run_due_retries(2_000));
    assert_eq!(load(&rig.newer(req, 149, page(&a(), 160, 209))).1, "latest");
}

#[test]
fn a_failed_reload_after_a_lost_connection_keeps_only_what_was_held_before_it() {
    let mut rig = Rig::loaded(100, 149);
    let swaps = rig.chat.window(&a()).swaps();
    let (req, ..) = load(&resync(&mut rig, 149, 152));
    // Said after the connection came back, past what was missed.
    rig.created(msg(&a(), 153));
    let out = fail_latest(&mut rig, req);
    assert_eq!(out.notices.len(), 1);
    assert_eq!(rig.held(), range(100, 149));
    assert_eq!(state(&rig), (false, Some(Edge::Newer), true));
    rig.chat.next_retry(0);
    let (req, kind, ..) = load(&rig.chat.run_due_retries(2_000));
    assert_eq!(kind, "latest");
    let out = fail_latest(&mut rig, req);
    assert!(out.notices.is_empty(), "said once");
    assert_eq!(rig.chat.next_retry(2_000), Some(7_000));
    let (req, ..) = load(&rig.chat.run_due_retries(7_000));
    rig.latest(req, a(), page(&a(), 104, 153));
    assert_eq!(rig.held(), range(104, 153));
    assert_eq!(state(&rig), (true, None, false));
    assert_eq!(rig.chat.window(&a()).swaps(), swaps);
}

#[test]
fn a_failed_reload_of_an_empty_channel_does_not_show_it_as_its_beginning() {
    let mut rig = Rig::new();
    rig.ready(false, &[], &[(a(), None)]);
    let (req, ..) = load(&rig.open(a()));
    rig.latest(req, a(), Vec::new());
    assert!(rig.chat.window(&a()).at_start());
    let (req, ..) = load(&resync(&mut rig, 1, 9));
    rig.created(msg(&a(), 10));
    fail_latest(&mut rig, req);
    assert!(rig.held().is_empty());
    assert!(!rig.chat.window(&a()).at_start());
    assert_eq!(state(&rig), (false, Some(Edge::Latest), true));
    rig.chat.next_retry(0);
    assert_eq!(load(&rig.chat.run_due_retries(2_000)).1, "latest");
}

#[test]
fn a_failed_load_waits_only_while_its_chat_is_on_screen() {
    let mut rig = Rig::new();
    let (req, ..) = load(&rig.chat.set_chats(set(&[]), Some(&a())));
    rig.latest(req, a(), page(&a(), 100, 149));
    let (req, ..) = load(&resync(&mut rig, 149, 149));
    fail_latest(&mut rig, req);
    assert_eq!(rig.chat.next_retry(0), None, "live but not on screen");
    // Coming on screen loads it at once.
    assert_eq!(
        load(&rig.chat.set_chats(set(&[a()]), Some(&a()))).1,
        "latest"
    );

    let mut rig = Rig::loaded(100, 149);
    let (req, ..) = load(&resync(&mut rig, 149, 149));
    fail_latest(&mut rig, req);
    rig.open(b());
    assert!(rig.held().is_empty());
    assert_eq!(rig.chat.next_retry(0), None);
}

#[test]
fn a_jump_that_cancels_a_catch_up_and_comes_to_nothing_loads_the_newest_page() {
    let (mut rig, _) = catching_up();
    let (jump, ..) = load(&rig.chat.jump_to(&a(), &id(20), JumpMode::Message));
    let out = rig.around(jump, 20, page(&a(), 30, 49));
    assert_eq!(load(&out).1, "latest");

    let (mut rig, _) = catching_up();
    rig.chat.jump_to(&a(), &id(20), JumpMode::Message);
    assert_eq!(load(&rig.chat.prepare_send(&a())).1, "latest");

    // A chat leaving the screen: loaded again where it stays live, dropped where not.
    let (mut rig, _) = catching_up();
    rig.chat.jump_to(&a(), &id(20), JumpMode::Message);
    let out = rig.chat.set_chats(set(&[]), Some(&a()));
    assert_eq!(load(&out).1, "latest");
    let (mut rig, _) = catching_up();
    rig.chat.jump_to(&a(), &id(20), JumpMode::Message);
    rig.open(b());
    assert!(rig.held().is_empty());
}

#[test]
fn rows_at_the_present_are_not_paged_forward() {
    let mut rig = Rig::loaded(100, 149);
    assert!(rig.chat.load_newer(&a()).commands.is_empty());
}

fn deleted(rig: &mut Rig, n: u64) {
    rig.send(ChatEvent::MessageDeleted {
        channel: a(),
        message_id: id(n),
        last_message_id: Some(id(149)),
    });
}

fn edited(rig: &mut Rig, n: u64, text: &str) {
    rig.send(ChatEvent::MessageUpdated {
        channel: a(),
        message: Message {
            content: text.to_owned(),
            ..msg(&a(), n)
        },
    });
}

fn content(rig: &Rig, n: u64) -> String {
    rig.chat
        .window(&a())
        .message(&id(n))
        .map(|m| m.content.clone())
        .unwrap_or_default()
}

#[test]
fn a_page_read_before_a_delete_does_not_bring_the_message_back() {
    let mut rig = Rig::loaded(100, 149);
    let (req, ..) = load(&rig.chat.load_older(&a()));
    deleted(&mut rig, 80);
    rig.older(req, 100, page(&a(), 50, 99));
    assert!(!rig.held().contains(&80));
    assert_eq!(rig.held().len(), 99);
    // A newest page too.
    let (req, ..) = load(&rig.chat.retry(&a(), Edge::Latest));
    deleted(&mut rig, 148);
    rig.latest(req, a(), page(&a(), 100, 149));
    assert!(!rig.held().contains(&148));
}

#[test]
fn a_page_read_before_an_edit_does_not_undo_it() {
    let mut rig = Rig::loaded(100, 149);
    let (req, ..) = load(&rig.chat.retry(&a(), Edge::Latest));
    edited(&mut rig, 140, "new words");
    rig.latest(req, a(), page(&a(), 100, 149));
    assert_eq!(content(&rig, 140), "new words");
    // A message that no row held when it was edited.
    let (req, ..) = load(&rig.chat.load_older(&a()));
    edited(&mut rig, 80, "older, new words");
    edited(&mut rig, 80, "older, newest words");
    rig.older(req, 100, page(&a(), 50, 99));
    assert_eq!(content(&rig, 80), "older, newest words");
}

#[test]
fn a_page_read_before_a_reaction_does_not_undo_it() {
    let mut rig = Rig::loaded(100, 149);
    let (req, ..) = load(&rig.chat.retry(&a(), Edge::Latest));
    rig.send(ChatEvent::ReactionChanged {
        channel: a(),
        message_id: id(149),
        emoji: "👍".to_owned(),
        client: client(2),
        added: true,
    });
    rig.chat.toggle_reaction(&a(), &id(148), "👍");
    rig.latest(req, a(), page(&a(), 100, 149));
    assert_eq!(reactions(&rig, 149), [(1, false, 1, true)]);
    assert_eq!(reactions(&rig, 148), [(1, true, 1, true)]);
}

#[test]
fn an_edit_and_then_a_reaction_on_a_message_not_yet_held_are_both_on_it_when_it_arrives() {
    let mut rig = Rig::loaded(100, 149);
    let (req, ..) = load(&rig.chat.load_older(&a()));
    edited(&mut rig, 80, "new words");
    rig.send(ChatEvent::ReactionChanged {
        channel: a(),
        message_id: id(80),
        emoji: "👍".to_owned(),
        client: client(2),
        added: true,
    });
    rig.older(req, 100, page(&a(), 50, 99));
    assert_eq!(content(&rig, 80), "new words");
    assert_eq!(reactions(&rig, 80), [(1, false, 1, true)]);
}

#[test]
fn what_arrived_is_forgotten_once_no_page_of_the_chat_is_out() {
    let mut rig = Rig::loaded(100, 149);
    edited(&mut rig, 80, "said while nothing was out");
    let (req, ..) = load(&rig.chat.load_older(&a()));
    edited(&mut rig, 149, "new words");
    rig.older(req, 100, page(&a(), 50, 99));
    assert_eq!(content(&rig, 80), "m80");
    // The server has changed it again since, unseen: the next page is taken as it is.
    let (req, ..) = load(&rig.chat.retry(&a(), Edge::Latest));
    rig.latest(req, a(), page(&a(), 100, 149));
    assert_eq!(content(&rig, 149), "m149");
}

/// Chat `a` on screen, standing in older history around 20.
fn in_history() -> Rig {
    let mut rig = Rig::loaded(100, 149);
    let (jump, ..) = load(&rig.chat.jump_to(&a(), &id(20), JumpMode::Message));
    rig.around(jump, 20, page(&a(), 1, 50));
    rig
}

#[test]
fn a_chat_in_older_history_keeps_its_rows_and_place_over_a_lost_connection() {
    let mut rig = in_history();
    let swaps = rig.chat.window(&a()).swaps();
    let out = resync(&mut rig, 149, 160);
    assert!(out.commands.is_empty(), "nothing is loaded");
    assert_eq!(rig.held(), range(1, 50));
    assert_eq!(rig.chat.window(&a()).swaps(), swaps);
    assert_eq!(state(&rig), (false, None, true));
    assert!(rig.chat.landing(&a()).is_some());
    assert_eq!(load(&rig.chat.jump_to_present(&a())).1, "latest");
}

#[test]
fn a_page_out_over_a_lost_connection_that_reaches_the_present_is_caught_up() {
    // Paging forward in older history.
    let mut rig = in_history();
    let (req, ..) = load(&rig.chat.load_newer(&a()));
    resync(&mut rig, 149, 160);
    let out = rig.newer(req, 50, page(&a(), 51, 60));
    let (_, kind, _, after) = load(&out);
    assert_eq!((kind, after), ("newer", Some(60)));
    // On the way to the present.
    let mut rig = in_history();
    let (req, ..) = load(&rig.chat.jump_to_present(&a()));
    resync(&mut rig, 149, 160);
    let out = rig.latest(req, a(), page(&a(), 100, 149));
    let (_, kind, _, after) = load(&out);
    assert_eq!((kind, after), ("newer", Some(149)));
}

#[test]
fn a_cursor_ahead_of_the_newest_message_leaves_the_chat_read_until_something_new_comes() {
    let mut rig = Rig::loaded(100, 149);
    rig.ready(false, &[(a(), Some(149))], &[(a(), Some(149))]);
    rig.open(b());
    let out = rig.send(ChatEvent::MessageDeleted {
        channel: a(),
        message_id: id(149),
        last_message_id: Some(id(148)),
    });
    assert!(acks(&out).is_empty());
    let cursors = rig.chat.cursors();
    assert_eq!(cursors.read_state(&a()), Some(&id(149)));
    assert_eq!(cursors.last_message(&a()), Some(&id(148)));
    assert!(!cursors.is_unread(&a()));
    assert!(rig.chat.unread_channels().is_empty());
    assert_eq!(rig.chat.waiting_count(|_| true), 0);
    let (req, ..) = load(&rig.open(a()));
    rig.latest(req, a(), page(&a(), 100, 148));
    assert!(rig.chat.divider(&a()).is_none());
    // Something new is newer than the deleted id too.
    rig.open(b());
    rig.created(msg(&a(), 150));
    assert_eq!(rig.chat.unread_channels(), set(&[a()]));
    assert_eq!(rig.chat.waiting_count(|_| true), 1);
    rig.open(a());
    let divider = rig.chat.divider(&a()).expect("a divider");
    assert_eq!(divider.first, Some(id(150)));
    assert!(!divider.starts_above);
}
