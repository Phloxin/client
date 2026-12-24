use std::time::Instant;

use gpui::{
    Bounds, Entity, Modifiers, Pixels, Point, TestAppContext, VisualTestContext, point, px, size,
};
use pylon_call_api::{ClientCommand, ClientEvent, Directory, StreamInfo, VoiceInfo};
use pylon_chat_api::{ChatCommand, ChatEvent, PresenceKind, ProfileExtra, ServerLimits};
use pylon_client_state::{
    ChatAction, ClientModel, MeAction, OpenMenu, TabAction, profile::ClearAfter,
};

use super::*;
use crate::{
    app::ModelChanged,
    views::{
        connection::test_store::TestAppStore,
        menus::{avatar::AvatarMenuView, status::StatusMenuView},
        test_window::{self, ANA, GAMES, GENERAL, ME, MIA, TestWindow, connected},
    },
};

/// A profile in a window of its own with the two menus over it, as the window mounts them.
struct Page {
    profile: Entity<ProfileTabView>,
    status_menu: Entity<StatusMenuView>,
    avatar_menu: Entity<AvatarMenuView>,
}

impl Render for Page {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .font(pylon_ui::ui_font())
            .child(self.profile.clone())
            .child(self.status_menu.clone())
            .child(self.avatar_menu.clone())
    }
}

struct Shown<'a> {
    store: Entity<TestAppStore>,
    page: Entity<Page>,
    cx: &'a mut VisualTestContext,
}

fn show(
    client: u64,
    width: f32,
    prepare: impl FnOnce(&mut ClientModel),
    cx: &mut TestAppContext,
) -> Shown<'_> {
    let store = cx.new(|_| {
        let mut store = TestAppStore::new();
        store.model = connected();
        prepare(&mut store.model);
        store
    });
    let app = ViewApp::Test(store.clone());
    let (page, cx) = cx.add_window_view(|window, cx| {
        let _ = pylon_ui::init(cx);
        Page {
            profile: cx
                .new(|cx| ProfileTabView::new(app.clone(), PaneId(1), client.into(), window, cx)),
            status_menu: cx.new(|cx| StatusMenuView::new(app.clone(), cx)),
            avatar_menu: cx.new(|cx| AvatarMenuView::new(app, cx)),
        }
    });
    cx.simulate_resize(size(px(width), px(900.0)));
    cx.run_until_parked();
    Shown { store, page, cx }
}

impl Shown<'_> {
    fn bounds(&mut self, name: &str) -> Option<Bounds<Pixels>> {
        self.cx.debug_bounds(name.to_owned().leak())
    }

    fn has(&mut self, name: &str) -> bool {
        self.bounds(name).is_some()
    }

    fn at(&mut self, name: &str) -> Point<Pixels> {
        let bounds = self.bounds(name);
        bounds
            .unwrap_or_else(|| panic!("{name} is not drawn"))
            .center()
    }

    fn click(&mut self, name: &str) {
        let at = self.at(name);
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

    /// What was asked for, without what the editors tell of the text in them.
    fn actions(&mut self) -> Vec<Action> {
        let mut taken = self
            .store
            .update(self.cx, |store, _| std::mem::take(&mut store.actions));
        self.cx.run_until_parked();
        taken.retain(|action| !matches!(action, Action::Me(MeAction::Typed(_))));
        taken
    }

    /// What the chat core was asked for since the last time.
    fn asked(&mut self) -> Vec<ChatCommand> {
        self.store.update(self.cx, |store, _| {
            store
                .outcomes
                .drain(..)
                .flat_map(|outcome| outcome.chat)
                .map(|(_, command)| command)
                .collect()
        })
    }

    /// The server says something else about somebody.
    fn extra(&mut self, client: u64, extra: ProfileExtra) {
        self.store.update(self.cx, |store, cx| {
            let event = ChatEvent::ExtraChanged {
                client: client.into(),
                extra,
            };
            let _ = store.model.chat_event(1, event, Instant::now());
            cx.emit(ModelChanged(Changed::PROFILE));
        });
        self.cx.run_until_parked();
    }

    fn open_menu(&self) -> Option<OpenMenu> {
        self.store
            .read_with(&*self.cx, |store, _| store.model.ui.open_menu.clone())
    }
}

