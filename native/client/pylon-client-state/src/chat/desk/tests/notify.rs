use pylon_call_api::{Cue, NotificationRow, NotificationSettings, SoundState};
use pylon_chat_api::{NotificationSpec, NotificationTarget};

use super::super::*;
use super::support::id;
use NotifyEffect::{Close, Show};

fn dm_target() -> NotificationTarget {
    NotificationTarget {
        server: "pylon.example:443".to_owned(),
        channel_id: id(42),
        is_dm: true,
    }
}

fn popup(key: &str) -> NotificationSpec {
    NotificationSpec {
        key: key.to_owned(),
        title: "Alice".to_owned(),
        body: "hi".to_owned(),
        target: None,
        force: false,
    }
}

fn dm() -> NotificationSpec {
    NotificationSpec {
        target: Some(dm_target()),
        ..popup("dm:42")
    }
}

fn forced(key: &str) -> NotificationSpec {
    NotificationSpec {
        force: true,
        ..popup(key)
    }
}

/// A notifier with a window that does not have the focus, and everything it asked of the host.
struct Setup {
    notifier: Notifier,
    effects: Vec<NotifyEffect>,
}

impl Setup {
    fn new(replaces_in_place: bool) -> Self {
        Self {
            notifier: Notifier::new(replaces_in_place),
            effects: Vec::new(),
        }
    }

    fn show_as(&mut self, spec: NotificationSpec, supported: bool, focused: bool) -> ShowResult {
        let (result, effects) = self.notifier.show(spec, supported, focused);
        self.effects.extend(effects);
        result
    }

    fn show(&mut self, spec: NotificationSpec) -> ShowResult {
        self.show_as(spec, true, false)
    }

    fn close(&mut self, key: &str) {
        self.effects.extend(self.notifier.close(key));
    }

    fn close_all(&mut self) {
        self.effects.extend(self.notifier.close_all());
    }

    fn shown(&self) -> Vec<&NotificationSpec> {
        self.effects
            .iter()
            .filter_map(|e| match e {
                Show { spec, .. } => Some(spec),
                Close { .. } => None,
            })
            .collect()
    }

    /// How often the `nth` one shown (from 0) was closed.
    fn closed(&self, nth: u64) -> usize {
        self.effects
            .iter()
            .filter(|e| matches!(e, Close { serial, .. } if *serial == nth + 1))
            .count()
    }

    fn log(&self) -> Vec<String> {
        self.effects
            .iter()
            .map(|e| match e {
                Show { spec, .. } => spec.key.clone(),
                Close { key, .. } => format!("close {key}"),
            })
            .collect()
    }
}

#[test]
fn a_popup_is_shown_only_while_the_window_has_no_focus_unless_forced() {
    let mut t = Setup::new(false);
    assert_eq!(t.show_as(popup("dm:42"), true, true), ShowResult::Focused);
    assert!(t.shown().is_empty());
    assert_eq!(t.show_as(forced("test"), true, true), ShowResult::Shown);
    assert_eq!(t.shown().len(), 1);
    assert_eq!(t.show(popup("dm:42")), ShowResult::Shown);
    assert_eq!(t.shown().len(), 2);
}

#[test]
fn without_a_notification_service_nothing_is_made() {
    let mut t = Setup::new(false);
    assert_eq!(
        t.show_as(popup("dm:42"), false, false),
        ShowResult::Unsupported
    );
    assert!(t.effects.is_empty());
}

