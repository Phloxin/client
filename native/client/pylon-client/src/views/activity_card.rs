// The card of an activity room in the chat: what it is, since when, and who is in it. It changes in
// place when the room ends, to who won or who was there.
//
// Called by `message_row.rs` for a message of an activity. What outlasts a drawing of the row (which
// scoreboards are open, what moves, the clock's next second) belongs to the feed, in
// `chat_feed/activities.rs`, which also has the row measured again when its height changes.
//
// Reads the message's `ActivityCard`, the room it is of, `room_button` and `clock_text`.
//
// Sends `ActivityAction::Join`, which also opens the tab of a room we are in.

use gpui::{
    AnyElement, App, Entity, FontWeight, Hsla, SharedString, Window, canvas, div, point,
    prelude::*, px,
};
use pylon_activities_api::{
    ActivityResult,
    cards::{
        ActivityCardModel, ActivityIcon, CardFooter, CardStatus, activity_card_meta,
        activity_card_model, activity_footer_label, activity_type, format_score,
    },
};
use pylon_call_api::{ChannelId, ClientId};
use pylon_chat_api::MessageId;
use pylon_client_host::crash::wall_now_ms;
use pylon_client_state::{Action, ActivityAction, ClientModel, activities::CardButton};
use pylon_ui::{
    Avatar, AvatarSize, Icon, emoji_text, icon,
    motion::shifted,
    theme,
    widgets::{Button, ButtonSize, ButtonVariant, PylonTooltipExt},
};

use crate::views::{
    chat_feed::ChatFeedView,
    connection::ViewApp,
    poll_card::{card_ground, mix},
};

const CARD_WIDTH: f32 = 420.0;
const PAD: f32 = 12.0;
const TILE: f32 = 40.0;
/// With less than this for the name the pill goes under it.
const NAME_MIN: f32 = 100.0;
const PICTURE: f32 = 24.0;
const PICTURES_OVERLAP: f32 = 8.0;
/// The gap around a picture that lies on another.
const PICTURE_GAP: f32 = 2.0;
/// More people than this in a room are counted and not drawn.
pub(crate) const PICTURES: usize = 3;
/// A scoreboard has more rows than this only when it is asked to.
pub(crate) const SCORES: usize = 4;
/// How far to the left a picture begins that comes to the others.
const PICTURE_FROM: f32 = -6.0;

/// What the feed holds for the card of one message.
pub(crate) struct Held {
    /// All of its scores are on show.
    pub expanded: bool,
    /// How much of the pill and of the lower part is seen, while they fade in.
    pub pill: f32,
    pub footer: f32,
    /// Who has just come in, and how far they are on their way.
    pub came: Vec<(ClientId, f32)>,
}

/// What a card draws.
pub(crate) struct Card {
    pub model: ActivityCardModel,
    /// When it ran and for how long, once it is over. An open room has no such line: the message's
    /// own header says who started it and when.
    pub meta: Option<String>,
    pub button: CardButton,
}

/// The card of a message, if it has one.
pub(crate) fn card_of(m: &ClientModel, channel: &ChannelId, message: &MessageId) -> Option<Card> {
    let message = m.chat.messages.window(channel).message(message)?;
    let card = message.activity.as_ref()?;
    let room = m.activities.room(&card.room_id);
    let model = activity_card_model(card, message.timestamp_ms, room);
    let over = model.status == CardStatus::Ended
        && model.ended_at.is_some()
        && model.duration_ms.is_some();
    let meta = over.then(|| {
        let creator = &message.author_id;
        let is_own = m.self_id() == Some(creator);
        activity_card_meta(&model, m.name_of(creator), is_own, |at| m.clock_text(at))
    });
    let button = m.room_button(&model.room_id);
    Some(Card {
        model,
        meta,
        button,
    })
}

/// The picture of an activity, on its card, its tab and in the menu.
pub(crate) fn activity_icon(activity: &str) -> Icon {
    match activity_type(activity).icon {
        ActivityIcon::TicTacToe => Icon::TicTac,
        ActivityIcon::Circles => Icon::Circles,
        ActivityIcon::Cards => Icon::Cards,
        ActivityIcon::Chess => Icon::Chess,
        ActivityIcon::Tv => Icon::DeviceTv,
        ActivityIcon::Spade => Icon::Spade,
        ActivityIcon::PokerChip => Icon::PokerChip,
        ActivityIcon::Chalkboard => Icon::Chalkboard,
        ActivityIcon::Clover => Icon::Clover,
        ActivityIcon::Spy => Icon::Spy,
        ActivityIcon::Gamepad => Icon::DeviceGamepad2,
    }
}

