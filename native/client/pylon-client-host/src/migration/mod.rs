//! One-time read-only migration of credentials and preferences from Electron (`0.1.x`) to native.
//!
//! All Electron files are opened read-only and never modified or removed automatically.

use std::{
    ffi::OsString,
    fs, io,
    path::{Component, Path, PathBuf},
};

use serde::Serialize;

use crate::keychain::{BOOKMARKS_FILE, Bookmark};

pub mod leveldb;
pub mod prefs;
pub mod servers;
pub mod state;

pub use prefs::{
    ACTIVITY_PLAYER_FILE, ActivityPlayerPrefs, LoadedPrefs, PrefsPlatform,
    map_electron_notification_row, read_prefs, read_prefs_for_platform, translate_electron_keybind,
    translate_prefs,
};
pub use servers::{
    LOCAL_STATE_FILE, LoadedServers, MigratedPassword, MigratedServer, SERVERS_FILE, ServersError,
    read_servers,
};
pub use state::{
    LoadOutcome, MIGRATION_FILE, MIGRATION_SCHEMA_VERSION, MigrationPhase, MigrationState,
};

/// Electron `app-settings.json` file name inside its `userData` directory.
pub const ELECTRON_APP_SETTINGS_FILE: &str = "app-settings.json";
/// Native `settings.json` file name inside the native data directory.
pub const NATIVE_SETTINGS_FILE: &str = "settings.json";
/// Origin under which the installed Electron app stores preferences in Chromium `localStorage`.
pub const ELECTRON_LOCAL_STORAGE_ORIGIN: &str = "file://";

/// Returns `<electron_dir>/Local Storage/leveldb`.
pub fn electron_leveldb_dir(electron_dir: &Path) -> PathBuf {
    electron_dir.join("Local Storage").join("leveldb")
}

/// Returns `true` if `electron_dir` looks like an Electron Pylon profile containing at least one
/// migratable source (`servers.json`, `app-settings.json`, or `Local Storage/leveldb`).
pub fn has_electron_data(electron_dir: &Path) -> bool {
    if !electron_dir.is_dir() {
        return false;
    }
    electron_dir.join(SERVERS_FILE).is_file()
        || electron_dir.join(ELECTRON_APP_SETTINGS_FILE).is_file()
        || electron_leveldb_dir(electron_dir).is_dir()
}

/// Returns `true` if `data_dir` already has native profile files (`bookmarks.json` or
/// `settings.json`).
pub fn has_existing_native_profile(data_dir: &Path) -> bool {
    data_dir.join(BOOKMARKS_FILE).exists() || data_dir.join(NATIVE_SETTINGS_FILE).exists()
}

/// Default candidate locations for Electron's `userData` directory on the current platform.
pub fn default_electron_user_data_candidates() -> Vec<PathBuf> {
    #[cfg(target_os = "linux")]
    {
        linux_electron_candidates(
            std::env::var_os("XDG_CONFIG_HOME"),
            std::env::var_os("HOME"),
        )
    }
    #[cfg(target_os = "windows")]
    {
        windows_electron_candidates(std::env::var_os("APPDATA"))
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        Vec::new()
    }
}

/// Resolves Linux Electron `userData` candidates from `XDG_CONFIG_HOME` / `HOME`.
pub fn linux_electron_candidates(
    xdg_config_home: Option<OsString>,
    home: Option<OsString>,
) -> Vec<PathBuf> {
    if let Some(xdg) = xdg_config_home.filter(|v| !v.is_empty()) {
        return vec![PathBuf::from(xdg).join("pylon")];
    }
    if let Some(home) = home.filter(|v| !v.is_empty()) {
        return vec![PathBuf::from(home).join(".config").join("pylon")];
    }
    Vec::new()
}

/// Resolves Windows Electron `userData` candidates from `APPDATA`, probing `pylon` first and
/// falling back to `Pylon`.
pub fn windows_electron_candidates(appdata: Option<OsString>) -> Vec<PathBuf> {
    let Some(appdata) = appdata.filter(|v| !v.is_empty()) else {
        return Vec::new();
    };
    let base = PathBuf::from(appdata);
    vec![base.join("pylon"), base.join("Pylon")]
}

