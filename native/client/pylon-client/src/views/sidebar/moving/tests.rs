//! Channels that fold, come and get another place, and people who join them. The clock is the test's.

use std::{sync::Arc, time::Duration};

use gpui::TestAppContext;
use pylon_call_api::{ChannelInfo, ChannelKind, ClientEvent, Directory, VoiceInfo};
use pylon_client_state::Action;
use pylon_ui::motion::{MotionSwitches, set_motion};

use super::*;
use crate::views::test_window::{
    ANA, GENERAL, ME, MIA, TestWindow, connected, directory, id_of, open,
};

/// Turns on all that moves but what `change` turns off.
pub(crate) fn motion(change: impl FnOnce(&mut MotionSwitches), cx: &mut TestAppContext) {
    let mut switches = MotionSwitches::ALL_ON;
    change(&mut switches);
    cx.update(|cx| set_motion(switches, cx));
}

impl TestWindow<'_> {
    /// The next frame, `later` milliseconds on. Says whether anybody had asked for it.
    pub(crate) fn frame(&mut self, later: u64) -> bool {
        self.cx
            .executor()
            .advance_clock(Duration::from_millis(later));
        let asked = self.cx.update(|window, cx| window.simulate_next_frame(cx));
        self.cx.run_until_parked();
        asked > 0
    }

    /// Lets all that moves come to its end, after which nobody may ask for a frame.
    #[track_caller]
    pub(crate) fn rest(&mut self) {
        self.frame(1000);
        self.frame(16);
        assert!(!self.frame(16), "something asks for frames without end");
    }

    #[track_caller]
    pub(crate) fn top_of(&mut self, selector: &str) -> f32 {
        let bounds = self.bounds(selector);
        f32::from(bounds.unwrap_or_else(|| panic!("no {selector}")).top())
    }

    fn hears(&mut self, directory: Directory) {
        self.app.update(self.cx, |app, cx| {
            app.hear_core_for_test(ClientEvent::Directory(Arc::new(directory)), cx);
        });
        self.cx.run_until_parked();
    }
}

fn with_people(people: &[u64]) -> Directory {
    let mut directory = directory();
    for client in people {
        let voice = VoiceInfo {
            channel: GENERAL.into(),
            connected: true,
            muted: false,
            deafened: false,
            gagged: false,
            server_deafened: false,
        };
        directory.voice.insert((*client).into(), voice);
    }
    directory
}

/// Three people are in General, over Games and AFK.
fn sidebar(cx: &mut TestAppContext) -> TestWindow<'_> {
    let mut model = connected();
    let there = Arc::new(with_people(&[ME, MIA, ANA]));
    let _ = model.event(ClientEvent::Directory(there), std::time::Instant::now());
    let mut window = open(model, cx);
    window.rest();
    window
}

const FOLD: fn() -> Action = || Action::ToggleChannelCollapsed(id_of(GENERAL));

#[gpui::test]
fn a_channel_folds_and_unfolds_and_those_below_it_follow(cx: &mut TestAppContext) {
    motion(|_| {}, cx);
    let mut window = sidebar(cx);
    let open = window.top_of("channel-101");
    window.act(FOLD());
    assert_eq!(window.top_of("channel-101"), open);
    let mut last = open;
    for _ in 0..4 {
        assert!(window.frame(45));
        let now = window.top_of("channel-101");
        assert!(now < last, "{last} then {now}");
        last = now;
    }
    window.frame(45);
    let folded = window.top_of("channel-101");
    assert!(folded < last);
    assert!(!window.shows("member-2"));
    // The pictures of those in it come a little later than the fold ends.
    window.rest();
    assert_eq!(window.top_of("channel-101"), folded);

    window.act(FOLD());
    let first = window.top_of("channel-101");
    assert!((first - folded).abs() < 1.5, "{folded} then {first}");
    window.frame(16);
    let mut last = window.top_of("channel-101");
    for _ in 0..4 {
        assert!(window.frame(30));
        let now = window.top_of("channel-101");
        assert!(now > last && now <= open, "{last} then {now}");
        last = now;
    }
    window.rest();
    assert_eq!(window.top_of("channel-101"), open);
    assert!(window.shows("member-2"));
}

#[gpui::test]
fn a_channel_that_folds_can_be_unfolded_on_its_way(cx: &mut TestAppContext) {
    motion(|_| {}, cx);
    let mut window = sidebar(cx);
    let open = window.top_of("channel-101");
    window.act(FOLD());
    window.frame(60);
    let there = window.top_of("channel-101");
    window.act(FOLD());
    assert_eq!(window.top_of("channel-101"), there);
    window.frame(30);
    assert!(window.top_of("channel-101") > there);
    window.rest();
    assert_eq!(window.top_of("channel-101"), open);
}

