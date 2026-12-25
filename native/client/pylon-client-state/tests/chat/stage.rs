//! Who has the video stage, the two fullscreens, and Escape.

use std::time::Duration;

use pylon_call_api::{
    CallPhase, ClientCommand, ClientEvent, IncomingRing, Rings, ShareState, StreamInfo,
    VideoSource, ViewRole, WatchState,
};
use pylon_chat_api::ChatEvent;
use pylon_client_state::call::people_on_stage;
use pylon_client_state::chat::layout::{Content, Side, StageOwner};
use pylon_client_state::stream_view::Zoom;
use pylon_client_state::{
    Action, Changed, ChatAction, HostChange, OpenMenu, Page, SettingsTab, TabAction, VideoState,
};

use crate::common::{camera, live_share, remote_video, screen};
use crate::support::*;

/// In the call of a channel with two watched screens.
fn in_call(channel: u64) -> Desk {
    let mut desk = Desk::connected();
    desk.join(channel);
    desk.event(ClientEvent::Video(vec![
        remote_video(MIA, VideoSource::Screen, WatchState::Yes),
        remote_video(ANA, VideoSource::Screen, WatchState::Yes),
    ]));
    desk
}

fn show_streams(desk: &mut Desk, channel: u64) {
    let tab = desk.tab_of(&streams_of(channel));
    desk.tab(TabAction::Activate(tab));
}

fn roles(out: &pylon_client_state::Outcome) -> Option<Vec<ViewRole>> {
    out.commands.iter().rev().find_map(|command| match command {
        ClientCommand::SetViewRoles(roles) => Some(roles.iter().map(|(_, role)| *role).collect()),
        _ => None,
    })
}

#[test]
fn no_tile_is_laid_out_while_no_pane_has_the_stage() {
    let mut desk = in_call(GENERAL);
    assert_eq!(desk.fronts(), [chat_of(GENERAL)]);
    assert_eq!(desk.model.stage_owner(), None);
    assert!(desk.model.laid_out().is_empty());

    let tab = desk.tab_of(&streams_of(GENERAL));
    let out = desk.tab(TabAction::Activate(tab));
    assert_eq!(
        desk.model.stage_owner(),
        Some(StageOwner::Streams(desk.pane()))
    );
    assert_eq!(desk.model.laid_out().len(), 2);
    assert_eq!(roles(&out), Some(vec![ViewRole::Grid; 2]));

    let chat = desk.tab_of(&chat_of(GENERAL));
    let out = desk.tab(TabAction::Activate(chat));
    assert!(desk.model.laid_out().is_empty());
    assert!(
        roles(&out).is_some_and(|roles| roles.iter().all(|role| *role == ViewRole::Hidden)),
        "nothing is sent for pictures nobody sees"
    );
}

#[test]
fn the_stage_keeps_its_pane_beside_a_chat_in_the_other() {
    let mut desk = in_call(GENERAL);
    desk.open(GAMES);
    let games = desk.tab_of(&chat_of(GAMES));
    show_streams(&mut desk, GENERAL);
    // The preview closed when the stage came forward.
    assert_eq!(desk.contents(), [chat_of(GENERAL), streams_of(GENERAL)]);
    let _ = games;
    desk.open(GAMES);
    let games = desk.tab_of(&chat_of(GAMES));
    desk.tab(TabAction::Split {
        tab: games,
        side: Side::Right,
    });
    show_streams(&mut desk, GENERAL);
    let stage = desk.pane();
    let other = desk.model.chat.layout.pane_of(games).unwrap().id;
    desk.tab(TabAction::FocusPane(other));
    assert_eq!(desk.model.stage_owner(), Some(StageOwner::Streams(stage)));
    assert_eq!(desk.model.laid_out().len(), 2);
}

#[test]
fn a_direct_calls_chat_holds_the_stage_only_with_its_call_bar_expanded() {
    let mut desk = in_call(MIA_DM);
    assert_eq!(desk.fronts(), [chat_of(MIA_DM)]);
    assert!(desk.model.laid_out().is_empty());
    desk.act(Action::ToggleCallBarExpanded);
    let pane = desk.pane();
    assert_eq!(desk.model.stage_owner(), Some(StageOwner::CallBar(pane)));
    assert!(desk.model.call_bar_holds_stage(pane));
    assert_eq!(desk.model.laid_out().len(), 2);
    desk.open(GENERAL);
    assert!(desk.model.laid_out().is_empty());
}

