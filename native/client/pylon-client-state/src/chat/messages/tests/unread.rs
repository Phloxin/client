use std::collections::{BTreeMap, BTreeSet};

use pylon_chat_api::{ChannelId, MessageId};

use super::support::*;
use crate::chat::messages::{
    BottomPanels, Cursors, Marker, MarkerPass, Markers, PanelId, ReadPass, ReadTracker,
    caught_up_chats, held_chats, next_markers, with_marker_seen, with_panel_at_bottom,
    without_marker,
};

fn marker(after: u64) -> Marker {
    Marker {
        after: id(after),
        seen: false,
    }
}

fn seen(after: u64) -> Marker {
    Marker {
        after: id(after),
        seen: true,
    }
}

fn markers(entries: &[(ChannelId, Marker)]) -> Markers {
    entries.iter().cloned().collect()
}

/// One pass for chat `a`: on screen and focused unless said otherwise, read up to 100, newest
/// message 105.
struct Pass {
    visible: Vec<ChannelId>,
    focused: bool,
    was_reading: Vec<ChannelId>,
    was_caught_up: Vec<ChannelId>,
    read_states: BTreeMap<ChannelId, Option<MessageId>>,
    last_message: BTreeMap<ChannelId, Option<MessageId>>,
}

impl Default for Pass {
    fn default() -> Self {
        Self {
            visible: vec![a()],
            focused: true,
            was_reading: Vec::new(),
            was_caught_up: Vec::new(),
            read_states: cursor_map(&[(a(), Some(100))]),
            last_message: cursor_map(&[(a(), Some(105))]),
        }
    }
}

impl Pass {
    /// The markers after the pass, or `None` when it changes nothing.
    fn run(&self, before: &Markers) -> Option<Markers> {
        let visible = set(&self.visible);
        let reading = if self.focused {
            visible.clone()
        } else {
            BTreeSet::new()
        };
        next_markers(
            before,
            &MarkerPass {
                visible: &visible,
                reading: &reading,
                was_reading: &set(&self.was_reading),
                was_caught_up: &set(&self.was_caught_up),
                read_states: &self.read_states,
                last_message: &self.last_message,
            },
        )
    }

    fn after(&self, before: &Markers) -> Markers {
        self.run(before).unwrap_or_else(|| before.clone())
    }
}

fn read_to(n: Option<u64>) -> BTreeMap<ChannelId, Option<MessageId>> {
    cursor_map(&[(a(), n)])
}

fn opened() -> Markers {
    Pass::default().after(&Markers::new())
}

#[test]
fn opening_an_unread_chat_marks_where_the_unread_part_starts_at_the_old_cursor() {
    assert_eq!(opened(), markers(&[(a(), marker(100))]));
}

#[test]
fn opening_a_chat_with_nothing_unread_leaves_it_without_a_marker() {
    let pass = Pass {
        read_states: read_to(Some(105)),
        ..Pass::default()
    };
    assert_eq!(pass.after(&Markers::new()), Markers::new());
}

#[test]
fn staying_in_the_chat_while_messages_arrive_and_are_acked_keeps_the_marker() {
    let opened = opened();
    // The ack moved the cursor to 105, then 106 and 107 arrived and were acked.
    let later = Pass {
        was_reading: vec![a()],
        read_states: read_to(Some(107)),
        last_message: read_to(Some(107)),
        ..Pass::default()
    };
    assert_eq!(later.run(&opened), None);
    // An ack from another session moves the cursor past the marker: still kept.
    let acked = Pass {
        was_reading: vec![a()],
        read_states: read_to(Some(120)),
        ..Pass::default()
    };
    assert_eq!(acked.run(&opened), None);
}

#[test]
fn losing_window_focus_keeps_the_marker() {
    let blurred = Pass {
        focused: false,
        was_reading: vec![a()],
        read_states: read_to(Some(105)),
        ..Pass::default()
    };
    assert_eq!(blurred.run(&opened()), None);
}

