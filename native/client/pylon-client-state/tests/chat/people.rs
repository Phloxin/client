//! Profiles, our own status and profile, and going away by itself.

use std::time::Duration;

use jiff::tz::TimeZone;
use pylon_call_api::{AccountState, ClientEvent, EventLink, Presence, StreamInfo, VoiceInfo};
use pylon_chat_api::{ChatCommand, ChatEvent, PresenceKind};
use pylon_client_state::profile::{
    ClearAfter, MuteKind, ProfileAction, ProfileDraft, ProfileDrafts, ProfileView, WatchButton,
    clear_after_choices, clear_after_secs, last_seen_text, member_for_text, member_since_ms,
    mute_chip, time_left, voice_dot,
};
use pylon_client_state::{
    Action, Changed, DesktopRequest, HostChange, MeAction, MentionMatch, Outcome, TabAction,
};

use crate::support::*;

const MINUTE: u64 = 60_000;
const HOUR: u64 = 60 * MINUTE;
const DAY: u64 = 24 * HOUR;
/// 2026-03-15 12:00 UTC
const NOON: u64 = 1_773_576_000_000;

fn me(desk: &mut Desk, action: MeAction) -> Outcome {
    desk.act(Action::Me(action))
}

fn view(desk: &Desk, who: u64) -> ProfileView {
    desk.model.profile_view(&id(who), desk.now).unwrap()
}

fn patch(
    desk: &mut Desk,
    who: u64,
    change: impl FnOnce(&mut pylon_chat_api::ProfileExtra),
) -> Outcome {
    desk.chat(ChatEvent::ExtraChanged {
        client: id(who),
        extra: extra(change),
    })
}

#[test]
fn last_seen_counts_in_the_largest_whole_unit_and_turns_into_a_date_after_a_week() {
    let utc = TimeZone::UTC;
    for (ago, text) in [
        (0, "Last seen just now"),
        (MINUTE - 1, "Last seen just now"),
        (MINUTE, "Last seen 1 min ago"),
        (HOUR - 1, "Last seen 59 min ago"),
        (HOUR, "Last seen 1 h ago"),
        (DAY - 1, "Last seen 23 h ago"),
        (DAY, "Last seen 1 d ago"),
        (8 * DAY - 1, "Last seen 7 d ago"),
        (8 * DAY, "Last seen 7 Mar"),
        (100 * DAY, "Last seen 5 Dec 2025"),
    ] {
        assert_eq!(last_seen_text(NOON - ago, NOON, &utc), text);
    }
    assert_eq!(
        last_seen_text(NOON + HOUR, NOON, &utc),
        "Last seen just now"
    );
    // Noon UTC is already the next day in Auckland.
    let auckland = TimeZone::get("Pacific/Auckland").unwrap();
    assert_eq!(
        last_seen_text(NOON - 8 * DAY, NOON, &auckland),
        "Last seen 8 Mar"
    );
}

#[test]
fn the_time_left_is_rounded_to_the_nearest_of_its_largest_unit() {
    let left = |ms| time_left(Some(NOON + ms), NOON);
    assert_eq!(left(1).as_deref(), Some("1 min"));
    assert_eq!(left(48 * MINUTE + 29_000).as_deref(), Some("48 min"));
    assert_eq!(left(59 * MINUTE + 30_000).as_deref(), Some("1 h"));
    assert_eq!(left(3 * HOUR).as_deref(), Some("3 h"));
    assert_eq!(left(2 * DAY).as_deref(), Some("2 d"));
    assert_eq!(left(0), None);
    assert_eq!(time_left(None, NOON), None);
}

#[test]
fn a_status_message_that_clears_itself_can_keep_its_time() {
    let first = |expires| clear_after_choices(expires, NOON)[0].clone();
    assert_eq!(first(None), (ClearAfter::Never, "Don't clear".into()));
    assert_eq!(
        first(Some(NOON + 48 * MINUTE)),
        (ClearAfter::Keep, "Keep (48 min)".into())
    );
    let secs = |choice, left: u64| clear_after_secs(choice, Some(NOON + left), NOON);
    assert_eq!(secs(ClearAfter::Keep, 90_500), Some(90));
    assert_eq!(secs(ClearAfter::Keep, 1), Some(60), "the server's least");
    assert_eq!(secs(ClearAfter::Never, HOUR), None);
    assert_eq!(secs(ClearAfter::Week, 0), Some(7 * 24 * 3600));
}

