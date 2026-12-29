// A poll in the chat: its question, the options as wells filled by their share of the voters, and a
// last line. And the list of who voted for an option.
//
// Called by `message_row.rs` for a message that is a poll. What outlasts a drawing of the row (the field
// that adds an option, the open list) belongs to the feed, in `chat_feed/polls.rs`, which also has the
// row measured again when its height changes.
//
// Reads `MessageRow::poll`, and of the model what changes without the row: `poll_time_left`, `can_vote`,
// `can_manage_poll`, `can_add_poll_option`, `polls.{is_voting, add_option, voters}`.
//
// Sends `PollAction::{Vote, Unvote, OpenAddOption, AddOption, CancelAddOption, PickEmoji,
// AskRemoveOption, ShowVoters, MoreVoters, HideVoters}`.
//
// Colours: our own votes have the colour of our reactions, the winner of a closed poll that of the theme.

use std::{rc::Rc, sync::Arc, time::Instant};

use gpui::{
    Anchor, AnyElement, App, BoxShadow, Corners, CursorStyle, Entity, FocusHandle, FontWeight,
    Hsla, KeyDownEvent, MouseButton, RenderImage, Rgba, ScrollHandle, SharedString, Window,
    anchored, canvas, deferred, div, point, prelude::*, px, relative, rgba,
};
use pylon_call_api::ChannelId;
use pylon_chat_api::{AnswerId, MessageId};
use pylon_client_state::{
    Action,
    chat::{
        layout::PaneId,
        rows::{MessageRow, PollOptionRow, PollRow},
    },
    polls::{
        AddOption, EmojiFor, PollAction, TimeLeft,
        text::{
            ADD_OPTION_HELP, FINAL_RESULTS, VOTERS_FAILED, VOTERS_LOADING, VOTERS_NONE,
            added_by_text, votes_text,
        },
    },
};
use pylon_ui::{
    Avatar, AvatarSize, Icon, emoji_font, emoji_text, icon, theme,
    widgets::{PylonTooltipExt, Scrollbar, TextInput},
};

use crate::views::{
    chat_feed::ChatFeedView,
    connection::ViewApp,
    emoji_popover,
    parts::{BoundsSlot, measure},
};

pub(crate) const CARD_WIDTH: f32 = 480.0;
const PAD_X: f32 = 14.0;
/// What a card has inside its frame and padding when it draws fewer pictures and smaller gaps.
const NARROW: f32 = 400.0;
/// With less than this an option has its result under its words, which would have no room beside it.
const STACKED: f32 = 260.0;
const PICTURE: f32 = 20.0;
const PICTURES_OVERLAP: f32 = 6.0;
const PICTURES_NARROW: usize = 3;
/// Inside an option's frame of one pixel.
const OPTION_RADIUS: f32 = theme::RADIUS_LG - 1.0;

pub(crate) const VOTERS_WIDTH: f32 = 240.0;
const VOTERS_LIST_HEIGHT: f32 = 176.0;
/// Its title, its padding and frame, and the space to the button.
const VOTERS_AROUND: f32 = 56.0;

const OPTION: &str = "poll-option";

/// What the feed holds for the card of one message.
pub(crate) struct Held {
    pub pane: PaneId,
    /// What the card may be wide.
    pub room: f32,
    /// The field that adds an option, open in this card.
    pub field: Option<Field>,
    /// Has the keyboard once the field it opened is closed.
    pub again: Option<FocusHandle>,
    /// The option whose list of voters is open, and where its button is noted.
    pub listed: Option<(AnswerId, BoundsSlot)>,
}

#[derive(Clone)]
pub(crate) struct Field {
    pub input: Entity<TextInput>,
    pub emoji: FocusHandle,
    pub emoji_at: BoundsSlot,
}

/// `share` of one colour over another.
pub(crate) fn mix(color: Rgba, share: f32, ground: Rgba) -> Rgba {
    let part = |top: f32, under: f32| top * share + under * (1.0 - share);
    Rgba {
        r: part(color.r, ground.r),
        g: part(color.g, ground.g),
        b: part(color.b, ground.b),
        a: 1.0,
    }
}

fn faint(color: Rgba, opacity: f32) -> Hsla {
    Hsla::from(color).opacity(opacity)
}

/// The ground of a card that stands in the chat.
pub(crate) fn card_ground() -> Rgba {
    mix(theme::surface(), 0.5, theme::canvas())
}

fn well() -> Rgba {
    mix(theme::well(), 0.55, card_ground())
}

/// The ground of an option as far as its share reaches.
fn fill(mine: bool) -> Rgba {
    if mine {
        mix(theme::reaction(), 0.24, well())
    } else {
        mix(theme::text(), 0.11, well())
    }
}

/// A small label in a round frame, with its icon.
pub(crate) fn pill(glyph: Icon, words: impl Into<SharedString>) -> gpui::Div {
    pill_in(
        Some(glyph),
        words,
        theme::text_2(),
        faint(theme::text(), 0.08),
    )
}

