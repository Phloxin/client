//! The windows and the model, brought through random changes: they always agree in the end.

use std::{
    collections::{BTreeMap, BTreeSet},
    time::Instant,
};

use gpui::{AnyWindowHandle, AppContext as _, TestAppContext, VisualTestContext};
use pylon_activities_api::RoomId;
use pylon_client_state::{
    ActivityEffect, ActivityEvent, ClientModel, TabAction,
    activities::{EmbedKey, FullscreenTarget, PopoutTarget},
    chat::layout::Content,
};

use super::*;
use crate::fixture::apply_fixture;

const NOW: u64 = 1_700_000_000_000;

fn model(preset: &str) -> ClientModel {
    let now = Instant::now();
    let mut model = ClientModel::new_at(now, NOW);
    apply_fixture(&mut model, preset, now, NOW).unwrap();
    model
}

/// Numbers that look random and are the same every time.
struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % sides as u64) as usize
    }
}

/// Something a person or the server may do now.
fn some_action(m: &ClientModel, video: &EmbedKey, dice: &mut Dice) -> Action {
    let rooms: Vec<RoomId> = m.activities.rooms().iter().map(|r| r.id.clone()).collect();
    let room = rooms[dice.roll(rooms.len())].clone();
    let popouts: Vec<PopoutId> = m.activities.popouts().keys().copied().collect();
    let popout = popouts.get(dice.roll(popouts.len().max(1))).copied();
    // One that is long gone, or never was.
    let popout = popout.unwrap_or(PopoutId(dice.roll(40) as u64));
    let target = match dice.roll(3) {
        0 => FullscreenTarget::InlineYouTube,
        1 => FullscreenTarget::PopoutYouTube(popout),
        _ => FullscreenTarget::Activity(room.clone()),
    };
    let layout = &m.chat.layout;
    let tab_of = |shows: &Content| {
        let mut tabs = layout.panes().iter().flat_map(|pane| &pane.tabs);
        tabs.find(|&&tab| layout.tab(tab).is_some_and(|tab| tab.content == *shows))
    };
    let action = match dice.roll(12) {
        0 => ActivityAction::Join(room),
        1..=3 => ActivityAction::PopOut(room),
        4 => return Action::Tabs(TabAction::OpenChat(video.channel.clone())),
        5 => ActivityAction::PlayInline {
            pane: layout.active_pane_id(),
            embed: video.clone(),
        },
        6 => ActivityAction::PopOutInline,
        7 => ActivityAction::BringBack(popout),
        8 => ActivityAction::ClosePopout(popout),
        9 => ActivityAction::FocusPopout(popout),
        10 => ActivityAction::ToggleFullscreen(target),
        _ => match tab_of(&Content::Activity(room)) {
            Some(tab) => return Action::Tabs(TabAction::Close(*tab)),
            None => ActivityAction::StopInline,
        },
    };
    Action::Activity(action)
}

/// The desktop of a made-up system: windows take their time to open, or do not open at all.
#[derive(Default)]
struct Desktop {
    opening: Vec<PopoutId>,
    open: BTreeSet<u64>,
    last: u64,
}

struct Program {
    model: ClientModel,
    windows: PopoutWindows<u64>,
    desktop: Desktop,
    /// Which entry a window was opened for.
    shows: BTreeMap<u64, PopoutId>,
}

impl Program {
    fn act(&mut self, action: Action) {
        let now = Instant::now();
        let outcome = self.model.act(action, now);
        for (epoch, effect) in outcome.activities {
            match effect {
                ActivityEffect::FocusPopout(id) => self.windows.ask_focus(id),
                ActivityEffect::JoinRoom { req_id, room } => {
                    let joined = ActivityEvent::Joined {
                        req_id,
                        room: room.id,
                        result: Ok(()),
                    };
                    let _ = self.model.activity_event(epoch, joined, now);
                }
                _ => {}
            }
        }
        self.follow();
    }