fn say(model: &mut ClientModel, client: u64, extra: ProfileExtra) {
    let event = ChatEvent::ExtraChanged {
        client: client.into(),
        extra,
    };
    let _ = model.chat_event(1, event, Instant::now());
}

fn about(text: &str) -> ProfileExtra {
    ProfileExtra {
        about: Some(text.to_owned()),
        ..ProfileExtra::default()
    }
}

fn change_directory(model: &mut ClientModel, change: impl FnOnce(&mut Directory)) {
    let mut directory = (*model.core.directory).clone();
    change(&mut directory);
    let _ = model.event(ClientEvent::Directory(Arc::new(directory)), Instant::now());
}

fn in_voice(model: &mut ClientModel, client: u64, channel: u64, muted: bool) {
    change_directory(model, |directory| {
        directory.voice.insert(
            client.into(),
            VoiceInfo {
                channel: channel.into(),
                connected: true,
                muted,
                deafened: false,
                gagged: false,
                server_deafened: false,
            },
        );
    });
}

fn with_picture(model: &mut ClientModel, client: u64) {
    change_directory(model, |directory| {
        if let Some(info) = directory.clients.get_mut(&client.into()) {
            info.avatar = Some("/files/avatars/one.png".into());
        }
    });
}

/// A picture of these pixels, blue first.
fn image(width: u32, height: u32, pixels: Vec<u8>) -> gpui::RenderImage {
    let frame = gpui::ImageFrame::from_bgra(width, height, pixels, std::time::Duration::ZERO);
    gpui::RenderImage::from_frames(frame)
}

/// The volumes the call was asked for.
fn volumes(commands: &[ClientCommand]) -> Vec<(u32, bool)> {
    commands
        .iter()
        .filter_map(|command| match command {
            ClientCommand::SetPeerAudio { client, level } if *client == MIA.into() => {
                Some(((level.gain * 100.0).round() as u32, level.muted))
            }
            _ => None,
        })
        .collect()
}

#[gpui::test]
fn somebody_elses_profile_offers_what_can_be_done_with_them_and_no_way_to_edit(
    cx: &mut TestAppContext,
) {
    let mut p = show(MIA, 1000.0, |m| say(m, MIA, about("Hello")), cx);
    assert!(!p.has("profile-join"), "she is in no voice channel");
    for name in ["profile-message", "profile-call", "profile-poke"] {
        assert!(p.has(name), "{name}");
    }
    for name in [
        "profile-status",
        "profile-name-edit",
        "profile-message-set",
        "profile-about-pencil",
    ] {
        assert!(!p.has(name), "{name}");
    }
    // Her text is no way into an editor.
    p.click("profile-about-body");
    assert!(!p.has("profile-about-editor"));

    p.click("profile-message");
    p.click("profile-call");
    let sent = p.actions();
    assert!(matches!(&sent[0], Action::OpenDirect(id) if *id == MIA.into()));
    assert!(matches!(&sent[1], Action::CallUser(id) if *id == MIA.into()));
}

#[gpui::test]
fn somebody_in_a_voice_channel_we_are_not_in_can_be_joined(cx: &mut TestAppContext) {
    let mut p = show(MIA, 1000.0, |m| in_voice(m, MIA, GENERAL, true), cx);
    assert!(p.has("profile-voice-chip"), "she is muted");
    p.click("profile-join");
    assert!(matches!(&p.actions()[..], [Action::JoinChannel(id)] if *id == GENERAL.into()));
    p.click("profile-voice-channel");
    assert!(matches!(
        &p.actions()[..],
        [Action::Tabs(TabAction::OpenChat(id))] if *id == GENERAL.into()
    ));
}

#[gpui::test]
fn a_poke_goes_with_its_note_and_escape_takes_the_note_away(cx: &mut TestAppContext) {
    let mut p = show(MIA, 1000.0, |_| {}, cx);
    p.click("profile-poke");
    assert!(p.has("profile-poke-note") && !p.has("profile-poke"));
    p.keys("escape");
    assert!(p.has("profile-poke"));
    assert!(p.actions().is_empty());

    p.click("profile-poke");
    p.write("lunch?");
    p.keys("enter");
    assert!(matches!(
        &p.actions()[..],
        [Action::Chat(ChatAction::Poke { client, note })] if *client == MIA.into() && note == "lunch?"
    ));
    assert!(p.has("profile-poke"));
}