#[test]
fn the_settings_a_minimised_window_and_a_lost_video_layer_lay_out_nothing() {
    let mut desk = in_call(GENERAL);
    show_streams(&mut desk, GENERAL);
    desk.act(Action::OpenSettings(SettingsTab::Appearance));
    assert!(desk.model.laid_out().is_empty());
    desk.act(Action::CloseSettings);
    assert_eq!(desk.model.laid_out().len(), 2);
    desk.window(false, true, false);
    assert!(desk.model.laid_out().is_empty());
    desk.window(true, false, false);
    desk.host(HostChange::Video(VideoState::SafeMode));
    assert!(desk.model.laid_out().is_empty());
}

#[test]
fn the_windows_fullscreen_keeps_the_panes_and_moves_no_stage() {
    let mut desk = in_call(GENERAL);
    desk.act(Action::ToggleWindowFullscreen);
    assert!(desk.model.wants_fullscreen());
    desk.window(true, false, true);
    assert_eq!(desk.model.stage_owner(), None, "the chat is in front");
    assert!(desk.model.laid_out().is_empty());
    desk.act(Action::Escape);
    assert!(desk.model.wants_fullscreen(), "Escape does not leave it");
    desk.act(Action::ToggleWindowFullscreen);
    assert!(!desk.model.wants_fullscreen());
}

#[test]
fn the_stages_own_fullscreen_shows_it_alone_and_leaves_the_window_as_it_was() {
    for was_fullscreen in [false, true] {
        let mut desk = in_call(GENERAL);
        show_streams(&mut desk, GENERAL);
        desk.window(true, false, was_fullscreen);
        desk.act(Action::ToggleFullscreen);
        assert!(desk.model.ui.stage_only);
        assert!(desk.model.wants_fullscreen());
        desk.window(true, false, true);
        assert_eq!(desk.model.stage_owner(), Some(StageOwner::StageOnly));
        assert_eq!(desk.model.laid_out().len(), 2);
        desk.act(Action::ToggleFullscreen);
        assert!(!desk.model.ui.stage_only);
        assert_eq!(desk.model.wants_fullscreen(), was_fullscreen);
    }
}

#[test]
fn the_stage_alone_again_before_the_window_left_fullscreen_is_still_left_for_good() {
    let mut desk = in_call(GENERAL);
    show_streams(&mut desk, GENERAL);
    desk.act(Action::ToggleFullscreen);
    desk.window(true, false, true);
    // The window says nothing of its own between these.
    desk.act(Action::ToggleFullscreen);
    desk.act(Action::ToggleFullscreen);
    desk.act(Action::ToggleFullscreen);
    assert!(!desk.model.ui.stage_only && !desk.model.wants_fullscreen());
}

#[test]
fn the_stage_alone_ends_with_the_call_with_the_window_leaving_fullscreen_and_with_f11() {
    let alone = || {
        let mut desk = in_call(GENERAL);
        show_streams(&mut desk, GENERAL);
        desk.act(Action::DoubleClickTile(screen(MIA)));
        desk.window(true, false, true);
        assert!(desk.model.ui.stage_only);
        assert_eq!(desk.model.ui.selected_tile, Some(screen(MIA)));
        desk
    };
    let mut desk = alone();
    desk.call(CallPhase::Reconnecting {
        channel: id(GENERAL),
    });
    assert!(desk.model.ui.stage_only, "not for a lost connection");
    desk.call(CallPhase::None);
    assert!(!desk.model.ui.stage_only);
    assert!(!desk.model.wants_fullscreen());

    let mut desk = alone();
    desk.window(true, false, false);
    assert!(!desk.model.ui.stage_only);

    let mut desk = alone();
    desk.act(Action::ToggleWindowFullscreen);
    assert!(!desk.model.ui.stage_only);
    assert!(!desk.model.wants_fullscreen());
}

#[test]
fn clicking_somebodys_stream_icon_brings_the_streams_tab_forward() {
    let mut desk = in_call(GENERAL);
    desk.act(Action::OpenSettings(SettingsTab::Audio));
    desk.act(Action::FocusClientStream(id(MIA)));
    assert_eq!(desk.model.ui.page, Page::Stage);
    assert_eq!(desk.fronts(), [streams_of(GENERAL)]);
    assert_eq!(desk.model.ui.selected_tile, Some(screen(MIA)));
}

