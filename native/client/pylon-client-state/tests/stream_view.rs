mod common;

use std::collections::BTreeSet;
use std::time::Duration;

use pylon_call_api::{ClientCommand, ClientEvent, TileKey, VideoSource, ViewRole, WatchState};
use pylon_client_state::stream_view::{
    FocusResolution, GRID_GAP, StreamPartition, Zoom, layout_uniform_tiles, partition_stream_view,
    preferred_tile_of, resolve_stream_focus, sort_tiles,
};
use pylon_client_state::{
    Action, HostChange, SettingsTab, TileVisualState, VideoState, WindowHost,
};

use common::{Harness, camera, id, live_share, remote_video, sample_directory, screen};

fn set(tiles: &[TileKey]) -> BTreeSet<TileKey> {
    tiles.iter().cloned().collect()
}

// ── Ported resolve_stream_focus cases ──────────────────────────────────────

#[test]
fn no_streams_means_nothing_to_focus_and_no_toggle() {
    let sel = screen(1);
    assert_eq!(
        resolve_stream_focus(&[], Some(&sel), &BTreeSet::new()),
        FocusResolution {
            focused: None,
            can_toggle_focus: false,
            can_unfocus: false,
        }
    );
    assert_eq!(
        resolve_stream_focus(&[], None, &BTreeSet::new()),
        FocusResolution {
            focused: None,
            can_toggle_focus: false,
            can_unfocus: false,
        }
    );
}

#[test]
fn sole_stream_is_always_focused_and_cannot_be_unfocused() {
    let a = screen(1);
    let gone = screen(99);
    for selected in [None, Some(&a), Some(&gone)] {
        assert_eq!(
            resolve_stream_focus(std::slice::from_ref(&a), selected, &BTreeSet::new()),
            FocusResolution {
                focused: Some(a.clone()),
                can_toggle_focus: false,
                can_unfocus: false,
            }
        );
    }
}

#[test]
fn with_several_streams_live_selection_is_focused() {
    let a = screen(1);
    let b = screen(2);
    assert_eq!(
        resolve_stream_focus(&[a, b.clone()], Some(&b), &BTreeSet::new()),
        FocusResolution {
            focused: Some(b),
            can_toggle_focus: true,
            can_unfocus: true,
        }
    );
}

#[test]
fn with_several_streams_and_no_selection_grid_shows() {
    let streams = [screen(1), screen(2)];
    assert_eq!(
        resolve_stream_focus(&streams, None, &BTreeSet::new()),
        FocusResolution {
            focused: None,
            can_toggle_focus: true,
            can_unfocus: false,
        }
    );
}

#[test]
fn selection_whose_stream_has_gone_falls_back_to_grid() {
    let streams = [screen(1), screen(2), screen(3)];
    let gone = screen(99);
    assert_eq!(
        resolve_stream_focus(&streams, Some(&gone), &BTreeSet::new()),
        FocusResolution {
            focused: None,
            can_toggle_focus: true,
            can_unfocus: false,
        }
    );
}

#[test]
fn camera_and_screen_of_same_client_are_separate_focus_tiles() {
    let a_screen = screen(1);
    let a_cam = camera(1);
    let b = screen(2);
    assert_eq!(
        resolve_stream_focus(
            &[a_screen.clone(), a_cam.clone()],
            Some(&a_cam),
            &BTreeSet::new()
        ),
        FocusResolution {
            focused: Some(a_cam.clone()),
            can_toggle_focus: true,
            can_unfocus: true,
        }
    );
    // With the camera gone, the client's screen share does not inherit the camera's selection.
    assert_eq!(
        resolve_stream_focus(&[a_screen, b], Some(&a_cam), &BTreeSet::new()),
        FocusResolution {
            focused: None,
            can_toggle_focus: true,
            can_unfocus: false,
        }
    );
}

#[test]
fn with_no_selection_only_watched_stream_is_automatically_focused_and_stays_so() {
    let streams = [screen(1), screen(2), screen(3)];
    let watched = set(&[screen(2)]);
    assert_eq!(
        resolve_stream_focus(&streams, None, &watched),
        FocusResolution {
            focused: Some(screen(2)),
            can_toggle_focus: true,
            can_unfocus: false,
        }
    );
    // Selecting it explicitly still cannot unfocus because unfocusing shows the same single tile.
    let b = screen(2);
    assert_eq!(
        resolve_stream_focus(&streams, Some(&b), &watched),
        FocusResolution {
            focused: Some(screen(2)),
            can_toggle_focus: true,
            can_unfocus: false,
        }
    );
}

