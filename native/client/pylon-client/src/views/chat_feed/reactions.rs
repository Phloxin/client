// The reactions under a message: one chip for each emoji with its count, ours marked, and who is
// behind it when the pointer rests on it.
//
// Drawn by `message_row.rs`. A click sends `ChatAction::React`, which adds or takes back ours. The
// first time a chip is hovered `ChatAction::LoadReactors` asks who reacted; the model knows when there
// is nothing to ask.
//
// Chips come, go and count up in sight of the user. `ReactionMotion` knows what each message had in
// the last frame, and so what to draw now: also a chip whose reaction is gone already.

use std::{
    collections::{HashMap, VecDeque},
    time::Duration,
};

use gpui::{
    AnyElement, AnyView, App, Context, CursorStyle, FontWeight, Hsla, Instant, MouseButton,
    SharedString, Window, div, prelude::*, px, relative,
};
use pylon_call_api::ChannelId;
use pylon_chat_api::{MessageId, Reaction};
use pylon_client_state::{Action, Changed, ChatAction, chat::messages::reaction_title};
use pylon_ui::{
    emoji_font,
    motion::{EASE_OUT, down, shifted},
    theme,
    widgets::{PylonTooltipExt, TooltipView},
};

use crate::views::{
    connection::ViewApp,
    parts::{BoundsSlot, measure},
};

/// How wide the names under a chip may get before they go on in another line.
const TIP_WIDTH: f32 = 260.0;
/// Between two chips.
const GAP: f32 = 6.0;
/// The size of a chip's emoji.
const EMOJI: f32 = 16.0;
/// How long a chip takes to come or to go, and a new count to settle.
const POP: Duration = Duration::from_millis(150);
/// A chip's size when it begins to come, and when it is gone.
const SMALLEST: f32 = 0.4;
/// How far over its place a new count begins.
const TICK: f32 = -7.0;

/// A chip as a message had it when it was drawn last.
struct Known {
    reaction: Reaction,
    /// When it came, had another count, or lost its reaction, for as long as that shows.
    came: Option<Instant>,
    counted: Option<Instant>,
    went: Option<Instant>,
    /// Where it was drawn.
    room: BoundsSlot,
}

/// A message's chips, and the frame they were asked for in.
struct Chips {
    chips: Vec<Known>,
    frame: u64,
}

/// What the messages on screen had for reactions.
#[derive(Default)]
pub(crate) struct ReactionMotion {
    messages: HashMap<MessageId, Chips>,
    frame: u64,
}

/// A chip to draw. The numbers are how much of its movement is done, 0..1.
pub(crate) struct DrawnChip {
    reaction: Reaction,
    came: Option<f32>,
    counted: Option<f32>,
    went: Option<f32>,
    room: BoundsSlot,
}

/// How much of a movement begun at `since` is done, while it lasts.
fn done(since: Option<Instant>, now: Instant) -> Option<f32> {
    let gone = now.saturating_duration_since(since?);
    (gone < POP).then(|| EASE_OUT.at(gone.as_secs_f32() / POP.as_secs_f32()))
}

impl ReactionMotion {
    /// Before a frame: forgets the messages the last one did not draw, whose chips stand when they
    /// come into sight again. The messages whose room for chips is another in this frame than in the
    /// last, and whether anything moves.
    pub(super) fn begin_frame(&mut self, now: Instant) -> (Vec<MessageId>, bool) {
        let last = self.frame;
        self.frame += 1;
        self.messages.retain(|_, chips| chips.frame == last);
        let (mut other_room, mut moving) = (Vec::new(), false);
        for (message, Chips { chips, .. }) in &mut self.messages {
            if chips.iter().any(|chip| chip.went.is_some()) {
                other_room.push(message.clone());
            }
            chips.retain(|chip| chip.went.is_none() || done(chip.went, now).is_some());
            for chip in chips {
                chip.came = chip.came.filter(|_| done(chip.came, now).is_some());
                chip.counted = chip.counted.filter(|_| done(chip.counted, now).is_some());
                moving |= [chip.came, chip.counted, chip.went]
                    .iter()
                    .any(Option::is_some);
            }
        }
        (other_room, moving)
    }