fn share_of(client: u64, channel: u64) -> StreamInfo {
    StreamInfo {
        key: stream_key(client),
        owner: id(client),
        channel: id(channel),
        viewers: Vec::new(),
    }
}

#[test]
fn watching_a_share_from_outside_joins_its_channel_and_focuses_it_there() {
    let mut desk = in_call(GENERAL);
    desk.change_directory(|d| d.streams.push(share_of(BEN, GAMES)));
    let out = desk.act(Action::JoinAndWatch {
        channel: id(GAMES),
        client: id(BEN),
    });
    assert_eq!(joins(&out), [id(GAMES)]);
    desk.call(CallPhase::Switching {
        from: id(GENERAL),
        to: id(GAMES),
    });
    desk.event(ClientEvent::Video(Vec::new()));
    desk.join(GAMES);
    assert_eq!(desk.fronts(), [streams_of(GAMES)]);
    let out = desk.event(ClientEvent::Video(vec![remote_video(
        BEN,
        VideoSource::Screen,
        WatchState::No,
    )]));
    assert_eq!(desk.model.ui.selected_tile, Some(screen(BEN)));
    assert!(
        out.commands
            .iter()
            .any(|c| matches!(c, ClientCommand::Watch { tile, on: true } if *tile == screen(BEN)))
    );
}

#[test]
fn a_share_to_be_watched_is_given_up_when_we_go_elsewhere_or_it_ends() {
    let start = || {
        let mut desk = Desk::connected();
        desk.change_directory(|d| d.streams.push(share_of(BEN, GAMES)));
        desk.act(Action::JoinAndWatch {
            channel: id(GAMES),
            client: id(BEN),
        });
        desk.call(CallPhase::Joining { channel: id(GAMES) });
        desk
    };
    let arrive = |desk: &mut Desk| {
        desk.event(ClientEvent::Video(vec![remote_video(
            BEN,
            VideoSource::Screen,
            WatchState::No,
        )]));
        desk.model.ui.selected_tile.clone()
    };
    let mut desk = start();
    desk.join(GAMES);
    assert_eq!(arrive(&mut desk), Some(screen(BEN)));

    let mut desk = start();
    desk.join(GENERAL);
    desk.join(GAMES);
    assert_eq!(arrive(&mut desk), None);

    let mut desk = start();
    desk.change_directory(|d| d.streams.clear());
    desk.change_directory(|d| d.streams.push(share_of(BEN, GAMES)));
    desk.join(GAMES);
    assert_eq!(arrive(&mut desk), None);

    let mut desk = start();
    desk.wait(15_000);
    desk.join(GAMES);
    assert_eq!(arrive(&mut desk), None);
}

/// One press at a time, each closing one thing, from the top.
#[test]
fn escape_closes_one_layer_at_a_time_from_the_top() {
    let mut desk = in_call(GENERAL);
    desk.open_with(GAMES, vec![message(GAMES, 10, MIA)]);
    desk.say(ChatAction::Reply {
        channel: id(GAMES),
        message: id(10),
    });
    desk.say(ChatAction::OpenSearch);
    desk.act(Action::OpenSettings(SettingsTab::Keys));
    desk.event(ClientEvent::Rings(Rings {
        incoming: vec![IncomingRing {
            channel: id(MIA_DM),
            caller: id(MIA),
            deadline_unix_ms: desk.unix_ms + 20_000,
        }],
        outgoing: None,
    }));
    desk.act(Action::RequestSignOut);
    desk.act(Action::OpenMenu(OpenMenu::Bell));
    let games = desk.tab_of(&chat_of(GAMES));
    desk.tab(TabAction::Drag(Some(games)));
    desk.act(Action::StartKeyCapture(pylon_call_api::KeyAction::Mute));

    let press = |desk: &mut Desk| {
        desk.act(Action::Escape);
    };
    press(&mut desk);
    assert!(desk.model.ui.capturing_key.is_none() && desk.model.ui.tab_drag.is_some());
    press(&mut desk);
    assert!(desk.model.ui.tab_drag.is_none() && desk.model.chat.bell.is_open());
    press(&mut desk);
    assert!(!desk.model.chat.bell.is_open() && desk.model.ui.confirm.is_some());
    press(&mut desk);
    assert!(desk.model.ui.confirm.is_none() && !desk.model.ui.hide_incoming_overlay);
    press(&mut desk);
    assert!(desk.model.ui.hide_incoming_overlay && desk.model.ui.page == Page::Settings);
    press(&mut desk);
    assert_eq!(desk.model.ui.page, Page::Stage);
    assert!(desk.model.chat.messages.search(&id(GAMES)).is_some());
    press(&mut desk);
    assert!(desk.model.chat.messages.search(&id(GAMES)).is_none());
    assert!(desk.model.chat.composer.reply(&id(GAMES)).is_some());
    press(&mut desk);
    assert!(desk.model.chat.composer.reply(&id(GAMES)).is_none());
    assert_eq!(desk.fronts(), [chat_of(GAMES)]);
    press(&mut desk);
    assert_eq!(
        desk.fronts(),
        [streams_of(GENERAL)],
        "the preview tab closed"
    );
    desk.act(Action::FocusTile(screen(MIA)));
    press(&mut desk);
    assert_eq!(desk.model.ui.selected_tile, None);
    let out = desk.act(Action::Escape);
    assert!(out.changed.is_empty() && out.commands.is_empty());
    assert!(desk.model.in_call());
}

