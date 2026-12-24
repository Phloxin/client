//! What moves in the list of channels: a channel that comes or gets another place, one that folds,
//! somebody who joins one. Kept by the view, since a row is drawn anew in every frame.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use gpui::Instant;
use pylon_call_api::{ChannelId, ClientId};
use pylon_client_state::ChannelRow;
use pylon_ui::motion::{Arrivals, Curve, Fold, OVERSHOOT, Pace, SHIFT, SPRING};

/// How long a channel takes to appear.
const CHANNEL_COMES: Duration = Duration::from_millis(260);
/// How the channels it displaces make room.
pub(super) const MAKES_ROOM: Pace = Pace::Curve(CHANNEL_COMES, SHIFT);
/// How long somebody who joins takes to appear, and the part of it in which the row gets its room.
const JOINS: Duration = Duration::from_millis(240);
const ROOM_BY: f32 = 0.6;
/// When the first picture of a folded channel comes, and how long after it each other one.
const FIRST_PICTURE: Duration = Duration::from_millis(50);
const NEXT_PICTURE: Duration = Duration::from_millis(40);
/// How many pictures there are at most. The number of the others comes last.
pub(super) const PICTURES: usize = 3;

/// What of it is switched on.
#[derive(Clone, Copy)]
pub(super) struct Allowed {
    pub channels: bool,
    pub joins: bool,
}

struct Known {
    fold: Fold,
    /// Since when it is folded, once that was seen to happen.
    folded: Option<Instant>,
    people: HashSet<ClientId>,
}

pub(super) struct ListMotion {
    /// `None` until the list was drawn once: what is there then stands.
    order: Option<Vec<ChannelId>>,
    /// Another number with each new order.
    pub signal: u64,
    known: HashMap<ChannelId, Known>,
    came: Arrivals<ChannelId>,
    joined: Arrivals<(ChannelId, ClientId)>,
}

/// How the people of a channel are drawn in this frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Folding {
    pub share: f32,
    pub opacity: f32,
}

impl ListMotion {
    pub fn new() -> Self {
        Self {
            order: None,
            signal: 0,
            known: HashMap::new(),
            came: Arrivals::new(CHANNEL_COMES),
            joined: Arrivals::new(JOINS),
        }
    }

    /// Takes the list as it is now. `true` while something is on its way.
    pub fn take(&mut self, rows: &[ChannelRow], allowed: Allowed, now: Instant) -> bool {
        let order: Vec<_> = rows.iter().map(|row| row.id.clone()).collect();
        if let Some(before) = self.order.as_ref().filter(|before| **before != order) {
            self.signal += 1;
            if allowed.channels {
                let new = order.iter().filter(|id| !before.contains(id));
                for id in new.chain(moved(before, &order)) {
                    self.came.arrive(id.clone(), now);
                }
            }
        }
        self.known.retain(|id, _| order.contains(id));
        self.order = Some(order);
        if !allowed.channels {
            self.came.clear();
        }
        if !allowed.joins {
            self.joined.clear();
        }

        let mut folds = false;
        for row in rows {
            let people: HashSet<_> = row.members.iter().map(|member| member.id.clone()).collect();
            let open = !row.collapsed;
            let known = self.known.entry(row.id.clone()).or_insert_with(|| Known {
                fold: Fold::resting(open),
                folded: None,
                people: people.clone(),
            });
            if allowed.joins && open {
                for id in people.difference(&known.people) {
                    self.joined.arrive((row.id.clone(), id.clone()), now);
                }
            }
            known.people = people;
            // With nobody in it there is nothing to fold.
            if !allowed.channels || known.people.is_empty() {
                known.fold = Fold::resting(open);
                known.folded = None;
                continue;
            }
            let was_open = known.fold.at(now) != Fold::resting(false).at(now);
            known.fold.aim(open, now);
            if open {
                known.folded = None;
            } else if was_open && known.folded.is_none() {
                known.folded = Some(now);
            }
            let pictures = known
                .folded
                .is_some_and(|since| (0..=PICTURES).any(|ix| picture(now - since, ix).2));
            if !pictures {
                known.folded = None;
            }
            folds |= known.fold.at(now).2 || pictures;
        }
        self.came.sweep(now) | self.joined.sweep(now) | folds
    }

    /// `None`: they are folded away, and nothing is drawn.
    pub fn people(&self, channel: &ChannelId, now: Instant) -> Option<Folding> {
        let (share, opacity, moves) = self.known.get(channel)?.fold.at(now);
        (share > 0.0 || moves).then_some(Folding { share, opacity })
    }

    /// The opacity of a channel, and whether it is one that takes its place at once.
    pub fn channel(&self, channel: &ChannelId, now: Instant) -> (f32, bool) {
        let came = self.came.progress(channel, now);
        (came.map_or(1.0, |t| risen(OVERSHOOT, t)), came.is_some())
    }

    /// The share of its room somebody's row has, which is its opacity too.
    pub fn person(&self, channel: &ChannelId, client: &ClientId, now: Instant) -> f32 {
        let key = (channel.clone(), client.clone());
        let came = self.joined.progress(&key, now);
        came.map_or(1.0, |t| risen(OVERSHOOT, t / ROOM_BY))
    }

    /// How far to the right of its place the picture `ix` of a folded channel is, and its opacity.
    pub fn picture(&self, channel: &ChannelId, ix: usize, now: Instant) -> (f32, f32) {
        let folded = self.known.get(channel).and_then(|known| known.folded);
        folded.map_or((0.0, 1.0), |since| {
            let (by, opacity, _) = picture(now - since, ix);
            (by, opacity)
        })
    }
}

/// A curve that overshoots, for what cannot be more than whole.
fn risen(curve: Curve, t: f32) -> f32 {
    curve.at(t).clamp(0.0, 1.0)
}

fn picture(elapsed: Duration, ix: usize) -> (f32, f32, bool) {
    let waits = FIRST_PICTURE + NEXT_PICTURE * ix as u32;
    let (at, moves) = Pace::Spring(SPRING).at(elapsed.saturating_sub(waits));
    (-6.0 * (1.0 - at), at.clamp(0.0, 1.0), moves)
}

/// The one of the same channels in another order without which both orders are the same. Of two that
/// changed places it is the first.
fn moved<'a>(before: &[ChannelId], after: &'a [ChannelId]) -> Option<&'a ChannelId> {
    let same = before.len() == after.len() && before.iter().all(|id| after.contains(id));
    let without = |ids: &[ChannelId], out: &ChannelId| -> Vec<ChannelId> {
        ids.iter().filter(|id| *id != out).cloned().collect()
    };
    after
        .iter()
        .filter(|_| same)
        .find(|id| without(before, id) == without(after, id))
}

#[cfg(test)]
pub(crate) mod tests;
