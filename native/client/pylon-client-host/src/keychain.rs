// The saved servers and their passwords. A file in the data folder lists the servers without any
// secret; each password is an entry of its own in the system's keyring. The keyring calls are
// GPUI's (`App::{write,read,delete}_credentials`), made on the main thread by whoever holds the
// application, with what `Passwords` gives before and takes after each. Where there is no keyring
// a password lives in this process only and is asked for again at the next start: it is never
// written to a file.

use std::{
    collections::HashMap,
    fmt,
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use serde::{Deserialize, Serialize};

pub const BOOKMARKS_FILE: &str = "bookmarks.json";
/// The most a Windows credential holds (`CRED_MAX_CREDENTIAL_BLOB_SIZE`). A longer password is
/// not offered to the keyring on any system.
pub const PASSWORD_MAX_BYTES: usize = 2560;

/// The name of a server's password in the keyring.
pub fn credential_key(bookmark_id: &str) -> String {
    format!("pylon-client:bookmark:{bookmark_id}")
}

/// A saved server.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bookmark {
    /// Unique, and the same for as long as the bookmark exists: the password is filed under it.
    pub id: String,
    pub nickname: String,
    pub host: String,
    pub username: String,
}

#[derive(Serialize, Deserialize)]
struct Saved {
    bookmarks: Vec<Bookmark>,
}

/// The saved servers in the order the user gave them. A copy can be saved on another thread: of
/// copies of one store that are saved at once, the one changed last is what the file ends with.
#[derive(Clone, Debug)]
pub struct BookmarkStore {
    path: PathBuf,
    bookmarks: Vec<Bookmark>,
    change: u64,
    file: Arc<FileState>,
}

#[derive(Debug, Default)]
struct FileState {
    changes: AtomicU64,
    /// The change the file holds.
    written: Mutex<u64>,
}

impl BookmarkStore {
    /// Reads the file. One that cannot be understood is put aside as `bookmarks.json.corrupt`, and
    /// the list is empty then, as it is without a file. An error is a file that is there and
    /// cannot be read: saving over it would lose it.
    pub fn load(data_dir: &Path) -> io::Result<Self> {
        let path = data_dir.join(BOOKMARKS_FILE);
        let bookmarks = match fs::read(&path) {
            Ok(bytes) => match serde_json::from_slice::<Saved>(&bytes) {
                Ok(saved) => saved.bookmarks,
                Err(err) => {
                    tracing::warn!(%err, "the saved servers cannot be read and are put aside");
                    fs::rename(&path, beside(&path, "corrupt"))?;
                    Vec::new()
                }
            },
            Err(err) if err.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(err) => return Err(err),
        };
        Ok(Self {
            path,
            bookmarks,
            change: 0,
            file: Arc::default(),
        })
    }

    pub fn bookmarks(&self) -> &[Bookmark] {
        &self.bookmarks
    }

    pub fn get(&self, id: &str) -> Option<&Bookmark> {
        self.bookmarks.iter().find(|bookmark| bookmark.id == id)
    }

    /// Changes the bookmark with this id where it stands, or adds it at the end.
    pub fn put(&mut self, bookmark: Bookmark) {
        match self.bookmarks.iter_mut().find(|b| b.id == bookmark.id) {
            Some(old) => *old = bookmark,
            None => self.bookmarks.push(bookmark),
        }
        self.changed();
    }

    pub fn remove(&mut self, id: &str) -> Option<Bookmark> {
        let at = self.bookmarks.iter().position(|b| b.id == id)?;
        let removed = self.bookmarks.remove(at);
        self.changed();
        Some(removed)
    }

    fn changed(&mut self) {
        self.change = self.file.changes.fetch_add(1, Ordering::Relaxed) + 1;
    }