#[gpui::test]
fn our_own_profile_is_edited_and_has_no_buttons_for_us(cx: &mut TestAppContext) {
    let mut p = show(ME, 1000.0, |_| {}, cx);
    for name in [
        "profile-status",
        "profile-name-edit",
        "profile-message-set",
        "profile-about-set",
    ] {
        assert!(p.has(name), "{name}");
    }
    assert!(!p.has("profile-actions"));
}

#[gpui::test]
fn a_share_is_watched_from_the_profile(cx: &mut TestAppContext) {
    let mut p = show(
        MIA,
        1000.0,
        |m| {
            in_voice(m, MIA, GAMES, false);
            change_directory(m, |directory| {
                directory.streams.push(StreamInfo {
                    channel: GAMES.into(),
                    owner: MIA.into(),
                    key: serde_json::from_str("\"share\"").unwrap(),
                    viewers: Vec::new(),
                });
            });
        },
        cx,
    );
    p.click("profile-watch");
    assert!(matches!(
        &p.actions()[..],
        [Action::JoinAndWatch { channel, client }]
            if *channel == GAMES.into() && *client == MIA.into()
    ));
}

#[gpui::test]
fn the_volume_slider_its_mute_and_its_reset_reach_the_call(cx: &mut TestAppContext) {
    let mut p = show(MIA, 1000.0, |m| in_voice(m, MIA, GENERAL, false), cx);
    let track = p.bounds("profile-volume-slider").unwrap();
    // The middle is 100 %, three quarters of the way 150 %.
    let at = point(track.left() + track.size.width * 0.75, track.center().y);
    p.click_at(at);
    let heard = |p: &mut Shown<'_>| {
        let commands = p
            .store
            .update(p.cx, |store, _| std::mem::take(&mut store.commands));
        volumes(&commands)
    };
    let sent = heard(&mut p);
    let &(loud, muted) = sent.last().expect("the volume is sent");
    assert!((148..=152).contains(&loud) && !muted, "{sent:?}");

    p.click("profile-volume-mute");
    assert_eq!(heard(&mut p), [(0, true)]);
    p.click("profile-volume-mute");
    assert_eq!(heard(&mut p), [(loud, false)], "back to where it was");
    p.click("profile-volume-value");
    assert_eq!(heard(&mut p), [(100, false)]);
}

#[gpui::test]
fn our_name_is_sent_when_it_is_another_and_never_blank(cx: &mut TestAppContext) {
    let mut p = show(ME, 1000.0, |_| {}, cx);
    p.click("profile-name-edit");
    p.keys("ctrl-a backspace");
    p.write("  ");
    p.keys("enter");
    assert!(p.has("profile-name-editor"), "a blank name is not taken");
    assert!(p.actions().is_empty());

    p.write("kestrel ");
    p.click("profile-name-save");
    assert!(!p.has("profile-name-editor"));
    assert!(matches!(
        &p.actions()[..],
        [Action::Me(MeAction::SetName(name))] if name == "kestrel"
    ));

    // The same name again asks for nothing.
    p.click("profile-name-edit");
    p.keys("enter");
    assert!(!p.has("profile-name-editor"));
    p.click("profile-name-edit");
    p.write("x");
    p.keys("escape");
    assert!(!p.has("profile-name-editor"));
    assert!(p.actions().is_empty());
}

#[gpui::test]
fn a_status_message_is_sent_with_the_time_it_clears_itself_after(cx: &mut TestAppContext) {
    let mut p = show(ME, 1000.0, |_| {}, cx);
    p.click("profile-message-set");
    p.write("fishing");
    p.click("profile-clear-after");
    // Don't clear, 30 minutes, 1 hour.
    p.keys("down down enter");
    p.click("profile-message-save");
    assert!(!p.has("profile-message-editor"));
    assert!(matches!(
        &p.actions()[..],
        [Action::Me(MeAction::SaveStatusMessage { text, clear_after: ClearAfter::Hour })]
            if text == "fishing"
    ));
    assert!(matches!(
        &p.asked()[..],
        [ChatCommand::SetPresence {
            status: None,
            status_message: Some(Some(text)),
            clear_after_secs: Some(3600),
        }] if text == "fishing"
    ));
}

