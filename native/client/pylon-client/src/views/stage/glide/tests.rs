use std::time::Duration;

use gpui::{Context, Modifiers, Render, TestAppContext, VisualTestContext, div, prelude::*};
use pylon_client_state::{Action, ClientModel};
use pylon_ui::motion::{EASE, MotionSwitches, set_motion};
use pylon_video_layer::{TileId, TilePlacement};

use super::*;
use crate::{
    stage_hole::Pictures,
    views::{
        stage::{StageInner, snapshot_from_model},
        test_window::{ANA, GENERAL, MIA, connected, join, screen_of, watch},
        tile::{FADE, tile_element_id},
    },
};

const BEN: u64 = 4;
const EVERYBODY: [u64; 3] = [MIA, ANA, BEN];

/// In the place of the video layer: every tile has a picture, and where it was put last is kept.
#[derive(Default)]
struct StandIn(RefCell<BTreeMap<TileId, TilePlacement>>);

impl Pictures for StandIn {
    fn place(&self, tile: TileId, placement: TilePlacement) {
        self.0.borrow_mut().insert(tile, placement);
    }

    fn size_of(&self, _: TileId) -> Option<(u32, u32)> {
        Some((1920, 1080))
    }

    fn commit_deferred(&self) {}
}

struct Stage {
    model: Rc<RefCell<ClientModel>>,
    inner: StageInner,
    layer: Rc<StandIn>,
    /// Something else is in front.
    away: bool,
}

impl Stage {
    fn act(&self, action: Action) {
        let _ = self
            .model
            .borrow_mut()
            .act(action, std::time::Instant::now());
    }
}

impl Render for Stage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.away {
            return div().size_full();
        }
        let snap = snapshot_from_model(
            &self.model.borrow(),
            false,
            false,
            std::time::Instant::now(),
            |tile| tile.client.as_str().parse().ok().map(TileId),
            |_| None,
            Some(Rc::clone(&self.layer) as Rc<dyn Pictures>),
        );
        let view = cx.weak_entity();
        let resized = move |_, cx: &mut App| {
            let _ = view.update(cx, |_, cx| cx.notify());
        };
        div()
            .size_full()
            .child(self.inner.render(&snap, resized, window, cx))
    }
}

struct Shown<'a> {
    view: gpui::Entity<Stage>,
    cx: &'a mut VisualTestContext,
}

/// A stage of 1200 by 800 with the screens of three people, all watched and none focused.
fn stage(switches: MotionSwitches, cx: &mut TestAppContext) -> Shown<'_> {
    cx.update(|cx| set_motion(switches, cx));
    let mut model = connected();
    join(&mut model, GENERAL);
    watch(&mut model, &EVERYBODY);
    let model = Rc::new(RefCell::new(model));
    let (view, cx) = cx.add_window_view(|_, cx| {
        let (view, acting) = (cx.weak_entity(), Rc::clone(&model));
        let on_action = Rc::new(move |action, cx: &mut App| {
            let _ = acting.borrow_mut().act(action, std::time::Instant::now());
            let _ = view.update(cx, |_, cx| cx.notify());
        });
        Stage {
            model,
            inner: StageInner::new(on_action, cx),
            layer: Rc::default(),
            away: false,
        }
    });
    let mut shown = Shown { view, cx };
    shown.resize(1200.0, 800.0);
    shown.settle();
    shown
}

const STILL: MotionSwitches = MotionSwitches {
    stream_focus: false,
    ..MotionSwitches::ALL_ON
};