#[test]
fn escape_leaves_the_stage_alone_after_dialogs_and_before_what_lies_behind() {
    let mut desk = in_call(GENERAL);
    show_streams(&mut desk, GENERAL);
    desk.act(Action::FocusTile(screen(MIA)));
    desk.act(Action::ToggleFullscreen);
    desk.window(true, false, true);
    desk.act(Action::OpenSharePicker { replacing: false });
    desk.act(Action::Escape);
    assert!(desk.model.ui.share_picker.is_none() && desk.model.ui.stage_only);
    desk.act(Action::Escape);
    assert!(!desk.model.ui.stage_only);
    assert_eq!(desk.model.ui.selected_tile, Some(screen(MIA)));
}

#[test]
fn a_pinned_tab_never_closes_on_escape() {
    let mut desk = Desk::connected();
    desk.open(GENERAL);
    let tab = desk.tab_of(&chat_of(GENERAL));
    desk.tab(TabAction::Pin(tab));
    desk.act(Action::Escape);
    assert_eq!(desk.contents(), [chat_of(GENERAL)]);
}

#[test]
fn a_delete_question_is_not_dropped_by_a_move_to_another_channel() {
    let mut desk = in_call(GENERAL);
    desk.open_with(GAMES, vec![message(GAMES, 10, ME)]);
    desk.say(ChatAction::AskDelete {
        channel: id(GAMES),
        message: id(10),
    });
    desk.join(GAMES);
    assert!(desk.model.ui.confirm.is_some());
    desk.chat(ChatEvent::MessageDeleted {
        channel: id(GAMES),
        message_id: id(10),
        last_message_id: None,
    });
    assert!(
        desk.model.ui.confirm.is_none(),
        "the message is gone by itself"
    );
}

#[test]
fn the_stage_shows_a_camera_beside_a_screen_only_where_a_pane_has_it() {
    let mut desk = in_call(GENERAL);
    desk.event(ClientEvent::Video(vec![remote_video(
        MIA,
        VideoSource::Camera,
        WatchState::Yes,
    )]));
    assert!(desk.model.laid_out().is_empty());
    show_streams(&mut desk, GENERAL);
    assert_eq!(desk.model.laid_out(), [camera(MIA)]);
    assert_eq!(desk.fronts(), [Content::Streams(id(GENERAL))]);
}

/// The stage alone over two streams, a while after the call began.
fn stage_alone() -> Desk {
    let mut desk = in_call(GENERAL);
    desk.act(Action::ToggleFullscreen);
    desk.window(true, false, true);
    desk.wait(2_000);
    assert_eq!(desk.model.stage_owner(), Some(StageOwner::StageOnly));
    desk
}

fn one_stream() -> ClientEvent {
    ClientEvent::Video(vec![remote_video(
        ANA,
        VideoSource::Screen,
        WatchState::Yes,
    )])
}

#[test]
fn the_stage_alone_ends_with_the_last_stream() {
    let mut desk = stage_alone();
    desk.event(one_stream());
    assert!(desk.model.ui.stage_only, "one is left");
    let out = desk.event(ClientEvent::Video(Vec::new()));
    assert!(!desk.model.ui.stage_only && !desk.model.wants_fullscreen());
    assert!(out.changed.contains(Changed::STAGE | Changed::TABS));
    assert!(desk.model.in_call());

    let mut desk = stage_alone();
    desk.event(ClientEvent::Share(live_share(Some(1), false)));
    desk.event(ClientEvent::Video(Vec::new()));
    assert!(desk.model.ui.stage_only, "our own share is a stream too");
    desk.event(ClientEvent::Share(ShareState::Off));
    assert!(!desk.model.ui.stage_only);
}