#[test]
fn two_or_more_watched_streams_without_selection_form_a_grid() {
    let streams = [screen(1), screen(2), screen(3)];
    let watched = set(&[screen(1), screen(3)]);
    assert_eq!(
        resolve_stream_focus(&streams, None, &watched),
        FocusResolution {
            focused: None,
            can_toggle_focus: true,
            can_unfocus: false,
        }
    );
}

#[test]
fn explicit_selection_wins_over_only_watched_stream_and_can_be_unfocused() {
    let streams = [screen(1), screen(2), screen(3)];
    let a = screen(1);
    assert_eq!(
        resolve_stream_focus(&streams, Some(&a), &set(&[screen(2)])),
        FocusResolution {
            focused: Some(screen(1)),
            can_toggle_focus: true,
            can_unfocus: true,
        }
    );
    assert_eq!(
        resolve_stream_focus(&streams, Some(&a), &set(&[screen(2), screen(3)])),
        FocusResolution {
            focused: Some(screen(1)),
            can_toggle_focus: true,
            can_unfocus: true,
        }
    );
}

#[test]
fn focused_stream_among_several_watched_ones_can_be_unfocused() {
    let streams = [screen(1), screen(2), screen(3)];
    let a = screen(1);
    assert_eq!(
        resolve_stream_focus(&streams, Some(&a), &set(&[screen(1), screen(2)])),
        FocusResolution {
            focused: Some(screen(1)),
            can_toggle_focus: true,
            can_unfocus: true,
        }
    );
}

#[test]
fn focused_unwatched_stream_with_nothing_watched_unfocuses_to_placeholder_grid() {
    let streams = [screen(1), screen(2)];
    let a = screen(1);
    for watched in [BTreeSet::new(), set(&[screen(99)])] {
        assert_eq!(
            resolve_stream_focus(&streams, Some(&a), &watched),
            FocusResolution {
                focused: Some(screen(1)),
                can_toggle_focus: true,
                can_unfocus: true,
            }
        );
    }
}

#[test]
fn stale_watched_ids_for_gone_streams_are_not_counted() {
    let streams = [screen(1), screen(2)];
    assert_eq!(
        resolve_stream_focus(&streams, None, &set(&[screen(99), screen(1), camera(88)])),
        FocusResolution {
            focused: Some(screen(1)),
            can_toggle_focus: true,
            can_unfocus: false,
        }
    );
    assert_eq!(
        resolve_stream_focus(&streams, None, &set(&[screen(99)])),
        FocusResolution {
            focused: None,
            can_toggle_focus: true,
            can_unfocus: false,
        }
    );
    let a = screen(1);
    assert!(!resolve_stream_focus(&streams, Some(&a), &set(&[screen(99), screen(1)])).can_unfocus);
}

#[test]
fn sole_stream_stays_focused_whatever_is_watched() {
    let sole = [screen(1)];
    for watched in [BTreeSet::new(), set(&[screen(1)]), set(&[screen(99)])] {
        assert_eq!(
            resolve_stream_focus(&sole, None, &watched),
            FocusResolution {
                focused: Some(screen(1)),
                can_toggle_focus: false,
                can_unfocus: false,
            }
        );
    }
}

// ── Ported partition_stream_view cases ─────────────────────────────────────

#[test]
fn only_watched_stream_auto_focused_fills_main_area_alone() {
    let streams = [screen(1), screen(2), screen(3)];
    let watched = set(&[screen(2)]);
    let focus = resolve_stream_focus(&streams, None, &watched);
    let part = partition_stream_view(&streams, &watched, focus.focused.as_ref());
    assert_eq!(part.main, vec![screen(2)]);
    assert_eq!(part.strip, vec![screen(1), screen(3)]);
}

#[test]
fn nothing_focused_and_nothing_watched_places_all_streams_in_main_area() {
    let streams = [screen(1), screen(2), screen(3)];
    let part = partition_stream_view(&streams, &BTreeSet::new(), None);
    assert_eq!(part.main, streams);
    assert!(part.strip.is_empty());
}

#[test]
fn nothing_focused_splits_watched_into_main_and_rest_into_strip() {
    let streams = [screen(1), screen(2), screen(3), screen(4)];
    let watched = set(&[screen(4), screen(2)]);
    let part = partition_stream_view(&streams, &watched, None);
    assert_eq!(part.main, vec![screen(2), screen(4)]);
    assert_eq!(part.strip, vec![screen(1), screen(3)]);
}

