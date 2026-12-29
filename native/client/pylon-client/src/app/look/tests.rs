use std::{sync::Arc, time::Instant};

use gpui::{Bounds, Pixels, Point, Quad, TestAppContext, point, px, size};
use pylon_call_api::ClientEvent;
use pylon_client_state::{Action, ClientModel, TabAction, chat::layout::Side};

use super::{super::Wake, *};
use crate::{
    fixture::{PRESETS, apply_fixture},
    views::test_window::{
        DM_MIA, GENERAL, MIA, TestWindow, chat, connected, id_of, join, open, watch,
    },
};

const START_MS: u64 = 1_700_000_000_000;

/// Leaves the thread with the look every other test starts from.
struct LookAfter;

impl Drop for LookAfter {
    fn drop(&mut self) {
        theme::set_look(Look::DEFAULT);
        set_see_through_change(SeeThroughChange::on(cfg!(windows)));
    }
}

/// A preset in a look, as the program starts in it.
fn start<'a>(
    preset: &str,
    appearance: AppearanceSettings,
    cx: &'a mut TestAppContext,
) -> TestWindow<'a> {
    let now = Instant::now();
    let mut model = ClientModel::new_at(now, START_MS);
    apply_fixture(&mut model, preset, now, START_MS).unwrap();
    let mut settings = (*model.core.settings).clone();
    settings.appearance = appearance;
    settings.motion.enabled = false;
    let _ = model.event(ClientEvent::Settings(Arc::new(settings)), now);
    theme::set_look(look_of(&appearance));
    let w = open(model, cx);
    // Tiles get their numbers with the first news, which a call core has every second.
    w.app.update(w.cx, |app, cx| {
        app.process_wake_batch(vec![Wake::Core(ClientEvent::Heartbeat)], cx);
    });
    w.cx.run_until_parked();
    w
}

/// Changes the settings while the window is there.
fn change(w: &mut TestWindow<'_>, appearance: AppearanceSettings) {
    w.app.update(w.cx, |app, cx| {
        let mut settings = (*app.model.core.settings).clone();
        settings.appearance = appearance;
        let event = ClientEvent::Settings(Arc::new(settings));
        app.process_wake_batch(vec![Wake::Core(event)], cx);
    });
    w.cx.run_until_parked();
}

/// Takes the window away, so that the next change does not draw it again.
fn close(w: TestWindow<'_>) {
    w.cx.update(|window, _| window.remove_window());
    w.cx.run_until_parked();
}

/// Draws once more: what was measured in one frame can be drawn in the next, as a scrollbar is.
fn draw_again(w: &mut TestWindow<'_>) {
    w.cx.update(|window, _| window.refresh());
    w.cx.run_until_parked();
}

/// Every quad and every line under or through letters: where it is and what colours it has.
fn painted(w: &mut TestWindow<'_>) -> Vec<String> {
    w.cx.update(|window, _| {
        let quads = window.painted_quads().into_iter().map(|quad| {
            format!(
                "{:?} {:?} {:?} {:?}",
                quad.bounds, quad.background, quad.border_color, quad.corner_radii
            )
        });
        let lines = window.painted_underlines().into_iter();
        let lines = lines.map(|line| format!("{:?} {:?}", line.bounds, line.color));
        quads.chain(lines).collect()
    })
}

fn in_theme(theme: ThemeId) -> AppearanceSettings {
    AppearanceSettings {
        theme,
        ..AppearanceSettings::default()
    }
}

/// Asks one thing of a preset: it looks the same whenever it is opened, so nothing the clock or a
/// timer changes may move or resize a box in it. Motion is off here, and the look a preset chooses is
/// replaced. One that cannot stand still is named among those that are skipped, with the reason.
#[gpui::test]
fn after_a_change_of_theme_every_preset_is_painted_as_if_it_had_started_in_it(
    cx: &mut TestAppContext,
) {
    let _after = LookAfter;
    // The same view as in `picture`, with pictures so large that they take most of a minute.
    let skipped = ["picture-loading", "picture-over-16mb", "picture-4096"];
    for preset in PRESETS.iter().filter(|it| !skipped.contains(&it.name)) {
        let mut w = start(preset.name, in_theme(ThemeId::Studio), cx);
        let studio = painted(&mut w);
        change(&mut w, in_theme(ThemeId::Daylight));
        draw_again(&mut w);
        let changed = painted(&mut w);
        close(w);
        let mut w = start(preset.name, in_theme(ThemeId::Daylight), cx);
        draw_again(&mut w);
        draw_again(&mut w);
        let started = painted(&mut w);
        close(w);
        assert_ne!(changed, studio, "{}", preset.name);
        let other: Vec<_> = changed
            .iter()
            .zip(&started)
            .filter(|(a, b)| a != b)
            .collect();
        assert!(other.is_empty(), "{}: {other:#?}", preset.name);
        assert_eq!(changed.len(), started.len(), "{}", preset.name);
    }
}