#[test]
fn an_id_says_when_its_account_was_made() {
    // One day after 2024-01-01T00:00:00Z.
    assert_eq!(
        member_since_ms(&id(DAY << 22 | 5)),
        Some(1_704_067_200_000 + DAY)
    );
    assert_eq!(member_since_ms(&id(0)), None);
}

#[test]
fn how_long_ago_an_account_was_made_counts_anniversaries_and_the_days_since_the_last() {
    let utc = TimeZone::UTC;
    let at = |date: &str| {
        let time: jiff::Timestamp = format!("{date}T12:00:00Z").parse().unwrap();
        time.as_millisecond() as u64
    };
    let ago = |from, to| member_for_text(at(from), at(to), &utc);
    for (to, text) in [
        ("2025-03-14", "Today"),
        ("2025-03-15", "1 day"),
        ("2025-04-23", "40 days"),
        ("2026-03-13", "364 days"),
        ("2026-03-14", "1 year"),
        ("2026-03-26", "1 year, 12 days"),
        ("2028-03-15", "3 years, 1 day"),
    ] {
        assert_eq!(ago("2025-03-14", to).as_deref(), Some(text), "{to}");
    }
    assert_eq!(ago("2024-02-29", "2025-03-01").as_deref(), Some("1 year"));
    assert_eq!(ago("2025-03-14", "2025-03-13"), None);
}

#[test]
fn a_status_dot_says_the_status_and_its_message_and_in_voice_only_away_and_busy_have_one() {
    let mut desk = Desk::connected();
    assert_eq!(desk.model.status_tooltip(&id(ANA)).as_deref(), Some("Away"));
    patch(&mut desk, BEN, |e| {
        e.status_message = Some("fishing".into())
    });
    assert_eq!(
        desk.model.status_tooltip(&id(BEN)).as_deref(),
        Some("Offline — fishing")
    );
    assert_eq!(voice_dot(Presence::Away), Some(Presence::Away));
    assert_eq!(voice_dot(Presence::Online), None);
    assert_eq!(voice_dot(Presence::Offline), None);
}

#[test]
fn a_mention_offers_everyone_first_and_then_people_by_part_of_their_name_eight_in_all() {
    let mut desk = Desk::connected();
    let found = |desk: &Desk, query: &str| -> Vec<String> {
        desk.model
            .mention_matches(query)
            .into_iter()
            .map(|found| match found {
                MentionMatch::Everyone => "@".to_owned(),
                MentionMatch::Person { name, .. } => name,
            })
            .collect()
    };
    assert_eq!(found(&desk, ""), ["@", "Chris", "Mia", "Ana", "Ben"]);
    assert_eq!(found(&desk, "E"), ["@", "Ben"]);
    assert_eq!(found(&desk, "evr"), Vec::<String>::new());
    assert_eq!(found(&desk, "iA"), ["Mia"]);
    desk.change_directory(|d| {
        let info = d.clients[&id(MIA)].clone();
        for n in 10..30 {
            let name = format!("user{n}");
            d.clients.insert(
                id(n),
                pylon_call_api::ClientInfo {
                    name,
                    ..info.clone()
                },
            );
        }
        d.clients.get_mut(&id(BEN)).unwrap().name.clear();
    });
    let users = found(&desk, "user");
    assert_eq!((users.len(), users[0].as_str()), (8, "user10"));
    assert_eq!(found(&desk, "").len(), 8);
    // Accounts 9 and 10: by age, not as text.
    assert_eq!(found(&desk, "")[4], "user10");
}

#[test]
fn an_editors_count_is_of_the_trimmed_text_and_an_emoji_is_one() {
    use pylon_client_state::profile::text_counter;
    assert_eq!(text_counter(" hi 👋 ", 4), ("4 / 4".to_owned(), false));
    assert_eq!(text_counter("hello", 4), ("5 / 4".to_owned(), true));
}

