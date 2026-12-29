//! The windows of activities and videos over the states of the fixtures, with the main window beside
//! them.

use std::time::{Duration, Instant};

use gpui::{Modifiers, TestAppContext, VisualTestContext, point, px};
use pylon_client_state::STAGE_CHROME_DURATION;

use super::*;
use crate::{app::close, fixture::apply_fixture, views::test_window};

const NOW: u64 = 1_700_000_000_000;

/// The main window with this in it, and the windows that were opened beside it by their titles.
struct Windows {
    app: Entity<ClientApp>,
    main: VisualTestContext,
}

impl Windows {
    fn open(preset: &str, cx: &mut TestAppContext) -> Self {
        let now = Instant::now();
        let mut model = ClientModel::new_at(now, NOW);
        apply_fixture(&mut model, preset, now, NOW).unwrap();
        let window = test_window::open(model, cx);
        let (app, main) = (window.app.clone(), window.cx.clone());
        // Any change will do: the windows are opened with it.
        app.update(cx, |app, cx| {
            app.act(Action::CloseMenu, cx);
        });
        cx.run_until_parked();
        Self { app, main }
    }

    fn titled(&self, title: &str, cx: &TestAppContext) -> Option<VisualTestContext> {
        let mut windows = cx.windows().into_iter();
        windows.find_map(|window| {
            let window = VisualTestContext::from_window(window, cx);
            (window.window_title().as_deref() == Some(title)).then_some(window)
        })
    }

    fn model<R>(&self, cx: &TestAppContext, read: impl FnOnce(&ClientModel) -> R) -> R {
        self.app.read_with(cx, |app, _| read(app.model()))
    }
}

fn click(window: &mut VisualTestContext, selector: &'static str) {
    let at = window.debug_bounds(selector);
    let at = at.unwrap_or_else(|| panic!("no {selector}")).center();
    window.simulate_mouse_move(at, None, Modifiers::default());
    window.simulate_click(at, Modifiers::default());
    window.run_until_parked();
}

fn moves(window: &mut VisualTestContext, x: f32) {
    window.simulate_mouse_move(point(px(x), px(300.0)), None, Modifiers::default());
    window.run_until_parked();
}

fn is_fullscreen(window: &mut VisualTestContext) -> bool {
    window.update(|window, _| window.is_fullscreen())
}

#[gpui::test]
fn an_activity_has_a_window_with_its_name_and_goes_back_to_its_tab(cx: &mut TestAppContext) {
    let mut all = Windows::open("activity-popped-out", cx);
    let mut chess = all.titled("Chess", cx).expect("its window");
    assert!(all.main.debug_bounds("activity-popped-out").is_some());
    assert!(all.main.debug_bounds("activity-slot").is_none());
    let slot = chess.debug_bounds("activity-slot").expect("its place");
    let bar = chess.debug_bounds("activity-bar").expect("its bar");
    assert_eq!(slot.top(), bar.bottom());
    assert_eq!(slot.size.width, bar.size.width);
    assert!(chess.debug_bounds("activity-pop-out").is_none());
    // We did not open this one.
    assert!(chess.debug_bounds("activity-end").is_none());

    click(&mut chess, "activity-bring-back");
    assert!(all.titled("Chess", cx).is_none());
    assert!(all.main.debug_bounds("activity-slot").is_some());
    assert_eq!(all.model(cx, |m| m.activities.sessions().len()), 1);
}

#[gpui::test]
fn the_tab_brings_the_window_to_the_front_and_takes_it_back(cx: &mut TestAppContext) {
    let mut all = Windows::open("activity-popped-out", cx);
    let mut chess = all.titled("Chess", cx).unwrap();
    all.main.update(|window, _| window.activate_window());
    cx.run_until_parked();
    assert!(!chess.update(|window, _| window.is_window_active()));
    click(&mut all.main, "activity-focus-window");
    assert!(chess.update(|window, _| window.is_window_active()));
    click(&mut all.main, "activity-bring-back");
    assert!(all.titled("Chess", cx).is_none());
}

#[gpui::test]
fn each_activity_and_video_has_its_own_window(cx: &mut TestAppContext) {
    let mut all = Windows::open("activity-windows", cx);
    assert_eq!(cx.windows().len(), 4);
    assert!(all.titled("Chess", cx).is_some() && all.titled("Whiteboard", cx).is_some());
    let title = all.model(cx, |m| {
        let mut ids = m.activities.popouts().keys();
        let titles = ids.find_map(|&id| {
            let popout = &m.activities.popouts()[&id];
            matches!(popout.target, PopoutTarget::YouTube { .. }).then(|| title_of(m, id))
        });
        titles.flatten().unwrap()
    });
    let mut video = all.titled(&title, cx).expect("the video's window");
    let slot = video.debug_bounds("player-slot").expect("the player");
    let room = video.update(|window, _| window.viewport_size());
    assert_eq!(slot.size, room, "to the edges");
    let picture = video.debug_bounds("player-picture").unwrap();
    let ratio = f32::from(picture.size.width) / f32::from(picture.size.height);
    assert!((ratio - 16.0 / 9.0).abs() < 0.01, "{picture:?}");
    assert_eq!(
        (picture.size.width, picture.center()),
        (room.width, slot.center())
    );

    moves(&mut video, 200.0);
    assert!(video.debug_bounds("player-pop-out").is_none());
    click(&mut video, "player-close");
    assert!(all.titled(&title, cx).is_none());
    assert_eq!(all.model(cx, |m| m.activities.popouts().len()), 2);
    assert!(all.main.debug_bounds("embed-player").is_none());
}