#[test]
fn focused_stream_is_alone_in_main_area_watched_or_not() {
    let streams = [screen(1), screen(2), screen(3)];
    let b = screen(2);
    for watched in [BTreeSet::new(), set(&[screen(2)])] {
        let part = partition_stream_view(&streams, &watched, Some(&b));
        assert_eq!(part.main, vec![screen(2)]);
        assert_eq!(part.strip, vec![screen(1), screen(3)]);
    }
}

#[test]
fn with_focus_other_watched_streams_go_to_strip() {
    let streams = [screen(1), screen(2), screen(3), screen(4)];
    let watched = set(&[screen(1), screen(3)]);
    let c = screen(3);
    let part = partition_stream_view(&streams, &watched, Some(&c));
    assert_eq!(part.main, vec![screen(3)]);
    assert_eq!(part.strip, vec![screen(1), screen(2), screen(4)]);
}

#[test]
fn partition_preserves_order_and_covers_every_stream_once() {
    let streams = [screen(1), camera(2), screen(3), screen(4), screen(5)];
    let watched = set(&[screen(5), camera(2)]);
    let c = screen(3);
    for focused in [None, Some(&c)] {
        let part = partition_stream_view(&streams, &watched, focused);
        assert_eq!(part.main.len() + part.strip.len(), streams.len());
        let mut combined = [part.main.clone(), part.strip.clone()].concat();
        combined.sort();
        let mut expected = streams.to_vec();
        expected.sort();
        assert_eq!(combined, expected);
        for list in [&part.main, &part.strip] {
            let indices: Vec<usize> = list
                .iter()
                .map(|t| streams.iter().position(|s| s == t).unwrap())
                .collect();
            let mut sorted = indices.clone();
            sorted.sort();
            assert_eq!(indices, sorted);
        }
    }
}

#[test]
fn empty_streams_partition_to_nothing() {
    assert_eq!(
        partition_stream_view(&[], &BTreeSet::new(), None),
        StreamPartition {
            main: Vec::new(),
            strip: Vec::new(),
        }
    );
}

// ── Ported layout_uniform_tiles cases ──────────────────────────────────────

fn assert_layout_fits(width: f32, height: f32, count: usize, gap: f32) -> (f32, Vec<(f32, f32)>) {
    let layout = layout_uniform_tiles(width, height, count, gap);
    assert_eq!(layout.positions.len(), count);
    let h = layout.tile_width * 9.0 / 16.0;
    let eps = 1e-3;
    for p in &layout.positions {
        assert!(p.left >= -eps && p.top >= -eps, "starts inside: {p:?}");
        assert!(
            p.left + layout.tile_width <= width + eps,
            "right edge overflow in {width}x{height} n={count}"
        );
        assert!(
            p.top + h <= height + eps,
            "bottom edge overflow in {width}x{height} n={count}"
        );
    }
    for i in 0..layout.positions.len() {
        for j in (i + 1)..layout.positions.len() {
            let a = layout.positions[i];
            let b = layout.positions[j];
            let apart = (a.left - b.left).abs() >= layout.tile_width - eps
                || (a.top - b.top).abs() >= h - eps;
            assert!(apart, "tiles {i} and {j} overlap");
        }
    }
    (
        layout.tile_width,
        layout.positions.iter().map(|p| (p.left, p.top)).collect(),
    )
}

#[test]
fn single_tile_is_as_large_as_area_allows_and_centred() {
    let (tw, pos) = assert_layout_fits(1000.0, 400.0, 1, GRID_GAP);
    assert_eq!(tw, 711.0);
    assert_eq!(pos[0].0, ((1000.0 - 711.0) / 2.0_f32).floor());
    assert_eq!(pos[0].1, ((400.0 - 711.0 * 9.0 / 16.0) / 2.0_f32).floor());
}

#[test]
fn two_tiles_in_wide_area_share_one_row_centred() {
    let (tw, pos) = assert_layout_fits(1600.0, 500.0, 2, GRID_GAP);
    assert_eq!(pos[0].1, pos[1].1);
    assert_eq!(pos[1].0 - pos[0].0, tw + GRID_GAP);
    assert_eq!(pos[0].0, ((1600.0 - (2.0 * tw + GRID_GAP)) / 2.0).floor());
}

