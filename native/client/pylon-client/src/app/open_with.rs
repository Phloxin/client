//! Handing a film or a sound to the system: it is fetched into a folder that only this run uses and
//! then opened by whatever program the system has for its type.

use std::{
    collections::HashMap,
    fs, io,
    path::{Path, PathBuf},
};

use gpui::Context;
use pylon_chat_api::{Attachment, ChannelId, FileId};
use pylon_client_state::{Action, DeskAction, FileAction};

use super::ClientApp;

/// The longest name, without its extension, that a file gets.
const NAME_MAX_CHARS: usize = 80;

/// What was fetched for the system's programs, and what is on its way.
#[derive(Default)]
pub(super) struct Openings {
    /// Made for the first file. `None`: nothing is opened.
    folder: Option<PathBuf>,
    /// By the number of its download.
    coming: Vec<(u64, FileId, PathBuf)>,
    /// A file is fetched once: the program that has it open may not let it be written again.
    fetched: HashMap<FileId, PathBuf>,
}

impl Openings {
    /// Keeps the files in this folder, which nothing else may use: what a run that crashed left in
    /// it goes now.
    pub(super) fn in_folder(folder: PathBuf) -> Self {
        // Another program is given the path, and has a working folder of its own.
        let folder = std::path::absolute(&folder).unwrap_or(folder);
        let mut openings = Self::default();
        openings.folder = Some(folder);
        openings.empty();
        openings
    }

    /// Takes the folder away with all that is in it. On Windows a file stays while a program has
    /// it open; the next start takes it.
    pub(super) fn empty(&self) {
        let Some(folder) = &self.folder else { return };
        // Where there is a link in its place, what it leads to is not ours.
        if !fs::symlink_metadata(folder).is_ok_and(|held| held.is_dir()) {
            return;
        }
        let Ok(entries) = fs::read_dir(folder) else {
            return;
        };
        // One by one, so that a file that has to stay does not keep the others.
        for entry in entries.flatten() {
            let path = entry.path();
            let removed = if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                fs::remove_dir_all(&path)
            } else {
                fs::remove_file(&path)
            };
            if let Err(err) = removed {
                tracing::info!(%err, "a file opened with another program is still there");
            }
        }
        let _ = fs::remove_dir(folder);
    }

    /// A folder for the file alone, so that no two of one name meet.
    fn place_for(&self, file: &FileId, name: &str) -> io::Result<PathBuf> {
        let folder = self.folder.as_ref().ok_or(io::ErrorKind::Unsupported)?;
        // An id is digits; anything else must not lead out of the folder.
        let id: String = file.as_str().chars().filter(char::is_ascii_digit).collect();
        let folder = folder.join(format!("file-{id}"));
        make_private(&folder)?;
        Ok(folder.join(name))
    }

    #[cfg(test)]
    pub(super) fn coming(&self) -> Vec<PathBuf> {
        self.coming.iter().map(|(.., path)| path.clone()).collect()
    }
}

/// A window that is closed takes the program with it before the quit is told.
impl Drop for Openings {
    fn drop(&mut self) {
        self.empty();
    }
}

/// Makes a folder, and those above it, that only this user can look into.
fn make_private(folder: &Path) -> io::Result<()> {
    #[allow(unused_mut)] // Windows gives a user's own folders to that user alone.
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.recursive(true).create(folder)
}

impl ClientApp {
    /// Fetches a file and has the system open it. One of a type that is not known here is offered
    /// to be saved instead.
    pub fn open_with_system(
        &mut self,
        channel: ChannelId,
        file: &Attachment,
        cx: &mut Context<Self>,
    ) {
        let Some(name) = safe_name(file) else {
            self.save_file(channel, file.url.clone(), file.filename.clone(), cx);
            return;
        };
        let openings = &self.openings;
        if let Some(path) = openings.fetched.get(&file.id).filter(|path| path.exists()) {
            let path = path.clone();
            self.hand_to_system(&path, cx);
            return;
        }
        if openings.coming.iter().any(|(_, held, _)| held == &file.id) {
            return;
        }
        let dest = match openings.place_for(&file.id, &name) {
            Ok(dest) => dest,
            Err(err) => {
                let said = format!("Couldn't open {}: {err}", file.filename);
                self.act(Action::Desk(DeskAction::Say(said)), cx);
                return;
            }
        };
        let newest = |app: &Self| app.model.chat.downloads.keys().last().copied();
        let before = newest(self);
        let download = FileAction::Download {
            channel,
            url: file.url.clone(),
            filename: file.filename.clone(),
            dest: dest.clone(),
        };
        self.act(Action::Files(download), cx);
        // The numbers only go up. Without a session nothing was asked for.
        if let Some(download) = newest(self).filter(|_| newest(self) > before) {
            let coming = (download, file.id.clone(), dest);
            self.openings.coming.push(coming);
        }
    }