    #[cfg(test)]
    pub(super) fn moving(&self, now: Instant) -> bool {
        self.messages
            .keys()
            .any(|message| !self.on_the_way(message, now).is_empty())
    }

    /// The emoji of the chips that move, each with how.
    #[cfg(test)]
    pub(super) fn on_the_way(
        &self,
        message: &MessageId,
        now: Instant,
    ) -> Vec<(String, &'static str)> {
        let chips = &self.messages[message].chips;
        chips
            .iter()
            .filter_map(|chip| {
                let how = [
                    (chip.came, "comes"),
                    (chip.counted, "counts"),
                    (chip.went, "goes"),
                ];
                let (_, how) = how.into_iter().find(|(at, _)| done(*at, now).is_some())?;
                Some((chip.reaction.emoji.clone(), how))
            })
            .collect()
    }

    /// What to draw for this message now: its chips, and those on their way out where they were.
    /// The first time all of them stand. Says whether that has begun a movement, for which there has
    /// to be another frame.
    pub(super) fn chips(
        &mut self,
        message: &MessageId,
        now_there: &[Reaction],
        moves: bool,
        now: Instant,
    ) -> (Vec<DrawnChip>, bool) {
        let frame = self.frame;
        let known = self.messages.get_mut(message).filter(|_| moves);
        let Some(known) = known else {
            let chips = now_there.iter().map(Known::standing).collect();
            let chips = Chips { chips, frame };
            let drawn = chips.chips.iter().map(|chip| chip.drawn(now)).collect();
            self.messages.insert(message.clone(), chips);
            return (drawn, false);
        };
        known.frame = frame;
        let began = known.take(now_there, now);
        let drawn = known.chips.iter().map(|chip| chip.drawn(now)).collect();
        (drawn, began)
    }
}

impl Chips {
    /// Goes on to these reactions. Says whether anything has begun to move.
    fn take(&mut self, now_there: &[Reaction], now: Instant) -> bool {
        let same = |chip: &Known, reaction: &Reaction| chip.reaction.emoji == reaction.emoji;
        let gone = |chip: &Known| !now_there.iter().any(|reaction| same(chip, reaction));
        let mut began = false;
        let mut before: VecDeque<Known> = std::mem::take(&mut self.chips).into();
        for reaction in now_there {
            // What is on its way out stays before what it was before.
            while let Some(chip) = before.pop_front_if(|chip| gone(chip)) {
                self.chips.push(chip);
            }
            let known = before.iter().position(|chip| same(chip, reaction));
            let Some(mut chip) = known.and_then(|at| before.remove(at)) else {
                began = true;
                let mut chip = Known::standing(reaction);
                chip.came = Some(now);
                self.chips.push(chip);
                continue;
            };
            if let Some(went) = chip.went.take() {
                // Back before it was gone: it grows again from the size it had.
                let left = POP.saturating_sub(now.saturating_duration_since(went));
                chip.came = Some(now.checked_sub(left).unwrap_or(now));
                began = true;
            } else if chip.reaction.count != reaction.count {
                chip.counted = Some(now);
                began = true;
            }
            chip.reaction = reaction.clone();
            self.chips.push(chip);
        }
        self.chips.extend(before);
        for chip in &mut self.chips {
            if chip.went.is_none() && gone(chip) {
                chip.went = Some(now);
                began = true;
            }
        }
        began
    }
}

impl Known {
    fn standing(reaction: &Reaction) -> Self {
        Self {
            reaction: reaction.clone(),
            came: None,
            counted: None,
            went: None,
            room: BoundsSlot::default(),
        }
    }

    fn drawn(&self, now: Instant) -> DrawnChip {
        DrawnChip {
            reaction: self.reaction.clone(),
            came: done(self.came, now),
            counted: done(self.counted, now),
            went: self.went.map(|went| done(Some(went), now).unwrap_or(1.0)),
            room: self.room.clone(),
        }
    }
}