#[test]
fn two_tiles_in_tall_area_stack_in_one_column_centred() {
    let (tw, pos) = assert_layout_fits(500.0, 1600.0, 2, GRID_GAP);
    assert_eq!(pos[0].0, pos[1].0);
    assert_eq!(pos[0].0, ((500.0 - tw) / 2.0).floor());
    assert!(pos[1].1 > pos[0].1);
}

#[test]
fn partial_last_row_is_centred_under_full_rows() {
    let (tw, pos) = assert_layout_fits(700.0, 500.0, 3, GRID_GAP);
    assert_eq!(pos[0].1, pos[1].1);
    assert!(pos[2].1 > pos[0].1);
    assert_eq!(pos[0].0, ((700.0 - (2.0 * tw + GRID_GAP)) / 2.0).floor());
    assert_eq!(pos[2].0, ((700.0 - tw) / 2.0).floor());
}

#[test]
fn uniform_tiles_never_overflow_across_sizes_and_counts() {
    for (w, h) in [
        (1280.0, 720.0),
        (2247.6, 900.0),
        (333.0, 1200.0),
        (1200.0, 120.0),
        (400.0, 300.0),
    ] {
        for n in 1..=12 {
            assert_layout_fits(w, h, n, GRID_GAP);
        }
    }
}

#[test]
fn degenerate_layout_sizes_return_safe_zero_layout() {
    for (w, h) in [(0.0, 500.0), (500.0, 0.0), (f32::NAN, 500.0), (10.0, 10.0)] {
        let layout = layout_uniform_tiles(w, h, 3, GRID_GAP);
        assert_eq!(layout.tile_width, 0.0);
        assert_eq!(layout.positions.len(), 3);
        for p in layout.positions {
            assert_eq!((p.left, p.top), (0.0, 0.0));
        }
    }
    let zero = layout_uniform_tiles(500.0, 500.0, 0, GRID_GAP);
    assert_eq!(zero.tile_width, 0.0);
    assert!(zero.positions.is_empty());
}

// ── Ported streamTiles cases ───────────────────────────────────────────────

#[test]
fn preferred_tile_picks_screen_before_camera() {
    let tiles = [camera(1), screen(2), screen(1)];
    assert_eq!(preferred_tile_of(&tiles, &id(1)), Some(screen(1)));
    assert_eq!(
        preferred_tile_of(&[camera(1), screen(2)], &id(1)),
        Some(camera(1))
    );
    assert_eq!(preferred_tile_of(&[screen(2)], &id(1)), None);
}

#[test]
fn sort_tiles_places_remotes_before_self_and_screen_before_camera() {
    let me = id(1);
    let sorted = sort_tiles(&[screen(1), screen(2), camera(3)], Some(&me));
    assert_eq!(sorted, vec![screen(2), camera(3), screen(1)]);

    let grouped = sort_tiles(&[camera(2), screen(3), screen(2)], Some(&me));
    assert_eq!(grouped, vec![screen(2), camera(2), screen(3)]);

    let self_order = sort_tiles(&[camera(1), camera(2), screen(1)], Some(&me));
    assert_eq!(self_order, vec![camera(2), screen(1), camera(1)]);
}

// ── Integrated stage, view roles, own share focus, self preview, awake ────

#[test]
fn starting_own_share_or_camera_focuses_own_tile_once() {
    let mut h = Harness::new();
    h.sign_in_online(id(1), "example.com");
    h.event(ClientEvent::Directory(sample_directory()));
    h.connect_call(id(100));
    h.event(ClientEvent::Video(vec![remote_video(
        2,
        VideoSource::Screen,
        WatchState::Yes,
    )]));

    // Starting screen share transitions Off -> Live and focuses our own screen tile.
    h.event(ClientEvent::Share(live_share(Some(1), false)));
    assert_eq!(h.model.focus_resolution().focused, Some(screen(1)));

    // User focuses peer 2 instead; pausing our share (still Live -> Live) must NOT steal focus back.
    h.act(Action::FocusTile(screen(2)));
    assert_eq!(h.model.focus_resolution().focused, Some(screen(2)));
    h.event(ClientEvent::Share(live_share(Some(1), true)));
    assert_eq!(h.model.focus_resolution().focused, Some(screen(2)));

    // Starting our camera focuses our camera tile.
    h.event(ClientEvent::Camera(live_share(Some(2), false)));
    assert_eq!(h.model.focus_resolution().focused, Some(camera(1)));
}