fn pill_in(
    glyph: Option<Icon>,
    words: impl Into<SharedString>,
    color: Rgba,
    ground: Hsla,
) -> gpui::Div {
    div()
        .flex_none()
        .flex()
        .items_center()
        .gap(px(5.0))
        .px(px(8.0))
        .py(px(2.0))
        .rounded_full()
        .bg(ground)
        .text_size(px(theme::TEXT_XS))
        .line_height(px(17.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(color)
        .whitespace_nowrap()
        .children(glyph.map(|glyph| icon(glyph, px(12.0), color)))
        .child(words.into())
}

/// The keyboard stays where it is when this is pressed.
fn keeps_keyboard<E: InteractiveElement>(el: E) -> E {
    el.on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
}

/// A poll whose message came without it.
pub(crate) fn render_missing(selector: &str) -> AnyElement {
    let selector = selector.to_owned();
    div()
        .debug_selector(move || selector)
        .flex()
        .items_center()
        .gap(px(6.0))
        .mt(px(2.0))
        .text_size(px(theme::TEXT_SM))
        .line_height(px(18.0))
        .italic()
        .text_color(theme::text_3())
        .child(icon(Icon::AlignLeft2, px(14.0), theme::text_3()))
        .child("Poll")
        .into_any_element()
}

struct Card<'a> {
    app: &'a ViewApp,
    feed: &'a Entity<ChatFeedView>,
    channel: &'a ChannelId,
    message: &'a MessageId,
    poll: &'a PollRow,
    held: Held,
    narrow: bool,
    /// What an option is wide inside its frame.
    inside: f32,
    can_vote: bool,
    can_manage: bool,
    voting: bool,
}

pub(crate) fn render(
    app: &ViewApp,
    feed: &Entity<ChatFeedView>,
    channel: &ChannelId,
    row: &MessageRow,
    poll: &PollRow,
    held: Held,
    cx: &mut App,
) -> AnyElement {
    let message = &row.id;
    let (left, can_vote, can_manage, can_add, voting, adding, longest) = app.read_model(cx, |m| {
        let adding = m.polls.add_option.as_ref();
        (
            m.poll_time_left(channel, message, Instant::now()),
            m.can_vote(channel, message),
            m.can_manage_poll(channel, message),
            m.can_add_poll_option(channel, message),
            m.polls.is_voting(message),
            adding.filter(|_| held.field.is_some()).cloned(),
            m.poll_limits().map_or(0, |limits| limits.answer_chars),
        )
    });
    let inside = held.room.min(CARD_WIDTH) - 2.0 * PAD_X - 2.0;
    let card = Card {
        app,
        feed,
        channel,
        message,
        poll,
        narrow: inside <= NARROW,
        inside: inside - 2.0,
        can_vote,
        can_manage,
        voting,
        held,
    };
    let winners: Vec<BoundsSlot> = poll
        .options
        .iter()
        .filter(|option| option.winner)
        .map(|_| BoundsSlot::default())
        .collect();
    let mut slots = winners.iter();
    let options: Vec<AnyElement> = poll
        .options
        .iter()
        .map(|option| {
            let slot = option.winner.then(|| slots.next()).flatten();
            card.render_option(option, slot, cx)
        })
        .collect();
    let add = match (card.held.field.clone(), adding) {
        (Some(field), Some(adding)) => Some(card.render_field(&field, &adding, longest, cx)),
        _ if can_add => Some(card.render_add_button()),
        _ => None,
    };
    let selector = format!("message-{message}-poll");
    div()
        .id("poll-card")
        .debug_selector(move || selector)
        .aria_label(format!("Poll: {}", poll.question))
        .w_full()
        .max_w(px(CARD_WIDTH))
        .min_w_0()
        .mt(px(6.0))
        .px(px(PAD_X))
        .pt(px(14.0))
        .pb(px(12.0))
        .rounded(px(theme::RADIUS_XL))
        .border_1()
        .border_color(theme::border_light())
        .bg(theme::ground(theme::Ground::Card))
        .flex()
        .flex_col()
        .gap(px(12.0))
        .text_color(theme::text())
        .child(card.render_head(left))
        .child(card.render_question())
        .child(
            div()
                .relative()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(6.0))
                // Under every option, so that a winner's glow colours none of its neighbours.
                .child(glow_of(winners))
                .children(options)
                .children(add),
        )
        .child(
            div()
                .debug_selector(|| "poll-footer".to_string())
                .w_full()
                .text_size(px(theme::TEXT_SM))
                .line_height(theme::line_height_for(theme::TEXT_SM, 1.45))
                .font_features(theme::tabular_nums())
                .text_color(theme::text_2())
                .child(poll.footer.clone()),
        )
        .into_any_element()
}

