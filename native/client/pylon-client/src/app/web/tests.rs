//! Unit and rig integration tests for `WebRuntime`, error recovery, audio slot limits, and real
//! CEF surface mounting.

use std::time::{Duration, Instant};

use gpui::{
    IntoElement, Keystroke, Modifiers as GpuiModifiers, Render, TestAppContext, VisualTestContext,
    Window, div, point, prelude::*, px, size,
};
use pylon_activities_api::{ActivityProtocolSupport, ActivityRoom, RoomId, RoomStatus};
use pylon_call_api::{ChannelId, ClientId};
use pylon_chat_api::ChatEvent;
use pylon_client_state::{ClientModel, activities::PlayerId};
use pylon_web_host::{
    CannotStart, HelperState, KeyName, ScrollDelta, ShellMessage, Stopped, SurfaceEvent,
};

use super::*;
use crate::views::web_surface::{TooltipEdge, status_message, tooltip_placement};

struct Host(Entity<WebSurfaceView>);

impl Render for Host {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(self.0.clone())
    }
}

#[test]
fn posix_locale_parses_language_tags_and_ignores_c_locales() {
    assert_eq!(parse_posix_locale("en_US.UTF-8"), Some("en-US".to_owned()));
    assert_eq!(parse_posix_locale("de_DE@euro"), Some("de-DE".to_owned()));
    assert_eq!(parse_posix_locale("ja_JP"), Some("ja-JP".to_owned()));
    assert_eq!(parse_posix_locale("C"), None);
    assert_eq!(parse_posix_locale("C.UTF-8"), None);
    assert_eq!(parse_posix_locale("POSIX"), None);
    assert_eq!(parse_posix_locale(""), None);
}

#[test]
fn status_messages_explain_crashes_sandbox_failures_and_youtube_errors() {
    let (title, detail, can_reload) = status_message(
        &SurfaceStatus::Stopped(Stopped::Exited { code: Some(1) }),
        false,
    );
    assert_eq!(title, "Activity renderer stopped");
    assert!(detail.is_some());
    assert!(can_reload);

    let (title, detail, can_reload) = status_message(
        &SurfaceStatus::CannotStart(CannotStart::NoUserNamespaces),
        false,
    );
    assert!(title.contains("sandbox"));
    assert!(
        detail
            .unwrap()
            .to_ascii_lowercase()
            .contains("user namespaces")
    );
    assert!(can_reload);

    let (title, detail, can_reload) = status_message(&SurfaceStatus::VideoError(Some(150)), true);
    assert_eq!(title, "This video can't be played here");
    assert!(detail.unwrap().contains("150"));
    assert!(!can_reload);
}

#[test]
fn audio_slot_allocation_saturates_cleanly_without_panicking() {
    let (_file_feed, tap) = pylon_call_core::program();
    let sources = tap.sources();
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let runtime = WebRuntime::new(true, PathBuf::new(), tx, Some(sources));

    // MAX_PROGRAM_SOURCES is 4: 1 is held by the file player, leaving 3 for web surfaces.
    let mut held = Vec::new();
    for idx in 1..=3 {
        let feed = runtime.allocate_audio_slot(&SurfaceKey::YouTube(PlayerId(idx)));
        assert!(feed.is_some(), "slot {idx} should succeed");
        held.push(feed);
    }
    // A 4th web surface must degrade to silence (`None`) instead of panicking.
    assert!(
        runtime
            .allocate_audio_slot(&SurfaceKey::YouTube(PlayerId(4)))
            .is_none()
    );
    // Releasing one slot makes it available again.
    held.pop();
    assert!(
        runtime
            .allocate_audio_slot(&SurfaceKey::YouTube(PlayerId(5)))
            .is_some()
    );
}

