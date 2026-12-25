//! Activities and the videos of the chat: rooms, their tabs and windows, and what is asked of the
//! program for them.

use std::collections::BTreeSet;
use std::time::Duration;

use pylon_activities_api::{ActivityCatalogItem, RoomFailure, RoomStatus};
use pylon_chat_api::{
    ActivityError, ActivityProtocolSupport, ActivityRoom, ActivityRoomClosed, ActivityRoomUpdate,
    ChatEvent, Embed, Message, Overwrite, OverwriteKind, Permissions as P, RoomId,
};
use pylon_client_state::activities::{
    ActivityAccess, CardAction, EmbedKey, FullscreenTarget, HostWindow, LOADING, NOT_LOADED,
    PopoutId, PopoutTarget, RoomFacts, UNSUPPORTED, WATCH_TOGETHER, WatchButton,
};
use pylon_client_state::chat::layout::{AppShortcut, Content, PaneId, Side, TabMenuItem};
use pylon_client_state::{
    Action, ActivityAction, ActivityEffect, ActivityEvent, ActivityPlayer, Changed, FileWrite,
    OpenMenu, Outcome, Page, SettingsTab, StoredFiles, TabAction,
};

use crate::access::{EVERYBODYS, builtin, for_role, hide, role, roster, set};
use crate::common::{remote_video, screen};
use crate::support::*;

const CHESS: &str = "chess";

pub fn room_id(name: &str) -> RoomId {
    RoomId::new(name).unwrap()
}

pub fn a_room(name: &str, channel: u64, activity: &str, creator: u64) -> ActivityRoom {
    ActivityRoom {
        id: room_id(name),
        channel_id: id(channel),
        activity_id: activity.into(),
        creator: id(creator),
        clients: vec![id(creator)],
        opened_at: START_MS,
        detail: None,
    }
}

fn listed(id: &str, name: &str) -> ActivityCatalogItem {
    ActivityCatalogItem {
        id: id.into(),
        name: name.into(),
        min_clients: 1,
        max_clients: 2,
    }
}

pub fn effects(out: &Outcome) -> Vec<ActivityEffect> {
    out.activities.iter().map(|(_, e)| e.clone()).collect()
}

fn left(out: &Outcome) -> Vec<RoomId> {
    let effects = effects(out).into_iter();
    effects
        .filter_map(|effect| match effect {
            ActivityEffect::LeaveRoom(room) => Some(room),
            _ => None,
        })
        .collect()
}

/// The number of the last request among the effects, and what it asks for.
pub fn request(out: &Outcome) -> u64 {
    let effects = effects(out).into_iter().rev();
    effects
        .filter_map(|effect| match effect {
            ActivityEffect::LoadCatalogue { req_id }
            | ActivityEffect::OpenRoom { req_id, .. }
            | ActivityEffect::JoinRoom { req_id, .. }
            | ActivityEffect::AddVideo { req_id, .. } => Some(req_id),
            _ => None,
        })
        .next()
        .expect("something was asked for")
}

pub fn activity(desk: &mut Desk, action: ActivityAction) -> Outcome {
    desk.act(Action::Activity(action))
}

pub fn told(desk: &mut Desk, event: ActivityEvent) -> Outcome {
    desk.model.activity_event(desk.epoch, event, desk.now)
}

pub fn support(desk: &mut Desk) -> Outcome {
    desk.chat(ChatEvent::ActivitySupport(ActivityProtocolSupport {
        activities: Some(vec![1]),
    }))
}

/// Connected to a server with Chess and Watch Together.
pub fn with_activities() -> Desk {
    let mut desk = Desk::connected();
    let out = support(&mut desk);
    let result = Ok(vec![
        listed(CHESS, "Chess"),
        listed(WATCH_TOGETHER, "Watch Together"),
    ]);
    let req_id = request(&out);
    told(&mut desk, ActivityEvent::Catalogue { req_id, result });
    desk
}

pub fn opened(desk: &mut Desk, room: ActivityRoom) -> Outcome {
    desk.chat(ChatEvent::ActivityRoomOpened(room))
}

/// Joins a room that is listed.
pub fn join(desk: &mut Desk, name: &str) -> Outcome {
    let mut out = activity(desk, ActivityAction::Join(room_id(name)));
    let req_id = request(&out);
    out.then(joined(desk, req_id, name, Ok(())));
    out.then(session(desk, name, RoomStatus::Joined, false));
    out
}

fn joined(desk: &mut Desk, req_id: u64, name: &str, result: Result<(), ActivityError>) -> Outcome {
    let room = room_id(name);
    told(
        desk,
        ActivityEvent::Joined {
            req_id,
            room,
            result,
        },
    )
}

fn session(desk: &mut Desk, name: &str, status: RoomStatus, busy: bool) -> Outcome {
    let facts = RoomFacts {
        status,
        busy,
        ..RoomFacts::default()
    };
    let room = room_id(name);
    told(desk, ActivityEvent::Session { room, facts })
}

/// In a chess room of General.
pub fn in_a_room() -> Desk {
    let mut desk = with_activities();
    opened(&mut desk, a_room("r1", GENERAL, CHESS, MIA));
    join(&mut desk, "r1");
    desk
}

/// The same in the middle of a round.
fn mid_round() -> Desk {
    let mut desk = in_a_room();
    session(&mut desk, "r1", RoomStatus::Joined, true);
    desk
}

fn tab_content(name: &str) -> Content {
    Content::Activity(room_id(name))
}

fn has_tab(desk: &Desk, name: &str) -> bool {
    desk.contents().contains(&tab_content(name))
}

fn in_rooms(desk: &Desk) -> Vec<&str> {
    let sessions = desk.model.activities.sessions();
    sessions.keys().map(RoomId::as_str).collect()
}

fn asks(desk: &Desk) -> Option<&str> {
    let dialog = desk.model.ui.confirm.as_ref();
    dialog.map(|dialog| dialog.body.as_str())
}

fn close_tab(desk: &mut Desk, content: &Content) -> Outcome {
    let tab = desk.tab_of(content);
    desk.tab(TabAction::Close(tab))
}

fn pop_out(desk: &mut Desk, name: &str) -> PopoutId {
    activity(desk, ActivityAction::PopOut(room_id(name)));
    let popout = desk.model.activities.popout_of(&room_id(name));
    popout.expect("a window")
}

pub fn video(url: &str) -> Embed {
    Embed {
        title: Some("Clocks".into()),
        description: None,
        url: Some(url.into()),
        image: None,
        thumbnail: None,
        video: None,
    }
}

pub fn with_videos(channel: u64, n: u64, ids: &[&str]) -> Message {
    let link = |id: &&str| video(&format!("https://youtu.be/{id}"));
    Message {
        embeds: ids.iter().map(link).collect(),
        ..message(channel, n, MIA)
    }
}

pub fn embed(channel: u64, n: u64, index: usize) -> EmbedKey {
    EmbedKey {
        channel: id(channel),
        message: id(n),
        index,
    }
}

/// General in front with a message of two videos and one of a third.
pub fn with_a_video() -> Desk {
    let mut desk = with_activities();
    let messages = vec![
        with_videos(GENERAL, 10, &["aaa", "bbb"]),
        with_videos(GENERAL, 11, &["ccc"]),
    ];
    desk.open_with(GENERAL, messages);
    desk
}

pub fn play(desk: &mut Desk, embed: EmbedKey) -> Outcome {
    let pane = desk.pane();
    activity(desk, ActivityAction::PlayInline { pane, embed })
}

/// The same with the first video playing.
pub fn playing() -> Desk {
    let mut desk = with_a_video();
    play(&mut desk, embed(GENERAL, 10, 0));
    assert_eq!(plays(&desk), Some("aaa"));
    desk
}

fn plays(desk: &Desk) -> Option<&str> {
    let inline = desk.model.activities.inline();
    inline.map(|inline| inline.video_id.as_str())
}

fn popped_video(desk: &mut Desk) -> PopoutId {
    activity(desk, ActivityAction::PopOutInline);
    let popouts = desk.model.activities.popouts();
    *popouts.keys().next_back().expect("a window")
}

fn without_channel(desk: &mut Desk, channel: u64) -> Outcome {
    desk.change_directory(|d| d.channels.retain(|c| c.id != id(channel)))
}

// ── The rooms there are ────────────────────────────────────────────────────

#[test]
fn a_server_that_speaks_the_room_protocol_is_asked_for_its_activities_once() {
    let mut desk = Desk::connected();
    let none = ActivityProtocolSupport { activities: None };
    let out = desk.chat(ChatEvent::ActivitySupport(none));
    assert!(effects(&out).is_empty() && !desk.model.activities.supported());
    let other = ActivityProtocolSupport {
        activities: Some(vec![2]),
    };
    desk.chat(ChatEvent::ActivitySupport(other));
    assert!(!desk.model.activities.supported());

    let out = support(&mut desk);
    assert!(matches!(
        effects(&out)[..],
        [ActivityEffect::LoadCatalogue { .. }]
    ));
    assert!(effects(&support(&mut desk)).is_empty());
}

#[test]
fn the_room_list_follows_what_the_server_says_of_it() {
    let mut desk = with_activities();
    let names = |desk: &Desk| -> Vec<String> {
        let rooms = desk.model.activities.rooms().iter();
        rooms.map(|room| room.id.to_string()).collect()
    };
    let out = opened(&mut desk, a_room("r1", GENERAL, CHESS, MIA));
    assert!(out.changed.contains(Changed::ACTIVITIES));
    assert!(matches!(&effects(&out)[..], [ActivityEffect::SyncRooms(rooms)] if rooms.len() == 1));
    opened(&mut desk, a_room("r2", GAMES, CHESS, MIA));
    let update = ActivityRoomUpdate {
        room_id: room_id("r1"),
        channel_id: id(GENERAL),
        clients: vec![id(MIA), id(ANA)],
        detail: Some("Move 3".into()),
    };
    desk.chat(ChatEvent::ActivityRoomUpdated(update));
    let first = &desk.model.activities.rooms()[0];
    assert_eq!(first.clients.len(), 2);
    assert_eq!(first.detail.as_deref(), Some("Move 3"));
    let closed = ActivityRoomClosed {
        room_id: room_id("r1"),
        channel_id: id(GENERAL),
    };
    desk.chat(ChatEvent::ActivityRoomClosed(closed.clone()));
    assert_eq!(names(&desk), ["r2"]);
    // One that is not known changes nothing.
    let out = desk.chat(ChatEvent::ActivityRoomClosed(closed));
    assert!(out.changed.is_empty() && effects(&out).is_empty());
}

fn ready_with_rooms(desk: &mut Desk, rooms: Vec<ActivityRoom>) -> Outcome {
    desk.chat(ChatEvent::ReadyChat {
        was_resync: true,
        read_states: Default::default(),
        channel_last_message: Default::default(),
        extras: Default::default(),
        rooms,
        server_clock_offset_ms: None,
    })
}

#[test]
fn a_new_snapshot_replaces_the_room_list() {
    let mut desk = with_activities();
    let (r1, r2) = (
        a_room("r1", GENERAL, CHESS, MIA),
        a_room("r2", GAMES, CHESS, MIA),
    );
    ready_with_rooms(&mut desk, vec![r1]);
    ready_with_rooms(&mut desk, vec![r2.clone()]);
    assert_eq!(desk.model.activities.rooms(), [r2]);
}