/// Whether a box with round corners covers a point.
fn covers(from: (f32, f32), to: (f32, f32), radii: [f32; 4], (x, y): (f32, f32)) -> bool {
    if x < from.0 || y < from.1 || x >= to.0 || y >= to.1 {
        return false;
    }
    let (left, top) = (x - from.0, y - from.1);
    let (right, bottom) = (to.0 - x, to.1 - y);
    let corners = [(left, top), (right, top), (right, bottom), (left, bottom)];
    corners.into_iter().zip(radii).all(|((dx, dy), radius)| {
        dx >= radius || dy >= radius || (radius - dx).hypot(radius - dy) <= radius
    })
}

/// How solid a quad is at a point: its frame, its inside, or nothing beyond its round corners.
fn alpha_at(quad: &Quad, at: (f32, f32)) -> f32 {
    let (b, w, r) = (&quad.bounds, &quad.border_widths, &quad.corner_radii);
    let from = (b.origin.x.0, b.origin.y.0);
    let to = (from.0 + b.size.width.0, from.1 + b.size.height.0);
    let radii = [
        r.top_left.0,
        r.top_right.0,
        r.bottom_right.0,
        r.bottom_left.0,
    ];
    if !covers(from, to, radii, at) {
        return 0.0;
    }
    let within = covers(
        (from.0 + w.left.0, from.1 + w.top.0),
        (to.0 - w.right.0, to.1 - w.bottom.0),
        radii.map(|radius| (radius - w.top.0).max(0.0)),
        at,
    );
    let inside = quad.background.as_solid().map_or(1.0, |color| color.a);
    if within {
        inside
    } else {
        1.0 - (1.0 - inside) * (1.0 - quad.border_color.a)
    }
}

/// How much of the desktop is left to see at a point of the window.
fn left_at(quads: &[Quad], scale: f32, at: Point<Pixels>) -> f32 {
    let scaled = at.scale(scale);
    quads
        .iter()
        .filter(|quad| quad.content_mask.bounds.contains(&scaled))
        .map(|quad| alpha_at(quad, (scaled.x.0, scaled.y.0)))
        .fold(1.0, |left, alpha| left * (1.0 - alpha))
}

/// The same for points all over `area`, with the points.
fn left_in(w: &mut TestWindow<'_>, area: Bounds<Pixels>) -> Vec<(Point<Pixels>, f32)> {
    let (quads, scale) =
        w.cx.update(|window, _| (window.painted_quads(), window.scale_factor()));
    let along = |from: Pixels, to: Pixels| {
        let count = (f32::from(to - from) / 9.0) as usize;
        (0..count).map(move |n| from + px(4.5 + 9.0 * n as f32))
    };
    along(area.left(), area.right())
        .flat_map(|x| along(area.top(), area.bottom()).map(move |y| point(x, y)))
        .map(|at| (at, left_at(&quads, scale, at)))
        .collect()
}

const HALF: AppearanceSettings = AppearanceSettings {
    theme: ThemeId::Studio,
    transparent: true,
    opacity: 50,
    gradients: true,
    shadows: true,
    group_tags: true,
    group_icons: true,
    font: UiFont::Inter,
};

fn whole(w: &mut TestWindow<'_>) -> Bounds<Pixels> {
    let size = w.cx.update(|window, _| window.viewport_size());
    Bounds::new(Point::default(), size)
}

#[gpui::test]
fn no_place_shows_more_of_the_desktop_than_the_settings_say(cx: &mut TestAppContext) {
    let _after = LookAfter;
    for preset in [
        "sign-in",
        "bookmarks",
        "after-crashes",
        "channels",
        "reconnecting",
        "sidebar-right",
        "safe-mode",
        "in-call",
        "dm-call",
        "settings-appearance",
        "chat-busy",
        "chat-split",
        "chat-empty",
        "chat-failed",
        "files-kinds",
        "profile",
        "traffic",
        "poll-dialog",
    ] {
        let mut w = start(preset, HALF, cx);
        let area = whole(&mut w);
        let points = left_in(&mut w, area);
        assert!(points.len() > 10_000);
        // Outside the round corners of the canvas there is the window's ground and no other.
        let card = w.bounds("main-canvas-card").unwrap();
        let (x, y) = ([card.left(), card.right()], [card.top(), card.bottom()]);
        for (x, y) in x.into_iter().flat_map(|x| y.map(|y| (x, y))) {
            let into = |edge: Pixels, middle| edge + px(if edge < middle { 1.5 } else { -1.5 });
            let at = point(into(x, card.center().x), into(y, card.center().y));
            let (quads, scale) =
                w.cx.update(|window, _| (window.painted_quads(), window.scale_factor()));
            let left = left_at(&quads, scale, at);
            assert!(left < 0.501, "{preset}: {left} at {at:?}");
            // The others may have a dialog's shade over them.
            if ["channels", "chat-busy", "settings-appearance"].contains(&preset) {
                assert!(left > 0.499, "{preset}: {left} at {at:?}");
            }
        }
        for (at, left) in points {
            assert!(left < 0.501, "{preset}: {left} at {at:?}");
        }
        close(w);
    }
}