/// Finds an Electron `userData` directory containing migratable data, using `override_dir` when
/// explicitly specified or probing the platform's default locations otherwise.
pub fn discover_electron_user_data_dir(override_dir: Option<&Path>) -> Option<PathBuf> {
    if let Some(dir) = override_dir {
        return has_electron_data(dir).then(|| dir.to_path_buf());
    }
    discover_in_candidates(&default_electron_user_data_candidates())
}

/// Returns the first candidate directory that contains migratable Electron data.
pub fn discover_in_candidates(candidates: &[PathBuf]) -> Option<PathBuf> {
    candidates
        .iter()
        .find(|dir| has_electron_data(dir))
        .cloned()
}

/// Action the startup sequence should take for migration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MigrationDecision {
    /// No migration should run. If `record_skipped` is `true`, the caller should persist
    /// [`MigrationState::skipped`] so future starts short-circuit.
    Skip { record_skipped: bool },
    /// Migration already completed.
    AlreadyDone,
    /// Import settings and bookmarks from `source_dir`, then store pending passwords in the
    /// keyring. Covers both fresh migrations and retries after a crash in `Started`.
    RunFileImport { source_dir: PathBuf },
    /// Files are already written; the worker should read `servers.json` from `source_dir` and
    /// retry storing the remaining `pending_ids` in the keyring.
    ResumePasswords {
        source_dir: PathBuf,
        pending_ids: Vec<String>,
    },
}

/// Outcome of the supervisor-side file import step.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileImportOutcome {
    /// No migration ran (either already skipped, existing native profile, or no Electron data).
    Skipped,
    /// Migration had already reached `Done`.
    AlreadyDone,
    /// Native files were already written earlier; the worker will retry pending keyring entries.
    ResumePasswords {
        source_dir: PathBuf,
        pending_ids: Vec<String>,
    },
    /// File import executed and persisted the resulting `MigrationState` (`FilesDone` or `Done`).
    Imported { state: MigrationState },
}

#[derive(Serialize)]
struct SavedBookmarks<'a> {
    bookmarks: &'a [Bookmark],
}

/// Runs the crash-safe supervisor-side file import (plan -> `Started` -> `settings.json`,
/// optional `activity-player.json`, `bookmarks.json` -> `FilesDone`/`Done`).
///
/// Must be called under `InstanceLock` before spawning the first worker so the worker reads
/// migrated settings and window bounds on its very first frame.
pub fn run_file_import(
    data_dir: &Path,
    override_electron_dir: Option<&Path>,
) -> io::Result<FileImportOutcome> {
    run_file_import_with(data_dir, override_electron_dir, read_servers, read_prefs)
}

/// Injectable version of [`run_file_import`] for deterministic tests.
pub fn run_file_import_with<S, P>(
    data_dir: &Path,
    override_electron_dir: Option<&Path>,
    read_servers_fn: S,
    read_prefs_fn: P,
) -> io::Result<FileImportOutcome>
where
    S: FnOnce(&Path) -> Result<LoadedServers, ServersError>,
    P: FnOnce(&Path) -> LoadedPrefs,
{
    match plan_migration(data_dir, override_electron_dir)? {
        MigrationDecision::Skip { record_skipped } => {
            if record_skipped {
                MigrationState::skipped().save(data_dir)?;
            }
            Ok(FileImportOutcome::Skipped)
        }
        MigrationDecision::AlreadyDone => Ok(FileImportOutcome::AlreadyDone),
        MigrationDecision::ResumePasswords {
            source_dir,
            pending_ids,
        } => Ok(FileImportOutcome::ResumePasswords {
            source_dir,
            pending_ids,
        }),
        MigrationDecision::RunFileImport { source_dir } => {
            MigrationState::started(source_dir.clone()).save(data_dir)?;

            let prefs = read_prefs_fn(&source_dir);
            let (servers_result, servers_decrypt_failed_notice) = match read_servers_fn(&source_dir)
            {
                Ok(loaded) => (Some(loaded), false),
                Err(ServersError::NotFound) => (None, false),
                Err(err) => {
                    tracing::warn!(%err, "failed to read or decrypt Electron servers.json; continuing with preferences");
                    (None, true)
                }
            };

            state::write_json_atomic(data_dir, NATIVE_SETTINGS_FILE, &prefs.settings)?;
            if let Some(activity_player) = prefs.activity_player {
                state::write_json_atomic(data_dir, ACTIVITY_PLAYER_FILE, &activity_player)?;
            }
            let bookmarks: Vec<Bookmark> = servers_result
                .as_ref()
                .map(|loaded| loaded.servers.iter().map(|s| s.bookmark.clone()).collect())
                .unwrap_or_default();
            state::write_json_atomic(
                data_dir,
                BOOKMARKS_FILE,
                &SavedBookmarks {
                    bookmarks: &bookmarks,
                },
            )?;

            let pending_ids = servers_result
                .as_ref()
                .map(LoadedServers::pending_keyring_ids)
                .unwrap_or_default();
            let final_state = MigrationState::files_done(
                source_dir,
                pending_ids,
                prefs.device_reset_notice,
                servers_decrypt_failed_notice,
            );
            final_state.save(data_dir)?;

            Ok(FileImportOutcome::Imported { state: final_state })
        }
    }
}

