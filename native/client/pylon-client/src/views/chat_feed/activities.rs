// What a feed holds for the cards of activities in it, beside what the model says: which scoreboards are
// open, what has just changed on a card, and when a clock on one goes on. The cards are drawn by
// `activity_card.rs`.
//
// A room is no part of its message: people come and go, it says what it is doing, it ends. So each frame
// compares what decides the height of a card with what that was, and has the row measured again.

use std::{
    collections::{HashMap, HashSet},
    time::Duration,
};

use gpui::{Context, Instant, Task};
use pylon_activities_api::{cards::CardFooter, cards::CardStatus};
use pylon_call_api::ClientId;
use pylon_chat_api::MessageId;
use pylon_client_host::crash::wall_now_ms;
use pylon_client_state::chat::rows::RowId;
use pylon_ui::motion::{EASE_OUT, Moves, Pace, SPRING, moves};

use super::ChatFeedView;
use crate::views::activity_card::{Card, Held, PICTURES, card_of, elapsed_text};

/// How long the pill and the lower part take to fade in when they are others than before.
const FADE: Duration = Duration::from_millis(180);
/// Between one picture that comes and the next.
const AFTER_ANOTHER: Duration = Duration::from_millis(40);

/// What decides how high a card is.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Shape {
    /// How long the text of the pill is, which goes under the name where it does not fit beside it.
    pill: usize,
    has_detail: bool,
    footer: Option<CardFooter>,
    scores: usize,
    expanded: bool,
}

/// A card as it was drawn last, and since when it is so where that still shows.
struct Drawn {
    status: CardStatus,
    footer: Option<CardFooter>,
    /// Those with a picture.
    people: Vec<ClientId>,
    pill_since: Option<Instant>,
    footer_since: Option<Instant>,
    came: Vec<(ClientId, Instant)>,
    frame: u64,
}

#[derive(Default)]
pub(super) struct ActivityCards {
    /// The messages that are activities.
    pub(super) messages: Vec<MessageId>,
    shapes: HashMap<MessageId, Shape>,
    expanded: HashSet<MessageId>,
    drawn: HashMap<MessageId, Drawn>,
    frame: u64,
    /// When the clocks on the cards go on, while one of them is seen.
    next: Option<(Instant, Task<()>)>,
    /// How often they did.
    #[cfg(test)]
    pub(super) seconds: u64,
}

impl Drawn {
    fn of(card: &Card, frame: u64) -> Self {
        let model = &card.model;
        Self {
            status: model.status,
            footer: model.footer,
            people: model.participants.iter().take(PICTURES).cloned().collect(),
            pill_since: None,
            footer_since: None,
            came: Vec::new(),
            frame,
        }
    }

    /// Goes on to what the card is now.
    fn take(&mut self, card: &Card, now: Instant) {
        let next = Self::of(card, self.frame);
        if next.status != self.status {
            self.pill_since = Some(now);
        }
        if next.footer != self.footer {
            // It fades in with everybody in it.
            self.footer_since = Some(now);
            self.came.clear();
        } else {
            let new = next.people.iter().filter(|id| !self.people.contains(id));
            let new: Vec<_> = new
                .zip(0..)
                .map(|(id, n)| (id.clone(), now + AFTER_ANOTHER * n))
                .collect();
            self.came.extend(new);
        }
        self.came.retain(|(id, _)| next.people.contains(id));
        self.status = next.status;
        self.footer = next.footer;
        self.people = next.people;
    }

    /// Forgets what is over, and says whether anything is not.
    fn sweep(&mut self, now: Instant) -> bool {
        self.pill_since = self.pill_since.filter(|since| faded(Some(*since), now).1);
        self.footer_since = self.footer_since.filter(|since| faded(Some(*since), now).1);
        self.came.retain(|(_, since)| came(*since, now).1);
        self.pill_since.is_some() || self.footer_since.is_some() || !self.came.is_empty()
    }
}

/// How much is seen of what fades in since then, and whether that still changes.
fn faded(since: Option<Instant>, now: Instant) -> (f32, bool) {
    since.map_or((1.0, false), |since| {
        Pace::Curve(FADE, EASE_OUT).at(now.saturating_duration_since(since))
    })
}

/// How far somebody is on their way who comes at that time, and whether they still are.
fn came(since: Instant, now: Instant) -> (f32, bool) {
    if now < since {
        return (0.0, true);
    }
    Pace::Spring(SPRING).at(now.saturating_duration_since(since))
}

/// How long the time since then still reads as it does now.
pub(super) fn to_next_second(started_at: u64, now: u64) -> Duration {
    Duration::from_millis(1000 - now.saturating_sub(started_at) % 1000)
}

