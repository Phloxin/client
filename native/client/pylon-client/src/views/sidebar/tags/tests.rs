//! What of somebody's groups a row has room for.

use gpui::{Bounds, TestAppContext};
use pylon_chat_api::Permissions;
use pylon_client_state::Action;

use super::*;
use crate::views::{
    roles_popup::tests::{people, window},
    test_window::{MIA, TestWindow},
};

/// Every "+3" is 14 wide.
fn at(room: f32, name: f32, pills: &[f32], pictures: usize) -> (f32, Vec<f32>, usize) {
    let fit = fit(room, name, pills, pictures, |_| 14.0);
    (fit.name, fit.pills, fit.pictures)
}

#[test]
fn pills_give_way_first_from_the_last_then_pictures_and_the_name_last() {
    let pills = [50.0, 40.0, 25.0];
    // Two pictures take 36 and the gap before them; the pills 50, 40 and 25 and theirs.
    assert_eq!(
        at(300.0, 60.0, &pills, 2),
        (60.0, vec![50.0, 40.0, 25.0], 2)
    );
    // One that is shorter than what a cut one needs goes whole.
    assert_eq!(at(234.0, 60.0, &pills, 2), (60.0, vec![50.0, 40.0], 2));
    assert_eq!(at(200.0, 60.0, &pills, 2), (60.0, vec![50.0, 34.0], 2));
    assert_eq!(at(190.0, 60.0, &pills, 2), (60.0, vec![50.0], 2));
    assert_eq!(at(145.0, 60.0, &pills, 2), (60.0, vec![33.0], 2));
    assert_eq!(at(140.0, 60.0, &pills, 2), (60.0, vec![], 2));
    assert_eq!(at(103.0, 60.0, &pills, 2), (60.0, vec![], 1));
    assert_eq!(at(101.0, 60.0, &pills, 2), (60.0, vec![], 0));
    assert_eq!(at(70.0, 60.0, &pills, 2), (48.0, vec![], 0));
}

#[test]
fn nothing_is_ever_wider_than_the_row() {
    for room in 30..400 {
        for pictures in [0, 1, 5, 12] {
            for name in [10.0, 80.0, 500.0] {
                let room = room as f32;
                let (name, pills, shown) = at(room, name, &[44.0, 90.0, 20.0, 61.0], pictures);
                let mut taken = name;
                for (ix, pill) in pills.iter().enumerate() {
                    taken += pill + if ix == 0 { GAP } else { SMALL_GAP };
                }
                if pictures > 0 {
                    taken += GAP + shown as f32 * (PICTURE + SMALL_GAP);
                    taken += if shown < pictures { 14.0 } else { -SMALL_GAP };
                }
                assert!(taken <= room, "{taken} of {room} with {pictures}");
            }
        }
    }
}

fn wide(w: &mut TestWindow<'_>, width: f32) {
    let mut interface = w.model(|m| m.core.settings.interface.clone());
    interface.sidebar_width = width;
    let mut settings = w.model(|m| (*m.core.settings).clone());
    settings.interface = interface;
    w.app.update(w.cx, |app, cx| {
        let settings = pylon_call_api::ClientEvent::Settings(std::sync::Arc::new(settings));
        app.hear_core_for_test(settings, cx);
    });
    w.cx.run_until_parked();
}

fn inside(row: Bounds<gpui::Pixels>, part: Bounds<gpui::Pixels>) -> bool {
    part.left() >= row.left() && part.right() <= row.right()
}

#[gpui::test]
fn twelve_groups_fit_the_narrowest_sidebar_and_leave_the_name_whole(cx: &mut TestAppContext) {
    let (mut w, _) = window(Permissions::default(), 12, cx);
    wide(&mut w, theme::SIDEBAR_MIN_WIDTH);
    let row = w.bounds(&format!("member-{MIA}")).expect("the row");
    let name = w.bounds(&format!("name-{MIA}")).expect("the name");
    let more = w
        .bounds(&format!("badges-{MIA}-more"))
        .expect("the counter");
    assert!(inside(row, name) && inside(row, more));
    assert!(name.right() < more.left());
    let whole = w.cx.update(|window, _| {
        let style = window.text_style();
        width_of("mia", theme::TEXT_BASE, &style, window)
    });
    assert!(f32::from(name.size.width) >= whole - 1.0);
    let badge = |n: u64| format!("badge-{MIA}-{}", 300 + n);
    let shown = (1..=12).filter(|&n| w.shows(&badge(n))).count();
    assert!(shown < 12, "{shown}");
    for n in 1..=12 {
        assert!(!w.shows(&format!("tag-{MIA}-{}", 300 + n)));
        if let Some(badge) = w.bounds(&badge(n)) {
            assert!(inside(row, badge));
        }
    }

    // As wide as it gets, every picture and some of the names are there.
    wide(&mut w, theme::SIDEBAR_MAX_WIDTH);
    assert!((1..=12).all(|n| w.shows(&badge(n))));
    assert!(!w.shows(&format!("badges-{MIA}-more")));
    assert!(w.shows(&format!("tag-{MIA}-301")));
}

#[gpui::test]
fn the_people_have_names_of_groups_and_no_pictures(cx: &mut TestAppContext) {
    let (mut w, _) = people(Permissions::default(), 2, cx);
    wide(&mut w, 400.0);
    assert!(w.shows(&format!("tag-{MIA}-301")) && w.shows(&format!("tag-{MIA}-302")));
    assert!(!w.shows(&format!("badge-{MIA}-301")));
}

#[gpui::test]
fn each_of_the_two_is_turned_off_in_the_settings(cx: &mut TestAppContext) {
    let (mut w, _) = window(Permissions::default(), 2, cx);
    wide(&mut w, 500.0);
    let (tag, badge) = (format!("tag-{MIA}-301"), format!("badge-{MIA}-301"));
    assert!(w.shows(&tag) && w.shows(&badge));
    for (tags, icons) in [(false, true), (true, false), (false, false)] {
        let mut settings = w.model(|m| (*m.core.settings).clone());
        settings.appearance.group_tags = tags;
        settings.appearance.group_icons = icons;
        w.app.update(w.cx, |app, cx| {
            let settings = pylon_call_api::ClientEvent::Settings(std::sync::Arc::new(settings));
            app.hear_core_for_test(settings, cx);
        });
        w.cx.run_until_parked();
        w.act(Action::CloseMenu);
        assert_eq!((w.shows(&tag), w.shows(&badge)), (tags, icons));
    }
}
