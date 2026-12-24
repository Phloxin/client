//! Rows dragged with the pointer through the real window.

use gpui::{Pixels, Point, TestAppContext, point, px};
use pylon_chat_api::{AdminAsk, Permissions};
use pylon_client_state::chat::layout::Content;

use crate::views::{
    roles_popup::tests::{moved_under, window},
    test_window::{ANA, GAMES, GENERAL, ME, MIA, TestWindow, chat, client_of, id_of},
};

const AFK: u64 = 102;

fn channel(id: u64) -> String {
    format!("channel-{id}")
}

/// A place in a channel's row, near its upper or lower edge.
fn edge(w: &mut TestWindow<'_>, id: u64, lower: bool) -> Point<Pixels> {
    let row = w.bounds(&channel(id)).expect("the channel");
    let y = if lower {
        row.bottom() - px(3.0)
    } else {
        row.top() + px(3.0)
    };
    point(row.center().x, y)
}

fn moves(client: u64, to: u64) -> AdminAsk {
    AdminAsk::Move {
        client: client_of(client),
        channel: Some(id_of(to)),
    }
}

#[gpui::test]
fn somebody_dropped_on_another_channel_is_moved_there(cx: &mut TestAppContext) {
    let (mut w, asked) = window(Permissions::MOVE_MEMBERS, 0, cx);
    let fronts = w.fronts();
    let from = w.at(&format!("member-{MIA}"));
    let to = w.at(&channel(GAMES));
    w.press_and_drag(from, to);
    assert!(w.shows("rail-carried") && w.shows("channel-lit"));
    assert_eq!(asked.take(), []);
    w.release(to);
    assert_eq!(asked.take(), [moves(MIA, GAMES)]);
    assert!(!w.shows("rail-carried") && !w.shows("channel-lit"));
    assert_eq!(w.fronts(), fronts, "a drag is no click");
}

#[gpui::test]
fn somebody_dropped_where_they_are_or_beside_the_channels_stays(cx: &mut TestAppContext) {
    let (mut w, asked) = window(Permissions::MOVE_MEMBERS, 0, cx);
    let from = w.at(&format!("member-{MIA}"));
    let own = w.at(&channel(GENERAL));
    let outside = point(px(900.0), px(400.0));
    let somebody = w.at(&format!("member-{ANA}"));
    for to in [own, outside, somebody] {
        w.press_and_drag(from, to);
        assert!(w.shows("rail-carried") && !w.shows("channel-lit"));
        w.release(to);
    }
    assert_eq!(asked.take(), []);
}

#[gpui::test]
fn a_dragged_channel_lands_in_the_gap_the_line_is_in(cx: &mut TestAppContext) {
    let (mut w, asked) = window(Permissions::MANAGE_CHANNELS, 0, cx);
    let from = w.at(&channel(AFK));
    for (over, lower, after) in [(GENERAL, false, None), (GAMES, false, Some(GENERAL))] {
        let to = edge(&mut w, over, lower);
        w.press_and_drag(from, to);
        assert!(w.shows("channel-landing"), "{over}");
        w.release(to);
        assert_eq!(asked.take(), [moved_under(AFK, after)]);
        assert!(!w.shows("channel-landing"));
    }
    // The first one down, past the channel under it.
    let from = w.at(&channel(GENERAL));
    let to = edge(&mut w, AFK, true);
    w.press_and_drag(from, to);
    w.release(to);
    assert_eq!(asked.take(), [moved_under(GENERAL, Some(AFK))]);
}

#[gpui::test]
fn there_is_no_line_where_a_channel_would_stay(cx: &mut TestAppContext) {
    let (mut w, asked) = window(Permissions::MANAGE_CHANNELS, 0, cx);
    let from = w.at(&channel(AFK));
    let above = w.at(&format!("member-{ANA}")) + point(px(0.0), px(6.0));
    let itself = edge(&mut w, AFK, true);
    for to in [above, itself] {
        w.press_and_drag(from, to);
        assert!(w.shows("rail-carried") && !w.shows("channel-landing"));
        w.release(to);
    }
    assert_eq!(asked.take(), []);
}