impl Shown<'_> {
    fn resize(&mut self, width: f32, height: f32) {
        self.cx.simulate_resize(size(px(width), px(height)));
        self.cx.run_until_parked();
    }

    /// The next frame, this much later. Tells whether anybody asked for it.
    fn frame(&mut self, later: u64) -> bool {
        let later = Duration::from_millis(later);
        self.cx.executor().advance_clock(later);
        let asked = self.cx.update(|window, cx| window.simulate_next_frame(cx));
        self.cx.run_until_parked();
        asked > 0
    }

    fn settle(&mut self) {
        self.frame(1000);
        self.frame(16);
        assert!(!self.frame(16), "still something on its way");
    }

    fn act(&mut self, action: Action) {
        self.view.update(self.cx, |view, cx| {
            view.act(action);
            cx.notify();
        });
        self.cx.run_until_parked();
    }

    fn frame_of(&mut self, client: u64) -> Bounds<Pixels> {
        let name = tile_element_id(&screen_of(client)).leak();
        self.cx.debug_bounds(name).expect("the tile is drawn")
    }

    /// Where everybody's tile is: its frame, which its hole and its picture in the layer fill but
    /// for the edge of one pixel.
    #[track_caller]
    fn places(&mut self) -> [Bounds<Pixels>; 3] {
        EVERYBODY.map(|client| {
            let frame = self.frame_of(client);
            let (hole, placed) = self.view.read_with(self.cx, |view, _| {
                let hole = view.inner.holes.holes.borrow()[&TileId(client)];
                (hole, view.layer.0.borrow()[&TileId(client)])
            });
            assert_eq!(hole, frame.dilate(px(-1.0)), "the hole of {client}");
            let rect = placed.rect;
            let layer = Bounds {
                origin: point(px(rect.x), px(rect.y)),
                size: size(px(rect.width), px(rect.height)),
            };
            assert_eq!(layer, hole, "the picture of {client}");
            assert!(placed.visible);
            frame
        })
    }
}

/// Where the tiles are when nothing moves, after these actions.
fn at_rest(actions: &[Action], cx: &mut TestAppContext) -> [Bounds<Pixels>; 3] {
    let mut still = stage(STILL, cx);
    for action in actions {
        still.act(action.clone());
    }
    still.settle();
    still.places()
}

#[gpui::test]
fn the_frame_the_hole_and_the_picture_are_one_in_every_step_of_a_glide(cx: &mut TestAppContext) {
    let focus = Action::FocusTile(screen_of(ANA));
    let grid = at_rest(&[], cx);
    let focused = at_rest(std::slice::from_ref(&focus), cx);
    assert!(focused[1].size.width > grid[1].size.width * 1.5);

    let mut w = stage(MotionSwitches::ALL_ON, cx);
    assert_eq!(w.places(), grid);
    w.act(focus);
    // The first frame shows them where they were, and each one after it a little nearer.
    assert_eq!(w.places(), grid);
    let mut widths = vec![grid[1].size.width];
    let mut steps = 0;
    while w.frame(8) {
        widths.push(w.places()[1].size.width);
        steps += 1;
        assert!(steps < 100, "it does not end");
    }
    assert!(steps > 20, "{steps}");
    let most = widths.iter().copied().fold(px(0.0), Pixels::max);
    assert!(widths[..10].is_sorted() && widths[5] > grid[1].size.width);
    assert!(most <= focused[1].size.width + px(8.0));
    assert_eq!(w.places(), focused);

    // Let go, and another one focused before they are back.
    w.act(Action::FocusTile(screen_of(ANA)));
    w.act(Action::ClickTile(screen_of(ANA)));
    for _ in 0..5 {
        assert!(w.frame(8));
        w.places();
    }
    let between = w.places();
    assert_ne!(between, grid);
    w.act(Action::FocusTile(screen_of(MIA)));
    assert_eq!(w.places(), between, "it goes on from where they are");
    while w.frame(8) {
        w.places();
    }
    assert_eq!(
        w.places(),
        at_rest(&[Action::FocusTile(screen_of(MIA))], cx)
    );
}