#[gpui::test]
fn those_who_are_folding_away_take_no_click(cx: &mut TestAppContext) {
    motion(|_| {}, cx);
    let mut window = sidebar(cx);
    let first = window.at("member-1");
    let tabs = window.layout();
    window.act(FOLD());
    window.frame(16);
    window.click_at(first, gpui::MouseButton::Left, 1);
    assert_eq!(window.layout(), tabs);
}

#[gpui::test]
fn somebody_who_joins_gets_room_and_somebody_who_leaves_is_gone_at_once(cx: &mut TestAppContext) {
    motion(|_| {}, cx);
    let mut window = sidebar(cx);
    let three = window.top_of("channel-101");
    window.hears(with_people(&[ME, MIA, ANA, 4]));
    assert_eq!(window.top_of("channel-101"), three);
    window.frame(16);
    window.frame(24);
    let coming = window.top_of("channel-101");
    assert!(coming > three);
    window.rest();
    let four = window.top_of("channel-101");
    assert!(four > coming);
    window.hears(with_people(&[ME, MIA, ANA]));
    assert_eq!(window.top_of("channel-101"), three);
    assert!(!window.frame(16));
}

#[test]
fn person_join_slides_in_with_overshoot_and_settles() {
    let mut motion = ListMotion::new();
    let start = Instant::now();
    let allowed = Allowed {
        channels: true,
        joins: true,
    };
    let row = |joined: bool, people: &[u64]| -> ChannelRow {
        ChannelRow {
            id: GENERAL.into(),
            name: "General".into(),
            joined,
            joining: false,
            collapsed: false,
            error: None,
            members: people
                .iter()
                .map(|id| pylon_client_state::MemberRow {
                    id: (*id).into(),
                    name: format!("u{id}"),
                    avatar: None,
                    is_self: *id == ME,
                    status: pylon_client_state::MemberStatusIcon::Idle,
                    connecting: false,
                    connecting_tooltip: None,
                    streaming: false,
                    stream_watchable: false,
                })
                .collect(),
        }
    };

    // Initial render rests at 1.0 / 0.0.
    motion.take(&[row(false, &[])], allowed, start);
    assert_eq!(motion.joined_channel(&GENERAL.into(), start), 1.0);

    // Joining the channel starts both highlight fade and person pop-in.
    assert!(motion.take(&[row(true, &[ME])], allowed, start));
    let at_start = motion.person(&GENERAL.into(), &ME.into(), start);
    assert_eq!(at_start.share, 0.0);
    assert_eq!(at_start.opacity, 0.0);
    assert!((at_start.offset_x + JOIN_SLIDE_PX).abs() < 0.01);
    assert_eq!(motion.joined_channel(&GENERAL.into(), start), 0.0);

    // Mid-flight: overshoots slightly past 0 px and finishes opening height.
    let mid = start + Duration::from_millis(150);
    motion.take(&[row(true, &[ME])], allowed, mid);
    let at_mid = motion.person(&GENERAL.into(), &ME.into(), mid);
    assert_eq!(at_mid.share, 1.0);
    assert_eq!(at_mid.opacity, 1.0);
    assert!(at_mid.offset_x > 0.0, "expected overshoot, got {at_mid:?}");
    let hl_mid = motion.joined_channel(&GENERAL.into(), mid);
    assert!(hl_mid > 0.0 && hl_mid < 1.0);

    // After duration completes: everything rests.
    let done = start + Duration::from_millis(300);
    assert!(!motion.take(&[row(true, &[ME])], allowed, done));
    assert_eq!(
        motion.person(&GENERAL.into(), &ME.into(), done),
        PersonJoin::RESTING
    );
    assert_eq!(motion.joined_channel(&GENERAL.into(), done), 1.0);
}

fn channel(id: u64, name: &str) -> ChannelInfo {
    ChannelInfo {
        id: id.into(),
        name: name.into(),
        kind: ChannelKind::Voice,
        participants: Vec::new(),
        icon: None,
    }
}

#[gpui::test]
fn a_new_channel_takes_its_place_and_those_it_displaces_glide_together(cx: &mut TestAppContext) {
    motion(|_| {}, cx);
    let mut window = sidebar(cx);
    let (games, afk) = (window.top_of("channel-101"), window.top_of("channel-102"));
    let mut more = with_people(&[ME, MIA, ANA]);
    more.channels.insert(1, channel(103, "New"));
    window.hears(more);
    assert_eq!(window.top_of("channel-103"), games);
    assert_eq!(window.top_of("channel-101"), games);
    window.frame(60);
    let now = window.top_of("channel-101");
    assert!(now > games && now < afk);
    assert_eq!(window.top_of("channel-102") - now, afk - games);
    assert_eq!(window.top_of("channel-103"), games);
    window.rest();
    assert_eq!(window.top_of("channel-101"), afk);
}