#[test]
fn self_preview_hides_when_unseen_but_stays_live_on_window_blur() {
    let mut h = Harness::new();
    h.sign_in_online(id(1), "example.com");
    h.event(ClientEvent::Directory(sample_directory()));
    h.connect_call(id(100));
    h.act(Action::SelectStage);
    h.host(HostChange::Window(WindowHost {
        minimised: false,
        fullscreen: false,
        focused: true,
    }));

    // Live own share: role is Focused.
    let out = h.event(ClientEvent::Share(live_share(Some(1), false)));
    assert!(out.commands.iter().any(|c| matches!(
        c,
        ClientCommand::SetViewRoles(roles) if roles == &[(screen(1), ViewRole::Focused)]
    )));

    // Losing window focus does NOT hide the self preview.
    let out = h.host(HostChange::Window(WindowHost {
        minimised: false,
        fullscreen: false,
        focused: false,
    }));
    assert!(
        !out.commands
            .iter()
            .any(|c| matches!(c, ClientCommand::SetViewRoles(_)))
    );
    assert_eq!(h.model.laid_out(), vec![screen(1)]);

    // Minimising hides the self preview (empty SetViewRoles => Hidden).
    let out = h.host(HostChange::Window(WindowHost {
        minimised: true,
        fullscreen: false,
        focused: false,
    }));
    assert!(
        out.commands
            .iter()
            .any(|c| matches!(c, ClientCommand::SetViewRoles(roles) if roles.is_empty()))
    );
    assert!(h.model.laid_out().is_empty());

    // Restoring window restores preview role.
    let out = h.host(HostChange::Window(WindowHost {
        minimised: false,
        fullscreen: false,
        focused: true,
    }));
    assert!(out.commands.iter().any(|c| matches!(
        c,
        ClientCommand::SetViewRoles(roles) if roles == &[(screen(1), ViewRole::Focused)]
    )));

    // Opening Settings hides the preview; closing Settings restores it.
    let out = h.act(Action::OpenSettings(SettingsTab::Video));
    assert!(
        out.commands
            .iter()
            .any(|c| matches!(c, ClientCommand::SetViewRoles(roles) if roles.is_empty()))
    );
    let out = h.act(Action::CloseSettings);
    assert!(out.commands.iter().any(|c| matches!(
        c,
        ClientCommand::SetViewRoles(roles) if roles == &[(screen(1), ViewRole::Focused)]
    )));

    // Collapsing the strip when our own tile is in the strip hides its preview.
    h.event(ClientEvent::Video(vec![remote_video(
        2,
        VideoSource::Screen,
        WatchState::Yes,
    )]));
    h.act(Action::FocusTile(screen(2)));
    let out = h.act(Action::ToggleStripCollapsed);
    assert!(out.commands.iter().any(|c| matches!(
        c,
        ClientCommand::SetViewRoles(roles) if roles == &[(screen(2), ViewRole::Focused)]
    )));
    assert_eq!(h.model.laid_out(), vec![screen(2)]);
}

#[test]
fn view_roles_follow_focused_grid_and_thumbnail_and_only_send_on_change() {
    let mut h = Harness::new();
    h.sign_in_online(id(1), "example.com");
    h.event(ClientEvent::Directory(sample_directory()));
    h.connect_call(id(100));
    h.act(Action::SelectStage);

    // Two watched remote tiles -> Grid roles.
    let out = h.event(ClientEvent::Video(vec![
        remote_video(2, VideoSource::Screen, WatchState::Yes),
        remote_video(3, VideoSource::Screen, WatchState::Yes),
    ]));
    assert!(out.commands.iter().any(|c| matches!(
        c,
        ClientCommand::SetViewRoles(roles)
            if roles == &[(screen(2), ViewRole::Grid), (screen(3), ViewRole::Grid)]
    )));

    // Unrelated action that does not change layout emits no SetViewRoles.
    let out = h.act(Action::StagePointerMoved);
    assert!(
        !out.commands
            .iter()
            .any(|c| matches!(c, ClientCommand::SetViewRoles(_)))
    );

    // Focusing tile 2 makes 2 Focused and 3 Thumbnail.
    let out = h.act(Action::ClickTile(screen(2)));
    assert!(out.commands.iter().any(|c| matches!(
        c,
        ClientCommand::SetViewRoles(roles)
            if roles == &[(screen(2), ViewRole::Focused), (screen(3), ViewRole::Thumbnail)]
    )));

    // Clicking the focused tile again returns to Grid.
    let out = h.act(Action::ClickTile(screen(2)));
    assert!(out.commands.iter().any(|c| matches!(
        c,
        ClientCommand::SetViewRoles(roles)
            if roles == &[(screen(2), ViewRole::Grid), (screen(3), ViewRole::Grid)]
    )));
}