#[test]
fn altgr_and_normal_character_keys_preserve_typed_text_while_shortcuts_strip_it() {
    let normal = Keystroke {
        modifiers: GpuiModifiers::default(),
        key: "e".into(),
        key_char: Some("e".into()),
    };
    let key = input::key_from_gpui(&normal, true, false, false, false).unwrap();
    assert_eq!(key.name, KeyName::Character('e'));
    assert_eq!(key.text.as_deref(), Some("e"));

    let altgr_at = Keystroke {
        modifiers: GpuiModifiers {
            control: true,
            alt: true,
            ..Default::default()
        },
        key: "q".into(),
        key_char: Some("@".into()),
    };
    // European AltGr sets Control + Alt with prefer_character_input = true.
    let key = input::key_from_gpui(&altgr_at, true, false, false, true).unwrap();
    assert_eq!(key.text.as_deref(), Some("@"));
    assert!(key.modifiers.control && key.modifiers.alt && !key.modifiers.meta);

    // Without prefer_character_input, Ctrl+Alt is a shortcut and strips text.
    assert_eq!(
        input::key_from_gpui(&altgr_at, true, false, false, false)
            .unwrap()
            .text,
        None
    );

    // Active IME suppression still strips text even for AltGr.
    assert_eq!(
        input::key_from_gpui(&altgr_at, true, false, true, true)
            .unwrap()
            .text,
        None
    );

    // Meta combined with Ctrl+Alt strips text even when prefer_character_input is set.
    let meta_altgr = Keystroke {
        modifiers: GpuiModifiers {
            control: true,
            alt: true,
            platform: true,
            ..Default::default()
        },
        key: "q".into(),
        key_char: Some("@".into()),
    };
    assert_eq!(
        input::key_from_gpui(&meta_altgr, true, false, false, true)
            .unwrap()
            .text,
        None
    );
}

#[test]
fn discrete_wheel_lines_scale_to_helper_notches_and_pixel_deltas_stay_exact() {
    assert_eq!(
        input::scroll_delta_from_gpui(gpui::ScrollDelta::Lines(point(0.0, -3.0))),
        ScrollDelta::Lines { x: 0.0, y: -1.0 }
    );
    assert_eq!(
        input::scroll_delta_from_gpui(gpui::ScrollDelta::Lines(point(3.0, 6.0))),
        ScrollDelta::Lines { x: 1.0, y: 2.0 }
    );
    assert_eq!(
        input::scroll_delta_from_gpui(gpui::ScrollDelta::Pixels(point(px(15.0), px(-30.0)))),
        ScrollDelta::Pixels { x: 15.0, y: -30.0 }
    );
}

#[test]
fn minimizing_window_hides_only_its_surfaces_until_painted_again() {
    let mut tracker: VisibilityTracker<SurfaceKey, u32> = VisibilityTracker::default();
    let main_surface = SurfaceKey::YouTube(PlayerId(1));
    let popout_surface = SurfaceKey::YouTube(PlayerId(2));

    tracker.add_surface(main_surface.clone());
    tracker.begin_window_frame(1);
    tracker.mark_painted(1, &main_surface);
    assert!(tracker.end_window_frame(1).is_empty());

    tracker.add_surface(popout_surface.clone());
    tracker.begin_window_frame(2);
    tracker.mark_painted(2, &popout_surface);
    assert!(tracker.end_window_frame(2).is_empty());

    // Minimizing the main window hides only the surface painted there.
    assert_eq!(
        tracker.set_window_hidden(1),
        vec![(main_surface.clone(), true)]
    );
    assert!(!tracker.is_visible(&main_surface));
    assert!(tracker.is_visible(&popout_surface));
    // Repeated hidden notifications are idempotent.
    assert!(tracker.set_window_hidden(1).is_empty());

    // Minimizing the popout hides its surface too.
    assert_eq!(
        tracker.set_window_hidden(2),
        vec![(popout_surface.clone(), true)]
    );
    assert!(!tracker.is_visible(&popout_surface));

    // Restoring and painting the main window un-hides its surface immediately.
    tracker.begin_window_frame(1);
    assert!(tracker.mark_painted(1, &main_surface));
    assert!(tracker.end_window_frame(1).is_empty());
    assert!(tracker.is_visible(&main_surface));
    assert!(!tracker.is_visible(&popout_surface));
}

