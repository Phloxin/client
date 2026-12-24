//! The picture viewer's set: every picture in the loaded chat, oldest first, and how a step moves
//! through it. Nothing is fetched beyond what the chat holds.

use pylon_chat_api::{Attachment, AttachmentKind, ClientId, Embed, EmbedMedia, Message, MessageId};

/// A neighbour up to this size, or of unknown size, is fetched ahead: a step should not wait, and
/// a huge file should not load unasked.
pub const PRELOAD_MAX_BYTES: u64 = 8 * 1024 * 1024;

/// A link preview's pictures, as far as the viewer needs them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GalleryEmbed {
    pub url: Option<String>,
    pub image: Option<String>,
    pub thumbnail: Option<String>,
    pub video: Option<String>,
    pub title: Option<String>,
}

/// What a message offers the viewer.
#[derive(Debug, Clone, Copy)]
pub struct GalleryMessage<'a> {
    pub id: &'a MessageId,
    pub author: &'a ClientId,
    pub timestamp_ms: u64,
    pub attachments: &'a [Attachment],
    pub embeds: &'a [GalleryEmbed],
}

/// A message without its link previews: [`feed_gallery`] is with them.
impl<'a> From<&'a Message> for GalleryMessage<'a> {
    fn from(message: &'a Message) -> Self {
        Self {
            id: &message.id,
            author: &message.author_id,
            timestamp_ms: message.timestamp_ms,
            attachments: &message.attachments,
            embeds: &[],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GalleryItem {
    /// Stays the same however the feed around it changes.
    pub key: String,
    pub message_id: MessageId,
    pub author_id: ClientId,
    /// The author's name, when the caller fills it in.
    pub author: Option<String>,
    pub ts: u64,
    pub url: String,
    pub name: String,
    pub size: Option<u64>,
}

/// The pictures in the order of the feed and, inside a message, on screen: the attached pictures
/// that no link preview shows, then the pictures of the previews that `embed_opens`.
pub fn gallery_items<'a>(
    feed: impl IntoIterator<Item = GalleryMessage<'a>>,
    embed_opens: impl Fn(&GalleryEmbed) -> bool,
) -> Vec<GalleryItem> {
    let mut items = Vec::new();
    for message in feed {
        let item = |key: String, url: &str, name: &str, size: Option<u64>| GalleryItem {
            key,
            message_id: message.id.clone(),
            author_id: message.author.clone(),
            author: None,
            ts: message.timestamp_ms,
            url: url.to_owned(),
            name: name.to_owned(),
            size,
        };
        // A file a preview shows is drawn as the preview, not on its own.
        let shown_by_embed = |url: &str| {
            message.embeds.iter().any(|embed| {
                [&embed.image, &embed.thumbnail, &embed.video]
                    .iter()
                    .any(|media| media.as_deref() == Some(url))
            })
        };
        for file in message.attachments {
            if file.kind == AttachmentKind::Image && !shown_by_embed(&file.url) {
                items.push(item(
                    format!("{}:{}", message.id, file.id),
                    &file.url,
                    &file.filename,
                    Some(file.size),
                ));
            }
        }
        for (index, embed) in message.embeds.iter().enumerate() {
            let Some(media) = embed.image.as_ref().or(embed.thumbnail.as_ref()) else {
                continue;
            };
            if embed_opens(embed) {
                let name = embed.title.as_deref().filter(|t| !t.is_empty());
                items.push(item(
                    format!("{}:e{index}", message.id),
                    media,
                    name.unwrap_or("image"),
                    None,
                ));
            }
        }
    }
    items
}

impl From<&Embed> for GalleryEmbed {
    fn from(embed: &Embed) -> Self {
        let url = |media: &Option<EmbedMedia>| media.as_ref().map(|media| media.url.clone());
        Self {
            url: embed.url.clone(),
            image: url(&embed.image),
            thumbnail: url(&embed.thumbnail),
            video: url(&embed.video),
            title: embed.title.clone(),
        }
    }
}

/// The pictures of a chat's messages, those of their link previews too: all but a video's.
pub fn feed_gallery(feed: &[Message]) -> Vec<GalleryItem> {
    let opens = |embed: &GalleryEmbed| {
        crate::embeds::opens_in_viewer(embed.url.as_deref(), embed.video.as_deref())
    };
    let pictures = |message: &Message| {
        let embeds: Vec<GalleryEmbed> = message.embeds.iter().map(GalleryEmbed::from).collect();
        let message = GalleryMessage {
            embeds: &embeds,
            ..GalleryMessage::from(message)
        };
        gallery_items([message], opens)
    };
    feed.iter().flat_map(pictures).collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Older,
    Newer,
    First,
    Last,
}

/// The key a step lands on, or `None` when there is nothing to do. No wrap around: the order is
/// time. When `key` has left the set, the step counts from `last_index`, the place it was last
/// seen: newer lands on the item now there, older on the one before.
pub fn gallery_step<'a>(
    items: &'a [GalleryItem],
    key: &str,
    last_index: usize,
    step: Step,
) -> Option<&'a str> {
    let last = items.len().checked_sub(1)?;
    let at = items.iter().position(|item| item.key == key);
    let next = match (step, at) {
        (Step::First, _) => 0,
        (Step::Last, _) => last,
        (Step::Older, Some(at)) => at.checked_sub(1)?,
        (Step::Newer, Some(at)) => at + 1,
        (Step::Older, None) => last_index.saturating_sub(1).min(last),
        (Step::Newer, None) => last_index.min(last),
    };
    (Some(next) != at)
        .then(|| items.get(next))
        .flatten()
        .map(|item| item.key.as_str())
}

/// The picture on show: its key, and where it was in the set when last seen there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GalleryCursor {
    pub key: String,
    pub index: usize,
}

impl GalleryCursor {
    pub fn open(items: &[GalleryItem], key: &str) -> Self {
        let mut cursor = Self {
            key: key.to_owned(),
            index: 0,
        };
        cursor.seen(items);
        cursor
    }

    /// Notes where the picture is in a set that changed. One that left keeps its last place.
    pub fn seen(&mut self, items: &[GalleryItem]) {
        if let Some(at) = items.iter().position(|item| item.key == self.key) {
            self.index = at;
        }
    }

    /// False when there was nothing to step to.
    pub fn step(&mut self, items: &[GalleryItem], step: Step) -> bool {
        let Some(key) = gallery_step(items, &self.key, self.index, step) else {
            return false;
        };
        self.key = key.to_owned();
        self.seen(items);
        true
    }
}

pub fn should_preload(size: Option<u64>) -> bool {
    size.is_none_or(|size| size <= PRELOAD_MAX_BYTES)
}

/// Whether two sets show the same pictures the same way, so that a rebuilt list that changed
/// nothing can be dropped in favour of the one the viewer has.
pub fn same_items(a: Option<&[GalleryItem]>, b: Option<&[GalleryItem]>) -> bool {
    a == b
}