    /// Opens what has arrived. A download that failed leaves no file, and the model says why.
    pub(super) fn open_what_arrived(&mut self, cx: &mut Context<Self>) {
        if self.openings.coming.is_empty() {
            return;
        }
        let under_way = &self.model.chat.downloads;
        let (coming, ended): (Vec<_>, Vec<_>) = std::mem::take(&mut self.openings.coming)
            .into_iter()
            .partition(|(download, ..)| under_way.contains_key(download));
        self.openings.coming = coming;
        for (_, file, path) in ended {
            if path.exists() {
                self.hand_to_system(&path, cx);
                self.openings.fetched.insert(file, path);
            }
        }
    }
}

/// Text somebody chose, as part of a file's name: no sign in it means anything to a system.
pub(super) fn as_file_name(text: &str) -> String {
    let plain: String = text
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || " -_()".contains(c) {
                c
            } else {
                '_'
            }
        })
        .take(NAME_MAX_CHARS)
        .collect();
    plain.trim().to_owned()
}

/// A name whose extension says what the server found in the file. The uploader chose the file's own
/// name, and a system runs a file by its extension: a sound called `song.bat` would be a program.
/// `None` for a type that has no extension here.
fn safe_name(file: &Attachment) -> Option<String> {
    let kind = file.content_type.split(';').next().unwrap_or_default();
    let extension = match kind.trim().to_ascii_lowercase().as_str() {
        "video/mp4" | "video/x-m4v" => "mp4",
        "video/webm" => "webm",
        "video/x-matroska" => "mkv",
        "video/quicktime" => "mov",
        "video/x-msvideo" | "video/avi" => "avi",
        "video/mpeg" => "mpg",
        "video/ogg" => "ogv",
        "audio/mpeg" | "audio/mp3" => "mp3",
        "audio/ogg" | "audio/opus" => "ogg",
        "audio/wav" | "audio/x-wav" | "audio/wave" | "audio/vnd.wave" => "wav",
        "audio/flac" | "audio/x-flac" => "flac",
        "audio/mp4" | "audio/m4a" | "audio/x-m4a" => "m4a",
        "audio/aac" => "aac",
        "audio/webm" => "weba",
        "audio/aiff" | "audio/x-aiff" => "aiff",
        _ => return None,
    };
    let (base, _) = pylon_client_state::chat::desk::split_file_name(&file.filename);
    // Never a name that begins like an option, or one that Windows keeps for a device.
    Some(format!("pylon {}.{extension}", as_file_name(base)))
}

#[cfg(test)]
mod tests {
    use pylon_chat_api::AttachmentKind;

    use super::*;

    #[test]
    fn the_systems_program_is_chosen_by_what_the_server_found_and_not_by_the_name() {
        let name = |filename: &str, content_type: &str| {
            safe_name(&Attachment {
                id: 7.into(),
                filename: filename.into(),
                content_type: content_type.into(),
                size: 2048,
                url: "/files/7".into(),
                share_url: None,
                description: None,
                public: false,
                kind: AttachmentKind::File,
            })
        };
        assert_eq!(
            name("song.bat", "audio/mpeg").as_deref(),
            Some("pylon song.mp3")
        );
        assert_eq!(
            name("../../.config/a;b.desktop", "video/webm").as_deref(),
            Some("pylon _______config_a_b.webm")
        );
        assert_eq!(
            name("demo.MP4", "video/mp4; codecs=avc1").as_deref(),
            Some("pylon demo.mp4")
        );
        assert_eq!(name("song.bat", "audio/x-unheard-of"), None);
        let long = name(&"n".repeat(400), "audio/flac").unwrap();
        assert!(long.len() < 100, "{}", long.len());
    }
}
