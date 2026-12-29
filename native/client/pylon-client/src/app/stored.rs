//! The files of the data folder that the model reads once and writes whole: drafts, bookmarks and
//! the tabs of each server. The call that is kept for a restart is written with them.

use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

use pylon_client_state::{FileWrite, StoredFiles};
use serde::{Serialize, de::DeserializeOwned};

use crate::call_file::ClientActiveCall;

const DRAFTS: &str = "drafts.json";
const BOOKMARKS: &str = "bookmarks.json";
const TAB_LAYOUTS: &str = "tab-layout.json";
const ACTIVITY_PLAYER: &str = "activity-player.json";

/// What the files hold. One that is missing or cannot be read is as if it were empty.
pub(crate) fn read_stored(data_dir: &Path) -> StoredFiles {
    StoredFiles {
        drafts: read_one(data_dir, DRAFTS),
        bookmarks: read_one(data_dir, BOOKMARKS),
        layouts: read_one(data_dir, TAB_LAYOUTS),
        activity_player: read_one(data_dir, ACTIVITY_PLAYER),
    }
}

fn read_one<T: DeserializeOwned + Default>(data_dir: &Path, name: &str) -> T {
    let path = data_dir.join(name);
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(err) => {
            if err.kind() != io::ErrorKind::NotFound {
                tracing::warn!(%err, name, "a stored file could not be read");
            }
            return T::default();
        }
    };
    serde_json::from_slice(&bytes).unwrap_or_else(|err| {
        // Its message could quote what somebody wrote.
        tracing::warn!(
            name,
            line = err.line(),
            column = err.column(),
            "a stored file is damaged: it is put aside and starts empty"
        );
        let _ = fs::rename(&path, data_dir.join(format!("{name}.corrupt")));
        T::default()
    })
}

/// Writes the files on a thread of its own, one at a time. Of the writes of one file that wait,
/// only the last is made.
pub(crate) struct FileWriter {
    shared: Arc<Shared>,
}

struct Shared {
    data_dir: PathBuf,
    queue: Mutex<Queue>,
    changed: Condvar,
}

enum Job {
    Stored(FileWrite),
    /// The call that is on, or that there is none.
    Call(PathBuf, Option<ClientActiveCall>),
}

impl Job {
    fn name(&self) -> &'static str {
        match self {
            Self::Stored(file) => file.name(),
            Self::Call(..) => "the call",
        }
    }
}

#[derive(Default)]
struct Queue {
    waiting: Vec<Job>,
    writing: bool,
    closed: bool,
}