    fn follow(&mut self) {
        let wanted: Vec<PopoutId> = self.model.activities.popouts().keys().copied().collect();
        for step in self.windows.follow(&wanted) {
            match step {
                Step::Open(id) => self.desktop.opening.push(id),
                Step::Close(window) => assert!(self.desktop.open.remove(&window)),
                Step::Focus(window) => assert!(self.desktop.open.contains(&window)),
            }
        }
        // Nothing that is open is without its entry, whatever is still on its way.
        for window in &self.desktop.open {
            assert!(wanted.contains(&self.shows[window]));
        }
    }

    /// One of the windows on their way opens, or cannot.
    fn one_arrives(&mut self, dice: &mut Dice) {
        if self.desktop.opening.is_empty() {
            return;
        }
        let nth = dice.roll(self.desktop.opening.len());
        let id = self.desktop.opening.remove(nth);
        if dice.roll(8) == 0 {
            return self.act(Action::Activity(ActivityAction::ClosePopout(id)));
        }
        self.desktop.last += 1;
        let window = self.desktop.last;
        self.desktop.open.insert(window);
        self.shows.insert(window, id);
        if let Some(unwanted) = self.windows.opened(id, window) {
            assert!(self.desktop.open.remove(&unwanted));
        }
    }

    /// Somebody closes a window by its frame: it goes by itself.
    fn one_is_closed(&mut self, dice: &mut Dice) {
        let open: Vec<u64> = self.desktop.open.iter().copied().collect();
        if let Some(window) = open.get(dice.roll(open.len().max(1))) {
            self.act(Action::Activity(ActivityAction::ClosePopout(
                self.shows[window],
            )));
            assert!(!self.desktop.open.contains(window));
        }
    }

    fn assert_agrees(&self) {
        assert!(self.desktop.opening.is_empty());
        let open = self.desktop.open.iter().map(|window| self.shows[window]);
        let open: Vec<PopoutId> = open.collect::<BTreeSet<_>>().into_iter().collect();
        let entries: Vec<PopoutId> = self.model.activities.popouts().keys().copied().collect();
        assert_eq!(open, entries);
        assert_eq!(self.desktop.open.len(), entries.len(), "one window each");
    }
}

/// Rooms and a video, all of them without a window to begin with.
fn lively() -> (ClientModel, EmbedKey) {
    let player = model("activity-player");
    let video = player.activities.inline().expect("a video").embed.clone();
    let mut model = model("activity-windows");
    let popouts: Vec<PopoutId> = model.activities.popouts().keys().copied().collect();
    for id in popouts {
        let close = Action::Activity(ActivityAction::ClosePopout(id));
        let _ = model.act(close, Instant::now());
    }
    (model, video)
}

#[test]
fn no_window_opens_exactly_on_another() {
    let model = model("activity-windows");
    let ids: Vec<PopoutId> = model.activities.popouts().keys().copied().collect();
    let &[a, b, ..] = ids.as_slice() else {
        panic!("two windows are needed");
    };
    let mut windows = PopoutWindows::<u32>::default();
    // Both are asked for at once, before either is there.
    windows.follow(&[a, b]);
    assert_eq!([windows.place(a), windows.place(b)], [0, 1]);
    // The place of one that went is free, the other keeps its own.
    windows.follow(&[b]);
    windows.follow(&[a, b]);
    assert_eq!([windows.place(a), windows.place(b)], [0, 1]);
}

#[test]
fn windows_and_model_agree_after_whatever_happens() {
    let (mut most, mut opened) = (0, 0);
    for seed in 1..=150_u64 {
        let mut dice = Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        let (model, video) = lively();
        let mut program = Program {
            model,
            windows: PopoutWindows::default(),
            desktop: Desktop::default(),
            shows: BTreeMap::new(),
        };
        for step in 0..80 {
            match dice.roll(10) {
                0..=5 => {
                    let action = some_action(&program.model, &video, &mut dice);
                    program.act(action);
                }
                6..=8 => program.one_arrives(&mut dice),
                _ => program.one_is_closed(&mut dice),
            }
            if step % 20 == 19 {
                while !program.desktop.opening.is_empty() {
                    program.one_arrives(&mut dice);
                }
                program.assert_agrees();
                most = most.max(program.desktop.open.len());
            }
        }
        // The program ends: also what is still on its way goes.
        program.windows.end();
        program.follow();
        assert!(program.desktop.open.is_empty());
        while !program.desktop.opening.is_empty() {
            program.one_arrives(&mut dice);
        }
        assert!(program.desktop.open.is_empty());
        opened += program.desktop.last;
    }
    assert!(most >= 3 && opened > 500, "{most} at once, {opened} in all");
}