#[test]
fn a_moderators_hold_is_shown_before_ones_own_mute() {
    let mut voice = VoiceInfo {
        muted: true,
        ..voice_info(id(GENERAL))
    };
    assert_eq!(mute_chip(&voice), Some((MuteKind::Muted, "Muted")));
    voice.deafened = true;
    assert_eq!(mute_chip(&voice), Some((MuteKind::Deafened, "Deafened")));
    voice.server_deafened = true;
    assert_eq!(
        mute_chip(&voice),
        Some((MuteKind::DeafenedByModerator, "Deafened by a moderator"))
    );
    voice.gagged = true;
    assert_eq!(
        mute_chip(&voice),
        Some((MuteKind::MutedByModerator, "Muted by a moderator"))
    );
    assert_eq!(mute_chip(&voice_info(id(GENERAL))), None);
}

#[test]
fn a_profile_says_what_the_directory_and_the_chat_core_know() {
    let mut desk = Desk::connected();
    patch(&mut desk, BEN, |e| {
        e.about = Some("hello".into());
        e.status_message = Some("fishing".into());
        e.last_seen_ms = Some(START_MS - 3 * HOUR);
        e.version = Some("0.1.9 (Linux)".into());
    });
    let ben = view(&desk, BEN);
    assert_eq!((ben.name.as_str(), ben.status), ("Ben", "Offline"));
    assert_eq!(ben.last_seen.as_deref(), Some("Last seen 3 h ago"));
    assert_eq!(ben.about.as_deref(), Some("hello"));
    assert_eq!(ben.version, None, "not while offline");
    assert_eq!(ben.action, Some(ProfileAction::Message));
    assert!(ben.can_call && ben.volume.is_none());

    patch(&mut desk, MIA, |e| {
        e.version = Some("0.1.9 (Linux)".into());
        e.device = Some("desktop".into());
        e.last_seen_ms = Some(START_MS);
    });
    let mia = view(&desk, MIA);
    assert_eq!(mia.version.as_deref(), Some("0.1.9 (Linux) · Desktop"));
    assert_eq!(mia.last_seen, None, "not while here");

    desk.host(HostChange::AppVersion("0.1.10 (Linux)".into()));
    let own = view(&desk, ME);
    assert!(own.is_self && own.action.is_none() && !own.can_call);
    assert_eq!(own.version.as_deref(), Some("0.1.10 (Linux)"));
    assert!(desk.model.profile_view(&id(99), desk.now).is_none());
}

#[test]
fn a_profile_offers_to_join_where_they_are_unless_we_are_there() {
    let mut desk = Desk::connected();
    desk.change_directory(|d| {
        for who in [MIA, ANA, BEN] {
            d.voice.insert(id(who), voice_info(id(GENERAL)));
        }
    });
    let mia = view(&desk, MIA);
    assert_eq!(
        mia.action,
        Some(ProfileAction::Join {
            channel: id(GENERAL),
            label: "Join General".into()
        })
    );
    let voice = mia.voice.unwrap();
    assert_eq!(voice.title, "In voice · General");
    let with = voice.with.unwrap();
    assert_eq!(with.line(), "With Ana and Ben");
    assert_eq!(
        with.named,
        [
            (Some(id(ANA)), "Ana".to_owned()),
            (Some(id(BEN)), "Ben".to_owned())
        ]
    );
    assert!(with.rest.is_empty());
    assert!(mia.volume.is_some());

    desk.join(GENERAL);
    let mia = view(&desk, MIA);
    assert_eq!(mia.action, Some(ProfileAction::Message));
    let with = mia.voice.unwrap().with.unwrap();
    assert_eq!(with.line(), "With you, Ana and 1 other");
    assert_eq!(with.named[0], (None, "you".to_owned()));
    assert_eq!(with.rest, ["Ben"], "who is counted can be listed");

    desk.change_directory(|d| {
        d.voice.clear();
        d.voice.insert(id(MIA), voice_info(id(MIA_DM)));
    });
    let mia = view(&desk, MIA);
    assert_eq!(
        mia.action,
        Some(ProfileAction::Join {
            channel: id(MIA_DM),
            label: "Join call".into()
        })
    );
    assert!(!mia.can_call, "it would open the same call");

    desk.change_directory(|d| {
        d.voice.insert(id(MIA), voice_info(id(999)));
    });
    let mia = view(&desk, MIA);
    assert_eq!(
        (mia.voice, mia.action),
        (None, Some(ProfileAction::Message))
    );
}