#[gpui::test]
fn the_tiles_of_the_main_area_glide_when_the_strip_folds(cx: &mut TestAppContext) {
    let mut w = stage(MotionSwitches::ALL_ON, cx);
    w.act(Action::FocusTile(screen_of(MIA)));
    w.settle();
    let with_strip = w.frame_of(MIA);
    w.act(Action::ToggleStripCollapsed);
    assert_eq!(w.frame_of(MIA), with_strip);
    w.frame(60);
    let between = w.frame_of(MIA);
    w.settle();
    let alone = w.frame_of(MIA);
    assert!(with_strip.bottom() < between.bottom() && between.bottom() < alone.bottom());
    // The small ones come back where they belong, at once.
    w.act(Action::ToggleStripCollapsed);
    let places = w.places();
    assert_eq!(places[0], alone);
    w.frame(60);
    let returning = w.frame_of(MIA);
    assert!(with_strip.bottom() < returning.bottom() && returning.bottom() < alone.bottom());
    w.settle();
    assert_eq!(w.places()[1..], places[1..]);
}

#[gpui::test]
fn stopping_watch_glides_the_closed_stream_into_the_dock_and_expands_the_remaining_one(
    cx: &mut TestAppContext,
) {
    cx.update(|cx| set_motion(MotionSwitches::ALL_ON, cx));
    let mut model = connected();
    join(&mut model, GENERAL);
    watch(&mut model, &[MIA, ANA]);
    let model = Rc::new(RefCell::new(model));
    let (view, vcx) = cx.add_window_view(|_, cx| {
        let (view, acting) = (cx.weak_entity(), Rc::clone(&model));
        let on_action = Rc::new(move |action, cx: &mut App| {
            let _ = acting.borrow_mut().act(action, std::time::Instant::now());
            let _ = view.update(cx, |_, cx| cx.notify());
        });
        Stage {
            model,
            inner: StageInner::new(on_action, cx),
            layer: Rc::default(),
            away: false,
        }
    });
    let mut w = Shown { view, cx: vcx };
    w.resize(1200.0, 800.0);
    w.settle();

    let mia_grid = w.frame_of(MIA);
    let ana_grid = w.frame_of(ANA);

    // Stop watching ANA: MIA becomes the sole watched stream and ANA moves into the dock.
    w.view.update(w.cx, |view, cx| {
        let mut model = view.model.borrow_mut();
        let mut videos = model.core.video.clone();
        videos[1].watch = pylon_call_api::WatchState::No;
        videos[1].sink = None;
        let _ = model.event(
            pylon_call_api::ClientEvent::Video(videos),
            std::time::Instant::now(),
        );
        cx.notify();
    });
    w.cx.run_until_parked();

    // Frame 1 starts from the prior grid positions, then glides smoothly to main + dock.
    assert_eq!(w.frame_of(MIA), mia_grid);
    assert_eq!(w.frame_of(ANA), ana_grid);
    assert!(w.frame(30));
    let mia_mid = w.frame_of(MIA);
    let ana_mid = w.frame_of(ANA);
    w.settle();
    let mia_end = w.frame_of(MIA);
    let ana_end = w.frame_of(ANA);

    assert!(
        mia_grid.size.width < mia_mid.size.width && mia_mid.size.width < mia_end.size.width,
        "mia width: {mia_grid:?} -> {mia_mid:?} -> {mia_end:?}"
    );
    assert!(
        ana_grid.size.width > ana_mid.size.width && ana_mid.size.width > ana_end.size.width,
        "ana width: {ana_grid:?} -> {ana_mid:?} -> {ana_end:?}"
    );
    assert!(
        ana_grid.top() < ana_mid.top() && ana_mid.top() < ana_end.top(),
        "ana top: {ana_grid:?} -> {ana_mid:?} -> {ana_end:?}"
    );
    assert!(
        ana_grid.left() > ana_mid.left() && ana_mid.left() > ana_end.left(),
        "ana left: {ana_grid:?} -> {ana_mid:?} -> {ana_end:?}"
    );
}