/// "4:12", or "1:04:12" from an hour on. A start ahead of our clock, which is not the server's, reads
/// as 0:00.
pub(crate) fn elapsed_text(started_at: u64, now: u64) -> String {
    let seconds = now.saturating_sub(started_at) / 1000;
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

/// The rows a scoreboard draws.
pub(crate) fn shown_scores(results: &[ActivityResult], expanded: bool) -> &[ActivityResult] {
    let most = if expanded { results.len() } else { SCORES };
    &results[..results.len().min(most)]
}

fn faint(share: f32) -> Hsla {
    Hsla::from(theme::text()).opacity(share)
}

pub(crate) fn render(
    app: &ViewApp,
    feed: &Entity<ChatFeedView>,
    message: &MessageId,
    card: &Card,
    held: &Held,
    cx: &mut App,
) -> AnyElement {
    let model = &card.model;
    let live = model.status == CardStatus::Live;
    let selector = format!("message-{message}-activity");
    let (tile_ground, tile_color) = if live {
        let primary = theme::primary();
        (Hsla::from(primary).opacity(0.16), primary)
    } else {
        (faint(0.08), theme::text_2())
    };
    let tile = div()
        .flex_none()
        .size(px(TILE))
        .rounded(px(theme::RADIUS_MD))
        .bg(tile_ground)
        .flex()
        .items_center()
        .justify_center()
        .child(icon(
            activity_icon(&model.activity_id),
            px(22.0),
            tile_color,
        ));
    let heading = div()
        .flex_1()
        .min_w(px(NAME_MIN))
        .flex()
        .flex_col()
        .gap(px(2.0))
        .child(
            div()
                .debug_selector(|| "activity-name".to_string())
                .truncate()
                .text_size(px(theme::TEXT_LG))
                .line_height(px(20.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme::text())
                .child(emoji_text(model.name.clone())),
        )
        .children(card.meta.clone().map(|meta| {
            div()
                .debug_selector(|| "activity-meta".to_string())
                .truncate()
                .text_size(px(theme::TEXT_BASE))
                .line_height(px(18.0))
                .text_color(theme::text_2())
                .child(emoji_text(meta))
        }));
    let pill = if live {
        live_pill(app, feed, &model.room_id, model.started_at).into_any_element()
    } else {
        pill(theme::text_2().into(), faint(0.08))
            .debug_selector(|| "activity-ended".to_string())
            .child("Ended")
            .into_any_element()
    };
    let detail = model.detail.clone().map(|detail| {
        div()
            .id("activity-detail")
            .debug_selector(|| "activity-detail".to_string())
            .w_full()
            .min_w_0()
            .flex()
            .items_center()
            .gap(px(6.0))
            .text_size(px(theme::TEXT_BASE))
            .line_height(px(18.0))
            .text_color(theme::text_2())
            .pylon_tooltip(detail.clone())
            .child(icon(Icon::PlayerPlay, px(14.0), theme::text_muted()))
            .child(div().min_w_0().truncate().child(emoji_text(detail)))
    });
    let footer = model.footer.map(|footer| {
        let inside = match footer {
            CardFooter::Scoreboard => {
                scoreboard(app, feed, message, model, held.expanded, cx).into_any_element()
            }
            CardFooter::Room | CardFooter::Participants => {
                people(app, card, footer, held, cx).into_any_element()
            }
        };
        let footer = div()
            .w_full()
            .pt(px(10.0))
            .border_t_1()
            .border_color(theme::hairline())
            .child(inside);
        shifted(footer, point(px(0.0), px(0.0)), held.footer)
    });
    div()
        .id("activity-card")
        .debug_selector(move || selector)
        .aria_label(format!("Activity: {}", model.name))
        .w_full()
        .max_w(px(CARD_WIDTH))
        .min_w_0()
        .p(px(PAD))
        .rounded(px(theme::RADIUS_LG))
        .border_1()
        .border_color(theme::border_light())
        .bg(theme::ground(theme::Ground::Card))
        .flex()
        .flex_col()
        .gap(px(10.0))
        .text_color(theme::text())
        .child(
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_x(px(12.0))
                .gap_y(px(8.0))
                .child(tile)
                .child(heading)
                .child(shifted(pill, point(px(0.0), px(0.0)), held.pill)),
        )
        .children(detail)
        .children(footer)
        .into_any_element()
}

fn pill(color: Hsla, ground: Hsla) -> gpui::Div {
    div()
        .flex_none()
        .flex()
        .items_center()
        .gap(px(6.0))
        .px(px(8.0))
        .py(px(2.0))
        .rounded_full()
        .bg(ground)
        .text_size(px(theme::TEXT_XS))
        .line_height(px(17.0))
        .font_weight(FontWeight::SEMIBOLD)
        .font_features(theme::tabular_nums())
        .text_color(color)
        .whitespace_nowrap()
}

/// For how long the room has been open. Being painted where it can be seen is what has the feed draw
/// it anew with the next second, so that nothing runs for a card that is out of sight.
fn live_pill(
    app: &ViewApp,
    feed: &Entity<ChatFeedView>,
    room_id: &pylon_activities_api::RoomId,
    started_at: u64,
) -> impl IntoElement {
    let success = theme::success();
    let app = app.clone();
    let feed = feed.clone();
    let warm_key = format!("act-{}", room_id.as_str());
    pill(success.into(), Hsla::from(success).opacity(0.16))
        .debug_selector(|| "activity-live".to_string())
        .relative()
        .child(div().flex_none().size(px(6.0)).rounded_full().bg(success))
        .child(SharedString::from(format!(
            "Live · {}",
            elapsed_text(started_at, wall_now_ms())
        )))
        .child(
            canvas(
                |_, _, _| {},
                move |bounds, _, window: &mut Window, cx| {
                    let seen = bounds.intersect(&window.content_mask().bounds);
                    if seen.size.width > px(0.0) && seen.size.height > px(0.0) {
                        app.warm_up_web_for(&warm_key, cx);
                        feed.update(cx, |feed, cx| feed.live_card_seen(started_at, cx));
                    }
                },
            )
            .absolute()
            .inset_0()
            .size_full(),
        )
}

fn picture(app: &ViewApp, client: &ClientId, cx: &mut App) -> (String, Avatar) {
    let name = app.read_model(cx, |m| m.name_of(client).to_owned());
    let picture = Avatar::new(name.clone())
        .id(SharedString::from(format!(
            "activity-avatar-{}",
            client.as_str()
        )))
        .image(app.avatar_for_client(client, cx))
        .size(AvatarSize::Custom(PICTURE))
        .opaque_stack(true);
    (name, picture)
}

/// Lays a picture over the one before it, of which a gap is cut out in the colour of the card.
fn over_the_last(first: bool) -> gpui::Div {
    let around = PICTURE + 2.0 * PICTURE_GAP;
    div()
        .relative()
        .flex_none()
        .size(px(PICTURE))
        .when(!first, |el| {
            el.ml(px(-PICTURES_OVERLAP)).child(
                // Only where the one before it is.
                div()
                    .absolute()
                    .top(px(-PICTURE_GAP))
                    .left(px(-PICTURE_GAP))
                    .w(px(PICTURES_OVERLAP + PICTURE_GAP))
                    .h(px(around))
                    .overflow_hidden()
                    .child(
                        div()
                            .size(px(around))
                            .flex_none()
                            .rounded_full()
                            .bg(card_ground()),
                    ),
            )
        })
}

/// Who is in the room, or was, and the way in.
fn people(
    app: &ViewApp,
    card: &Card,
    footer: CardFooter,
    held: &Held,
    cx: &mut App,
) -> impl IntoElement + use<> {
    let model = &card.model;
    let there = &model.participants;
    let shown = there.iter().take(PICTURES).enumerate().map(|(n, client)| {
        let (name, picture) = picture(app, client, cx);
        let selector = format!("activity-person-{client}");
        let picture = over_the_last(n == 0).child(
            div()
                .id(SharedString::from(selector.clone()))
                .debug_selector(move || selector)
                .aria_label(name.clone())
                .pylon_tooltip(name)
                .child(picture),
        );
        let came = held.came.iter().find(|(came, _)| came == client);
        let there = came.map_or(1.0, |(_, there)| *there);
        let by = point(px(PICTURE_FROM * (1.0 - there)), px(0.0));
        shifted(picture, by, there.clamp(0.0, 1.0)).into_any_element()
    });
    let shown: Vec<AnyElement> = shown.collect();
    let hidden = there.get(PICTURES..).unwrap_or_default();
    let more = (!hidden.is_empty()).then(|| {
        let names: Vec<String> = app.read_model(cx, |m| {
            let names = hidden.iter().map(|client| m.name_of(client).to_owned());
            names.collect()
        });
        over_the_last(false).child(
            div()
                .id("activity-more")
                .debug_selector(|| "activity-more".to_string())
                .size_full()
                .rounded_full()
                .bg(mix(theme::text(), 0.12, card_ground()))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(theme::TEXT_XS))
                .font_weight(FontWeight::SEMIBOLD)
                .font_features(theme::tabular_nums())
                .text_color(theme::text_2())
                .pylon_tooltip(names.join(", "))
                .child(format!("+{}", hidden.len())),
        )
    });
    let verb = activity_type(&model.activity_id).ended_verb;
    div()
        .w_full()
        .min_w_0()
        .flex()
        .items_center()
        .gap(px(8.0))
        .children((!shown.is_empty()).then(|| {
            div()
                .flex_none()
                .flex()
                .items_center()
                .children(shown)
                .children(more)
        }))
        .child(
            div()
                .debug_selector(|| "activity-label".to_string())
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(px(theme::TEXT_BASE))
                .line_height(px(18.0))
                .text_color(theme::text_2())
                .child(emoji_text(activity_footer_label(model, verb))),
        )
        .children((footer == CardFooter::Room).then(|| room_button(app, card)))
}

fn room_button(app: &ViewApp, card: &Card) -> impl IntoElement + use<> {
    let (app, room) = (app.clone(), card.model.room_id.clone());
    let CardButton { disabled, .. } = card.button;
    div()
        .id("activity-room")
        .debug_selector(|| "activity-room".to_string())
        .flex_none()
        .when_some(disabled, |el, why| el.pylon_tooltip(why))
        .child(
            Button::new("activity-room-button", card.button.label())
                .variant(ButtonVariant::Primary)
                .size(ButtonSize::Sm)
                .disabled(disabled.is_some())
                .on_click(move |_, cx| {
                    let join = ActivityAction::Join(room.clone());
                    app.act(Action::Activity(join), cx);
                }),
        )
}

fn scoreboard(
    app: &ViewApp,
    feed: &Entity<ChatFeedView>,
    message: &MessageId,
    model: &ActivityCardModel,
    expanded: bool,
    cx: &mut App,
) -> impl IntoElement + use<> {
    let results = model.results.as_deref().unwrap_or_default();
    let rows = shown_scores(results, expanded).iter().enumerate();
    let rows: Vec<AnyElement> = rows
        .map(|(n, result)| {
            let (name, picture) = picture(app, &result.client_id, cx);
            let won = n == 0 && model.trophy;
            let selector = format!("activity-score-{}", result.client_id);
            div()
                .debug_selector(move || selector)
                .w_full()
                .min_w_0()
                .flex()
                .items_center()
                .gap(px(8.0))
                .text_size(px(theme::TEXT_BASE))
                .line_height(px(18.0))
                .text_color(theme::text())
                .child(picture)
                .child(div().flex_1().min_w_0().truncate().child(emoji_text(name)))
                .children(won.then(|| {
                    div()
                        .id("activity-trophy")
                        .debug_selector(|| "activity-trophy".to_string())
                        .aria_label("Winner")
                        .flex_none()
                        .child(icon(Icon::Trophy, px(15.0), theme::primary()))
                }))
                .child(
                    div()
                        .flex_none()
                        .font_weight(FontWeight::SEMIBOLD)
                        .font_features(theme::tabular_nums())
                        .child(format_score(result.score, model.signed)),
                )
                .into_any_element()
        })
        .collect();
    let toggle = (results.len() > SCORES).then(|| {
        let (feed, message) = (feed.clone(), message.clone());
        let says = if expanded {
            "Show less".to_owned()
        } else {
            format!("Show all ({})", results.len())
        };
        div().w_full().flex().child(
            div()
                .id("activity-scores")
                .debug_selector(|| "activity-scores".to_string())
                .text_size(px(theme::TEXT_SM))
                .line_height(px(17.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme::primary())
                .cursor_pointer()
                .hover(|s| s.underline())
                .tab_index(0)
                .focus_visible(|s| s.underline().text_color(theme::focus_ring()))
                .child(says)
                .on_click(move |_, _, cx| {
                    feed.update(cx, |feed, cx| feed.toggle_scores(&message, cx));
                }),
        )
    });
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .children(rows)
        .children(toggle)
}