    /// Writes the file whole or not at all. Blocks on the disk.
    pub fn save(&self) -> io::Result<()> {
        let mut written = self.file.written.lock().unwrap();
        if *written > self.change {
            return Ok(());
        }
        let bytes = serde_json::to_vec_pretty(&Saved {
            bookmarks: self.bookmarks.clone(),
        })?;
        if let Some(folder) = self.path.parent() {
            fs::create_dir_all(folder)?;
        }
        let new = beside(&self.path, "new");
        let mut file = create(&new)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&new, &self.path)?;
        *written = self.change;
        Ok(())
    }
}

fn beside(path: &Path, ending: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".");
    name.push(ending);
    name.into()
}

/// An empty file that on Unix only its owner can read: it says who the user is on which server.
fn create(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}

/// A password. It does not show in `Debug`.
#[derive(Clone, PartialEq, Eq)]
pub struct Password(String);

impl Password {
    pub fn new(text: impl Into<String>) -> Self {
        Self(text.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Password {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

/// What to give to `App::write_credentials`; its outcome goes to `Passwords::written`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CredentialWrite {
    pub key: String,
    pub username: String,
    pub password: Password,
    bookmark: String,
    turn: u64,
}

/// Where a password is after it was saved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kept {
    Keyring,
    /// In this process only: the user is asked for it at the next start.
    ThisRun,
}

/// Where a password is to be had.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PasswordSource {
    Known(Password),
    /// Give this key to `App::read_credentials`, and its outcome to `Passwords::read`.
    AskKeyring(String),
}

/// The passwords that the keyring has not taken, and what to do about it.
#[derive(Debug, Default)]
pub struct Passwords {
    here: HashMap<String, (u64, Password)>,
    turn: u64,
    told: bool,
}

impl Passwords {
    /// Keeps the password and gives what to write to the keyring, or None for one that is too long
    /// for it, which then stays `Kept::ThisRun`.
    pub fn save(&mut self, bookmark: &Bookmark, password: Password) -> Option<CredentialWrite> {
        self.turn += 1;
        self.here
            .insert(bookmark.id.clone(), (self.turn, password.clone()));
        if password.0.len() > PASSWORD_MAX_BYTES {
            tracing::warn!("a password is too long for the keyring and is kept for this run");
            return None;
        }
        Some(CredentialWrite {
            key: credential_key(&bookmark.id),
            username: bookmark.username.clone(),
            password,
            bookmark: bookmark.id.clone(),
            turn: self.turn,
        })
    }

    /// The keyring's answer to a write. Once it has the password there is no copy here.
    pub fn written<E: fmt::Display>(
        &mut self,
        write: &CredentialWrite,
        outcome: Result<(), E>,
    ) -> Kept {
        match outcome {
            Ok(()) => {
                // Not one that was saved since: its own write is still under way.
                if self
                    .here
                    .get(&write.bookmark)
                    .is_some_and(|(turn, _)| *turn == write.turn)
                {
                    self.here.remove(&write.bookmark);
                }
                Kept::Keyring
            }
            Err(err) => {
                self.no_keyring(&err);
                Kept::ThisRun
            }
        }
    }

    pub fn find(&self, bookmark_id: &str) -> PasswordSource {
        match self.here.get(bookmark_id) {
            Some((_, password)) => PasswordSource::Known(password.clone()),
            None => PasswordSource::AskKeyring(credential_key(bookmark_id)),
        }
    }

    /// The keyring's answer to a read: the password, or None when the user has to be asked.
    pub fn read<E: fmt::Display>(
        &mut self,
        outcome: Result<Option<(String, Vec<u8>)>, E>,
    ) -> Option<Password> {
        match outcome {
            Ok(found) => String::from_utf8(found?.1).ok().map(Password),
            Err(err) => {
                self.no_keyring(&err);
                None
            }
        }
    }

    /// Forgets the password of a bookmark that was deleted and gives the key for
    /// `App::delete_credentials`. When that fails there is no entry, or no keyring.
    pub fn forget(&mut self, bookmark_id: &str) -> String {
        self.here.remove(bookmark_id);
        credential_key(bookmark_id)
    }