/// The chips of a message. `centered` under a line that stands in the middle.
pub(crate) fn render(
    app: &ViewApp,
    channel: &ChannelId,
    message: &MessageId,
    chips: Vec<DrawnChip>,
    centered: bool,
) -> impl IntoElement + use<> {
    let selector = format!("reactions-{message}");
    div()
        .debug_selector(move || selector)
        .w_full()
        .mt(px(6.0))
        .flex()
        .flex_wrap()
        .gap(px(GAP))
        .when(centered, |el| el.justify_center())
        .children(
            chips
                .into_iter()
                .map(|chip| render_chip(app, channel, message, chip)),
        )
}

fn render_chip(
    app: &ViewApp,
    channel: &ChannelId,
    message: &MessageId,
    chip: DrawnChip,
) -> AnyElement {
    if let Some(done) = chip.went {
        return render_going(message, &chip, done);
    }
    let reaction = &chip.reaction;
    let mine = reaction.me;
    let of = Chip {
        app: app.clone(),
        channel: channel.clone(),
        message: message.clone(),
        emoji: reaction.emoji.clone(),
    };
    let (hovered, clicked, shown) = (of.clone(), of.clone(), of);
    let selector = format!(
        "reaction-{message}-{}{}",
        reaction.emoji,
        if mine { "-ours" } else { "" }
    );
    let (edge, ground, text) = colors(mine);
    let el = div()
        .id(SharedString::from(format!("reaction-{}", reaction.emoji)))
        .debug_selector(move || selector)
        .relative()
        .map(chip_shape)
        .text_color(text)
        .cursor(CursorStyle::PointingHand)
        .map(|el| match chip.came {
            // Its room is the whole chip's from the start. The ground grows in it.
            Some(done) => el.map(edgeless).child(measure(&chip.room)).child(plate(
                size_at(done),
                edge,
                ground,
            )),
            None => el
                .border_1()
                .border_color(edge)
                .bg(ground)
                // With its edge, which is not in what fills it.
                .child(div().absolute().inset(px(-1.0)).child(measure(&chip.room)))
                .hover(|s| s.border_color(theme::text_muted())),
        })
        .on_hover(move |is_over, _, cx| {
            if *is_over {
                let Chip {
                    app,
                    channel,
                    message,
                    emoji,
                } = hovered.clone();
                let load = ChatAction::LoadReactors {
                    channel,
                    message,
                    emoji,
                };
                app.act(Action::Chat(load), cx);
            }
        })
        .pylon_tooltip_view(move |_, cx| shown.clone().tooltip(cx))
        // The keyboard stays where it is.
        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
        .on_click(move |_, _, cx| {
            let Chip {
                app,
                channel,
                message,
                emoji,
            } = clicked.clone();
            let react = ChatAction::React {
                channel,
                message,
                emoji,
            };
            app.act(Action::Chat(react), cx);
        })
        .child(emoji(&reaction.emoji, chip.came.map_or(1.0, size_at)))
        .map(|el| {
            let count = count(reaction.count);
            match chip.counted {
                Some(done) => el.child(shifted(count, down(TICK * (1.0 - done)), done)),
                None => el.child(count),
            }
        });
    match chip.came {
        Some(done) => shifted(el, down(0.0), done).into_any_element(),
        None => el.into_any_element(),
    }
}

/// A chip whose reaction is gone. It takes no click, and its room closes, so that those after it
/// slide into its place.
fn render_going(message: &MessageId, chip: &DrawnChip, done: f32) -> AnyElement {
    let selector = format!("reaction-going-{message}-{}", chip.reaction.emoji);
    let (room, left) = (chip.room.get().size, 1.0 - done);
    let (edge, ground, text) = colors(chip.reaction.me);
    let drawn = div()
        .absolute()
        .top_0()
        .left_0()
        .w(room.width)
        .map(chip_shape)
        .map(edgeless)
        .text_color(text)
        .child(plate(size_at(left), edge, ground))
        .child(emoji(&chip.reaction.emoji, size_at(left)))
        .child(count(chip.reaction.count));
    div()
        .debug_selector(move || selector)
        .relative()
        .flex_none()
        .w(room.width * left)
        .h(room.height)
        // The gap after it closes too.
        .mr(px(-GAP * done))
        .child(shifted(drawn, down(0.0), left))
        .into_any_element()
}

