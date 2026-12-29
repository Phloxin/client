//! The saved servers as the sign-in screen lists them. There is no password here: the system's
//! keyring holds it under the bookmark's id, and the program writes the file.

use pylon_chat_api::Bookmark;
use serde::de::{Deserializer, IgnoredAny};
use serde::{Deserialize, Serialize};

/// Said when a field of the form is blank.
pub const BOOKMARK_REQUIRED: &str = "Server nickname, address, and username are required.";

/// What the add and edit dialog gives, as typed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BookmarkForm {
    pub nickname: String,
    pub host: String,
    pub username: String,
}

impl BookmarkForm {
    fn bookmark(&self, id: &str) -> Result<Bookmark, &'static str> {
        let [nickname, host, username] =
            [&self.nickname, &self.host, &self.username].map(|field| field.trim().to_owned());
        if nickname.is_empty() || host.is_empty() || username.is_empty() {
            return Err(BOOKMARK_REQUIRED);
        }
        Ok(Bookmark {
            id: id.to_owned(),
            nickname,
            host,
            username,
        })
    }
}

/// A value, or whatever else was written in its place.
#[derive(Deserialize)]
#[serde(untagged)]
enum Lenient {
    Read(Bookmark),
    Other(IgnoredAny),
}

/// The bookmarks file. Reading drops by itself an entry that cannot be used; bytes that cannot be
/// read at all are an error, which the reader answers with an empty list.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct BookmarkFile {
    pub bookmarks: Vec<Bookmark>,
}

impl<'de> Deserialize<'de> for BookmarkFile {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Raw {
            bookmarks: Vec<Lenient>,
            /// Makes only an object read as the file, never an array.
            #[serde(flatten)]
            _others: std::collections::BTreeMap<String, IgnoredAny>,
        }
        let raw = Raw::deserialize(deserializer)?;
        Ok(Self {
            bookmarks: raw
                .bookmarks
                .into_iter()
                .filter_map(|entry| match entry {
                    Lenient::Read(bookmark) => Some(bookmark),
                    Lenient::Other(_) => None,
                })
                .collect(),
        })
    }
}

/// The list in the user's order, and which of them we are connected to.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Bookmarks {
    list: Vec<Bookmark>,
    connected: Option<String>,
}

impl Bookmarks {
    pub fn new(list: Vec<Bookmark>) -> Self {
        Self {
            list,
            connected: None,
        }
    }

    pub fn list(&self) -> &[Bookmark] {
        &self.list
    }

    pub fn get(&self, id: &str) -> Option<&Bookmark> {
        self.list.iter().find(|bookmark| bookmark.id == id)
    }

    pub fn file(&self) -> BookmarkFile {
        BookmarkFile {
            bookmarks: self.list.clone(),
        }
    }

    /// Adds one at the end. `id` is new and the caller's.
    pub fn add(&mut self, id: &str, form: &BookmarkForm) -> Result<(), &'static str> {
        self.list.push(form.bookmark(id)?);
        Ok(())
    }

    /// Changes one where it stands, without connecting.
    pub fn edit(&mut self, id: &str, form: &BookmarkForm) -> Result<(), &'static str> {
        let changed = form.bookmark(id)?;
        if let Some(bookmark) = self.list.iter_mut().find(|b| b.id == id) {
            *bookmark = changed;
        }
        Ok(())
    }

    /// Removes one at once. The caller takes its password out of the keyring.
    pub fn delete(&mut self, id: &str) -> Option<Bookmark> {
        let at = self.list.iter().position(|b| b.id == id)?;
        if self.connected.as_deref() == Some(id) {
            self.connected = None;
        }
        Some(self.list.remove(at))
    }

    pub fn set_connected(&mut self, id: Option<&str>) {
        self.connected = id.filter(|&id| self.get(id).is_some()).map(str::to_owned);
    }

    pub fn connected(&self) -> Option<&Bookmark> {
        self.get(self.connected.as_deref()?)
    }
}