fn glow_of(options: Vec<BoundsSlot>) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |_, _, window, _| {
            let shadow = |opacity, blur, spread| BoxShadow {
                color: faint(theme::primary(), opacity),
                offset: point(px(0.0), px(0.0)),
                blur_radius: px(blur),
                spread_radius: px(spread),
                inset: false,
            };
            let shadows = [shadow(0.3, 16.0, 1.0), shadow(0.16, 0.0, 3.0)];
            // Every place is known here: the options are all laid out before anything is painted.
            for option in &options {
                let corners = Corners::all(px(theme::RADIUS_LG));
                window.paint_drop_shadows(option.get(), corners, &shadows);
            }
        },
    )
    .absolute()
    .inset_0()
}

impl Card<'_> {
    fn send(&self, action: PollAction) -> impl Fn(&mut App) + 'static {
        let app = self.app.clone();
        move |cx| app.act(Action::Poll(action.clone()), cx)
    }

    fn is_stacked(&self) -> bool {
        self.inside < STACKED
    }

    fn render_head(&self, left: Option<TimeLeft>) -> impl IntoElement + use<> {
        let status = match left {
            None => pill_in(
                None,
                FINAL_RESULTS,
                theme::text_2(),
                faint(theme::text(), 0.08),
            ),
            Some(left) if left.ends_soon => pill_in(
                Some(Icon::HourglassLow),
                left.text,
                mix(theme::warning(), 0.85, theme::text()),
                faint(theme::warning(), 0.14),
            )
            .debug_selector(|| "poll-ends-soon".to_string()),
            Some(left) => pill(Icon::Clock, left.text),
        };
        div()
            .w_full()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_x(px(8.0))
            .gap_y(px(6.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .text_size(px(theme::TEXT_XS))
                    .line_height(px(17.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text_2())
                    .child(icon(Icon::AlignLeft2, px(14.0), theme::primary()))
                    .child("POLL"),
            )
            .children(self.poll.anonymous.then(|| pill(Icon::Spy, "Anonymous")))
            .child(
                status
                    .debug_selector(|| "poll-status".to_string())
                    .ml_auto()
                    .font_features(theme::tabular_nums()),
            )
    }

    fn render_question(&self) -> impl IntoElement + use<> {
        let poll = self.poll;
        let won = poll.options.iter().any(|option| option.winner);
        let mark = if !poll.closed {
            Some(
                div()
                    .flex_none()
                    .size(px(11.0))
                    .rounded(px(if poll.multi { 3.5 } else { 5.5 }))
                    .border(px(1.5))
                    .border_color(theme::text_3())
                    .into_any_element(),
            )
        } else if won {
            let glyph = if poll.tie {
                Icon::Scale
            } else {
                Icon::CircleCheck
            };
            Some(icon(glyph, px(16.0), theme::primary()).into_any_element())
        } else {
            None
        };
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(
                div()
                    .w_full()
                    .text_size(px(theme::TEXT_LG))
                    .line_height(theme::line_height_for(theme::TEXT_LG, 1.4))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(emoji_text(poll.question.clone())),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .text_size(px(theme::TEXT_SM))
                    .line_height(theme::line_height_for(theme::TEXT_SM, 1.45))
                    .text_color(theme::text_2())
                    .children(mark)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(emoji_text(poll.hint.clone())),
                    ),
            )
    }

    /// How an option can be picked: round for one, square for several, filled when it is ours. Once the
    /// poll is closed only our own is marked.
    fn render_marker(&self, mine: bool) -> gpui::Div {
        let marker = div()
            .flex_none()
            .size(px(16.0))
            .flex()
            .items_center()
            .justify_center();
        if self.poll.closed && !mine {
            return marker;
        }
        let ours = theme::reaction();
        match (self.poll.multi, mine) {
            (true, true) => {
                marker
                    .rounded(px(5.0))
                    .bg(ours)
                    .child(icon(Icon::Check, px(12.0), well()))
            }
            (true, false) => marker
                .rounded(px(5.0))
                .border(px(1.5))
                .border_color(theme::text_3())
                .group_hover(OPTION, |s| s.border_color(theme::text_2())),
            (false, true) => marker
                .rounded_full()
                .border(px(1.5))
                .border_color(ours)
                .child(div().size(px(8.0)).rounded_full().bg(ours)),
            (false, false) => marker
                .rounded_full()
                .border(px(1.5))
                .border_color(theme::text_3())
                .group_hover(OPTION, |s| s.border_color(theme::text_2())),
        }
    }

    fn render_option(
        &self,
        option: &PollOptionRow,
        glow: Option<&BoundsSlot>,
        cx: &App,
    ) -> AnyElement {
        let (mine, winner) = (option.mine, option.winner);
        let edge: Hsla = if winner {
            theme::primary().into()
        } else if mine {
            faint(theme::reaction(), 0.55)
        } else {
            theme::hairline().into()
        };
        let pointed_at: Hsla = if mine {
            theme::reaction().into()
        } else {
            faint(theme::text(), 0.26)
        };
        let removable = self.can_manage && self.can_vote && option.added.is_some();
        let selector = format!(
            "poll-option-{}{}{}",
            option.id,
            if mine { "-ours" } else { "" },
            if winner { "-won" } else { "" }
        );
        let row = div()
            .id(SharedString::from(format!("option-{}", option.id)))
            .debug_selector(move || selector)
            .group(OPTION)
            .relative()
            .w_full()
            .min_h(px(40.0))
            .flex()
            .items_stretch()
            .when(self.is_stacked(), |el| {
                el.flex_wrap().justify_end().pb(px(4.0))
            })
            .rounded(px(theme::RADIUS_LG))
            .border_1()
            .border_color(edge)
            .bg(well())
            .when(self.can_vote, |el| {
                el.hover(move |s| s.border_color(pointed_at))
            })
            // With its frame, which is not in what fills it.
            .children(glow.map(|slot| div().absolute().inset(px(-1.0)).child(measure(slot))))
            .child(self.render_fill(option))
            .child(self.render_vote(option, cx))
            .children(removable.then(|| self.render_bin(option)))
            .child(self.render_result(option, cx));
        row.into_any_element()
    }

    /// The option's share, with a bright edge where it ends.
    fn render_fill(&self, option: &PollOptionRow) -> impl IntoElement + use<> {
        let share = f32::from(option.percent.min(100)) / 100.0;
        let edge = if option.mine {
            theme::reaction()
        } else {
            mix(theme::text(), 0.34, well())
        };
        // Near the far end it follows the corners of the option.
        let corner = (OPTION_RADIUS - (1.0 - share) * self.inside).max(0.0);
        let selector = format!("poll-fill-{}-{}", option.id, option.percent);
        div()
            .debug_selector(move || selector)
            .absolute()
            .top_0()
            .bottom_0()
            .left_0()
            .w(relative(share))
            .rounded_l(px(OPTION_RADIUS))
            .rounded_r(px(corner))
            .bg(fill(option.mine))
            .when(share > 0.0 && share < 1.0, |el| {
                el.child(
                    div()
                        .absolute()
                        .top(px(corner))
                        .bottom(px(corner))
                        .right_0()
                        .w(px(2.0))
                        .bg(edge),
                )
            })
    }

    fn render_vote(&self, option: &PollOptionRow, cx: &App) -> impl IntoElement + use<> {
        let mine = option.mine;
        let added = option.added.as_ref().map(|added| {
            let name = added
                .0
                .as_ref()
                .map(|client| self.app.read_model(cx, |m| m.name_of(client).to_owned()));
            div()
                .max_w_full()
                .truncate()
                .text_size(px(theme::TEXT_SM))
                .font_weight(FontWeight::NORMAL)
                .text_color(theme::text_2())
                .child(emoji_text(added_by_text(name.as_deref())))
        });
        let words = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_wrap()
            .items_baseline()
            .gap_x(px(6.0))
            .text_size(px(theme::TEXT_BASE))
            .line_height(theme::line_height_for(theme::TEXT_BASE, 1.4))
            .font_weight(if mine || option.winner {
                FontWeight::SEMIBOLD
            } else {
                FontWeight::MEDIUM
            })
            .child(
                div()
                    .min_w_0()
                    .max_w_full()
                    .child(emoji_text(option.text.clone())),
            )
            .children(added);
        let selector = format!("poll-vote-{}", option.id);
        let (channel, message) = (self.channel.clone(), self.message.clone());
        let answer = option.id.clone();
        let vote = self.send(if mine {
            PollAction::Unvote {
                channel,
                message,
                answer,
            }
        } else {
            PollAction::Vote {
                channel,
                message,
                answer,
            }
        });
        let tooltip = if self.poll.multi {
            "Click to remove this vote"
        } else {
            "Click again to take back your vote"
        };
        div()
            .id("vote")
            .debug_selector(move || selector)
            .relative()
            .map(|el| {
                if self.is_stacked() {
                    el.w_full()
                } else {
                    el.flex_1()
                }
            })
            .min_w_0()
            .flex()
            .items_center()
            .gap(px(10.0))
            .py(px(9.0))
            .pl(px(12.0))
            .pr(px(if self.narrow { 6.0 } else { 8.0 }))
            .rounded(px(OPTION_RADIUS))
            .map(|el| {
                if !self.can_vote {
                    return el;
                }
                let el = if self.voting {
                    el.cursor(CursorStyle::Arrow)
                } else {
                    el.cursor(CursorStyle::PointingHand)
                };
                focusable(keeps_keyboard(el))
                    .on_click(move |_, _, cx| vote(cx))
                    .when(mine, |el| el.pylon_tooltip(tooltip))
            })
            .child(self.render_marker(mine))
            .children(option.emoji.clone().map(|emoji| {
                div()
                    .flex_none()
                    // With the gap of the marker it stands 7 from the words.
                    .mr(px(-3.0))
                    .font(emoji_font())
                    .text_size(px(theme::TEXT_LG))
                    .line_height(px(18.0))
                    .child(emoji)
            }))
            .child(words)
    }

    /// Takes out an option somebody added. Seen while the option is pointed at; its room is always kept.
    fn render_bin(&self, option: &PollOptionRow) -> impl IntoElement + use<> {
        let ask = self.send(PollAction::AskRemoveOption {
            channel: self.channel.clone(),
            message: self.message.clone(),
            answer: option.id.clone(),
        });
        let selector = format!("poll-remove-{}", option.id);
        focusable(keeps_keyboard(div().id("remove")))
            .debug_selector(move || selector)
            .aria_label(format!("Remove option {}", option.text))
            .relative()
            .flex_none()
            .self_center()
            .size(px(26.0))
            .mr(px(4.0))
            .rounded(px(theme::RADIUS_SM))
            .flex()
            .items_center()
            .justify_center()
            .bg(faint(theme::danger(), 0.18))
            .hover(|s| s.bg(faint(theme::danger(), 0.28)))
            .cursor_pointer()
            .opacity(0.0)
            .group_hover(OPTION, |s| s.opacity(1.0))
            .focus_visible(|s| s.opacity(1.0).border_1().border_color(theme::focus_ring()))
            .pylon_tooltip("Remove option")
            .on_click(move |_, _, cx| ask(cx))
            .child(icon(Icon::Trash, px(15.0), theme::danger()))
    }

    /// The count and the share, and who voted: a button that lists them all where that can be asked.
    fn render_result(&self, option: &PollOptionRow, cx: &App) -> AnyElement {
        let gap = if self.narrow { 7.0 } else { 8.0 };
        let pad_right = if self.narrow { 6.0 } else { 7.0 };
        let percent_width = if self.narrow { 34.0 } else { 36.0 };
        let digits = option.count.to_string().len() as f32;
        // How far the pictures end from the option's own end.
        let mut after = 5.0 + pad_right + percent_width + gap + (digits * 7.0).max(14.0) + gap;
        if option.winner {
            after += 17.0 + gap;
        }
        let share = f32::from(option.percent.min(100)) / 100.0;
        let filled_to = share * self.inside;
        let most = if self.narrow {
            PICTURES_NARROW
        } else {
            option.pictures.len()
        };
        let shown = &option.pictures[..option.pictures.len().min(most)];
        let step = PICTURE - PICTURES_OVERLAP;
        let pictures = (!shown.is_empty()).then(|| {
            let end = self.inside - after;
            let people = shown.iter().enumerate().map(|(n, client)| {
                let from_end = (shown.len() - 1 - n) as f32 * step + PICTURE / 2.0;
                // A gap around each is cut out of the one before it, in the colour that is behind.
                let behind = if end - from_end < filled_to {
                    fill(option.mine)
                } else {
                    well()
                };
                let name = self.app.read_model(cx, |m| m.name_of(client).to_owned());
                div()
                    .relative()
                    .flex_none()
                    .size(px(PICTURE))
                    .when(n > 0, |el| {
                        el.ml(px(-PICTURES_OVERLAP)).child(
                            // Only where the one before it is.
                            div()
                                .absolute()
                                .top(px(-2.0))
                                .left(px(-2.0))
                                .w(px(PICTURES_OVERLAP + 2.0))
                                .h(px(PICTURE + 4.0))
                                .overflow_hidden()
                                .child(
                                    div()
                                        .size(px(PICTURE + 4.0))
                                        .flex_none()
                                        .rounded_full()
                                        .bg(behind),
                                ),
                        )
                    })
                    .child(
                        Avatar::new(name)
                            .id(gpui::SharedString::from(format!(
                                "poll-voter-avatar-{}",
                                client.as_str()
                            )))
                            .image(self.app.avatar_for_client(client, cx))
                            .size(AvatarSize::Custom(PICTURE))
                            .opaque_stack(true),
                    )
            });
            div().flex().items_center().children(people)
        });
        let muted = option.count == 0;
        let percent_color = if option.winner {
            theme::primary()
        } else if muted {
            theme::text_2()
        } else {
            theme::text()
        };
        let open = self
            .held
            .listed
            .as_ref()
            .filter(|(answer, _)| answer == &option.id);
        let selector = format!("poll-result-{}", option.id);
        let result = div()
            .id("result")
            .debug_selector(move || selector)
            .aria_label(option.label.clone())
            .relative()
            .flex_none()
            .self_center()
            .h(px(30.0))
            .mr(px(5.0))
            .pl(px(gap))
            .pr(px(pad_right))
            .rounded(px(7.0))
            .flex()
            .items_center()
            .gap(px(gap))
            .font_features(theme::tabular_nums())
            .text_size(px(theme::TEXT_SM))
            .text_color(theme::text_2())
            .children(pictures)
            .child(
                div()
                    .min_w(px(14.0))
                    .flex()
                    .justify_end()
                    .child(option.count.to_string()),
            )
            .children(
                option
                    .winner
                    .then(|| icon(Icon::CircleCheck, px(17.0), theme::primary())),
            )
            .child(
                div()
                    .w(px(percent_width))
                    .flex()
                    .justify_end()
                    .text_size(px(theme::TEXT_BASE))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(percent_color)
                    .child(format!("{}%", option.percent)),
            );
        if !option.listable {
            return result.into_any_element();
        }
        let slot = open.map_or_else(BoundsSlot::default, |(_, slot)| Rc::clone(slot));
        let (feed, message, answer) = (self.feed.clone(), self.message.clone(), option.id.clone());
        let lit =
            |s: gpui::StyleRefinement| s.bg(faint(theme::text(), 0.08)).text_color(theme::text());
        focusable(keeps_keyboard(result))
            .cursor_pointer()
            .hover(lit)
            .when(open.is_some(), |el| {
                el.bg(faint(theme::text(), 0.08)).text_color(theme::text())
            })
            .child(measure(&slot))
            .on_click(move |_, window, cx| {
                let (message, answer, slot) = (message.clone(), answer.clone(), Rc::clone(&slot));
                feed.update(cx, |feed, cx| {
                    feed.show_voters(message, answer, slot, window, cx);
                });
            })
            .into_any_element()
    }

    // ── Adding an option ───────────────────────────────────────────────────

    fn render_add_button(&self) -> AnyElement {
        let open = self.send(PollAction::OpenAddOption {
            pane: self.held.pane,
            channel: self.channel.clone(),
            message: self.message.clone(),
        });
        let button = keeps_keyboard(div().id("add-option"));
        let button = match &self.held.again {
            Some(focus) => button.track_focus(focus),
            None => button.tab_index(0),
        };
        button
            .debug_selector(|| "poll-add-open".to_string())
            .group("poll-add-open")
            .w_full()
            .min_h(px(40.0))
            .px(px(12.0))
            .py(px(9.0))
            .flex()
            .items_center()
            .gap(px(10.0))
            .rounded(px(theme::RADIUS_LG))
            .border_1()
            .border_dashed()
            .border_color(theme::border_light())
            .text_size(px(theme::TEXT_BASE))
            .line_height(theme::line_height_for(theme::TEXT_BASE, 1.4))
            .text_color(theme::text_2())
            .cursor_pointer()
            .hover(|s| {
                s.border_color(faint(theme::primary(), 0.55))
                    .bg(faint(theme::text(), 0.04))
                    .text_color(theme::text())
            })
            .focus_visible(|s| s.border_color(theme::focus_ring()))
            .on_click(move |_, _, cx| open(cx))
            .child(
                icon(Icon::Plus, px(16.0), theme::text_2())
                    .group_hover("poll-add-open", |s| s.text_color(theme::text())),
            )
            .child("Add an option")
            .into_any_element()
    }

    fn render_field(
        &self,
        field: &Field,
        adding: &AddOption,
        longest: usize,
        cx: &App,
    ) -> AnyElement {
        let wrong = adding.error.is_some();
        let edge = if wrong {
            theme::danger()
        } else {
            theme::primary()
        };
        let length = adding.text.trim().chars().count();
        let cancel = self.send(PollAction::CancelAddOption);
        let picking = self
            .app
            .read_model(cx, |m| m.polls.picking == Some(EmojiFor::Added));
        let emoji = emoji_button(
            "poll-add-emoji",
            28.0,
            adding.emoji.clone(),
            picking,
            &field.emoji,
            &field.emoji_at,
            EmojiFor::Added,
            self.app,
        )
        .ml(px(-4.0));
        let row = div()
            .id("add-row")
            .debug_selector(|| "poll-add-row".to_string())
            .w_full()
            .min_h(px(40.0))
            .py(px(4.0))
            .pl(px(12.0))
            .pr(px(6.0))
            .flex()
            .items_center()
            .gap(px(10.0))
            .rounded(px(theme::RADIUS_LG))
            .border_1()
            .border_color(edge)
            .bg(well())
            .shadow(vec![BoxShadow {
                color: faint(edge, 0.12),
                offset: point(px(0.0), px(0.0)),
                blur_radius: px(0.0),
                spread_radius: px(3.0),
                inset: false,
            }])
            .when(adding.sending, |el| el.opacity(0.7))
            .on_key_down(move |event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    cx.stop_propagation();
                    cancel(cx);
                }
            })
            .child(self.render_marker(false))
            .child(emoji)
            .child(div().flex_1().min_w_0().child(field.input.clone()))
            .child(
                div()
                    .flex_none()
                    .text_size(px(theme::TEXT_XS))
                    .font_features(theme::tabular_nums())
                    .text_color(if length > longest {
                        theme::danger()
                    } else {
                        theme::text_muted()
                    })
                    .child(format!("{length}/{longest}")),
            )
            .children((!self.narrow).then(|| {
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .px(px(6.0))
                    .py(px(2.0))
                    .rounded(px(theme::RADIUS_SM))
                    .border_1()
                    .border_color(theme::border_light())
                    .bg(theme::well())
                    .text_size(px(theme::TEXT_XS))
                    .line_height(px(16.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text_2())
                    .child(icon(Icon::CornerDownLeft, px(12.0), theme::text_2()))
                    .child("Enter")
            }));
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(5.0))
            .child(row)
            .child(
                div()
                    .debug_selector(move || {
                        if wrong {
                            "poll-add-error".to_string()
                        } else {
                            "poll-add-help".to_string()
                        }
                    })
                    .w_full()
                    .pl(px(2.0))
                    .text_size(px(theme::TEXT_SM))
                    .line_height(theme::line_height_for(theme::TEXT_SM, 1.45))
                    .text_color(if wrong {
                        theme::danger()
                    } else {
                        theme::text_2()
                    })
                    .child(match &adding.error {
                        Some(error) => error.clone(),
                        None => ADD_OPTION_HELP.to_owned(),
                    }),
            )
            .into_any_element()
    }
}

