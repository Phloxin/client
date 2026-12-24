//! The first lines of a text file that waits in a composer, for its dialog. Read off the interface's
//! thread, once for as long as the file waits.

use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::Read as _,
};

use gpui::{App, Context, EntityId};
use pylon_chat_api::{ChannelId, UploadSource};
use pylon_client_state::{chat::desk::TEXT_PREVIEW_BYTES, files::FileText};

use super::ClientApp;

/// What there is of a text that a view asked for.
#[derive(Clone, Debug)]
pub enum TextState {
    Ready(FileText),
    /// Being read. The view that asked is drawn anew when it is here.
    Loading,
    /// It could not be read, and why.
    #[allow(dead_code)] // The dialog says only that it could not.
    Failed(String),
}

enum Held {
    /// With who is to be drawn anew.
    Reading(HashSet<EntityId>),
    Read(Result<FileText, String>),
}

#[derive(Default)]
pub(super) struct WaitingTexts(HashMap<(ChannelId, u64), Held>);

impl ClientApp {
    /// The first 64 KB of a file that waits in a chat's composer, by its number there.
    pub fn waiting_text(
        &mut self,
        view: EntityId,
        channel: &ChannelId,
        file: u64,
        cx: &mut Context<Self>,
    ) -> TextState {
        let waiting = self.model.chat.pending_files(channel);
        let Some(found) = waiting.iter().find(|held| held.id == file) else {
            return TextState::Failed("the file is gone".into());
        };
        let key = (channel.clone(), file);
        match self.waiting_texts.0.get_mut(&key) {
            Some(Held::Read(Ok(text))) => return TextState::Ready(text.clone()),
            Some(Held::Read(Err(reason))) => return TextState::Failed(reason.clone()),
            Some(Held::Reading(views)) => {
                views.insert(view);
                return TextState::Loading;
            }
            None => {}
        }
        let source = found.source.clone();
        let reading = Held::Reading(HashSet::from([view]));
        self.waiting_texts.0.insert(key.clone(), reading);
        let read = cx
            .background_executor()
            .spawn(async move { start_of(&source) });
        cx.spawn(async move |this, cx| {
            let read = read.await;
            let _ = this.update(cx, |app, cx| {
                // Without its entry the file went meanwhile.
                let Some(held) = app.waiting_texts.0.get_mut(&key) else {
                    return;
                };
                if let Held::Reading(views) = std::mem::replace(held, Held::Read(read)) {
                    for view in views {
                        App::notify(cx, view);
                    }
                }
            });
        })
        .detach();
        TextState::Loading
    }

    /// Drops the texts of files that no longer wait in a composer.
    pub(super) fn follow_waiting_texts(&mut self) {
        let chat = &self.model.chat;
        self.waiting_texts.0.retain(|(channel, file), _| {
            let waiting = chat.pending_files(channel);
            waiting.iter().any(|held| held.id == *file)
        });
    }

    #[cfg(test)]
    pub(super) fn texts_held(&self) -> usize {
        self.waiting_texts.0.len()
    }
}

/// The start of a file as text. For another thread: the disk can be slow.
pub(crate) fn start_of(source: &UploadSource) -> Result<FileText, String> {
    let most = TEXT_PREVIEW_BYTES as usize;
    let mut bytes = Vec::new();
    let cut = match source {
        UploadSource::Bytes(held) => {
            bytes.extend_from_slice(&held[..held.len().min(most)]);
            held.len() > most
        }
        UploadSource::Path(path) => {
            let file = File::open(path).map_err(|err| err.to_string())?;
            // One more than is shown tells whether the file goes on.
            file.take(TEXT_PREVIEW_BYTES + 1)
                .read_to_end(&mut bytes)
                .map_err(|err| err.to_string())?;
            let cut = bytes.len() > most;
            bytes.truncate(most);
            cut
        }
    };
    Ok(FileText {
        text: as_text(&bytes, cut).into(),
        cut,
    })
}

/// Bytes as text. A character `cut` off at the end is left out rather than shown as a sign for a
/// broken one.
fn as_text(bytes: &[u8], cut: bool) -> String {
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    let mut text = String::with_capacity(bytes.len());
    let mut chunks = bytes.utf8_chunks().peekable();
    while let Some(chunk) = chunks.next() {
        text.push_str(chunk.valid());
        let at_end = chunks.peek().is_none();
        if !chunk.invalid().is_empty() && !(cut && at_end) {
            text.push(char::REPLACEMENT_CHARACTER);
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_character_cut_at_the_end_is_left_out_and_a_broken_one_shown() {
        let text = "a line\r\nané".as_bytes();
        let half = &text[..text.len() - 1];
        assert_eq!(as_text(half, true), "a line\r\nan");
        assert_eq!(as_text(half, false), "a line\r\nan\u{fffd}");
        assert_eq!(as_text(b"\xef\xbb\xbfone\n\n", false), "one\n\n");
        assert_eq!(as_text(b"", false), "");
    }

    #[test]
    fn a_long_file_is_read_to_its_first_64_kilobytes() {
        let most = TEXT_PREVIEW_BYTES as usize;
        for (length, cut) in [(most, false), (most + 1, true)] {
            let source = UploadSource::Bytes(vec![b'a'; length].into());
            let start = start_of(&source).unwrap();
            assert_eq!((start.text.len(), start.cut), (most, cut));
        }
    }
}