#[gpui::test]
fn the_window_and_the_canvas_let_the_desktop_through_and_a_dialog_does_not(
    cx: &mut TestAppContext,
) {
    let _after = LookAfter;
    // The change back to see-through in a running window is what this looks at: where the system
    // asks for a restart for it, the window would stay solid.
    set_see_through_change(SeeThroughChange::on(false));
    let left = |w: &mut TestWindow<'_>, at| {
        let area = Bounds::centered_at(at, size(px(10.0), px(10.0)));
        left_in(w, area)[0].1
    };
    let near = |a: f32, b: f32| (a - b).abs() < 0.001;
    let mut w = start("chat-empty", HALF, cx);
    let header = w.at("window-header");
    assert!(near(left(&mut w, header), 0.5));
    // The canvas lies on the window's ground.
    let canvas = w.bounds("chat-ground").unwrap();
    let canvas = point(canvas.right() - px(40.0), canvas.top() + px(40.0));
    assert!(near(left(&mut w, canvas), 0.25));

    // It changes at once, there and back.
    change(&mut w, AppearanceSettings::default());
    assert!(near(left(&mut w, header), 0.0) && near(left(&mut w, canvas), 0.0));
    change(&mut w, HALF);
    assert!(near(left(&mut w, header), 0.5) && near(left(&mut w, canvas), 0.25));
    close(w);

    let mut w = start("poll-dialog", HALF, cx);
    let area = w.bounds("poll-dialog").unwrap();
    assert!(left_in(&mut w, area).iter().all(|(_, left)| *left == 0.0));
}

/// Everything of `area` that is not under a picture is solid.
fn solid_beside_the_pictures(w: &mut TestWindow<'_>, area: Bounds<Pixels>) {
    let tile = w.bounds(&format!("stage-tile-{MIA}-screen")).unwrap();
    let mut beside = 0;
    for (at, left) in left_in(w, area) {
        if !tile.contains(&at) {
            assert_eq!(left, 0.0, "at {at:?}");
            beside += 1;
        }
    }
    assert!(beside > 500, "{beside}");
}

/// In a call in `channel` with mia's screen, half see-through.
fn watching(channel: u64, cx: &mut TestAppContext) -> TestWindow<'_> {
    let mut model = connected();
    join(&mut model, channel);
    watch(&mut model, &[MIA]);
    let mut settings = (*model.core.settings).clone();
    settings.appearance = HALF;
    settings.interface.call_bar_expanded = true;
    let _ = model.event(ClientEvent::Settings(Arc::new(settings)), Instant::now());
    theme::set_look(look_of(&HALF));
    open(model, cx)
}

#[gpui::test]
fn the_pane_with_the_stage_is_solid_and_the_one_beside_it_is_not(cx: &mut TestAppContext) {
    let _after = LookAfter;
    let mut w = watching(GENERAL, cx);
    w.act(Action::SelectStage);
    assert!(w.shows("stage-in-pane"));
    let stage = w.pane_ids()[0];
    let area = w.bounds(&format!("pane-{}", stage.0)).unwrap();
    solid_beside_the_pictures(&mut w, area);
    let rail = w.bounds("rail").unwrap();
    assert!(left_in(&mut w, rail).iter().any(|(_, left)| *left > 0.49));

    let tab = w.tab_of(&chat(GENERAL));
    w.tab(TabAction::Split {
        tab,
        side: Side::Right,
    });
    let panes = w.pane_ids();
    let other = *panes.iter().find(|pane| **pane != stage).unwrap();
    let area = w.bounds(&format!("pane-{}", stage.0)).unwrap();
    solid_beside_the_pictures(&mut w, area);
    let area = w.bounds(&format!("pane-{}", other.0)).unwrap();
    let lefts = left_in(&mut w, area);
    assert!(lefts.iter().all(|(_, left)| *left < 0.251));
    assert!(lefts.iter().any(|(_, left)| *left > 0.249));
}