#[test]
fn bridge_sink_emits_late_close_reason_without_repeating_active_false() {
    let mut state = BridgeSinkState {
        last_status: None,
        last_close_reason: None,
        last_clients: Vec::new(),
    };

    assert_eq!(
        state.apply_status(RoomStatus::Joined, None),
        vec![BridgeStatusEvent::Connection { joined: true }]
    );
    // Initial transition to Closed without a reason sends Closed(None) + Active(false).
    assert_eq!(
        state.apply_status(RoomStatus::Closed, None),
        vec![
            BridgeStatusEvent::Closed { reason: None },
            BridgeStatusEvent::Active(false),
        ]
    );
    // Duplicate Closed(None) produces nothing.
    assert!(state.apply_status(RoomStatus::Closed, None).is_empty());
    // Late close_reason arriving while already Closed emits only Closed(Some(reason)).
    assert_eq!(
        state.apply_status(RoomStatus::Closed, Some("ended_by_host".into())),
        vec![BridgeStatusEvent::Closed {
            reason: Some("ended_by_host".into()),
        }]
    );
    // Repeating the same reason produces nothing.
    assert!(
        state
            .apply_status(RoomStatus::Closed, Some("ended_by_host".into()))
            .is_empty()
    );

    // Failed sends Active(false) once.
    let mut failed = BridgeSinkState {
        last_status: None,
        last_close_reason: None,
        last_clients: Vec::new(),
    };
    assert_eq!(
        failed.apply_status(RoomStatus::Failed, None),
        vec![BridgeStatusEvent::Active(false)]
    );
    assert!(failed.apply_status(RoomStatus::Failed, None).is_empty());
}

#[test]
fn tooltip_placement_flips_away_from_right_and_bottom_edges() {
    let bounds = Some(size(px(800.0), px(600.0)));

    let normal = tooltip_placement(point(px(100.0), px(100.0)), bounds, "Play");
    assert!(matches!(normal.horizontal, TooltipEdge::Start(_)));
    assert!(matches!(normal.vertical, TooltipEdge::Start(_)));

    let corner = tooltip_placement(point(px(790.0), px(590.0)), bounds, "Volume settings");
    assert!(matches!(corner.horizontal, TooltipEdge::End(_)));
    assert!(matches!(corner.vertical, TooltipEdge::End(_)));

    let narrow = tooltip_placement(
        point(px(100.0), px(50.0)),
        Some(size(px(180.0), px(80.0))),
        "A long tooltip description that wraps inside narrow bounds",
    );
    assert!(f32::from(narrow.max_width) <= 172.0);
    assert!(matches!(narrow.horizontal, TooltipEdge::End(_)));
}

