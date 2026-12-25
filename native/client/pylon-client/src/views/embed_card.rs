// A link preview under a message: its title, a few words, and a picture, a film or a video of YouTube.
//
// Called by `message_row.rs` for each of `MessageRow::embeds`, in order. A picture comes from the
// program as a file's does (`attachments/calls.rs`), wherever on the web it lies.
//
// A picture opens in the viewer (`FileAction::OpenEmbed`). A film that lies elsewhere and a video of
// YouTube open in the browser; a film of our server opens in the system's program for it.

use std::hash::{DefaultHasher, Hash, Hasher};

use gpui::{
    AnyElement, App, EntityId, FontWeight, Hsla, ObjectFit, Pixels, SharedString, Size, Window,
    div, img, prelude::*, px, rgba, size,
};
use pylon_chat_api::{Attachment, AttachmentKind, ChannelId, EmbedMedia, FileId, MessageId};
use pylon_client_state::{
    Action, FileAction,
    embeds::{EmbedKind, EmbedRow},
};
use pylon_ui::{Icon, emoji_text, icon, theme};

use crate::{
    app::PictureState,
    views::{
        attachment_inline::attachments::{self, calls},
        connection::ViewApp,
        media,
    },
};

const WIDTH: f32 = 460.0;
const PAD_X: f32 = 14.0;
/// The coloured edge on the left.
const EDGE: f32 = 3.0;
const MEDIA_WIDTH: f32 = WIDTH - 2.0 * PAD_X - EDGE - 1.0;
const MEDIA_HEIGHT: f32 = 240.0;
/// What is kept for a picture of which no size is known: that of most previews.
const UNKNOWN: (u32, u32) = (1200, 630);
/// What a picture takes that could not be had.
const FAILED_HEIGHT: f32 = 64.0;

const MEDIA: &str = "embed-media";

/// The size a picture has in the card: its own, or as large as there is room for.
fn fitted((width, height): (u32, u32)) -> Size<Pixels> {
    let (width, height) = (width.max(1) as f32, height.max(1) as f32);
    let scale = (MEDIA_WIDTH / width).min(MEDIA_HEIGHT / height).min(1.0);
    size(px((width * scale).max(1.0)), px((height * scale).max(1.0)))
}

/// The address as a file, which is how the program fetches pictures. It goes by the address and the
/// number of bytes, which nobody knows here.
fn as_file(url: &str, kind: AttachmentKind) -> Attachment {
    let path = url.split(['?', '#']).next().unwrap_or_default();
    let name = path.rsplit('/').next().unwrap_or_default();
    let mut id = DefaultHasher::new();
    url.hash(&mut id);
    Attachment {
        id: FileId::from(id.finish()),
        filename: name.to_owned(),
        content_type: String::new(),
        size: 0,
        url: url.to_owned(),
        share_url: None,
        description: None,
        public: false,
        kind,
    }
}

/// Whether it lies on another server than ours.
pub(crate) fn is_elsewhere(url: &str) -> bool {
    url.starts_with("https://") || url.starts_with("http://")
}

/// The picture a preview is drawn with, if it has one.
fn picture_of(embed: &EmbedRow) -> Option<&EmbedMedia> {
    match &embed.what {
        EmbedKind::Picture(picture) | EmbedKind::YouTube { picture, .. } => Some(picture),
        EmbedKind::Film { poster, .. } => poster.as_ref(),
        EmbedKind::Text => None,
    }
}

fn told_size(media: &EmbedMedia) -> Option<(u32, u32)> {
    media
        .width
        .zip(media.height)
        .filter(|(w, h)| *w > 0 && *h > 0)
}

/// The picture's size: as it is, once that is known, else as the preview says.
fn size_of(app: &ViewApp, media: &EmbedMedia, cx: &App) -> Option<(u32, u32)> {
    calls::picture_size(app, &media.url, cx).or_else(|| told_size(media))
}

/// A number that changes whenever the height of the card may change: with its picture's size becoming
/// known, or the picture not to be had.
pub(crate) fn height_stamp(app: &ViewApp, embed: &EmbedRow, cx: &App) -> u64 {
    let mut stamp = DefaultHasher::new();
    if let Some(media) = picture_of(embed) {
        calls::picture_failed(app, &media.url, cx).hash(&mut stamp);
        size_of(app, media, cx).hash(&mut stamp);
    }
    stamp.finish()
}