#[gpui::test]
fn a_status_message_is_edited_by_pressing_it_kept_while_too_long_and_cleared(
    cx: &mut TestAppContext,
) {
    let set = |text: &str| ProfileExtra {
        status_message: Some(text.to_owned()),
        ..ProfileExtra::default()
    };
    let mut p = show(ME, 1000.0, |m| say(m, ME, set("fishing")), cx);
    p.click("profile-message-box");
    assert!(p.has("profile-message-editor"));
    p.write(&"x".repeat(128));
    p.keys("enter");
    assert!(p.has("profile-message-editor"), "135 of 128 characters");
    assert!(!p.has("profile-message-save"));
    assert!(p.actions().is_empty());
    p.keys("escape");
    assert!(!p.has("profile-message-editor"));

    p.click("profile-message-clear");
    assert!(
        !p.has("profile-message-editor"),
        "the box is not pressed too"
    );
    assert!(matches!(
        &p.actions()[..],
        [Action::Me(MeAction::ClearStatusMessage)]
    ));
}

#[gpui::test]
fn the_about_text_is_counted_against_the_limit_and_sent_with_its_lines(cx: &mut TestAppContext) {
    let limited = |m: &mut ClientModel| {
        let limits = ServerLimits {
            about_chars: Some(12),
            ..ServerLimits::default()
        };
        let _ = m.chat_event(1, ChatEvent::ServerLimits(limits), Instant::now());
        say(m, ME, about("one"));
    };
    let mut p = show(ME, 1000.0, limited, cx);
    p.click("profile-about-body");
    assert!(p.has("profile-about-editor") && p.has("profile-about-count"));
    p.keys("shift-enter");
    p.write("two and three");
    let counter = p
        .page
        .read_with(&*p.cx, |page, _| page.profile.clone())
        .update(p.cx, |profile, cx| profile.about_counter(cx));
    assert_eq!(counter, Some(("17 / 12".to_owned(), true)));
    assert!(!p.has("profile-about-save"));
    p.keys("enter");
    assert!(p.has("profile-about-editor"), "too long to be saved");
    assert!(p.actions().is_empty());

    for _ in 0..10 {
        p.keys("backspace");
    }
    p.keys("enter");
    assert!(!p.has("profile-about-editor"));
    assert!(matches!(
        &p.actions()[..],
        [Action::Me(MeAction::SetAbout(text))] if text == "one\ntwo"
    ));
}

#[gpui::test]
fn an_about_text_opened_and_left_as_it_was_asks_for_nothing(cx: &mut TestAppContext) {
    let mut p = show(ME, 1000.0, |m| say(m, ME, about("one")), cx);
    p.click("profile-about-pencil");
    assert!(!p.has("profile-about-count"), "the server names no limit");
    p.keys("enter");
    assert!(!p.has("profile-about-editor"));
    p.click("profile-about-pencil");
    p.write("more");
    p.keys("escape");
    assert!(!p.has("profile-about-editor"));
    assert!(p.actions().is_empty());
}

#[gpui::test]
fn an_about_text_of_more_than_six_lines_is_cut_until_it_is_opened(cx: &mut TestAppContext) {
    let lines = |count: usize| {
        let lines: Vec<String> = (1..=count).map(|n| format!("line {n}")).collect();
        about(&lines.join("\n"))
    };
    let mut p = show(MIA, 1000.0, |m| say(m, MIA, lines(6)), cx);
    let six = p.bounds("profile-about-body").unwrap().size.height;
    assert!(!p.has("profile-about-toggle"));

    p.extra(MIA, lines(9));
    assert_eq!(p.bounds("profile-about-body").unwrap().size.height, six);
    p.click("profile-about-toggle");
    let open = p.bounds("profile-about-body").unwrap().size.height;
    assert!(open > six * 1.4, "{open:?} for nine lines, {six:?} for six");
    p.click("profile-about-toggle");
    assert_eq!(p.bounds("profile-about-body").unwrap().size.height, six);
}