impl ActivityCards {
    /// Whether the pill and the lower part of a card are coming, and who is.
    #[cfg(test)]
    pub(super) fn moving(&self, message: &MessageId) -> (bool, bool, Vec<ClientId>) {
        let drawn = &self.drawn[message];
        let came = drawn.came.iter().map(|(client, _)| client.clone());
        let (pill, footer) = (drawn.pill_since, drawn.footer_since);
        (pill.is_some(), footer.is_some(), came.collect())
    }

    /// What to draw a card with now. The first time all of it stands. Says whether something moves.
    fn hold(
        &mut self,
        message: &MessageId,
        card: &Card,
        moves: bool,
        now: Instant,
    ) -> (Held, bool) {
        let frame = self.frame;
        let drawn = self
            .drawn
            .entry(message.clone())
            .and_modify(|drawn| {
                if moves {
                    drawn.take(card, now);
                } else {
                    *drawn = Drawn::of(card, frame);
                }
            })
            .or_insert_with(|| Drawn::of(card, frame));
        drawn.frame = frame;
        let is_moving = drawn.sweep(now);
        let held = Held {
            expanded: self.expanded.contains(message),
            pill: faded(drawn.pill_since, now).0,
            footer: faded(drawn.footer_since, now).0,
            came: drawn
                .came
                .iter()
                .map(|(id, since)| (id.clone(), came(*since, now).0))
                .collect(),
        };
        (held, is_moving)
    }
}

impl ChatFeedView {
    /// Has the cards measured again that are of another height than they were, before the rows are laid
    /// out. A card the last frame did not draw stands when it comes into sight again.
    pub(super) fn take_activities(&mut self, cx: &mut Context<Self>) {
        let last = self.activities.frame;
        self.activities.frame += 1;
        self.activities.drawn.retain(|_, drawn| drawn.frame == last);
        let messages = std::mem::take(&mut self.activities.messages);
        self.activities
            .expanded
            .retain(|message| messages.contains(message));
        let shapes: HashMap<MessageId, Shape> = self.app.read_model(cx, |m| {
            let shapes = messages.iter().filter_map(|message| {
                let model = card_of(m, &self.channel, message)?.model;
                let is_live = model.status == CardStatus::Live;
                let shape = Shape {
                    pill: if is_live {
                        elapsed_text(model.started_at, wall_now_ms()).len()
                    } else {
                        0
                    },
                    has_detail: model.detail.is_some(),
                    footer: model.footer,
                    scores: model.results.map_or(0, |results| results.len()),
                    expanded: self.activities.expanded.contains(message),
                };
                Some((message.clone(), shape))
            });
            shapes.collect()
        });
        for message in &messages {
            let (was, is) = (self.activities.shapes.get(message), shapes.get(message));
            if was.is_some()
                && was != is
                && let Some(index) = self.place.index_of(&RowId::Message(message.clone()))
            {
                self.place.remeasure(index);
            }
        }
        self.activities.shapes = shapes;
        self.activities.messages = messages;
    }

    /// The card of a message and what the feed holds for it.
    pub(super) fn activity_of(
        &mut self,
        message: &MessageId,
        window: &gpui::Window,
        cx: &mut Context<Self>,
    ) -> Option<(Card, Held)> {
        let card = (self.app).read_model(cx, |m| card_of(m, &self.channel, message))?;
        let pops = moves(Moves::NewMessages, cx);
        let (held, is_moving) = self.activities.hold(message, &card, pops, self.now);
        if is_moving {
            window.request_animation_frame();
        }
        Some((card, held))
    }

    /// "Show all" and "Show less" of a scoreboard.
    pub(crate) fn toggle_scores(&mut self, message: &MessageId, cx: &mut Context<Self>) {
        let open = &mut self.activities.expanded;
        if !open.remove(message) {
            open.insert(message.clone());
        }
        cx.notify();
    }

    /// The clock of a card has been painted where it can be seen: the feed is drawn again when it goes
    /// on. Without that nothing asks for another second.
    pub(crate) fn live_card_seen(&mut self, started_at: u64, cx: &mut Context<Self>) {
        // The time of a test stands still for the wall's clock.
        let now = if cfg!(test) {
            started_at
        } else {
            wall_now_ms()
        };
        let left = to_next_second(started_at, now);
        let at = cx.background_executor().now() + left;
        if (self.activities.next.as_ref()).is_some_and(|(next, _)| *next <= at) {
            return;
        }
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(left).await;
            let _ = this.update(cx, |this: &mut Self, cx| {
                this.activities.next = None;
                #[cfg(test)]
                {
                    this.activities.seconds += 1;
                }
                cx.notify();
            });
        });
        self.activities.next = Some((at, task));
    }
}