#[test]
fn a_deleted_channel_takes_its_rooms_without_a_word_from_the_server() {
    let mut desk = with_activities();
    opened(&mut desk, a_room("r1", GENERAL, CHESS, MIA));
    opened(&mut desk, a_room("r2", GAMES, CHESS, MIA));
    let out = without_channel(&mut desk, GENERAL);
    let rooms = desk.model.activities.rooms();
    assert_eq!(rooms.len(), 1);
    assert_eq!(rooms[0].id, room_id("r2"));
    assert_eq!(effects(&out), [ActivityEffect::SyncRooms(rooms.to_vec())]);
}

#[test]
fn a_hidden_channels_rooms_go_as_nobody_would_say_that_they_closed() {
    let mut desk = with_rights(EVERYBODYS);
    opened(&mut desk, watch_room("r1", GENERAL, 1));
    opened(&mut desk, a_room("r2", GAMES, CHESS, MIA));
    let out = hide(&mut desk, GENERAL);
    let listed = |desk: &Desk| -> Vec<RoomId> {
        let rooms = desk.model.activities.rooms().iter();
        rooms.map(|room| room.id.clone()).collect()
    };
    assert_eq!(listed(&desk), [room_id("r2")]);
    let rooms = desk.model.activities.rooms().to_vec();
    assert_eq!(effects(&out), [ActivityEffect::SyncRooms(rooms)]);
    set(&mut desk, GENERAL, Vec::new());
    assert_eq!(listed(&desk), [room_id("r2")]);
    assert!(desk.model.activity_menu(&id(GENERAL)).rooms.is_empty());
}

fn no_answer(desk: &mut Desk, req_id: u64) -> Outcome {
    let result = Err(ActivityError::Other("no answer".into()));
    told(desk, ActivityEvent::Catalogue { req_id, result })
}

fn catalogue_requests(out: &Outcome) -> usize {
    let effects = effects(out).into_iter();
    effects
        .filter(|effect| matches!(effect, ActivityEffect::LoadCatalogue { .. }))
        .count()
}

#[test]
fn activities_that_could_not_be_listed_are_asked_for_again_with_the_next_snapshot() {
    let mut desk = Desk::connected();
    let out = support(&mut desk);
    // The first request may still be answered.
    assert_eq!(
        catalogue_requests(&ready_with_rooms(&mut desk, Vec::new())),
        0
    );
    no_answer(&mut desk, request(&out));
    let out = ready_with_rooms(&mut desk, Vec::new());
    assert_eq!(catalogue_requests(&out), 1);
    // An empty list is an answer too.
    let (req_id, result) = (request(&out), Ok(Vec::new()));
    told(&mut desk, ActivityEvent::Catalogue { req_id, result });
    assert_eq!(
        catalogue_requests(&ready_with_rooms(&mut desk, Vec::new())),
        0
    );
}

#[test]
fn a_server_without_activities_is_not_asked_to_list_them() {
    let mut desk = Desk::connected();
    let mut out = ready_with_rooms(&mut desk, Vec::new());
    out.then(desk.act(Action::OpenMenu(OpenMenu::Attach(id(GENERAL)))));
    assert_eq!(catalogue_requests(&out), 0);
}

#[test]
fn the_plus_menu_asks_again_for_activities_it_does_not_have_and_says_so() {
    let mut desk = Desk::connected();
    let out = support(&mut desk);
    let says = |desk: &Desk| {
        let menu = desk.model.activity_menu(&id(GENERAL));
        (menu.disabled, menu.start_disabled)
    };
    let open = Action::OpenMenu(OpenMenu::Attach(id(GENERAL)));
    assert_eq!(says(&desk), (Some(LOADING), Some(LOADING)));
    assert_eq!(catalogue_requests(&desk.act(open.clone())), 0);
    let out = no_answer(&mut desk, request(&out));
    assert!(out.changed.contains(Changed::ACTIVITIES));
    assert_eq!(says(&desk), (Some(NOT_LOADED), Some(NOT_LOADED)));

    // Another menu does not show them.
    let other = desk.act(Action::OpenMenu(OpenMenu::Status));
    assert_eq!(catalogue_requests(&other), 0);
    let out = desk.act(open);
    assert_eq!(catalogue_requests(&out), 1);
    assert!(out.changed.contains(Changed::ACTIVITIES));
    assert_eq!(says(&desk), (Some(LOADING), Some(LOADING)));

    // The rooms there are can be joined all the same.
    opened(&mut desk, a_room("r1", GENERAL, CHESS, MIA));
    assert_eq!(says(&desk), (None, Some(LOADING)));

    let (req_id, result) = (request(&out), Ok(vec![listed(CHESS, "Chess")]));
    told(&mut desk, ActivityEvent::Catalogue { req_id, result });
    assert_eq!(says(&desk), (None, None));
}

// ── Who may ────────────────────────────────────────────────────────────────

/// We have these rights and what everybody has, but for starting activities, which nobody else
/// may. Games takes that right from us.
fn with_rights(ours: P) -> Desk {
    let mut desk = Desk::connected();
    let taken = Overwrite {
        kind: OverwriteKind::User,
        id: id(ME),
        allow: P(0),
        deny: P::CREATE_ACTIVITY,
    };
    let mut roles = builtin();
    for role in &mut roles {
        role.permissions.0 &= !P::CREATE_ACTIVITY.0;
    }
    roles.push(role(50, ours, 5));
    let channels = vec![(GENERAL, Vec::new()), (GAMES, vec![taken])];
    roster(&mut desk, roles, &[(ME, &[50])], channels);
    support(&mut desk);
    desk
}

#[test]
fn starting_an_activity_in_a_server_channel_needs_the_right_there() {
    let desk = with_rights(P(P::CREATE_ACTIVITY.0 | P::VIEW_CHANNEL.0));
    let access = |channel| desk.model.activity_access(&id(channel));
    assert_eq!(access(GENERAL), ActivityAccess::Allowed);
    assert_eq!(access(GAMES), ActivityAccess::Forbidden);
}

#[test]
fn in_a_direct_chat_anybody_may_start_an_activity() {
    let mut desk = with_rights(P::VIEW_CHANNEL);
    let access = |desk: &Desk, channel| desk.model.activity_access(&id(channel));
    assert_eq!(access(&desk, GAMES), ActivityAccess::Forbidden);
    assert_eq!(access(&desk, MIA_DM), ActivityAccess::Allowed);
    assert_eq!(access(&desk, GROUP), ActivityAccess::Allowed);
    let open = |channel| ActivityAction::Open {
        channel: id(channel),
        activity_id: CHESS.into(),
    };
    assert!(effects(&activity(&mut desk, open(GAMES))).is_empty());
    assert_eq!(effects(&activity(&mut desk, open(MIA_DM))).len(), 1);
}

#[test]
fn a_room_is_ended_by_who_opened_it_or_by_a_moderator_of_its_server_channel() {
    let mut desk = with_rights(P(P::MANAGE_MESSAGES.0 | P::VIEW_CHANNEL.0));
    opened(&mut desk, a_room("hers", GENERAL, CHESS, MIA));
    opened(&mut desk, a_room("hers-direct", MIA_DM, CHESS, MIA));
    opened(&mut desk, a_room("ours-direct", MIA_DM, CHESS, ME));
    let may = |desk: &Desk, name| desk.model.can_end_room(&room_id(name));
    assert!(may(&desk, "hers") && may(&desk, "ours-direct"));
    assert!(!may(&desk, "hers-direct") && !may(&desk, "none"));

    let mut desk = with_rights(P::VIEW_CHANNEL);
    opened(&mut desk, a_room("hers", GENERAL, CHESS, MIA));
    opened(&mut desk, a_room("ours", GENERAL, CHESS, ME));
    assert!(!may(&desk, "hers") && may(&desk, "ours"));
}

// ── Opening, joining, ending ───────────────────────────────────────────────

#[test]
fn an_opened_room_gets_its_tab_once_its_session_was_started() {
    let mut desk = with_activities();
    let out = activity(
        &mut desk,
        ActivityAction::Open {
            channel: id(GENERAL),
            activity_id: CHESS.into(),
        },
    );
    let req_id = request(&out);
    let wanted = ActivityEffect::OpenRoom {
        req_id,
        channel: id(GENERAL),
        activity_id: CHESS.into(),
    };
    assert_eq!(out.activities, [(desk.epoch, wanted)]);
    assert!(in_rooms(&desk).is_empty());
    desk.act(Action::OpenSettings(SettingsTab::Audio));

    let result = Ok(a_room("r1", GENERAL, CHESS, ME));
    let out = told(&mut desk, ActivityEvent::Opened { req_id, result });
    assert_eq!(desk.fronts(), [tab_content("r1")]);
    assert_eq!(desk.model.ui.page, Page::Stage);
    assert_eq!(in_rooms(&desk), ["r1"]);
    assert_eq!(desk.model.tab_title(&tab_content("r1")), "Chess");
    assert_eq!(desk.model.room_banner(&room_id("r1")), Some("Connecting"));
    assert!(out.changed.contains(Changed::ACTIVITIES | Changed::TABS));
    assert!(effects(&out).is_empty());
}

#[test]
fn a_refused_room_says_why_in_its_own_words() {
    let cases = [
        (ActivityError::TooFast, "You're opening activities too fast"),
        (
            ActivityError::ChannelFull,
            "This channel already has the most activities it can have open",
        ),
        (ActivityError::Forbidden, "You can't start activities here"),
        (ActivityError::Other("No room left".into()), "No room left"),
    ];
    for (error, text) in cases {
        let mut desk = with_activities();
        let out = activity(
            &mut desk,
            ActivityAction::Open {
                channel: id(GENERAL),
                activity_id: CHESS.into(),
            },
        );
        let (req_id, result) = (request(&out), Err(error));
        told(&mut desk, ActivityEvent::Opened { req_id, result });
        assert_eq!(notices(&desk), [text]);
        assert!(in_rooms(&desk).is_empty());
    }
}

#[test]
fn joining_a_room_twice_asks_for_one_ticket() {
    let mut desk = with_activities();
    opened(&mut desk, a_room("r1", GENERAL, CHESS, MIA));
    let first = activity(&mut desk, ActivityAction::Join(room_id("r1")));
    assert!(matches!(
        &effects(&first)[..],
        [ActivityEffect::JoinRoom { room, .. }] if room.id == room_id("r1")
    ));
    let second = activity(&mut desk, ActivityAction::Join(room_id("r1")));
    assert!(effects(&second).is_empty());

    let refused = Err(ActivityError::Other("Shutting down".into()));
    joined(&mut desk, request(&first), "r1", refused);
    assert_eq!(notices(&desk), ["Shutting down"]);
    assert!(!has_tab(&desk, "r1"));
    // The refusal is an answer, so that it can be tried again.
    join(&mut desk, "r1");
    assert!(has_tab(&desk, "r1"));
}

