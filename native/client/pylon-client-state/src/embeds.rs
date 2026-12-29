//! Link previews: what each shows, and which of a message's files one of them shows already.

use pylon_chat_api::{Attachment, Embed, EmbedMedia, Message};

/// A link preview as it is drawn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmbedRow {
    /// Its place among the message's previews, which names it in `FileAction::OpenEmbed`.
    pub index: usize,
    pub title: Option<String>,
    pub description: Option<String>,
    /// Where the title leads, and a video on YouTube.
    pub url: Option<String>,
    pub what: EmbedKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EmbedKind {
    /// Opens in the picture viewer.
    Picture(EmbedMedia),
    Film {
        film: EmbedMedia,
        /// The page's own picture, before the film is played.
        poster: Option<EmbedMedia>,
    },
    /// A picture under a play badge. A click opens the preview's `url` in the browser.
    YouTube { id: String, picture: EmbedMedia },
    /// Title and description alone.
    Text,
}

/// The id of a video by the address of its page.
pub fn youtube_id(url: &str) -> Option<String> {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (host, rest) = rest.split_at(end);
    // A name before the host is no part of it, and neither is a port after it.
    let host = host.rsplit('@').next().unwrap_or_default();
    let host = host.split(':').next().unwrap_or_default().to_lowercase();
    let rest = rest.split('#').next().unwrap_or_default();
    let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
    let mut parts = path.split('/').skip(1);
    let id = if host == "youtu.be" || host == "www.youtu.be" {
        parts.next()
    } else if host == "youtube.com" || host.ends_with(".youtube.com") {
        match parts.next() {
            Some("watch") => query.split('&').find_map(|part| part.strip_prefix("v=")),
            Some("embed" | "shorts") => parts.next(),
            _ => None,
        }
    } else {
        None
    };
    // It becomes part of the address of a picture.
    let plain = |id: &&str| {
        let ok = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-');
        !id.is_empty() && id.bytes().all(ok)
    };
    id.filter(plain).map(str::to_owned)
}

/// Whether an address is a film itself and not the page of a player.
fn is_film(url: &str) -> bool {
    let path = url.split(['?', '#']).next().unwrap_or_default();
    let path = path.to_lowercase();
    [".mp4", ".webm", ".mov", ".m4v"]
        .iter()
        .any(|end| path.ends_with(end))
}

fn picture(embed: &Embed) -> Option<&EmbedMedia> {
    embed.image.as_ref().or(embed.thumbnail.as_ref())
}

fn kind(embed: &Embed) -> EmbedKind {
    if let Some(id) = embed.url.as_deref().and_then(youtube_id) {
        let picture = picture(embed).cloned().unwrap_or_else(|| EmbedMedia {
            url: format!("https://i.ytimg.com/vi/{id}/hqdefault.jpg"),
            width: None,
            height: None,
        });
        return EmbedKind::YouTube { id, picture };
    }
    if let Some(film) = embed.video.as_ref().filter(|video| is_film(&video.url)) {
        return EmbedKind::Film {
            film: film.clone(),
            poster: picture(embed).cloned(),
        };
    }
    match picture(embed) {
        Some(picture) => EmbedKind::Picture(picture.clone()),
        None => EmbedKind::Text,
    }
}

pub(crate) fn embed_rows(message: &Message) -> Vec<EmbedRow> {
    let some = |text: &Option<String>| text.clone().filter(|text| !text.is_empty());
    let rows = message.embeds.iter().enumerate();
    rows.map(|(index, embed)| EmbedRow {
        index,
        title: some(&embed.title),
        description: some(&embed.description),
        url: embed.url.clone(),
        what: kind(embed),
    })
    .collect()
}

/// Whether a preview's picture opens in the viewer: not a video's.
pub(crate) fn opens_in_viewer(url: Option<&str>, video: Option<&str>) -> bool {
    url.and_then(youtube_id).is_none() && !video.is_some_and(is_film)
}

/// The files of a message to draw beside its text: one that a preview shows is drawn there.
pub fn shown_attachments(message: &Message) -> impl Iterator<Item = &Attachment> {
    message.attachments.iter().filter(|file| {
        !message.embeds.iter().any(|embed| {
            [&embed.image, &embed.thumbnail, &embed.video]
                .into_iter()
                .flatten()
                .any(|media| media.url == file.url)
        })
    })
}