#[gpui::test]
fn whether_to_end_an_activity_is_asked_in_the_window_it_was_pressed_in(cx: &mut TestAppContext) {
    let mut all = Windows::open("activity-windows", cx);
    let mut board = all.titled("Whiteboard", cx).unwrap();
    click(&mut board, "activity-end");
    assert!(board.debug_bounds("confirm-ok").is_some());
    assert!(all.main.debug_bounds("confirm-ok").is_none());
    let mut chess = all.titled("Chess", cx).unwrap();
    assert!(chess.debug_bounds("confirm-ok").is_none());
    board.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(all.model(cx, |m| m.ui.confirm.is_none()));

    // With its window gone the question is the main window's.
    click(&mut board, "activity-end");
    close(board.update(|window, _| window.window_handle()), cx);
    assert!(all.titled("Whiteboard", cx).is_none());
    assert!(all.main.debug_bounds("confirm-ok").is_some());
    click(&mut all.main, "confirm-cancel");

    // Asked in the main window about one with a window: there.
    let room = all.model(cx, |m| {
        let mut rooms = m.activities.rooms().iter();
        rooms
            .find(|r| r.activity_id == "whiteboard")
            .unwrap()
            .id
            .clone()
    });
    for action in [
        ActivityAction::PopOut(room.clone()),
        ActivityAction::AskEnd(room),
    ] {
        all.app
            .update(cx, |app, cx| app.act(Action::Activity(action), cx));
        cx.run_until_parked();
    }
    assert!(all.main.debug_bounds("confirm-ok").is_some());
}

#[gpui::test]
fn a_window_follows_the_model_into_fullscreen_and_out_of_it(cx: &mut TestAppContext) {
    let mut all = Windows::open("activity-popped-out-fullscreen", cx);
    let mut watch = all.titled("Watch Together", cx).unwrap();
    assert!(is_fullscreen(&mut watch) && !is_fullscreen(&mut all.main));
    let fills = |m: &ClientModel| {
        let id = *m.activities.popouts().keys().next().unwrap();
        m.activities.fullscreen(HostWindow::Popout(id)).is_some()
    };
    watch.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(!is_fullscreen(&mut watch) && !all.model(cx, fills));
    watch.simulate_keystrokes("f11");
    cx.run_until_parked();
    assert!(is_fullscreen(&mut watch) && all.model(cx, fills));
    // By a shortcut of the desktop: the model hears of it, and the window is left as it is.
    for on in [false, true] {
        watch.update(|window, _| {
            window.toggle_fullscreen();
            window.refresh();
        });
        cx.run_until_parked();
        assert_eq!((is_fullscreen(&mut watch), all.model(cx, fills)), (on, on));
    }
    assert!(!all.model(cx, |m| m.wants_fullscreen()));
}

#[gpui::test]
fn controls_over_a_player_go_once_the_pointer_rests(cx: &mut TestAppContext) {
    let all = Windows::open("activity-popped-out-fullscreen", cx);
    let mut watch = all.titled("Watch Together", cx).unwrap();
    let shown = |watch: &mut VisualTestContext| {
        watch.update(|window, _| window.refresh());
        watch.run_until_parked();
        watch.debug_bounds("activity-controls-over").is_some()
    };
    assert!(!shown(&mut watch));
    moves(&mut watch, 200.0);
    assert!(shown(&mut watch));
    let short = Duration::from_millis(100);
    cx.executor().advance_clock(STAGE_CHROME_DURATION - short);
    moves(&mut watch, 210.0);
    cx.executor().advance_clock(STAGE_CHROME_DURATION - short);
    assert!(shown(&mut watch), "it moved in the meantime");
    cx.executor().advance_clock(short * 2);
    assert!(!shown(&mut watch));
}

#[gpui::test]
fn what_fills_the_main_window_is_over_the_panes_and_under_what_is_opened(cx: &mut TestAppContext) {
    for (preset, slot) in [
        ("activity-fullscreen", "activity-slot"),
        ("activity-fullscreen-player", "activity-slot"),
        ("activity-player-fullscreen", "player-slot"),
    ] {
        let mut all = Windows::open(preset, cx);
        assert!(is_fullscreen(&mut all.main), "{preset}");
        assert!(all.main.debug_bounds("activity-alone").is_some());
        assert!(all.main.debug_bounds("rail").is_none(), "{preset}");
        assert!(all.main.debug_bounds(slot).is_some(), "{preset}");
        all.main.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(!is_fullscreen(&mut all.main), "{preset}");
        assert!(all.main.debug_bounds("rail").is_some(), "{preset}");
        assert!(all.main.debug_bounds(slot).is_some(), "in its place again");
    }
    let mut all = Windows::open("activity-fullscreen", cx);
    click(&mut all.main, "activity-end");
    assert!(all.main.debug_bounds("confirm-ok").is_some());
    click(&mut all.main, "confirm-cancel");
    click(&mut all.main, "activity-pop-out");
    assert!(!is_fullscreen(&mut all.main), "there is nothing to fill it");
    assert!(all.titled("Whiteboard", cx).is_some());
}