/// Tab stops here, and shows where it is.
fn focusable<E: StatefulInteractiveElement + Styled>(el: E) -> E {
    el.tab_index(0).focus_visible(|s| {
        s.shadow(vec![BoxShadow {
            color: theme::focus_ring().into(),
            offset: point(px(0.0), px(0.0)),
            blur_radius: px(0.0),
            spread_radius: px(1.5),
            inset: true,
        }])
    })
}

/// The button before the words of an option that is being written: its emoji, or a way to one.
#[allow(clippy::too_many_arguments)]
pub(crate) fn emoji_button(
    id: impl Into<SharedString>,
    side: f32,
    emoji: Option<String>,
    picking: bool,
    focus: &FocusHandle,
    at: &BoundsSlot,
    of: EmojiFor,
    app: &ViewApp,
) -> gpui::Stateful<gpui::Div> {
    let id = id.into();
    let (app, bounds, group) = (app.clone(), Rc::clone(at), id.clone());
    let ground = faint(theme::text(), if picking { 0.12 } else { 0.06 });
    keeps_keyboard(div().id(id.clone()))
        .debug_selector(move || id.to_string())
        .group(group.clone())
        .track_focus(focus)
        .relative()
        .flex_none()
        .size(px(side))
        .rounded(px(theme::RADIUS_SM))
        .flex()
        .items_center()
        .justify_center()
        .bg(ground)
        .border_1()
        .border_color(rgba(0))
        .hover(|s| s.bg(faint(theme::text(), 0.12)))
        .focus_visible(|s| s.border_color(theme::focus_ring()))
        .cursor_pointer()
        .on_click(move |_, _, cx| emoji_popover::open_for_poll(&app, of, bounds.get(), cx))
        .child(measure(at))
        .child(match emoji {
            Some(emoji) => div()
                .font(emoji_font())
                .text_size(px(16.0))
                .line_height(px(20.0))
                .child(emoji)
                .into_any_element(),
            None => {
                let color = if picking {
                    theme::text_2()
                } else {
                    theme::text_3()
                };
                icon(Icon::MoodPlus, px(16.0), color)
                    .group_hover(group, |s| s.text_color(theme::text_2()))
                    .into_any_element()
            }
        })
}

