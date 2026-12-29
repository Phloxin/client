//! The window's title, the tray, clicks on notifications, the link's and our removal's news, and
//! the settings' sections.

use std::time::Duration;

use jiff::tz::TimeZone;
use pylon_call_api::{
    AccountState, ChatSettings, ClientCommand, ClientEvent, ClockFormat, Cue, Directory, EventLink,
    GeneralSettings, MotionSettings, NotificationRow, NotificationSettings, SignInError,
    WindowBounds,
};
use pylon_chat_api::ChatEvent;
use pylon_client_state::{
    Action, Changed, DeskAction, DesktopRequest, HostChange, OpenMenu, Outcome, Page, SettingsTab,
    TrayState, TrayVoice,
};

use crate::support::*;

fn desk_action(desk: &mut Desk, action: DeskAction) -> Outcome {
    desk.act(Action::Desk(action))
}

fn activates(out: &Outcome) -> bool {
    out.desktop
        .iter()
        .any(|r| matches!(r, DesktopRequest::ActivateWindow))
}

fn trays(out: &Outcome) -> Vec<TrayState> {
    out.desktop
        .iter()
        .filter_map(|r| match r {
            DesktopRequest::Tray(state) => Some(*state),
            _ => None,
        })
        .collect()
}

fn titles(out: &Outcome) -> Vec<String> {
    out.desktop
        .iter()
        .filter_map(|r| match r {
            DesktopRequest::Title(title) => Some(title.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn the_title_names_the_server_and_the_account_while_connected() {
    let mut desk = Desk::signed_out();
    desk.settings(|s| s.interface.user = "chris".into());
    assert_eq!(desk.model.window_title(), "Pylon");
    let out = desk.connect();
    assert_eq!(
        titles(&out),
        [
            format!("{HOST} | Joined as chris"),
            "Pylon HQ | Joined as chris".to_owned()
        ]
    );
    assert!(
        titles(&desk.open(GENERAL)).is_empty(),
        "told when it changes"
    );
    let out = desk.event(ClientEvent::Account(AccountState::SignedOut(None)));
    assert_eq!(titles(&out), ["Pylon"]);
}

#[test]
fn the_tray_shows_deafened_before_muted_before_talking_and_the_unread_count() {
    let mut desk = Desk::connected();
    let voice = |out: Outcome| trays(&out).last().map(|t| t.voice);
    assert_eq!(
        voice(desk.event(ClientEvent::LocalSound(true))),
        Some(TrayVoice::Talking)
    );
    assert_eq!(
        voice(desk.act(Action::SetMuted(true))),
        Some(TrayVoice::Muted)
    );
    assert_eq!(
        voice(desk.act(Action::SetDeafened(true))),
        Some(TrayVoice::Deafened)
    );
    assert_eq!(voice(desk.act(Action::SetMuted(false))), None, "no change");
    let out = desk.arrives(message(MIA_DM, 10, MIA));
    assert_eq!(
        trays(&out),
        [TrayState {
            voice: TrayVoice::Deafened,
            unread: 1
        }]
    );
}

#[test]
fn a_click_on_a_notification_brings_the_window_and_its_chat() {
    let mut desk = Desk::connected();
    desk.window(false, false, false);
    desk.arrives(message(MIA_DM, 10, MIA));
    desk.act(Action::OpenSettings(SettingsTab::General));
    let clicked = || DeskAction::NotificationClicked {
        key: format!("dm:{MIA_DM}"),
    };
    let out = desk_action(&mut desk, clicked());
    assert!(activates(&out));
    assert_eq!(desk.fronts(), [chat_of(MIA_DM)]);
    assert_eq!(desk.model.ui.page, Page::Stage);
    assert!(
        closed_popups(&out).is_empty(),
        "a clicked one is gone already"
    );

    desk.open(GENERAL);
    assert!(activates(&desk_action(&mut desk, clicked())));
    assert_eq!(desk.fronts(), [chat_of(GENERAL)], "one that is forgotten");
}

#[test]
fn a_notification_the_desktop_took_away_is_not_closed_again() {
    let mut desk = Desk::connected();
    desk.window(false, false, false);
    desk.arrives(message(MIA_DM, 10, MIA));
    desk_action(
        &mut desk,
        DeskAction::NotificationGone {
            key: format!("dm:{MIA_DM}"),
        },
    );
    assert!(closed_popups(&desk.open(MIA_DM)).is_empty());
}

#[test]
fn a_notice_and_an_alert_open_their_chats_and_close_their_panel() {
    let mut desk = Desk::connected();
    desk.arrives(mentioning_us(GENERAL, 10, MIA));
    desk.arrives(message(MIA_DM, 11, MIA));
    desk.act(Action::OpenMenu(OpenMenu::Bell));
    let notice = desk.model.chat.bell.entries()[0].id;
    desk_action(&mut desk, DeskAction::OpenNotice(notice));
    assert_eq!(desk.fronts(), [chat_of(GENERAL)]);
    assert!(desk.model.ui.open_menu.is_none());
    desk.act(Action::OpenMenu(OpenMenu::Inbox));
    let alert = desk.model.chat.inbox.alerts()[0].id;
    desk_action(&mut desk, DeskAction::OpenAlert(alert));
    assert_eq!(desk.fronts(), [chat_of(MIA_DM)]);
    assert!(
        desk.model.chat.inbox.alerts().is_empty(),
        "it is on screen now"
    );
    desk_action(&mut desk, DeskAction::ClearBell);
    assert!(desk.model.chat.bell.entries().is_empty());
}

#[test]
fn what_a_view_did_is_said_for_six_seconds_and_goes_with_a_click() {
    let mut desk = Desk::connected();
    desk_action(&mut desk, DeskAction::Say("Link copied".into()));
    desk.wait(5_999);
    desk_action(&mut desk, DeskAction::Say("Link copied".into()));
    desk.wait(5_999);
    assert_eq!(
        notices(&desk),
        ["Link copied"],
        "said again, it started over"
    );
    assert_eq!(desk.wait(1).changed, Changed::OVERLAY);
    assert!(notices(&desk).is_empty());
    desk_action(&mut desk, DeskAction::Say("Link copied".into()));
    let shown = desk.model.ui.notices[0].id;
    desk.act(Action::DismissNotice(shown));
    assert!(notices(&desk).is_empty());
}

#[test]
fn the_tray_and_a_second_start_bring_the_window() {
    let mut desk = Desk::signed_out();
    assert!(activates(&desk_action(&mut desk, DeskAction::OpenWindow)));
    let out = desk_action(&mut desk, DeskAction::StartedAgain { invite: None });
    assert!(activates(&out));
    assert!(desk.model.chat.server_dialog.is_none());
}

#[test]
fn a_test_notification_is_sent_even_while_focused_and_its_note_stays_for_eight_seconds() {
    let mut desk = Desk::connected();
    let out = desk_action(&mut desk, DeskAction::SendTest);
    assert_eq!(popups(&out), ["Pylon"]);
    assert!(desk.model.chat.test_note.unwrap().0.starts_with("Sent."));
    assert_eq!(desk.wait(7_999).changed, Changed::EMPTY);
    assert_eq!(desk.wait(1).changed, Changed::SETTINGS);
    assert!(desk.model.chat.test_note.is_none());

    desk.host(HostChange::Notifications(false));
    let out = desk_action(&mut desk, DeskAction::SendTest);
    assert!(popups(&out).is_empty());
    assert!(
        desk.model
            .chat
            .test_note
            .unwrap()
            .0
            .starts_with("Not available")
    );
}

#[test]
fn a_lost_link_notifies_once_and_the_notification_goes_when_it_is_back() {
    let mut desk = Desk::connected();
    desk.window(false, false, false);
    desk.settings(|s| {
        let row = NotificationRow::Sound(Cue::ConnectionLost);
        s.notifications.os_rows.insert(row, true);
    });
    let out = desk.account(EventLink::Reconnecting { attempt: 1 });
    assert_eq!(cues(&out), [Cue::ConnectionLost]);
    assert_eq!(popup_keys(&out), ["server:connection"]);
    let out = desk.account(EventLink::Reconnecting { attempt: 2 });
    assert!(cues(&out).is_empty() && popups(&out).is_empty());
    let out = desk.account(EventLink::Connected);
    assert_eq!(cues(&out), [Cue::Connected]);
    assert_eq!(closed_popups(&out), ["server:connection"]);
}

/// The core empties the directory before it says why the session is over.
#[test]
fn being_kicked_or_banned_has_its_own_sound_notice_and_notification() {
    for (error, cue, word) in [
        (
            SignInError::Kicked("x".into()),
            Cue::YouKickedServer,
            "kicked",
        ),
        (
            SignInError::Banned("x".into()),
            Cue::YouWereBanned,
            "banned",
        ),
    ] {
        let mut desk = Desk::connected();
        desk.window(false, false, false);
        desk.settings(|s| {
            s.notifications
                .os_rows
                .insert(NotificationRow::Sound(cue), true);
        });
        desk.chat(ChatEvent::SessionClosed);
        desk.event(ClientEvent::Directory(Directory::default().into()));
        let out = desk.event(ClientEvent::Account(AccountState::SignedOut(Some(error))));
        assert_eq!(cues(&out), [cue], "and not the plain one");
        assert_eq!(
            notices(&desk),
            [format!("You have been {word} from the server")]
        );
        assert_eq!(popup_keys(&out), ["server:removed"]);
        assert!(popups(&out)[0].contains("Pylon HQ"), "{:?}", popups(&out));
    }
}

#[test]
fn each_section_of_the_settings_has_its_command() {
    let mut desk = Desk::connected();
    let one = |desk: &mut Desk, action: Action| {
        let mut out = desk.act(action);
        assert_eq!(out.commands.len(), 1);
        out.commands.remove(0)
    };
    let chat = ChatSettings {
        clock: ClockFormat::H24,
        ..ChatSettings::default()
    };
    assert!(matches!(one(&mut desk, Action::SetChat(chat.clone())),
        ClientCommand::SetChat(c) if c == chat));
    let motion = MotionSettings {
        user_join: false,
        ..MotionSettings::default()
    };
    assert!(matches!(one(&mut desk, Action::SetMotion(motion)),
        ClientCommand::SetMotion(m) if m == motion));
    let general = GeneralSettings {
        auto_idle_minutes: 5000,
        ..GeneralSettings::default()
    };
    assert!(matches!(one(&mut desk, Action::SetGeneral(general)),
        ClientCommand::SetGeneral(g) if g.auto_idle_minutes == 1440));
    assert!(matches!(
        one(
            &mut desk,
            Action::SetNotifications(NotificationSettings::default())
        ),
        ClientCommand::SetNotifications(_)
    ));
    let bounds = WindowBounds {
        x: 1,
        y: 2,
        width: 900,
        height: 700,
        maximized: false,
    };
    assert!(
        matches!(one(&mut desk, Action::SetWindowBounds(Some(bounds))),
        ClientCommand::SetWindowBounds(Some(b)) if b == bounds)
    );
    assert!(desk.act(Action::SetWindowBounds(None)).commands.is_empty());
}

#[test]
fn the_system_is_kept_awake_by_its_setting_and_not_while_quitting() {
    let mut desk = Desk::connected();
    assert!(!desk.model.keeps_system_awake());
    desk.settings(|s| s.general.keep_system_awake = true);
    assert!(desk.model.keeps_system_awake());
    desk.act(Action::Quit);
    assert!(!desk.model.keeps_system_awake());
}

#[test]
fn times_follow_the_systems_way_until_the_setting_says_otherwise() {
    let mut desk = Desk::connected();
    desk.open_with(GENERAL, vec![message(GENERAL, 10, MIA)]);
    assert!(!desk.model.uses_12_hours());
    let out = desk.host(HostChange::TwelveHour(true));
    assert!(desk.model.uses_12_hours());
    assert!(out.changed.contains(Changed::CHAT_FEED));
    let out = desk.settings(|s| s.chat.clock = ClockFormat::H24);
    assert!(!desk.model.uses_12_hours());
    assert!(out.changed.contains(Changed::CHAT_FEED));
    let out = desk.host(HostChange::TwelveHour(false));
    assert!(out.changed.is_empty(), "the setting decides");
    let zone = TimeZone::get("Asia/Tokyo").unwrap();
    let out = desk.host(HostChange::Zone(zone.clone()));
    assert!(out.changed.contains(Changed::CHAT_FEED));
    assert!(desk.host(HostChange::Zone(zone)).changed.is_empty());
}

#[test]
fn nothing_of_the_chat_wakes_the_program_later_than_it_is_due() {
    let mut desk = Desk::connected();
    // The idle time is read every five seconds.
    let out = desk.wait(5_000);
    assert_eq!(out.wake_at, Some(desk.now + Duration::from_secs(5)));
    desk.open_with(GENERAL, vec![]);
    // The tabs are written half a second after they changed.
    desk.wait(1_000);
    let at_unix_ms = desk.unix_ms;
    let out = desk.chat(ChatEvent::TypingStarted {
        channel: id(GENERAL),
        client: id(MIA),
        at_unix_ms: at_unix_ms - 7_000,
    });
    assert_eq!(out.wake_at, Some(desk.now + Duration::from_secs(3)));
}

#[test]
fn migration_host_updates_and_actions_emit_expected_desktop_requests() {
    use std::path::PathBuf;

    use pylon_client_state::{MigrationAction, MigrationHost};

    let mut desk = Desk::connected();
    let initial = MigrationHost {
        device_reset_notice: true,
        servers_decrypt_failed_notice: true,
        can_delete_old_electron_data: true,
        old_electron_data_path: Some(PathBuf::from("/tmp/old-pylon")),
    };
    let out = desk.host(HostChange::Migration(initial.clone()));
    assert!(out.changed.contains(Changed::SETTINGS | Changed::BANNER));
    assert_eq!(desk.model.host.migration, initial);

    // Repeating identical MigrationHost is a no-op.
    assert!(desk.host(HostChange::Migration(initial)).changed.is_empty());

    let out = desk.act(Action::Migration(MigrationAction::DismissDeviceResetNotice));
    assert!(!desk.model.host.migration.device_reset_notice);
    assert!(out.changed.contains(Changed::BANNER));
    assert!(
        out.desktop
            .iter()
            .any(|r| matches!(r, DesktopRequest::DismissMigrationDeviceResetNotice))
    );

    let out = desk.act(Action::Migration(
        MigrationAction::DismissServersDecryptFailedNotice,
    ));
    assert!(!desk.model.host.migration.servers_decrypt_failed_notice);
    assert!(out.desktop.iter().any(|r| matches!(
        r,
        DesktopRequest::DismissMigrationServersDecryptFailedNotice
    )));

    let out = desk.act(Action::Migration(MigrationAction::DeleteOldElectronData));
    assert!(
        out.desktop
            .iter()
            .any(|r| matches!(r, DesktopRequest::DeleteOldElectronData))
    );

    // Once cleanup is unavailable, DeleteOldElectronData emits no request.
    desk.host(HostChange::Migration(MigrationHost::default()));
    let out = desk.act(Action::Migration(MigrationAction::DeleteOldElectronData));
    assert!(out.desktop.is_empty());
}

#[test]
fn launch_on_startup_updates_settings_and_requests_desktop_write() {
    let mut desk = Desk::connected();
    assert_eq!(desk.model.host.launch_on_startup, None);

    let out = desk.host(HostChange::LaunchOnStartup(Some(true)));
    assert!(out.changed.contains(Changed::SETTINGS));
    assert_eq!(desk.model.host.launch_on_startup, Some(true));
    assert!(
        desk.host(HostChange::LaunchOnStartup(Some(true)))
            .changed
            .is_empty()
    );

    let out = desk.act(Action::SetLaunchOnStartup(false));
    assert!(
        out.desktop
            .iter()
            .any(|r| matches!(r, DesktopRequest::SetLaunchOnStartup(false)))
    );
    // The model waits for the host to report the resulting registry state.
    assert_eq!(desk.model.host.launch_on_startup, Some(true));
}
