use super::super::*;
use AttentionEffect::{Badge, Flash};

fn flashing(attention: &Attention) -> Vec<&str> {
    attention.flashing().collect()
}

/// What the host is asked, in order.
fn asked(effects: impl IntoIterator<Item = Option<AttentionEffect>>) -> Vec<AttentionEffect> {
    effects.into_iter().flatten().collect()
}

#[test]
fn the_count_goes_out_for_the_host_to_draw_on_the_taskbar_and_the_tray() {
    let mut attention = Attention::default();
    let effects = asked([
        attention.set_waiting(3, true),
        attention.set_waiting(0, true),
    ]);
    assert_eq!(effects, [Badge(3), Badge(0)]);
}

#[test]
fn the_number_is_all_that_is_said_whatever_draws_it() {
    let mut attention = Attention::default();
    assert_eq!(attention.set_waiting(3, true), Some(Badge(3)));
    assert_eq!(attention.count(), 3);
    assert_eq!(attention.set_waiting(0, true), Some(Badge(0)));
    assert_eq!(attention.count(), 0);
    assert_eq!(flashing(&attention), Vec::<&str>::new());
}

#[test]
fn a_count_is_told_once_until_it_changes() {
    let mut attention = Attention::default();
    let effects = asked([
        attention.set_waiting(3, true),
        attention.set_waiting(3, true),
        attention.set_waiting(3, false),
        attention.set_waiting(4, false),
        attention.set_waiting(4, true),
    ]);
    assert_eq!(effects, [Badge(3), Badge(0), Badge(4)]);
}

#[test]
fn a_count_is_held_to_9999() {
    let mut attention = Attention::default();
    assert_eq!(attention.set_waiting(9_999, true), Some(Badge(9_999)));
    assert_eq!(attention.set_waiting(10_000, true), None);
    assert_eq!(attention.set_waiting(usize::MAX, true), None);
    assert_eq!(attention.count(), BADGE_MAX);
}

#[test]
fn it_flashes_only_while_the_window_has_no_focus() {
    let mut attention = Attention::default();
    assert_eq!(attention.flash("dm:1", true), None);
    assert_eq!(attention.flash("dm:1", false), Some(Flash(true)));
}

#[test]
fn a_key_that_is_empty_or_too_long_does_not_flash() {
    let mut attention = Attention::default();
    assert_eq!(attention.flash("", false), None);
    assert_eq!(attention.flash(&"k".repeat(101), false), None);
    assert_eq!(attention.flash(&"k".repeat(100), false), Some(Flash(true)));
}

#[test]
fn the_flash_ends_with_the_last_thing_it_was_for() {
    let mut attention = Attention::default();
    let effects = asked([
        attention.flash("call:1", false),
        attention.flash("dm:2", false),
        attention.settle("call:1"),
        attention.settle("mention:9"),
    ]);
    assert_eq!(effects, [Flash(true), Flash(true)]);
    let effects = asked([attention.settle("dm:2"), attention.settle("dm:2")]);
    assert_eq!(effects, [Flash(false)]);
}

#[test]
fn gaining_the_focus_ends_the_flash_once() {
    let mut attention = Attention::default();
    assert_eq!(attention.settle_all(), None);
    let effects = asked([
        attention.flash("dm:1", false),
        attention.settle_all(),
        attention.settle_all(),
        attention.settle("dm:1"),
    ]);
    assert_eq!(effects, [Flash(true), Flash(false)]);
}

#[test]
fn a_window_that_is_gone_is_left_alone() {
    let mut attention = Attention::default();
    attention.window_gone();
    let effects = asked([
        attention.flash("dm:1", false),
        attention.set_waiting(1, true),
        attention.settle_all(),
    ]);
    assert_eq!(effects, []);
}

#[test]
fn the_state_can_be_read_without_applying_anything() {
    let mut attention = Attention::default();
    attention.set_waiting(2, true);
    attention.flash("dm:1", true);
    assert_eq!((attention.count(), flashing(&attention)), (2, vec![]));
    attention.flash("dm:1", false);
    assert_eq!((attention.count(), flashing(&attention)), (2, vec!["dm:1"]));
    attention.settle("dm:1");
    assert_eq!((attention.count(), flashing(&attention)), (2, vec![]));
}

#[test]
fn a_drawn_badge_writes_more_than_nine_as_9_plus() {
    assert_eq!(badge_label(1), "1");
    assert_eq!(badge_label(9), "9");
    assert_eq!(badge_label(10), "9+");
}