#[test]
fn a_share_is_watched_from_the_profile_here_or_after_joining() {
    let mut desk = Desk::connected();
    desk.change_directory(|d| {
        d.streams.push(StreamInfo {
            key: stream_key(1),
            owner: id(MIA),
            channel: id(GAMES),
            viewers: vec![],
        });
    });
    let button = |desk: &Desk| view(desk, MIA).share.unwrap().button;
    assert_eq!(button(&desk), Some(WatchButton::JoinAndWatch));
    desk.join(GAMES);
    assert_eq!(button(&desk), Some(WatchButton::Watch));
    assert_eq!(view(&desk, MIA).share.unwrap().detail, "Live in Games");
}

#[test]
fn a_profile_on_screen_is_drawn_anew_when_what_it_says_changes_and_only_then() {
    let mut desk = Desk::connected();
    desk.tab(TabAction::OpenProfile(id(BEN)));
    assert_eq!(
        patch(&mut desk, MIA, |e| e.about = Some("x".into())).changed,
        Changed::EMPTY
    );
    let seen = START_MS - 5 * MINUTE;
    let out = patch(&mut desk, BEN, |e| e.last_seen_ms = Some(seen));
    assert_eq!(out.changed, Changed::PROFILE);
    assert!(out.wake_at.is_some());
    assert_eq!(desk.wait(30_000).changed, Changed::EMPTY);
    assert_eq!(desk.wait(30_000).changed, Changed::PROFILE, "a minute more");
    let out = desk.change_directory(|d| {
        d.clients.get_mut(&id(BEN)).unwrap().presence = Presence::Online;
    });
    assert!(out.changed.contains(Changed::PROFILE | Changed::TRAFFIC));
    assert_eq!(view(&desk, BEN).status, "Online");
}

#[test]
fn what_is_known_of_a_person_is_kept_before_the_directory_names_them_and_goes_with_them() {
    let mut desk = Desk::connected();
    patch(&mut desk, 9, |e| e.about = Some("new here".into()));
    desk.change_directory(|d| {
        let info = d.clients[&id(MIA)].clone();
        d.clients.insert(id(9), info);
    });
    assert_eq!(view(&desk, 9).about.as_deref(), Some("new here"));
    desk.change_directory(|d| {
        d.clients.remove(&id(9));
    });
    assert!(!desk.model.chat.extras.contains_key(&id(9)));
}

#[test]
fn people_who_come_and_go_are_logged_and_we_are_not() {
    let mut desk = Desk::connected();
    let set = |desk: &mut Desk, who: u64, presence: Presence| {
        desk.change_directory(|d| d.clients.get_mut(&id(who)).unwrap().presence = presence)
    };
    set(&mut desk, BEN, Presence::Away);
    set(&mut desk, BEN, Presence::Online);
    set(&mut desk, MIA, Presence::Offline);
    let out = set(&mut desk, ME, Presence::Offline);
    assert!(!out.changed.contains(Changed::TRAFFIC));
    let log: Vec<(String, &str)> = desk
        .model
        .chat
        .traffic
        .entries()
        .map(|e| (e.name.clone(), e.action.text()))
        .collect();
    assert_eq!(
        log,
        [
            ("Ben".to_owned(), "came online"),
            ("Mia".to_owned(), "went offline")
        ]
    );
}

