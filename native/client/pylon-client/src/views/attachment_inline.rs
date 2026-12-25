// A file on a message, inside its row: a picture, or a card with the first lines of a text under it.
//
// Called by `message_row.rs` for each of a message's `attachments`, in order. What has to outlast the
// row (a text shown whole) is in `attachments/memory.rs`.
//
// Reads the `Attachment`, `m.chat.media.preview(id)`, `m.chat.downloads`; the picture comes from the
// program, which fetches it, decodes it and draws the feed anew.
//
// Sends `FileAction::FetchPreview` when a text file is first drawn, `OpenImage` or `Open` on a click,
// and opens `OpenMenu::File` on a right click. Saving goes through the program's save dialog.

#[path = "attachments/mod.rs"]
pub(crate) mod attachments;

use std::hash::{DefaultHasher, Hash, Hasher};

use gpui::{AnyElement, App, EntityId, SharedString, Window, prelude::*};
use pylon_chat_api::{Attachment, AttachmentKind, ChannelId, MessageId};
use pylon_client_state::{
    Action, FileAction, OpenMenu,
    files::{Fetched, FileText, INLINE_IMAGE_MAX_BYTES, OpenedFrom, VIEWER_IMAGE_MAX_BYTES},
};
use pylon_ui::widgets::viewers::{
    self, AttachmentBody, AttachmentEvent, AttachmentItem, AttachmentView, TextPreview,
};

use self::attachments::{calls, memory};
use crate::{
    app::PictureState,
    views::{connection::ViewApp, media, menus},
};

/// Draws `file` of `message` in `channel`'s feed. `view` is the feed that draws the row: it is
/// the one told when the file's picture or preview has arrived.
pub(crate) fn render(
    app: &ViewApp,
    view: EntityId,
    channel: &ChannelId,
    message: &MessageId,
    file: &Attachment,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    if media::file_player_available() {
        match file.kind {
            AttachmentKind::Audio => {
                return media::sound_card::render(app, channel, message, file, cx);
            }
            AttachmentKind::Video => {
                return media::film_card::render(app, channel, message, file, window, cx);
            }
            _ => {}
        }
    }
    let body = if file.kind == AttachmentKind::Image {
        picture(app, view, channel, file, window, cx)
    } else {
        None
    };
    let body = match body {
        Some(body) => body,
        None => card(app, channel, file, cx),
    };
    let item = AttachmentItem {
        name: file.filename.clone().into(),
        description: file
            .description
            .clone()
            .filter(|text| !text.trim().is_empty())
            .map(SharedString::from),
        size: Some(file.size),
        body,
    };
    let (app, channel, message, file) =
        (app.clone(), channel.clone(), message.clone(), file.clone());
    let id = SharedString::from(format!("attachment-{}", file.id));
    AttachmentView::new(id, item)
        .on_event(move |event, window, cx| {
            answer(&app, &channel, &message, &file, event, window, cx);
        })
        .into_any_element()
}

/// The picture, or nothing where a card stands for it: one too large to be fetched.
fn picture(
    app: &ViewApp,
    view: EntityId,
    channel: &ChannelId,
    file: &Attachment,
    window: &Window,
    cx: &mut App,
) -> Option<AttachmentBody> {
    let shown_in = attachments::feed_picture_room(window.scale_factor());
    let (size, picture) = match calls::picture(app, view, channel, file, shown_in, cx) {
        PictureState::Ready(shown) => (
            Some((shown.width, shown.height)),
            viewers::PictureState::Ready(shown.image),
        ),
        PictureState::Loading => (
            calls::picture_size(app, &file.url, cx),
            viewers::PictureState::Loading,
        ),
        PictureState::Failed(_) => (
            calls::picture_size(app, &file.url, cx),
            viewers::PictureState::Failed,
        ),
        PictureState::TooLarge => return None,
    };
    Some(AttachmentBody::Picture { size, picture })
}

fn card(app: &ViewApp, channel: &ChannelId, file: &Attachment, cx: &mut App) -> AttachmentBody {
    AttachmentBody::File {
        glyph: attachments::glyph_of(file),
        previews: opens(file),
        download: app.read_model(cx, |m| attachments::download_of(m, &file.url)),
        text: text_preview(app, channel, file, cx),
    }
}

/// Whether a click shows it: the viewers take no picture of any size.
fn opens(file: &Attachment) -> bool {
    match file.kind {
        AttachmentKind::Image => file.size <= VIEWER_IMAGE_MAX_BYTES,
        _ => attachments::has_viewer(file),
    }
}