impl Shared {
    fn queue(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl FileWriter {
    pub(crate) fn start(data_dir: &Path) -> Self {
        let shared = Arc::new(Shared {
            data_dir: data_dir.to_owned(),
            queue: Mutex::default(),
            changed: Condvar::new(),
        });
        let of_thread = Arc::clone(&shared);
        let started = std::thread::Builder::new()
            .name("pylon-files".into())
            .spawn(move || write_until_closed(&of_thread));
        if let Err(err) = started {
            tracing::error!(%err, "drafts, bookmarks, tabs and the call cannot be saved");
            shared.queue().closed = true;
        }
        Self { shared }
    }

    pub(crate) fn write(&self, file: FileWrite) {
        self.add(Job::Stored(file));
    }

    /// Writes the call that is on to `path`, or takes the file there away when there is none.
    pub(crate) fn keep_call(&self, path: &Path, call: Option<ClientActiveCall>) {
        self.add(Job::Call(path.to_owned(), call));
    }

    fn add(&self, job: Job) {
        let mut queue = self.shared.queue();
        if queue.closed {
            return;
        }
        queue.waiting.retain(|held| held.name() != job.name());
        queue.waiting.push(job);
        self.shared.changed.notify_all();
    }

    /// Waits until everything given so far is on the disk. `false` when that took longer.
    pub(crate) fn flush(&self, limit: Duration) -> bool {
        let deadline = Instant::now() + limit;
        let mut queue = self.shared.queue();
        while !queue.closed && (queue.writing || !queue.waiting.is_empty()) {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            queue = self
                .shared
                .changed
                .wait_timeout(queue, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        true
    }
}

/// The thread makes the writes that wait, and ends.
impl Drop for FileWriter {
    fn drop(&mut self) {
        self.shared.queue().closed = true;
        self.shared.changed.notify_all();
    }
}

fn write_until_closed(shared: &Shared) {
    let mut queue = shared.queue();
    loop {
        if !queue.waiting.is_empty() {
            let job = queue.waiting.remove(0);
            queue.writing = true;
            drop(queue);
            let done = match &job {
                Job::Stored(file) => write_one(&shared.data_dir, file),
                Job::Call(path, call) => write_call(path, call.as_ref()),
            };
            if let Err(err) = done {
                tracing::warn!(%err, name = job.name(), "a file could not be saved");
            }
            queue = shared.queue();
            queue.writing = false;
            shared.changed.notify_all();
        } else if queue.closed {
            return;
        } else {
            queue = shared
                .changed
                .wait(queue)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }
}

pub(super) fn write_call(path: &Path, call: Option<&ClientActiveCall>) -> io::Result<()> {
    match call {
        Some(call) => call.write_atomic(path),
        None => {
            ClientActiveCall::remove(path);
            Ok(())
        }
    }
}

fn write_one(data_dir: &Path, file: &FileWrite) -> io::Result<()> {
    match file {
        FileWrite::Drafts(drafts) => replace(data_dir, file.name(), drafts),
        FileWrite::Bookmarks(bookmarks) => replace(data_dir, file.name(), bookmarks),
        FileWrite::TabLayouts(layouts) => replace(data_dir, file.name(), layouts),
        FileWrite::ActivityPlayer(player) => replace(data_dir, file.name(), player),
    }
}

/// Puts the new file in the place of the old one in one step, so that whoever reads it, also after
/// a crash, finds one of the two whole.
fn replace(data_dir: &Path, name: &str, content: &impl Serialize) -> io::Result<()> {
    let bytes = serde_json::to_vec_pretty(content).map_err(io::Error::other)?;
    fs::create_dir_all(data_dir)?;
    let partial = data_dir.join(format!("{name}.tmp"));
    let written =
        write_private(&partial, &bytes).and_then(|()| fs::rename(&partial, data_dir.join(name)));
    if written.is_err() {
        let _ = fs::remove_file(&partial);
    }
    written
}

/// Drafts are nobody else's to read.
fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

#[cfg(test)]
mod tests {
    use pylon_client_state::chat::desk::{BookmarkFile, Draft, DraftFile};

    use super::*;
    use crate::app::testing::Folder;

    fn drafts(text: &str) -> FileWrite {
        let draft = Draft {
            text: text.into(),
            reply_to: None,
            saved_at_ms: 1,
        };
        FileWrite::Drafts(DraftFile(
            [("1@h".to_owned(), [("100".to_owned(), draft)].into())].into(),
        ))
    }

    #[test]
    fn of_many_writes_of_one_file_the_last_is_what_it_holds() {
        let folder = Folder::new("last-write");
        let writer = FileWriter::start(&folder.0);
        for n in 0..200 {
            writer.write(drafts(&format!("draft {n}")));
        }
        assert!(writer.flush(Duration::from_secs(5)));
        let FileWrite::Drafts(last) = drafts("draft 199") else {
            unreachable!()
        };
        assert_eq!(read_stored(&folder.0).drafts, last);
        assert_eq!(folder.names(), ["drafts.json"], "no partial file is left");
    }

    #[test]
    fn a_write_still_waiting_when_the_writer_goes_is_made() {
        let folder = Folder::new("dropped-writer");
        let writer = FileWriter::start(&folder.0);
        let shared = Arc::clone(&writer.shared);
        writer.write(drafts("kept"));
        drop(writer);
        let end = Instant::now() + Duration::from_secs(5);
        while Arc::strong_count(&shared) > 1 && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(!read_stored(&folder.0).drafts.0.is_empty());
    }

    #[test]
    fn a_file_that_cannot_be_written_leaves_the_old_one_and_no_partial_one() {
        let folder = Folder::new("refused-write");
        // A folder in the file's place: the rename onto it fails.
        fs::create_dir(folder.0.join(DRAFTS)).unwrap();
        let writer = FileWriter::start(&folder.0);
        writer.write(drafts("lost"));
        assert!(writer.flush(Duration::from_secs(5)));
        assert_eq!(folder.names(), ["drafts.json"]);
        assert!(folder.0.join(DRAFTS).is_dir());
    }

    #[test]
    fn a_damaged_file_starts_empty_and_is_put_aside_while_the_others_are_read() {
        let folder = Folder::new("damaged");
        fs::write(folder.0.join(DRAFTS), b"{\"1@h\": {").unwrap();
        fs::write(folder.0.join(TAB_LAYOUTS), b"not json").unwrap();
        let bookmarks = br#"{"bookmarks":[{"id":"a","nickname":"n","host":"h","username":"u"}]}"#;
        fs::write(folder.0.join(BOOKMARKS), bookmarks).unwrap();

        let stored = read_stored(&folder.0);

        assert_eq!(stored.drafts, DraftFile::default());
        assert!(stored.layouts.is_empty());
        assert_eq!(stored.bookmarks.bookmarks.len(), 1);
        assert_eq!(
            folder.names(),
            [
                "bookmarks.json",
                "drafts.json.corrupt",
                "tab-layout.json.corrupt"
            ]
        );
    }

    #[test]
    fn missing_files_are_empty_ones() {
        let folder = Folder::new("missing");
        let stored = read_stored(&folder.0);
        assert_eq!(stored.drafts, DraftFile::default());
        assert_eq!(stored.bookmarks, BookmarkFile::default());
        assert!(stored.layouts.is_empty());
        assert!(folder.names().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn only_the_user_can_read_what_was_written() {
        use std::os::unix::fs::PermissionsExt;
        let folder = Folder::new("private");
        let writer = FileWriter::start(&folder.0);
        writer.write(drafts("mine"));
        assert!(writer.flush(Duration::from_secs(5)));
        let mode = fs::metadata(folder.0.join(DRAFTS))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}
