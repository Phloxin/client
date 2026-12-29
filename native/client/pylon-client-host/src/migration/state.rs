//! Crash-safe state machine persisted to `<data_dir>/migration.json`.
//!
//! Writes use a sibling temporary file with `0o600` permissions on Unix, `sync_all`, and atomic
//! rename so a crash at any step leaves either the previous state or the complete next state.

use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::crash::wall_now_ms;

/// File name of the migration state record inside the native data directory.
pub const MIGRATION_FILE: &str = "migration.json";

/// Current schema version of `migration.json`.
pub const MIGRATION_SCHEMA_VERSION: u32 = 1;

/// Progression of the one-time Electron-to-native migration.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum MigrationPhase {
    /// Migration did not run (existing native profile or no Electron profile found).
    Skipped,
    /// Migration began writing native files; a restart finding this state retries the file import.
    Started,
    /// Native files (`settings.json`, `bookmarks.json`) were written; the listed bookmark IDs still
    /// need their passwords saved to the OS keyring.
    FilesDone {
        #[serde(default)]
        pending_ids: Vec<String>,
    },
    /// Files and all storable keyring passwords have been migrated.
    Done,
}

/// Persistent state stored in `<data_dir>/migration.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrationState {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(flatten)]
    pub phase: MigrationPhase,
    /// Set when Electron had a non-default audio input/output device selected; dismissed once shown.
    #[serde(default)]
    pub device_reset_notice: bool,
    /// Set when Electron's `servers.json` could not be decrypted; dismissed once shown.
    #[serde(default)]
    pub servers_decrypt_failed_notice: bool,
    /// Electron `userData` directory that migration read from, used for retrying pending keyring
    /// writes and for offering cleanup in General Settings once `Done`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_dir: Option<PathBuf>,
    #[serde(default)]
    pub updated_at_ms: u64,
}

fn default_version() -> u32 {
    MIGRATION_SCHEMA_VERSION
}

/// Result of loading `<data_dir>/migration.json`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoadOutcome {
    /// `migration.json` does not exist yet.
    Missing,
    /// `migration.json` was loaded and normalized.
    Loaded(MigrationState),
    /// `migration.json` existed but was corrupt; it was moved aside to `migration.json.corrupt`.
    Corrupt,
}

impl MigrationState {
    pub fn skipped() -> Self {
        Self {
            version: MIGRATION_SCHEMA_VERSION,
            phase: MigrationPhase::Skipped,
            device_reset_notice: false,
            servers_decrypt_failed_notice: false,
            source_dir: None,
            updated_at_ms: wall_now_ms(),
        }
    }

    pub fn started(source_dir: PathBuf) -> Self {
        Self {
            version: MIGRATION_SCHEMA_VERSION,
            phase: MigrationPhase::Started,
            device_reset_notice: false,
            servers_decrypt_failed_notice: false,
            source_dir: Some(source_dir),
            updated_at_ms: wall_now_ms(),
        }
    }

    /// Transitions to `FilesDone`, or directly to `Done` when `pending_ids` has no non-empty IDs.
    pub fn files_done(
        source_dir: PathBuf,
        pending_ids: Vec<String>,
        device_reset_notice: bool,
        servers_decrypt_failed_notice: bool,
    ) -> Self {
        let pending_ids = normalize_pending_ids(pending_ids);
        let phase = if pending_ids.is_empty() {
            MigrationPhase::Done
        } else {
            MigrationPhase::FilesDone { pending_ids }
        };
        Self {
            version: MIGRATION_SCHEMA_VERSION,
            phase,
            device_reset_notice,
            servers_decrypt_failed_notice,
            source_dir: Some(source_dir),
            updated_at_ms: wall_now_ms(),
        }
    }

    pub fn done(source_dir: Option<PathBuf>) -> Self {
        Self {
            version: MIGRATION_SCHEMA_VERSION,
            phase: MigrationPhase::Done,
            device_reset_notice: false,
            servers_decrypt_failed_notice: false,
            source_dir,
            updated_at_ms: wall_now_ms(),
        }
    }

