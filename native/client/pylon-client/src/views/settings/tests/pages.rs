// The General, Account, Appearance and Notifications pages and the tabs' shortcuts, clicked and
// typed in as in the window.

use std::time::Duration;

use gpui::{Bounds, Entity, Modifiers, Pixels, Point, VisualTestContext, point};
use pylon_call_api::{
    AccountState, AppShortcutSettings, AppearanceSettings, ClockFormat, EventLink, GeneralSettings,
    MessageDisplay, MotionSettings, NotificationRow, NotificationSettings, SidebarSide, SoundPack,
    SoundState, ThemeId, UiFont,
};
use pylon_chat_api::RequestError;
use pylon_client_state::{DeskAction, chat::layout::AppShortcut, servers::PasswordChange};

use super::{super::notification_rows::SECTIONS, *};

/// In the least window, beside a sidebar as narrow, as usual and as wide as this.
#[gpui::test]
fn no_control_leaves_its_card_in_the_least_window(cx: &mut TestAppContext) {
    use crate::views::test_window::{connected, open_sized};
    for sidebar in [204.0, 240.0, 320.0] {
        let mut model = connected();
        let mut settings = (*model.core.settings).clone();
        settings.interface.sidebar_width = sidebar;
        let _ = model.event(ClientEvent::Settings(Arc::new(settings)), Instant::now());
        let mut w = open_sized(model, 800.0, 500.0, cx);
        for (tab, control) in [
            (SettingsTab::Keys, "settings-input-mode"),
            (SettingsTab::Keys, "shortcut-record-close"),
            (SettingsTab::Audio, "settings-output-volume"),
        ] {
            w.act(Action::OpenSettings(tab));
            let page = w.bounds("main-canvas-card").expect("the page");
            let inside = page.right() - px(pylon_ui::theme::SPACE_5 + pylon_ui::theme::SPACE_4);
            let control_at = w.bounds(control).expect(control);
            assert!(control_at.right() <= inside, "{control} beside {sidebar}");
        }
    }
}

struct Shown<'a> {
    host: Entity<TestSettingsHost>,
    cx: &'a mut VisualTestContext,
}

/// The page of `tab`, connected, in a window tall enough for all of it.
fn show(tab: SettingsTab, cx: &mut TestAppContext) -> Shown<'_> {
    cx.update(|cx| pylon_ui::init(cx).unwrap());
    let (host, _, cx) = open_settings(false, cx);
    host.update(cx, |host, cx| {
        let mut settings = NativeSettings::default();
        settings.interface.user = "chris".into();
        host.push_event(ClientEvent::Settings(Arc::new(settings)), cx);
        host.push_event(
            ClientEvent::Account(AccountState::Online {
                me: 1.into(),
                server: "test.local".into(),
                link: EventLink::Connected,
            }),
            cx,
        );
        host.push_chat(ChatEvent::SessionOpened { me: 1.into() }, cx);
        host.push_host(HostChange::Notifications(true), cx);
        host.act(Action::OpenSettings(tab), cx);
        host.actions.clear();
    });
    cx.simulate_resize(size(px(900.0), px(4000.0)));
    // Leaving a field is told only in the active window.
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    Shown { host, cx }
}

impl Shown<'_> {
    fn bounds(&mut self, name: &str) -> Option<Bounds<Pixels>> {
        self.cx.debug_bounds(name.to_owned().leak())
    }

    fn has(&mut self, name: &str) -> bool {
        self.bounds(name).is_some()
    }

    fn click(&mut self, name: &str) {
        let at = self.bounds(name);
        let at = at.unwrap_or_else(|| panic!("{name} is not drawn")).center();
        self.click_at(at);
    }

    fn click_at(&mut self, at: Point<Pixels>) {
        self.cx.simulate_click(at, Modifiers::default());
        self.cx.run_until_parked();
    }

    fn keys(&mut self, keys: &str) {
        self.cx.simulate_keystrokes(keys);
        self.cx.run_until_parked();
    }

    fn write(&mut self, text: &str) {
        self.cx.simulate_input(text);
        self.cx.run_until_parked();
    }

    fn act(&mut self, action: Action) {
        self.host.update(self.cx, |host, cx| host.act(action, cx));
        self.cx.run_until_parked();
    }

    fn settings(&self) -> NativeSettings {
        self.host
            .read_with(&*self.cx, |host, _| (*host.model.core.settings).clone())
    }

    fn notifications(&self) -> NotificationSettings {
        self.settings().notifications
    }

    /// What was sent since the last time.
    fn sent(&mut self) -> Vec<Action> {
        self.host
            .update(self.cx, |host, _| std::mem::take(&mut host.actions))
    }
}