fn text_preview(
    app: &ViewApp,
    channel: &ChannelId,
    file: &Attachment,
    cx: &mut App,
) -> TextPreview {
    if attachments::text_kind(file).is_none() {
        return TextPreview::None;
    }
    let fetched: Option<Fetched<FileText>> =
        app.read_model(cx, |m| m.chat.media.preview(&file.id).cloned());
    match fetched {
        None => {
            let fetch = Action::Files(FileAction::FetchPreview {
                channel: channel.clone(),
                file: file.clone(),
            });
            // The model is not changed in the middle of a render.
            let app = app.clone();
            cx.defer(move |cx| app.act(fetch, cx));
            TextPreview::Loading
        }
        Some(Fetched::Waiting) => TextPreview::Loading,
        Some(Fetched::Failed(_)) => TextPreview::Failed,
        Some(Fetched::Ready(text)) => TextPreview::Ready {
            text: memory::lines_of(&file.id, &text, cx),
            expanded: memory::is_opened(&file.id, cx),
        },
    }
}

fn answer(
    app: &ViewApp,
    channel: &ChannelId,
    message: &MessageId,
    file: &Attachment,
    event: &AttachmentEvent,
    window: &mut Window,
    cx: &mut App,
) {
    match *event {
        AttachmentEvent::Open if file.kind == AttachmentKind::Image => {
            if calls::picture_failed(app, &file.url, cx) {
                calls::retry_picture(app, channel, file, cx);
            }
            let open = FileAction::OpenImage {
                channel: channel.clone(),
                message: message.clone(),
                file: file.id.clone(),
            };
            app.act(Action::Files(open), cx);
        }
        AttachmentEvent::Open => {
            let open = FileAction::Open {
                channel: channel.clone(),
                file: file.clone(),
                from: OpenedFrom::Feed,
            };
            app.act(Action::Files(open), cx);
        }
        AttachmentEvent::Download => {
            let (url, name) = (file.url.clone(), file.filename.clone());
            calls::save_file(app, channel.clone(), url, name, cx);
        }
        AttachmentEvent::OpenWith => calls::open_with_system(app, channel.clone(), file, cx),
        AttachmentEvent::ExpandText(on) => {
            memory::set_opened(&file.id, on, cx);
            // The same chat may be in the other pane too.
            window.refresh();
        }
        AttachmentEvent::ContextMenu { position } => {
            let menu = OpenMenu::File {
                channel: channel.clone(),
                message: message.clone(),
                file: file.id.clone(),
            };
            menus::open(app, menu, position, cx);
        }
    }
}

/// A number that changes whenever the height `render` takes for `file` changes (a picture's size
/// becoming known, a text preview arriving or being opened), so that the feed can measure the
/// file's row again.
pub(crate) fn height_stamp(
    app: &ViewApp,
    _channel: &ChannelId,
    file: &Attachment,
    cx: &App,
) -> u64 {
    #[derive(Hash)]
    enum Takes {
        Card,
        Picture(Option<(u32, u32)>),
        /// The box says that there is none to be had.
        FailedPicture(Option<(u32, u32)>),
        TextToCome,
        Text {
            bytes: usize,
            opened: bool,
        },
        Film {
            active: bool,
            picture: Option<(u32, u32)>,
        },
    }

    let takes = if media::file_player_available() && file.kind == AttachmentKind::Video {
        let key = media::MediaKey::new(_channel.clone(), file.url.clone());
        let snap = media::try_player(cx).and_then(|p| p.read(cx).snapshot_for(&key));
        Takes::Film {
            active: snap.is_some(),
            picture: snap.and_then(|s| s.picture_size),
        }
    } else if file.kind == AttachmentKind::Image {
        if file.size > INLINE_IMAGE_MAX_BYTES {
            Takes::Card
        } else {
            let size = calls::picture_size(app, &file.url, cx);
            if calls::picture_failed(app, &file.url, cx) {
                Takes::FailedPicture(size)
            } else {
                Takes::Picture(size)
            }
        }
    } else if attachments::text_kind(file).is_some() {
        app.read_model(cx, |m| match m.chat.media.preview(&file.id) {
            None | Some(Fetched::Waiting) => Takes::TextToCome,
            Some(Fetched::Failed(_)) => Takes::Card,
            Some(Fetched::Ready(text)) => Takes::Text {
                bytes: text.text.len(),
                opened: memory::is_opened(&file.id, cx),
            },
        })
    } else {
        Takes::Card
    };
    let mut stamp = DefaultHasher::new();
    takes.hash(&mut stamp);
    stamp.finish()
}
