// One row of a chat's feed: the channel's beginning, a loader, a day line, the "New" line, or a
// message.
//
// Called by the feed (`chat_feed.rs`) for every row its list lays out, several times in a frame that
// has to move the list. It keeps no state of its own and only reads the model.
//
// The space over a message belongs to its row, outside of what lights up under the pointer.
//
// The line of the message it answers, its reactions and its menu are in files of their own; the bar over
// a hovered message is the feed's, since it lies over two rows.

use std::{sync::Arc, time::Duration};

use gpui::{
    Animation, AnimationExt, AnyElement, App, CursorStyle, Entity, FontWeight, Hsla, MouseButton,
    MouseDownEvent, ObjectFit, Pixels, RenderImage, SharedString, Stateful, Window, div,
    ease_out_quint, img, prelude::*, px, size,
};
use pylon_call_api::{ChannelId, ClientId, MessageDisplay};
use pylon_chat_api::Attachment;
use pylon_client_state::{
    Action, ChatAction, ClientModel, OpenMenu, TabAction,
    chat::{
        layout::PaneId,
        messages::Edge,
        rows::{
            Beginning, EdgeState, EmojiSize, Header, Line, MessageBody, MessageRow, Row, RowContent,
        },
    },
};
use pylon_ui::{
    Avatar, AvatarSize, Icon, emoji_text, icon, theme,
    widgets::{
        MenuAnchor, PylonTooltipExt,
        markdown_view::{MarkdownEvent, MarkdownView, PreparedMarkdown},
    },
};

use crate::{
    app::PictureState,
    views::{
        activity_card, attachment_inline,
        chat_feed::{self, ChatFeedView, Marks, reactions, reply_line},
        connection::ViewApp,
        embed_card, member_menu, poll_card,
    },
};

/// Beside the text on both sides.
const PAD_X: f32 = 24.0;
const AVATAR: f32 = 36.0;
const AVATAR_GAP: f32 = 14.0;
/// Over the first row of the list.
const LIST_TOP: f32 = 18.0;
/// The height of a loader's row, whether there is one or not.
const EDGE_HEIGHT: f32 = 44.0;
/// A line of a message's text.
const LINE: f32 = 21.0;
/// What reacts to the pointer being anywhere over the message.
const HOVERED: &str = "message-row";

/// What a row is drawn with, beside the row itself.
pub(crate) struct Draw<'a> {
    pub app: &'a ViewApp,
    /// The feed, which is drawn anew when a picture has come.
    pub feed: Entity<ChatFeedView>,
    pub pane: PaneId,
    pub channel: &'a ChannelId,
    pub compact: bool,
    /// The message's files.
    pub files: Vec<Attachment>,
    /// The message's text, or a poke's note.
    pub text: Option<Arc<PreparedMarkdown>>,
    /// The message was just jumped to. The number tells one jump from the next.
    pub flash: Option<u64>,
    /// What its text is changed with, in the place of the text.
    pub editor: Option<AnyElement>,
    /// It is a match of the search.
    pub marks: Option<Marks>,
    /// It is lit up as if the pointer were on it.
    pub lit: bool,
    /// Its reactions, those on their way out too.
    pub chips: Vec<reactions::DrawnChip>,
    /// The share of the "New" line that is drawn, out of its tag, and the tag's opacity.
    pub new_line: (f32, f32),
    /// What the feed holds for its poll's card.
    pub poll: Option<poll_card::Held>,
    /// Its activity's card and what the feed holds for it.
    pub activity: Option<(activity_card::Card, activity_card::Held)>,
}

/// Whether messages are drawn without pictures, each with its name beside the text.
pub(crate) fn is_compact(m: &ClientModel) -> bool {
    m.core.settings.chat.message_display == MessageDisplay::Compact
}

/// Whether what the message says starts on the line of the author's name.
pub(crate) fn stands_beside(row: &MessageRow, compact: bool) -> bool {
    compact && row.header == Header::Shown
}