#[gpui::test]
fn each_switch_of_the_general_page_changes_its_own_setting(cx: &mut TestAppContext) {
    let mut p = show(SettingsTab::General, cx);
    type Read = fn(&GeneralSettings) -> bool;
    let switches: [(&str, Read); 3] = [
        ("settings-auto-idle", |general| general.auto_idle_enabled),
        ("settings-retain-bounds", |general| {
            general.retain_window_bounds
        }),
        ("settings-system-awake", |general| general.keep_system_awake),
    ];
    for (name, read) in switches {
        let before = p.settings().general;
        p.click(name);
        let after = p.settings().general;
        assert_eq!(read(&after), !read(&before), "{name}");
        for (other, read) in switches.iter().filter(|(other, _)| *other != name) {
            assert_eq!(read(&after), read(&before), "{name} left {other} alone");
        }
        assert!(matches!(&p.sent()[..], [Action::SetGeneral(_)]), "{name}");
    }
}

#[gpui::test]
fn the_idle_minutes_are_saved_by_enter_and_by_leaving_and_refused_out_of_bounds(
    cx: &mut TestAppContext,
) {
    let mut p = show(SettingsTab::General, cx);
    p.click("settings-idle-minutes");
    p.keys("ctrl-a");
    p.write("30");
    p.keys("enter");
    assert_eq!(p.settings().general.auto_idle_minutes, 30);

    for refused in ["0", "1441", "2.5", "soon"] {
        p.keys("ctrl-a");
        p.write(refused);
        p.keys("enter");
        assert!(p.has("settings-idle-refused"), "{refused}");
        assert_eq!(p.settings().general.auto_idle_minutes, 30, "{refused}");
    }
    p.keys("ctrl-a");
    p.write("1440");
    assert!(
        !p.has("settings-idle-refused"),
        "it goes with the next letter"
    );
    // The keyboard goes elsewhere.
    p.cx.update(|window, cx| window.blur(cx));
    p.cx.run_until_parked();
    assert_eq!(p.settings().general.auto_idle_minutes, 1440);

    // With the switch off there is nothing to write into.
    p.click("settings-auto-idle");
    p.click("settings-idle-minutes");
    p.write("7");
    p.keys("enter");
    assert_eq!(p.settings().general.auto_idle_minutes, 1440);
}

