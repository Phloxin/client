// Asynchronous settings store: keeps `NativeSettings` in memory and performs atomic disk writes
// (`save_atomic` with `sync_all`) on a dedicated `settings-writer` background thread, debounced
// 500 ms after the last change and flushed on explicit `flush()` or drop.
//
// File integrity rules:
// - An unreadable or corrupt file is renamed to `<name>.bad-<unix_secs>` and reported once via
//   `Notice::SettingsReset`, then defaults are used and subsequent changes write a fresh file.
// - A file whose `version > SETTINGS_VERSION` is left completely untouched on disk (never renamed
//   and never overwritten); the session runs on defaults in memory and reports once via
//   `Notice::SettingsNotSaved`.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, mpsc},
    thread::JoinHandle,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use pylon_call_api::{NativeSettings, Notice, SETTINGS_VERSION};
use tracing::warn;

use crate::settings::{SettingsError, SettingsFile};

/// Delay after the last setting change before the writer thread commits `settings.json` to disk.
pub const WRITE_DEBOUNCE: Duration = Duration::from_millis(500);

/// Callback invoked from the writer thread if a background save fails.
pub type WriteErrorSink = Arc<dyn Fn(String) + Send + Sync>;

enum WriterMsg {
    Dirty(Box<NativeSettings>),
    Flush(mpsc::Sender<()>),
    Stop,
}

struct WriterHandle {
    tx: Option<mpsc::Sender<WriterMsg>>,
    thread: Option<JoinHandle<()>>,
}

struct StoreInner {
    settings: Mutex<NativeSettings>,
    writer: Mutex<Option<WriterHandle>>,
    read_only: bool,
}

impl Drop for StoreInner {
    fn drop(&mut self) {
        let handle = self.writer.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(mut handle) = handle {
            if let Some(tx) = handle.tx.take() {
                let _ = tx.send(WriterMsg::Stop);
            }
            if let Some(thread) = handle.thread.take() {
                let _ = thread.join();
            }
        }
    }
}

/// Shared, non-blocking handle to `NativeSettings` backed by a debounced background writer thread.
#[derive(Clone)]
pub struct SettingsStore {
    inner: Arc<StoreInner>,
}

impl SettingsStore {
    /// Opens `path` (if any), returning the store and any one-time startup notice.
    ///
    /// Never writes to disk synchronously during open or subsequent `set`/`update` calls.
    pub fn open(
        path: Option<PathBuf>,
        on_write_error: Option<WriteErrorSink>,
    ) -> (Self, Option<Notice>) {
        Self::open_with_debounce(path, WRITE_DEBOUNCE, on_write_error)
    }

    pub(crate) fn open_with_debounce(
        path: Option<PathBuf>,
        debounce: Duration,
        on_write_error: Option<WriteErrorSink>,
    ) -> (Self, Option<Notice>) {
        let Some(path) = path else {
            return (Self::in_memory(NativeSettings::default()), None);
        };
        match NativeSettings::load(&path) {
            Ok(settings) => {
                let writer = spawn_writer(path, debounce, on_write_error);
                (
                    Self {
                        inner: Arc::new(StoreInner {
                            settings: Mutex::new(settings),
                            writer: Mutex::new(writer),
                            read_only: false,
                        }),
                    },
                    None,
                )
            }
            Err(SettingsError::UnsupportedVersion(v)) if v > SETTINGS_VERSION => {
                // Leave the newer-version file completely untouched on disk and run on defaults in
                // memory for this session.
                warn!(
                    path = %path.display(),
                    version = v,
                    supported = SETTINGS_VERSION,
                    "settings.json has a newer version; running on defaults without touching file"
                );
                let notice = Notice::SettingsNotSaved(format!(
                    "settings.json is from a newer version ({v}); running on defaults without modifying the file"
                ));
                (Self::in_memory(NativeSettings::default()), Some(notice))
            }
            Err(err) => {
                warn!(
                    path = %path.display(),
                    %err,
                    "settings.json could not be read; preserving backup and resetting to defaults"
                );
                match rename_corrupt_file(&path) {
                    Ok(kept_as) => {
                        let writer = spawn_writer(path, debounce, on_write_error);
                        let notice = Notice::SettingsReset { kept_as };
                        (
                            Self {
                                inner: Arc::new(StoreInner {
                                    settings: Mutex::new(NativeSettings::default()),
                                    writer: Mutex::new(writer),
                                    read_only: false,
                                }),
                            },
                            Some(notice),
                        )
                    }
                    Err(rename_err) => {
                        warn!(
                            path = %path.display(),
                            %rename_err,
                            "could not rename unreadable settings.json; running read-only on defaults"
                        );
                        let notice = Notice::SettingsNotSaved(format!(
                            "could not read or back up settings.json: {err}"
                        ));
                        (Self::in_memory(NativeSettings::default()), Some(notice))
                    }
                }
            }
        }
    }