pub(crate) struct Place<'a> {
    pub app: &'a ViewApp,
    /// The feed that draws it, which is drawn anew when the picture has come.
    pub view: EntityId,
    pub channel: &'a ChannelId,
    pub message: &'a MessageId,
}

pub(crate) fn render(place: &Place, embed: &EmbedRow, window: &Window, cx: &mut App) -> AnyElement {
    let selector = format!("embed-{}-{}", place.message, embed.index);
    let has_title = embed.title.is_some();
    let title = embed.title.clone().map(|title| {
        let words = div()
            .id("title")
            .debug_selector(|| "embed-title".to_string())
            .max_w_full()
            .text_size(px(theme::TEXT_MD))
            .line_height(px(21.0))
            .font_weight(FontWeight::SEMIBOLD)
            .child(emoji_text(title));
        let words = match embed.url.clone() {
            Some(url) => {
                let app = place.app.clone();
                words
                    .text_color(theme::primary())
                    .cursor_pointer()
                    .hover(|s| s.underline())
                    .tab_index(0)
                    .focus_visible(|s| s.underline().text_color(theme::focus_ring()))
                    .on_click(move |_, _, cx| calls::open_link(&app, &url, cx))
            }
            None => words.text_color(theme::text()),
        };
        // As wide as its words, so that beside them nothing is a link.
        div().w_full().mb(px(2.0)).flex().child(words)
    });
    let has_media = !matches!(embed.what, EmbedKind::Text);
    let description = embed.description.clone().map(|words| {
        div()
            .debug_selector(|| "embed-description".to_string())
            .w_full()
            .mb(px(6.0))
            .text_size(px(theme::TEXT_SM))
            .line_height(theme::line_height_for(theme::TEXT_SM, 1.45))
            .text_color(theme::text_3())
            .child(emoji_text(words))
    });
    let media = has_media.then(|| render_media(place, embed, window, cx));
    let hairline = theme::hairline();
    div()
        .id(SharedString::from(selector.clone()))
        .debug_selector(move || selector)
        .relative()
        .w_full()
        .max_w(px(WIDTH))
        .min_w_0()
        .mt(px(6.0))
        .py(px(11.0))
        .pl(px(PAD_X + EDGE))
        .pr(px(PAD_X + 1.0))
        .rounded(px(theme::RADIUS_MD))
        .bg(Hsla::from(theme::well()).opacity(0.7))
        .flex()
        .flex_col()
        // An edge has one colour: the coloured one on the left is another box's.
        .child(
            div()
                .absolute()
                .inset_0()
                .rounded(px(theme::RADIUS_MD))
                .border_t_1()
                .border_r_1()
                .border_b_1()
                .border_color(hairline),
        )
        .child(
            div()
                .absolute()
                .inset_0()
                .rounded(px(theme::RADIUS_MD))
                .border_l(px(EDGE))
                .border_color(theme::primary()),
        )
        .children(title)
        .children(description)
        .children(media.map(|media| {
            let over = has_title || embed.description.is_some();
            // A video's picture has no space of its own over it.
            let gap = over && !matches!(embed.what, EmbedKind::YouTube { .. });
            div().w_full().when(gap, |el| el.mt(px(4.0))).child(media)
        }))
        .into_any_element()
}