#[test]
fn a_room_the_server_does_not_know_goes_from_the_list() {
    let mut desk = with_activities();
    opened(&mut desk, a_room("r1", GENERAL, CHESS, MIA));
    opened(&mut desk, a_room("r2", GENERAL, CHESS, MIA));
    let out = activity(&mut desk, ActivityAction::Join(room_id("r1")));
    let gone = Err(ActivityError::RoomNotFound);
    let out = joined(&mut desk, request(&out), "r1", gone);
    assert_eq!(notices(&desk), ["Room not found"]);
    let rooms = desk.model.activities.rooms().to_vec();
    assert_eq!(rooms, [a_room("r2", GENERAL, CHESS, MIA)]);
    assert_eq!(effects(&out), [ActivityEffect::SyncRooms(rooms)]);
}

#[test]
fn opening_an_activity_twice_opens_one_room() {
    let mut desk = with_activities();
    let open = |channel, activity_id: &str| ActivityAction::Open {
        channel: id(channel),
        activity_id: activity_id.into(),
    };
    let first = activity(&mut desk, open(GENERAL, CHESS));
    assert_eq!(effects(&first).len(), 1);
    assert!(effects(&activity(&mut desk, open(GENERAL, CHESS))).is_empty());
    // Another activity, or the same elsewhere, is another room.
    let other = activity(&mut desk, open(GENERAL, WATCH_TOGETHER));
    let elsewhere = activity(&mut desk, open(GAMES, CHESS));
    assert_eq!((effects(&other).len(), effects(&elsewhere).len()), (1, 1));

    let (req_id, result) = (request(&first), Ok(a_room("r1", GENERAL, CHESS, ME)));
    told(&mut desk, ActivityEvent::Opened { req_id, result });
    let again = activity(&mut desk, open(GENERAL, CHESS));
    assert_eq!(effects(&again).len(), 1);
}

#[test]
fn joining_a_room_nobody_knows_does_nothing() {
    let mut desk = with_activities();
    let out = activity(&mut desk, ActivityAction::Join(room_id("r9")));
    assert!(effects(&out).is_empty());
}

#[test]
fn a_room_that_has_a_tab_is_gone_to_wherever_that_is() {
    let mut desk = in_a_room();
    desk.open(GENERAL);
    let tab = desk.tab_of(&tab_content("r1"));
    desk.tab(TabAction::Split {
        tab,
        side: Side::Right,
    });
    desk.open_with(GAMES, vec![message(GAMES, 5, MIA)]);
    let general = desk.tab_of(&chat_of(GENERAL));
    desk.tab(TabAction::Activate(general));
    let elsewhere = desk.pane();

    let out = activity(&mut desk, ActivityAction::Join(room_id("r1")));
    assert!(effects(&out).is_empty());
    assert_eq!(desk.model.chat.layout.active_tab().unwrap().id, tab);
    assert_ne!(desk.pane(), elsewhere);
    // However it is asked for, there is one tab of it.
    desk.model
        .chat
        .layout
        .open(tab_content("r1"), Some(elsewhere), false);
    let tabs = desk.contents();
    let of_it = tabs.iter().filter(|c| **c == tab_content("r1"));
    assert_eq!(of_it.count(), 1);
}

#[test]
fn a_room_that_opens_after_the_session_ended_is_left_again() {
    let mut desk = with_activities();
    opened(&mut desk, a_room("r1", GENERAL, CHESS, MIA));
    let out = activity(&mut desk, ActivityAction::Join(room_id("r1")));
    let (req_id, old) = (request(&out), desk.epoch);
    desk.chat(ChatEvent::SessionClosed);
    desk.open_session();
    let event = ActivityEvent::Joined {
        req_id,
        room: room_id("r1"),
        result: Ok(()),
    };
    let out = desk.model.activity_event(old, event, desk.now);
    let leave = ActivityEffect::LeaveRoom(room_id("r1"));
    assert_eq!(out.activities, [(old, leave)]);
    assert!(in_rooms(&desk).is_empty() && !has_tab(&desk, "r1"));
}

#[test]
fn ending_a_room_asks_first_and_says_what_it_does() {
    let mut desk = with_activities();
    opened(&mut desk, a_room("r1", GENERAL, CHESS, ME));
    activity(&mut desk, ActivityAction::AskEnd(room_id("r1")));
    assert_eq!(asks(&desk), Some("This ends Chess for everyone in it."));
    let dialog = desk.model.ui.confirm.clone().unwrap();
    assert_eq!(dialog.title, "End activity");
    assert_eq!(dialog.confirm_label, "End activity");
    let out = desk.act(Action::ConfirmDialog);
    let end = ActivityEffect::EndRoom(room_id("r1"));
    assert_eq!(effects(&out), [end]);
    let error = ActivityError::Other("It is over".into());
    let room = room_id("r1");
    told(&mut desk, ActivityEvent::EndFailed { room, error });
    assert_eq!(notices(&desk), ["It is over"]);
}

#[test]
fn the_question_whether_to_end_a_room_goes_with_the_room() {
    let mut desk = with_activities();
    opened(&mut desk, a_room("r1", GENERAL, CHESS, ME));
    activity(&mut desk, ActivityAction::AskEnd(room_id("r1")));
    ready_with_rooms(&mut desk, Vec::new());
    assert_eq!(asks(&desk), None);
}

#[test]
fn a_room_is_ended_only_by_who_still_may_when_the_question_is_answered() {
    let answers = |change: fn(&mut Desk)| {
        let mut desk = with_rights(P(EVERYBODYS.0 | P::MANAGE_MESSAGES.0));
        opened(&mut desk, a_room("r1", GENERAL, CHESS, MIA));
        join(&mut desk, "r1");
        activity(&mut desk, ActivityAction::AskEnd(room_id("r1")));
        assert!(asks(&desk).is_some());
        change(&mut desk);
        effects(&desk.act(Action::ConfirmDialog))
    };
    let end = ActivityEffect::EndRoom(room_id("r1"));
    assert_eq!(answers(|_| {}), [end]);
    let without_right = answers(|desk| {
        let taken = vec![for_role(50, P(0), P::MANAGE_MESSAGES)];
        set(desk, GENERAL, taken);
        assert!(!desk.model.can_end_room(&room_id("r1")));
    });
    assert_eq!(without_right, []);
    let over = answers(|desk| {
        session(desk, "r1", RoomStatus::Closed, false);
    });
    assert_eq!(over, []);
}

#[test]
fn the_banner_says_what_is_the_matter_with_a_room() {
    let mut desk = in_a_room();
    let mut says = |status, reason: Option<&str>| {
        let facts = RoomFacts {
            status,
            close_reason: reason.map(Into::into),
            failure: (status == RoomStatus::Failed).then_some(RoomFailure::NoEndpoint),
            busy: false,
        };
        let room = room_id("r1");
        told(&mut desk, ActivityEvent::Session { room, facts });
        desk.model.room_banner(&room_id("r1"))
    };
    assert_eq!(says(RoomStatus::Joined, None), None);
    assert_eq!(says(RoomStatus::Reconnecting, None), Some("Reconnecting"));
    assert_eq!(
        says(RoomStatus::Failed, None),
        Some("This server has no room endpoint configured")
    );
    for (reason, text) in [
        (Some("empty"), "Everyone left"),
        (Some("forced"), "The activity was ended"),
        (Some("shutdown"), "The server is restarting"),
        (Some("channel_deleted"), "The channel was deleted"),
        (Some("error"), "The activity stopped because of an error"),
        (Some("removed"), "You were removed from this activity"),
        (Some("other"), "The activity ended"),
        (None, "The activity ended"),
    ] {
        assert_eq!(says(RoomStatus::Closed, reason), Some(text));
    }
}

// ── The tab ────────────────────────────────────────────────────────────────

#[test]
fn an_activitys_tab_is_pinned_and_cannot_be_unpinned() {
    let mut desk = in_a_room();
    let tab = desk.tab_of(&tab_content("r1"));
    let pinned = |desk: &Desk| desk.model.chat.layout.tab(tab).unwrap().pinned;
    assert!(pinned(&desk));
    let menu = desk.model.tab_menu(tab, 2_000.0, 2_000.0);
    assert!(!menu.contains(&TabMenuItem::Unpin) && !menu.contains(&TabMenuItem::Pin));
    desk.tab(TabAction::Unpin(tab));
    assert!(pinned(&desk));
    // As a preview it would have gone now, and we with it.
    let out = desk.open(GENERAL);
    assert!(has_tab(&desk, "r1") && left(&out).is_empty());
}

#[test]
fn an_activitys_tab_is_not_saved_with_the_others() {
    let mut desk = in_a_room();
    desk.open(GENERAL);
    let chat = desk.tab_of(&chat_of(GENERAL));
    desk.tab(TabAction::Pin(chat));
    let out = desk.wait(1_000);
    let saved = out.files.iter().find_map(|file| match file {
        FileWrite::TabLayouts(layouts) => Some(layouts[HOST].clone()),
        _ => None,
    });
    let panes = saved.expect("the tabs are written").panes;
    assert_eq!(panes[0].tabs, [Some(chat_of(GENERAL))]);
}

#[test]
fn closing_the_tab_leaves_the_room_and_it_is_not_reopened() {
    let mut desk = in_a_room();
    desk.open(GAMES);
    close_tab(&mut desk, &chat_of(GAMES));
    let out = close_tab(&mut desk, &tab_content("r1"));
    assert_eq!(left(&out), [room_id("r1")]);
    assert!(in_rooms(&desk).is_empty() && asks(&desk).is_none());
    // The tab closed before it comes back instead.
    let out = desk.tab(TabAction::Reopen);
    assert_eq!(desk.contents(), [chat_of(GAMES)]);
    assert!(effects(&out).is_empty());
}

#[test]
fn every_way_of_closing_tabs_asks_before_it_costs_a_round() {
    type Way = fn(&mut Desk) -> TabAction;
    let ways: [(&str, Way); 6] = [
        ("close", |d| TabAction::Close(d.tab_of(&tab_content("r1")))),
        ("menu", |d| TabAction::Menu {
            tab: d.tab_of(&tab_content("r1")),
            item: TabMenuItem::Close,
        }),
        ("others", |d| {
            TabAction::CloseOthers(d.tab_of(&chat_of(GAMES)))
        }),
        ("to the right", |d| {
            TabAction::CloseToRight(d.tab_of(&chat_of(GAMES)))
        }),
        ("shortcut", |d| {
            let tab = d.tab_of(&tab_content("r1"));
            d.tab(TabAction::Activate(tab));
            TabAction::Shortcut(AppShortcut::CloseTab)
        }),
        ("pane", |d| {
            let tab = d.tab_of(&tab_content("r1"));
            let side = Side::Right;
            d.tab(TabAction::Split { tab, side });
            TabAction::ClosePane(d.pane())
        }),
    ];
    for (what, way) in ways {
        // Games, then the room.
        let mut desk = with_activities();
        desk.open(GAMES);
        let games = desk.tab_of(&chat_of(GAMES));
        desk.tab(TabAction::Pin(games));
        opened(&mut desk, a_room("r1", GENERAL, CHESS, MIA));
        join(&mut desk, "r1");
        session(&mut desk, "r1", RoomStatus::Joined, true);

        let action = way(&mut desk);
        let out = desk.tab(action.clone());
        assert_eq!(asks(&desk), Some("Leaving forfeits the round"), "{what}");
        assert!(left(&out).is_empty() && has_tab(&desk, "r1"), "{what}");
        desk.act(Action::CancelDialog);
        assert!(has_tab(&desk, "r1"), "{what}");

        desk.tab(action);
        let out = desk.act(Action::ConfirmDialog);
        assert_eq!(left(&out), [room_id("r1")], "{what}");
        assert!(!has_tab(&desk, "r1") && has_tab_of_games(&desk), "{what}");
    }
}