/// Deletes the recorded Electron `userData` directory after verifying `migration.json` is `Done`
/// and that the recorded path passes safety validation (absolute, no `..`, not a symlink,
/// non-root, distinct from `data_dir` and system profile roots, and recognizable as an Electron
/// profile directory).
pub fn delete_old_electron_data(data_dir: &Path) -> Result<(), String> {
    let loaded = match MigrationState::load(data_dir) {
        Ok(LoadOutcome::Loaded(state)) => state,
        Ok(LoadOutcome::Missing | LoadOutcome::Corrupt) => {
            return Err("No completed Electron migration was found.".into());
        }
        Err(err) => {
            return Err(format!("Could not read migration state: {err}"));
        }
    };
    if !loaded.is_done() {
        return Err("Migration is not finished yet.".into());
    }
    let Some(source_dir) = loaded.source_dir else {
        return Err("No old Electron data folder is recorded.".into());
    };
    let Some(target) = validate_deletable_electron_dir(&source_dir, data_dir)? else {
        return Ok(());
    };
    fs::remove_dir_all(&target).map_err(|err| format!("Could not remove old Pylon data: {err}"))
}

fn normalize_path_for_comparison(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        PathBuf::from(crate::windows_install::normalize_windows_dir(
            &path.to_string_lossy(),
        ))
    }
    #[cfg(not(windows))]
    {
        path.to_path_buf()
    }
}

fn canonical_or_normalized(path: &Path) -> PathBuf {
    let resolved = fs::canonicalize(path).unwrap_or_else(|_| path.components().collect());
    normalize_path_for_comparison(&resolved)
}

fn reject_data_or_protected(
    norm_source: &Path,
    data_dir: &Path,
    protected_roots: &[PathBuf],
) -> Result<(), String> {
    let norm_data = canonical_or_normalized(data_dir);
    if !norm_data.as_os_str().is_empty()
        && (norm_source == norm_data
            || norm_data.starts_with(norm_source)
            || norm_source.starts_with(&norm_data))
    {
        return Err("Refusing to remove the native data directory.".into());
    }
    for root in protected_roots {
        let norm_root = canonical_or_normalized(root);
        if norm_root.as_os_str().is_empty() {
            continue;
        }
        if norm_source == norm_root || norm_root.starts_with(norm_source) {
            return Err("Refusing to remove a system profile root directory.".into());
        }
    }
    Ok(())
}

fn validate_deletable_electron_dir(
    source_dir: &Path,
    data_dir: &Path,
) -> Result<Option<PathBuf>, String> {
    let protected_roots: Vec<PathBuf> = [
        "HOME",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "APPDATA",
        "LOCALAPPDATA",
        "USERPROFILE",
    ]
    .into_iter()
    .filter_map(|var| std::env::var_os(var).filter(|v| !v.is_empty()))
    .map(PathBuf::from)
    .collect();
    let default_candidates = default_electron_user_data_candidates();
    validate_deletable_electron_dir_with(
        source_dir,
        data_dir,
        &protected_roots,
        &default_candidates,
    )
}