#[test]
fn regaining_focus_after_being_caught_up_with_new_messages_moves_the_marker_to_the_cursor() {
    // Read up to 105 before the window lost focus; 106..=109 came in meanwhile.
    let back = Pass {
        was_caught_up: vec![a()],
        read_states: read_to(Some(105)),
        last_message: read_to(Some(109)),
        ..Pass::default()
    };
    assert_eq!(back.after(&opened()), markers(&[(a(), marker(105))]));
}

#[test]
fn regaining_focus_after_being_caught_up_with_nothing_new_removes_the_marker() {
    let back = Pass {
        was_caught_up: vec![a()],
        read_states: read_to(Some(105)),
        last_message: read_to(Some(105)),
        ..Pass::default()
    };
    assert_eq!(back.after(&opened()), Markers::new());
}

#[test]
fn regaining_focus_without_having_been_caught_up_keeps_the_marker_whatever_came_in() {
    let opened = opened();
    let more = Pass {
        last_message: read_to(Some(109)),
        ..Pass::default()
    };
    assert_eq!(more.run(&opened), None);
    // Another session acked everything meanwhile: still kept.
    let acked = Pass {
        read_states: read_to(Some(109)),
        last_message: read_to(Some(109)),
        ..Pass::default()
    };
    assert_eq!(acked.run(&opened), None);
    // A seen divider stays seen.
    assert_eq!(more.run(&markers(&[(a(), seen(100))])), None);
}

#[test]
fn regaining_focus_without_having_been_caught_up_and_without_a_marker_marks_an_unread_cursor() {
    let unread = Pass {
        last_message: read_to(Some(109)),
        ..Pass::default()
    };
    assert_eq!(
        unread.after(&Markers::new()),
        markers(&[(a(), marker(100))])
    );
    let read = Pass {
        read_states: read_to(Some(109)),
        last_message: read_to(Some(109)),
        ..Pass::default()
    };
    assert_eq!(read.after(&Markers::new()), Markers::new());
}

#[test]
fn a_message_arriving_while_the_window_is_in_the_background_marks_the_cursor_at_once() {
    let nothing_new = Pass {
        focused: false,
        last_message: read_to(Some(100)),
        ..Pass::default()
    };
    let caught_up = nothing_new.after(&Markers::new());
    assert_eq!(caught_up, Markers::new());
    let background = Pass {
        focused: false,
        ..Pass::default()
    };
    let arrived = background.after(&caught_up);
    assert_eq!(arrived, markers(&[(a(), marker(100))]));
    // Coming back to the window keeps that divider where it is.
    let seen = with_marker_seen(&arrived, &a(), &id(100)).expect("the marker is seen");
    let back = Pass {
        was_caught_up: vec![a()],
        ..Pass::default()
    };
    assert_eq!(back.run(&seen), None);
}

#[test]
fn a_chat_that_leaves_the_screen_loses_its_marker_focused_or_not() {
    let gone = Pass {
        visible: Vec::new(),
        was_reading: vec![a()],
        ..Pass::default()
    };
    assert_eq!(gone.after(&opened()), Markers::new());
    let unfocused = Pass {
        visible: Vec::new(),
        focused: false,
        ..Pass::default()
    };
    assert_eq!(unfocused.after(&opened()), Markers::new());
}

#[test]
fn other_chats_keep_their_markers() {
    let pass = Pass {
        visible: vec![a(), b()],
        was_reading: vec![b()],
        ..Pass::default()
    };
    let next = pass.after(&markers(&[(b(), marker(7))]));
    assert_eq!(next, markers(&[(a(), marker(100)), (b(), marker(7))]));
}

#[test]
fn a_channel_never_read_gets_no_marker() {
    let never = Pass {
        read_states: read_to(None),
        ..Pass::default()
    };
    assert_eq!(never.after(&Markers::new()), Markers::new());
    let unheard = Pass {
        read_states: BTreeMap::new(),
        ..Pass::default()
    };
    assert_eq!(unheard.after(&Markers::new()), Markers::new());
}

#[test]
fn an_empty_channel_is_not_unread() {
    let pass = Pass {
        last_message: read_to(None),
        ..Pass::default()
    };
    assert_eq!(pass.after(&Markers::new()), Markers::new());
}