/// Closes a window by its frame.
pub(crate) fn close(window: AnyWindowHandle, cx: &mut TestAppContext) {
    assert!(VisualTestContext::from_window(window, cx).simulate_close());
    // What the system does after it was let.
    let _ = window.update(cx, |_, window, _| window.remove_window());
    cx.run_until_parked();
}

#[gpui::test]
fn the_real_windows_follow_the_model_too(cx: &mut TestAppContext) {
    cx.update(|cx| pylon_ui::init(cx).unwrap());
    let mut most = 0;
    for seed in 1..=6_u64 {
        let mut dice = Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        let (model, video) = lively();
        let app = cx.new(|cx| ClientApp::new_for_test(model, cx));
        for _ in 0..40 {
            let windows = cx.windows();
            if dice.roll(6) == 0 && !windows.is_empty() {
                let window = windows[dice.roll(windows.len())];
                close(window, cx);
            } else {
                app.update(cx, |app, cx| {
                    let action = some_action(app.model(), &video, &mut dice);
                    app.act(action, cx);
                });
            }
            if dice.roll(3) == 0 {
                continue;
            }
            cx.run_until_parked();
            let entries = app.read_with(cx, |app, _| app.model().activities.popouts().len());
            assert_eq!(cx.windows().len(), entries);
            most = most.max(entries);
        }
        app.update(cx, |app, cx| app.begin_quit(cx));
        cx.run_until_parked();
        assert!(cx.windows().is_empty());
    }
    assert!(most >= 2, "{most}");
}

#[gpui::test]
fn a_window_that_was_closed_is_not_closed_again_and_the_room_goes_on(cx: &mut TestAppContext) {
    cx.update(|cx| pylon_ui::init(cx).unwrap());
    let app = cx.new(|cx| ClientApp::new_for_test(model("activity-windows"), cx));
    app.update(cx, |app, cx| app.sync_popout_windows(cx));
    cx.run_until_parked();
    assert_eq!(cx.windows().len(), 3);
    let sessions = |app: &ClientApp| format!("{:?}", app.model().activities.sessions());
    let before = app.read_with(cx, |app, _| sessions(app));
    for window in cx.windows() {
        close(window, cx);
        cx.run_until_parked();
    }
    assert!(cx.windows().is_empty());
    app.read_with(cx, |app, _| {
        assert_eq!(sessions(app), before, "nobody left a room");
        assert!(app.model().activities.popouts().is_empty());
        assert!(
            app.model().activities.inline().is_none(),
            "the video is over"
        );
    });
}

#[gpui::test]
fn the_end_of_the_session_and_of_a_room_close_their_windows(cx: &mut TestAppContext) {
    cx.update(|cx| pylon_ui::init(cx).unwrap());
    let app = cx.new(|cx| ClientApp::new_for_test(model("activity-windows"), cx));
    app.update(cx, |app, cx| app.sync_popout_windows(cx));
    cx.run_until_parked();
    let room = app.read_with(cx, |app, _| {
        let mut popouts = app.model().activities.popouts().values();
        popouts
            .find_map(|out| match &out.target {
                PopoutTarget::Activity(room) => Some(room.clone()),
                PopoutTarget::YouTube { .. } => None,
            })
            .unwrap()
    });
    app.update(cx, |app, cx| {
        let layout = &app.model().chat.layout;
        let shows = Content::Activity(room);
        let mut tabs = layout.panes().iter().flat_map(|pane| &pane.tabs);
        let tab = *tabs
            .find(|&&tab| layout.tab(tab).unwrap().content == shows)
            .unwrap();
        app.act(Action::Tabs(TabAction::Close(tab)), cx);
    });
    cx.run_until_parked();
    assert_eq!(cx.windows().len(), 2);
    app.update(cx, |app, cx| {
        app.hear_core_for_test(
            pylon_call_api::ClientEvent::Account(pylon_call_api::AccountState::SignedOut(None)),
            cx,
        );
    });
    cx.run_until_parked();
    assert!(cx.windows().is_empty());
}