fn render_media(place: &Place, embed: &EmbedRow, window: &Window, cx: &mut App) -> AnyElement {
    if media::file_player_available()
        && let EmbedKind::Film { film, .. } = &embed.what
        && !is_elsewhere(&film.url)
    {
        let title = embed
            .title
            .as_deref()
            .unwrap_or_else(|| film.url.rsplit('/').next().unwrap_or("video"));
        let id = SharedString::from(format!("embed-film-{}-{}", place.message, embed.index));
        return media::film_card::render_embed(
            place.app,
            place.channel,
            id,
            &film.url,
            title,
            told_size(film),
            window,
            cx,
        );
    }
    let app = place.app;
    let media = picture_of(embed);
    let picture = media.map(|media| {
        let room = size(px(MEDIA_WIDTH), px(MEDIA_HEIGHT));
        let shown_in = attachments::on_screen(room, window.scale_factor());
        let file = as_file(&media.url, AttachmentKind::Image);
        calls::picture(app, place.view, place.channel, &file, shown_in, cx)
    });
    let failed = matches!(
        picture,
        Some(PictureState::Failed(_) | PictureState::TooLarge)
    );
    let known = media.and_then(|media| size_of(app, media, cx));
    let film = match &embed.what {
        EmbedKind::Film { film, .. } => told_size(film),
        _ => None,
    };
    let plays = !matches!(embed.what, EmbedKind::Picture(_));
    let room = fitted(
        known
            .or(film)
            .unwrap_or(if plays { (1280, 720) } else { UNKNOWN }),
    );
    let content = match picture {
        Some(PictureState::Ready(shown)) => img(shown.image)
            // Only an element with an id plays an animation.
            .id("picture")
            .debug_selector(|| "embed-picture-here".to_string())
            .size_full()
            .rounded(px(theme::RADIUS_SM))
            .object_fit(ObjectFit::Contain)
            .into_any_element(),
        _ => {
            let glyph = if failed { Icon::PhotoOff } else { Icon::Photo };
            div()
                .size_full()
                .rounded(px(theme::RADIUS_SM))
                .bg(theme::well())
                .flex()
                .items_center()
                .justify_center()
                .gap(px(8.0))
                .text_size(px(theme::TEXT_SM))
                .text_color(theme::text_muted())
                // The play badge stands in its place.
                .children((!plays).then(|| icon(glyph, px(20.0), theme::text_3())))
                .children((failed && !plays).then_some("Couldn't load this image"))
                .into_any_element()
        }
    };
    let frame = div()
        .id("media")
        .debug_selector(|| "embed-media".to_string())
        .group(MEDIA)
        .relative()
        .max_w_full()
        .rounded(px(theme::RADIUS_SM))
        .overflow_hidden()
        .cursor_pointer()
        .map(|el| {
            if failed && !plays {
                el.w_full().h(px(FAILED_HEIGHT))
            } else {
                // Narrower than the picture, the height follows the width.
                el.w(room.width).aspect_ratio(room.width / room.height)
            }
        })
        .child(content)
        .child(if plays {
            render_badge().into_any_element()
        } else {
            // A little brighter under the pointer.
            div()
                .absolute()
                .inset_0()
                .rounded(px(theme::RADIUS_SM))
                .group_hover(MEDIA, |s| s.bg(rgba(0xffffff0f)))
                .into_any_element()
        });
    let app = app.clone();
    match &embed.what {
        EmbedKind::Film { film, .. } if !is_elsewhere(&film.url) => {
            let (channel, file) = (
                place.channel.clone(),
                as_file(&film.url, AttachmentKind::Video),
            );
            frame
                .on_click(move |_, _, cx| {
                    calls::open_with_system(&app, channel.clone(), &file, cx);
                })
                .into_any_element()
        }
        EmbedKind::Film { film, .. } => {
            let url = film.url.clone();
            frame
                .on_click(move |_, _, cx| calls::open_link(&app, &url, cx))
                .into_any_element()
        }
        EmbedKind::YouTube { .. } => {
            let url = embed.url.clone().unwrap_or_default();
            frame
                .aria_label("Play")
                .on_click(move |_, _, cx| calls::open_link(&app, &url, cx))
                .into_any_element()
        }
        EmbedKind::Picture(picture) => {
            let (channel, message) = (place.channel.clone(), place.message.clone());
            let (index, file) = (embed.index, as_file(&picture.url, AttachmentKind::Image));
            frame
                .on_click(move |_, _, cx| {
                    if calls::picture_failed(&app, &file.url, cx) {
                        calls::retry_picture(&app, &channel, &file, cx);
                    }
                    let open = FileAction::OpenEmbed {
                        channel: channel.clone(),
                        message: message.clone(),
                        embed: index,
                    };
                    app.act(Action::Files(open), cx);
                })
                .into_any_element()
        }
        EmbedKind::Text => frame.into_any_element(),
    }
}

/// Over what is played by a click.
fn render_badge() -> impl IntoElement {
    let black = |opacity| gpui::black().opacity(opacity);
    div()
        .absolute()
        .inset_0()
        .rounded(px(theme::RADIUS_SM))
        .flex()
        .items_center()
        .justify_center()
        .bg(black(0.25))
        .group_hover(MEDIA, move |s| s.bg(black(0.4)))
        .child(
            div()
                .debug_selector(|| "embed-play".to_string())
                .w(px(52.0))
                .h(px(38.0))
                .rounded(px(10.0))
                .bg(black(0.7))
                .group_hover(MEDIA, |s| s.bg(theme::primary()))
                .flex()
                .items_center()
                .justify_center()
                .child(
                    icon(Icon::PlayerPlayFilled, px(22.0), gpui::white())
                        .group_hover(MEDIA, |s| s.text_color(theme::on_primary())),
                ),
        )
}