    /// Creates an in-memory store that never writes to disk.
    pub fn in_memory(mut settings: NativeSettings) -> Self {
        settings.clamp();
        Self {
            inner: Arc::new(StoreInner {
                settings: Mutex::new(settings),
                writer: Mutex::new(None),
                read_only: true,
            }),
        }
    }

    /// Returns a cloned snapshot of the current in-memory settings.
    pub fn snapshot(&self) -> NativeSettings {
        self.inner
            .settings
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Replaces the in-memory settings (after clamping) and schedules a debounced disk write.
    pub fn set(&self, mut next: NativeSettings) -> NativeSettings {
        next.clamp();
        {
            let mut guard = self
                .inner
                .settings
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            *guard = next.clone();
        }
        self.enqueue(next.clone());
        next
    }

    /// Mutates the in-memory settings in place, clamps, and schedules a debounced disk write.
    pub fn update(&self, f: impl FnOnce(&mut NativeSettings)) -> NativeSettings {
        let next = {
            let mut guard = self
                .inner
                .settings
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            f(&mut guard);
            guard.clamp();
            guard.clone()
        };
        self.enqueue(next.clone());
        next
    }

    /// Whether disk writes are disabled (in-memory only or protecting a newer-version file).
    pub fn is_read_only(&self) -> bool {
        self.inner.read_only
    }

    /// Flushes any pending debounced write on the writer thread and waits for it to finish.
    pub fn flush(&self) {
        let tx = {
            let guard = self.inner.writer.lock().unwrap_or_else(|e| e.into_inner());
            guard.as_ref().and_then(|h| h.tx.clone())
        };
        let Some(tx) = tx else {
            return;
        };
        let (ack_tx, ack_rx) = mpsc::channel();
        if tx.send(WriterMsg::Flush(ack_tx)).is_ok() {
            let _ = ack_rx.recv();
        }
    }

    fn enqueue(&self, next: NativeSettings) {
        if self.inner.read_only {
            return;
        }
        let guard = self.inner.writer.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(tx) = guard.as_ref().and_then(|h| h.tx.as_ref()) {
            let _ = tx.send(WriterMsg::Dirty(Box::new(next)));
        }
    }
}

fn spawn_writer(
    path: PathBuf,
    debounce: Duration,
    on_write_error: Option<WriteErrorSink>,
) -> Option<WriterHandle> {
    let (tx, rx) = mpsc::channel();
    let thread = std::thread::Builder::new()
        .name("settings-writer".into())
        .spawn(move || run_writer(path, debounce, rx, on_write_error))
        .ok()?;
    Some(WriterHandle {
        tx: Some(tx),
        thread: Some(thread),
    })
}

fn run_writer(
    path: PathBuf,
    debounce: Duration,
    rx: mpsc::Receiver<WriterMsg>,
    on_write_error: Option<WriteErrorSink>,
) {
    let mut pending: Option<NativeSettings> = None;
    let mut deadline: Option<Instant> = None;

    let write_now = |settings: NativeSettings| {
        if let Err(err) = settings.save_atomic(&path) {
            warn!(path = %path.display(), %err, "failed to save settings.json");
            if let Some(sink) = &on_write_error {
                sink(err.to_string());
            }
        }
    };

    loop {
        let msg = match deadline {
            Some(at) => match rx.recv_timeout(at.saturating_duration_since(Instant::now())) {
                Ok(msg) => Some(msg),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if let Some(settings) = pending.take() {
                        write_now(settings);
                    }
                    deadline = None;
                    continue;
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => None,
            },
            None => rx.recv().ok(),
        };
        match msg {
            Some(WriterMsg::Dirty(next)) => {
                pending = Some(*next);
                deadline = Some(Instant::now() + debounce);
            }
            Some(WriterMsg::Flush(ack)) => {
                if let Some(settings) = pending.take() {
                    write_now(settings);
                }
                deadline = None;
                let _ = ack.send(());
            }
            Some(WriterMsg::Stop) | None => {
                if let Some(settings) = pending.take() {
                    write_now(settings);
                }
                return;
            }
        }
    }
}

/// Renames `path` to `<filename>.bad-<unix_secs>` in the same directory and returns the new file
/// name.
fn rename_corrupt_file(path: &Path) -> std::io::Result<String> {
    let unix_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let base_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("settings.json");
    let mut candidate_name = format!("{base_name}.bad-{unix_secs}");
    let mut candidate = path.with_file_name(&candidate_name);
    let mut suffix = 1u32;
    while candidate.exists() {
        candidate_name = format!("{base_name}.bad-{unix_secs}-{suffix}");
        candidate = path.with_file_name(&candidate_name);
        suffix += 1;
    }
    fs::rename(path, &candidate)?;
    Ok(candidate_name)
}

#[cfg(test)]
mod tests {
    use pylon_call_api::{Cue, NotificationRow, SoundState};

    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "pylon-settings-store-{}-{}-{name}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn rapid_updates_are_coalesced_and_written_after_debounce_interval() {
        let dir = temp_dir("debounce");
        let path = dir.join("settings.json");
        let (store, notice) =
            SettingsStore::open_with_debounce(Some(path.clone()), Duration::from_millis(200), None);
        assert!(notice.is_none());