    /// Loads `<data_dir>/migration.json`. Corrupt JSON is renamed aside to `migration.json.corrupt`
    /// and reported as [`LoadOutcome::Corrupt`] without failing or panicking.
    pub fn load(data_dir: &Path) -> io::Result<LoadOutcome> {
        let path = data_dir.join(MIGRATION_FILE);
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(LoadOutcome::Missing),
            Err(err) => return Err(err),
        };
        match serde_json::from_slice::<MigrationState>(&bytes) {
            Ok(mut state) => {
                if state.version != MIGRATION_SCHEMA_VERSION {
                    tracing::warn!(
                        version = state.version,
                        "unsupported migration.json schema version; putting file aside"
                    );
                    put_corrupt_aside(&path);
                    return Ok(LoadOutcome::Corrupt);
                }
                state.normalize();
                Ok(LoadOutcome::Loaded(state))
            }
            Err(err) => {
                tracing::warn!(%err, "migration.json cannot be parsed and is put aside");
                put_corrupt_aside(&path);
                Ok(LoadOutcome::Corrupt)
            }
        }
    }

    /// Atomically writes `<data_dir>/migration.json` via temp file + `sync_all` + rename, with
    /// `0o600` permissions on Unix.
    pub fn save(&self, data_dir: &Path) -> io::Result<()> {
        let mut normalized = self.clone();
        normalized.normalize();
        write_json_atomic(data_dir, MIGRATION_FILE, &normalized)
    }

    pub fn pending_ids(&self) -> &[String] {
        match &self.phase {
            MigrationPhase::FilesDone { pending_ids } => pending_ids,
            _ => &[],
        }
    }

    pub fn is_done(&self) -> bool {
        matches!(self.phase, MigrationPhase::Done)
    }

    pub fn is_skipped(&self) -> bool {
        matches!(self.phase, MigrationPhase::Skipped)
    }

    pub fn needs_file_import(&self) -> bool {
        matches!(self.phase, MigrationPhase::Started)
    }

    pub fn has_pending_passwords(&self) -> bool {
        !self.pending_ids().is_empty()
    }

    /// Removes `bookmark_id` from `FilesDone::pending_ids` (e.g. after saving to the keyring,
    /// overwriting the password, or deleting the server). Transitions `FilesDone` -> `Done` when
    /// the last pending ID is removed. Returns `true` if the state changed.
    pub fn remove_pending_id(&mut self, bookmark_id: &str) -> bool {
        let MigrationPhase::FilesDone { pending_ids } = &mut self.phase else {
            return false;
        };
        let before = pending_ids.len();
        pending_ids.retain(|id| id != bookmark_id);
        if pending_ids.len() == before {
            return false;
        }
        if pending_ids.is_empty() {
            self.phase = MigrationPhase::Done;
        }
        self.updated_at_ms = wall_now_ms();
        true
    }

    /// Clears `device_reset_notice` and returns `true` if it was set.
    pub fn dismiss_device_reset_notice(&mut self) -> bool {
        if !self.device_reset_notice {
            return false;
        }
        self.device_reset_notice = false;
        self.updated_at_ms = wall_now_ms();
        true
    }

    /// Clears `servers_decrypt_failed_notice` and returns `true` if it was set.
    pub fn dismiss_servers_decrypt_failed_notice(&mut self) -> bool {
        if !self.servers_decrypt_failed_notice {
            return false;
        }
        self.servers_decrypt_failed_notice = false;
        self.updated_at_ms = wall_now_ms();
        true
    }

    /// Returns `true` when General Settings should offer the "Delete old Pylon 0.1 data" button:
    /// migration reached `Done` and the recorded Electron profile directory still exists.
    pub fn can_offer_cleanup(&self) -> bool {
        self.is_done() && self.source_dir.as_ref().is_some_and(|dir| dir.is_dir())
    }

    fn normalize(&mut self) {
        if let MigrationPhase::FilesDone { pending_ids } = &mut self.phase {
            let cleaned = normalize_pending_ids(std::mem::take(pending_ids));
            if cleaned.is_empty() {
                self.phase = MigrationPhase::Done;
            } else {
                *pending_ids = cleaned;
            }
        }
    }
}

fn normalize_pending_ids(ids: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::with_capacity(ids.len());
    let mut out = Vec::with_capacity(ids.len());
    for id in ids {
        if !id.is_empty() && seen.insert(id.clone()) {
            out.push(id);
        }
    }
    out
}

fn put_corrupt_aside(path: &Path) {
    let corrupt = beside(path, "corrupt");
    if let Err(err) = fs::rename(path, &corrupt) {
        tracing::warn!(%err, "failed to move corrupt migration.json aside");
    }
}

fn beside(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".");
    name.push(suffix);
    name.into()
}

/// Atomically writes `value` as pretty JSON to `<data_dir>/<name>` via a sibling `.new` file
/// with `0o600` permissions on Unix, `sync_all`, and rename.
pub(super) fn write_json_atomic<T: Serialize>(
    data_dir: &Path,
    name: &str,
    value: &T,
) -> io::Result<()> {
    let bytes = serde_json::to_vec_pretty(value)?;
    fs::create_dir_all(data_dir)?;

    let path = data_dir.join(name);
    let tmp = beside(&path, "new");
    let write_result = (|| -> io::Result<()> {
        let mut file = create_private(&tmp)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, &path)?;
        Ok(())
    })();
    if write_result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    write_result
}

fn create_private(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let file = options.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    Ok(file)
}
