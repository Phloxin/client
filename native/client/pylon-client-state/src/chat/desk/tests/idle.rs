use pylon_call_api::{GeneralSettings, Presence};
use pylon_chat_api::PresenceKind;

use super::super::*;
use Presence::{Away, DoNotDisturb, Offline, Online};

/// Where the clock of these tests starts.
const T0: u64 = 1_000_000;
const AWAY: PresenceKind = PresenceKind::Away;
const ONLINE: PresenceKind = PresenceKind::Online;

struct Setup {
    idle: AutoIdle,
    sent: Vec<PresenceKind>,
    settings: IdleSettings,
}

fn setup(enabled: bool, minutes: u32) -> Setup {
    Setup {
        idle: AutoIdle::default(),
        sent: Vec::new(),
        settings: IdleSettings { enabled, minutes },
    }
}

fn defaults() -> Setup {
    setup(true, 15)
}

impl Setup {
    fn tick(&mut self, status: Presence, idle: f64) {
        self.tick_at(Some(status), idle, 0, true);
    }

    fn tick_at(&mut self, status: Option<Presence>, idle: f64, ms: u64, sends: bool) {
        let at = IdleTick {
            status,
            idle_seconds: idle,
            settings: self.settings,
            now_ms: T0 + ms,
        };
        self.idle.tick(&at, |kind| {
            if sends {
                self.sent.push(kind);
            }
            sends
        });
    }
}

#[test]
fn new_and_malformed_settings_use_the_enabled_15_minute_default() {
    for minutes in [
        None,
        Some(0.0),
        Some(-1.0),
        Some(1.5),
        Some(f64::INFINITY),
        Some(f64::NAN),
        Some(1441.0),
    ] {
        assert_eq!(
            IdleSettings::normalized(None, minutes),
            IdleSettings {
                enabled: true,
                minutes: 15
            },
            "{minutes:?}"
        );
    }
    assert_eq!(
        IdleSettings::normalized(Some(false), Some(90.0)),
        IdleSettings {
            enabled: false,
            minutes: 90
        }
    );
    assert_eq!(
        IdleSettings::default(),
        IdleSettings::normalized(None, None)
    );
}

#[test]
fn the_setting_takes_whole_minutes_from_1_to_1440() {
    assert_eq!((MIN_IDLE_MINUTES, MAX_IDLE_MINUTES), (1, 1440));
    assert_eq!(DEFAULT_IDLE_MINUTES, 15);
    assert!(valid_idle_minutes(1.0));
    assert!(valid_idle_minutes(1440.0));
    assert!(!valid_idle_minutes(0.0));
    assert!(!valid_idle_minutes(1441.0));
    let stored = GeneralSettings {
        auto_idle_enabled: false,
        auto_idle_minutes: 30,
        ..GeneralSettings::default()
    };
    assert_eq!(
        IdleSettings::from(&stored),
        IdleSettings {
            enabled: false,
            minutes: 30
        }
    );
    assert_eq!(IDLE_POLL_INTERVAL_MS, 5000);
}

#[test]
fn it_goes_away_at_15_minutes_without_the_system_being_used_and_restores_online_on_activity() {
    let mut t = defaults();
    t.tick(Online, 899.0);
    assert_eq!(t.sent, []);
    t.tick(Online, 900.0);
    t.tick(Online, 905.0); // Still waiting for the server's answer: nothing twice.
    t.tick(Away, 910.0);
    t.tick(Away, 0.0);
    t.tick(Away, 1.0); // The answer to Online is awaited too.
    t.tick(Online, 2.0);
    assert_eq!(t.sent, [AWAY, ONLINE]);
}

#[test]
fn custom_thresholds_and_disabling_apply_at_once() {
    let mut t = setup(true, 2);
    t.tick(Online, 119.0);
    assert_eq!(t.sent, []);
    t.tick(Online, 120.0);
    t.tick(Away, 121.0);
    t.settings.enabled = false;
    t.tick(Away, 121.0);
    assert_eq!(t.sent, [AWAY, ONLINE]);

    let mut disabled = setup(false, 15);
    disabled.tick(Online, 10_000.0);
    disabled.tick(Away, 0.0);
    assert_eq!(disabled.sent, []);
}

#[test]
fn increasing_the_threshold_restores_an_automatically_away_user() {
    let mut t = defaults();
    t.tick(Online, 900.0);
    t.settings.minutes = 30;
    t.tick(Away, 901.0);
    assert_eq!(t.sent, [AWAY, ONLINE]);
}

#[test]
fn manual_away_dnd_invisible_and_an_unknown_status_are_never_changed() {
    for status in [Some(Away), Some(DoNotDisturb), Some(Offline), None] {
        let mut t = defaults();
        t.tick_at(status, 10_000.0, 0, true);
        t.tick_at(status, 0.0, 0, true);
        assert_eq!(t.sent, [], "{status:?}");
    }
}

#[test]
fn choosing_away_by_hand_while_auto_away_cancels_the_restoring() {
    let mut t = defaults();
    t.tick(Online, 900.0);
    t.tick(Away, 901.0);
    t.idle.manual_status_selected();
    t.tick(Away, 0.0);
    assert_eq!(t.sent, [AWAY]);
}

#[test]
fn a_manual_choice_wins_even_while_an_automatic_change_awaits_its_answer() {
    let mut t = defaults();
    t.tick(Online, 900.0);
    t.idle.manual_status_selected();
    t.tick(Online, 901.0); // A reading taken before the click.
    t.tick(Away, 0.0); // A late answer cannot claim a manual Away.
    assert_eq!(t.sent, [AWAY]);
    t.tick(Online, 0.0);
    t.tick(Online, 900.0);
    assert_eq!(t.sent, [AWAY, AWAY]);
}