#[gpui::test]
fn the_password_page_says_what_is_wrong_and_empties_its_fields_when_done(cx: &mut TestAppContext) {
    let mut p = show(SettingsTab::Account, cx);
    let fill = |p: &mut Shown<'_>, words: [&str; 3]| {
        let fields = [
            "settings-password-current",
            "settings-password-new",
            "settings-password-confirm",
        ];
        for (field, word) in fields.into_iter().zip(words) {
            p.click(field);
            p.keys("ctrl-a backspace");
            p.write(word);
        }
        p.click("settings-password-change");
    };
    let how = |p: &Shown<'_>| {
        p.host
            .read_with(&*p.cx, |host, _| host.model.chat.password_change.clone())
    };
    assert!(!p.has("settings-password-error"));
    for (words, why) in [
        (["", "", ""], "Enter your current password and a new one."),
        (
            ["old secret", "short", "short"],
            "The new password must be at least 8 characters.",
        ),
        (
            ["old secret", "new secret", "new sekret"],
            "The new passwords do not match.",
        ),
    ] {
        fill(&mut p, words);
        assert_eq!(how(&p), PasswordChange::Failed(why.into()));
        assert!(p.has("settings-password-error"));
    }
    assert!(p.host.read_with(&*p.cx, |host, _| host.chat.is_empty()));

    let answer = |p: &mut Shown<'_>, result: Result<(), RequestError>| {
        p.host.update(p.cx, |host, cx| {
            let Some(ChatCommand::ChangePassword {
                req_id,
                current_password,
                new_password,
            }) = host.chat.pop()
            else {
                panic!("no change was asked for");
            };
            assert_eq!(current_password.expose(), "old secret");
            assert_eq!(new_password.expose(), "new secret");
            host.push_chat(ChatEvent::PasswordChanged { req_id, result }, cx);
        });
        p.cx.run_until_parked();
    };
    fill(&mut p, ["old secret", "new secret", "new secret"]);
    assert_eq!(how(&p), PasswordChange::Sending);
    assert!(!p.has("settings-password-error"));
    // The button is asleep while the server is asked.
    p.click("settings-password-change");
    assert_eq!(p.host.read_with(&*p.cx, |host, _| host.chat.len()), 1);
    answer(
        &mut p,
        Err(RequestError::Refused {
            status: 403,
            code: "invalid_password".into(),
            message: "no".into(),
        }),
    );
    assert_eq!(
        how(&p),
        PasswordChange::Failed("Your current password is incorrect.".into())
    );
    assert!(p.has("settings-password-error"));

    // What was typed is still there for another try.
    p.click("settings-password-change");
    answer(&mut p, Ok(()));
    assert!(p.has("settings-password-done") && !p.has("settings-password-error"));
    p.click("settings-password-change");
    assert_eq!(
        how(&p),
        PasswordChange::Failed("Enter your current password and a new one.".into()),
        "the fields are empty"
    );
}

#[gpui::test]
fn a_half_typed_password_is_forgotten_when_the_page_is_left(cx: &mut TestAppContext) {
    let mut p = show(SettingsTab::Account, cx);
    p.click("settings-password-current");
    p.write("old secret");
    p.keys("enter");
    assert!(p.has("settings-password-error"));
    p.act(Action::SelectSettingsTab(SettingsTab::General));
    p.act(Action::SelectSettingsTab(SettingsTab::Account));
    assert!(!p.has("settings-password-error"), "the page begins anew");
    p.click("settings-password-new");
    p.write("new secret");
    p.click("settings-password-confirm");
    p.write("new secret");
    p.keys("enter");
    let how = p
        .host
        .read_with(&*p.cx, |host, _| host.model.chat.password_change.clone());
    assert_eq!(
        how,
        PasswordChange::Failed("Enter your current password and a new one.".into())
    );
}

#[gpui::test]
fn the_message_display_and_the_panels_side_are_each_chosen_alone(cx: &mut TestAppContext) {
    let mut p = show(SettingsTab::Appearance, cx);
    assert!(p.has("settings-messages-cozy-chosen"));
    p.click("settings-messages-compact");
    assert_eq!(p.settings().chat.message_display, MessageDisplay::Compact);
    assert_eq!(p.settings().chat.sidebar_side, SidebarSide::Left);
    assert!(p.has("settings-messages-compact-chosen"));
    assert!(!p.has("settings-messages-cozy-chosen"));

    // "Right" is the second half of the choice.
    let choice = p.bounds("settings-panel-side").unwrap();
    p.click_at(point(choice.right() - px(20.0), choice.center().y));
    assert_eq!(p.settings().chat.sidebar_side, SidebarSide::Right);
    assert_eq!(p.settings().chat.message_display, MessageDisplay::Compact);
    p.click_at(point(choice.left() + px(20.0), choice.center().y));
    assert_eq!(p.settings().chat.sidebar_side, SidebarSide::Left);
    assert!(
        p.sent()
            .iter()
            .all(|sent| matches!(sent, Action::SetChat(_)))
    );
}