fn has_tab_of_games(desk: &Desk) -> bool {
    desk.contents().contains(&chat_of(GAMES))
}

#[test]
fn a_round_that_is_over_or_cannot_be_played_is_left_without_a_question() {
    for status in [RoomStatus::Closed, RoomStatus::Failed] {
        let mut desk = mid_round();
        session(&mut desk, "r1", status, true);
        let out = close_tab(&mut desk, &tab_content("r1"));
        assert!(asks(&desk).is_none());
        assert_eq!(left(&out), [room_id("r1")]);
    }
    // While it reconnects our seat is held.
    let mut desk = mid_round();
    session(&mut desk, "r1", RoomStatus::Reconnecting, true);
    close_tab(&mut desk, &tab_content("r1"));
    assert!(asks(&desk).is_some());
}

#[test]
fn the_question_about_a_round_outlasts_a_change_of_the_call() {
    let mut desk = mid_round();
    close_tab(&mut desk, &tab_content("r1"));
    desk.join(GENERAL);
    assert!(asks(&desk).is_some());
}

#[test]
fn the_question_about_a_round_goes_when_its_room_is_over() {
    for status in [RoomStatus::Closed, RoomStatus::Failed] {
        let mut desk = mid_round();
        close_tab(&mut desk, &tab_content("r1"));
        // While it reconnects our seat is held.
        session(&mut desk, "r1", RoomStatus::Reconnecting, true);
        assert!(asks(&desk).is_some());
        let out = session(&mut desk, "r1", status, true);
        assert_eq!(asks(&desk), None);
        assert!(out.changed.contains(Changed::OVERLAY));
        assert!(has_tab(&desk, "r1"));
    }

    let mut desk = mid_round();
    close_tab(&mut desk, &tab_content("r1"));
    without_channel(&mut desk, GENERAL);
    assert_eq!(asks(&desk), None);
}

#[test]
fn the_question_about_two_rounds_stays_until_both_rooms_are_over() {
    let mut desk = mid_round();
    opened(&mut desk, a_room("r2", GENERAL, CHESS, MIA));
    join(&mut desk, "r2");
    session(&mut desk, "r2", RoomStatus::Joined, true);
    desk.open(GAMES);
    let games = desk.tab_of(&chat_of(GAMES));
    desk.tab(TabAction::CloseOthers(games));
    assert!(asks(&desk).is_some());
    session(&mut desk, "r1", RoomStatus::Closed, true);
    assert!(asks(&desk).is_some());
    session(&mut desk, "r2", RoomStatus::Closed, true);
    assert_eq!(asks(&desk), None);
}

#[test]
fn the_question_about_a_round_goes_with_the_session() {
    // The session ends, or another begins without a word of the end of this one.
    let ends: [fn(&mut Desk) -> Outcome; 2] = [
        |desk| desk.chat(ChatEvent::SessionClosed),
        |desk| desk.open_session(),
    ];
    for end in ends {
        let mut desk = mid_round();
        close_tab(&mut desk, &tab_content("r1"));
        assert!(asks(&desk).is_some());
        let out = end(&mut desk);
        assert_eq!(asks(&desk), None);
        assert!(out.changed.contains(Changed::OVERLAY));
    }
}

#[test]
fn closing_another_tab_in_the_middle_of_a_round_asks_nothing() {
    let mut desk = mid_round();
    desk.open(GENERAL);
    close_tab(&mut desk, &chat_of(GENERAL));
    assert!(asks(&desk).is_none());
}

#[test]
fn a_room_that_is_over_keeps_its_tab_until_that_is_closed() {
    let mut desk = in_a_room();
    let closed = ActivityRoomClosed {
        room_id: room_id("r1"),
        channel_id: id(GENERAL),
    };
    let update = ActivityRoomUpdate {
        room_id: room_id("r1"),
        channel_id: id(GENERAL),
        clients: vec![id(MIA), id(ME)],
        detail: None,
    };
    desk.chat(ChatEvent::ActivityRoomUpdated(update));
    desk.chat(ChatEvent::ActivityRoomClosed(closed));
    session(&mut desk, "r1", RoomStatus::Closed, false);
    let held = &desk.model.activities.sessions()[&room_id("r1")];
    assert_eq!(held.room.clients.len(), 2, "as it was last listed");
    assert!(desk.model.activities.rooms().is_empty());
    assert!(has_tab(&desk, "r1"));
    assert_eq!(desk.model.tab_title(&tab_content("r1")), "Chess");
}

#[test]
fn the_tab_goes_with_the_rooms_channel_even_when_the_room_was_over() {
    for over in [false, true] {
        let mut desk = in_a_room();
        if over {
            ready_with_rooms(&mut desk, Vec::new());
            session(&mut desk, "r1", RoomStatus::Closed, false);
        }
        let out = without_channel(&mut desk, GENERAL);
        assert!(!has_tab(&desk, "r1"));
        assert_eq!(left(&out), [room_id("r1")]);
    }
}

#[test]
fn a_disconnect_leaves_every_room_and_closes_every_tab_and_window() {
    let mut desk = mid_round();
    opened(&mut desk, a_room("r2", GAMES, CHESS, MIA));
    join(&mut desk, "r2");
    pop_out(&mut desk, "r2");
    let before = desk.epoch;
    let out = desk.chat(ChatEvent::SessionClosed);
    assert_eq!(left(&out), [room_id("r1"), room_id("r2")]);
    assert!(out.activities.iter().all(|(epoch, _)| *epoch == before));
    let activities = &desk.model.activities;
    assert!(activities.sessions().is_empty() && activities.popouts().is_empty());
    assert!(activities.rooms().is_empty() && !activities.supported());
    assert!(!has_tab(&desk, "r1") && !has_tab(&desk, "r2"));
    assert!(asks(&desk).is_none());
}

#[test]
fn a_new_session_leaves_the_rooms_of_one_that_never_ended() {
    let mut desk = in_a_room();
    let before = desk.epoch;
    let out = desk.open_session();
    let leave = ActivityEffect::LeaveRoom(room_id("r1"));
    assert_eq!(out.activities, [(before, leave)]);
    assert!(!has_tab(&desk, "r1") && desk.model.activities.rooms().is_empty());
}

#[test]
fn quitting_leaves_every_room_and_closes_every_window() {
    let mut desk = in_a_room();
    pop_out(&mut desk, "r1");
    let out = desk.act(Action::Quit);
    assert_eq!(left(&out), [room_id("r1")]);
    assert!(desk.model.activities.popouts().is_empty());
}

#[test]
fn a_lost_connection_that_comes_back_keeps_the_rooms() {
    let mut desk = in_a_room();
    let mut out = desk.account(pylon_call_api::EventLink::Reconnecting { attempt: 1 });
    out.then(desk.account(pylon_call_api::EventLink::Connected));
    assert!(left(&out).is_empty() && has_tab(&desk, "r1"));
}

// ── Watch together ─────────────────────────────────────────────────────────

fn watch(desk: &mut Desk, embed: EmbedKey) -> Outcome {
    activity(desk, ActivityAction::WatchTogether(embed))
}

fn added(desk: &mut Desk, req_id: u64, result: Result<(), String>) -> Outcome {
    told(desk, ActivityEvent::VideoAdded { req_id, result })
}

/// The room a video was given to.
fn given_to(out: &Outcome) -> Option<RoomId> {
    let mut effects = effects(out).into_iter();
    effects.find_map(|effect| match effect {
        ActivityEffect::AddVideo { room, .. } => Some(room),
        _ => None,
    })
}

fn watch_room(name: &str, channel: u64, opened_at: u64) -> ActivityRoom {
    ActivityRoom {
        opened_at,
        ..a_room(name, channel, WATCH_TOGETHER, MIA)
    }
}

#[test]
fn a_video_goes_to_our_own_watch_together_room_first() {
    let mut desk = with_a_video();
    opened(&mut desk, watch_room("older", GENERAL, 1));
    opened(&mut desk, watch_room("ours", GENERAL, 2));
    opened(&mut desk, watch_room("elsewhere", GAMES, 0));
    join(&mut desk, "elsewhere");
    join(&mut desk, "ours");
    desk.open(GENERAL);
    let key = embed(GENERAL, 10, 1);
    let out = watch(&mut desk, key.clone());
    let wanted = ActivityEffect::AddVideo {
        req_id: request(&out),
        room: room_id("ours"),
        video_id: "bbb".into(),
        title: Some("Clocks".into()),
    };
    assert_eq!(effects(&out), [wanted]);
    assert_eq!(desk.model.watch_button(&key), WatchButton::Busy);
    // The button cannot be pressed while it is busy.
    assert!(effects(&watch(&mut desk, key.clone())).is_empty());

    let mut out = added(&mut desk, request(&out), Ok(()));
    assert_eq!(desk.model.watch_button(&key), WatchButton::Added);
    // It is over after two seconds, by the wake-ups that were asked for.
    let end = desk.now + Duration::from_secs(2);
    while desk.now < end {
        assert_eq!(desk.model.watch_button(&key), WatchButton::Added);
        let next = out.wake_at.expect("a time to be woken at");
        assert!(next <= end);
        let wait = next.duration_since(desk.now).as_millis() as u64;
        out = desk.wait(wait.max(1));
    }
    assert_eq!(desk.model.watch_button(&key), WatchButton::Idle);
    assert!(out.changed.contains(Changed::ACTIVITIES));
}

#[test]
fn a_video_goes_to_the_oldest_open_room_when_we_are_in_none() {
    let mut desk = with_a_video();
    opened(&mut desk, watch_room("newer", GENERAL, 2));
    opened(&mut desk, watch_room("older", GENERAL, 1));
    let key = embed(GENERAL, 10, 0);
    let out = watch(&mut desk, key.clone());
    assert!(matches!(
        &effects(&out)[..],
        [ActivityEffect::JoinRoom { room, .. }] if room.id == room_id("older")
    ));
    assert_eq!(desk.model.watch_button(&key), WatchButton::Busy);
    let out = joined(&mut desk, request(&out), "older", Ok(()));
    assert_eq!(given_to(&out), Some(room_id("older")));
    assert!(has_tab(&desk, "older"));
    added(&mut desk, request(&out), Ok(()));
    // The room is in front with the video in it, so the button need not say so.
    assert_eq!(desk.model.watch_button(&key), WatchButton::Idle);
}

#[test]
fn a_video_goes_to_the_oldest_of_the_rooms_we_are_in() {
    // Their ids are in the other order.
    let mut desk = with_a_video();
    opened(&mut desk, watch_room("a-newer", GENERAL, 2));
    opened(&mut desk, watch_room("b-older", GENERAL, 1));
    join(&mut desk, "a-newer");
    join(&mut desk, "b-older");
    desk.open(GENERAL);
    let out = watch(&mut desk, embed(GENERAL, 10, 0));
    assert_eq!(given_to(&out), Some(room_id("b-older")));
}