#[test]
fn a_different_status_from_another_device_cancels_our_claim_to_away() {
    for answered_first in [false, true] {
        let mut t = defaults();
        t.tick(Online, 900.0);
        if answered_first {
            t.tick(Away, 901.0);
        }
        t.tick(DoNotDisturb, 902.0);
        t.tick(DoNotDisturb, 0.0);
        assert_eq!(t.sent, [AWAY]);
    }
}

#[test]
fn activity_before_the_answer_to_away_still_restores_online() {
    let mut t = defaults();
    t.tick(Online, 900.0);
    t.tick_at(Some(Online), 0.0, 20_000, true);
    t.tick_at(Some(Away), 1.0, 25_000, true);
    assert_eq!(t.sent, [AWAY, ONLINE]);
}

#[test]
fn another_device_going_online_is_respected_until_a_new_idle_period_here() {
    let mut t = defaults();
    t.tick(Online, 900.0);
    t.tick(Away, 901.0);
    t.tick(Online, 902.0);
    t.tick(Online, 1000.0);
    assert_eq!(t.sent, [AWAY]);
    t.tick(Online, 0.0);
    t.tick(Online, 900.0);
    assert_eq!(t.sent, [AWAY, AWAY]);
}

#[test]
fn a_failed_send_can_be_tried_again_and_an_unanswered_one_is_rate_limited() {
    let mut t = defaults();
    t.tick_at(Some(Online), 900.0, 0, false);
    t.tick(Away, 0.0);
    assert_eq!(t.sent, []); // A send that failed did not make Away ours.
    t.tick(Online, 900.0);
    t.tick_at(Some(Online), 910.0, 10_000, true);
    assert_eq!(t.sent.len(), 1);
    assert_eq!(PRESENCE_RETRY_MS, 15_000);
    t.tick_at(Some(Online), 914.0, 14_999, true);
    assert_eq!(t.sent.len(), 1);
    t.tick_at(Some(Online), 915.0, 15_000, true);
    assert_eq!(t.sent.len(), 2);
    t.tick_at(Some(Away), 0.0, 20_000, true);
    assert_eq!(t.sent.last(), Some(&ONLINE));
}

#[test]
fn invalid_readings_do_not_change_the_status() {
    let mut t = defaults();
    for idle in [f64::NAN, f64::INFINITY, -1.0] {
        t.tick(Online, idle);
    }
    assert_eq!(t.sent, []);
}

#[test]
fn a_reset_keeps_our_claim_from_leaking_to_another_server_or_account() {
    let mut t = defaults();
    t.tick(Online, 900.0);
    t.tick(Away, 901.0);
    t.idle.reset();
    t.tick(Away, 0.0);
    assert_eq!(t.sent, [AWAY]);
}

#[test]
fn activity_while_disconnected_is_made_good_on_the_next_connection() {
    let mut t = defaults();
    t.tick(Online, 900.0);
    t.tick(Away, 901.0);
    t.tick_at(Some(Away), 0.0, 0, false);
    t.tick(Away, 5.0);
    assert_eq!(t.sent, [AWAY, ONLINE]);
}

#[test]
fn talking_unmuted_in_voice_counts_as_activity() {
    let now = 1_000_000;
    // Speaking right now: never idle, whatever the mouse and keyboard say.
    assert_eq!(idle_seconds_with_voice(5000.0, true, None, now), 0.0);
    // Spoke 60 s ago with no input for 20 minutes: idle for 60 s.
    assert_eq!(
        idle_seconds_with_voice(1200.0, false, Some(now - 60_000), now),
        60.0
    );
    // Recent input still wins over older speech.
    assert_eq!(
        idle_seconds_with_voice(10.0, false, Some(now - 60_000), now),
        10.0
    );
    // Never spoke: the system's idle time as it is.
    assert_eq!(idle_seconds_with_voice(900.0, false, None, now), 900.0);
    // Readings that are no time pass through so that a tick still ignores them.
    for bad in [f64::NAN, -1.0] {
        let out = idle_seconds_with_voice(bad, true, Some(now), now);
        assert_eq!(out.to_bits(), bad.to_bits(), "{bad}");
    }
}

#[test]
fn speaking_keeps_a_user_at_the_desk_online_and_restores_one_gone_away() {
    let mut t = defaults();
    let idle =
        |system, speaking, spoke: Option<u64>| idle_seconds_with_voice(system, speaking, spoke, T0);
    t.tick(Online, idle(1200.0, true, None));
    t.tick(Online, idle(1800.0, false, Some(T0 - 600_000))); // 10 minutes since speech
    assert_eq!(t.sent, []);
    t.tick(Online, idle(1800.0, false, Some(T0 - 900_000))); // 15 minutes since speech
    t.tick(Away, idle(1805.0, false, Some(T0 - 905_000)));
    t.tick(Away, idle(1810.0, true, None));
    assert_eq!(t.sent, [AWAY, ONLINE]);
}

#[test]
fn the_start_and_the_end_of_each_burst_of_speech_are_stamped() {
    let mut voice = VoiceActivity::default();
    assert_eq!(voice.idle_seconds(900.0, T0), 900.0);
    voice.set(true, T0);
    assert_eq!(voice.idle_seconds(900.0, T0 + 50_000), 0.0);
    voice.set(true, T0 + 50_000);
    voice.set(false, T0 + 60_000);
    assert_eq!(voice.idle_seconds(900.0, T0 + 90_000), 30.0);
    voice.set(false, T0 + 90_000);
    assert_eq!(voice.idle_seconds(900.0, T0 + 90_000), 30.0);
    voice.reset();
    assert_eq!(voice.idle_seconds(900.0, T0 + 90_000), 900.0);
}