#[gpui::test]
fn the_themes_unfold_and_a_click_on_one_chooses_it_and_nothing_else(cx: &mut TestAppContext) {
    const NAMES: [(&str, ThemeId); 10] = [
        ("settings-theme-studio", ThemeId::Studio),
        ("settings-theme-daylight", ThemeId::Daylight),
        ("settings-theme-midnight", ThemeId::Midnight),
        ("settings-theme-aurora", ThemeId::Aurora),
        ("settings-theme-mocha", ThemeId::Mocha),
        ("settings-theme-terra", ThemeId::Terra),
        ("settings-theme-frappe", ThemeId::Frappe),
        ("settings-theme-dracula", ThemeId::Dracula),
        ("settings-theme-rose-pine", ThemeId::RosePine),
        ("settings-theme-gruvbox", ThemeId::Gruvbox),
    ];
    let mut p = show(SettingsTab::Appearance, cx);
    assert!(NAMES.iter().all(|(name, _)| !p.has(name)));
    p.click("settings-themes");
    assert!(p.has("settings-theme-studio-chosen"));
    for (name, theme) in NAMES.into_iter().rev() {
        p.sent();
        p.click(name);
        let chosen = AppearanceSettings {
            theme,
            ..AppearanceSettings::default()
        };
        assert_eq!(p.settings().appearance, chosen);
        assert!(matches!(&p.sent()[..], [Action::SetAppearance(look)] if *look == chosen));
        for (other, _) in NAMES {
            assert_eq!(p.has(&format!("{other}-chosen")), other == name, "{other}");
        }
    }
    // Five beside each other, all as wide as the others.
    let all = NAMES.map(|(name, _)| p.bounds(name).unwrap());
    assert!(all[..5].iter().all(|at| at.top() == all[0].top()));
    assert!(all[5..].iter().all(|at| at.top() > all[0].bottom()));
    let narrowest = all.iter().map(|at| at.size.width).min().unwrap();
    let widest = all.iter().map(|at| at.size.width).max().unwrap();
    assert!(widest - narrowest < px(1.0));
    p.click("settings-themes");
    assert!(!p.has("settings-theme-studio"));
}

#[gpui::test]
fn each_switch_of_the_look_changes_its_own_setting(cx: &mut TestAppContext) {
    type Flip = fn(&mut AppearanceSettings) -> &mut bool;
    let switches: [(&str, Flip); 5] = [
        ("settings-see-through", |look| &mut look.transparent),
        ("settings-gradients", |look| &mut look.gradients),
        ("settings-shadows", |look| &mut look.shadows),
        ("settings-group-tags", |look| &mut look.group_tags),
        ("settings-group-icons", |look| &mut look.group_icons),
    ];
    let mut p = show(SettingsTab::Appearance, cx);
    for (name, of) in switches {
        for _ in 0..2 {
            let mut expected = p.settings().appearance;
            *of(&mut expected) ^= true;
            p.sent();
            p.click(name);
            assert_eq!(p.settings().appearance, expected, "{name}");
            assert!(
                matches!(&p.sent()[..], [Action::SetAppearance(_)]),
                "{name}"
            );
        }
    }
    let choice = p.bounds("settings-font").unwrap();
    p.click_at(point(choice.right() - px(20.0), choice.center().y));
    assert_eq!(p.settings().appearance.font, UiFont::System);
    p.click_at(point(choice.left() + px(20.0), choice.center().y));
    assert_eq!(p.settings().appearance, AppearanceSettings::default());
}

