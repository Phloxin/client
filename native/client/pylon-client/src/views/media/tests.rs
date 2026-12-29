//! Tests for the window-wide media player, pixel format conversion, playback controls, and
//! fullscreen film viewer.

use std::time::Duration;

use gpui::{
    AppContext, KeyDownEvent, Keystroke, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent,
    ScrollDelta, ScrollEvent, TestAppContext, div, prelude::*,
};
use pylon_call_api::{ChannelId, PlayerSettings};
use pylon_chat_api::{Attachment, AttachmentKind, FileId, MessageId};
use pylon_client_state::{Action, ClientModel};

use super::{
    MediaKey, MediaKind, PlayState, bgra_to_render_image, film_card, format_duration,
    full_view::FullMediaView, player, sound_card,
};
use crate::views::connection::{ViewApp, test_store::TestAppStore};

fn key_event(key: &'static str) -> KeyDownEvent {
    KeyDownEvent {
        keystroke: Keystroke::parse(key).expect("valid keystroke"),
        is_held: false,
        prefer_character_input: false,
    }
}

fn test_view_app(cx: &mut TestAppContext) -> (ViewApp, gpui::Entity<TestAppStore>) {
    let store = cx.new(|_| TestAppStore::new());
    (ViewApp::Test(store.clone()), store)
}

#[test]
fn bgra_render_image_preserves_red_channel_without_swapping() {
    // Pure red in BGRA byte order is [B=0, G=0, R=255, A=255].
    let bgra = vec![0u8, 0, 255, 255, 255, 0, 0, 255];
    let image = bgra_to_render_image(2, 1, bgra).expect("valid BGRA image");
    let bytes = image.as_bytes(0).expect("frame 0 bytes");
    assert_eq!(&bytes[0..4], &[0, 0, 255, 255]);
    assert_eq!(&bytes[4..8], &[255, 0, 0, 255]);

    assert!(bgra_to_render_image(0, 10, vec![]).is_none());
    assert!(bgra_to_render_image(2, 2, vec![0; 4]).is_none());
}

#[test]
fn format_duration_and_meta_line_states() {
    assert_eq!(format_duration(Duration::from_secs(0)), "0:00");
    assert_eq!(format_duration(Duration::from_secs(41)), "0:41");
    assert_eq!(format_duration(Duration::from_secs(185)), "3:05");
    assert_eq!(format_duration(Duration::from_secs(3723)), "1:02:03");

    assert_eq!(
        sound_card::meta_line(
            &PlayState::Idle,
            Duration::ZERO,
            Some(Duration::from_secs(185)),
            Some(4_200_000),
        ),
        "3:05 · 4.0 MB"
    );
    assert_eq!(
        sound_card::meta_line(
            &PlayState::Playing,
            Duration::from_secs(41),
            Some(Duration::from_secs(185)),
            Some(4_200_000),
        ),
        "0:41 / 3:05"
    );
    assert_eq!(
        sound_card::meta_line(
            &PlayState::Failed("bad".into()),
            Duration::ZERO,
            None,
            Some(1024),
        ),
        "Can't play this file"
    );
}

#[test]
fn fitted_film_box_respects_inline_bounds() {
    assert_eq!(film_card::fitted_box(None), (380.0, 214.0));
    assert_eq!(film_card::fitted_box(Some((1280, 720))), (380.0, 214.0));
    assert_eq!(film_card::fitted_box(Some((64, 48))), (347.0, 260.0));
    let (w, h) = film_card::fitted_box(Some((1080, 1920)));
    assert!(w <= 380.0 && h <= 260.0);
    assert_eq!((w, h), (260.0, 260.0));
}

#[gpui::test]
fn second_media_replaces_first_and_queues_previous_frame_for_drop(cx: &mut TestAppContext) {
    let entity = cx.update(player);
    let first = MediaKey::new(ChannelId::from(1u64), "/files/one.mp4".into());
    let second = MediaKey::new(ChannelId::from(1u64), "/files/two.mp3".into());

    entity.update(cx, |p, cx| {
        p.seed_for_test(
            first.clone(),
            MediaKind::Film,
            "one.mp4",
            Some(1024),
            PlayState::Playing,
            Duration::from_secs(2),
            Some(Duration::from_secs(10)),
            cx,
        );
        p.set_frame_for_test(2, 2, vec![0; 16], cx);
        p.set_frame_for_test(2, 2, vec![255; 16], cx);
        assert_eq!(p.dropped_frames_len(), 1);
        assert_eq!(p.active_key(), Some(&first));

        // Starting another item replaces the active key and releases the previous video frame.
        p.seed_for_test(
            second.clone(),
            MediaKind::Sound,
            "two.mp3",
            Some(2048),
            PlayState::Playing,
            Duration::ZERO,
            Some(Duration::from_secs(30)),
            cx,
        );
        assert_eq!(p.active_key(), Some(&second));
        assert!(p.snapshot_for(&first).is_none());
        assert_eq!(p.dropped_frames_len(), 2);
    });
}

