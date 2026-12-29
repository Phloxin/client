//! The figures of the call's streams: when they are asked for, and what the Connection Info tab
//! makes of them.

use std::sync::Arc;

use pylon_call_api::{
    CallPhase, ClientCommand, ClientEvent, DebugStats, Encryption, Figure, StreamOf, StreamStats,
    VideoSource, WatchState,
};
use pylon_client_state::chat::layout::{Content, Side};
use pylon_client_state::debug::card::Tone;
use pylon_client_state::debug::{ConnectionInfo, Party};
use pylon_client_state::{
    Action, Changed, DebugAction, HostChange, Outcome, SettingsTab, TabAction, VideoState,
};

use crate::common::{live_share, remote_video, screen};
use crate::support::*;

const NOTHING: [bool; 0] = [];

/// What the call core was told, if anything.
fn asked_for(out: &Outcome) -> Vec<bool> {
    let told = out.commands.iter().filter_map(|command| match command {
        ClientCommand::SetDebugStats(on) => Some(*on),
        _ => None,
    });
    told.collect()
}

fn debug(desk: &mut Desk, action: DebugAction) -> Outcome {
    desk.act(Action::Debug(action))
}

fn stream(of: StreamOf, figures: &[(Figure, f64)]) -> StreamStats {
    StreamStats {
        of,
        codec: "AV1".into(),
        coder: None,
        hardware: Some(true),
        figures: figures.iter().copied().collect(),
    }
}

fn told(desk: &mut Desk, streams: Vec<StreamStats>) -> Outcome {
    desk.event(ClientEvent::DebugStats(Arc::new(DebugStats {
        server: "wss://voice.example:3100".into(),
        rtt_ms: Some(24.4),
        streams,
    })))
}

fn mias_voice() -> StreamStats {
    stream(StreamOf::Voice(id(MIA)), &[(Figure::Kbps, 64.0)])
}

/// In a call with Mia's watched screen, in a pane that shows the chat.
fn in_call() -> Desk {
    let mut desk = Desk::connected();
    desk.join(GENERAL);
    desk.event(ClientEvent::Video(vec![remote_video(
        MIA,
        VideoSource::Screen,
        WatchState::Yes,
    )]));
    desk
}

/// The same with the Connection Info tab in front, pinned so that it stays when another is.
fn looking() -> Desk {
    let mut desk = in_call();
    let out = debug(&mut desk, DebugAction::OpenConnectionInfo);
    assert_eq!(asked_for(&out), [true]);
    let tab = desk.tab_of(&Content::ConnectionInfo);
    desk.tab(TabAction::Pin(tab));
    desk
}

fn info(desk: &Desk) -> ConnectionInfo {
    desk.model.connection_info()
}

#[test]
fn the_figures_are_asked_for_while_the_tab_is_in_front_and_only_then() {
    let mut desk = looking();
    // Nothing is said twice.
    assert_eq!(asked_for(&desk.wait(1000)), NOTHING);
    let tab = desk.tab_of(&Content::ConnectionInfo);

    let chat = desk.tab_of(&chat_of(GENERAL));
    assert_eq!(asked_for(&desk.tab(TabAction::Activate(chat))), [false]);
    assert_eq!(asked_for(&desk.tab(TabAction::Activate(tab))), [true]);

    assert_eq!(asked_for(&desk.window(false, true, false)), [false]);
    assert_eq!(asked_for(&desk.window(true, false, false)), [true]);

    let settings = Action::OpenSettings(SettingsTab::Audio);
    assert_eq!(asked_for(&desk.act(settings)), [false]);
    assert_eq!(asked_for(&desk.act(Action::CloseSettings)), [true]);

    assert_eq!(asked_for(&desk.tab(TabAction::Close(tab))), [false]);
}

#[test]
fn the_figures_are_asked_for_while_a_tile_has_the_box_and_only_then() {
    let mut desk = in_call();
    // The setting alone, with no tile on screen, asks for nothing.
    let on = desk.settings(|settings| settings.video.debug_info = true);
    assert_eq!(asked_for(&on), NOTHING);
    let streams = desk.tab_of(&streams_of(GENERAL));
    assert_eq!(asked_for(&desk.tab(TabAction::Activate(streams))), [true]);
    let off = desk.host(HostChange::Video(VideoState::SafeMode));
    assert_eq!(asked_for(&off), [false]);
    let back = desk.host(HostChange::Video(VideoState::Running));
    assert_eq!(asked_for(&back), [true]);

    // Nobody shares any more.
    let out = desk.event(ClientEvent::Video(Vec::new()));
    assert_eq!(asked_for(&out), [false]);
    // A tile that is not watched has no box.
    let out = desk.event(ClientEvent::Video(vec![remote_video(
        MIA,
        VideoSource::Screen,
        WatchState::No,
    )]));
    assert_eq!(asked_for(&out), NOTHING);
}