#[gpui::test]
fn a_resize_is_followed_at_once_and_ends_a_glide(cx: &mut TestAppContext) {
    let focus = Action::FocusTile(screen_of(ANA));
    let mut still = stage(STILL, cx);
    let grid = still.places();
    still.resize(900.0, 700.0);
    let small_grid = still.places();
    let inside = |at: &Bounds<Pixels>| at.right() <= px(900.0) && at.bottom() <= px(700.0);
    assert!(small_grid.iter().all(inside), "{small_grid:?}");
    still.act(focus.clone());
    still.settle();
    let small_focused = still.places();
    assert_ne!(grid, small_grid);

    let mut w = stage(MotionSwitches::ALL_ON, cx);
    w.resize(900.0, 700.0);
    assert_eq!(w.places(), small_grid, "without a glide");
    w.settle();
    w.resize(1200.0, 800.0);
    w.settle();
    w.act(focus);
    w.frame(60);
    assert_ne!(w.places(), small_focused);
    w.resize(900.0, 700.0);
    assert_eq!(w.places(), small_focused);
    w.frame(16);
    assert!(!w.frame(16));
    assert_eq!(w.places(), small_focused);
}

#[gpui::test]
fn switched_off_the_first_frame_is_the_last(cx: &mut TestAppContext) {
    let focus = Action::FocusTile(screen_of(ANA));
    let off = MotionSwitches {
        enabled: false,
        ..MotionSwitches::ALL_ON
    };
    let system = MotionSwitches {
        system_reduces: true,
        ..MotionSwitches::ALL_ON
    };
    for switches in [STILL, off, system] {
        let mut w = stage(switches, cx);
        w.act(focus.clone());
        let first = w.places();
        assert!(!w.frame(16), "nobody asks for another frame");
        assert_eq!(w.places(), first);
    }
}

#[gpui::test]
fn nobody_asks_for_a_frame_a_second_after_a_glide(cx: &mut TestAppContext) {
    let mut w = stage(MotionSwitches::ALL_ON, cx);
    w.act(Action::FocusTile(screen_of(ANA)));
    assert!(w.frame(16));
    w.frame(1000);
    assert!(!w.frame(16) && !w.frame(16));
}

#[gpui::test]
fn a_stage_that_was_away_has_its_tiles_where_they_belong(cx: &mut TestAppContext) {
    let focused = at_rest(&[Action::FocusTile(screen_of(ANA))], cx);
    let mut w = stage(MotionSwitches::ALL_ON, cx);
    let away = |w: &mut Shown, away| {
        w.view.update(w.cx, |view, cx| {
            view.away = away;
            cx.notify();
        });
        w.cx.run_until_parked();
    };
    away(&mut w, true);
    w.act(Action::FocusTile(screen_of(ANA)));
    away(&mut w, false);
    assert_eq!(w.places(), focused);
}

#[test]
fn a_spring_that_goes_too_far_does_not_take_a_tile_out_of_the_stage() {
    let start = Instant::now();
    let area = |x: f32, y: f32, w: f32, h: f32| Bounds {
        origin: point(px(x), px(y)),
        size: size(px(w), px(h)),
    };
    let stage = area(100.0, 50.0, 1501.0, 900.0);
    let mut place = Place::resting(area(700.0, 400.0, 200.0, 112.0));
    place.aim(stage, start);
    let mut beyond = false;
    for ms in 0..600 {
        let now = start + Duration::from_millis(ms);
        beyond |= place.edges[2].at(now).0 > f32::from(stage.right());
        let (at, _) = place.at(now, Some(stage), 1.5);
        assert!(at.left() >= stage.left() - px(0.4) && at.right() <= stage.right() + px(0.4));
        assert!(at.top() >= stage.top() - px(0.4) && at.bottom() <= stage.bottom() + px(0.4));
    }
    assert!(beyond, "this spring does go too far");
    let end = start + Duration::from_secs(1);
    assert_eq!(place.at(end, Some(stage), 1.5), (stage, false));
}