        for step in 1..=10 {
            store.update(|s| s.audio.master_volume = 0.1 * step as f32);
            std::thread::sleep(Duration::from_millis(15));
        }
        // Still within debounce window after the last update: no disk write yet.
        assert!(!path.exists(), "write must wait for debounce interval");

        std::thread::sleep(Duration::from_millis(300));
        let loaded = NativeSettings::load(&path).unwrap();
        assert!((loaded.audio.master_volume - 1.0).abs() < 1e-4);
        drop(store);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn drop_flushes_pending_write_before_returning() {
        let dir = temp_dir("drop-flush");
        let path = dir.join("settings.json");
        {
            let (store, notice) =
                SettingsStore::open_with_debounce(Some(path.clone()), WRITE_DEBOUNCE, None);
            assert!(notice.is_none());
            store.update(|s| s.interface.sidebar_width = 333.0);
            assert!(!path.exists());
        }
        let loaded = NativeSettings::load(&path).unwrap();
        assert!((loaded.interface.sidebar_width - 333.0).abs() < 1e-3);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_file_is_renamed_and_reset_notice_is_returned() {
        let dir = temp_dir("corrupt");
        let path = dir.join("settings.json");
        fs::write(&path, "{ invalid json").unwrap();

        let (store, notice) = SettingsStore::open(Some(path.clone()), None);
        let Some(Notice::SettingsReset { kept_as }) = notice else {
            panic!("expected SettingsReset notice, got {notice:?}");
        };
        assert!(kept_as.starts_with("settings.json.bad-"), "{kept_as}");
        let backup = dir.join(&kept_as);
        assert_eq!(fs::read_to_string(&backup).unwrap(), "{ invalid json");
        assert!(!store.is_read_only());

        store.update(|s| s.sounds.volume = 0.8);
        store.flush();
        let loaded = NativeSettings::load(&path).unwrap();
        assert!((loaded.sounds.volume - 0.8).abs() < 1e-4);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_old_switch_for_every_sound_turns_the_rows_off_once_and_is_gone_from_the_next_write() {
        let joined = NotificationRow::Sound(Cue::SomeoneJoined);
        let poked = NotificationRow::Sound(Cue::Poked);
        let dir = temp_dir("sound-switch");
        let path = dir.join("settings.json");
        fs::write(
            &path,
            r#"{ "version": 1, "sounds": { "on": false, "volume": 0.25 } }"#,
        )
        .unwrap();

        let (store, notice) = SettingsStore::open(Some(path.clone()), None);
        assert!(notice.is_none());
        let read = store.snapshot();
        assert_eq!(read.notifications.sound_state(joined), SoundState::Off);
        assert_eq!(read.notifications.sound_state(poked), SoundState::Off);
        assert_eq!(read.sounds.volume, 0.25);
        store.update(|s| {
            s.notifications.sounds.insert(joined, SoundState::On);
        });
        drop(store);
        let written: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(written["sounds"], serde_json::json!({ "volume": 0.25 }));

        let (store, _) = SettingsStore::open(Some(path.clone()), None);
        let read = store.snapshot();
        assert_eq!(read.notifications.sound_state(joined), SoundState::On);
        assert_eq!(read.notifications.sound_state(poked), SoundState::Off);
        drop(store);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn newer_version_file_is_never_renamed_or_overwritten() {
        let dir = temp_dir("newer");
        let path = dir.join("settings.json");
        let original = r#"{ "version": 42, "audio": { "input_device": "future-mic" } }"#;
        fs::write(&path, original).unwrap();

        let (store, notice) = SettingsStore::open(Some(path.clone()), None);
        assert!(matches!(notice, Some(Notice::SettingsNotSaved(_))));
        assert!(store.is_read_only());

        // In-memory mutations update snapshot but never touch disk.
        store.update(|s| s.audio.master_volume = 0.25);
        assert!((store.snapshot().audio.master_volume - 0.25).abs() < 1e-4);
        store.flush();
        drop(store);

        assert_eq!(fs::read_to_string(&path).unwrap(), original);
        let entries: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec!["settings.json"]);
        let _ = fs::remove_dir_all(&dir);
    }
}