fn validate_deletable_electron_dir_with(
    source_dir: &Path,
    data_dir: &Path,
    protected_roots: &[PathBuf],
    default_candidates: &[PathBuf],
) -> Result<Option<PathBuf>, String> {
    if source_dir.as_os_str().is_empty() || !source_dir.is_absolute() {
        return Err("Recorded Electron data path is not an absolute path.".into());
    }
    if source_dir
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return Err(
            "Recorded Electron data path must not contain parent directory segments.".into(),
        );
    }
    // Rebuilding from components strips trailing slashes so `symlink_metadata` inspects a symlink
    // itself rather than following it on POSIX systems.
    let trimmed_source: PathBuf = source_dir.components().collect();
    if trimmed_source.file_name().is_none() || trimmed_source.parent().is_none() {
        return Err("Refusing to remove a root directory.".into());
    }

    let meta = match fs::symlink_metadata(&trimmed_source) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            let norm_source = normalize_path_for_comparison(&trimmed_source);
            reject_data_or_protected(&norm_source, data_dir, protected_roots)?;
            return Ok(None);
        }
        Err(err) => {
            return Err(format!("Could not inspect recorded Electron path: {err}"));
        }
    };
    if meta.file_type().is_symlink() {
        return Err("Refusing to remove a symbolic link.".into());
    }
    if !meta.is_dir() {
        return Err("Recorded Electron path is not a directory.".into());
    }

    let canon_source = fs::canonicalize(&trimmed_source)
        .map_err(|err| format!("Could not resolve recorded Electron path: {err}"))?;
    if canon_source.file_name().is_none() || canon_source.parent().is_none() {
        return Err("Refusing to remove a root directory.".into());
    }

    let norm_source = normalize_path_for_comparison(&canon_source);
    reject_data_or_protected(&norm_source, data_dir, protected_roots)?;

    let matches_default_candidate = default_candidates
        .iter()
        .any(|candidate| canonical_or_normalized(candidate) == norm_source);
    if !matches_default_candidate && !has_electron_data(&canon_source) {
        return Err(
            "Refusing to remove a directory that does not look like a Pylon Electron profile."
                .into(),
        );
    }

    Ok(Some(canon_source))
}

/// Determines the next migration step from `<data_dir>/migration.json`, existing native profile
/// files, and the available Electron `userData` directory.
pub fn plan_migration(
    data_dir: &Path,
    override_electron_dir: Option<&Path>,
) -> io::Result<MigrationDecision> {
    plan_migration_with(
        data_dir,
        override_electron_dir,
        default_electron_user_data_candidates,
    )
}

