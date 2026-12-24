//! Where each chat's "New" divider sits and when a chat is acknowledged as read.
//!
//! A chat is acknowledged only once caught up, so its marker keeps the read cursor from before: the
//! divider stays put while you read and while new messages arrive, and moves only when you come
//! back to the chat or the window.

use std::collections::{BTreeMap, BTreeSet};

use pylon_chat_api::{ChannelId, MessageId};

use super::cursor::{Cursors, is_channel_unread};

/// A chat's divider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Marker {
    /// The read cursor the chat had when you started reading it: the divider goes above the first
    /// message after it.
    pub after: MessageId,
    /// The divider has been in view, so the unread bar does not come back for it.
    pub seen: bool,
}

impl Marker {
    fn unseen(after: MessageId) -> Self {
        Self { after, seen: false }
    }
}

/// The markers, by chat.
pub type Markers = BTreeMap<ChannelId, Marker>;

/// A place that lists a chat: a tab or a pane.
pub type PanelId = u64;

/// The panels whose list is at the bottom of a window that reaches the present, and the chat each
/// lists.
pub type BottomPanels = BTreeMap<PanelId, ChannelId>;

/// What one pass over the markers is judged on.
#[derive(Debug, Clone, Copy)]
pub struct MarkerPass<'a> {
    /// The chats on screen.
    pub visible: &'a BTreeSet<ChannelId>,
    /// The chats on screen while the window has focus.
    pub reading: &'a BTreeSet<ChannelId>,
    /// `reading` on the pass before.
    pub was_reading: &'a BTreeSet<ChannelId>,
    /// The chats caught up on the last pass made while the window had focus.
    pub was_caught_up: &'a BTreeSet<ChannelId>,
    /// The cursors as they are before this pass acknowledges anything.
    pub read_states: &'a BTreeMap<ChannelId, Option<MessageId>>,
    /// Each chat's newest message.
    pub last_message: &'a BTreeMap<ChannelId, Option<MessageId>>,
}

/// The markers after one pass, or `None` when nothing changes.
///
/// A chat that left the screen loses its marker. A chat that starts being read gets one at its
/// cursor when it has something unread and none yet. One that was caught up and starts being read
/// again (the window regained focus) has its marker replaced from the cursor, or removed when
/// nothing is unread: what it showed had been read. A chat on screen that nobody is reading gets
/// one as soon as it has something unread, so the divider can be seen without focusing the window.
/// A channel never read gets none.
pub fn next_markers(markers: &Markers, pass: &MarkerPass<'_>) -> Option<Markers> {
    let mut next = markers.clone();
    next.retain(|channel, _| pass.visible.contains(channel));
    let unread_cursor = |channel: &ChannelId| {
        let cursor = pass.read_states.get(channel).and_then(Option::as_ref)?;
        let last = pass.last_message.get(channel).and_then(Option::as_ref);
        is_channel_unread(last, Some(cursor)).then(|| cursor.clone())
    };
    for channel in pass.reading {
        if pass.was_reading.contains(channel) {
            continue;
        }
        let cursor = unread_cursor(channel);
        if !pass.was_caught_up.contains(channel) {
            if let Some(cursor) = cursor {
                next.entry(channel.clone())
                    .or_insert_with(|| Marker::unseen(cursor));
            }
        } else if let Some(cursor) = cursor {
            if next.get(channel).is_none_or(|m| m.after != cursor) {
                next.insert(channel.clone(), Marker::unseen(cursor));
            }
        } else {
            next.remove(channel);
        }
    }
    for channel in pass.visible {
        if pass.reading.contains(channel) || next.contains_key(channel) {
            continue;
        }
        if let Some(cursor) = unread_cursor(channel) {
            next.insert(channel.clone(), Marker::unseen(cursor));
        }
    }
    (next != *markers).then_some(next)
}

/// The chats that are acknowledged as read: being read, at the bottom of the present, and with no
/// divider still to be seen.
pub fn caught_up_chats(
    reading: &BTreeSet<ChannelId>,
    at_bottom: &BTreeSet<ChannelId>,
    markers: &Markers,
) -> BTreeSet<ChannelId> {
    reading
        .iter()
        .filter(|c| at_bottom.contains(*c) && markers.get(*c).is_none_or(|m| m.seen))
        .cloned()
        .collect()
}

/// The chats whose acknowledgement is held: being read and at the bottom of the present, with a
/// divider not seen yet. Seeing the divider or marking as read sends it; so does leaving the chat
/// from there, since its newest messages were in view. Leaving the bottom first drops it.
pub fn held_chats(
    reading: &BTreeSet<ChannelId>,
    at_bottom: &BTreeSet<ChannelId>,
    markers: &Markers,
) -> BTreeSet<ChannelId> {
    reading
        .iter()
        .filter(|c| at_bottom.contains(*c) && markers.get(*c).is_some_and(|m| !m.seen))
        .cloned()
        .collect()
}