#[test]
fn the_stage_alone_waits_for_the_streams_of_a_call_that_came_back() {
    let come_back = || {
        let mut desk = stage_alone();
        desk.call(CallPhase::Reconnecting {
            channel: id(GENERAL),
        });
        desk.event(ClientEvent::Video(Vec::new()));
        desk.wait(9_000);
        assert!(desk.model.ui.stage_only, "nobody knows yet");
        let out = desk.call(CallPhase::Connected {
            channel: id(GENERAL),
        });
        assert!(desk.model.ui.stage_only);
        assert_eq!(out.wake_at, Some(desk.now + Duration::from_secs(2)));
        desk
    };
    let mut desk = come_back();
    desk.event(one_stream());
    desk.wait(2_000);
    assert!(desk.model.ui.stage_only);

    let mut desk = come_back();
    desk.wait(2_000);
    assert!(!desk.model.ui.stage_only && !desk.model.wants_fullscreen());
}

#[test]
fn without_a_stream_there_is_no_stage_alone() {
    let mut desk = Desk::connected();
    desk.join(GENERAL);
    desk.act(Action::ToggleFullscreen);
    assert!(!desk.model.ui.stage_only && !desk.model.wants_fullscreen());
}

// ── Theatre mode ───────────────────────────────────────────────────────────

/// Theatre mode over two streams, a while after the call began.
fn in_theatre() -> Desk {
    let mut desk = in_call(GENERAL);
    show_streams(&mut desk, GENERAL);
    let out = desk.act(Action::ToggleTheatre);
    assert!(out.changed.contains(Changed::STAGE | Changed::TABS));
    desk.wait(2_000);
    desk
}

#[test]
fn theatre_mode_shows_the_stage_alone_and_leaves_the_windows_size_as_it_is() {
    for fullscreen in [false, true] {
        let mut desk = in_call(GENERAL);
        show_streams(&mut desk, GENERAL);
        desk.window(true, false, fullscreen);
        let before = desk.model.stage_owner();
        desk.act(Action::ToggleTheatre);
        assert!(desk.model.ui.theatre && !desk.model.ui.stage_only);
        assert_eq!(desk.model.stage_owner(), Some(StageOwner::StageOnly));
        assert_eq!(desk.model.laid_out().len(), 2);
        assert_eq!(desk.model.wants_fullscreen(), fullscreen);
        desk.act(Action::ToggleTheatre);
        assert!(!desk.model.ui.theatre);
        assert_eq!(desk.model.stage_owner(), before);
        assert_eq!(desk.model.wants_fullscreen(), fullscreen);
    }
}

#[test]
fn fullscreen_from_theatre_mode_goes_back_to_it() {
    let mut desk = in_theatre();
    desk.act(Action::ToggleFullscreen);
    desk.window(true, false, true);
    assert!(desk.model.ui.stage_only && desk.model.ui.theatre);
    desk.act(Action::ToggleFullscreen);
    assert!(!desk.model.wants_fullscreen() && desk.model.ui.theatre);
    assert_eq!(desk.model.stage_owner(), Some(StageOwner::StageOnly));
}

#[test]
fn escape_closes_a_menu_then_fullscreen_then_theatre_mode_then_lets_go_of_the_stream() {
    let mut desk = in_theatre();
    desk.act(Action::FocusTile(screen(MIA)));
    desk.act(Action::ToggleFullscreen);
    desk.window(true, false, true);
    desk.act(Action::OpenMenu(OpenMenu::TileMenu(screen(MIA))));
    let ui = |desk: &Desk| {
        let ui = &desk.model.ui;
        (
            ui.open_menu.is_some(),
            ui.stage_only,
            ui.theatre,
            ui.selected_tile.is_some(),
        )
    };
    assert_eq!(ui(&desk), (true, true, true, true));
    for left in [
        (false, true, true, true),
        (false, false, true, true),
        (false, false, false, true),
        (false, false, false, false),
    ] {
        desk.act(Action::Escape);
        assert_eq!(ui(&desk), left);
    }
}