#[test]
fn the_markers_passed_in_are_never_changed() {
    let before = markers(&[(a(), marker(90)), (chan(26), marker(1))]);
    let kept = before.clone();
    let pass = Pass {
        was_caught_up: vec![a()],
        ..Pass::default()
    };
    assert_eq!(pass.after(&before), markers(&[(a(), marker(100))]));
    assert_eq!(before, kept);
}

#[test]
fn a_pass_with_nothing_to_change_says_so() {
    let before = markers(&[(a(), marker(100))]);
    let reading = Pass {
        was_reading: vec![a()],
        ..Pass::default()
    };
    assert_eq!(reading.run(&before), None);
    assert_eq!(Pass::default().run(&before), None);
}

#[test]
fn removing_a_marker_drops_one_chat_and_leaves_an_absent_one_alone() {
    let before = markers(&[(a(), marker(1)), (b(), marker(2))]);
    let kept = before.clone();
    assert_eq!(
        without_marker(&before, &a()),
        Some(markers(&[(b(), marker(2))]))
    );
    assert_eq!(before, kept);
    assert_eq!(without_marker(&before, &chan(3)), None);
}

#[test]
fn a_marker_is_seen_only_by_the_report_measured_for_it() {
    let before = markers(&[(a(), marker(100))]);
    let after = with_marker_seen(&before, &a(), &id(100)).expect("the marker is seen");
    assert_eq!(after, markers(&[(a(), seen(100))]));
    assert_eq!(before, markers(&[(a(), marker(100))]));
    assert_eq!(with_marker_seen(&after, &a(), &id(100)), None);
    // A report for a marker since replaced, or for a chat without one.
    assert_eq!(with_marker_seen(&before, &a(), &id(90)), None);
    assert_eq!(with_marker_seen(&before, &b(), &id(100)), None);
}

#[test]
fn a_panel_at_bottom_changes_only_on_a_change_and_a_panel_can_move_to_another_chat() {
    let none = BottomPanels::new();
    let one = with_panel_at_bottom(&none, 1, &a(), true).expect("a new entry");
    assert_eq!(one, BottomPanels::from([(1, a())]));
    assert_eq!(with_panel_at_bottom(&one, 1, &a(), true), None);
    assert_eq!(with_panel_at_bottom(&none, 1, &a(), false), None);
    assert_eq!(
        with_panel_at_bottom(&one, 1, &b(), true),
        Some(BottomPanels::from([(1, b())]))
    );
    assert_eq!(
        with_panel_at_bottom(&one, 1, &a(), false),
        Some(BottomPanels::new())
    );
    assert_eq!(one, BottomPanels::from([(1, a())]));
}

#[test]
fn being_caught_up_needs_focus_the_bottom_of_the_present_and_no_divider_left_to_see() {
    let reading = set(&[a(), b(), chan(3), chan(4)]);
    let at_bottom = set(&[a(), b(), chan(3)]);
    let held = markers(&[(b(), marker(1)), (chan(3), seen(2)), (chan(4), seen(3))]);
    assert_eq!(
        caught_up_chats(&reading, &at_bottom, &held),
        set(&[a(), chan(3)])
    );
    assert_eq!(
        caught_up_chats(&BTreeSet::new(), &at_bottom, &held),
        BTreeSet::new()
    );
}

/// The whole read pass over one or more chats: what is on screen, window focus, where each
/// panel's list is, the cursors and the acknowledgements sent. Every step runs a pass.
struct Session {
    visible: BTreeSet<ChannelId>,
    focused: bool,
    panels: BottomPanels,
    tracker: ReadTracker,
    cursors: Cursors,
    connected: bool,
    acks: Vec<(ChannelId, u64)>,
}

fn panel(channel: &ChannelId) -> PanelId {
    channel.as_u64().unwrap_or_default()
}

impl Session {
    fn new(read_states: &[(ChannelId, u64)], last_message: &[(ChannelId, u64)]) -> Self {
        let mut cursors = Cursors::default();
        for (channel, n) in read_states {
            cursors.read(channel.clone(), Some(id(*n)));
        }
        for (channel, n) in last_message {
            cursors.channel_updated(channel.clone(), Some(id(*n)));
        }
        Self {
            visible: BTreeSet::new(),
            focused: true,
            panels: BottomPanels::new(),
            tracker: ReadTracker::default(),
            cursors,
            connected: true,
            acks: Vec::new(),
        }
    }