#[test]
fn our_status_and_its_message_are_sent_and_need_the_connection() {
    let mut desk = Desk::connected();
    let out = me(&mut desk, MeAction::SetStatus(PresenceKind::DoNotDisturb));
    assert!(matches!(
        &asked(&desk, &out)[..],
        [ChatCommand::SetPresence {
            status: Some(PresenceKind::DoNotDisturb),
            status_message: None,
            ..
        }]
    ));

    let save = |text: &str, clear_after| MeAction::SaveStatusMessage {
        text: text.into(),
        clear_after,
    };
    let out = me(&mut desk, save(" fishing ", ClearAfter::Hour));
    assert!(matches!(&asked(&desk, &out)[..],
        [ChatCommand::SetPresence { status: None, status_message: Some(Some(m)), clear_after_secs: Some(3600) }]
            if m == "fishing"));
    patch(&mut desk, ME, |e| e.status_message = Some("fishing".into()));
    assert!(
        me(&mut desk, save("fishing", ClearAfter::Never))
            .chat
            .is_empty(),
        "as it is"
    );
    let out = me(&mut desk, save(" ", ClearAfter::Hour));
    assert!(matches!(
        &asked(&desk, &out)[..],
        [ChatCommand::SetPresence {
            status_message: Some(None),
            clear_after_secs: None,
            ..
        }]
    ));
    assert!(
        me(&mut desk, save("much too long", ClearAfter::Never))
            .chat
            .is_empty()
    );
    assert_eq!(
        notices(&desk),
        ["Status message is limited to 12 characters"]
    );

    desk.account(EventLink::Reconnecting { attempt: 1 });
    assert!(
        me(&mut desk, MeAction::SetStatus(PresenceKind::Online))
            .chat
            .is_empty()
    );
    assert!(notices(&desk).last().unwrap().starts_with("Not connected"));
}

#[test]
fn our_name_about_and_picture_are_sent_trimmed_and_checked() {
    let mut desk = Desk::connected();
    let out = me(&mut desk, MeAction::SetName(" Chris ".into()));
    assert!(matches!(&asked(&desk, &out)[..],
        [ChatCommand::PatchSelf { nickname: Some(n), about: None, avatar: None }] if n == "Chris"));
    assert!(
        me(&mut desk, MeAction::SetName("  ".into()))
            .chat
            .is_empty()
    );
    let out = me(&mut desk, MeAction::SetAbout("  ".into()));
    assert!(matches!(
        &asked(&desk, &out)[..],
        [ChatCommand::PatchSelf {
            about: Some(None),
            ..
        }]
    ));
    assert!(
        me(&mut desk, MeAction::SetAbout("sixteen letters!".into()))
            .chat
            .is_empty()
    );
    let out = me(&mut desk, MeAction::SetAvatar(None));
    assert!(matches!(
        &asked(&desk, &out)[..],
        [ChatCommand::PatchSelf {
            avatar: Some(None),
            ..
        }]
    ));
    desk.chat(ChatEvent::SelfPatchFailed {
        field: "nickname",
        error: refused(400, ""),
    });
    assert_eq!(
        notices(&desk).last().unwrap(),
        "Failed to set nickname: refused with 400"
    );
}

/// Reads the idle time as the program does: whenever the model asks.
fn idle_for(desk: &mut Desk, seconds: u64) -> Vec<ChatCommand> {
    let out = desk.wait(5_000);
    assert!(
        out.desktop
            .iter()
            .any(|r| matches!(r, DesktopRequest::ReadIdle)),
        "asked for every five seconds"
    );
    assert!(!out.changed.contains(Changed::DESKTOP));
    let out = desk.host(HostChange::Idle(Some(Duration::from_secs(seconds))));
    asked(desk, &out)
}

fn echo(desk: &mut Desk, presence: Presence) {
    desk.change_directory(|d| d.clients.get_mut(&id(ME)).unwrap().presence = presence);
}

fn sets(commands: &[ChatCommand], kind: PresenceKind) -> bool {
    matches!(commands, [ChatCommand::SetPresence { status: Some(k), .. }] if *k == kind)
}

#[test]
fn we_go_away_after_the_minutes_set_and_come_back_with_the_first_input() {
    let mut desk = Desk::connected();
    assert!(idle_for(&mut desk, 899).is_empty());
    assert!(sets(&idle_for(&mut desk, 900), PresenceKind::Away));
    assert!(idle_for(&mut desk, 905).is_empty(), "asked for already");
    echo(&mut desk, Presence::Away);
    assert!(idle_for(&mut desk, 910).is_empty());
    assert!(sets(&idle_for(&mut desk, 0), PresenceKind::Online));

    desk.settings(|s| s.general.auto_idle_enabled = false);
    echo(&mut desk, Presence::Online);
    assert!(idle_for(&mut desk, 5000).is_empty());
}