#[gpui::test]
fn the_chat_whose_call_bar_holds_the_stage_is_solid(cx: &mut TestAppContext) {
    let _after = LookAfter;
    let mut w = watching(DM_MIA, cx);
    w.tab(TabAction::OpenChat(id_of(DM_MIA)));
    assert!(w.shows("stage-in-call-bar"));
    let pane = w.pane_ids()[0];
    let area = w.bounds(&format!("pane-{}", pane.0)).unwrap();
    solid_beside_the_pictures(&mut w, area);
}

#[test]
fn the_system_blurs_what_is_behind_only_while_something_of_it_shows() {
    let of = |transparent| {
        behind(&look_of(&AppearanceSettings {
            transparent,
            ..AppearanceSettings::default()
        }))
    };
    assert_eq!(of(true), WindowBackgroundAppearance::Blurred);
    assert_eq!(of(false), WindowBackgroundAppearance::Transparent);
}

#[test]
fn on_windows_a_solid_window_waits_to_be_see_through_and_every_other_change_comes_at_once() {
    let solid = Look::DEFAULT;
    let through = |opacity| Look {
        opacity: Some(opacity),
        ..Look::DEFAULT
    };
    let (linux, windows) = (SeeThroughChange::on(false), SeeThroughChange::on(true));
    for (wanted, drawn) in [
        (through(50), solid),
        (solid, through(50)),
        (through(50), through(80)),
    ] {
        assert_eq!(linux.applied(wanted, drawn), wanted);
        assert!(!linux.waits(wanted, drawn));
        let waits = drawn == solid;
        assert_eq!(windows.waits(wanted, drawn), waits);
        let applied = windows.applied(wanted, drawn);
        assert_eq!(applied, if waits { solid } else { wanted });
    }

    // What else the same change says comes at once.
    let light = Look {
        theme: Theme::Daylight,
        shadows: false,
        ..through(50)
    };
    assert_eq!(
        windows.applied(light, solid),
        Look {
            opacity: None,
            ..light
        }
    );
}

/// The appearance page of a window that is `transparent` or not, on a system with this rule.
fn appearance_page<'a>(
    windows: bool,
    transparent: bool,
    cx: &'a mut TestAppContext,
) -> TestWindow<'a> {
    set_see_through_change(SeeThroughChange::on(windows));
    let appearance = AppearanceSettings {
        transparent,
        ..HALF
    };
    start("settings-appearance", appearance, cx)
}

const NOTICE: &str = "settings-restart-notice";

#[gpui::test]
fn where_a_restart_is_needed_the_window_stays_solid_and_the_page_says_so_until_it_is_taken_back(
    cx: &mut TestAppContext,
) {
    let _after = LookAfter;
    let off = AppearanceSettings {
        transparent: false,
        ..HALF
    };
    // One that is see-through from the start becomes solid at once, and is then like any other.
    let mut w = appearance_page(true, true, cx);
    assert_eq!(theme::look().opacity, Some(50));
    assert!(!w.shows(NOTICE));
    change(&mut w, off);
    assert_eq!(theme::look().opacity, None);
    assert!(!w.shows(NOTICE));

    let solid = theme::look();
    change(&mut w, HALF);
    assert!(w.model(|m| m.core.settings.appearance.transparent));
    assert_eq!(theme::look(), solid);
    assert!(w.shows(NOTICE) && w.shows("settings-opacity"));

    // Another theme comes at once meanwhile, and the notice stays.
    change(
        &mut w,
        AppearanceSettings {
            theme: ThemeId::Terra,
            ..HALF
        },
    );
    assert_eq!(
        theme::look(),
        Look {
            theme: Theme::Terra,
            ..solid
        }
    );
    assert!(w.shows(NOTICE));

    change(&mut w, off);
    assert_eq!(theme::look(), solid);
    assert!(!w.shows(NOTICE));
}

#[gpui::test]
fn where_no_restart_is_needed_the_window_changes_at_once_and_the_page_asks_for_none(
    cx: &mut TestAppContext,
) {
    let _after = LookAfter;
    let mut w = appearance_page(false, false, cx);
    for transparent in [true, false] {
        change(
            &mut w,
            AppearanceSettings {
                transparent,
                ..HALF
            },
        );
        assert_eq!(theme::look().opacity, transparent.then_some(50));
        assert!(!w.shows(NOTICE));
    }
}

#[gpui::test]
fn the_restart_beside_the_notice_ends_the_program_with_the_status_that_starts_it_again(
    cx: &mut TestAppContext,
) {
    let _after = LookAfter;
    let mut w = appearance_page(true, false, cx);
    change(&mut w, HALF);
    let status = |w: &TestWindow<'_>| {
        w.app.read_with(&*w.cx, |app, _| {
            app.exit_code.load(std::sync::atomic::Ordering::Acquire)
        })
    };
    assert_eq!(status(&w), 0);
    w.click("settings-restart");
    assert_eq!(status(&w), super::super::RESTART_NORMAL_EXIT_CODE);
}