#[test]
fn a_video_passes_over_a_room_of_ours_that_is_over() {
    for status in [RoomStatus::Closed, RoomStatus::Failed] {
        let mut desk = with_a_video();
        opened(&mut desk, watch_room("ours", GENERAL, 1));
        join(&mut desk, "ours");
        // The room says so itself before the list does.
        session(&mut desk, "ours", status, false);
        desk.open(GENERAL);
        let out = watch(&mut desk, embed(GENERAL, 10, 0));
        assert!(matches!(
            &effects(&out)[..],
            [ActivityEffect::OpenRoom { activity_id, .. }] if activity_id == WATCH_TOGETHER
        ));
        assert_eq!(desk.fronts(), [chat_of(GENERAL)]);

        opened(&mut desk, watch_room("hers", GENERAL, 2));
        let (req_id, result) = (request(&out), Err(ActivityError::ChannelFull));
        told(&mut desk, ActivityEvent::Opened { req_id, result });
        let out = watch(&mut desk, embed(GENERAL, 10, 0));
        assert!(matches!(
            &effects(&out)[..],
            [ActivityEffect::JoinRoom { room, .. }] if room.id == room_id("hers")
        ));
    }
}

#[test]
fn the_button_is_not_offered_for_a_room_of_ours_that_is_over_alone() {
    let mut desk = with_rights(P::VIEW_CHANNEL);
    desk.chat(ChatEvent::ActivitySupport(Default::default()));
    let (req_id, result) = (
        request(&support(&mut desk)),
        Ok(vec![listed(WATCH_TOGETHER, "Watch Together")]),
    );
    told(&mut desk, ActivityEvent::Catalogue { req_id, result });
    opened(&mut desk, watch_room("ours", GENERAL, 1));
    join(&mut desk, "ours");
    assert!(desk.model.offers_watch_together(&id(GENERAL)));
    session(&mut desk, "ours", RoomStatus::Closed, false);
    assert!(!desk.model.offers_watch_together(&id(GENERAL)));
}

#[test]
fn a_video_opens_a_new_room_after_the_server_did_not_know_the_listed_one() {
    let mut desk = with_a_video();
    opened(&mut desk, watch_room("dead", GENERAL, 1));
    let key = embed(GENERAL, 10, 0);
    let out = watch(&mut desk, key.clone());
    let gone = Err(ActivityError::RoomNotFound);
    joined(&mut desk, request(&out), "dead", gone);
    assert_eq!(desk.model.watch_button(&key), WatchButton::Idle);
    let out = watch(&mut desk, key);
    assert!(matches!(
        &effects(&out)[..],
        [ActivityEffect::OpenRoom { activity_id, .. }] if activity_id == WATCH_TOGETHER
    ));
}

#[test]
fn a_video_opens_a_room_when_there_is_none_and_a_second_goes_to_the_same() {
    let mut desk = with_a_video();
    let (first, second) = (embed(GENERAL, 10, 0), embed(GENERAL, 11, 0));
    let out = watch(&mut desk, first.clone());
    let req_id = request(&out);
    assert!(matches!(
        &effects(&out)[..],
        [ActivityEffect::OpenRoom { activity_id, .. }] if activity_id == WATCH_TOGETHER
    ));
    assert!(effects(&watch(&mut desk, second.clone())).is_empty());
    let result = Ok(watch_room("new", GENERAL, 1));
    let out = told(&mut desk, ActivityEvent::Opened { req_id, result });
    let videos: BTreeSet<String> = effects(&out)
        .into_iter()
        .filter_map(|effect| match effect {
            ActivityEffect::AddVideo { video_id, .. } => Some(video_id),
            _ => None,
        })
        .collect();
    assert_eq!(videos, ["aaa", "ccc"].map(String::from).into());
}

#[test]
fn a_refused_video_says_why_and_the_button_is_back() {
    let key = embed(GENERAL, 10, 0);
    let mut desk = with_a_video();
    opened(&mut desk, watch_room("ours", GENERAL, 1));
    join(&mut desk, "ours");
    desk.open(GENERAL);
    let out = watch(&mut desk, key.clone());
    added(&mut desk, request(&out), Err("The queue is full".into()));
    assert_eq!(notices(&desk), ["The queue is full"]);
    assert_eq!(desk.model.watch_button(&key), WatchButton::Idle);

    let mut desk = with_a_video();
    let out = watch(&mut desk, key.clone());
    let (req_id, result) = (request(&out), Err(ActivityError::ChannelFull));
    told(&mut desk, ActivityEvent::Opened { req_id, result });
    assert_eq!(notices(&desk).len(), 1);
    assert_eq!(desk.model.watch_button(&key), WatchButton::Idle);
}

#[test]
fn a_video_on_its_way_to_a_room_we_left_is_forgotten() {
    let key = embed(GENERAL, 10, 0);
    let mut desk = with_a_video();
    opened(&mut desk, watch_room("ours", GENERAL, 1));
    join(&mut desk, "ours");
    desk.open(GENERAL);
    let out = watch(&mut desk, key.clone());
    close_tab(&mut desk, &tab_content("ours"));
    assert_eq!(desk.model.watch_button(&key), WatchButton::Idle);
    added(
        &mut desk,
        request(&out),
        Err("Couldn't reach the room".into()),
    );
    assert!(notices(&desk).is_empty());
}

#[test]
fn watching_together_stops_the_video_in_the_chat() {
    let mut desk = playing();
    watch(&mut desk, embed(GENERAL, 11, 0));
    assert_eq!(plays(&desk), None);
}

#[test]
fn the_button_is_offered_where_there_is_a_room_or_one_may_be_opened() {
    let mut desk = with_rights(P::VIEW_CHANNEL);
    let offered = |desk: &Desk, channel| desk.model.offers_watch_together(&id(channel));
    // The server's activities are not known yet.
    assert!(!offered(&desk, MIA_DM));
    let mut desk2 = with_activities();
    assert!(offered(&desk2, GENERAL));
    desk2.chat(ChatEvent::ActivitySupport(Default::default()));
    assert!(!offered(&desk2, GENERAL));

    let out = {
        desk.chat(ChatEvent::ActivitySupport(Default::default()));
        support(&mut desk)
    };
    let (req_id, result) = (
        request(&out),
        Ok(vec![listed(WATCH_TOGETHER, "Watch Together")]),
    );
    told(&mut desk, ActivityEvent::Catalogue { req_id, result });
    assert!(offered(&desk, MIA_DM) && !offered(&desk, GENERAL));
    opened(&mut desk, watch_room("hers", GENERAL, 1));
    assert!(offered(&desk, GENERAL));
}

// ── The video in the chat ──────────────────────────────────────────────────

#[test]
fn starting_a_video_ends_the_one_that_played() {
    let mut desk = playing();
    let first = desk.model.activities.inline().unwrap().player;
    // The same one again is no new start.
    play(&mut desk, embed(GENERAL, 10, 0));
    assert_eq!(desk.model.activities.inline().unwrap().player, first);
    play(&mut desk, embed(GENERAL, 11, 0));
    let now = desk.model.activities.inline().unwrap();
    assert_eq!(now.video_id, "ccc");
    assert_ne!(now.player, first);
}

#[test]
fn a_video_plays_only_from_a_chat_in_front() {
    let mut desk = with_a_video();
    let pane = PaneId(999);
    let embed_ = embed(GENERAL, 10, 0);
    activity(
        &mut desk,
        ActivityAction::PlayInline {
            pane,
            embed: embed_,
        },
    );
    assert_eq!(plays(&desk), None);
    play(&mut desk, embed(GENERAL, 10, 7));
    assert_eq!(plays(&desk), None);
}

#[test]
fn another_tab_in_front_ends_the_video() {
    let mut desk = playing();
    let general = desk.tab_of(&chat_of(GENERAL));
    desk.tab(TabAction::Pin(general));
    assert_eq!(plays(&desk), Some("aaa"));
    let out = desk.open(GAMES);
    assert_eq!(plays(&desk), None);
    assert!(out.changed.contains(Changed::ACTIVITIES));
    // Coming back does not start it again.
    desk.open(GENERAL);
    assert_eq!(plays(&desk), None);
}

#[test]
fn the_video_goes_along_when_its_tab_is_moved_beside_another() {
    let mut desk = playing();
    let general = desk.tab_of(&chat_of(GENERAL));
    desk.tab(TabAction::Pin(general));
    opened(&mut desk, a_room("r1", GENERAL, CHESS, MIA));
    let player = desk.model.activities.inline().unwrap().player;
    desk.tab(TabAction::OpenProfile(id(MIA)));
    assert_eq!(plays(&desk), None);
    desk.tab(TabAction::Activate(general));
    play(&mut desk, embed(GENERAL, 10, 0));
    desk.tab(TabAction::Split {
        tab: general,
        side: Side::Right,
    });
    let inline = desk.model.activities.inline().unwrap();
    assert_ne!(inline.player, player);
    assert_eq!((inline.pane, inline.tab), (desk.pane(), general));
}

#[test]
fn the_video_plays_on_when_its_channels_call_is_joined() {
    let mut desk = playing();
    desk.join(GENERAL);
    assert_eq!(plays(&desk), Some("aaa"));
}

#[test]
fn the_video_plays_on_when_the_call_takes_over_its_tab() {
    let mut desk = playing();
    let general = desk.tab_of(&chat_of(GENERAL));
    desk.tab(TabAction::Pin(general));
    desk.join(GAMES);
    assert_eq!(plays(&desk), Some("aaa"));
    // The call's own chat tab becomes the one of General, and the one there was goes.
    desk.join(GENERAL);
    let now = desk.tab_of(&chat_of(GENERAL));
    assert_ne!(now, general);
    let inline = desk.model.activities.inline().expect("it plays on");
    assert_eq!(inline.tab, now);
}

#[test]
fn a_link_that_was_taken_away_while_we_were_offline_ends_its_video() {
    let mut desk = playing();
    let out = desk.ready_with(&[(GENERAL, Some(11), Some(11))], true, None);
    let page = vec![
        message(GENERAL, 10, MIA),
        with_videos(GENERAL, 11, &["ccc"]),
    ];
    desk.answer_latest(GENERAL, page, &out.chat);
    assert_eq!(plays(&desk), None);
}

#[test]
fn a_deleted_message_ends_its_video_and_another_does_not() {
    let mut desk = playing();
    let delete = |n| ChatEvent::MessageDeleted {
        channel: id(GENERAL),
        message_id: id(n),
        last_message_id: None,
    };
    desk.chat(delete(11));
    assert_eq!(plays(&desk), Some("aaa"));
    desk.chat(delete(10));
    assert_eq!(plays(&desk), None);
}

#[test]
fn an_edit_that_takes_the_link_away_ends_its_video() {
    let mut desk = playing();
    let edit = |ids: &[&str]| ChatEvent::MessageUpdated {
        channel: id(GENERAL),
        message: with_videos(GENERAL, 10, ids),
    };
    desk.chat(edit(&["bbb", "aaa"]));
    let inline = desk.model.activities.inline().unwrap();
    assert_eq!((inline.video_id.as_str(), inline.embed.index), ("aaa", 1));
    desk.chat(edit(&["bbb"]));
    assert_eq!(plays(&desk), None);
}