/// How much of the row what stands beside the message's text takes, the row's own padding included.
pub(crate) fn beside_the_text(row: &MessageRow, compact: bool) -> f32 {
    let gutter = if compact || row.header == Header::Without {
        0.0
    } else {
        AVATAR + AVATAR_GAP
    };
    2.0 * PAD_X + gutter
}

/// The space of a message's row that is over the message and does not belong to it.
pub(crate) fn space_over(message: &MessageRow, compact: bool) -> Pixels {
    px(match message.header {
        _ if compact => 2.0,
        Header::Shown => 12.0,
        Header::Grouped => 0.0,
        Header::Without => 4.0,
    })
}

pub(crate) fn render_row(draw: Draw, row: &Row, window: &mut Window, cx: &mut App) -> AnyElement {
    let selector = row.id.to_string();
    match &row.content {
        RowContent::Beginning(beginning) => {
            render_beginning(&draw, beginning, window, cx).into_any_element()
        }
        RowContent::Edge(state) => {
            let edge = row.id.edge().unwrap_or(Edge::Older);
            render_edge(&draw, edge, *state).into_any_element()
        }
        RowContent::Day(day) => render_day(selector, day).into_any_element(),
        RowContent::New => render_new_line(draw.new_line).into_any_element(),
        RowContent::Message(message) => {
            render_message(draw, selector, message, window, cx).into_any_element()
        }
    }
}

// ── The rows between messages ──────────────────────────────────────────────

fn render_beginning(
    draw: &Draw,
    beginning: &Beginning,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement + use<> {
    let picture = beginning
        .icon
        .is_some()
        .then(|| channel_picture(draw, beginning.direct, window, cx))
        .flatten();
    let glyph = if beginning.direct {
        Icon::Message2
    } else {
        Icon::DiamondsFilled
    };
    div()
        .debug_selector(|| "beginning".to_string())
        .w_full()
        .pt(px(LIST_TOP + 32.0))
        .px(px(PAD_X))
        .pb(px(8.0))
        .flex()
        .flex_col()
        .child(
            div()
                .size(px(56.0))
                .rounded_full()
                .overflow_hidden()
                .bg(theme::ground(theme::Ground::Well))
                .flex()
                .items_center()
                .justify_center()
                .child(match picture {
                    Some(picture) => img(picture)
                        .id("beginning-picture")
                        .size(px(56.0))
                        .rounded_full()
                        .object_fit(ObjectFit::Cover)
                        .into_any_element(),
                    None => icon(glyph, px(26.0), theme::text_3()).into_any_element(),
                }),
        )
        .child(
            div()
                .mt(px(12.0))
                .w_full()
                .text_size(px(theme::TEXT_XL))
                .line_height(px(21.0))
                .font_weight(FontWeight::BOLD)
                .text_color(theme::text())
                .child(emoji_text(beginning.title.clone())),
        )
        .child(
            div()
                .mt(px(4.0))
                .w_full()
                .text_size(px(theme::TEXT_SM))
                .line_height(px(19.0))
                .text_color(theme::text_2())
                .child(beginning.line),
        )
        .child(div().mt(px(16.0)).w_full().h(px(1.0)).bg(theme::hairline()))
}

/// The icon a server channel has, or the picture of the one other person in a direct chat.
fn channel_picture(
    draw: &Draw,
    direct: bool,
    window: &mut Window,
    cx: &mut App,
) -> Option<Arc<RenderImage>> {
    if !direct && let ViewApp::Live(app) = draw.app {
        let side = gpui::DevicePixels((56.0 * window.scale_factor()).ceil() as i32);
        let state = app.update(cx, |app, cx| {
            app.channel_icon(draw.feed.entity_id(), draw.channel, size(side, side), cx)
        });
        return match state {
            Some(PictureState::Ready(picture)) => Some(picture.image),
            _ => None,
        };
    }
    draw.app.channel_icon(draw.channel, cx)
}

/// One end of what is loaded. As high with a loader as without one, so that nothing moves when it
/// appears.
fn render_edge(draw: &Draw, edge: Edge, state: EdgeState) -> impl IntoElement + use<> {
    let (name, loading, failed) = match edge {
        Edge::Newer => (
            "newer",
            "Loading newer messages",
            "Couldn't load newer messages",
        ),
        Edge::Older | Edge::Latest => (
            "older",
            "Loading older messages",
            "Couldn't load older messages",
        ),
    };
    let row = div()
        .debug_selector(move || name.to_string())
        .w_full()
        .when(edge != Edge::Newer, |el| el.pt(px(LIST_TOP)));
    let line = div()
        .h(px(EDGE_HEIGHT))
        .px(px(PAD_X))
        .flex()
        .items_center()
        .justify_center()
        .gap(px(8.0))
        .text_size(px(theme::TEXT_XS))
        .text_color(theme::text_muted());
    row.child(match state {
        EdgeState::Idle => line,
        EdgeState::Loading => line.child(dots(name)).child(
            div()
                .debug_selector(move || format!("{name}-loading"))
                .child(loading),
        ),
        EdgeState::Failed => {
            let (app, channel) = (draw.app.clone(), draw.channel.clone());
            line.child(
                div()
                    .debug_selector(move || format!("{name}-failed"))
                    .text_color(theme::text_2())
                    .child(failed),
            )
            .child(
                div()
                    .id(SharedString::from(format!("{name}-retry")))
                    .debug_selector(move || format!("{name}-retry"))
                    .px(px(4.0))
                    .py(px(2.0))
                    .rounded(px(theme::RADIUS_SM))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::primary())
                    .cursor(CursorStyle::PointingHand)
                    .hover(|s| s.underline())
                    .child("Retry")
                    .on_click(move |_, _, cx| {
                        let channel = channel.clone();
                        let retry = ChatAction::RetryLoad { channel, edge };
                        app.act(Action::Chat(retry), cx);
                    }),
            )
        }
    })
}