#[test]
fn keeps_display_awake_requires_call_unminimised_and_unpaused_received_picture() {
    let mut h = Harness::new();
    h.sign_in_online(id(1), "example.com");
    h.event(ClientEvent::Directory(sample_directory()));
    assert!(!h.model.keeps_display_awake());

    h.connect_call(id(100));
    h.act(Action::SelectStage);
    // Own share alone does NOT keep display awake (only received pictures count).
    h.event(ClientEvent::Share(live_share(Some(1), false)));
    assert!(!h.model.keeps_display_awake());

    // Unwatched remote tile does not keep display awake.
    h.event(ClientEvent::Video(vec![remote_video(
        2,
        VideoSource::Screen,
        WatchState::No,
    )]));
    assert!(!h.model.keeps_display_awake());

    // Watched remote tile receiving a sink keeps display awake.
    h.event(ClientEvent::Video(vec![remote_video(
        2,
        VideoSource::Screen,
        WatchState::Yes,
    )]));
    assert!(h.model.keeps_display_awake());

    // Pausing the remote tile stops keeping display awake.
    let mut paused = remote_video(2, VideoSource::Screen, WatchState::Yes);
    paused.paused = true;
    h.event(ClientEvent::Video(vec![paused]));
    assert!(!h.model.keeps_display_awake());

    // Resuming restores it, then minimising turns it off.
    h.event(ClientEvent::Video(vec![remote_video(
        2,
        VideoSource::Screen,
        WatchState::Yes,
    )]));
    assert!(h.model.keeps_display_awake());

    h.host(HostChange::Window(WindowHost {
        minimised: true,
        fullscreen: false,
        focused: false,
    }));
    assert!(!h.model.keeps_display_awake());

    // Restoring window and opening Settings turns it off (tile not laid out).
    h.host(HostChange::Window(WindowHost {
        minimised: false,
        fullscreen: false,
        focused: true,
    }));
    assert!(h.model.keeps_display_awake());
    h.act(Action::OpenSettings(SettingsTab::Audio));
    assert!(!h.model.keeps_display_awake());

    // Closing settings restores it; VideoState::SafeMode turns it off.
    h.act(Action::CloseSettings);
    assert!(h.model.keeps_display_awake());
    h.host(HostChange::Video(VideoState::SafeMode));
    assert!(!h.model.keeps_display_awake());
}

#[test]
fn tile_visual_states_cover_unwatched_loading_playing_paused_refused_failed_and_video_off() {
    let mut h = Harness::new();
    h.sign_in_online(id(1), "example.com");
    h.event(ClientEvent::Directory(sample_directory()));
    h.connect_call(id(100));

    // Unwatched
    h.event(ClientEvent::Video(vec![remote_video(
        2,
        VideoSource::Screen,
        WatchState::No,
    )]));
    assert_eq!(
        h.model.stage_tiles(h.now)[0].visual,
        TileVisualState::Unwatched
    );

    // Asked -> Waiting(false), then after 500 ms -> Waiting(true)
    h.event(ClientEvent::Video(vec![remote_video(
        2,
        VideoSource::Screen,
        WatchState::Asked,
    )]));
    assert_eq!(
        h.model.stage_tiles(h.now)[0].visual,
        TileVisualState::Waiting {
            show_loading: false
        }
    );
    h.advance(Duration::from_millis(500));
    h.tick();
    assert_eq!(
        h.model.stage_tiles(h.now)[0].visual,
        TileVisualState::Waiting { show_loading: true }
    );

    // Yes + PictureSize -> Playing
    h.event(ClientEvent::Video(vec![remote_video(
        2,
        VideoSource::Screen,
        WatchState::Yes,
    )]));
    h.host(HostChange::PictureSize(screen(2), (1920, 1080)));
    assert_eq!(
        h.model.stage_tiles(h.now)[0].visual,
        TileVisualState::Playing
    );

    // Paused
    let mut paused = remote_video(2, VideoSource::Screen, WatchState::Yes);
    paused.paused = true;
    h.event(ClientEvent::Video(vec![paused]));
    assert_eq!(
        h.model.stage_tiles(h.now)[0].visual,
        TileVisualState::Paused
    );

    // Refused & Failed
    h.event(ClientEvent::Video(vec![remote_video(
        2,
        VideoSource::Screen,
        WatchState::Refused("no permission".into()),
    )]));
    assert_eq!(
        h.model.stage_tiles(h.now)[0].visual,
        TileVisualState::Refused("no permission".into())
    );
    h.event(ClientEvent::Video(vec![remote_video(
        2,
        VideoSource::Screen,
        WatchState::Failed("decode error".into()),
    )]));
    assert_eq!(
        h.model.stage_tiles(h.now)[0].visual,
        TileVisualState::Failed("decode error".into())
    );

    // SafeMode / Off -> VideoOff
    h.host(HostChange::Video(VideoState::Off {
        reason: "no GPU".into(),
    }));
    assert_eq!(
        h.model.stage_tiles(h.now)[0].visual,
        TileVisualState::VideoOff
    );
}