#[test]
fn a_request_is_checked_before_it_is_shown() {
    let mut t = Setup::new(false);
    let title = |title: String| NotificationSpec {
        title,
        ..popup("dm:42")
    };
    let invalid = [
        popup(""),
        popup(&"k".repeat(KEY_MAX + 1)),
        title(String::new()),
        title("A".repeat(NOTIFICATION_TITLE_MAX + 1)),
    ];
    for spec in invalid {
        assert_eq!(t.show(spec.clone()), ShowResult::Invalid, "{spec:?}");
    }
    assert!(t.effects.is_empty());

    // The limits themselves pass; a title counts an emoji as one character.
    let at_limit = NotificationSpec {
        title: "A".repeat(120),
        ..popup(&"k".repeat(100))
    };
    assert_eq!(t.show(at_limit), ShowResult::Shown);
    let emoji = NotificationSpec {
        title: "👍🏽".repeat(120),
        ..popup("emoji")
    };
    assert_eq!(t.show(emoji), ShowResult::Shown);
    let no_body = NotificationSpec {
        body: String::new(),
        ..popup("no-body")
    };
    assert_eq!(t.show(no_body), ShowResult::Shown);
    assert_eq!(t.shown().last().unwrap().body, "");
}

#[test]
fn the_body_is_trimmed_and_cut_to_300_characters() {
    let body = |body: &str| {
        let spec = NotificationSpec {
            body: body.to_owned(),
            ..popup("k")
        };
        check_notification(spec).unwrap().body
    };
    assert_eq!(body("  hello  "), "hello");
    assert_eq!(body(&"x".repeat(300)), "x".repeat(300));
    assert_eq!(body(&"x".repeat(400)).chars().count(), 300);
    assert_eq!(check_notification(popup("k")).unwrap().target, None);
    assert_eq!(check_notification(dm()).unwrap().target, Some(dm_target()));
}

#[test]
fn a_request_carries_only_words_a_key_a_target_and_whether_it_is_forced() {
    for replaces in [false, true] {
        let mut t = Setup::new(replaces);
        t.show(dm());
        t.show(forced("test"));
        for spec in t.shown() {
            // Taken apart whole: there is no field that could ask to break through.
            let NotificationSpec {
                key: _,
                title,
                body,
                target: _,
                force: _,
            } = spec.clone();
            assert_eq!((title.as_str(), body.as_str()), ("Alice", "hi"));
        }
    }
}

#[test]
fn without_replacing_in_place_a_same_key_popup_closes_the_old_one() {
    let mut t = Setup::new(false);
    t.show(popup("dm:42"));
    t.show(NotificationSpec {
        body: "second".to_owned(),
        ..popup("dm:42")
    });
    assert_eq!((t.closed(0), t.closed(1)), (1, 0));
    assert_eq!(t.log(), ["dm:42", "close dm:42", "dm:42"]);
    // The old one is forgotten: closing the key closes only the new one.
    t.close("dm:42");
    assert_eq!((t.closed(0), t.closed(1)), (1, 1));
}

#[test]
fn replacing_in_place_the_old_one_is_not_closed() {
    let mut t = Setup::new(true);
    t.show(popup("dm:42"));
    t.show(popup("dm:42"));
    assert_eq!(t.closed(0), 0);
    // A late word about the replaced one leaves the new one known.
    t.notifier.gone(1);
    t.close("dm:42");
    assert_eq!(t.closed(1), 1);
}

#[test]
fn a_click_opens_the_target_and_forgets_the_popup() {
    let mut t = Setup::new(false);
    t.show(dm());
    t.show(popup("server:connection"));
    let first = t.notifier.current("dm:42").unwrap();
    let second = t.notifier.current("server:connection").unwrap();
    assert_eq!(t.notifier.clicked(first), Some(dm_target()));
    assert_eq!(t.notifier.clicked(second), None);
    t.close("dm:42");
    t.close("server:connection");
    assert_eq!((t.closed(0), t.closed(1)), (0, 0));
}

#[test]
fn a_popup_the_desktop_closed_or_failed_to_show_is_forgotten() {
    let mut t = Setup::new(false);
    t.show(popup("a"));
    t.show(popup("b"));
    t.notifier.gone(1);
    t.notifier.gone(2);
    t.close("a");
    t.close("b");
    assert_eq!((t.closed(0), t.closed(1)), (0, 0));
}