/// Three dots that rise one after another.
pub(crate) fn dots(id: &'static str) -> impl IntoElement {
    const ROUND: Duration = Duration::from_millis(1200);
    div()
        .flex_none()
        .flex()
        .gap(px(3.0))
        .children((0..3_u8).map(move |n| {
            let late = f32::from(n) * 0.125;
            div()
                .relative()
                .size(px(5.0))
                .rounded_full()
                .bg(theme::primary())
                .with_animation(
                    (id, usize::from(n)),
                    // As often as is seen to be smooth: each step draws the whole window.
                    Animation::new(ROUND).repeat_synced().with_max_fps(30.0),
                    move |dot, at| {
                        let at = (at - late).rem_euclid(1.0);
                        let up = (1.0 - (at / 0.3 - 1.0).abs()).max(0.0);
                        let up = up * up * (3.0 - 2.0 * up);
                        dot.top(px(-3.0 * up)).opacity(0.45 + 0.55 * up)
                    },
                )
        }))
}

fn render_day(selector: String, day: &str) -> impl IntoElement + use<> {
    let line = || div().flex_1().h(px(1.0)).bg(theme::hairline());
    div()
        .debug_selector(move || selector)
        .w_full()
        .pt(px(14.0))
        .px(px(PAD_X))
        .pb(px(8.0))
        .flex()
        .items_center()
        .gap(px(12.0))
        .child(line())
        .child(
            div()
                .flex_none()
                .px(px(10.0))
                .py(px(2.0))
                .rounded_full()
                .border_1()
                .border_color(theme::hairline())
                .bg(Hsla::from(theme::well()).opacity(0.5))
                .text_size(px(theme::TEXT_XS))
                .line_height(px(17.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::text_3())
                .child(day.to_owned()),
        )
        .child(line())
}

fn render_new_line((line, tag): (f32, f32)) -> impl IntoElement {
    div()
        .debug_selector(|| "new".to_string())
        .w_full()
        .px(px(PAD_X))
        .py(px(6.0))
        .flex()
        .items_center()
        .child(
            div().flex_1().flex().justify_end().child(
                div()
                    .debug_selector(|| "new-line".to_string())
                    .w(gpui::relative(line))
                    .h(px(1.0))
                    .bg(theme::primary()),
            ),
        )
        .child(
            div()
                .flex_none()
                .when(tag < 1.0, |el| el.opacity(tag))
                .px(px(8.0))
                .py(px(1.0))
                .rounded_full()
                .bg(theme::primary())
                .text_size(px(theme::TEXT_XS))
                .line_height(px(15.0))
                .font_weight(FontWeight::BOLD)
                .text_color(theme::on_primary())
                .child("New"),
        )
}

// ── A message ──────────────────────────────────────────────────────────────

/// Who wrote a message, as the roster has them now.
struct Author {
    id: ClientId,
    name: String,
    /// They are still on the server.
    known: bool,
    picture: Option<Arc<RenderImage>>,
}

impl Author {
    fn of(draw: &Draw, client: &ClientId, cx: &App) -> Self {
        let (name, known) = draw.app.read_model(cx, |m| {
            (
                m.name_of(client).to_owned(),
                m.core.directory.clients.contains_key(client),
            )
        });
        Self {
            id: client.clone(),
            name,
            known,
            picture: draw.app.avatar_for_client(client, cx),
        }
    }
}

fn render_message(
    mut draw: Draw,
    selector: String,
    message: &MessageRow,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement + use<> {
    let compact = draw.compact;
    let shows_author = message.header == Header::Shown;
    let author = shows_author.then(|| Author::of(&draw, &message.author, cx));
    let grouped = message.header == Header::Grouped;
    let over = space_over(message, compact);
    let pad = match message.header {
        _ if compact => 1.0,
        Header::Grouped => 2.0,
        Header::Shown | Header::Without => 3.0,
    };
    let editor = draw.editor.take();
    let is_edited = message.edited && editor.is_none();
    let is_meant = draw.marks.as_ref().is_some_and(|marks| marks.current);
    let (ground, under_pointer) = if is_meant {
        let ground = Hsla::from(theme::primary()).opacity(0.16);
        (Some(ground), ground)
    } else if message.mentions_me {
        let ground = Hsla::from(theme::info());
        (Some(ground.opacity(0.04)), ground.opacity(0.07))
    } else {
        (None, Hsla::from(theme::surface()).opacity(0.3))
    };
    let ground = if draw.lit {
        Some(under_pointer)
    } else {
        ground
    };

    let gutter = match (&author, message.header) {
        _ if compact => None,
        (Some(author), _) => Some(render_avatar(&draw, author).into_any_element()),
        (None, Header::Grouped) => Some(div().flex_none().w(px(AVATAR)).into_any_element()),
        (None, _) => None,
    };
    let hovered_time = (grouped && !compact).then(|| {
        div()
            .id("time-in-gutter")
            .debug_selector({
                let selector = selector.clone();
                move || format!("{selector}-time")
            })
            .absolute()
            .left_0()
            .top(px(pad))
            .w(px(PAD_X + AVATAR))
            .h(px(LINE))
            .flex()
            .justify_end()
            .text_size(px(10.0))
            .line_height(px(LINE))
            .text_color(theme::text_muted())
            .whitespace_nowrap()
            .invisible()
            .group_hover(HOVERED, |s| s.visible())
            .pylon_tooltip(message.full_time.clone())
            .child(message.time.clone())
    });

    let header = author
        .as_ref()
        .map(|author| render_header(&draw, author, message, is_edited));
    let beside = stands_beside(message, compact) && editor.is_none();
    let body = match editor {
        Some(editor) => Some(editor),
        None => render_body(&mut draw, &selector, message, cx),
    };
    let answers = message.reply.as_ref();
    let answers =
        answers.map(|reply| reply_line::render(draw.app, draw.channel, &message.id, reply, cx));
    let reactions = (!draw.chips.is_empty()).then(|| {
        let centered = message.header == Header::Without;
        reactions::render(
            draw.app,
            draw.channel,
            &message.id,
            std::mem::take(&mut draw.chips),
            centered,
        )
    });
    let files = (!draw.files.is_empty()).then(|| {
        div()
            .w_full()
            .mt(px(6.0))
            .flex()
            .flex_wrap()
            .gap(px(8.0))
            .children(draw.files.iter().map(|file| {
                attachment_inline::render(
                    draw.app,
                    draw.feed.entity_id(),
                    draw.channel,
                    &message.id,
                    file,
                    window,
                    cx,
                )
            }))
    });
    let previews: Vec<AnyElement> = {
        let place = embed_card::Place {
            app: draw.app,
            pane: draw.pane,
            view: draw.feed.entity_id(),
            channel: draw.channel,
            message: &message.id,
        };
        let previews = message.embeds.iter();
        previews
            .map(|embed| embed_card::render(&place, embed, window, cx))
            .collect()
    };
    // Over a line of its own under a grouped message's text; a header has it beside the time.
    let edited_under = (grouped && is_edited).then(|| edited(&selector).ml(px(6.0)));

    let column = div()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .children(answers)
        .map(|column| match header {
            Some(header) if beside => column.child(
                div()
                    .w_full()
                    .flex()
                    .gap(px(8.0))
                    // A large emoji stands on the line of the name, small text starts on it.
                    .map(|el| {
                        if message.emoji == EmojiSize::Normal {
                            el.items_start()
                        } else {
                            el.items_end()
                        }
                    })
                    .child(header.flex_none().max_w(gpui::relative(0.6)))
                    .child(div().flex_1().min_w_0().children(body)),
            ),
            Some(header) => column.child(header.mb(px(1.0))).children(body),
            None => column.children(body),
        })
        .children(edited_under)
        .children(files)
        .children(previews)
        .children(reactions);

    let (feed, of) = (draw.feed.clone(), message.id.clone());
    let row = div()
        .id(SharedString::from(selector.clone()))
        .group(HOVERED)
        .relative()
        .w_full()
        .px(px(PAD_X))
        .py(px(pad))
        .flex()
        .gap(px(if compact { 0.0 } else { AVATAR_GAP }))
        .when_some(ground, |el, ground| el.bg(ground))
        .when(message.mentions_me, |el| {
            el.child(
                div()
                    .debug_selector({
                        let selector = selector.clone();
                        move || format!("{selector}-mentions-us")
                    })
                    .absolute()
                    .left_0()
                    .top_0()
                    .bottom_0()
                    .w(px(2.0))
                    .bg(theme::info()),
            )
        })
        .hover(move |s| s.bg(under_pointer))
        .children(draw.flash.map(flash))
        .children(hovered_time)
        .children(gutter)
        .child(column)
        .on_mouse_down(MouseButton::Right, move |event: &MouseDownEvent, _, cx| {
            cx.stop_propagation();
            feed.update(cx, |feed, cx| feed.open_menu_of(&of, event.position, cx));
        });

    div()
        .debug_selector(move || selector)
        .w_full()
        .pt(over)
        .child(row)
}

/// Lights up behind the message a jump went to and fades.
fn flash(nonce: u64) -> impl IntoElement {
    let light = Hsla::from(theme::primary());
    div()
        .debug_selector(|| "message-flash".to_string())
        .absolute()
        .inset_0()
        .with_animation(
            ("message-flash", nonce),
            Animation::new(Duration::from_millis(1200)).with_easing(ease_out_quint()),
            move |el, at| el.bg(light.opacity(0.18 * (1.0 - at))),
        )
}

fn render_avatar(draw: &Draw, author: &Author) -> impl IntoElement + use<> {
    let avatar = div().flex_none().mt(px(2.0)).size(px(AVATAR)).child(
        Avatar::new(author.name.clone())
            .id(SharedString::from(format!(
                "author-avatar-img-{}",
                author.id.as_str()
            )))
            .image(author.picture.clone())
            .size(AvatarSize::Md),
    );
    opens_author(draw, author, "author-avatar", avatar, |s| s.opacity(0.88))
}

/// Makes `el` lead to the author: a click to their profile, a right click to their menu. Nothing,
/// for somebody who is gone.
fn opens_author(
    draw: &Draw,
    author: &Author,
    id: &'static str,
    el: gpui::Div,
    hovered: impl FnOnce(gpui::StyleRefinement) -> gpui::StyleRefinement,
) -> Stateful<gpui::Div> {
    let el = el.id(id);
    if !author.known {
        return el;
    }
    let (open, menu) = (draw.app.clone(), draw.app.clone());
    let (opened, client) = (author.id.clone(), author.id.clone());
    el.cursor(CursorStyle::PointingHand)
        .hover(hovered)
        .on_click(move |_, _, cx| {
            let profile = TabAction::OpenProfile(opened.clone());
            open.act(Action::Tabs(profile), cx);
        })
        .on_mouse_down(MouseButton::Right, move |event: &MouseDownEvent, _, cx| {
            cx.stop_propagation();
            member_menu::set_anchor(MenuAnchor::Point(event.position), cx);
            let of = OpenMenu::MemberMenu {
                client: client.clone(),
                channel: None,
            };
            menu.act(Action::OpenMenu(of), cx);
        })
}

fn render_header(draw: &Draw, author: &Author, message: &MessageRow, is_edited: bool) -> gpui::Div {
    let id = message.id.as_str().to_owned();
    let name = div()
        .debug_selector({
            let id = id.clone();
            move || format!("author-{id}")
        })
        .min_w_0()
        .truncate()
        .rounded(px(theme::RADIUS_SM))
        .text_size(px(theme::TEXT_MD))
        .line_height(px(LINE))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme::text())
        .child(emoji_text(author.name.clone()));
    let name = opens_author(draw, author, "author-name", name, |s| s.underline());
    div()
        .min_w_0()
        .flex()
        .items_baseline()
        .gap(px(8.0))
        .child(if author.known {
            name.tab_index(0)
                .focus_visible(|s| s.underline().text_color(theme::focus_ring()))
                .pylon_tooltip(format!("View {}'s profile", author.name))
                .into_any_element()
        } else {
            name.into_any_element()
        })
        .children((!message.time.is_empty()).then(|| {
            div()
                .id("time")
                .debug_selector(move || format!("time-{id}"))
                .flex_none()
                .text_size(px(theme::TEXT_XS))
                .line_height(px(LINE))
                .text_color(theme::text_muted())
                .whitespace_nowrap()
                .pylon_tooltip(message.full_time.clone())
                .child(message.time.clone())
        }))
        .children(is_edited.then(|| edited(&format!("message-{}", message.id))))
}

fn edited(selector: &str) -> gpui::Div {
    let selector = format!("{selector}-edited");
    div()
        .debug_selector(move || selector)
        .flex_none()
        .text_size(px(theme::TEXT_XS))
        .line_height(px(17.0))
        .text_color(theme::text_muted())
        .whitespace_nowrap()
        .child("(edited)")
}

/// What the message says, by its kind.
fn render_body(
    draw: &mut Draw,
    selector: &str,
    message: &MessageRow,
    cx: &mut App,
) -> Option<AnyElement> {
    let held = draw.poll.take();
    let activity = draw.activity.take();
    let draw = &*draw;
    let named = |kind: &str| {
        let selector = format!("{selector}-{kind}");
        div().debug_selector(move || selector)
    };
    let in_words = |line: &Line, cx: &App| {
        draw.app.read_model(cx, |m| {
            let clients = &m.core.directory.clients;
            line.with_names(|id| clients.get(id).map(|client| client.name.clone()))
        })
    };
    // A line of the server's own: small, in the middle, with its time.
    let notice = |kind: &str, glyph: Icon, line: String| {
        let quiet = theme::text_muted();
        named(kind)
            .w_full()
            .px(px(PAD_X))
            .py(px(4.0))
            .flex()
            .items_center()
            .justify_center()
            .gap(px(6.0))
            .text_size(px(theme::TEXT_XS))
            .line_height(px(17.0))
            .text_color(quiet)
            .child(icon(glyph, px(14.0), quiet))
            .child(div().min_w_0().child(emoji_text(line)))
            .child(
                div()
                    .id("time")
                    .flex_none()
                    .opacity(0.7)
                    .pylon_tooltip(message.full_time.clone())
                    .child(message.time.clone()),
            )
            .into_any_element()
    };
    let instead = |kind: &str, says: &'static str| {
        named(kind)
            .text_size(px(theme::TEXT_MD))
            .line_height(px(LINE))
            .italic()
            .text_color(theme::text_muted())
            .child(says)
            .into_any_element()
    };
    // A quiet line with an icon, under the author's name.
    let label = |kind: &str, glyph: Icon, line: String| {
        named(kind)
            .flex()
            .items_center()
            .gap(px(6.0))
            .text_size(px(theme::TEXT_SM))
            .line_height(px(LINE))
            .text_color(theme::text_muted())
            .child(icon(glyph, px(13.0), theme::text_muted()))
            .child(div().min_w_0().child(emoji_text(line)))
    };
    Some(match &message.body {
        MessageBody::Text => return render_text(draw, message, cx),
        MessageBody::CallStarted { line, .. } => {
            notice("call-started", Icon::PhoneCall, in_words(line, cx))
        }
        MessageBody::CallEnded { line } => notice("call-ended", Icon::PhoneEnd, in_words(line, cx)),
        MessageBody::Activity { line } => match activity {
            Some((card, held)) => {
                activity_card::render(draw.app, &draw.feed, &message.id, &card, &held, cx)
            }
            None => label("activity", Icon::DeviceGamepad2, in_words(line, cx)).into_any_element(),
        },
        MessageBody::Poke { line } => {
            let line = label("poke", Icon::HandFinger, in_words(line, cx));
            div()
                .w_full()
                .child(line)
                .children(render_text(draw, message, cx))
                .into_any_element()
        }
        MessageBody::Poll { .. } => match (&message.poll, held) {
            (Some(poll), Some(held)) => {
                poll_card::render(draw.app, &draw.feed, draw.channel, message, poll, held, cx)
            }
            _ => poll_card::render_missing(&format!("{selector}-poll")),
        },
        MessageBody::FileRemoved => instead("file-removed", "File removed"),
        MessageBody::Unsupported => instead("unsupported", "Unable to display this message type"),
    })
}