#[test]
fn stopping_watch_clears_stale_picture_size_so_rewatching_waits_for_first_frame() {
    let mut h = Harness::new();
    h.sign_in_online(id(1), "example.com");
    h.event(ClientEvent::Directory(sample_directory()));
    h.connect_call(id(100));

    h.event(ClientEvent::Video(vec![remote_video(
        2,
        VideoSource::Screen,
        WatchState::Yes,
    )]));
    h.host(HostChange::PictureSize(screen(2), (1920, 1080)));
    assert_eq!(
        h.model.stage_tiles(h.now)[0].visual,
        TileVisualState::Playing
    );

    // Stop watching: sink is torn down and stale PictureSize is dropped.
    h.event(ClientEvent::Video(vec![remote_video(
        2,
        VideoSource::Screen,
        WatchState::No,
    )]));
    assert!(!h.model.host.video.sizes.contains_key(&screen(2)));
    assert_eq!(
        h.model.stage_tiles(h.now)[0].visual,
        TileVisualState::Unwatched
    );

    // Re-watching starts in Waiting until the new sink delivers a frame.
    h.event(ClientEvent::Video(vec![remote_video(
        2,
        VideoSource::Screen,
        WatchState::Yes,
    )]));
    assert_eq!(
        h.model.stage_tiles(h.now)[0].visual,
        TileVisualState::Waiting {
            show_loading: false
        }
    );
}

// ── Zoom ───────────────────────────────────────────────────────────────────

/// The zoom as the web client keeps it: a scale, and where in pixels of the tile the upper left
/// corner of the scaled picture is.
#[derive(Clone, Copy)]
struct Scaled {
    z: f64,
    x: f64,
    y: f64,
}

impl Scaled {
    /// Its wheel.
    fn wheel(self, closer: bool, (cx, cy): (f64, f64), (w, h): (f64, f64)) -> Scaled {
        let z = (self.z * if closer { 1.25 } else { 1.0 / 1.25 }).clamp(1.0, 8.0);
        if (z - 1.0).abs() < 1e-9 {
            return Scaled {
                z: 1.0,
                x: 0.0,
                y: 0.0,
            };
        }
        let s = z / self.z;
        Scaled {
            z,
            x: (cx - (cx - self.x) * s).clamp(w * (1.0 - z), 0.0),
            y: (cy - (cy - self.y) * s).clamp(h * (1.0 - z), 0.0),
        }
    }

    /// Its drag of the picture.
    fn drag(self, (dx, dy): (f64, f64), (w, h): (f64, f64)) -> Scaled {
        Scaled {
            z: self.z,
            x: (self.x + dx).clamp(w * (1.0 - self.z), 0.0),
            y: (self.y + dy).clamp(h * (1.0 - self.z), 0.0),
        }
    }

    /// Its press on the small map, at a share of the map's width and height.
    fn jump(self, (fx, fy): (f64, f64), (w, h): (f64, f64)) -> Scaled {
        let z = self.z;
        Scaled {
            z,
            x: (-(fx - 0.5 / z) * w * z).clamp(w * (1.0 - z), 0.0),
            y: (-(fy - 0.5 / z) * h * z).clamp(h * (1.0 - z), 0.0),
        }
    }

    /// The outline on its small map.
    fn outline(self, (w, h): (f64, f64)) -> (f64, f64, f64) {
        (-self.x / (w * self.z), -self.y / (h * self.z), 1.0 / self.z)
    }
}

#[track_caller]
fn same(zoom: Zoom, scaled: Scaled, tile: (f64, f64), case: &str) {
    let (x, y, size) = zoom.shown();
    let outline = scaled.outline(tile);
    for (ours, theirs) in [(x, outline.0), (y, outline.1), (size, outline.2)] {
        let off = (f64::from(ours) - theirs).abs();
        assert!(off < 1e-4, "{case}: {:?} and {outline:?}", zoom.shown());
    }
}