    fn run(&mut self) -> &mut Self {
        let at_bottom = self.panels.values().cloned().collect();
        let acks = self.tracker.run(
            &ReadPass {
                visible: &self.visible,
                focused: self.focused,
                known: &set(&[a(), b()]),
                at_bottom: &at_bottom,
                online: self.connected,
            },
            &mut self.cursors,
        );
        self.acks.extend(
            acks.into_iter()
                .map(|(channel, n)| (channel, n.and_then(|n| n.as_u64()).unwrap_or_default())),
        );
        self
    }

    fn open(&mut self, channel: ChannelId) -> &mut Self {
        self.visible.insert(channel);
        self.run()
    }

    fn close(&mut self, channel: ChannelId) -> &mut Self {
        self.visible.remove(&channel);
        if let Some(next) = with_panel_at_bottom(&self.panels, panel(&channel), &channel, false) {
            self.panels = next;
        }
        self.run()
    }

    fn blur(&mut self) -> &mut Self {
        self.focused = false;
        self.run()
    }

    fn focus(&mut self) -> &mut Self {
        self.focused = true;
        self.run()
    }

    /// The chat's panel reports its list at, or away from, the bottom of the present.
    fn bottom(&mut self, channel: ChannelId, at_bottom: bool) -> &mut Self {
        if let Some(next) = with_panel_at_bottom(&self.panels, panel(&channel), &channel, at_bottom)
        {
            self.panels = next;
        }
        self.run()
    }

    /// The panel reports the divider of the marker it shows as seen.
    fn see(&mut self, channel: ChannelId) -> &mut Self {
        if let Some(after) = self.marker(&channel).map(|m| m.after)
            && let Some(next) = with_marker_seen(&self.tracker.markers, &channel, &after)
        {
            self.tracker.markers = next;
        }
        self.run()
    }

    fn remove_marker(&mut self, channel: ChannelId) -> &mut Self {
        if let Some(next) = without_marker(&self.tracker.markers, &channel) {
            self.tracker.markers = next;
        }
        self.run()
    }

    /// The connection drops, and with it the markers and every earlier pass.
    fn disconnect(&mut self) -> &mut Self {
        self.connected = false;
        self.tracker.clear();
        self.run()
    }

    fn reconnect(&mut self) -> &mut Self {
        self.connected = true;
        self.run()
    }

    fn arrive(&mut self, channel: ChannelId, n: u64) -> &mut Self {
        self.cursors.channel_updated(channel, Some(id(n)));
        self.run()
    }

    fn marker(&self, channel: &ChannelId) -> Option<Marker> {
        self.tracker.markers().get(channel).cloned()
    }

    fn unread(&self, channel: &ChannelId) -> bool {
        self.cursors.is_unread(channel)
    }

    fn acked(&self) -> Vec<(ChannelId, u64)> {
        self.acks.clone()
    }
}

/// Chat `a` read up to `read`, its newest message `last`.
fn chat(read: u64, last: u64) -> Session {
    Session::new(&[(a(), read)], &[(a(), last)])
}

#[test]
fn an_unread_chat_with_its_divider_above_the_view_is_acked_once_seen_and_at_the_bottom() {
    let mut s = chat(100, 150);
    s.open(a());
    assert_eq!(s.marker(&a()), Some(marker(100)));
    assert_eq!(s.acked(), []);
    s.bottom(a(), true);
    assert_eq!(s.acked(), []);
    s.bottom(a(), false).see(a());
    assert_eq!(s.acked(), []);
    s.bottom(a(), true);
    assert_eq!(s.acked(), [(a(), 150)]);
    assert!(!s.unread(&a()));
    // The divider stays where it was while reading on.
    assert_eq!(s.marker(&a()), Some(seen(100)));
}

#[test]
fn a_divider_in_view_at_open_is_seen_at_once_and_the_chat_acked() {
    let mut s = chat(100, 103);
    s.open(a()).bottom(a(), true).see(a());
    assert_eq!(s.acked(), [(a(), 103)]);
}