/// The size of a chip that is so far there.
fn size_at(there: f32) -> f32 {
    SMALLEST + (1.0 - SMALLEST) * there
}

/// A chip's edge, ground and text.
fn colors(mine: bool) -> (Hsla, Hsla, Hsla) {
    let ours = Hsla::from(theme::reaction());
    if mine {
        (ours, ours.opacity(0.14), theme::text().into())
    } else {
        (
            theme::border_light().into(),
            Hsla::from(theme::well()).opacity(0.6),
            theme::text_2().into(),
        )
    }
}

fn chip_shape<E: Styled>(el: E) -> E {
    el.flex_none()
        .px(px(10.0))
        .py(px(3.0))
        .rounded_full()
        .flex()
        .items_center()
        .gap(px(6.0))
        .line_height(px(20.0))
}

/// The room of a chip's edge without the edge, which its ground has while it grows or shrinks.
fn edgeless<E: Styled>(el: E) -> E {
    el.px(px(11.0)).py(px(4.0))
}

/// The ground of a chip at another size than its own, in its middle.
fn plate(scale: f32, edge: Hsla, ground: Hsla) -> impl IntoElement {
    let off = relative((1.0 - scale) / 2.0);
    div()
        .absolute()
        .left(off)
        .right(off)
        .top(off)
        .bottom(off)
        .rounded_full()
        .border_1()
        .border_color(edge)
        .bg(ground)
}

/// An emoji in the room of its whole size. Smaller ones are of whole pixels: each size is drawn anew
/// and kept.
fn emoji(emoji: &str, scale: f32) -> impl IntoElement + use<> {
    let of = |size: f32| {
        div()
            .font(emoji_font())
            .text_size(px(size))
            .child(emoji.to_owned())
    };
    let whole = of(EMOJI);
    if scale >= 1.0 {
        return whole;
    }
    div().relative().child(whole.invisible()).child(
        div()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .child(of((EMOJI * scale).round())),
    )
}

fn count(count: u32) -> impl IntoElement {
    div()
        .text_size(px(theme::TEXT_BASE))
        .font_weight(FontWeight::SEMIBOLD)
        .child(count.to_string())
}

#[derive(Clone)]
struct Chip {
    app: ViewApp,
    channel: ChannelId,
    message: MessageId,
    emoji: String,
}

impl Chip {
    fn tooltip(self, cx: &mut App) -> AnyView {
        cx.new(|cx| WhoReacted::new(self, cx)).into()
    }
}

/// Who is behind a chip, while it is shown: the names may come after it.
struct WhoReacted {
    of: Chip,
}

impl WhoReacted {
    fn new(of: Chip, cx: &mut Context<Self>) -> Self {
        of.app
            .subscribe(cx, |_, changed, cx| {
                if changed.intersects(Changed::CHAT_FEED | Changed::SIDEBAR) {
                    cx.notify();
                }
            })
            .detach();
        Self { of }
    }

    /// `None` once the chip is gone.
    fn title(&self, cx: &App) -> Option<String> {
        self.of.app.read_model(cx, |m| {
            let message = m
                .chat
                .messages
                .window(&self.of.channel)
                .message(&self.of.message)?;
            let chip = message
                .reactions
                .iter()
                .find(|reaction| reaction.emoji == self.of.emoji)?;
            let clients = &m.core.directory.clients;
            Some(reaction_title(chip, m.self_id(), |id| {
                let name = &clients.get(id)?.name;
                (!name.is_empty()).then(|| name.clone())
            }))
        })
    }
}

impl Render for WhoReacted {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let title = self.title(cx);
        div().max_w(px(TIP_WIDTH)).children(title.map(|title| {
            let selector = title.clone();
            div()
                .debug_selector(move || format!("who-reacted: {selector}"))
                .child(cx.new(|_| TooltipView::new(title)))
        }))
    }
}
