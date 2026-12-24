//! The people as the filter and the search leave them, and those who are banned.

use gpui::TestAppContext;
use pylon_chat_api::{AdminAsk, Permissions};

use crate::views::{
    roles_popup::tests::{people, window},
    test_window::{ANA, MIA, connected, open},
};

const BANNED: &str = "banned-41";

#[gpui::test]
fn people_are_shown_who_have_anything_that_is_picked(cx: &mut TestAppContext) {
    let (mut w, _) = people(Permissions::default(), 2, cx);
    let (mia, ana) = (format!("person-{MIA}"), format!("person-{ANA}"));
    w.click("people-filter");
    w.click("filter-group-301");
    assert!(w.shows("filter-group-301-ticked"));
    assert!(w.shows(&mia) && !w.shows(&ana));
    // Nobody is in it, and mia still has the other.
    w.click("filter-group-304");
    assert!(w.shows(&mia));
    w.click("filter-group-301");
    assert!(!w.shows(&mia) && w.shows("people-none"));
    w.click("filter-role-6");
    assert!(w.shows(&mia));
    w.click("filter-clear");
    assert!(w.shows(&mia) && w.shows(&ana) && !w.shows("filter-clear"));
    w.keys("escape");
    assert!(!w.shows("people-filter-panel"));
}

#[gpui::test]
fn the_banned_are_listed_for_whoever_may_lift_a_ban(cx: &mut TestAppContext) {
    let (mut w, asked) = people(Permissions::BAN_MEMBERS, 0, cx);
    w.right_click(BANNED);
    w.click("member-menu-unban");
    assert_eq!(asked.take(), [AdminAsk::Unban(41.into())]);
    w.click("people-search");
    w.type_text("hars");
    assert!(w.shows(BANNED) && !w.shows(&format!("person-{MIA}")));
    w.type_text("x");
    assert!(!w.shows(BANNED) && w.shows("people-none"));
}

#[gpui::test]
fn the_menu_of_somebody_banned_opens_from_the_keyboard(cx: &mut TestAppContext) {
    let (mut w, asked) = people(Permissions::BAN_MEMBERS, 0, cx);
    w.click(BANNED);
    w.keys("shift-f10");
    w.keys("down enter");
    assert_eq!(asked.take(), [AdminAsk::Unban(41.into())]);
}

#[gpui::test]
fn without_the_rights_there_is_neither_plus_nor_ban(cx: &mut TestAppContext) {
    let (mut w, _) = people(Permissions::default(), 0, cx);
    assert!(w.shows("people-filter"));
    assert!(!w.shows(BANNED) && !w.shows("sidebar-add-channel"));
}

#[gpui::test]
fn before_the_roles_are_here_there_is_nothing_to_filter_by(cx: &mut TestAppContext) {
    let mut w = open(connected(), cx);
    w.click("tab-people");
    assert!(w.shows("people-search") && !w.shows("people-filter"));
}

#[gpui::test]
fn the_plus_beside_the_tabs_makes_a_channel_at_the_end(cx: &mut TestAppContext) {
    let (mut w, asked) = window(Permissions::MANAGE_CHANNELS, 0, cx);
    w.click("sidebar-add-channel");
    w.type_text("Attic");
    w.keys("enter");
    let made = AdminAsk::CreateChannel {
        name: "Attic".into(),
        user_limit: 0,
        after: None,
    };
    assert_eq!(asked.take(), [made]);
}