#[gpui::test]
fn the_details_stand_beside_the_rest_where_there_is_room_and_under_it_where_not(
    cx: &mut TestAppContext,
) {
    let mut p = show(MIA, 1000.0, |m| say(m, MIA, about("Hello")), cx);
    let (main, details) = (
        p.bounds("profile-main").unwrap(),
        p.bounds("profile-details").unwrap(),
    );
    assert!(details.left() > main.right());
    assert_eq!(details.top(), main.top());

    p.cx.simulate_resize(size(px(520.0), px(900.0)));
    p.cx.run_until_parked();
    let (main, details) = (
        p.bounds("profile-main").unwrap(),
        p.bounds("profile-details").unwrap(),
    );
    assert!(details.top() > main.bottom());
    assert_eq!(details.left(), main.left());
}

#[gpui::test]
fn our_status_is_chosen_from_its_menu_which_ticks_the_one_we_have(cx: &mut TestAppContext) {
    let mut p = show(ME, 1000.0, |_| {}, cx);
    p.click("profile-status");
    assert_eq!(p.open_menu(), Some(OpenMenu::Status));
    let (menu, button) = (
        p.bounds("context-menu").unwrap(),
        p.bounds("profile-status").unwrap(),
    );
    assert!(menu.top() >= button.bottom(), "{menu:?} under {button:?}");
    assert!((menu.left() - button.left()).abs() <= px(1.0));
    assert!(p.has("own-status-online-ticked") && !p.has("own-status-away-ticked"));

    p.actions();
    p.click("own-status-dnd");
    assert!(p.open_menu().is_none());
    assert!(matches!(
        p.actions().last(),
        Some(Action::Me(MeAction::SetStatus(PresenceKind::DoNotDisturb)))
    ));

    // By the keys, from the top one, which is marked when the menu opens. Escape chooses nothing.
    p.click("profile-status");
    p.keys("down enter");
    assert!(matches!(
        p.actions().last(),
        Some(Action::Me(MeAction::SetStatus(PresenceKind::Away)))
    ));
    p.click("profile-status");
    p.actions();
    p.keys("escape");
    assert!(p.open_menu().is_none());
    assert!(matches!(&p.actions()[..], [Action::CloseMenu]));
}

#[gpui::test]
fn our_picture_opens_its_menu_and_without_one_a_file_is_asked_for(cx: &mut TestAppContext) {
    let mut p = show(ME, 1000.0, |_| {}, cx);
    p.click("profile-picture");
    assert!(p.open_menu().is_none());
    assert!(p.store.read_with(&*p.cx, |store, _| store.asked_for_avatar));

    p.store.update(p.cx, |store, cx| {
        store.asked_for_avatar = false;
        with_picture(&mut store.model, ME);
        cx.emit(ModelChanged(Changed::ALL));
    });
    p.cx.run_until_parked();
    // View, which the keys begin on, change, remove: the last by one step up.
    p.click("profile-picture");
    assert_eq!(p.open_menu(), Some(OpenMenu::Avatar));
    p.keys("up enter");
    assert!(matches!(
        p.actions().last(),
        Some(Action::Me(MeAction::SetAvatar(None)))
    ));
    p.click("profile-picture");
    p.keys("down enter");
    assert!(p.open_menu().is_none());
    assert!(p.store.read_with(&*p.cx, |store, _| store.asked_for_avatar));
}

#[gpui::test]
fn a_picture_is_seen_alone_over_the_window_until_escape(cx: &mut TestAppContext) {
    let picture = Arc::new(image(8, 8, vec![200; 8 * 8 * 4]));
    let mut p = show(ME, 1000.0, |m| with_picture(m, ME), cx);
    p.store.update(p.cx, |store, cx| {
        store.avatars.insert(ME.into(), picture);
        cx.emit(ModelChanged(Changed::ALL));
    });
    p.cx.run_until_parked();
    p.click("profile-picture");
    p.keys("enter");
    assert!(p.has("image-viewer-picture"));
    p.keys("escape");
    assert!(!p.has("image-viewer-picture"));
    assert!(p.has("profile-hero"));
}