#[test]
fn theatre_mode_ends_with_the_last_stream_and_with_the_call() {
    let mut desk = in_theatre();
    desk.event(one_stream());
    assert!(desk.model.ui.theatre, "one is left");
    let out = desk.event(ClientEvent::Video(Vec::new()));
    assert!(!desk.model.ui.theatre);
    assert!(out.changed.contains(Changed::STAGE | Changed::TABS));
    assert!(desk.model.in_call());

    let mut desk = in_theatre();
    desk.call(CallPhase::Reconnecting {
        channel: id(GENERAL),
    });
    assert!(desk.model.ui.theatre, "not for a lost connection");
    desk.event(ClientEvent::Video(Vec::new()));
    desk.wait(9_000);
    let out = desk.call(CallPhase::Connected {
        channel: id(GENERAL),
    });
    assert!(desk.model.ui.theatre, "nobody knows yet");
    assert_eq!(out.wake_at, Some(desk.now + Duration::from_secs(2)));
    desk.wait(2_000);
    assert!(!desk.model.ui.theatre);

    let mut desk = in_theatre();
    desk.call(CallPhase::None);
    assert!(!desk.model.ui.theatre);
}

#[test]
fn theatre_mode_needs_a_stream_and_ends_when_a_chat_is_opened_from_outside() {
    let mut desk = Desk::connected();
    desk.join(GENERAL);
    desk.act(Action::ToggleTheatre);
    assert!(!desk.model.ui.theatre);

    let mut desk = in_theatre();
    desk.act(Action::SelectDm(id(MIA_DM)));
    assert!(!desk.model.ui.theatre);
}

#[test]
fn the_people_on_the_stage_are_those_in_the_call_by_name() {
    let mut desk = in_theatre();
    desk.change_directory(|directory| {
        let ours = directory.voice[&id(ME)].clone();
        for (n, muted, deafened) in [(MIA, true, false), (ANA, true, true)] {
            let mut voice = ours.clone();
            (voice.muted, voice.deafened) = (muted, deafened);
            directory.voice.insert(id(n), voice);
        }
        let mut elsewhere = ours;
        elsewhere.channel = id(GAMES);
        directory.voice.insert(id(BEN), elsewhere);
    });
    desk.event(ClientEvent::Speaking([id(MIA)].into()));
    let people = people_on_stage(&desk.model);
    let names: Vec<_> = people.iter().map(|person| person.name.as_str()).collect();
    let mut by_name = names.clone();
    by_name.sort_by_key(|name| name.to_lowercase());
    assert_eq!(names, by_name);
    assert_eq!(people.len(), 3);
    let of = |n: u64| people.iter().find(|person| person.id == id(n)).unwrap();
    assert!(of(ME).is_self);
    assert!(of(MIA).speaking && of(MIA).muted && !of(MIA).deafened);
    assert!(of(ANA).deafened && of(ANA).streaming);
}

// ── Zoom ───────────────────────────────────────────────────────────────────

/// Two streams with pictures, the first of them focused.
fn focused() -> Desk {
    let mut desk = in_call(GENERAL);
    show_streams(&mut desk, GENERAL);
    for client in [MIA, ANA] {
        desk.host(HostChange::PictureSize(screen(client), (1920, 1080)));
    }
    desk.act(Action::FocusTile(screen(MIA)));
    desk
}

fn closer(desk: &mut Desk) -> pylon_client_state::Outcome {
    desk.act(Action::ZoomStream {
        closer: true,
        at: (0.25, 0.75),
    })
}

#[test]
fn only_a_focused_stream_with_a_picture_is_zoomed() {
    let mut desk = in_call(GENERAL);
    show_streams(&mut desk, GENERAL);
    assert_eq!(closer(&mut desk).changed, Changed::EMPTY, "a grid");
    desk.act(Action::FocusTile(screen(MIA)));
    assert_eq!(closer(&mut desk).changed, Changed::EMPTY, "no picture yet");
    assert!(!desk.model.can_zoom());

    let mut desk = focused();
    assert!(desk.model.can_zoom() && desk.model.stage_zoom().is_none());
    assert_eq!(closer(&mut desk).changed, Changed::STAGE);
    assert_eq!(
        desk.model.stage_zoom(),
        Zoom::NONE.stepped(true, (0.25, 0.75))
    );
    desk.act(Action::MoveZoom { to: (0.1, 9.0) });
    let (x, y, size) = desk.model.stage_zoom().shown();
    assert_eq!((x, y + size), (0.1, 1.0));
}