#[gpui::test]
fn a_moved_channel_stands_in_its_new_place_while_the_others_glide(cx: &mut TestAppContext) {
    motion(|_| {}, cx);
    let mut window = sidebar(cx);
    let general = window.top_of("channel-100");
    let mut other = with_people(&[ME, MIA, ANA]);
    other.channels.swap(1, 2);
    other.channels.swap(0, 1);
    window.hears(other);
    assert_eq!(window.top_of("channel-102"), general);
    assert_eq!(window.top_of("channel-100"), general);
    window.frame(60);
    assert!(window.top_of("channel-100") > general);
    window.rest();
}

#[gpui::test]
fn nothing_of_it_moves_when_it_is_off(cx: &mut TestAppContext) {
    motion(
        |switches| {
            switches.channel_list = false;
            switches.user_join = false;
        },
        cx,
    );
    let mut window = sidebar(cx);
    let open = window.top_of("channel-101");
    window.act(FOLD());
    assert!(!window.shows("member-2"));
    let folded = window.top_of("channel-101");
    assert!(folded < open);
    assert!(!window.frame(16));
    window.act(FOLD());
    assert_eq!(window.top_of("channel-101"), open);
    window.hears(with_people(&[ME, MIA, ANA, 4]));
    let four = window.top_of("channel-101");
    assert!(four > open);
    let mut other = with_people(&[ME, MIA, ANA, 4]);
    other.channels.insert(0, channel(103, "New"));
    window.hears(other);
    assert!(window.top_of("channel-101") > four);
    assert!(!window.frame(16));
}

#[test]
fn the_moved_one_is_the_one_without_which_both_orders_are_the_same() {
    let ids = |ids: &[u64]| -> Vec<ChannelId> { ids.iter().map(|id| (*id).into()).collect() };
    let found = |before: &[u64], after: &[u64]| moved(&ids(before), &ids(after)).cloned();
    assert_eq!(found(&[1, 2, 3, 4], &[4, 1, 2, 3]), Some(4.into()));
    assert_eq!(found(&[1, 2, 3, 4], &[2, 3, 1, 4]), Some(1.into()));
    assert_eq!(found(&[1, 2, 3], &[2, 1, 3]), Some(2.into()));
    assert_eq!(found(&[1, 2, 3], &[3, 2, 1]), None);
    assert_eq!(found(&[1, 2], &[1, 2, 3]), None);
}

/// In the steps a screen takes, and not in one leap.
#[gpui::test]
fn frames_end_with_the_movement_when_a_channel_folds_and_unfolds(cx: &mut TestAppContext) {
    motion(|_| {}, cx);
    let mut window = sidebar(cx);
    for _ in 0..2 {
        window.act(FOLD());
        for _ in 0..60 {
            window.frame(16);
        }
        assert!(!window.frame(16));
    }
}

#[gpui::test]
fn the_lit_field_of_the_tabs_glides_to_the_chosen_one(cx: &mut TestAppContext) {
    for on in [true, false] {
        motion(|switches| switches.enabled = on, cx);
        let mut window = sidebar(cx);
        assert!(!window.shows("segment-lit"));
        window.click("tab-people");
        // What the tab shows is there at once.
        assert!(window.shows("people-search"));
        window.frame(50);
        assert_eq!(window.shows("segment-lit"), on);
        if on {
            let lit = window.bounds("segment-lit").unwrap();
            let [from, to] = ["tab-channels", "tab-people"].map(|tab| window.bounds(tab).unwrap());
            assert!(lit.left() > from.left() && lit.left() < to.left());
            assert_eq!((lit.top(), lit.size.height), (to.top(), to.size.height));
        }
        window.rest();
        assert!(!window.shows("segment-lit"));
    }
}

#[gpui::test]
fn the_voice_strip_rises_into_the_dock_and_its_panel_comes_down(cx: &mut TestAppContext) {
    for on in [true, false] {
        motion(|switches| switches.enabled = on, cx);
        let mut window = sidebar(cx);
        let mut model = connected();
        crate::views::test_window::join(&mut model, GENERAL);
        window.hears((*model.core.directory).clone());
        let call = ClientEvent::Call(model.core.call.clone());
        window
            .app
            .update(window.cx, |app, cx| app.hear_core_for_test(call, cx));
        window.cx.run_until_parked();
        let first = window.top_of("dock-leave-plate");
        window.rest();
        let there = window.top_of("dock-leave-plate");
        assert_eq!(first - there, if on { 4.0 } else { 0.0 });

        window.act(Action::OpenMenu(
            pylon_client_state::OpenMenu::ConnectionPopover,
        ));
        let first = window.top_of("connection-popover");
        window.rest();
        let down = window.top_of("connection-popover") - first;
        assert_eq!(down, if on { 4.0 } else { 0.0 });
    }
}