#[gpui::test]
fn the_opacity_can_be_set_while_the_window_is_see_through(cx: &mut TestAppContext) {
    let mut p = show(SettingsTab::Appearance, cx);
    assert!(!p.has("settings-opacity"));
    p.click("settings-see-through");
    let slider = p.bounds("settings-opacity").unwrap();
    // The number stands at its right.
    p.click_at(point(slider.left() + px(2.0), slider.center().y));
    let low = p.settings().appearance.opacity;
    assert!((10..15).contains(&low), "{low}");
    p.keys("home");
    assert_eq!(p.settings().appearance.opacity, 10);
    p.click("settings-see-through");
    assert!(!p.has("settings-opacity"));
    assert_eq!(p.settings().appearance.opacity, 10);
}

#[gpui::test]
fn the_kinds_of_motion_are_shown_while_motion_is_on_and_each_switches_its_own(
    cx: &mut TestAppContext,
) {
    const KINDS: [&str; 8] = [
        "settings-motion-views",
        "settings-motion-join",
        "settings-motion-channels",
        "settings-motion-messages",
        "settings-motion-overlays",
        "settings-motion-stream",
        "settings-motion-tabs",
        "settings-motion-call-bar",
    ];
    let off = |motion: MotionSettings| {
        let kinds = [
            motion.switch_views,
            motion.user_join,
            motion.channel_list,
            motion.new_messages,
            motion.overlays,
            motion.stream_focus,
            motion.tabs,
            motion.call_bar,
        ];
        (0..8).filter(|&at| !kinds[at]).collect::<Vec<_>>()
    };
    let mut p = show(SettingsTab::Appearance, cx);
    let mut above = p.bounds("settings-motion").unwrap().top();
    for name in KINDS {
        let top = p.bounds(name).expect(name).top();
        assert!(top > above, "{name} is not under the one before it");
        above = top;
    }
    for (at, name) in KINDS.into_iter().enumerate() {
        p.host.update(p.cx, |host, cx| {
            let same = Action::SetMotion(MotionSettings::default());
            host.act(same, cx);
        });
        p.sent();
        p.cx.run_until_parked();
        p.click(name);
        assert!(
            matches!(&p.sent()[..], [Action::SetMotion(motion)]
            if motion.enabled && off(*motion) == [at]),
            "{name}"
        );
        assert_eq!(off(p.settings().motion), [at]);
    }

    // Without any motion there is nothing to choose, and what was chosen is kept.
    p.click("settings-motion");
    assert!(!p.settings().motion.enabled);
    assert!(KINDS.iter().all(|name| !p.has(name)));
    p.click("settings-motion");
    assert!(KINDS.iter().all(|name| p.has(name)));
    assert_eq!(off(p.settings().motion), [7]);
}

#[gpui::test]
fn the_time_format_shows_the_stored_form_and_each_part_sends_its_own_which_times_follow(
    cx: &mut TestAppContext,
) {
    let mut p = show(SettingsTab::Appearance, cx);
    p.host.update(p.cx, |host, cx| {
        host.push_host(HostChange::TwelveHour(true), cx);
    });
    p.sent();
    // 2023-11-14 22:13:20 UTC
    let written = |p: &Shown<'_>| {
        p.host
            .read_with(&*p.cx, |host, _| host.model.clock_text(1_700_000_000_000))
    };
    assert_eq!(p.settings().chat.clock, ClockFormat::Auto);
    let by_system = written(&p);
    let choice = p.bounds("settings-clock").unwrap();
    let part = |at: f32| {
        let width = choice.size.width;
        point(choice.left() + width * at, choice.center().y)
    };
    for (at, form, twelve) in [
        (0.9, ClockFormat::H24, false),
        (0.5, ClockFormat::H12, true),
        (0.1, ClockFormat::Auto, true),
    ] {
        p.click_at(part(at));
        assert!(
            matches!(&p.sent()[..], [Action::SetChat(chat)] if chat.clock == form),
            "{form:?}"
        );
        assert_eq!(p.settings().chat.clock, form);
        assert_eq!(written(&p) == by_system, twelve, "{form:?}");
    }
    // An arrow goes on from the part that is shown as chosen.
    for (stored, next) in [
        (ClockFormat::H12, ClockFormat::H24),
        (ClockFormat::H24, ClockFormat::Auto),
        (ClockFormat::Auto, ClockFormat::H12),
    ] {
        p.host.update(p.cx, |host, cx| {
            let mut settings = NativeSettings::default();
            settings.chat.clock = stored;
            host.push_event(ClientEvent::Settings(Arc::new(settings)), cx);
        });
        p.cx.run_until_parked();
        p.keys("right");
        assert_eq!(p.settings().chat.clock, next, "after {stored:?}");
    }
    assert_eq!(p.settings().chat.message_display, MessageDisplay::Cozy);
    assert_eq!(p.settings().chat.sidebar_side, SidebarSide::Left);
}