#[test]
fn a_zoomed_stream_stays_the_focused_one_for_the_server() {
    let mut desk = focused();
    for _ in 0..12 {
        let out = closer(&mut desk);
        assert_eq!(roles(&out), None);
    }
}

#[test]
fn moving_the_focus_ends_the_zoom_for_good() {
    let zoomed = || {
        let mut desk = focused();
        closer(&mut desk);
        desk
    };
    let moves: [fn(&mut Desk); 4] = [
        |desk| {
            desk.act(Action::FocusTile(screen(ANA)));
        },
        |desk| {
            desk.act(Action::UnfocusTile);
        },
        |desk| {
            desk.act(Action::ClickTile(screen(MIA)));
        },
        |desk| {
            desk.event(one_stream());
        },
    ];
    for moves in moves {
        let mut desk = zoomed();
        moves(&mut desk);
        assert!(desk.model.stage_zoom().is_none());
        desk.event(ClientEvent::Video(vec![
            remote_video(MIA, VideoSource::Screen, WatchState::Yes),
            remote_video(ANA, VideoSource::Screen, WatchState::Yes),
        ]));
        desk.host(HostChange::PictureSize(screen(MIA), (1920, 1080)));
        desk.act(Action::FocusTile(screen(MIA)));
        assert!(desk.model.can_zoom() && desk.model.stage_zoom().is_none());
    }

    let mut desk = zoomed();
    desk.act(Action::ToggleTheatre);
    desk.act(Action::ToggleFullscreen);
    assert!(
        !desk.model.stage_zoom().is_none(),
        "the focus is where it was"
    );
}

#[test]
fn pop_out_owns_the_stage_keeps_tiles_laid_out_and_clears_on_dock_or_call_end() {
    let mut desk = in_call(GENERAL);
    show_streams(&mut desk, GENERAL);
    desk.event(ClientEvent::Video(vec![
        remote_video(MIA, VideoSource::Screen, WatchState::Yes),
        remote_video(ANA, VideoSource::Screen, WatchState::Yes),
    ]));
    desk.host(HostChange::PictureSize(screen(MIA), (1920, 1080)));
    desk.act(Action::FocusTile(screen(MIA)));
    desk.act(Action::ToggleTheatre);
    assert!(desk.model.ui.theatre);

    // Popping out leaves theatre mode in the main window and hands ownership to the pop-out.
    desk.act(Action::PopOutStage);
    assert!(desk.model.ui.popped_out);
    assert!(!desk.model.ui.theatre);
    assert_eq!(
        desk.model.stage_owner(),
        Some(pylon_client_state::chat::layout::StageOwner::PoppedOut)
    );
    assert!(!desk.model.laid_out().is_empty());

    // Minimising the main window or opening Settings does not hide tiles in the pop-out window.
    desk.window(false, false, true);
    assert!(!desk.model.laid_out().is_empty());
    assert!(desk.model.keeps_display_awake());
    desk.act(Action::OpenSettings(SettingsTab::Audio));
    assert!(!desk.model.laid_out().is_empty());
    desk.act(Action::CloseSettings);
    desk.window(true, false, false);

    // Escape in the main window does not unfocus the popped-out stream.
    desk.act(Action::Escape);
    assert_eq!(desk.model.ui.selected_tile, Some(screen(MIA)));

    // Docking back returns ownership to the main window's Streams pane.
    desk.act(Action::DockStage);
    assert!(!desk.model.ui.popped_out);
    assert!(matches!(
        desk.model.stage_owner(),
        Some(pylon_client_state::chat::layout::StageOwner::Streams(_))
    ));

    // Ending the call docks back automatically.
    desk.act(Action::PopOutStage);
    assert!(desk.model.ui.popped_out);
    desk.event(ClientEvent::Call(pylon_call_api::CallState {
        phase: CallPhase::None,
        ..Default::default()
    }));
    assert!(!desk.model.ui.popped_out);
    assert_eq!(desk.model.stage_owner(), None);
}

#[test]
fn pop_out_without_an_active_call_does_nothing() {
    let mut desk = Desk::connected();
    desk.act(Action::PopOutStage);
    assert!(!desk.model.ui.popped_out);
    assert_eq!(desk.model.stage_owner(), None);
}