#[test]
fn either_view_is_enough_and_the_other_changes_nothing() {
    let mut desk = in_call();
    let streams = desk.tab_of(&streams_of(GENERAL));
    desk.tab(TabAction::Activate(streams));
    let on = desk.settings(|settings| settings.video.debug_info = true);
    assert_eq!(asked_for(&on), [true]);
    // The tab beside the stage.
    let out = debug(&mut desk, DebugAction::OpenConnectionInfo);
    assert_eq!(asked_for(&out), NOTHING);
    let tab = desk.tab_of(&Content::ConnectionInfo);
    let out = desk.tab(TabAction::Split {
        tab,
        side: Side::Right,
    });
    assert_eq!(desk.fronts().len(), 2);
    assert_eq!(asked_for(&out), NOTHING);
    let off = desk.settings(|settings| settings.video.debug_info = false);
    assert_eq!(asked_for(&off), NOTHING);
    assert_eq!(asked_for(&desk.tab(TabAction::Close(tab))), [false]);
}

#[test]
fn figures_nobody_looks_at_are_not_kept_and_draw_nothing() {
    let mut desk = in_call();
    let out = told(&mut desk, vec![mias_voice()]);
    assert_eq!(out.changed, Changed::EMPTY);
    assert!(info(&desk).empty);

    let mut desk = looking();
    assert_eq!(told(&mut desk, vec![mias_voice()]).changed, Changed::DEBUG);
    assert!(!info(&desk).empty);
    // They start over when the tab is shown again.
    let chat = desk.tab_of(&chat_of(GENERAL));
    desk.tab(TabAction::Activate(chat));
    let tab = desk.tab_of(&Content::ConnectionInfo);
    desk.tab(TabAction::Activate(tab));
    assert!(info(&desk).empty);
    assert_eq!(info(&desk).server, None);
}

#[test]
fn the_menu_entry_changes_the_setting_and_leaves_the_rest_of_it() {
    let mut desk = in_call();
    desk.settings(|settings| settings.video.software_only = true);
    let video = |out: &Outcome| {
        let mut commands = out.commands.iter();
        commands.find_map(|command| match command {
            ClientCommand::SetVideo(video) => Some(video.clone()),
            _ => None,
        })
    };
    let out = debug(&mut desk, DebugAction::ShowOnTiles(true));
    let mut expected = desk.model.core.settings.video.clone();
    expected.debug_info = true;
    assert_eq!(video(&out), Some(expected));
    // It is off already.
    let out = debug(&mut desk, DebugAction::ShowOnTiles(false));
    assert_eq!(video(&out), None);
}

#[test]
fn the_tab_is_brought_to_the_front_where_it_is_open() {
    let mut desk = looking();
    let tab = desk.tab_of(&Content::ConnectionInfo);
    desk.tab(TabAction::Split {
        tab,
        side: Side::Right,
    });
    let first = desk.model.chat.layout.panes()[0].id;
    desk.tab(TabAction::FocusPane(first));
    debug(&mut desk, DebugAction::OpenConnectionInfo);
    let tabs = desk.contents();
    let open = tabs.iter().filter(|tab| **tab == Content::ConnectionInfo);
    assert_eq!(open.count(), 1);
    let layout = &desk.model.chat.layout;
    assert_eq!(layout.active_pane().and_then(|pane| pane.active), Some(tab));
}

#[test]
fn the_tab_leaves_the_settings_page_when_it_is_asked_for() {
    let mut desk = looking();
    desk.act(Action::OpenSettings(SettingsTab::Audio));
    let out = debug(&mut desk, DebugAction::OpenConnectionInfo);
    assert_eq!(asked_for(&out), [true]);
}

#[test]
fn the_voice_server_has_its_ping_only_while_the_call_is_up() {
    let mut desk = looking();
    told(&mut desk, vec![mias_voice()]);
    let server = info(&desk).server.unwrap();
    assert_eq!(server.address, "wss://voice.example:3100");
    assert_eq!(server.ping.as_deref(), Some("24 ms"));
    desk.call(CallPhase::Reconnecting {
        channel: id(GENERAL),
    });
    assert_eq!(info(&desk).server.unwrap().ping, None);
}