#[test]
fn the_wheel_a_drag_and_the_small_map_move_the_zoom_as_in_the_web_client() {
    enum Do {
        Closer(f64, f64),
        Back(f64, f64),
        /// In pixels of the tile.
        Drag(f64, f64),
        Jump(f64, f64),
    }
    use Do::{Back, Closer, Drag, Jump};
    let cases: [(&str, Vec<Do>); 9] = [
        ("one step at the middle", vec![Closer(0.5, 0.5)]),
        ("one step at a corner", vec![Closer(0.0, 1.0)]),
        (
            "several points",
            vec![Closer(0.2, 0.9), Closer(0.7, 0.1), Closer(0.5, 0.5)],
        ),
        (
            "back at another point, against an edge",
            vec![Closer(0.0, 0.0), Closer(0.0, 0.0), Back(1.0, 1.0)],
        ),
        (
            "back to the whole",
            vec![
                Closer(0.3, 0.3),
                Closer(0.3, 0.3),
                Back(0.9, 0.1),
                Back(0.5, 0.5),
            ],
        ),
        ("back from the whole", vec![Back(0.4, 0.4)]),
        (
            "to the most and once more",
            (0..12).map(|_| Closer(0.9, 0.25)).collect(),
        ),
        (
            "dragged, and past an edge",
            vec![
                Closer(0.5, 0.5),
                Closer(0.5, 0.5),
                Drag(-60.0, 25.0),
                Drag(5000.0, -5000.0),
                Drag(-10.0, 10.0),
            ],
        ),
        (
            "the small map, its corner and its middle",
            vec![
                Closer(0.1, 0.1),
                Closer(0.1, 0.1),
                Jump(0.6, 0.4),
                Jump(1.0, 0.0),
            ],
        ),
    ];
    for tile in [(1280.0, 720.0), (1033.6, 911.3), (300.0, 900.0)] {
        for (name, steps) in &cases {
            let mut zoom = Zoom::NONE;
            let mut scaled = Scaled {
                z: 1.0,
                x: 0.0,
                y: 0.0,
            };
            for step in steps {
                let at = |x: f64, y: f64| (x as f32, y as f32);
                let point = |x: f64, y: f64| (x * tile.0, y * tile.1);
                (zoom, scaled) = match *step {
                    Closer(x, y) => (
                        zoom.stepped(true, at(x, y)),
                        scaled.wheel(true, point(x, y), tile),
                    ),
                    Back(x, y) => (
                        zoom.stepped(false, at(x, y)),
                        scaled.wheel(false, point(x, y), tile),
                    ),
                    Drag(dx, dy) => {
                        let (x, y, size) = zoom.shown();
                        let by = |d: f64, side: f64| (d / side) as f32 * size;
                        (
                            zoom.moved_to(x - by(dx, tile.0), y - by(dy, tile.1)),
                            scaled.drag((dx, dy), tile),
                        )
                    }
                    Jump(x, y) => (
                        zoom.centered_on(x as f32, y as f32),
                        scaled.jump((x, y), tile),
                    ),
                };
                same(zoom, scaled, tile, name);
            }
        }
    }
}

#[test]
fn the_point_under_the_pointer_stays_while_no_edge_is_in_the_way() {
    let at = (0.4, 0.6);
    let under = |zoom: Zoom| {
        let (x, y, size) = zoom.shown();
        (x + at.0 * size, y + at.1 * size)
    };
    let mut zoom = Zoom::NONE;
    for closer in [true, true, true, false, true, true, false, false] {
        zoom = zoom.stepped(closer, at);
        let (x, y) = under(zoom);
        assert!(
            (x - at.0).abs() < 1e-5 && (y - at.1).abs() < 1e-5,
            "{zoom:?}"
        );
    }
}

#[test]
fn a_zoom_ends_at_eight_times_and_the_same_steps_back_end_at_the_whole() {
    let mut zoom = Zoom::NONE;
    for _ in 0..7 {
        zoom = zoom.stepped(true, (0.3, 0.8));
    }
    for _ in 0..7 {
        assert!(!zoom.is_none());
        zoom = zoom.stepped(false, (0.6, 0.1));
    }
    assert!(zoom.is_none(), "{zoom:?}");
    for _ in 0..30 {
        zoom = zoom.stepped(true, (1.0, 1.0));
    }
    assert_eq!(zoom.shown(), (0.875, 0.875, 0.125));
}