#[gpui::test]
fn keyboard_shortcuts_seek_toggle_mute_and_close_fullscreen(cx: &mut TestAppContext) {
    let (app, store) = test_view_app(cx);
    let entity = cx.update(player);
    let key = MediaKey::new(ChannelId::from(1u64), "/files/clip.mp4".into());

    entity.update(cx, |p, cx| {
        p.seed_for_test(
            key,
            MediaKind::Film,
            "clip.mp4",
            Some(7585),
            PlayState::Playing,
            Duration::from_secs(10),
            Some(Duration::from_secs(30)),
            cx,
        );
        p.set_fullscreen(true, cx);
        assert!(p.is_fullscreen());

        assert!(p.handle_key_down(&app, &key_event("right"), cx));
        assert_eq!(p.snapshot().unwrap().position, Duration::from_secs(15));

        assert!(p.handle_key_down(&app, &key_event("left"), cx));
        assert_eq!(p.snapshot().unwrap().position, Duration::from_secs(10));

        assert!(p.handle_key_down(&app, &key_event("space"), cx));
        assert_eq!(p.snapshot().unwrap().state, PlayState::Paused);

        assert!(p.handle_key_down(&app, &key_event("m"), cx));
        assert!(p.handle_key_down(&app, &key_event("escape"), cx));
        assert!(!p.is_fullscreen());
    });

    let actions = store.read_with(cx, |s, _| s.actions.clone());
    assert!(actions.iter().any(|a| matches!(
        a,
        Action::SetPlayer(PlayerSettings {
            volume: 100,
            muted: true
        })
    )));
}

#[gpui::test]
fn volume_adjustment_clamps_and_dispatches_set_player(cx: &mut TestAppContext) {
    let (app, store) = test_view_app(cx);
    let entity = cx.update(player);

    entity.update(cx, |p, cx| {
        p.adjust_volume_by(&app, -25, cx);
        p.adjust_volume_by(&app, 40, cx);
        p.adjust_volume_by(&app, -200, cx);
    });

    let actions = store.read_with(cx, |s, _| s.actions.clone());
    assert_eq!(actions.len(), 3);
    assert!(matches!(
        actions[0],
        Action::SetPlayer(PlayerSettings {
            volume: 75,
            muted: false
        })
    ));
    assert!(matches!(
        actions[1],
        Action::SetPlayer(PlayerSettings {
            volume: 100,
            muted: false
        })
    ));
    assert!(matches!(
        actions[2],
        Action::SetPlayer(PlayerSettings {
            volume: 0,
            muted: true
        })
    ));
}

#[gpui::test]
fn hidden_film_stops_video_scaling_unless_fullscreen(cx: &mut TestAppContext) {
    let entity = cx.update(player);
    let key = MediaKey::new(ChannelId::from(1u64), "/files/film.mp4".into());

    entity.update(cx, |p, cx| {
        p.seed_for_test(
            key,
            MediaKind::Film,
            "film.mp4",
            Some(7585),
            PlayState::Playing,
            Duration::ZERO,
            Some(Duration::from_secs(10)),
            cx,
        );
        p.mark_film_visible((380, 214), cx);
        assert_eq!(p.last_show_at(), Some((380, 214)));

        // First end_frame clears the seen bit; second without re-painting suspends video decoding.
        p.end_frame_for_test();
        p.end_frame_for_test();
        assert_eq!(p.last_show_at(), None);

        // Fullscreen keeps video decoding active even when the inline card is off-screen.
        p.mark_film_visible((1280, 720), cx);
        p.set_fullscreen(true, cx);
        p.end_frame_for_test();
        p.end_frame_for_test();
        assert_eq!(p.last_show_at(), Some((1280, 720)));
    });
}

#[gpui::test]
fn fullscreen_viewer_mounts_cleanly_when_open_and_closes_on_escape(cx: &mut TestAppContext) {
    let (app, _) = test_view_app(cx);
    let entity = cx.update(player);
    let key = MediaKey::new(ChannelId::from(1u64), "/files/film.mp4".into());
    entity.update(cx, |p, cx| {
        p.seed_for_test(
            key,
            MediaKind::Film,
            "film.mp4",
            Some(7585),
            PlayState::Playing,
            Duration::from_secs(1),
            Some(Duration::from_secs(5)),
            cx,
        );
        p.set_frame_for_test(2, 2, [0, 0, 255, 255].repeat(4), cx);
        p.set_fullscreen(true, cx);
    });

    let _ = cx.add_window(|_, cx| FullMediaView::new(app.clone(), cx));
    cx.run_until_parked();
    assert!(entity.read_with(cx, |p, _| p.is_fullscreen()));

    entity.update(cx, |p, cx| {
        assert!(p.handle_key_down(&app, &key_event("escape"), cx));
    });
    assert!(!entity.read_with(cx, |p, _| p.is_fullscreen()));
}