#[cfg(unix)]
#[gpui::test]
fn audio_slots_are_reused_synchronously_on_remove_and_reload_when_full(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt;

    struct RemoveFile(PathBuf);
    impl Drop for RemoveFile {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    // Minimal placeholder helper that stays alive until `WebHost::drop` terminates its process
    // group, without starting a browser or opening OS audio/display.
    let script_path = std::env::temp_dir().join(format!(
        "pylon-web-slot-test-{}-{}.sh",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    std::fs::write(&script_path, "#!/bin/sh\nexec sleep 30\n").expect("write stub helper");
    std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o700))
        .expect("chmod stub helper");
    let _cleanup = RemoveFile(script_path.clone());

    let (_file_feed, tap) = pylon_call_core::program();
    let sources = tap.sources();
    let (wake_tx, _wake_rx) = tokio::sync::mpsc::unbounded_channel();

    let now = Instant::now();
    let model = ClientModel::new_at(now, 1_700_000_000_000);
    let app = cx.new(|cx| {
        let mut app = ClientApp::new_for_test(model, cx);
        let mut runtime = WebRuntime::new(true, PathBuf::new(), wake_tx, Some(sources.clone()));
        runtime.host = Some(WebHost::new(HostConfig::new(script_path.clone()), |_| {}));
        app.web = runtime;
        app
    });

    // Open 3 web surfaces, filling all 3 slots left beside the file player.
    let kept_views = app.update(cx, |app, cx| {
        for idx in 1..=3 {
            app.open_youtube_surface(PlayerId(idx), format!("dQw4w9WgXc{idx}"), cx);
        }
        (1..=3)
            .map(|idx| app.youtube_surface_view(PlayerId(idx)).unwrap())
            .collect::<Vec<_>>()
    });
    assert!(
        sources.add().is_none(),
        "all 3 web audio slots should be held"
    );

    // Remove surface 1 while keeping its GPUI WebSurfaceView entity alive: its Arc<Surface>
    // must still be detached synchronously so a replacement surface gets an audio slot.
    let key1 = SurfaceKey::YouTube(PlayerId(1));
    let key4 = SurfaceKey::YouTube(PlayerId(4));
    app.update(cx, |app, cx| {
        app.remove_web_surface(&key1, cx);
        app.open_youtube_surface(PlayerId(4), "dQw4w9WgXc4".into(), cx);
    });
    assert!(
        app.read_with(cx, |app, _| {
            app.web.surfaces[&key4]
                .surface
                .as_ref()
                .is_some_and(|s| s.figures().sound.is_some())
        }),
        "replacement surface must receive the freed audio slot"
    );
    assert!(sources.add().is_none());

    // Reload surface 2 while all 3 slots are occupied: its old Arc<Surface> must be detached
    // from both WebRuntime and WebSurfaceView before spawn_surface allocates the new slot.
    let key2 = SurfaceKey::YouTube(PlayerId(2));
    app.update(cx, |app, cx| {
        app.reload_web_surface(&key2, cx);
    });
    assert!(
        app.read_with(cx, |app, _| {
            app.web.surfaces[&key2]
                .surface
                .as_ref()
                .is_some_and(|s| s.figures().sound.is_some())
        }),
        "reloaded surface must reclaim its own audio slot synchronously"
    );

    // Keep the original view handles alive through the assertions above, then shut down cleanly.
    drop(kept_views);
    app.update(cx, |app, _| app.web.shutdown());
}

#[gpui::test]
fn crash_cannot_start_and_reload_flow_updates_surface_status_and_view(cx: &mut TestAppContext) {
    let now = Instant::now();
    let model = ClientModel::new_at(now, 1_700_000_000_000);
    let app = cx.new(|cx| ClientApp::new_for_test(model, cx));

    let room_id = RoomId::new("room-crash").unwrap();
    let key = SurfaceKey::Activity(room_id.clone());

    let view = app.update(cx, |app, cx| {
        let generation = app.web.next_generation();
        let weak = cx.weak_entity();
        let view = cx.new(|cx| {
            WebSurfaceView::new(weak, key.clone(), None, SurfaceStatus::Running, None, cx)
        });
        app.web.surfaces.insert(
            key.clone(),
            SurfaceEntry {
                generation,
                kind: SurfaceKind::Activity {
                    room_id: room_id.clone(),
                    activity_id: "chess".into(),
                    channel_id: ChannelId::from(10u64),
                    ready: true,
                    inited: false,
                    attachment: None,
                    _place: None,
                    last_fullscreen: false,
                    last_clients: None,
                },
                surface: None,
                view: view.clone(),
                status: SurfaceStatus::Running,
            },
        );
        view
    });

    let window = cx.add_window(|_window, _cx| Host(view.clone()));
    let mut visual = VisualTestContext::from_window(window.into(), cx);
    visual.run_until_parked();
    assert!(visual.debug_bounds("web-surface").is_some());
    assert!(visual.debug_bounds("web-surface-error").is_none());

    // Helper crash transitions surface to Stopped and shows Reload overlay.
    app.update(cx, |app, cx| {
        app.handle_web_wake(
            WebWake::Surface {
                key: key.clone(),
                generation: 1,
                event: SurfaceEvent::Stopped(Stopped::Exited { code: Some(139) }),
            },
            cx,
        );
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("web-surface-error").is_some());
    assert!(visual.debug_bounds("web-surface-reload").is_some());

    // Stale generation events after crash are ignored.
    app.update(cx, |app, cx| {
        app.handle_web_wake(
            WebWake::Surface {
                key: key.clone(),
                generation: 99,
                event: SurfaceEvent::Stopped(Stopped::NotResponding),
            },
            cx,
        );
    });
    assert_eq!(
        app.read_with(cx, |app, _| app.web.surfaces[&key].status.clone()),
        SurfaceStatus::Stopped(Stopped::Exited { code: Some(139) })
    );

    // Clicking Reload when host is disabled attempts a clean respawn (new generation, OpenFailed).
    app.update(cx, |app, cx| {
        app.reload_web_surface(&key, cx);
    });
    visual.run_until_parked();
    assert_eq!(
        app.read_with(cx, |app, _| app.web.surfaces[&key].generation),
        2
    );
    assert!(matches!(
        app.read_with(cx, |app, _| app.web.surfaces[&key].status.clone()),
        SurfaceStatus::OpenFailed(_)
    ));

    // Helper-level NoUserNamespaces propagates to running surfaces.
    app.update(cx, |app, cx| {
        if let Some(entry) = app.web.surfaces.get_mut(&key) {
            entry.status = SurfaceStatus::Running;
        }
        app.handle_web_wake(
            WebWake::HelperState(HelperState::CannotStart(CannotStart::NoUserNamespaces)),
            cx,
        );
    });
    visual.run_until_parked();
    assert_eq!(
        app.read_with(cx, |app, _| app.web.surfaces[&key].status.clone()),
        SurfaceStatus::CannotStart(CannotStart::NoUserNamespaces)
    );
}

#[gpui::test]
fn youtube_shell_error_shows_open_in_browser_and_close_buttons(cx: &mut TestAppContext) {
    let now = Instant::now();
    let model = ClientModel::new_at(now, 1_700_000_000_000);
    let app = cx.new(|cx| ClientApp::new_for_test(model, cx));

    let key = SurfaceKey::YouTube(PlayerId(7));
    let view = app.update(cx, |app, cx| {
        let weak = cx.weak_entity();
        let view = cx.new(|cx| {
            WebSurfaceView::new(
                weak,
                key.clone(),
                None,
                SurfaceStatus::Running,
                Some("dQw4w9WgXcQ".into()),
                cx,
            )
        });
        app.web.surfaces.insert(
            key.clone(),
            SurfaceEntry {
                generation: 1,
                kind: SurfaceKind::YouTube {
                    video_id: "dQw4w9WgXcQ".into(),
                },
                surface: None,
                view: view.clone(),
                status: SurfaceStatus::Running,
            },
        );
        view
    });

    let window = cx.add_window(|_window, _cx| Host(view.clone()));
    let mut visual = VisualTestContext::from_window(window.into(), cx);
    visual.run_until_parked();

    app.update(cx, |app, cx| {
        app.handle_web_wake(
            WebWake::Surface {
                key: key.clone(),
                generation: 1,
                event: SurfaceEvent::Page(PageEvent::Shell(ShellMessage::Error {
                    code: Some(150),
                })),
            },
            cx,
        );
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("web-surface-error").is_some());
    assert!(visual.debug_bounds("web-surface-open-browser").is_some());
    assert!(visual.debug_bounds("web-surface-close").is_some());
}

/// Smoke test mounting a real CEF activity surface inside `ClientApp` when running inside the
/// private PipeWire + headless Wayland rig with `PYLON_WEB_HELPER` set. Skips cleanly otherwise.
#[gpui::test]
fn real_cef_activity_surface_renders_first_frame_inside_rig(cx: &mut TestAppContext) {
    let Some(helper) = std::env::var_os("PYLON_WEB_HELPER").filter(|v| !v.is_empty()) else {
        eprintln!("skipped: PYLON_WEB_HELPER is not set");
        return;
    };
    #[cfg(target_os = "linux")]
    {
        let private = std::env::var("PYLON_E2E_PRIVATE_SOUND").unwrap_or_default();
        let runtime = std::env::var("XDG_RUNTIME_DIR").unwrap_or_default();
        if private.is_empty() || private != runtime || std::env::var_os("DISPLAY").is_some() {
            eprintln!("skipped: not running inside native/web/in-rig.sh");
            return;
        }
    }
    assert!(Path::new(&helper).is_file(), "helper missing: {helper:?}");

    let now = Instant::now();
    let mut model = ClientModel::new_at(now, 1_700_000_000_000);
    let _ = model.chat_event(
        1,
        ChatEvent::ActivitySupport(ActivityProtocolSupport {
            activities: Some(vec![1]),
        }),
        now,
    );
    let room_id = RoomId::new("rig-smoke-room").unwrap();
    let _ = model.chat_event(
        1,
        ChatEvent::ActivityRoomOpened(ActivityRoom {
            id: room_id.clone(),
            channel_id: ChannelId::from(1u64),
            activity_id: "tic_tac_toe".into(),
            creator: ClientId::from(1u64),
            clients: vec![ClientId::from(1u64)],
            opened_at: 1_700_000_000_000,
            detail: None,
        }),
        now,
    );

    let (wake_tx, mut wake_rx) = tokio::sync::mpsc::unbounded_channel();
    let (_feed, tap) = pylon_call_core::program();
    let sources = tap.sources();
    let app = cx.new(|cx| {
        let mut app = ClientApp::new_for_test(model, cx);
        app.web = WebRuntime::new(true, PathBuf::new(), wake_tx.clone(), Some(sources));
        app
    });

    let _key = SurfaceKey::Activity(room_id.clone());
    app.update(cx, |app, cx| {
        app.open_activity_surface(
            room_id.clone(),
            "tic_tac_toe".into(),
            ChannelId::from(1u64),
            cx,
        );
    });

    let deadline = Instant::now() + Duration::from_secs(15);
    let mut saw_frame = false;
    let mut saw_ready = false;
    while Instant::now() < deadline && !(saw_frame && saw_ready) {
        while let Ok(wake) = wake_rx.try_recv() {
            if let Wake::Web(web_wake) = wake {
                if let WebWake::Surface { event, .. } = &web_wake {
                    match event {
                        SurfaceEvent::FrameReady => saw_frame = true,
                        SurfaceEvent::Page(PageEvent::Bundle(UiMessage::Ready)) => saw_ready = true,
                        SurfaceEvent::Stopped(why) => {
                            panic!("surface stopped unexpectedly: {why:?}")
                        }
                        _ => {}
                    }
                }
                app.update(cx, |app, cx| app.handle_web_wake(web_wake, cx));
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }

    // Tear down helper cleanly before asserting so no child outlives the test.
    app.update(cx, |app, _| app.web.shutdown());
    assert!(saw_ready, "tic_tac_toe bundle never posted Ready");
    assert!(saw_frame, "CEF never delivered a FrameReady picture");
}

#[test]
fn expected_cef_version_is_a_single_path_segment() {
    assert!(!EXPECTED_CEF_VERSION.is_empty());
    assert_ne!(EXPECTED_CEF_VERSION, ".");
    assert_ne!(EXPECTED_CEF_VERSION, "..");
    assert!(!EXPECTED_CEF_VERSION.contains(['/', '\\', '\0']));
}

#[test]
fn discover_helper_prefers_env_then_versioned_cef_then_flat_then_dev() {
    struct TempDir(PathBuf);
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    fn touch(path: &Path) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, b"").unwrap();
    }

    let root = TempDir(std::env::temp_dir().join(format!(
        "pylon-discover-helper-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    )));
    let helper_name = helper_binary_name();
    let ver = "158.0.7";
    let app_dir = root.0.join("app");
    let exe = app_dir.join("pylon");
    let dev_debug = root
        .0
        .join("native")
        .join("web")
        .join("target")
        .join("debug")
        .join(helper_name);
    let dev_release = root
        .0
        .join("native")
        .join("web")
        .join("target")
        .join("release")
        .join(helper_name);
    let flat_cef = app_dir.join("cef").join(helper_name);
    let flat_beside = app_dir.join(helper_name);
    let versioned = app_dir.join("cef").join(ver).join(helper_name);
    let override_path = root.0.join("custom-helper");

    // 1. Nothing exists yet -> defaults to <exe_dir>/<helper>.
    assert_eq!(
        discover_helper_with(None, Some(&exe), None, ver, helper_name),
        flat_beside
    );

    // 2. Dev debug fallback.
    touch(&dev_debug);
    assert_eq!(
        discover_helper_with(None, Some(&exe), None, ver, helper_name),
        dev_debug
    );

    // 3. Dev release beats dev debug.
    touch(&dev_release);
    assert_eq!(
        discover_helper_with(None, Some(&exe), None, ver, helper_name),
        dev_release
    );

    // 4. Flat cef/ beats dev builds.
    touch(&flat_cef);
    assert_eq!(
        discover_helper_with(None, Some(&exe), None, ver, helper_name),
        flat_cef
    );

    // 5. Flat beside exe beats flat cef/.
    touch(&flat_beside);
    assert_eq!(
        discover_helper_with(None, Some(&exe), None, ver, helper_name),
        flat_beside
    );

    // 6. Versioned cef/<EXPECTED_CEF_VERSION>/<helper> beats flat fallbacks.
    touch(&versioned);
    assert_eq!(
        discover_helper_with(None, Some(&exe), None, ver, helper_name),
        versioned
    );

    // 7. Non-empty env override always wins, while an empty one is ignored.
    assert_eq!(
        discover_helper_with(Some(Path::new("")), Some(&exe), None, ver, helper_name),
        versioned
    );
    assert_eq!(
        discover_helper_with(Some(&override_path), Some(&exe), None, ver, helper_name),
        override_path
    );
}