#[test]
fn our_own_close_forgets_the_popup_at_once() {
    let mut t = Setup::new(false);
    t.show(popup("dm:42"));
    t.close("dm:42");
    assert_eq!(t.closed(0), 1);
    // A second close does nothing, and a new popup on the key does not close the old one again.
    t.close("dm:42");
    assert_eq!(t.closed(0), 1);
    t.show(popup("dm:42"));
    assert_eq!(t.closed(0), 1);
    t.close_all();
    assert_eq!(t.closed(1), 1);
    t.close_all();
    assert_eq!(t.closed(1), 1);
}

#[test]
fn at_most_50_are_remembered_and_the_oldest_is_forgotten_without_being_closed() {
    let mut t = Setup::new(false);
    for i in 0..=LIVE_MAX {
        t.show(popup(&format!("k{i}")));
    }
    assert_eq!(t.closed(0), 0);
    t.close("k0");
    assert_eq!(t.closed(0), 0);
    t.close("k1");
    assert_eq!(t.closed(1), 1);
    t.close_all();
    assert!((2..51).all(|nth| t.closed(nth) == 1));
}

#[test]
fn a_replaced_key_counts_as_the_newest() {
    let mut t = Setup::new(true);
    for i in 0..50 {
        t.show(popup(&format!("k{i}")));
    }
    t.show(popup("k0"));
    t.show(popup("k50"));
    // k1 was the oldest by then, so it went; k0's replacement is still known.
    t.close("k1");
    assert_eq!(t.closed(1), 0);
    t.close("k0");
    assert_eq!(t.closed(50), 1);
}

#[test]
fn a_click_on_a_popup_no_longer_known_only_brings_the_window_forward() {
    let mut t = Setup::new(true);
    assert_eq!(t.notifier.clicked(77), None);
    assert!(t.effects.is_empty());
}

#[test]
fn what_was_asked_of_the_host_tells_every_popup_in_order() {
    let mut t = Setup::new(true);
    assert_eq!(t.show_as(dm(), true, true), ShowResult::Focused);
    assert_eq!(t.show_as(dm(), true, false), ShowResult::Shown);
    assert_eq!(t.show_as(forced("test"), true, false), ShowResult::Shown);
    let bad = NotificationSpec {
        title: String::new(),
        ..popup("bad")
    };
    assert_eq!(t.show(bad), ShowResult::Invalid);
    let call = NotificationSpec {
        body: String::new(),
        ..popup("call:5")
    };
    assert_eq!(t.show(call.clone()), ShowResult::Shown);
    assert_eq!(t.shown(), [&dm(), &forced("test"), &call]);
}

#[test]
fn a_close_is_asked_only_for_a_popup_still_up() {
    let mut t = Setup::new(true);
    t.close("dm:42");
    assert!(t.effects.is_empty(), "nothing shown, nothing closed");
    t.show(dm());
    t.show(popup("call:5"));
    t.show(popup("roles"));
    t.close("dm:42");
    t.close("dm:42");
    t.close("mention:42");
    t.close_all();
    t.show(popup("dm:42"));
    assert_eq!(
        t.log(),
        [
            "dm:42",
            "call:5",
            "roles",
            "close dm:42",
            "close call:5",
            "close roles",
            "dm:42"
        ]
    );
}

#[test]
fn nothing_is_kept_of_a_popup_that_is_gone() {
    let mut t = Setup::new(false);
    t.show(popup("a"));
    t.close("a");
    assert_eq!(t.notifier.current("a"), None);
    assert!(t.notifier.close_all().is_empty());
}

#[test]
fn the_decision_table() {
    use GateDecision::*;
    use SoundState::{Off, On, Pinned};
    let decide = os_notify_decision;
    assert_eq!(decide(true, true, true, On, false, false), Ok);
    assert_eq!(decide(true, true, true, Pinned, true, false), Ok);
    assert_eq!(decide(true, true, true, On, true, false), Deafened);
    assert_eq!(decide(true, true, true, Pinned, false, true), Dnd);
    assert_eq!(decide(true, true, true, Off, false, false), RowOff);
}