/// The markers with `channel`'s divider seen, if its marker is still the one after `after`. `None`
/// when that changes nothing.
pub fn with_marker_seen(
    markers: &Markers,
    channel: &ChannelId,
    after: &MessageId,
) -> Option<Markers> {
    let marker = markers.get(channel)?;
    if marker.seen || &marker.after != after {
        return None;
    }
    let mut next = markers.clone();
    next.insert(
        channel.clone(),
        Marker {
            after: after.clone(),
            seen: true,
        },
    );
    Some(next)
}

/// The markers without `channel`'s: you sent a message there, or put it away. `None` when it had
/// none.
pub fn without_marker(markers: &Markers, channel: &ChannelId) -> Option<Markers> {
    markers.contains_key(channel).then(|| {
        let mut next = markers.clone();
        next.remove(channel);
        next
    })
}

/// The panels with `panel`'s entry set or dropped. `None` when that changes nothing.
pub fn with_panel_at_bottom(
    panels: &BottomPanels,
    panel: PanelId,
    channel: &ChannelId,
    at_bottom: bool,
) -> Option<BottomPanels> {
    let unchanged = if at_bottom {
        panels.get(&panel) == Some(channel)
    } else {
        !panels.contains_key(&panel)
    };
    if unchanged {
        return None;
    }
    let mut next = panels.clone();
    if at_bottom {
        next.insert(panel, channel.clone());
    } else {
        next.remove(&panel);
    }
    Some(next)
}

/// What one read pass is made from, besides the cursors.
#[derive(Debug, Clone, Copy)]
pub struct ReadPass<'a> {
    /// The chats on screen.
    pub visible: &'a BTreeSet<ChannelId>,
    /// The window has focus.
    pub focused: bool,
    /// The channels that exist: only these are read or acknowledged.
    pub known: &'a BTreeSet<ChannelId>,
    /// The chats listed at the bottom of a window that reaches the present.
    pub at_bottom: &'a BTreeSet<ChannelId>,
    /// An acknowledgement can be sent.
    pub online: bool,
}

/// The markers, and what the next pass needs to know about the last.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReadTracker {
    pub(super) markers: Markers,
    reading: BTreeSet<ChannelId>,
    caught_up: BTreeSet<ChannelId>,
    held: BTreeSet<ChannelId>,
}

impl ReadTracker {
    pub fn markers(&self) -> &Markers {
        &self.markers
    }

    /// Moves the markers on from the cursors as they are, then acknowledges every chat that is
    /// caught up, and every chat that left the screen with its acknowledgement held. The cursors
    /// are moved at once; the returned pairs are what to tell the server.
    pub fn run(
        &mut self,
        pass: &ReadPass<'_>,
        cursors: &mut Cursors,
    ) -> Vec<(ChannelId, Option<MessageId>)> {
        let reading: BTreeSet<ChannelId> = if pass.focused {
            pass.visible.intersection(pass.known).cloned().collect()
        } else {
            BTreeSet::new()
        };
        let was_reading = std::mem::replace(&mut self.reading, reading);
        let next = next_markers(
            &self.markers,
            &MarkerPass {
                visible: pass.visible,
                reading: &self.reading,
                was_reading: &was_reading,
                was_caught_up: &self.caught_up,
                read_states: &cursors.read_states,
                last_message: &cursors.last_message,
            },
        );
        if let Some(next) = next {
            self.markers = next;
        }
        // Judged on this pass's markers: a divider placed just now is not seen yet.
        let caught_up = caught_up_chats(&self.reading, pass.at_bottom, &self.markers);
        if pass.focused {
            self.caught_up.clone_from(&caught_up);
        }
        let released: Vec<ChannelId> = self
            .held
            .iter()
            .filter(|c| !pass.visible.contains(*c) && pass.known.contains(*c))
            .cloned()
            .collect();
        self.held = held_chats(&self.reading, pass.at_bottom, &self.markers);
        if !pass.online {
            return Vec::new();
        }
        let due = if pass.focused {
            caught_up
        } else {
            BTreeSet::new()
        };
        let mut acks = Vec::new();
        for channel in due.into_iter().chain(released) {
            // Follow the newest id down as well as up: after a delete the one acknowledged may be
            // gone.
            let latest = cursors.last_message(&channel).cloned();
            if latest.as_ref() != cursors.read_state(&channel) {
                cursors.read(channel.clone(), latest.clone());
                acks.push((channel, latest));
            }
        }
        acks
    }

    /// The next pass takes every chat on screen as newly being read: what was said while the
    /// connection was lost gets its divider.
    pub(super) fn read_again(&mut self) {
        self.reading.clear();
    }

    /// Forgets the markers and every pass before: the connection is gone.
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    pub(super) fn forget(&mut self, channel: &ChannelId) {
        self.markers.remove(channel);
        self.reading.remove(channel);
        self.caught_up.remove(channel);
        self.held.remove(channel);
    }
}