#[gpui::test]
fn sound_card_click_switches_active_and_wheel_adjusts_volume(cx: &mut TestAppContext) {
    let (app, store) = test_view_app(cx);
    let channel = ChannelId::from(77u64);
    let message = MessageId::from(100u64);
    let first = Attachment {
        id: FileId::from(1u64),
        filename: "first.mp3".into(),
        content_type: "audio/mpeg".into(),
        size: 4096,
        url: "/files/first.mp3".into(),
        share_url: None,
        description: None,
        public: false,
        kind: AttachmentKind::Audio,
    };
    let second = Attachment {
        id: FileId::from(2u64),
        filename: "second.mp3".into(),
        content_type: "audio/mpeg".into(),
        size: 8192,
        url: "/files/second.mp3".into(),
        share_url: None,
        description: None,
        public: false,
        kind: AttachmentKind::Audio,
    };

    struct TwoSounds {
        app: ViewApp,
        channel: ChannelId,
        message: MessageId,
        first: Attachment,
        second: Attachment,
    }
    impl Render for TwoSounds {
        fn render(
            &mut self,
            _: &mut gpui::Window,
            cx: &mut gpui::Context<Self>,
        ) -> impl IntoElement {
            div()
                .flex()
                .flex_col()
                .child(sound_card::render(
                    &self.app,
                    &self.channel,
                    &self.message,
                    &self.first,
                    cx,
                ))
                .child(sound_card::render(
                    &self.app,
                    &self.channel,
                    &self.message,
                    &self.second,
                    cx,
                ))
        }
    }

    let (_, cx) = cx.add_window_view(|_, _| TwoSounds {
        app: app.clone(),
        channel: channel.clone(),
        message,
        first,
        second,
    });
    cx.run_until_parked();

    let click_at = |cx: &mut gpui::VisualTestContext, selector: &'static str| {
        let pos = cx.debug_bounds(selector).expect(selector).center();
        let mods = Modifiers::default();
        cx.simulate_mouse_move(pos, None, mods);
        cx.simulate_event(MouseDownEvent {
            position: pos,
            button: MouseButton::Left,
            modifiers: mods,
            click_count: 1,
            first_mouse: false,
        });
        cx.simulate_event(MouseUpEvent {
            position: pos,
            button: MouseButton::Left,
            modifiers: mods,
            click_count: 1,
        });
        cx.run_until_parked();
    };

    click_at(cx, "sound-play-1");
    let active_1 = cx.update(|_, cx| player(cx).read(cx).active_key().cloned());
    assert_eq!(
        active_1,
        Some(MediaKey::new(channel.clone(), "/files/first.mp3".into()))
    );

    click_at(cx, "sound-play-2");
    let active_2 = cx.update(|_, cx| player(cx).read(cx).active_key().cloned());
    assert_eq!(
        active_2,
        Some(MediaKey::new(channel, "/files/second.mp3".into()))
    );

    let speaker = cx
        .debug_bounds("sound-vol-1-mute")
        .expect("speaker bounds")
        .center();
    cx.simulate_event(ScrollEvent {
        position: speaker,
        delta: ScrollDelta::Lines(gpui::point(0.0, -1.0)),
        ..Default::default()
    });
    cx.run_until_parked();

    let actions = store.read_with(cx, |s, _| s.actions.clone());
    assert!(actions.iter().any(|a| matches!(
        a,
        Action::SetPlayer(PlayerSettings {
            volume: 95,
            muted: false
        })
    )));
}

#[gpui::test]
fn channel_closure_stops_active_playback(cx: &mut TestAppContext) {
    let model = ClientModel::new_at(std::time::Instant::now(), 1_700_000_000_000);
    let app = cx.new(|cx| crate::app::ClientApp::new_for_test(model, cx));
    let entity = cx.update(player);
    let key = MediaKey::new(ChannelId::from(999u64), "/files/clip.mp4".into());

    entity.update(cx, |p, cx| {
        p.seed_for_test(
            key.clone(),
            MediaKind::Film,
            "clip.mp4",
            Some(7585),
            PlayState::Playing,
            Duration::from_secs(1),
            Some(Duration::from_secs(5)),
            cx,
        );
        assert_eq!(p.active_key(), Some(&key));
    });

    app.update(cx, |app, cx| {
        app.check_media_active_for_test(cx);
    });
    assert!(entity.read_with(cx, |p, _| p.active_key().is_none()));
}