#[gpui::test]
fn nothing_on_the_audio_page_changes_or_plays_the_clients_sounds(cx: &mut TestAppContext) {
    let mut p = show(SettingsTab::Notifications, cx);
    let page = p.bounds("settings-page-notifications").unwrap();
    // Presses all over the right part of the page, where the controls are, until it is enough.
    let press_all_over = |p: &mut Shown<'_>, enough: &dyn Fn(&[Action]) -> bool| {
        let mut sent = p.sent();
        sent.clear();
        for down in (6..640).step_by(20) {
            for left in (20..360).step_by(26) {
                let (down, left) = (px(down as f32), px(left as f32));
                p.click_at(point(page.right() - left, page.top() + down));
                sent.extend(p.sent());
                if enough(&sent) {
                    return sent;
                }
            }
        }
        sent
    };
    let volume = |sent: &[Action]| sent.iter().any(|a| matches!(a, Action::SetSounds(_)));
    let preview = |sent: &[Action]| sent.iter().any(|a| matches!(a, Action::PreviewCue(_)));
    let sent = press_all_over(&mut p, &|sent| volume(sent) && preview(sent));
    assert!(
        volume(&sent) && preview(&sent),
        "they are found where they are"
    );

    p.act(Action::SelectSettingsTab(SettingsTab::Audio));
    let sent = press_all_over(&mut p, &|_| false);
    let calls =
        |sent: &Action| matches!(sent, Action::SetAudio(audio) if audio.master_volume < 0.9);
    assert!(sent.iter().any(calls), "the volume of the calls is there");
    assert!(sent.iter().any(|a| matches!(a, Action::ToggleMicTest)));
    assert!(!volume(&sent) && !preview(&sent), "{sent:?}");
}

#[gpui::test]
fn the_volume_of_the_sounds_moves_while_every_row_is_off(cx: &mut TestAppContext) {
    let mut p = show(SettingsTab::Notifications, cx);
    p.host.update(p.cx, |host, cx| {
        let old = r#"{ "sounds": { "on": false, "volume": 0.5 } }"#;
        let settings: NativeSettings = serde_json::from_str(old).unwrap();
        host.push_event(ClientEvent::Settings(Arc::new(settings)), cx);
    });
    p.cx.run_until_parked();
    let slider = p.bounds("settings-notification-volume").unwrap();
    p.click_at(point(slider.left() + px(1.0), slider.center().y));
    let volume = p.settings().sounds.volume;
    assert!(volume < 0.02, "{volume}");
}

#[gpui::test]
fn the_switches_above_the_events_change_their_own_settings(cx: &mut TestAppContext) {
    let mut p = show(SettingsTab::Notifications, cx);
    p.click("settings-soundpack");
    p.keys("down enter");
    assert_eq!(p.notifications().soundpack, SoundPack::TeamSpeakTts);
    let slider = p.bounds("settings-notification-volume").unwrap();
    // At the left end of the track.
    p.click_at(point(slider.left() + px(1.0), slider.center().y));
    let volume = p.settings().sounds.volume;
    assert!(volume < 0.02, "{volume}");

    p.click("settings-unread-badge");
    assert!(!p.notifications().unread_badge && p.notifications().taskbar_flash);
    p.click("settings-taskbar-flash");
    assert!(!p.notifications().taskbar_flash);
    assert!(p.notifications().os_enabled);
    p.click("settings-os-enabled");
    assert!(!p.notifications().os_enabled);
}