#[gpui::test]
fn the_picture_seen_alone_can_be_saved(cx: &mut TestAppContext) {
    let picture = Arc::new(image(8, 8, vec![200; 8 * 8 * 4]));
    let mut p = show(MIA, 1000.0, |m| with_picture(m, MIA), cx);
    p.store.update(p.cx, |store, cx| {
        store.avatars.insert(MIA.into(), picture);
        cx.emit(ModelChanged(Changed::ALL));
    });
    p.cx.run_until_parked();
    p.click("profile-picture");
    p.click("image-viewer-download");
    let saves = |p: &Shown<'_>| {
        p.page
            .read_with(&*p.cx, |page, cx| page.profile.read(cx).saves_asked)
    };
    assert_eq!(saves(&p), 1);
    assert!(p.has("image-viewer-picture"), "it stays open");
}

#[test]
fn the_banner_takes_the_average_of_the_opaque_pixels() {
    // Half blue, half red, and a transparent green nobody sees.
    let mut pixels = Vec::new();
    for at in 0..30 {
        pixels.extend(match at % 3 {
            0 => [200, 0, 0, 255],
            1 => [0, 0, 100, 255],
            _ => [0, 255, 0, 0],
        });
    }
    let color = hero::average_color(&image(3, 10, pixels)).unwrap();
    let parts = [color.r, color.g, color.b].map(|part| (part * 255.0).round() as u32);
    assert_eq!(parts, [50, 0, 100]);

    assert!(hero::average_color(&image(1, 1, vec![9, 9, 9, 0])).is_none());
}

#[gpui::test]
fn somebody_who_left_the_server_is_an_unknown_user(cx: &mut TestAppContext) {
    let mut p = show(ANA, 1000.0, |_| {}, cx);
    assert!(p.has("profile-actions"));
    p.store.update(p.cx, |store, cx| {
        change_directory(&mut store.model, |directory| {
            directory.clients.remove(&ANA.into());
        });
        cx.emit(ModelChanged(Changed::ALL));
    });
    p.cx.run_until_parked();
    assert!(p.has("profile-hero") && !p.has("profile-actions"));
    assert!(!p.has("profile-details"));
}

#[gpui::test]
fn a_mention_shows_the_name_somebody_has_now(cx: &mut TestAppContext) {
    let mut p = show(MIA, 1000.0, |m| say(m, MIA, about("Ask <@3>")), cx);
    let name = |p: &mut Shown<'_>| {
        let profile = p.page.read_with(&*p.cx, |page, _| page.profile.clone());
        profile.read_with(&*p.cx, |profile, _| profile.names.get("3").cloned())
    };
    assert_eq!(name(&mut p).as_deref(), Some("ana"));
    p.store.update(p.cx, |store, cx| {
        let mut directory = (*store.model.core.directory).clone();
        directory.clients.get_mut(&ANA.into()).unwrap().name = "anna".into();
        store.event(ClientEvent::Directory(Arc::new(directory)), cx);
    });
    p.cx.run_until_parked();
    assert_eq!(name(&mut p).as_deref(), Some("anna"));
}

#[gpui::test]
fn the_volume_slider_is_not_pulled_back_by_settings_older_than_the_drag(cx: &mut TestAppContext) {
    let mut p = show(MIA, 1000.0, |m| in_voice(m, MIA, GENERAL, false), cx);
    let settings_say = |p: &mut Shown<'_>, percent: f32| {
        p.store.update(p.cx, |store, cx| {
            let mut settings = (*store.model.core.settings).clone();
            settings.set_peer_audio("test.local", "2", percent / 100.0, false);
            store.event(ClientEvent::Settings(Arc::new(settings)), cx);
        });
        p.cx.run_until_parked();
    };
    let shown = |p: &mut Shown<'_>| {
        let profile = p.page.read_with(&*p.cx, |page, _| page.profile.clone());
        profile.read_with(&*p.cx, |profile, cx| profile.volume.read(cx).value())
    };
    settings_say(&mut p, 80.0);
    assert_eq!(shown(&mut p), 80.0, "changed in the menu of her row");
    let track = p.bounds("profile-volume-slider").unwrap();
    p.click_at(point(track.right() - px(1.0), track.center().y));
    let dragged_to = shown(&mut p);
    assert!(dragged_to > 190.0, "{dragged_to}");
    settings_say(&mut p, 120.0);
    assert_eq!(shown(&mut p), dragged_to, "a step of the way there");
    settings_say(&mut p, dragged_to);
    settings_say(&mut p, 60.0);
    assert_eq!(shown(&mut p), 60.0);
}

