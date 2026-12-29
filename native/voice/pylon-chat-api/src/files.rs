use std::{fmt, io, path::PathBuf, sync::Arc};

use serde::{Deserialize, Serialize};

use crate::{Attachment, ClientId, MessageId};

/// Where a file to upload is read from.
#[derive(Clone, PartialEq, Eq)]
pub enum UploadSource {
    /// Read while it is sent, not before.
    Path(PathBuf),
    /// A pasted picture, or pasted text too long for a message.
    Bytes(Arc<[u8]>),
}

/// The bytes themselves are left out: they can be megabytes, and somebody's picture.
impl fmt::Debug for UploadSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            UploadSource::Path(path) => f.debug_tuple("Path").field(path).finish(),
            UploadSource::Bytes(bytes) => write!(f, "Bytes({} bytes)", bytes.len()),
        }
    }
}

/// A file that goes up with a message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingUpload {
    /// Where its bytes come from.
    pub source: UploadSource,
    /// The name others see, which need not be the source's.
    pub filename: String,
    /// What we take it for. The server looks at the bytes and believes this only for text.
    pub content_type: String,
    /// In bytes.
    pub size: u64,
    /// The alt text. Blank: none.
    pub description: String,
    /// Whether anybody with the link can open it, from the start.
    pub public: bool,
}

/// One row of a channel's list of files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelFileEntry {
    /// The file itself.
    pub file: Attachment,
    /// The message it is on.
    pub message_id: MessageId,
    /// Who sent it. They may change or delete it.
    pub uploader_id: ClientId,
    /// In Unix milliseconds of the server's clock.
    pub uploaded_at_ms: u64,
}

/// Which files of a channel to list: the `type` of `GET /channels/{id}/files`, spelled as the
/// server does.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum FileFilter {
    /// Every file. The server has no word for it: `type` is left out, and this does not serialize.
    #[default]
    #[serde(skip)]
    All,
    /// `image/*`.
    #[serde(rename = "image")]
    Images,
    /// `video/*`.
    #[serde(rename = "video")]
    Videos,
    /// `audio/*`.
    #[serde(rename = "audio")]
    Audio,
    /// Text, by its content type.
    #[serde(rename = "text")]
    Text,
    /// None of the other four.
    #[serde(rename = "other")]
    Other,
}

/// A file of the server read in parts, as something that plays it asks for them.
///
/// The calls block until the part is here, so they belong on a thread of their own, never on the
/// interface's or the core's. Every one gives an error after `close` or once the session ended.
pub trait FileParts: Send + Sync {
    /// Fills `buf` from `at` bytes on, and says how much of it was filled: less than all only at
    /// the end of the file, where it is 0, or where a later part could not be had.
    fn read_at(&self, at: u64, buf: &mut [u8]) -> io::Result<usize>;

    /// How long the file is.
    fn len(&self) -> io::Result<u64>;

    /// Whether the file has no bytes.
    fn is_empty(&self) -> io::Result<bool> {
        Ok(self.len()? == 0)
    }

    /// Ends the reading. A call that waits comes back with an error.
    fn close(&self);
}