#[gpui::test]
fn the_controls_come_and_go_in_their_time_and_leave_the_tiles_where_they_are(
    cx: &mut TestAppContext,
) {
    let mut w = stage(MotionSwitches::ALL_ON, cx);
    w.act(Action::FocusTile(screen_of(ANA)));
    w.settle();
    let places = w.places();
    let shows = |w: &mut Shown| w.cx.debug_bounds("stage-fullscreen-btn").is_some();
    let shown = |w: &mut Shown| {
        let glide = w.view.read_with(w.cx, |view, _| view.inner.chrome);
        glide.at(w.cx.executor().now(), FADE, EASE).0
    };
    assert!(!shows(&mut w));
    w.act(Action::StagePointerMoved);
    assert!(shows(&mut w), "there from its first frame on");
    assert_eq!(shown(&mut w), 0.0);
    assert!(w.frame(75));
    let half = shown(&mut w);
    assert!(half > 0.5 && half < 1.0, "{half}");
    assert_eq!(w.places(), places);
    w.settle();
    assert_eq!(shown(&mut w), 1.0);

    // The pointer has rested for longer than the controls stay.
    w.view.update(w.cx, |view, cx| {
        let later = std::time::Instant::now() + pylon_client_state::STAGE_CHROME_DURATION * 2;
        let _ = view.model.borrow_mut().tick(later, 1_700_000_100_000);
        cx.notify();
    });
    w.cx.run_until_parked();
    assert!(shows(&mut w));
    assert!(w.frame(100));
    assert!(shows(&mut w) && shown(&mut w) < 0.2);
    w.frame(50);
    assert!(!shows(&mut w));
    assert_eq!(w.places(), places);
    assert!(!w.frame(16));
}

#[gpui::test]
fn the_play_button_of_a_tile_fades_in_under_the_pointer_and_out_after_it(cx: &mut TestAppContext) {
    let mut w = stage(MotionSwitches::ALL_ON, cx);
    w.view.update(w.cx, |view, cx| {
        let mut model = view.model.borrow_mut();
        let mut videos = model.core.video.clone();
        videos[1].watch = pylon_call_api::WatchState::No;
        videos[1].sink = None;
        let event = pylon_call_api::ClientEvent::Video(videos);
        let _ = model.event(event, std::time::Instant::now());
        cx.notify();
    });
    w.settle();
    let tile = w.frame_of(ANA).center();
    let elsewhere = w.frame_of(MIA).center();
    for to in [tile, elsewhere] {
        w.cx.simulate_mouse_move(to, None, Modifiers::default());
        w.cx.run_until_parked();
        assert!(w.frame(50) && w.frame(50));
        w.frame(60);
        // The controls of the stage came with the pointer; they are there by now, too.
        assert!(!w.frame(16));
    }
}

#[gpui::test]
fn on_a_screen_of_any_scale_a_tile_on_its_way_ends_on_whole_pixels(cx: &mut TestAppContext) {
    for scale in [1.0, 1.25, 1.5] {
        let mut w = stage(MotionSwitches::ALL_ON, cx);
        w.cx.simulate_scale_factor_change(scale);
        w.cx.run_until_parked();
        w.settle();
        w.act(Action::FocusTile(screen_of(ANA)));
        let mut steps = 0;
        while w.frame(8) {
            steps += 1;
            for client in EVERYBODY {
                let frame = w.frame_of(client);
                let (hole, rect) = w.view.read_with(w.cx, |view, _| {
                    let hole = view.inner.holes.holes.borrow()[&TileId(client)];
                    (hole, view.layer.0.borrow()[&TileId(client)].rect)
                });
                for edge in edges_of(frame).into_iter().chain(edges_of(hole)) {
                    let off = (edge * scale).fract();
                    assert!(off.min(1.0 - off) < 0.01, "{edge} at {scale}");
                }
                assert_eq!((rect.x, rect.y), (hole.left().into(), hole.top().into()));
                assert_eq!(rect.width, f32::from(hole.size.width));
                assert_eq!(rect.height, f32::from(hole.size.height));
            }
        }
        assert!(steps > 20);
    }
}