#[gpui::test]
fn a_status_message_that_begins_like_a_heading_is_not_one(cx: &mut TestAppContext) {
    let height = |text: &str, cx: &mut TestAppContext| {
        let set = ProfileExtra {
            status_message: Some(text.to_owned()),
            ..ProfileExtra::default()
        };
        // Somebody else's: our own has buttons that are taller than a line.
        let mut p = show(MIA, 1000.0, |m| say(m, MIA, set), cx);
        p.bounds("profile-message-box").unwrap().size.height
    };
    assert_eq!(height("# fishing", cx), height("fishing", cx));
}

#[gpui::test]
fn the_name_is_edited_in_letters_as_large_as_it_is_shown(cx: &mut TestAppContext) {
    let mut p = show(ME, 1000.0, |_| {}, cx);
    let shown = p.bounds("profile-name").unwrap().size.height;
    p.click("profile-name-edit");
    let field = p.bounds("text-input").unwrap().size.height;
    assert!(field >= shown, "{field:?} for a name {shown:?} high");
}

/// The whole window with this person's page in a tab that stays.
fn page_in_a_window(client: u64, cx: &mut TestAppContext) -> TestWindow<'_> {
    let mut w = test_window::open(connected(), cx);
    w.tab(TabAction::OpenProfile(client.into()));
    let tab = w.layout().active_tab().expect("its tab").id;
    w.tab(TabAction::Pin(tab));
    w
}

fn look_away_and_back(w: &mut TestWindow<'_>, client: u64) {
    w.tab(TabAction::OpenChat(GENERAL.into()));
    assert!(!w.shows("profile-hero"));
    w.tab(TabAction::OpenProfile(client.into()));
    assert!(w.shows("profile-hero"));
}

#[gpui::test]
fn what_is_typed_on_our_profile_outlasts_a_look_at_another_tab(cx: &mut TestAppContext) {
    let mut w = page_in_a_window(ME, cx);
    let drafts = |w: &TestWindow<'_>| w.model(|m| m.chat.profile_drafts.clone());

    w.click("profile-about-set");
    w.type_text("a long story");
    look_away_and_back(&mut w, ME);
    assert!(w.shows("profile-about-editor"));
    // The keyboard is where it was, behind what is written.
    w.type_text(" about me");
    assert_eq!(drafts(&w).about.as_deref(), Some("a long story about me"));
    w.click("profile-about-cancel");
    look_away_and_back(&mut w, ME);
    assert!(!w.shows("profile-about-editor"), "it was closed");

    w.click("profile-name-edit");
    w.keys("ctrl-a");
    w.type_text("Christopher");
    look_away_and_back(&mut w, ME);
    assert!(w.shows("profile-name-editor"));
    w.type_text("!");
    assert_eq!(drafts(&w).name.as_deref(), Some("Christopher!"));
    w.keys("escape");
    assert_eq!(drafts(&w), Default::default());
}

#[gpui::test]
fn a_status_message_outlasts_a_look_at_another_tab_with_the_time_it_clears_after(
    cx: &mut TestAppContext,
) {
    let mut w = page_in_a_window(ME, cx);
    w.click("profile-message-set");
    w.type_text("fish");
    w.click("profile-clear-after");
    // "Don't clear", "30 minutes", "1 hour".
    w.keys("down down enter");
    look_away_and_back(&mut w, ME);
    assert!(w.shows("profile-message-editor"));
    w.type_text("ing");
    let held = w.model(|m| m.chat.profile_drafts.status.clone());
    assert_eq!(held, Some(("fishing".into(), ClearAfter::Hour)));
}

#[gpui::test]
fn a_pokes_note_outlasts_a_look_at_another_tab(cx: &mut TestAppContext) {
    let mut w = page_in_a_window(MIA, cx);
    w.click("profile-poke");
    w.type_text("look ");
    look_away_and_back(&mut w, MIA);
    assert!(w.shows("profile-poke-note"));
    w.type_text("here");
    let note = w.model(|m| m.chat.profile_drafts.pokes.get(&MIA.into()).cloned());
    assert_eq!(note.as_deref(), Some("look here"));
}