#[test]
fn a_message_arriving_while_scrolled_up_stays_unread_until_the_bottom_is_reached() {
    let mut s = chat(100, 100);
    s.open(a()).bottom(a(), true);
    assert_eq!(s.marker(&a()), None);
    s.arrive(a(), 101);
    assert_eq!(s.acked(), [(a(), 101)]);
    s.bottom(a(), false).arrive(a(), 102).arrive(a(), 103);
    assert!(s.unread(&a()));
    assert_eq!(s.acked(), [(a(), 101)]);
    s.bottom(a(), true);
    assert_eq!(s.acked(), [(a(), 101), (a(), 103)]);
}

#[test]
fn nothing_is_acked_while_the_window_has_no_focus_even_at_the_bottom() {
    let mut s = chat(100, 100);
    s.open(a()).bottom(a(), true).blur().arrive(a(), 101);
    assert_eq!(s.acked(), []);
    s.focus();
    // Caught up when the window lost focus: the new message gets a divider, which has to be seen
    // before the ack.
    assert_eq!(s.marker(&a()), Some(marker(100)));
    assert_eq!(s.acked(), []);
    s.see(a());
    assert_eq!(s.acked(), [(a(), 101)]);
}

#[test]
fn coming_back_to_the_window_after_being_caught_up_with_nothing_new_removes_the_divider() {
    let mut s = chat(100, 103);
    s.open(a()).bottom(a(), true).see(a());
    s.blur().focus();
    assert_eq!(s.marker(&a()), None);
}

#[test]
fn coming_back_to_the_window_while_scrolled_up_keeps_the_divider_new_messages_or_not() {
    let mut s = chat(100, 150);
    s.open(a()).bottom(a(), true).see(a()).bottom(a(), false);
    s.blur().focus();
    assert_eq!(s.marker(&a()), Some(seen(100)));
    s.blur().arrive(a(), 160).focus();
    assert_eq!(s.marker(&a()), Some(seen(100)));
    assert_eq!(s.acked(), [(a(), 150)]);
    s.bottom(a(), true);
    assert_eq!(s.acked(), [(a(), 150), (a(), 160)]);
}

#[test]
fn coming_back_to_the_window_before_the_divider_was_seen_keeps_it_unseen() {
    let mut s = chat(100, 150);
    s.open(a())
        .bottom(a(), true)
        .blur()
        .arrive(a(), 151)
        .focus();
    assert_eq!(s.marker(&a()), Some(marker(100)));
    assert_eq!(s.acked(), []);
}

#[test]
fn a_removed_marker_acks_at_once_at_the_bottom_and_once_back_at_the_bottom_when_detached() {
    let mut at_bottom = chat(100, 150);
    at_bottom.open(a()).bottom(a(), true).remove_marker(a());
    assert_eq!(at_bottom.marker(&a()), None);
    assert_eq!(at_bottom.acked(), [(a(), 150)]);

    let mut detached = chat(100, 150);
    // The window stops short of the present: its panel is not at the bottom of the present.
    detached.open(a()).remove_marker(a());
    assert_eq!(detached.marker(&a()), None);
    assert_eq!(detached.acked(), []);
    detached.bottom(a(), true);
    assert_eq!(detached.acked(), [(a(), 150)]);
}

#[test]
fn after_removing_the_marker_while_scrolled_up_coming_back_to_the_window_marks_the_cursor_again() {
    let mut s = chat(100, 150);
    s.open(a()).remove_marker(a()).blur().focus();
    assert_eq!(s.marker(&a()), Some(marker(100)));
}

#[test]
fn a_chat_left_unread_shows_its_divider_at_the_old_cursor_when_opened_again() {
    let mut s = chat(100, 150);
    s.open(a()).bottom(a(), false).see(a());
    s.close(a());
    assert_eq!(s.marker(&a()), None);
    assert_eq!(s.acked(), []);
    s.arrive(a(), 170).open(a());
    assert_eq!(s.marker(&a()), Some(marker(100)));
}