#[gpui::test]
fn tile_leaving_main_area_keeps_contain_fit_until_glide_settles(cx: &mut TestAppContext) {
    let mut w = stage(MotionSwitches::ALL_ON, cx);
    w.act(Action::FocusTile(screen_of(MIA)));
    w.settle();

    let fit_of = |w: &mut Shown, client: u64| {
        w.view
            .read_with(w.cx, |view, _| view.layer.0.borrow()[&TileId(client)].fit)
    };
    assert_eq!(fit_of(&mut w, MIA), pylon_video_layer::ScaleFit::Contain);
    assert_eq!(fit_of(&mut w, ANA), pylon_video_layer::ScaleFit::Cover);

    // Focus ANA so MIA leaves the main area for the strip and ANA enters the main area.
    w.act(Action::FocusTile(screen_of(ANA)));
    // On the first frame of the glide, MIA is still at main-area bounds and must stay Contain
    // rather than jumping to Cover zoom.
    assert_eq!(
        fit_of(&mut w, MIA),
        pylon_video_layer::ScaleFit::Contain,
        "outgoing main tile must keep Contain on frame 1 of glide"
    );
    assert_eq!(fit_of(&mut w, ANA), pylon_video_layer::ScaleFit::Contain);

    let mut steps = 0;
    while w.frame(8) {
        steps += 1;
        // While moving, both tiles use Contain.
        assert_eq!(fit_of(&mut w, ANA), pylon_video_layer::ScaleFit::Contain);
        if w.view
            .read_with(w.cx, |view, _| view.inner.holes.is_gliding(TileId(MIA)))
        {
            assert_eq!(fit_of(&mut w, MIA), pylon_video_layer::ScaleFit::Contain);
        }
    }
    assert!(steps > 20);
    // Once settled in the strip, MIA switches to Cover.
    assert_eq!(fit_of(&mut w, MIA), pylon_video_layer::ScaleFit::Cover);
    assert_eq!(fit_of(&mut w, ANA), pylon_video_layer::ScaleFit::Contain);
}

#[gpui::test]
fn lower_tile_border_does_not_paint_over_upper_tile_while_crossing(cx: &mut TestAppContext) {
    let mut w = stage(MotionSwitches::ALL_ON, cx);
    w.act(Action::FocusTile(screen_of(MIA)));
    w.settle();

    // Switch focus from MIA to ANA: ANA moves to main_area (z=0), MIA moves to strip (z=1),
    // BEN stays in strip (z=2).
    w.act(Action::FocusTile(screen_of(ANA)));

    let border_bg = gpui::Background::from(pylon_ui::theme::border());
    let mut saw_crossing = false;
    while w.frame(8) {
        let ana_frame = w.frame_of(ANA);
        let mia_frame = w.frame_of(MIA);
        let ben_frame = w.frame_of(BEN);
        if !ana_frame.intersects(&mia_frame) {
            continue;
        }
        saw_crossing = true;
        // Every painted border quad not belonging to BEN (z=2) must lie outside MIA's interior
        // (MIA has z=1, stacked above ANA at z=0).
        let mia_interior = mia_frame.dilate(px(-1.0));
        let quads: Vec<Bounds<Pixels>> = w.cx.update(|window, _| {
            let scale = window.scale_factor();
            window
                .painted_quads()
                .into_iter()
                .filter(|quad| quad.background == border_bg)
                .map(|quad| quad.bounds.map(|at| px(at.0 / scale)))
                .collect()
        });
        for quad in &quads {
            let on_ben_edge = quad.origin.x >= ben_frame.left() - px(0.5)
                && quad.right() <= ben_frame.right() + px(0.5)
                && quad.origin.y >= ben_frame.top() - px(0.5)
                && quad.bottom() <= ben_frame.bottom() + px(0.5);
            if on_ben_edge {
                continue;
            }
            assert!(
                !quad.intersects(&mia_interior),
                "lower-tile border quad {quad:?} painted inside upper tile interior {mia_interior:?}"
            );
        }
    }
    assert!(saw_crossing, "expected MIA and ANA to cross during glide");
}