#[gpui::test]
fn a_test_notification_is_sent_and_what_came_of_it_is_said_for_a_while(cx: &mut TestAppContext) {
    let mut p = show(SettingsTab::Notifications, cx);
    assert!(!p.has("settings-test-note"));
    p.click("settings-send-test");
    assert!(matches!(
        &p.sent()[..],
        [Action::Desk(DeskAction::SendTest)]
    ));
    assert!(p.has("settings-test-note"));
    p.host.update(p.cx, |host, cx| {
        let outcome = host
            .model
            .tick(host.now + Duration::from_secs(9), 1_700_000_009_000);
        cx.emit(ModelChanged(outcome.changed));
    });
    p.cx.run_until_parked();
    assert!(!p.has("settings-test-note"));

    // Switched off, or on a desktop that shows none, there is nothing to try.
    p.click("settings-os-enabled");
    p.sent();
    p.click("settings-send-test");
    assert!(p.sent().is_empty());
    p.click("settings-os-enabled");
    p.sent();
    p.host.update(p.cx, |host, cx| {
        host.push_host(HostChange::Notifications(false), cx);
    });
    p.cx.run_until_parked();
    p.click("settings-send-test");
    p.click("settings-os-enabled");
    p.click("desktop-poked");
    assert!(p.sent().is_empty());
}

#[gpui::test]
fn a_row_has_three_sound_states_and_its_own_banner_and_desktop_switch(cx: &mut TestAppContext) {
    let mut p = show(SettingsTab::Notifications, cx);
    let lost = NotificationRow::Sound(Cue::ConnectionLost);
    for (name, state) in [
        ("sound-connectionlost-off", SoundState::Off),
        ("sound-connectionlost-pin", SoundState::Pinned),
        ("sound-connectionlost-on", SoundState::On),
    ] {
        p.click(name);
        assert_eq!(p.notifications().sound_state(lost), state);
        assert_eq!(p.notifications().sounds.len(), 1, "no other row is touched");
    }
    // Off by default, and only some rows have one.
    p.click("desktop-connectionlost");
    assert_eq!(p.notifications().os_row(lost), Some(true));
    assert!(!p.has("banner-connectionlost"));
    let error = NotificationRow::Sound(Cue::Error);
    p.click("banner-error");
    assert_eq!(p.notifications().banner(error), Some(false));
    p.click("banner-error");
    assert_eq!(p.notifications().banner(error), Some(true));
    assert!(!p.has("desktop-error"));

    // A mention has no sound of its own to play.
    assert!(!p.has("preview-mention") && p.has("sound-mention-off"));
    p.sent();
    p.click("preview-error");
    assert!(matches!(&p.sent()[..], [Action::PreviewCue(Cue::Error)]));

    // While desktop notifications are off a row's own switch is asleep.
    p.click("settings-os-enabled");
    p.sent();
    p.click("desktop-connectionlost");
    assert!(p.sent().is_empty());
}

#[gpui::test]
fn a_sections_switch_turns_its_rows_off_and_on_and_leaves_pins_alone(cx: &mut TestAppContext) {
    let mut p = show(SettingsTab::Notifications, cx);
    let [mic, away] = [Cue::MicMuted, Cue::AwayOn].map(NotificationRow::Sound);
    let switch = |p: &mut Shown<'_>| {
        // The switch is at the end of the section's first line.
        let head = p.bounds("section-status").unwrap();
        p.click_at(point(head.right() - px(20.0), head.center().y));
    };
    p.click("sound-awayon-off");
    // Some rows are on still, so the switch reads as on.
    switch(&mut p);
    let rows = SECTIONS.iter().find(|s| s.id == "status").unwrap().rows;
    for &row in rows {
        assert_eq!(p.notifications().sound_state(row), SoundState::Off);
    }
    p.click("sound-micmuted-pin");
    p.click("section-status");
    assert_eq!(p.notifications().sound_state(mic), SoundState::Off);
    p.click("sound-micmuted-off");
    switch(&mut p);
    assert_eq!(p.notifications().sound_state(away), SoundState::On);
    // Another section is as it was.
    let poked = NotificationRow::Sound(Cue::Poked);
    assert_eq!(p.notifications().sound_state(poked), SoundState::Pinned);
    assert!(!p.notifications().sounds.contains_key(&poked));
}