#[test]
fn the_gate_checks_in_order_service_switch_row_toggle_row_state_dnd_deafen() {
    use GateDecision::*;
    let off = SoundState::Off;
    assert_eq!(
        os_notify_decision(false, false, false, off, true, true),
        Unsupported
    );
    assert_eq!(
        os_notify_decision(true, false, false, off, true, true),
        MasterOff
    );
    assert_eq!(
        os_notify_decision(true, true, false, off, true, true),
        RowOsOff
    );
    assert_eq!(
        os_notify_decision(true, true, true, off, true, true),
        RowOff
    );
    let on = SoundState::On;
    assert_eq!(os_notify_decision(true, true, true, on, true, true), Dnd);
    assert_eq!(
        os_notify_decision(true, true, true, on, true, false),
        Deafened
    );
}

fn raised(
    row: NotificationRow,
    settings: &NotificationSettings,
    change: impl FnOnce(&mut GateContext<'_>),
) -> (GateDecision, Vec<String>) {
    let mut desktop = Desktop::new(true);
    let mut at = GateContext {
        supported: true,
        focused: false,
        dnd: false,
        deafened: false,
        server: "host",
        settings,
    };
    change(&mut at);
    let popup = Popup {
        row,
        key: "dm:1".to_owned(),
        title: "Alice".to_owned(),
        body: String::new(),
        target: Some(PopupTarget {
            channel: id(1),
            is_dm: true,
        }),
    };
    let (decision, effects) = desktop.raise(popup, &at);
    let effects = effects
        .into_iter()
        .map(|e| match e {
            DesktopEffect::Notify(Show { spec, .. }) => {
                format!("show {}", spec.target.unwrap().server)
            }
            DesktopEffect::Notify(Close { .. }) => "close".to_owned(),
            DesktopEffect::Attention(effect) => format!("{effect:?}"),
        })
        .collect();
    (decision, effects)
}

const DM: NotificationRow = NotificationRow::DirectMessage;

#[test]
fn an_event_the_gate_allows_flashes_and_shows_with_the_server_in_its_target() {
    let settings = NotificationSettings::default();
    let (decision, effects) = raised(DM, &settings, |_| {});
    assert_eq!(decision, GateDecision::Ok);
    assert_eq!(effects, ["Flash(true)", "show host"]);
    let (decision, effects) = raised(DM, &settings, |at| at.focused = true);
    assert_eq!(decision, GateDecision::Ok);
    assert!(effects.is_empty());
}

#[test]
fn only_a_dm_a_mention_a_poke_or_a_call_flashes() {
    let mut settings = NotificationSettings::default();
    let rows = [
        (DM, true),
        (NotificationRow::Mention, true),
        (NotificationRow::Sound(Cue::Poked), true),
        (NotificationRow::Sound(Cue::IncomingCall), true),
        (NotificationRow::Sound(Cue::ConnectionLost), false),
        (NotificationRow::Sound(Cue::SomeoneJoined), false),
        (NotificationRow::Sound(Cue::StreamStarted), false),
    ];
    for (row, flashes) in rows {
        settings.os_rows.insert(row, true);
        let (_, effects) = raised(row, &settings, |_| {});
        assert_eq!(
            effects.contains(&"Flash(true)".to_owned()),
            flashes,
            "{row:?}"
        );
    }
}

#[test]
fn the_flash_does_not_need_the_popups_but_has_its_own_setting() {
    let mut settings = NotificationSettings {
        os_enabled: false,
        ..NotificationSettings::default()
    };
    let (decision, effects) = raised(DM, &settings, |_| {});
    assert_eq!(decision, GateDecision::MasterOff);
    assert_eq!(effects, ["Flash(true)"]);
    let (_, effects) = raised(DM, &settings, |at| at.supported = false);
    assert_eq!(effects, ["Flash(true)"]);
    settings.taskbar_flash = false;
    assert!(raised(DM, &settings, |_| {}).1.is_empty());
}

#[test]
fn dnd_deafen_and_an_off_row_hold_the_flash_back_and_pinned_passes_deafen() {
    let mut settings = NotificationSettings::default();
    assert!(raised(DM, &settings, |at| at.dnd = true).1.is_empty());
    assert!(raised(DM, &settings, |at| at.deafened = true).1.is_empty());
    settings.sounds.insert(DM, SoundState::Pinned);
    let (decision, effects) = raised(DM, &settings, |at| at.deafened = true);
    assert_eq!(decision, GateDecision::Ok);
    assert_eq!(effects, ["Flash(true)", "show host"]);
    settings.sounds.insert(DM, SoundState::Off);
    let (decision, effects) = raised(DM, &settings, |_| {});
    assert_eq!(decision, GateDecision::RowOff);
    assert!(effects.is_empty());
}

#[test]
fn a_row_without_a_desktop_toggle_or_with_it_off_shows_nothing() {
    let settings = NotificationSettings::default();
    for row in [Cue::SomeoneJoined, Cue::MicMuted] {
        let (decision, effects) = raised(NotificationRow::Sound(row), &settings, |_| {});
        assert_eq!(decision, GateDecision::RowOsOff, "{row:?}");
        assert!(effects.is_empty());
    }
}

#[test]
fn closing_a_key_takes_its_popup_and_its_flash() {
    let settings = NotificationSettings::default();
    let mut desktop = Desktop::new(true);
    let at = GateContext {
        supported: true,
        focused: false,
        dnd: false,
        deafened: false,
        server: "host",
        settings: &settings,
    };
    let popup = call_popup(&id(1), &id(2), None, &Default::default());
    desktop.raise(popup, &at);
    let effects = desktop.close(&call_popup_key(&id(1)));
    assert!(matches!(
        effects[..],
        [
            DesktopEffect::Notify(Close { .. }),
            DesktopEffect::Attention(AttentionEffect::Flash(false))
        ]
    ));
    assert!(desktop.close("call:1").is_empty());
}

#[test]
fn the_settings_test_skips_the_rows_and_the_focus_but_not_the_switch_or_dnd() {
    let mut settings = NotificationSettings::default();
    let mut desktop = Desktop::new(true);
    let run = |desktop: &mut Desktop, settings: &NotificationSettings, dnd, supported| {
        let at = GateContext {
            supported,
            focused: true,
            dnd,
            deafened: true,
            server: "host",
            settings,
        };
        desktop.send_test(&at)
    };
    let (note, effects) = run(&mut desktop, &settings, false, true);
    assert_eq!(
        note,
        "Sent. If nothing appeared, your system's Do Not Disturb or Focus is holding it back."
    );
    let [DesktopEffect::Notify(Show { spec, .. })] = &effects[..] else {
        panic!("{effects:?}");
    };
    assert_eq!(
        (
            spec.key.as_str(),
            spec.title.as_str(),
            spec.body.as_str(),
            spec.force
        ),
        ("test", "Pylon", "This is a test notification.", true)
    );
    let (note, effects) = run(&mut desktop, &settings, true, true);
    assert_eq!(note, "Not sent: your Pylon status is Do Not Disturb.");
    assert!(effects.is_empty());
    assert_eq!(
        run(&mut desktop, &settings, false, false).0,
        "Not available: no notification service was found on this system."
    );
    settings.os_enabled = false;
    assert_eq!(
        run(&mut desktop, &settings, false, true).0,
        "The test notification could not be sent."
    );
    assert_eq!(TEST_NOTE_MS, 8_000);
}