#[test]
fn an_edit_ends_the_video_though_its_message_is_no_longer_loaded() {
    let mut desk = playing();
    // The feed was scrolled far away from it: another part of the chat is loaded.
    let out = desk.ready_with(&[(GENERAL, Some(500), Some(500))], true, None);
    desk.answer_latest(GENERAL, vec![message(GENERAL, 500, MIA)], &out.chat);
    let window = desk.model.chat.messages.window(&id(GENERAL));
    assert!(window.message(&id(10)).is_none());
    assert_eq!(plays(&desk), Some("aaa"), "out of sight it plays on");
    desk.chat(ChatEvent::MessageUpdated {
        channel: id(GENERAL),
        message: message(GENERAL, 10, MIA),
    });
    assert_eq!(plays(&desk), None);
}

#[test]
fn a_deleted_channel_or_a_disconnect_ends_the_video() {
    let mut desk = playing();
    without_channel(&mut desk, GENERAL);
    assert_eq!(plays(&desk), None);
    let mut desk = playing();
    desk.chat(ChatEvent::SessionClosed);
    assert_eq!(plays(&desk), None);
}

// ── Windows ────────────────────────────────────────────────────────────────

#[test]
fn several_things_can_have_windows_at_once() {
    let mut desk = playing();
    let first = popped_video(&mut desk);
    play(&mut desk, embed(GENERAL, 11, 0));
    let second = popped_video(&mut desk);
    opened(&mut desk, a_room("r1", GENERAL, CHESS, MIA));
    join(&mut desk, "r1");
    let third = pop_out(&mut desk, "r1");
    let popouts = desk.model.activities.popouts();
    assert_eq!(
        popouts.keys().copied().collect::<Vec<_>>(),
        [first, second, third]
    );
    // A room has one window.
    activity(&mut desk, ActivityAction::PopOut(room_id("r1")));
    assert_eq!(desk.model.activities.popouts().len(), 3);
    let out = activity(&mut desk, ActivityAction::FocusPopout(second));
    assert_eq!(effects(&out), [ActivityEffect::FocusPopout(second)]);
}

#[test]
fn popping_the_video_out_keeps_its_player_and_frees_the_chat_for_another() {
    let mut desk = playing();
    let player = desk.model.activities.inline().unwrap().player;
    let id_ = popped_video(&mut desk);
    assert_eq!(plays(&desk), None);
    let popout = desk.model.activities.popouts()[&id_].clone();
    assert_eq!(popout.player, Some(player));
    let target = PopoutTarget::YouTube {
        video_id: "aaa".into(),
        title: Some("Clocks".into()),
        origin_channel: id(GENERAL),
    };
    assert_eq!(popout.target, target);
    // Neither another video nor another tab ends it.
    play(&mut desk, embed(GENERAL, 11, 0));
    desk.open(GAMES);
    assert!(desk.model.activities.popouts().contains_key(&id_));
}

#[test]
fn closing_an_activitys_window_puts_it_back_into_its_tab() {
    let mut desk = mid_round();
    let popout = pop_out(&mut desk, "r1");
    let stands = desk.model.popped_out_room(&room_id("r1")).unwrap();
    assert_eq!((stands.popout, stands.name.as_str()), (popout, "Chess"));
    let out = activity(&mut desk, ActivityAction::ClosePopout(popout));
    assert!(left(&out).is_empty() && asks(&desk).is_none());
    assert_eq!(in_rooms(&desk), ["r1"]);
    assert!(desk.model.popped_out_room(&room_id("r1")).is_none());
}

#[test]
fn bringing_an_activity_back_shows_its_tab() {
    let mut desk = in_a_room();
    let popout = pop_out(&mut desk, "r1");
    desk.open(GENERAL);
    activity(&mut desk, ActivityAction::BringBack(popout));
    assert_eq!(desk.fronts(), [tab_content("r1")]);
    assert!(desk.model.activities.popouts().is_empty());
}

#[test]
fn closing_a_videos_window_ends_it() {
    let mut desk = playing();
    let popout = popped_video(&mut desk);
    activity(&mut desk, ActivityAction::ClosePopout(popout));
    assert!(desk.model.activities.popouts().is_empty());
    assert_eq!(plays(&desk), None);
}

#[test]
fn closing_the_tab_of_a_popped_out_room_closes_the_window_and_leaves_after_the_question() {
    let mut desk = mid_round();
    let popout = pop_out(&mut desk, "r1");
    close_tab(&mut desk, &tab_content("r1"));
    assert!(asks(&desk).is_some());
    assert!(desk.model.activities.popouts().contains_key(&popout));
    let out = desk.act(Action::ConfirmDialog);
    assert_eq!(left(&out), [room_id("r1")]);
    assert!(desk.model.activities.popouts().is_empty());
}

// ── Fullscreen ─────────────────────────────────────────────────────────────

fn fills(desk: &Desk, window: HostWindow) -> Option<FullscreenTarget> {
    desk.model.activities.fullscreen(window).cloned()
}

fn toggle(desk: &mut Desk, target: FullscreenTarget) -> Outcome {
    activity(desk, ActivityAction::ToggleFullscreen(target))
}

fn asks_fullscreen(desk: &mut Desk, name: &str, on: bool) -> Outcome {
    let room = room_id(name);
    told(desk, ActivityEvent::Fullscreen { room, on })
}

#[test]
fn a_rooms_view_makes_the_window_it_is_in_fullscreen() {
    let mut desk = in_a_room();
    let of_room = Some(FullscreenTarget::Activity(room_id("r1")));
    asks_fullscreen(&mut desk, "r1", true);
    asks_fullscreen(&mut desk, "r1", true);
    assert_eq!(fills(&desk, HostWindow::Main), of_room);
    assert!(desk.model.wants_fullscreen());
    asks_fullscreen(&mut desk, "r1", false);
    assert_eq!(fills(&desk, HostWindow::Main), None);
    assert!(!desk.model.wants_fullscreen());

    let popout = HostWindow::Popout(pop_out(&mut desk, "r1"));
    asks_fullscreen(&mut desk, "r1", true);
    assert_eq!(fills(&desk, popout), of_room);
    assert_eq!(fills(&desk, HostWindow::Main), None);
    assert!(!desk.model.wants_fullscreen());
    activity(&mut desk, ActivityAction::LeaveFullscreen(popout));
    assert_eq!(fills(&desk, popout), None);
}

#[test]
fn a_room_behind_another_tab_cannot_take_the_window() {
    let mut desk = in_a_room();
    desk.open(GENERAL);
    asks_fullscreen(&mut desk, "r1", true);
    assert_eq!(fills(&desk, HostWindow::Main), None);
    assert!(!desk.model.wants_fullscreen());
}

#[test]
fn escape_closes_menus_and_dialogs_before_it_leaves_an_activitys_fullscreen() {
    let mut desk = with_activities();
    // Our own room, which we may end.
    opened(&mut desk, a_room("r1", GENERAL, CHESS, ME));
    join(&mut desk, "r1");
    toggle(&mut desk, FullscreenTarget::Activity(room_id("r1")));
    desk.window(true, false, true);
    activity(&mut desk, ActivityAction::AskEnd(room_id("r1")));
    desk.act(Action::OpenMenu(OpenMenu::Status));
    assert!(desk.model.ui.confirm.is_some());
    desk.act(Action::Escape);
    assert!(desk.model.ui.open_menu.is_none());
    assert!(desk.model.ui.confirm.is_some());
    desk.act(Action::Escape);
    assert!(desk.model.ui.confirm.is_none());
    assert!(desk.model.wants_fullscreen());
    desk.act(Action::Escape);
    assert_eq!(fills(&desk, HostWindow::Main), None);
    assert!(!desk.model.wants_fullscreen());
    assert!(has_tab(&desk, "r1"));
}

#[test]
fn fullscreen_ends_with_what_filled_the_window() {
    // The video of the chat.
    let mut desk = playing();
    toggle(&mut desk, FullscreenTarget::InlineYouTube);
    assert!(desk.model.wants_fullscreen());
    desk.chat(ChatEvent::MessageDeleted {
        channel: id(GENERAL),
        message_id: id(10),
        last_message_id: None,
    });
    assert!(!desk.model.wants_fullscreen() && fills(&desk, HostWindow::Main).is_none());

    // A room that is over, one that got a window of its own, and one whose tab went.
    type End = fn(&mut Desk);
    let ends: [End; 4] = [
        |desk| {
            session(desk, "r1", RoomStatus::Closed, false);
        },
        |desk| {
            pop_out(desk, "r1");
        },
        |desk| {
            close_tab(desk, &tab_content("r1"));
        },
        |desk| {
            desk.open(GENERAL);
        },
    ];
    for end in ends {
        let mut desk = in_a_room();
        toggle(&mut desk, FullscreenTarget::Activity(room_id("r1")));
        assert!(desk.model.wants_fullscreen());
        end(&mut desk);
        assert!(!desk.model.wants_fullscreen() && fills(&desk, HostWindow::Main).is_none());
    }

    // A window that is closed.
    let mut desk = playing();
    let popout = popped_video(&mut desk);
    toggle(&mut desk, FullscreenTarget::PopoutYouTube(popout));
    assert!(fills(&desk, HostWindow::Popout(popout)).is_some());
    activity(&mut desk, ActivityAction::ClosePopout(popout));
    assert!(fills(&desk, HostWindow::Popout(popout)).is_none());
}

/// A room beside General's chat, which is at its bottom, with the room's pane the active one.
fn beside_general() -> Desk {
    let mut desk = with_activities();
    desk.ready(&[(GENERAL, Some(10), Some(10))]);
    opened(&mut desk, a_room("r1", GENERAL, CHESS, MIA));
    join(&mut desk, "r1");
    desk.open_with(GENERAL, vec![message(GENERAL, 10, MIA)]);
    desk.at_bottom(GENERAL);
    let tab = desk.tab_of(&tab_content("r1"));
    let side = Side::Right;
    desk.tab(TabAction::Split { tab, side });
    desk
}

#[test]
fn what_arrives_behind_a_fullscreen_activity_is_not_read() {
    let mut desk = beside_general();
    desk.arrives(message(GENERAL, 12, MIA));
    assert!(!desk.model.is_unread(&id(GENERAL)));
    toggle(&mut desk, FullscreenTarget::Activity(room_id("r1")));
    desk.arrives(message(GENERAL, 13, MIA));
    assert!(desk.model.is_unread(&id(GENERAL)));
}

#[test]
fn opening_something_in_the_other_pane_ends_an_activitys_fullscreen() {
    let mut desk = beside_general();
    toggle(&mut desk, FullscreenTarget::Activity(room_id("r1")));
    desk.open(GENERAL);
    assert!(!desk.model.wants_fullscreen() && fills(&desk, HostWindow::Main).is_none());
}

#[test]
fn fullscreen_left_from_outside_is_left_for_good() {
    let mut desk = in_a_room();
    toggle(&mut desk, FullscreenTarget::Activity(room_id("r1")));
    desk.window(true, false, true);
    desk.window(true, false, false);
    assert_eq!(fills(&desk, HostWindow::Main), None);
    assert!(!desk.model.wants_fullscreen());
}