#[test]
fn every_event_with_settings_is_in_one_section() {
    let mut rows: Vec<NotificationRow> = SECTIONS
        .iter()
        .flat_map(|section| section.rows.iter().copied())
        .collect();
    let all = rows.len();
    rows.sort();
    rows.dedup();
    assert_eq!(rows.len(), all, "none is there twice");
    // The cues run from the first to the last without a gap.
    let cues = Cue::SomeoneConnectionLost as usize + 1;
    assert_eq!(
        rows.len(),
        cues + 2,
        "each cue, a direct message, a mention"
    );
}

#[gpui::test]
fn a_shortcut_is_recorded_cleared_and_said_to_conflict(cx: &mut TestAppContext) {
    let mut p = show(SettingsTab::Keys, cx);
    let recording = |p: &Shown<'_>| {
        p.host
            .read_with(&*p.cx, |host, _| host.model.ui.capturing_shortcut)
    };
    assert!(!p.has("shortcut-conflict-close"));
    p.click("shortcut-record-close");
    assert_eq!(recording(&p), Some(AppShortcut::CloseTab));
    // The window's root hands the keys on.
    p.act(Action::KeyCaptured(KeyCombo::parse("Ctrl+Tab").unwrap()));
    assert_eq!(recording(&p), None);
    assert_eq!(
        p.settings().shortcuts.close_tab,
        KeyCombo::parse("Ctrl+Tab")
    );
    assert!(p.has("shortcut-conflict-close"), "the next tab's keys");
    assert!(!p.has("shortcut-conflict-next"), "which has them first");

    p.click("shortcut-clear-close");
    assert_eq!(p.settings().shortcuts.close_tab, None);
    assert!(!p.has("shortcut-conflict-close") && !p.has("shortcut-clear-close"));
    let others = AppShortcutSettings {
        close_tab: None,
        ..AppShortcutSettings::default()
    };
    assert_eq!(p.settings().shortcuts, others);

    // A second press stops the recording.
    p.click("shortcut-record-tab-3");
    assert_eq!(recording(&p), Some(AppShortcut::Tab(2)));
    p.click("shortcut-record-tab-3");
    assert_eq!(recording(&p), None);
}

#[gpui::test]
fn another_page_begins_at_its_top_and_long_words_stay_inside_of_it(cx: &mut TestAppContext) {
    let mut p = show(SettingsTab::Notifications, cx);
    p.cx.simulate_resize(size(px(700.0), px(500.0)));
    p.cx.run_until_parked();
    let top = p.bounds("settings-page-notifications").unwrap().top();
    p.cx.simulate_event(gpui::ScrollEvent {
        position: point(px(300.0), px(300.0)),
        delta: gpui::ScrollDelta::Pixels(point(px(0.0), px(-900.0))),
        ..Default::default()
    });
    p.cx.run_until_parked();
    assert!(p.bounds("settings-page-notifications").unwrap().top() < top - px(800.0));
    p.act(Action::SelectSettingsTab(SettingsTab::General));
    let page = p.bounds("settings-page-general").unwrap();
    assert_eq!(page.top(), top);
    for name in ["settings-auto-idle", "settings-system-awake"] {
        let switch = p.bounds(name).unwrap();
        assert!(
            switch.right() < page.right(),
            "{name}: {switch:?} in {page:?}"
        );
    }
}