    fn no_keyring(&mut self, err: &dyn fmt::Display) {
        if !self.told {
            self.told = true;
            tracing::warn!(%err, "the keyring is not there: passwords are kept for this run only");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let folder =
                std::env::temp_dir().join(format!("pylon-bookmarks-{}-{name}", std::process::id()));
            let _ = fs::remove_dir_all(&folder);
            Self(folder)
        }

        fn file(&self) -> PathBuf {
            self.0.join(BOOKMARKS_FILE)
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn bookmark(id: &str, nickname: &str) -> Bookmark {
        Bookmark {
            id: id.into(),
            nickname: nickname.into(),
            host: "chat.example.com:3000".into(),
            username: "ada".into(),
        }
    }

    const NO_KEYRING: Result<(), &str> = Err("no secret service");

    #[test]
    fn bookmarks_come_back_in_their_order_after_changes() {
        let folder = Folder::new("round-trip");
        let mut store = BookmarkStore::load(&folder.0).unwrap();
        assert!(store.bookmarks().is_empty());
        for (id, name) in [("a", "one"), ("b", "two"), ("c", "three ü")] {
            store.put(bookmark(id, name));
        }
        store.put(bookmark("a", "renamed"));
        assert_eq!(store.remove("b"), Some(bookmark("b", "two")));
        assert_eq!(store.remove("b"), None);
        store.save().unwrap();

        let again = BookmarkStore::load(&folder.0).unwrap();
        assert_eq!(
            again.bookmarks(),
            [bookmark("a", "renamed"), bookmark("c", "three ü")]
        );
        assert_eq!(again.get("c"), Some(&bookmark("c", "three ü")));
        let names: Vec<_> = fs::read_dir(&folder.0)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(names, [BOOKMARKS_FILE]);
    }

    #[test]
    fn a_corrupt_file_gives_an_empty_list_and_is_put_aside() {
        for (n, corrupt) in ["", "{\"bookmarks\":[{\"id\":", "[]", "\0\0\0"]
            .iter()
            .enumerate()
        {
            let folder = Folder::new(&format!("corrupt-{n}"));
            fs::create_dir_all(&folder.0).unwrap();
            fs::write(folder.file(), corrupt).unwrap();
            let mut store = BookmarkStore::load(&folder.0).unwrap();
            assert!(store.bookmarks().is_empty());
            store.put(bookmark("a", "one"));
            store.save().unwrap();
            assert_eq!(BookmarkStore::load(&folder.0).unwrap().bookmarks().len(), 1);
            let aside = fs::read_to_string(folder.0.join("bookmarks.json.corrupt")).unwrap();
            assert_eq!(aside, *corrupt);
        }
    }

    #[test]
    fn a_save_that_fails_leaves_the_file_as_it_was() {
        let folder = Folder::new("whole");
        let mut store = BookmarkStore::load(&folder.0).unwrap();
        store.put(bookmark("a", "one"));
        store.save().unwrap();
        // A folder in the place of the file it writes first.
        fs::create_dir(folder.0.join("bookmarks.json.new")).unwrap();
        store.put(bookmark("b", "two"));
        assert!(store.save().is_err());
        assert_eq!(BookmarkStore::load(&folder.0).unwrap().bookmarks().len(), 1);
    }

    #[test]
    fn an_older_copy_saved_late_does_not_undo_a_newer_one() {
        let folder = Folder::new("late");
        let mut store = BookmarkStore::load(&folder.0).unwrap();
        store.put(bookmark("a", "one"));
        let older = store.clone();
        store.put(bookmark("b", "two"));
        store.save().unwrap();
        older.save().unwrap();
        assert_eq!(BookmarkStore::load(&folder.0).unwrap().bookmarks().len(), 2);
    }

    #[cfg(unix)]
    #[test]
    fn only_the_owner_can_read_the_file() {
        use std::os::unix::fs::PermissionsExt;
        let folder = Folder::new("mode");
        BookmarkStore::load(&folder.0).unwrap().save().unwrap();
        let mode = fs::metadata(folder.file()).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn without_a_keyring_the_password_is_known_for_this_run_and_in_no_file() {
        let folder = Folder::new("no-keyring");
        let mut store = BookmarkStore::load(&folder.0).unwrap();
        let ada = bookmark("a", "one");
        store.put(ada.clone());
        let mut passwords = Passwords::default();
        let secret = Password::new("correct horse battery");
        let write = passwords.save(&ada, secret.clone()).unwrap();
        assert_eq!(passwords.written(&write, NO_KEYRING), Kept::ThisRun);
        assert_eq!(passwords.find("a"), PasswordSource::Known(secret));
        store.save().unwrap();
        for entry in fs::read_dir(&folder.0).unwrap() {
            let bytes = fs::read(entry.unwrap().path()).unwrap();
            let secret = b"correct horse battery";
            assert!(!bytes.windows(secret.len()).any(|part| part == secret));
        }

        // The next start knows nothing, the keyring still does not answer, so the user is asked.
        let mut passwords = Passwords::default();
        assert_eq!(
            passwords.find("a"),
            PasswordSource::AskKeyring("pylon-client:bookmark:a".into())
        );
        assert_eq!(passwords.read(Err("no secret service")), None);
    }

    #[test]
    fn a_password_the_keyring_took_is_read_from_there() {
        let mut passwords = Passwords::default();
        let write = passwords
            .save(&bookmark("a", "one"), Password::new("secret"))
            .unwrap();
        assert_eq!(write.key, "pylon-client:bookmark:a");
        assert_eq!(write.username, "ada");
        assert_eq!(write.password.expose(), "secret");
        // Until the keyring has answered it is known here.
        assert_eq!(
            passwords.find("a"),
            PasswordSource::Known(Password::new("secret"))
        );
        assert_eq!(passwords.written(&write, Ok::<_, &str>(())), Kept::Keyring);
        assert_eq!(passwords.find("a"), PasswordSource::AskKeyring(write.key));
        let found = Some(("ada".to_owned(), b"secret".to_vec()));
        assert_eq!(
            passwords.read(Ok::<_, &str>(found)),
            Some(Password::new("secret"))
        );
        assert_eq!(passwords.read(Ok::<_, &str>(None)), None);
    }

    #[test]
    fn the_answer_to_an_older_write_does_not_lose_a_newer_password() {
        let mut passwords = Passwords::default();
        let ada = bookmark("a", "one");
        let older = passwords.save(&ada, Password::new("old")).unwrap();
        let newer = passwords.save(&ada, Password::new("new")).unwrap();
        passwords.written(&older, Ok::<_, &str>(()));
        assert_eq!(passwords.written(&newer, NO_KEYRING), Kept::ThisRun);
        assert_eq!(
            passwords.find("a"),
            PasswordSource::Known(Password::new("new"))
        );
    }

    #[test]
    fn a_password_longer_than_2560_bytes_is_not_offered_to_the_keyring() {
        let mut passwords = Passwords::default();
        let ada = bookmark("a", "one");
        assert!(
            passwords
                .save(&ada, Password::new("x".repeat(2560)))
                .is_some()
        );
        // 1281 letters of two bytes each.
        let long = Password::new("ü".repeat(1281));
        assert_eq!(passwords.save(&ada, long.clone()), None);
        assert_eq!(passwords.find("a"), PasswordSource::Known(long));
    }

    #[test]
    fn a_deleted_bookmarks_password_is_forgotten() {
        let mut passwords = Passwords::default();
        let ada = bookmark("a", "one");
        let write = passwords.save(&ada, Password::new("secret")).unwrap();
        passwords.written(&write, NO_KEYRING);
        assert_eq!(passwords.forget("a"), "pylon-client:bookmark:a");
        assert!(matches!(passwords.find("a"), PasswordSource::AskKeyring(_)));
    }

    #[test]
    fn a_password_does_not_show_in_debug_output() {
        let mut passwords = Passwords::default();
        let write = passwords.save(&bookmark("a", "one"), Password::new("hunter2"));
        assert!(!format!("{write:?} {passwords:?}").contains("hunter2"));
    }
}