fn plan_migration_with<F>(
    data_dir: &Path,
    override_electron_dir: Option<&Path>,
    default_candidates: F,
) -> io::Result<MigrationDecision>
where
    F: FnOnce() -> Vec<PathBuf>,
{
    let discover_default = || discover_in_candidates(&default_candidates());
    match MigrationState::load(data_dir)? {
        LoadOutcome::Loaded(state) => match state.phase {
            MigrationPhase::Skipped => Ok(MigrationDecision::Skip {
                record_skipped: false,
            }),
            MigrationPhase::Done => Ok(MigrationDecision::AlreadyDone),
            MigrationPhase::Started => {
                let source = match override_electron_dir {
                    Some(dir) => has_electron_data(dir).then(|| dir.to_path_buf()),
                    None => state
                        .source_dir
                        .filter(|dir| has_electron_data(dir))
                        .or_else(discover_default),
                };
                match source {
                    Some(source_dir) => Ok(MigrationDecision::RunFileImport { source_dir }),
                    None => Ok(MigrationDecision::Skip {
                        record_skipped: true,
                    }),
                }
            }
            MigrationPhase::FilesDone { pending_ids } => {
                if pending_ids.is_empty() {
                    return Ok(MigrationDecision::AlreadyDone);
                }
                let source = match override_electron_dir {
                    Some(dir) => has_electron_data(dir).then(|| dir.to_path_buf()),
                    None => state
                        .source_dir
                        .filter(|dir| has_electron_data(dir))
                        .or_else(discover_default),
                };
                match source {
                    Some(source_dir) => Ok(MigrationDecision::ResumePasswords {
                        source_dir,
                        pending_ids,
                    }),
                    None => Ok(MigrationDecision::Skip {
                        record_skipped: false,
                    }),
                }
            }
        },
        LoadOutcome::Missing | LoadOutcome::Corrupt => {
            if has_existing_native_profile(data_dir) {
                return Ok(MigrationDecision::Skip {
                    record_skipped: true,
                });
            }
            let source = match override_electron_dir {
                Some(dir) => has_electron_data(dir).then(|| dir.to_path_buf()),
                None => discover_default(),
            };
            match source {
                Some(source_dir) => Ok(MigrationDecision::RunFileImport { source_dir }),
                None => Ok(MigrationDecision::Skip {
                    record_skipped: true,
                }),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct ScratchDir(PathBuf);

    impl ScratchDir {
        fn new(label: &str) -> Self {
            static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let dir = std::env::temp_dir()
                .join(format!("pylon-mig-mod-{}-{label}-{n}", std::process::id(),));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for ScratchDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn validate_deletable_electron_dir_rejects_parent_segments_ancestors_and_unrelated_dirs() {
        let root = ScratchDir::new("validate-reject");
        let home = root.0.join("home");
        let xdg_config = home.join(".config");
        let data_dir = home.join(".local").join("share").join("pylon");
        let data_child = data_dir.join("nested");
        let ssh_dir = home.join(".ssh");
        let electron_dir = xdg_config.join("pylon");
        for dir in [&xdg_config, &data_child, &ssh_dir, &electron_dir] {
            fs::create_dir_all(dir).unwrap();
        }
        fs::write(ssh_dir.join("id_ed25519"), "key").unwrap();
        fs::write(electron_dir.join(SERVERS_FILE), r#"{"plain":"[]"}"#).unwrap();
        // Even if an attacker placed a marker file in `$HOME`, profile roots remain protected.
        fs::write(home.join(SERVERS_FILE), r#"{"plain":"[]"}"#).unwrap();

        let protected = vec![home.clone(), xdg_config.clone()];
        let candidates = vec![electron_dir.clone()];

        // Parent-dir traversal segments are rejected even when targeting a valid directory.
        let dotdot = xdg_config.join("..").join(".config").join("pylon");
        assert!(
            validate_deletable_electron_dir_with(&dotdot, &data_dir, &protected, &candidates)
                .is_err()
        );

        // Protected roots and their ancestors are rejected.
        for forbidden in [root.0.as_path(), home.as_path(), xdg_config.as_path()] {
            assert!(
                validate_deletable_electron_dir_with(forbidden, &data_dir, &protected, &candidates)
                    .is_err(),
                "expected rejection for {}",
                forbidden.display()
            );
        }

        // Native data directory, its ancestors, and its descendants are rejected.
        for forbidden in [
            data_dir.parent().unwrap(),
            data_dir.as_path(),
            data_child.as_path(),
        ] {
            assert!(
                validate_deletable_electron_dir_with(forbidden, &data_dir, &protected, &candidates)
                    .is_err(),
                "expected rejection for {}",
                forbidden.display()
            );
        }

        // Unrelated directories without Electron data are rejected.
        assert!(
            validate_deletable_electron_dir_with(&ssh_dir, &data_dir, &protected, &candidates)
                .is_err()
        );

        // Valid Electron profile directory is accepted.
        let accepted =
            validate_deletable_electron_dir_with(&electron_dir, &data_dir, &protected, &candidates)
                .unwrap();
        assert_eq!(accepted, Some(fs::canonicalize(&electron_dir).unwrap()));

        // A non-default directory containing Electron data is also accepted.
        let custom_electron = root.0.join("custom-electron");
        fs::create_dir_all(&custom_electron).unwrap();
        fs::write(custom_electron.join(ELECTRON_APP_SETTINGS_FILE), "{}").unwrap();
        let accepted_custom = validate_deletable_electron_dir_with(
            &custom_electron,
            &data_dir,
            &protected,
            &candidates,
        )
        .unwrap();
        assert_eq!(
            accepted_custom,
            Some(fs::canonicalize(&custom_electron).unwrap())
        );
    }

    #[cfg(unix)]
    #[test]
    fn validate_deletable_electron_dir_rejects_symlinks_including_trailing_slash() {
        use std::os::unix::fs::symlink;

        let root = ScratchDir::new("validate-symlink");
        let data_dir = root.0.join("native");
        let real_electron = root.0.join("real-electron");
        fs::create_dir_all(&data_dir).unwrap();
        fs::create_dir_all(&real_electron).unwrap();
        fs::write(real_electron.join(SERVERS_FILE), r#"{"plain":"[]"}"#).unwrap();

        let link = root.0.join("electron-link");
        symlink(&real_electron, &link).unwrap();
        let link_with_slash = PathBuf::from(format!("{}/", link.display()));

        assert!(validate_deletable_electron_dir_with(&link, &data_dir, &[], &[]).is_err());
        assert!(
            validate_deletable_electron_dir_with(&link_with_slash, &data_dir, &[], &[]).is_err()
        );

        // Broken symlink is also rejected rather than treated as missing.
        let broken = root.0.join("broken-link");
        symlink(root.0.join("does-not-exist"), &broken).unwrap();
        assert!(validate_deletable_electron_dir_with(&broken, &data_dir, &[], &[]).is_err());
    }

    #[test]
    fn plan_migration_with_explicit_override_never_falls_back_to_default_candidates() {
        let root = ScratchDir::new("override-no-fallback");
        let real_user_electron = root.0.join("user-electron");
        let empty_override = root.0.join("empty-override");
        let missing_override = root.0.join("missing-override");
        fs::create_dir_all(&real_user_electron).unwrap();
        fs::create_dir_all(&empty_override).unwrap();
        fs::write(real_user_electron.join(SERVERS_FILE), r#"{"plain":"[]"}"#).unwrap();

        let candidates = || vec![real_user_electron.clone()];

        // Started state with missing/empty explicit override must skip rather than probing default
        // user candidates.
        let started_dir = root.0.join("started");
        fs::create_dir_all(&started_dir).unwrap();
        MigrationState::started(root.0.join("gone"))
            .save(&started_dir)
            .unwrap();
        assert_eq!(
            plan_migration_with(&started_dir, Some(&empty_override), candidates).unwrap(),
            MigrationDecision::Skip {
                record_skipped: true
            }
        );
        assert_eq!(
            plan_migration_with(&started_dir, Some(&missing_override), candidates).unwrap(),
            MigrationDecision::Skip {
                record_skipped: true
            }
        );

        // FilesDone state with missing/empty explicit override must skip rather than probing
        // default user candidates.
        let files_done_dir = root.0.join("files-done");
        fs::create_dir_all(&files_done_dir).unwrap();
        MigrationState::files_done(root.0.join("gone"), vec!["srv-1".into()], false, false)
            .save(&files_done_dir)
            .unwrap();
        assert_eq!(
            plan_migration_with(&files_done_dir, Some(&empty_override), candidates).unwrap(),
            MigrationDecision::Skip {
                record_skipped: false
            }
        );
        assert_eq!(
            plan_migration_with(&files_done_dir, Some(&missing_override), candidates).unwrap(),
            MigrationDecision::Skip {
                record_skipped: false
            }
        );

        // Without an override, default candidates are still discovered when recorded source is gone.
        assert_eq!(
            plan_migration_with(&started_dir, None, candidates).unwrap(),
            MigrationDecision::RunFileImport {
                source_dir: real_user_electron.clone()
            }
        );
        assert_eq!(
            plan_migration_with(&files_done_dir, None, candidates).unwrap(),
            MigrationDecision::ResumePasswords {
                source_dir: real_user_electron,
                pending_ids: vec!["srv-1".into()],
            }
        );
    }
}