#[test]
fn a_channel_never_read_gets_no_divider_and_is_acked_at_the_bottom() {
    let mut s = Session::new(&[], &[(a(), 150)]);
    s.open(a());
    assert_eq!(s.marker(&a()), None);
    assert_eq!(s.acked(), []);
    s.bottom(a(), true);
    assert_eq!(s.acked(), [(a(), 150)]);
}

#[test]
fn each_chat_is_judged_on_its_own() {
    let mut s = Session::new(&[(a(), 100), (b(), 200)], &[(a(), 100), (b(), 200)]);
    s.open(a()).open(b()).bottom(a(), true);
    s.arrive(a(), 101).arrive(b(), 201);
    assert_eq!(s.acked(), [(a(), 101)]);
    assert!(s.unread(&b()));
}

#[test]
fn an_ack_is_held_at_the_bottom_with_the_bar_up_for_a_divider_not_seen() {
    let reading = set(&[a(), b(), chan(3), chan(4)]);
    let at_bottom = set(&[a(), b(), chan(3)]);
    let held = markers(&[(a(), marker(1)), (b(), seen(2)), (chan(4), marker(3))]);
    assert_eq!(held_chats(&reading, &at_bottom, &held), set(&[a()]));
    assert_eq!(
        held_chats(&BTreeSet::new(), &at_bottom, &held),
        BTreeSet::new()
    );
}

/// An unread chat opened at its newest messages, with the divider above the view: its
/// acknowledgement is held.
fn held_at_bottom() -> Session {
    let mut s = chat(100, 150);
    s.open(a()).bottom(a(), true);
    s
}

#[test]
fn a_held_ack_is_sent_when_the_divider_is_seen_at_the_bottom() {
    let mut s = held_at_bottom();
    assert_eq!(s.acked(), []);
    s.see(a());
    assert_eq!(s.acked(), [(a(), 150)]);
}

#[test]
fn a_held_ack_is_sent_when_the_marker_is_removed() {
    let mut s = held_at_bottom();
    s.remove_marker(a());
    assert_eq!(s.acked(), [(a(), 150)]);
}

#[test]
fn a_held_ack_is_sent_when_the_chat_leaves_the_screen_from_the_bottom() {
    let mut s = held_at_bottom();
    s.arrive(a(), 151).close(a());
    assert_eq!(s.acked(), [(a(), 151)]);
    assert!(!s.unread(&a()));
}

#[test]
fn leaving_the_bottom_drops_a_held_ack_and_leaving_the_chat_then_keeps_it_unread() {
    let mut scrolled = held_at_bottom();
    scrolled.bottom(a(), false).close(a());
    assert_eq!(scrolled.acked(), []);
    assert!(scrolled.unread(&a()));
    // The bar's jump: the list leaves the bottom and the divider is seen there.
    let mut jumped = held_at_bottom();
    jumped.bottom(a(), false).see(a()).close(a());
    assert_eq!(jumped.acked(), []);
    assert!(jumped.unread(&a()));
}

#[test]
fn coming_back_to_the_bottom_holds_the_ack_again_and_leaving_from_there_sends_it() {
    let mut s = held_at_bottom();
    s.bottom(a(), false).bottom(a(), true);
    assert_eq!(s.acked(), []);
    s.close(a());
    assert_eq!(s.acked(), [(a(), 150)]);
}

#[test]
fn losing_window_focus_while_held_sends_nothing_and_regaining_it_holds_again() {
    let mut s = held_at_bottom();
    s.blur();
    assert_eq!(s.acked(), []);
    // Leaving the chat while the window has no focus: nothing either.
    let mut away = held_at_bottom();
    away.blur().close(a());
    assert_eq!(away.acked(), []);
    assert!(away.unread(&a()));
    // Back with focus, the divider is kept unseen and the hold resumes.
    s.focus();
    assert_eq!(s.marker(&a()), Some(marker(100)));
    assert_eq!(s.acked(), []);
    s.close(a());
    assert_eq!(s.acked(), [(a(), 150)]);
}

#[test]
fn a_disconnect_while_held_sends_nothing() {
    let mut s = held_at_bottom();
    s.disconnect().close(a()).reconnect();
    assert_eq!(s.acked(), []);
    assert!(s.unread(&a()));
}