#[gpui::test]
fn escape_lets_go_of_a_person_and_of_a_channel(cx: &mut TestAppContext) {
    let (mut w, asked) = window(Permissions::ADMINISTRATOR, 0, cx);
    let fronts = w.fronts();
    let general = w.at(&channel(GAMES));
    let top = edge(&mut w, GENERAL, false);
    let person = w.at(&format!("member-{MIA}"));
    let afk = w.at(&channel(AFK));
    for (from, to, mark) in [
        (person, general, "channel-lit"),
        (afk, top, "channel-landing"),
    ] {
        w.press_and_drag(from, to);
        assert!(w.shows(mark), "{mark}");
        w.keys("escape");
        assert!(!w.shows(mark) && !w.shows("rail-carried"), "{mark}");
        // The pointer goes on with the button held, and is let go over the same place.
        w.drag_to(to + point(px(2.0), px(0.0)));
        assert!(!w.shows("rail-carried"), "{mark}");
        w.release(to);
    }
    assert_eq!(asked.take(), []);
    assert_eq!(w.fronts(), fronts);
}

#[gpui::test]
fn a_release_the_window_did_not_see_lets_go(cx: &mut TestAppContext) {
    let (mut w, asked) = window(Permissions::MOVE_MEMBERS, 0, cx);
    let from = w.at(&format!("member-{MIA}"));
    let to = w.at(&channel(GAMES));
    w.press_and_drag(from, to);
    w.cx.simulate_mouse_move(to, None, gpui::Modifiers::default());
    assert!(!w.shows("rail-carried"));
    w.release(to);
    assert_eq!(asked.take(), []);
}

#[gpui::test]
fn without_the_right_nothing_is_dragged_and_a_press_is_a_click(cx: &mut TestAppContext) {
    let (mut w, asked) = window(Permissions::default(), 0, cx);
    let to = w.at(&channel(GAMES));
    for row in [format!("member-{MIA}"), channel(AFK)] {
        let from = w.at(&row);
        w.press_and_drag(from, to);
        assert!(!w.shows("rail-carried"), "{row}");
        w.release(to);
    }
    assert_eq!(asked.take(), []);
    assert_eq!(w.fronts(), [chat(AFK)]);
}

#[gpui::test]
fn a_row_that_can_be_dragged_is_still_clicked(cx: &mut TestAppContext) {
    let (mut w, asked) = window(Permissions::ADMINISTRATOR, 0, cx);
    w.click(&channel(GAMES));
    assert_eq!(w.fronts(), [chat(GAMES)]);
    w.click(&format!("member-{MIA}"));
    assert_eq!(w.fronts(), [Content::Profile(client_of(MIA))]);
    w.double_click(&channel(AFK));
    assert_eq!(w.fronts(), [chat(AFK)]);
    assert_eq!(asked.take(), []);
}

#[gpui::test]
fn our_own_row_is_never_dragged(cx: &mut TestAppContext) {
    let (mut w, asked) = window(Permissions::ADMINISTRATOR, 0, cx);
    let mut directory = w.model(|m| (*m.core.directory).clone());
    let ours = directory.voice[&client_of(MIA)].clone();
    directory.voice.insert(client_of(ME), ours);
    w.app.update(w.cx, |app, cx| {
        let directory = pylon_call_api::ClientEvent::Directory(std::sync::Arc::new(directory));
        app.hear_core_for_test(directory, cx);
    });
    w.cx.run_until_parked();
    let from = w.at(&format!("member-{ME}"));
    let to = w.at(&channel(GAMES));
    w.press_and_drag(from, to);
    assert!(!w.shows("rail-carried"));
    w.release(to);
    assert_eq!(asked.take(), []);
}