// ── Who voted ──────────────────────────────────────────────────────────────

pub(crate) struct Voter {
    pub name: String,
    pub picture: Option<Arc<RenderImage>>,
    pub is_us: bool,
}

/// The list of who voted for an option, as it is drawn.
pub(crate) struct VotersList {
    /// The option's emoji and words.
    pub title: String,
    pub count: u32,
    pub people: Vec<Voter>,
    pub loading: bool,
    pub failed: bool,
    pub focus: FocusHandle,
    pub scroll: ScrollHandle,
}

/// The list at the button `at`: under it, or over it where there is no room.
pub(crate) fn render_voters(
    app: &ViewApp,
    list: VotersList,
    at: gpui::Bounds<gpui::Pixels>,
    window: &Window,
) -> AnyElement {
    let hide = |app: &ViewApp| {
        let app = app.clone();
        move |cx: &mut App| app.act(Action::Poll(PollAction::HideVoters), cx)
    };
    let (outside, other_outside, wheel, escape) = (hide(app), hide(app), hide(app), hide(app));
    let more = app.clone();
    let note = || {
        div()
            .w_full()
            .px(px(8.0))
            .py(px(6.0))
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.0))
            .text_size(px(theme::TEXT_SM))
            .line_height(px(18.0))
            .text_color(theme::text_3())
    };
    let nobody = !list.loading && !list.failed && list.people.is_empty();
    let rows = list.people.into_iter().enumerate().map(|(ix, person)| {
        let name = if person.is_us {
            format!("{} (you)", person.name)
        } else {
            person.name.clone()
        };
        let selector = format!("poll-voter-{name}");
        div()
            .debug_selector(move || selector)
            .w_full()
            .flex_none()
            .flex()
            .items_center()
            .gap(px(8.0))
            .px(px(8.0))
            .py(px(5.0))
            .text_size(px(theme::TEXT_BASE))
            .text_color(theme::text_2())
            .child(
                Avatar::new(person.name)
                    .id(("poll-voter-list-avatar", ix))
                    .image(person.picture)
                    .size(AvatarSize::Xs),
            )
            .child(div().min_w_0().truncate().child(emoji_text(name)))
    });
    let people = div()
        .id("poll-voters-list")
        .debug_selector(|| "poll-voters-list".to_string())
        .w_full()
        .max_h(px(VOTERS_LIST_HEIGHT))
        .overflow_y_scroll()
        .track_scroll(&list.scroll)
        .flex()
        .flex_col()
        .gap(px(2.0))
        .children(rows)
        .children(
            list.loading
                .then(|| note().flex_none().child(VOTERS_LOADING)),
        )
        .children(list.failed.then(|| {
            note().flex_none().child(VOTERS_FAILED).child(
                div()
                    .id("poll-voters-retry")
                    .debug_selector(|| "poll-voters-retry".to_string())
                    .px(px(8.0))
                    .py(px(2.0))
                    .rounded(px(theme::RADIUS_SM))
                    .bg(theme::surface())
                    .text_size(px(theme::TEXT_XS))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text_2())
                    .hover(|s| s.text_color(theme::text()))
                    .cursor_pointer()
                    .child("Try again")
                    .on_click(move |_, _, cx| {
                        more.act(Action::Poll(PollAction::MoreVoters), cx);
                    }),
            )
        }))
        .children(nobody.then(|| note().flex_none().child(VOTERS_NONE)));
    let bar = div()
        .absolute()
        .top_0()
        .bottom_0()
        .right(px(-2.0))
        .w(px(theme::SCROLLBAR_WIDTH))
        .child(Scrollbar::new("poll-voters-bar", list.scroll).parent_hovered(true));
    let panel = div()
        .id("poll-voters")
        .debug_selector(|| "poll-voters".to_string())
        .aria_label(format!("Who voted for {}", list.title))
        .track_focus(&list.focus)
        .w(px(VOTERS_WIDTH))
        .p(px(4.0))
        .rounded(px(theme::RADIUS_LG))
        .bg(theme::canvas())
        .border_1()
        .border_color(theme::border_light())
        .shadow(theme::floating_shadows())
        .occlude()
        .flex()
        .flex_col()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_key_down(move |event: &KeyDownEvent, _, cx| {
            if event.keystroke.key == "escape" {
                cx.stop_propagation();
                escape(cx);
            }
        })
        .child(
            div()
                .w_full()
                .mb(px(4.0))
                .px(px(8.0))
                .pt(px(6.0))
                .pb(px(8.0))
                .border_b_1()
                .border_color(theme::hairline())
                .flex()
                .items_baseline()
                .justify_between()
                .gap(px(8.0))
                .line_height(px(18.0))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(px(theme::TEXT_SM))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::text())
                        .child(emoji_text(list.title)),
                )
                .child(
                    div()
                        .flex_none()
                        .text_size(px(theme::TEXT_XS))
                        .font_features(theme::tabular_nums())
                        .text_color(theme::text_2())
                        .child(votes_text(list.count)),
                ),
        )
        .child(div().relative().w_full().child(people).child(bar));
    // By how high it will be with everybody in it, so that it does not change sides when they come.
    let rows = (list.count as f32 * 34.0).min(VOTERS_LIST_HEIGHT);
    let room_under = window.viewport_size().height - at.bottom();
    let over = room_under < px(rows + VOTERS_AROUND) && at.top() > room_under;
    let (corner, own, gap) = if over {
        (Anchor::TopRight, Anchor::BottomRight, -6.0)
    } else {
        (Anchor::BottomRight, Anchor::TopRight, 6.0)
    };
    let backdrop = div()
        .absolute()
        .inset_0()
        .size_full()
        .occlude()
        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
            cx.stop_propagation();
            outside(cx);
        })
        .on_mouse_down(MouseButton::Right, move |_, _, cx| {
            cx.stop_propagation();
            other_outside(cx);
        })
        .on_scroll(move |_, _, cx| wheel(cx))
        .child(
            anchored()
                .anchor(own)
                .attach(at, corner)
                .offset(point(px(0.0), px(gap)))
                .snap_to_window_with_margin(px(8.0))
                .child(panel),
        );
    let whole = window.viewport_size();
    // It is drawn by the feed, whose element is only a part of the window: give it all of it.
    deferred(
        anchored().position(point(px(0.0), px(0.0))).child(
            div()
                .relative()
                .w(whole.width)
                .h(whole.height)
                .child(backdrop),
        ),
    )
    .with_priority(25)
    .into_any_element()
}