fn render_text(draw: &Draw, message: &MessageRow, cx: &mut App) -> Option<AnyElement> {
    let text = draw.text.clone()?;
    let selection = chat_feed::selection(cx);
    let directory = draw.app.read_model(cx, |m| Arc::clone(&m.core.directory));
    let app = draw.app.clone();
    let view = MarkdownView::new("text", text, &selection)
        .names(move |id| {
            let client = ClientId::parse(id)?;
            let name = &directory.clients.get(&client)?.name;
            (!name.is_empty()).then(|| name.clone())
        })
        .on_event(move |event, _, cx| match event {
            MarkdownEvent::Link { address } => open_link(&app, address, cx),
            MarkdownEvent::Mention { id, .. } => {
                if let Some(client) = ClientId::parse(id) {
                    app.act(Action::Tabs(TabAction::OpenProfile(client)), cx);
                }
            }
            MarkdownEvent::Cut(_) => {}
        });
    let view = match &draw.marks {
        // One message is one match, whatever number of places it has: the first stands for it.
        Some(marks) if marks.current => view.highlight(marks.query.clone()).current(0),
        Some(marks) => view.highlight(marks.query.clone()),
        None => view,
    };
    let view = match message.id.as_u64() {
        Some(order) => view.in_order(order),
        None => view,
    };
    let selector = format!("text-{}", message.id);
    Some(
        div()
            .debug_selector(move || selector)
            .w_full()
            .min_w_0()
            .child(view)
            .into_any_element(),
    )
}

fn open_link(app: &ViewApp, address: &str, cx: &mut App) {
    match app {
        ViewApp::Live(app) => app.update(cx, |app, cx| app.open_link(address, cx)),
        #[cfg(test)]
        ViewApp::Test(_) => cx.open_url(address),
    }
}