#[test]
fn a_chip_lists_one_persons_streams_and_a_second_click_everybodys() {
    let mut desk = looking();
    // Nobody to choose between.
    told(&mut desk, vec![mias_voice()]);
    assert!(info(&desk).chips.is_empty());

    let slow = stream(StreamOf::OurMic, &[(Figure::Rtt, 400.0)]);
    let share = stream(StreamOf::Video(screen(ANA)), &[]);
    let all = vec![mias_voice(), slow, share];
    told(&mut desk, all.clone());
    let chips = info(&desk).chips;
    let shown: Vec<_> = chips
        .iter()
        .map(|chip| (chip.label.as_str(), chip.warns, chip.chosen))
        .collect();
    assert_eq!(
        shown,
        [
            ("All", false, true),
            ("You", true, false),
            ("Mia", false, false),
            ("Ana", false, false),
        ]
    );
    let listed = |desk: &Desk| (info(desk).sent.len(), info(desk).received.len());
    assert_eq!(listed(&desk), (1, 2));
    let out = debug(&mut desk, DebugAction::Filter(Party::You));
    assert_eq!(out.changed, Changed::DEBUG);
    assert_eq!(listed(&desk), (1, 0));
    debug(&mut desk, DebugAction::Filter(Party::Person(id(ANA))));
    assert_eq!(listed(&desk), (0, 1));
    debug(&mut desk, DebugAction::Filter(Party::Person(id(ANA))));
    assert_eq!(listed(&desk), (1, 2));

    // Somebody who is gone for good does not stay chosen.
    debug(&mut desk, DebugAction::Filter(Party::Person(id(ANA))));
    for _ in 0..10 {
        told(&mut desk, all[..2].to_vec());
    }
    assert_eq!(listed(&desk), (1, 1));
    assert!(info(&desk).chips[0].chosen);
}

#[test]
fn the_encryption_card_has_the_code_and_who_can_decrypt() {
    let mut desk = looking();
    let badges = |desk: &Desk| {
        let card = info(desk).encryption.unwrap();
        let badges = card.badges.iter();
        let badges: Vec<_> = badges.map(|b| (b.text.clone(), b.tone)).collect();
        (badges, card.code, card.warns)
    };
    let setting_up = ("Setting up".to_owned(), Tone::Warn);
    assert_eq!(badges(&desk), (vec![setting_up], None, false));

    let mut encryption = Encryption {
        failed: false,
        call_code: Some("4829 1047".into()),
        can_decrypt: vec![id(ME), id(MIA), id(98), id(99)],
    };
    desk.event(ClientEvent::Encryption(encryption.clone()));
    let encrypted = ("Encrypted".to_owned(), Tone::Good);
    let unknown = ("2 unknown listeners".to_owned(), Tone::Danger);
    assert_eq!(
        badges(&desk),
        (
            vec![encrypted, unknown.clone()],
            Some("4829 1047".into()),
            true
        )
    );
    encryption.failed = true;
    desk.event(ClientEvent::Encryption(encryption));
    let failed = ("Failed".to_owned(), Tone::Danger);
    assert_eq!(badges(&desk), (vec![failed, unknown], None, true));

    desk.call(CallPhase::None);
    assert_eq!(info(&desk).encryption, None);
}

#[test]
fn a_box_is_on_watched_tiles_and_ours_reads_what_we_send() {
    let mut desk = in_call();
    let streams = desk.tab_of(&streams_of(GENERAL));
    desk.tab(TabAction::Activate(streams));
    desk.event(ClientEvent::Share(live_share(Some(9), false)));
    let labels = |desk: &Desk, client: u64| {
        let tiles = desk.model.stage_tiles(desk.now);
        let tile = tiles
            .iter()
            .find(|tile| tile.key == screen(client))
            .unwrap();
        let lines = desk.model.debug_box(tile)?;
        Some(lines.iter().map(|line| line.label).collect::<Vec<_>>())
    };
    assert_eq!(labels(&desk, MIA), None);
    desk.settings(|settings| settings.video.debug_info = true);
    assert_eq!(labels(&desk, MIA), Some(vec!["Codec", "Stats"]));
    let fps = [(Figure::Fps, 60.0), (Figure::EncodeMs, 2.0)];
    told(
        &mut desk,
        vec![
            stream(StreamOf::OurShare, &fps),
            stream(StreamOf::Video(screen(MIA)), &fps),
        ],
    );
    assert_eq!(labels(&desk, ME), Some(vec!["Codec", "FPS", "Encode"]));
    assert_eq!(labels(&desk, MIA), Some(vec!["Codec", "FPS"]));
    desk.act(Action::WatchTile {
        tile: screen(ME),
        on: false,
    });
    assert_eq!(labels(&desk, ME), None);
}