#[test]
fn a_window_that_was_fullscreen_before_stays_so_after() {
    let mut desk = in_a_room();
    desk.act(Action::ToggleWindowFullscreen);
    desk.window(true, false, true);
    let target = FullscreenTarget::Activity(room_id("r1"));
    toggle(&mut desk, target.clone());
    toggle(&mut desk, target.clone());
    assert!(desk.model.wants_fullscreen() && fills(&desk, HostWindow::Main).is_none());
    // The window's own key leaves both.
    toggle(&mut desk, target);
    desk.act(Action::ToggleWindowFullscreen);
    assert!(!desk.model.wants_fullscreen() && fills(&desk, HostWindow::Main).is_none());
}

#[test]
fn fullscreen_taken_again_before_the_window_left_it_is_still_left_for_good() {
    let mut desk = in_a_room();
    let target = FullscreenTarget::Activity(room_id("r1"));
    toggle(&mut desk, target.clone());
    desk.window(true, false, true);
    // The window says nothing of its own between these.
    toggle(&mut desk, target.clone());
    toggle(&mut desk, target.clone());
    toggle(&mut desk, target);
    assert!(fills(&desk, HostWindow::Main).is_none());
    assert!(!desk.model.wants_fullscreen());
    desk.window(true, false, false);
    assert!(!desk.model.wants_fullscreen());
}

#[test]
fn the_stage_and_an_activity_take_the_window_from_each_other() {
    let mut desk = in_a_room();
    desk.join(GENERAL);
    desk.event(pylon_call_api::ClientEvent::Video(vec![remote_video(
        MIA,
        pylon_call_api::VideoSource::Screen,
        pylon_call_api::WatchState::Yes,
    )]));
    desk.wait(3_000);
    let tab = desk.tab_of(&tab_content("r1"));
    desk.tab(TabAction::Activate(tab));
    desk.act(Action::DoubleClickTile(screen(MIA)));
    desk.window(true, false, true);
    assert!(desk.model.ui.stage_only);
    toggle(&mut desk, FullscreenTarget::Activity(room_id("r1")));
    assert!(!desk.model.ui.stage_only && fills(&desk, HostWindow::Main).is_some());
    desk.act(Action::ToggleFullscreen);
    assert!(desk.model.ui.stage_only && fills(&desk, HostWindow::Main).is_none());
    // The window was not fullscreen before the first of them.
    desk.act(Action::Escape);
    assert!(!desk.model.wants_fullscreen());
    desk.window(true, false, false);
    // The stage filling the window as it is takes it from fullscreen.
    toggle(&mut desk, FullscreenTarget::Activity(room_id("r1")));
    desk.act(Action::ToggleTheatre);
    assert!(desk.model.ui.theatre && fills(&desk, HostWindow::Main).is_none());
    assert!(!desk.model.wants_fullscreen());
}

// ── Sound, and what is kept ────────────────────────────────────────────────

#[test]
fn a_room_that_is_heard_and_not_seen_has_a_speaker_on_its_tab() {
    let mut desk = in_a_room();
    let speaker = |desk: &Desk| desk.model.plays_in_background(&room_id("r1"));
    let sound = |desk: &mut Desk, on| {
        let room = room_id("r1");
        told(desk, ActivityEvent::Audible { room, on })
    };
    sound(&mut desk, true);
    assert!(!speaker(&desk));
    let out = desk.open(GENERAL);
    assert!(speaker(&desk) && out.changed.contains(Changed::TABS));
    let out = sound(&mut desk, false);
    assert!(!speaker(&desk));
    assert_eq!(out.changed, Changed::TABS);
    sound(&mut desk, true);
    pop_out(&mut desk, "r1");
    assert!(!speaker(&desk));
}

#[test]
fn a_room_that_is_over_is_not_heard_any_more() {
    let sound = |desk: &mut Desk| {
        let room = room_id("r1");
        told(desk, ActivityEvent::Audible { room, on: true })
    };
    for status in [RoomStatus::Closed, RoomStatus::Failed] {
        let mut desk = in_a_room();
        desk.open(GENERAL);
        sound(&mut desk);
        assert!(desk.model.plays_in_background(&room_id("r1")));
        let out = session(&mut desk, "r1", status, false);
        assert!(!desk.model.plays_in_background(&room_id("r1")));
        assert!(out.changed.contains(Changed::TABS));
        // What its player still says on its way out does not count.
        sound(&mut desk);
        assert!(!desk.model.plays_in_background(&room_id("r1")));
    }
}

#[test]
fn players_and_windows_of_a_new_session_are_not_taken_for_those_of_the_last() {
    let mut desk = playing();
    let player = desk.model.activities.inline().unwrap().player;
    let popout = popped_video(&mut desk);
    desk.chat(ChatEvent::SessionClosed);
    desk.open_session();
    support(&mut desk);
    // The same steps as before.
    desk.open_with(GENERAL, vec![with_videos(GENERAL, 10, &["aaa", "bbb"])]);
    play(&mut desk, embed(GENERAL, 10, 0));
    let next = desk.model.activities.inline().unwrap().player;
    assert!(next > player, "{next:?} after {player:?}");
    let next = popped_video(&mut desk);
    assert!(next > popout, "{next:?} after {popout:?}");
}

#[test]
fn the_players_volume_mute_and_subtitles_are_kept_on_disk() {
    let mut desk = with_activities();
    let first = desk.model.activities.player();
    assert_eq!(
        (first.volume, first.muted, first.subtitles),
        (100, false, false)
    );
    let chosen = ActivityPlayer {
        volume: 30,
        muted: true,
        subtitles: true,
    };
    let out = activity(&mut desk, ActivityAction::SetPlayer(chosen));
    assert_eq!(out.files, [FileWrite::ActivityPlayer(chosen)]);
    assert!(
        activity(&mut desk, ActivityAction::SetPlayer(chosen))
            .files
            .is_empty()
    );
    desk.chat(ChatEvent::SessionClosed);
    assert_eq!(desk.model.activities.player(), chosen);

    let kept = serde_json::to_string(&chosen).unwrap();
    let read: ActivityPlayer = serde_json::from_str(&kept).unwrap();
    let desk = Desk::with_files(StoredFiles {
        activity_player: read,
        ..StoredFiles::default()
    });
    assert_eq!(desk.model.activities.player(), chosen);
    let some: ActivityPlayer = serde_json::from_str(r#"{"volume": 200}"#).unwrap();
    let desk = Desk::with_files(StoredFiles {
        activity_player: some,
        ..StoredFiles::default()
    });
    let held = desk.model.activities.player();
    assert_eq!((held.volume, held.subtitles), (100, false));
}

// ── What the views ask ─────────────────────────────────────────────────────

#[test]
fn a_cards_button_joins_or_opens_and_says_why_it_cannot() {
    let mut desk = with_activities();
    opened(&mut desk, a_room("r1", GENERAL, CHESS, MIA));
    let button = |desk: &Desk| desk.model.room_button(&room_id("r1"));
    assert_eq!(
        (button(&desk).label(), button(&desk).disabled),
        ("Join", None)
    );
    join(&mut desk, "r1");
    assert_eq!(button(&desk).action, CardAction::Open);
    assert_eq!(button(&desk).label(), "Open");
    desk.chat(ChatEvent::ActivitySupport(Default::default()));
    assert_eq!(button(&desk).disabled, Some(UNSUPPORTED));
    assert_eq!(UNSUPPORTED, "This server does not support activities");
}

#[test]
fn the_plus_menu_lists_the_channels_rooms_and_what_can_be_started() {
    let mut desk = with_activities();
    let newer = ActivityRoom {
        opened_at: START_MS + 1,
        ..a_room("r2", GENERAL, "darts", ANA)
    };
    opened(&mut desk, newer);
    opened(&mut desk, a_room("r1", GENERAL, CHESS, MIA));
    opened(&mut desk, a_room("r3", GAMES, CHESS, MIA));
    let menu = desk.model.activity_menu(&id(GENERAL));
    let rows: Vec<_> = menu
        .rooms
        .iter()
        .map(|r| (r.name.as_str(), r.clients))
        .collect();
    // One the server's list does not name goes by its id.
    assert_eq!(rows, [("Chess", 1), ("darts", 1)]);
    assert_eq!(menu.start.len(), 2);
    assert_eq!((menu.disabled, menu.start_disabled), (None, None));

    let mut desk = with_rights(P::VIEW_CHANNEL);
    opened(&mut desk, a_room("r1", GENERAL, CHESS, MIA));
    let menu = desk.model.activity_menu(&id(GENERAL));
    assert_eq!(menu.disabled, None);
    assert_eq!(menu.start_disabled, Some("You can't start activities here"));
    assert_eq!(menu.rooms[0].button.disabled, None);
    join(&mut desk, "r1");
    assert!(has_tab(&desk, "r1"));

    let desk = Desk::connected();
    let menu = desk.model.activity_menu(&id(GENERAL));
    assert_eq!(menu.disabled, Some(UNSUPPORTED));
}

// ── In any order ───────────────────────────────────────────────────────────

/// xorshift64*
struct Rng(u64);

impl Rng {
    fn below(&mut self, bound: u64) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 16) % bound
    }
}

/// What the program would hold after the effects: the sessions it has to end some day.
#[derive(Default)]
struct Program {
    /// The rooms with a session, by the epoch they were started in.
    started: BTreeSet<(u64, RoomId)>,
    waiting: Vec<(u64, ActivityEffect)>,
}

impl Program {
    fn take(&mut self, out: &Outcome) {
        for (epoch, effect) in &out.activities {
            match effect {
                ActivityEffect::LeaveRoom(room) => {
                    assert!(
                        self.started.remove(&(*epoch, room.clone())),
                        "a room is left that no session was started for"
                    );
                }
                ActivityEffect::OpenRoom { .. }
                | ActivityEffect::JoinRoom { .. }
                | ActivityEffect::AddVideo { .. } => self.waiting.push((*epoch, effect.clone())),
                _ => {}
            }
        }
    }
}