#[test]
fn a_status_chosen_by_hand_is_left_alone() {
    let mut desk = Desk::connected();
    me(&mut desk, MeAction::SetStatus(PresenceKind::Online));
    assert!(idle_for(&mut desk, 1000).is_empty());
    assert!(idle_for(&mut desk, 0).is_empty());
    assert!(
        sets(&idle_for(&mut desk, 1000), PresenceKind::Away),
        "active in between"
    );
}

#[test]
fn talking_where_others_hear_it_counts_as_being_here_and_talking_muted_does_not() {
    let mut desk = Desk::connected();
    desk.join(GENERAL);
    desk.event(ClientEvent::LocalTalking(true));
    assert!(idle_for(&mut desk, 1000).is_empty());
    desk.event(ClientEvent::LocalTalking(false));
    assert!(idle_for(&mut desk, 1005).is_empty(), "spoke a moment ago");
    desk.act(Action::SetMuted(true));
    for _ in 0..180 {
        desk.wait(5_000);
    }
    desk.event(ClientEvent::LocalTalking(true));
    assert!(sets(&idle_for(&mut desk, 2000), PresenceKind::Away));
}

/// A program started anew on what the last one kept, with our status as the server has it.
fn started_again(last: &Desk, presence: Presence) -> Desk {
    let settings = std::sync::Arc::clone(&last.model.core.settings);
    let mut next = Desk::signed_out();
    next.event(ClientEvent::Settings(settings));
    next.connect();
    echo(&mut next, presence);
    next
}

#[test]
fn away_set_for_want_of_input_ends_with_the_next_input_after_a_restart_too() {
    let mut desk = Desk::connected();
    echo(&mut desk, Presence::Online);
    assert!(sets(&idle_for(&mut desk, 16 * 60), PresenceKind::Away));
    // The program may end before the server's word that we are Away.
    let mut next = started_again(&desk, Presence::Away);
    assert!(
        idle_for(&mut next, 16 * 60).is_empty(),
        "nobody is there yet"
    );
    assert!(sets(&idle_for(&mut next, 0), PresenceKind::Online));
    echo(&mut next, Presence::Online);
    idle_for(&mut next, 0);

    // From then on it is the user's: Away as they chose it stays, in the next run as well.
    me(&mut next, MeAction::SetStatus(PresenceKind::Away));
    echo(&mut next, Presence::Away);
    assert!(idle_for(&mut next, 0).is_empty());
    let mut last = started_again(&next, Presence::Away);
    assert!(idle_for(&mut last, 0).is_empty());
}

#[test]
fn away_chosen_by_hand_over_our_own_stays_after_a_restart() {
    let mut desk = Desk::connected();
    echo(&mut desk, Presence::Online);
    idle_for(&mut desk, 16 * 60);
    echo(&mut desk, Presence::Away);
    idle_for(&mut desk, 16 * 60);
    me(&mut desk, MeAction::SetStatus(PresenceKind::Away));
    let mut next = started_again(&desk, Presence::Away);
    assert!(idle_for(&mut next, 0).is_empty());
}

#[test]
fn what_a_profiles_open_editors_hold_is_kept_until_they_close_or_the_session_ends() {
    let mut desk = Desk::connected();
    let write = |desk: &mut Desk, draft: ProfileDraft| {
        desk.act(Action::Me(MeAction::Typed(draft)));
    };
    write(&mut desk, ProfileDraft::Name(Some("Chris".into())));
    write(&mut desk, ProfileDraft::About(Some("me".into())));
    let status = Some(("out".to_owned(), ClearAfter::Hour));
    write(&mut desk, ProfileDraft::Status(status.clone()));
    write(&mut desk, ProfileDraft::Poke(id(MIA), Some("hey".into())));
    write(&mut desk, ProfileDraft::Poke(id(ANA), Some("you".into())));
    write(&mut desk, ProfileDraft::Name(None));
    write(&mut desk, ProfileDraft::Poke(id(MIA), None));
    let held = ProfileDrafts {
        name: None,
        status,
        about: Some("me".into()),
        pokes: [(id(ANA), "you".to_owned())].into(),
    };
    assert_eq!(desk.model.chat.profile_drafts, held);
    desk.event(ClientEvent::Account(AccountState::SignedOut(None)));
    assert_eq!(desk.model.chat.profile_drafts, ProfileDrafts::default());
}