fn random_step(rng: &mut Rng, desk: &mut Desk, program: &mut Program, n: u64) -> Outcome {
    let name = format!("r{}", rng.below(5));
    let channel = [GENERAL, GAMES, MIA_DM][rng.below(3) as usize];
    let layout = &desk.model.chat.layout;
    let tabs: Vec<_> = layout.panes().iter().flat_map(|p| p.tabs.clone()).collect();
    let tab = tabs[rng.below(tabs.len() as u64) as usize];
    let on = rng.below(2) == 0;
    let activity_id = [CHESS, WATCH_TOGETHER][rng.below(2) as usize].to_owned();
    match rng.below(24) {
        0 | 1 => opened(desk, a_room(&name, channel, &activity_id, ME)),
        2 => desk.chat(ChatEvent::ActivityRoomClosed(ActivityRoomClosed {
            room_id: room_id(&name),
            channel_id: id(channel),
        })),
        3 | 4 => activity(desk, ActivityAction::Join(room_id(&name))),
        5 => activity(
            desk,
            ActivityAction::Open {
                channel: id(channel),
                activity_id,
            },
        ),
        6..=9 if !program.waiting.is_empty() => {
            let at = rng.below(program.waiting.len() as u64) as usize;
            let (epoch, effect) = program.waiting.remove(at);
            let refused = || ActivityError::Other("no".into());
            let good = rng.below(4) > 0;
            let mut start = |room: &RoomId| program.started.insert((epoch, room.clone()));
            let event = match effect {
                ActivityEffect::OpenRoom {
                    req_id,
                    channel,
                    activity_id,
                } => {
                    let room = a_room(&format!("new{n}"), GENERAL, &activity_id, ME);
                    let room = ActivityRoom {
                        channel_id: channel,
                        ..room
                    };
                    if good {
                        start(&room.id);
                    }
                    let result = good.then_some(room).ok_or_else(refused);
                    ActivityEvent::Opened { req_id, result }
                }
                ActivityEffect::JoinRoom { req_id, room } => {
                    if good {
                        start(&room.id);
                    }
                    ActivityEvent::Joined {
                        req_id,
                        room: room.id,
                        result: good.then_some(()).ok_or_else(refused),
                    }
                }
                ActivityEffect::AddVideo { req_id, .. } => ActivityEvent::VideoAdded {
                    req_id,
                    result: good.then_some(()).ok_or_else(|| "no".to_owned()),
                },
                _ => unreachable!("nothing else waits"),
            };
            desk.model.activity_event(epoch, event, desk.now)
        }
        10 => session(desk, &name, RoomStatus::Joined, on),
        11 => {
            let room = room_id(&name);
            told(desk, ActivityEvent::Audible { room, on })
        }
        12 => asks_fullscreen(desk, &name, on),
        13 => activity(desk, ActivityAction::PopOut(room_id(&name))),
        14 => {
            let popouts = desk.model.activities.popouts();
            let popout = popouts.keys().next().copied().unwrap_or(PopoutId(0));
            activity(
                desk,
                if on {
                    ActivityAction::BringBack(popout)
                } else {
                    ActivityAction::ClosePopout(popout)
                },
            )
        }
        15 => desk.open_with_videos(),
        16 => play(desk, embed(GENERAL, 10, rng.below(2) as usize)),
        17 => watch(desk, embed(GENERAL, 10, rng.below(2) as usize)),
        18 => desk.tab(TabAction::Close(tab)),
        19 if on => desk.act(Action::ConfirmDialog),
        19 => desk.act(Action::Escape),
        20 => desk.tab(TabAction::Split {
            tab,
            side: Side::Right,
        }),
        21 => desk.tab(TabAction::CloseOthers(tab)),
        22 if rng.below(8) == 0 => {
            program.take(&desk.chat(ChatEvent::SessionClosed));
            let mut out = desk.open_session();
            out.then(support(desk));
            out
        }
        22 => activity(desk, ActivityAction::PopOutInline),
        _ => desk.tab(TabAction::Activate(tab)),
    }
}

impl Desk {
    fn open_with_videos(&mut self) -> Outcome {
        let out = self.open(GENERAL);
        let window = self.model.chat.messages.window(&id(GENERAL));
        if window.message(&id(10)).is_some() {
            return out;
        }
        let mut out = out;
        out.then(self.arrives(with_videos(GENERAL, 10, &["aaa", "bbb"])));
        out
    }
}

#[test]
fn in_any_order_a_room_has_a_session_exactly_while_it_has_a_tab() {
    let mut rng = Rng(0x5EED_CAFE_BEEF_0C0A);
    let mut desk = with_activities();
    let mut program = Program::default();
    let (mut most, mut windows, mut inline) = (0, 0, 0);
    for n in 0..20_000 {
        let out = random_step(&mut rng, &mut desk, &mut program, n);
        program.take(&out);
        desk.wait(rng.below(400));

        let activities = &desk.model.activities;
        let sessions: BTreeSet<RoomId> = activities.sessions().keys().cloned().collect();
        let layout = &desk.model.chat.layout;
        assert_eq!(layout.activity_rooms(), sessions);
        let started: BTreeSet<RoomId> = program.started.iter().map(|(_, r)| r.clone()).collect();
        assert_eq!(started, sessions, "step {n}");
        let mut seen = BTreeSet::new();
        for content in desk.contents() {
            if let Content::Activity(room) = content {
                assert!(seen.insert(room), "two tabs of one room");
            }
        }
        for popout in activities.popouts().values() {
            if let PopoutTarget::Activity(room) = &popout.target {
                assert!(sessions.contains(room));
            }
        }
        if activities.fullscreen(HostWindow::Main).is_some() {
            assert!(desk.model.wants_fullscreen());
        } else {
            assert!(!desk.model.wants_fullscreen());
        }
        if let Some(video) = activities.inline() {
            let front = layout.pane(video.pane).and_then(|p| layout.front_tab(p));
            assert_eq!(front.map(|tab| tab.id), Some(video.tab));
            inline += 1;
        }
        most = most.max(sessions.len());
        windows += activities.popouts().len();
    }
    assert!(
        most > 3 && windows > 1_000 && inline > 500,
        "{most} {windows} {inline}"
    );
}

#[test]
fn ended_room_cannot_be_popped_out() {
    let mut desk = in_a_room();
    let room = room_id("r1");
    told(
        &mut desk,
        ActivityEvent::Session {
            room: room.clone(),
            facts: RoomFacts {
                status: RoomStatus::Closed,
                busy: false,
                close_reason: Some("empty".into()),
                failure: None,
            },
        },
    );
    activity(&mut desk, ActivityAction::PopOut(room));
    assert!(desk.model.activities.popouts().is_empty());
}

#[test]
fn covering_activity_hides_in_window_stage_video_but_keeps_popped_out_stage_visible() {
    let mut desk = Desk::connected();
    desk.join(GENERAL);
    desk.event(pylon_call_api::ClientEvent::Video(vec![
        remote_video(
            MIA,
            pylon_call_api::VideoSource::Screen,
            pylon_call_api::WatchState::Yes,
        ),
        remote_video(
            ANA,
            pylon_call_api::VideoSource::Screen,
            pylon_call_api::WatchState::Yes,
        ),
    ]));
    support(&mut desk);
    opened(&mut desk, a_room("r1", GENERAL, WATCH_TOGETHER, ME));
    join(&mut desk, "r1");
    // Open the stage in a split pane alongside the activity so the stage is visible until covered.
    let streams = desk.tab_of(&streams_of(GENERAL));
    desk.tab(TabAction::Split {
        tab: streams,
        side: Side::Right,
    });
    toggle(&mut desk, FullscreenTarget::Activity(room_id("r1")));
    assert!(desk.model.activity_covers_window());
    // While the activity covers the main window, popping out the stage restores visible roles,
    // and docking it back hides them again.
    let out = desk.act(Action::PopOutStage);
    assert!(
        out.commands.iter().any(|cmd| matches!(
            cmd,
            pylon_call_api::ClientCommand::SetViewRoles(roles) if !roles.is_empty()
        )),
        "popping out the stage while an activity covers the main window restores visible roles"
    );
    let out = desk.act(Action::DockStage);
    assert!(
        out.commands.iter().any(|cmd| matches!(
            cmd,
            pylon_call_api::ClientCommand::SetViewRoles(roles) if roles.is_empty()
        )),
        "docking the stage back behind a covering activity hides stage video roles"
    );
}

#[test]
fn fullscreen_inline_youtube_keeps_display_awake_until_minimised_or_exited() {
    let mut desk = with_activities();
    desk.open_with_videos();
    assert!(!desk.model.keeps_display_awake());

    play(&mut desk, embed(GENERAL, 10, 0));
    assert!(
        !desk.model.keeps_display_awake(),
        "non-fullscreen inline video does not keep display awake"
    );

    toggle(&mut desk, FullscreenTarget::InlineYouTube);
    assert!(desk.model.keeps_display_awake());

    // Minimising the main window lets the display sleep.
    desk.host(pylon_client_state::HostChange::Window(
        pylon_client_state::WindowHost {
            minimised: true,
            fullscreen: true,
            focused: false,
        },
    ));
    assert!(!desk.model.keeps_display_awake());

    // Restoring the main window keeps the display awake again.
    desk.host(pylon_client_state::HostChange::Window(
        pylon_client_state::WindowHost {
            minimised: false,
            fullscreen: true,
            focused: true,
        },
    ));
    assert!(desk.model.keeps_display_awake());

    // Exiting fullscreen releases the display wake lock.
    activity(&mut desk, ActivityAction::LeaveFullscreen(HostWindow::Main));
    assert!(!desk.model.keeps_display_awake());
}

#[test]
fn fullscreen_popout_youtube_keeps_display_awake_even_when_main_window_minimised() {
    let mut desk = with_activities();
    desk.open_with_videos();
    play(&mut desk, embed(GENERAL, 10, 0));
    activity(&mut desk, ActivityAction::PopOutInline);
    let popout_id = *desk.model.activities.popouts().keys().next().unwrap();
    assert!(!desk.model.keeps_display_awake());

    toggle(&mut desk, FullscreenTarget::PopoutYouTube(popout_id));
    assert!(desk.model.keeps_display_awake());

    // Minimising the main window does not affect a fullscreen pop-out window.
    desk.host(pylon_client_state::HostChange::Window(
        pylon_client_state::WindowHost {
            minimised: true,
            fullscreen: false,
            focused: false,
        },
    ));
    assert!(desk.model.keeps_display_awake());

    // Exiting fullscreen on the pop-out releases the display wake lock.
    activity(
        &mut desk,
        ActivityAction::LeaveFullscreen(HostWindow::Popout(popout_id)),
    );
    assert!(!desk.model.keeps_display_awake());
}

#[test]
fn fullscreen_watch_together_keeps_display_awake_in_main_and_popout_windows() {
    let mut desk = with_activities();
    opened(&mut desk, a_room("r1", GENERAL, WATCH_TOGETHER, ME));
    join(&mut desk, "r1");
    assert!(!desk.model.keeps_display_awake());

    // Fullscreen in the main window keeps display awake.
    toggle(&mut desk, FullscreenTarget::Activity(room_id("r1")));
    assert!(desk.model.keeps_display_awake());

    // Minimising the main window lets the display sleep.
    desk.host(pylon_client_state::HostChange::Window(
        pylon_client_state::WindowHost {
            minimised: true,
            fullscreen: true,
            focused: false,
        },
    ));
    assert!(!desk.model.keeps_display_awake());

    // Restoring and exiting main fullscreen releases the lock.
    desk.host(pylon_client_state::HostChange::Window(
        pylon_client_state::WindowHost {
            minimised: false,
            fullscreen: true,
            focused: true,
        },
    ));
    toggle(&mut desk, FullscreenTarget::Activity(room_id("r1")));
    assert!(!desk.model.keeps_display_awake());

    // Popping out Watch Together and fullscreening the pop-out keeps display awake even when main
    // window is minimised.
    activity(&mut desk, ActivityAction::PopOut(room_id("r1")));
    let popout_id = *desk.model.activities.popouts().keys().next().unwrap();
    toggle(&mut desk, FullscreenTarget::Activity(room_id("r1")));
    assert!(desk.model.keeps_display_awake());

    desk.host(pylon_client_state::HostChange::Window(
        pylon_client_state::WindowHost {
            minimised: true,
            fullscreen: false,
            focused: false,
        },
    ));
    assert!(desk.model.keeps_display_awake());

    activity(&mut desk, ActivityAction::ClosePopout(popout_id));
    assert!(!desk.model.keeps_display_awake());
}
